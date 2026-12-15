//! `bitx snap` and `bitx tag`: new versions for modified components, written like legacy `bit snap` /
//! `bit tag` (scopes/component/snapping version-maker), in one transaction.
//!
//! A tag is a snap with a semver name: the Component's `versions` maps the tag to the new Version, and
//! dependents, graphs and .bitmap record the tag instead of the hash. Tags are made on main only.
//!
//! A snap clones the component's current Version and replaces what changed: files, log, parents, origin,
//! batch id, build status, flattened edges (own version), and the builder's planned tasks.
//! Dependency/config changes need the fs-side Version fields; until those are written, components with
//! such changes are refused with a clear message.

use crate::program::BIT;
use std::collections::{BTreeMap, HashMap};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::hash::{random_hash, sha1_hex};
use crate::heads::{Lane, LaneId};
use crate::lane::{now_ms, Identity};
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::repo::{Repository, Transaction};
use crate::semver::Semver;
use crate::status::{status as compute_status, ComponentStatus};
use crate::workspace::files::{component_files, normalize_eol, WorkspaceIgnore};
use crate::workspace::Workspace;

pub struct Snapped {
    pub id: ComponentId,
    pub hash: String,
    /// the semver tag, for tags
    pub tag: Option<String>,
    pub previous: String,
    /// the previous version as the user knows it (its tag, else its hash)
    pub previous_version: String,
    pub files_changed: usize,
    /// snapped/tagged because a dependency was (auto-tag)
    pub auto: bool,
    /// the version records its deletion (`teambit.component/remove`): export marks it deleted
    pub removed: bool,
}

/// How `bitx tag` names the new versions (legacy tag-cmd options).
#[derive(Clone, Debug)]
pub struct TagOpts {
    /// major, minor, patch, premajor, preminor, prepatch or prerelease
    pub release: String,
    /// `--ver`: this exact version for every explicitly tagged component
    pub exact: Option<String>,
    pub pre_id: Option<String>,
    /// release type of auto-tagged dependents (default patch, or the pre-release type when tagging one)
    pub auto_release: Option<String>,
    pub increment_by: u32,
    /// include unmodified components
    pub unmodified: bool,
    /// only components whose head is a snap
    pub snapped: bool,
    pub skip_auto_tag: bool,
    /// `--ignore-issues`: issue names (comma separated) or "*"
    pub ignore_issues: Option<String>,
    /// `--soft`: only record what would be tagged (.bitmap `nextVersion`), no versions
    pub soft: bool,
    /// `--persist`: tag what a soft tag recorded, with its versions and messages
    pub persist: bool,
    /// `-I`: tag even when the workspace isn't at the component's head (a hotfix on an older version)
    pub ignore_newest: bool,
    /// `--detach-head`: the new tag goes on the version the workspace has, the head stays (legacy detachedHeads)
    pub detach_head: bool,
    /// `--versions-file`: the version of every component tagged (id without version → version); one tagged
    /// that isn't listed stops the tag, like legacy's "tag-data is missing"
    pub versions: Option<HashMap<String, String>>,
    /// the release type of particular explicitly tagged components (id without version → release type), over
    /// `release`: `bitx tag --from-api` bumps each by its API change
    pub releases: Option<HashMap<String, String>>,
    /// the release type of particular explicitly tagged components, applied as given (no 0.x reading), over
    /// `releases`: a merge's bump keyword, for the components its pull request changed. Not an auto-tagged
    /// dependent's: those take `auto_release_of`'s
    pub exact_releases: Option<HashMap<String, String>>,
}

impl Default for TagOpts {
    fn default() -> Self {
        TagOpts {
            release: "patch".into(),
            exact: None,
            pre_id: None,
            auto_release: None,
            increment_by: 1,
            unmodified: false,
            snapped: false,
            skip_auto_tag: false,
            ignore_issues: None,
            soft: false,
            persist: false,
            ignore_newest: false,
            detach_head: false,
            versions: None,
            releases: None,
            exact_releases: None,
        }
    }
}

impl TagOpts {
    /// The release type an explicitly tagged component gets: its own (`releases`), else the tag's. Its own below
    /// 1.0 follows npm's and Cargo's reading of 0.x - the minor is the major: a breaking change bumps the minor, a
    /// feature the patch (1.0.0 is a decision, not a side effect; `--major` makes it).
    fn release_of(
        &self,
        id: &ComponentId,
        model: Option<&ModelComponent>,
        base: Option<&Semver>,
    ) -> String {
        if let Some(exact) = self
            .exact_releases
            .as_ref()
            .and_then(|m| m.get(&id.to_string()))
        {
            return exact.clone();
        }
        let Some(own) = self.releases.as_ref().and_then(|m| m.get(&id.to_string())) else {
            return self.release.clone();
        };
        effective_release(own, start_version(model, base).as_ref()).into()
    }

    /// The release type an auto-tagged dependent gets: `auto_release` when given; else its own (`releases`: the API
    /// change it has through its changed dependencies), with the same reading below 1.0; else a patch (the
    /// pre-release type when tagging one).
    fn auto_release_of(
        &self,
        id: &ComponentId,
        model: Option<&ModelComponent>,
        base: Option<&Semver>,
    ) -> String {
        if let Some(r) = &self.auto_release {
            return r.clone();
        }
        if self.release.starts_with("pre") {
            return self.release.clone();
        }
        match self.releases.as_ref().and_then(|m| m.get(&id.to_string())) {
            Some(own) => effective_release(own, start_version(model, base).as_ref()).into(),
            None => "patch".into(),
        }
    }
}

/// A tag that bumps by API change (`releases`): each pending recovery on main (`removed: false`, `bitx recover`'s
/// marker) bumped at least a minor - a recovery re-adds its API, a feature, as the pull request's report and `bitx
/// impact` say (below 1.0 the tag reads that as a patch).
pub fn floor_recoveries(ws: &Workspace, releases: &mut std::collections::HashMap<String, String>) {
    let Ok(bitmap) = ws.bitmap() else { return };
    if bitmap.lane_id().is_some() {
        return;
    }
    for e in bitmap.entries.iter().filter(|e| {
        !e.is_new()
            && e.config()
                .and_then(|c| c.get("teambit.component/remove"))
                .is_some_and(|r| r["removed"] == false)
    }) {
        let r = releases
            .entry(e.id().to_string())
            .or_insert_with(|| "minor".into());
        if r == "patch" {
            *r = "minor".into();
        }
    }
}

/// The release type an API verdict (`api::bump`: major, minor, review or patch) asks for: breaking → major, new API
/// → minor, a type change syntax couldn't judge → minor (a feature until someone says it breaks), else patch. What
/// `bitx tag` and `ci merge` bump by when no release type is given.
pub fn api_release(bump: &str) -> &'static str {
    match bump {
        "major" => "major",
        "minor" | "review" => "minor",
        _ => "patch",
    }
}

/// The release type a tag applies for `asked` from the version `from`: below 1.0 (or with no version yet) npm's and
/// Cargo's reading of 0.x - the minor is the major: a breaking change bumps the minor, a feature the patch (1.0.0 is
/// a decision, not a side effect; `--major` makes it).
pub fn effective_release<'a>(asked: &'a str, from: Option<&Semver>) -> &'a str {
    let below_one = from.map_or(true, |v| v.major == 0);
    match (below_one, asked) {
        (true, "major") => "minor",
        (true, "minor") => "patch",
        _ => asked,
    }
}

/// What a tag bumping by the API gives a component: the release type the verdict asks for, the one applied (below
/// 1.0 they differ), and the versions from and to.
#[derive(Debug, Clone, PartialEq)]
pub struct TagPreview {
    pub asked: String,
    pub release: String,
    /// the version bumped from (None: never tagged)
    pub from: Option<String>,
    pub to: Option<String>,
    /// the version records the component's deletion
    pub deleted: bool,
}

/// What a [`TagPreview`] is asked for: an API verdict (`api::bump`: its release type, read below 1.0 as the tag
/// reads it), a release type the tag applies as it is (a commit message's keyword), or a deletion (a patch).
pub enum PreviewAsk {
    Api(String),
    Release(String),
    Deleted,
}

/// For each component (id → `api::bump` verdict), what `bitx tag` / `ci merge` with no release type would tag it:
/// the same release types, versions and below-1.0 reading the tag applies (`TagOpts::release_of`). What the pull
/// request's comment shows as the bump, so it says what the merge does.
pub fn api_tag_preview(
    ws: &Workspace,
    bumps: &std::collections::BTreeMap<String, &str>,
) -> std::collections::BTreeMap<String, TagPreview> {
    tag_preview(
        ws,
        &bumps
            .iter()
            .map(|(id, b)| (id.clone(), PreviewAsk::Api(b.to_string())))
            .collect(),
    )
}

/// [`api_tag_preview`] for any [`PreviewAsk`]: what a tag on the default branch makes of each component.
pub fn tag_preview(
    ws: &Workspace,
    asks: &std::collections::BTreeMap<String, PreviewAsk>,
) -> std::collections::BTreeMap<String, TagPreview> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(repo) = Repository::open(&ws.scope_path) else {
        return out;
    };
    let bases: HashMap<ComponentId, Semver> = match ws.bitmap() {
        Ok(b) if ws.is_manifest_mode() => crate::workspace::manifest_version::bases(&ws.root, &b),
        _ => HashMap::new(),
    };
    for (id, ask) in asks {
        let cid = ComponentId::parse(id).0;
        let model = ModelComponent::load(&repo, &cid).ok().flatten();
        let base = bases.get(&cid);
        let from = start_version(model.as_ref(), base);
        let (asked, release) = match ask {
            PreviewAsk::Api(bump) => {
                let asked = api_release(bump);
                (
                    asked.to_string(),
                    effective_release(asked, from.as_ref()).to_string(),
                )
            }
            PreviewAsk::Release(r) => (r.clone(), r.clone()),
            PreviewAsk::Deleted => ("patch".to_string(), "patch".to_string()),
        };
        let to = version_to_add(model.as_ref(), &cid, &release, None, 1, None, base).ok();
        out.insert(
            id.clone(),
            TagPreview {
                asked,
                release,
                from: from.map(|v| v.to_string()),
                to,
                deleted: matches!(ask, PreviewAsk::Deleted),
            },
        );
    }
    out
}

const RELEASE_TYPES: &[&str] = &[
    "major",
    "premajor",
    "minor",
    "preminor",
    "patch",
    "prepatch",
    "prerelease",
];

/// What the next version is bumped from: the latest tag, or the manifest's version (manifest mode: the
/// package.json / Cargo.toml `version`) when that's higher - a package's first tag continues the versions it
/// already published. None for a component with neither.
fn start_version(model: Option<&ModelComponent>, base: Option<&Semver>) -> Option<Semver> {
    let latest = model
        .and_then(|m| m.latest_tag())
        .and_then(|(t, _)| Semver::parse(&t));
    match (latest, base) {
        (Some(l), Some(b)) => Some(if *b > l { b.clone() } else { l }),
        (l, b) => l.or_else(|| b.cloned()),
    }
}

/// The version legacy's ModelComponent.getVersionToAdd gives: `exact`, else the latest tag bumped
/// `increment_by` times (a component without tags from 0.0.0). `base`: the manifest's version (manifest mode),
/// bumped from when it's past the latest tag.
pub(crate) fn version_to_add(
    model: Option<&ModelComponent>,
    id: &ComponentId,
    release: &str,
    exact: Option<&str>,
    increment_by: u32,
    pre_id: Option<&str>,
    base: Option<&Semver>,
) -> Result<String> {
    let exists = |v: &str| model.is_some_and(|m| m.tags().iter().any(|(t, _)| t == v));
    if let Some(v) = exact {
        if exists(v) {
            bail!("version {v} already exists for {id}");
        }
        return Ok(v.to_string());
    }
    let inc = |v: &Semver| {
        v.inc(release, pre_id).ok_or_else(|| {
            anyhow!("unable to increment version \"{v}\" with release type \"{release}\"")
        })
    };
    // a component without tags is bumped from 0.0.0 like any other (bit 2.2.164: --minor → 0.1.0,
    // --pre-release beta → 0.0.1-beta.0, --increment-by 3 → 0.0.3)
    if let Some((latest, _)) = model.and_then(|m| m.latest_tag()) {
        Semver::parse(&latest)
            .ok_or_else(|| anyhow!("{id}: the latest tag \"{latest}\" isn't a valid version"))?;
    }
    let mut v = start_version(model, base).unwrap_or(Semver {
        major: 0,
        minor: 0,
        patch: 0,
        pre: vec![],
    });
    for _ in 0..increment_by.max(1) {
        v = inc(&v)?;
    }
    let v = v.to_string();
    if exists(&v) {
        bail!("version {v} already exists for {id}");
    }
    Ok(v)
}

/// Check tag options up front, like legacy validateOptions / validateVersion.
pub fn validate_tag_opts(o: &TagOpts) -> Result<()> {
    for r in std::iter::once(&o.release)
        .chain(o.auto_release.as_ref())
        .chain(o.releases.iter().flat_map(|m| m.values()))
        .chain(o.exact_releases.iter().flat_map(|m| m.values()))
    {
        if !RELEASE_TYPES.contains(&r.as_str()) {
            bail!(
                "invalid increment-level \"{r}\".\nsemver allows the following options only: {}",
                RELEASE_TYPES.join(", ")
            );
        }
    }
    if o.pre_id.is_some()
        && !o.release.starts_with("pre")
        && !o
            .auto_release
            .as_ref()
            .is_some_and(|r| r.starts_with("pre"))
    {
        bail!("--prerelease-id should be entered along with --increment or --auto-tag-increment flag, while the increment must be one of the following: [prepatch, prerelease, preminor, premajor]");
    }
    if o.soft && o.persist {
        bail!("you can use either --soft or --persist, but not both");
    }
    if o.auto_release.is_some() && o.skip_auto_tag {
        bail!("you can use either --auto-tag-increment or --skip-auto-tag, but not both");
    }
    if let Some(v) = &o.exact {
        validate_version(v)?;
    }
    Ok(())
}

fn validate_version(v: &str) -> Result<()> {
    let ok = Semver::parse(v).is_some_and(|s| s.to_string() == v);
    if !ok {
        bail!("version {v} is not a valid semantic version. learn more: https://semver.org");
    }
    Ok(())
}

pub struct SnapReport {
    pub snapped: Vec<Snapped>,
    pub lane: Option<LaneId>,
    pub skipped: Vec<(ComponentId, String)>,
    /// manifest mode: the package.json / Cargo.toml files a tag wrote its versions into (relative paths)
    pub manifests: Vec<String>,
    /// manifest mode: versions a tag couldn't write into a manifest, and why
    pub notes: Vec<String>,
}

/// Soft tags already released: a `nextVersion` whose exact version the component's scope has (a release PR merged
/// and its CI tagged it, without committing the lock back). Each becomes the entry's version, its `nextVersion`
/// dropped, and the lock written - so the next tag doesn't persist it again and the next release PR carries the
/// settled lock. Returns the settled components and versions.
pub fn settle_released_soft_tags(ws: &Workspace) -> Result<Vec<(ComponentId, String)>> {
    if !ws.is_manifest_mode() {
        return Ok(Vec::new());
    }
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let (settled, dropped, cleared) = settle_in(&ws.root, &mut bitmap, &repo);
    if !settled.is_empty() || !dropped.is_empty() || cleared {
        ws.write_bitmap(&bitmap)?;
    }
    Ok(settled)
}

/// Manifest mode: in `bitmap`, each soft tag already released settled - its `nextVersion` (an exact version) is in
/// the component's model and its Version object is local: it's the entry's version now, its `nextVersion` dropped -
/// and each deleted package whose version records its deletion left out (released: its scope marks it deleted, so
/// bit.lock has nothing more to track). What a release pull request's merge leaves behind, the lock not committed
/// back: status, snap, tag and the CI runs then see the released versions, not changes since the previous ones.
/// Returns the settled (component, version), the deletions left out, and whether a recovery changed (a released
/// one's marker cleared, one behind its deleted head moved onto it).
pub(crate) fn settle_in(
    root: &std::path::Path,
    bitmap: &mut crate::workspace::BitMap,
    repo: &Repository,
) -> (Vec<(ComponentId, String)>, Vec<ComponentId>, bool) {
    let mut settled = Vec::new();
    // (a new package's too: its first release came through the release pull request - it's exported now, in its
    // default scope)
    for e in bitmap.entries.iter_mut() {
        let Some(next) = e
            .next_version()
            .and_then(|n| n["version"].as_str())
            .filter(|v| Semver::parse(v).is_some())
            .map(String::from)
        else {
            continue;
        };
        let id = e.id();
        if id.scope.is_empty() {
            continue;
        }
        // (the Version too: a version the workspace is on must be loadable - else it'd read as pending import)
        let Some(hash) = ModelComponent::load(repo, &id)
            .ok()
            .flatten()
            .and_then(|m| {
                m.tags()
                    .into_iter()
                    .find(|(t, _)| *t == next)
                    .map(|(_, h)| h)
            })
            .filter(|h| repo.has(h))
        else {
            continue;
        };
        let new = e.is_new();
        // a new package: only when the released version is its own (its files, now or in a recent commit) - not
        // another component's with the same id and that version (a name used before, a package moved from elsewhere)
        if new && !released_files_match(root, e.root_dir(), repo, &hash) {
            crate::progress::log(&format!("{id}@{next}: the scope's version isn't this package's files: its soft tag is left as it is"));
            continue;
        }
        e.value["version"] = next.clone().into();
        if let Some(o) = e.value.as_object_mut() {
            o.shift_remove("nextVersion");
            if new {
                o.insert("scope".into(), id.scope.clone().into());
                o.shift_remove("defaultScope");
            }
        }
        settled.push((id, next));
    }
    // a deletion released: its version records it (one meant for main from a lane - `removeOnMain` - stays marked)
    // - and a deletion its scope already records at any version (released before, its soft tag a later version: an
    // old release found again): never deleted twice
    let recorded = |e: &crate::workspace::BitMapEntry| -> bool {
        if !e.is_soft_removed()
            || e.config()
                .and_then(|c| c.get("teambit.component/remove"))
                .is_some_and(|r| r["removeOnMain"] == true)
        {
            return false;
        }
        let Some(model) = ModelComponent::load(repo, &e.id()).ok().flatten() else {
            return false;
        };
        let at_version = !e.is_new()
            && e.next_version().is_none()
            && model
                .resolve(e.version())
                .is_some_and(|h| crate::import::head_is_deleted(repo, &h));
        at_version
            || model
                .head()
                .or_else(|| model.latest_tag().map(|(_, h)| h))
                .is_some_and(|h| crate::import::head_is_deleted(repo, &h))
    };
    let dropped: Vec<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| recorded(e))
        .map(|e| e.id())
        .collect();
    // (bit.lock keeps where it was, and its deletion: a recovery puts it back there)
    for e in bitmap.entries.iter().filter(|e| dropped.contains(&e.id())) {
        let model = ModelComponent::load(repo, &e.id()).ok().flatten();
        let version = model
            .as_ref()
            .and_then(|m| {
                m.head()
                    .or_else(|| m.latest_tag().map(|(_, h)| h))
                    .map(|h| m.display_version(&h))
            })
            .unwrap_or_else(|| e.version().to_string());
        let record =
            crate::workspace::manifest::released_deletion_record(&e.id().to_string(), &version);
        let dir = e.root_dir().to_string();
        bitmap.released_deletions.retain(|(p, _)| *p != dir);
        bitmap.released_deletions.push((dir, record));
    }
    if !dropped.is_empty() {
        bitmap.entries.retain(|e| !dropped.contains(&e.id()));
    }
    // a recovery released: the version the package is on isn't a deletion, so its pending `removed: false` is done
    // (a release pull request's release, bit.lock not committed back) - else status keeps saying it's restored
    // (on main: on a lane, a package restored there is recovered against the lane's head, not bit.lock's version)
    let mut cleared = false;
    let on_lane = bitmap.lane_id().is_some();
    for e in bitmap.entries.iter_mut().filter(|_| !on_lane) {
        if !e
            .config()
            .and_then(|c| c.get("teambit.component/remove"))
            .is_some_and(|r| r["removed"] == false)
            || e.is_new()
            || e.next_version().is_some()
        {
            continue;
        }
        // (and its head isn't a deletion past it: a recovery of a version behind a deleted head - bit.lock behind
        // the scope - is still pending)
        let Some(model) = ModelComponent::load(repo, &e.id()).ok().flatten() else {
            continue;
        };
        let Some(at) = model.resolve(e.version()).filter(|h| repo.has(h)) else {
            continue;
        };
        let head = model.head().or_else(|| model.latest_tag().map(|(_, h)| h));
        // (not one whose release this settle just found: a deletion past it came after the recovery was released)
        let released_now = settled.iter().any(|(id, _)| *id == e.id());
        if let Some(h) = head.as_ref().filter(|h| !released_now && **h != at) {
            // what lies between: the first-parent history from the head back to the version the entry is on - None
            // when it doesn't reach it (unsure: left as it is)
            let live_between = live_between(repo, &e.id(), h, &at);
            match (crate::import::deleted_state(repo, h), live_between) {
                // a recovery behind the head that records the deletion, nothing live in between (an older recover
                // left it on the last version before it): onto that head, where a recovery belongs - else every tag
                // fails, the scope having a newer version than the one it's on - still pending
                (Some(true), Some(false)) => {
                    e.value["version"] = model.display_version(h).into();
                    cleared = true;
                    continue;
                }
                // a live version past the one it's on (the recovery was released since - deleted again after it,
                // or not), or a live head: it's done. Its marker goes; on a live head past a deletion it's on, the
                // entry follows it (a recovery put on a deleted head with a stale scope, its release fetched since -
                // else every tag fails on the newer version)
                (Some(true), Some(true)) | (Some(false), Some(_)) => {
                    if crate::import::deleted_state(repo, h) == Some(false)
                        && crate::import::deleted_state(repo, &at) == Some(true)
                    {
                        e.value["version"] = model.display_version(h).into();
                    }
                    if let Some(c) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) {
                        c.shift_remove("teambit.component/remove");
                        if c.is_empty() {
                            e.value.as_object_mut().map(|o| o.shift_remove("config"));
                        }
                    }
                    cleared = true;
                    continue;
                }
                _ => {}
            }
        }
        if crate::import::deleted_state(repo, &at) != Some(false) {
            continue;
        }
        if !released_now
            && !head
                .as_ref()
                .is_some_and(|h| *h == at || crate::import::deleted_state(repo, h) == Some(false))
        {
            continue;
        }
        if let Some(c) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) {
            c.shift_remove("teambit.component/remove");
            if c.is_empty() {
                e.value.as_object_mut().map(|o| o.shift_remove("config"));
            }
        }
        cleared = true;
    }
    // an entry another package's directory displaced (synthesize), its deletion released since (its scope's head, or
    // its soft tag, records it): done - dropped, so that package is new and the release goes on
    let before = bitmap.displaced.len();
    bitmap.displaced.retain(|(_, l)| {
        let Some(id) = l["id"].as_str().map(|i| ComponentId::parse_scoped(i).0) else {
            return true;
        };
        let Some(model) = ModelComponent::load(repo, &id).ok().flatten() else {
            return true;
        };
        let head = model.head().or_else(|| model.latest_tag().map(|(_, h)| h));
        let soft = l["nextVersion"]["version"]
            .as_str()
            .and_then(|n| model.resolve(n));
        ![head, soft]
            .into_iter()
            .flatten()
            .any(|h| crate::import::deleted_state(repo, &h) == Some(true))
    });
    cleared |= bitmap.displaced.len() != before;
    (settled, dropped, cleared)
}

/// Each pending recovery on main (`removed: false`) behind its head: the Versions of the first-parent history from
/// the head back to the version it's on that the local scope doesn't have, as `id@hash`.
fn recovery_history_missing(ws: &Workspace, repo: &Repository) -> Vec<String> {
    let Ok(bitmap) = ws.bitmap() else {
        return Vec::new();
    };
    if bitmap.lane_id().is_some() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for e in bitmap.entries.iter().filter(|e| {
        !e.is_new()
            && e.config()
                .and_then(|c| c.get("teambit.component/remove"))
                .is_some_and(|r| r["removed"] == false)
    }) {
        let id = e.id();
        let Some(model) = ModelComponent::load(repo, &id).ok().flatten() else {
            continue;
        };
        let (Some(at), Some(head)) = (
            model.resolve(e.version()),
            model.head().or_else(|| model.latest_tag().map(|(_, h)| h)),
        ) else {
            continue;
        };
        let Ok(graph) = crate::heads::VersionGraph::load(repo, &id) else {
            continue;
        };
        let mut h = head;
        for _ in 0..10_000 {
            if h == at {
                break;
            }
            if !repo.has(&h) {
                out.push(format!("{id}@{h}"));
            }
            match graph.parents_of(&h).ok().and_then(|p| p.into_iter().next()) {
                Some(p) => h = p,
                None => break,
            }
        }
    }
    out
}

/// Whether a live version (not a deletion) is in the first-parent history strictly between `head` and `at`: None
/// when that history doesn't reach `at` (or can't be read).
fn live_between(repo: &Repository, id: &ComponentId, head: &str, at: &str) -> Option<bool> {
    let graph = crate::heads::VersionGraph::load(repo, id).ok()?;
    let mut live = false;
    let mut h = graph.parents_of(head).ok()?.into_iter().next()?;
    for _ in 0..10_000 {
        if h == at {
            return Some(live);
        }
        // (a Version the local scope doesn't have: unsure)
        live |= !crate::import::deleted_state(repo, &h)?;
        h = graph.parents_of(&h).ok()?.into_iter().next()?;
    }
    None
}

/// Whether the Version `hash` has the files of the package at `root_dir`: as they are now, or as one of the last
/// commits touching it had them (changed since its release). Each of the Version's files, by its Source hash.
/// Whether the package at `root_dir` has exactly the files of the Version `hash` as they are now (none missing,
/// none changed - by each file's Source hash).
pub fn files_match_version(
    root: &std::path::Path,
    root_dir: &str,
    repo: &Repository,
    hash: &str,
) -> bool {
    let Some(files) = Version::load(repo, hash).ok().flatten().map(|v| v.files()) else {
        return false;
    };
    let source = |raw: Vec<u8>, rel: &str| {
        RawObject::source(crate::workspace::files::contents_for_versioning(
            root_dir,
            rel,
            normalize_eol(raw),
        ))
        .hash
    };
    let dir = |rel: &str| {
        if root_dir.is_empty() || root_dir == "." {
            rel.to_string()
        } else {
            format!("{root_dir}/{rel}")
        }
    };
    !files.is_empty()
        && files.iter().all(|f| {
            std::fs::read(root.join(dir(&f.relative_path)))
                .is_ok_and(|raw| source(raw, &f.relative_path) == f.hash)
        })
}

/// Whether the main file of the Version `hash` is at the package at `root_dir`, as the Version has it (by its Source
/// hash).
pub fn main_file_matches_version(
    root: &std::path::Path,
    root_dir: &str,
    repo: &Repository,
    hash: &str,
) -> bool {
    let Some(v) = Version::load(repo, hash).ok().flatten() else {
        return false;
    };
    let Some(main) = v.main_file().map(String::from) else {
        return false;
    };
    let source = |raw: Vec<u8>, rel: &str| {
        RawObject::source(crate::workspace::files::contents_for_versioning(
            root_dir,
            rel,
            normalize_eol(raw),
        ))
        .hash
    };
    let dir = |rel: &str| {
        if root_dir.is_empty() || root_dir == "." {
            rel.to_string()
        } else {
            format!("{root_dir}/{rel}")
        }
    };
    v.files()
        .iter()
        .filter(|f| f.relative_path == main)
        .any(|f| {
            std::fs::read(root.join(dir(&f.relative_path)))
                .is_ok_and(|raw| source(raw, &f.relative_path) == f.hash)
        })
}

pub(crate) fn released_files_match(
    root: &std::path::Path,
    root_dir: &str,
    repo: &Repository,
    hash: &str,
) -> bool {
    let Some(files) = Version::load(repo, hash).ok().flatten().map(|v| v.files()) else {
        return false;
    };
    if files.is_empty() {
        return false;
    }
    let source = |raw: Vec<u8>, rel: &str| {
        RawObject::source(crate::workspace::files::contents_for_versioning(
            root_dir,
            rel,
            normalize_eol(raw),
        ))
        .hash
    };
    let dir = |rel: &str| {
        if root_dir.is_empty() || root_dir == "." {
            rel.to_string()
        } else {
            format!("{root_dir}/{rel}")
        }
    };
    if files.iter().all(|f| {
        std::fs::read(root.join(dir(&f.relative_path)))
            .is_ok_and(|raw| source(raw, &f.relative_path) == f.hash)
    }) {
        return true;
    }
    let git = |args: &[&str]| -> Option<Vec<u8>> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let Some(log) = git(&["log", "-n", "10", "--format=%H", "--", root_dir]) else {
        return false;
    };
    String::from_utf8_lossy(&log).lines().any(|c| {
        files.iter().all(|f| {
            git(&["show", &format!("{c}:./{}", dir(&f.relative_path))])
                .is_some_and(|raw| source(raw, &f.relative_path) == f.hash)
        })
    })
}

pub fn snap(ws: &Workspace, message: &str, only: &[String]) -> Result<SnapReport> {
    make_versions(ws, message, only, None, None, false)
}

/// `snap` with legacy's `--ignore-issues`: issue names (comma separated, legacy's IssuesClasses keys) or "*"
pub fn snap_ignoring(
    ws: &Workspace,
    message: &str,
    only: &[String],
    ignore_issues: Option<&str>,
) -> Result<SnapReport> {
    make_versions(ws, message, only, None, ignore_issues, false)
}

/// `snap`, with `--unmodified` (every matching component, changed or not: a new snap of the same files) and
/// `--ignore-issues`.
pub fn snap_with(
    ws: &Workspace,
    message: &str,
    only: &[String],
    ignore_issues: Option<&str>,
    unmodified: bool,
) -> Result<SnapReport> {
    make_versions(ws, message, only, None, ignore_issues, unmodified)
}

/// A snap that leaves the head where it is: the new version becomes the detached head (lane merge --detach-head).
pub fn snap_detached(ws: &Workspace, message: &str, only: &[String]) -> Result<SnapReport> {
    snap_detached_with(ws, message, only, None, false)
}

/// `snap --detach-head`: the snap goes on the version the workspace has; the head stays (legacy detachedHeads).
pub fn snap_detached_with(
    ws: &Workspace,
    message: &str,
    only: &[String],
    ignore_issues: Option<&str>,
    unmodified: bool,
) -> Result<SnapReport> {
    DETACH.with(|d| d.set(true));
    let r = make_versions(ws, message, only, None, ignore_issues, unmodified);
    DETACH.with(|d| d.set(false));
    r
}

thread_local! {
    /// set by snap_detached for its make_versions call
    static DETACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `snap --skip-auto-snap`: the dependents aren't snapped along
    static SKIP_AUTO_SNAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A pull request's snap (`ci pr`, the release pull request's mode): the components in `leave_out` - the branch
/// doesn't change them since it forked from its base - aren't snapped for a change of their dependencies or config
/// alone (main's, which its release takes care of), only as dependents of what the branch changes. One whose files
/// differ from the version it's on, a new one or a deletion is snapped anyway. `keep_dependency_updates`:
/// the branch changed the workspace's dependencies (a root manifest or lockfile): nothing is left out. Returns the
/// report and the components it left out.
pub fn snap_leaving_out(
    ws: &Workspace,
    message: &str,
    leave_out: &std::collections::HashSet<ComponentId>,
    keep_dependency_updates: bool,
) -> Result<(SnapReport, Vec<ComponentId>)> {
    LEAVE_OUT
        .with(|l| *l.borrow_mut() = Some((leave_out.clone(), keep_dependency_updates, Vec::new())));
    let r = make_versions(ws, message, &[], None, None, false);
    let left = LEAVE_OUT
        .with(|l| l.borrow_mut().take())
        .map(|(_, _, left)| left)
        .unwrap_or_default();
    Ok((r?, left))
}

thread_local! {
    /// set by snap_leaving_out for its make_versions call: (left out, keep dependency updates, the ones it did)
    static LEAVE_OUT: std::cell::RefCell<Option<(std::collections::HashSet<ComponentId>, bool, Vec<ComponentId>)>> = const { std::cell::RefCell::new(None) };
}

/// `snap --skip-auto-snap` (legacy): the snapped components' dependents in the workspace aren't snapped along.
pub fn snap_skipping_auto(
    ws: &Workspace,
    message: &str,
    only: &[String],
    ignore_issues: Option<&str>,
    unmodified: bool,
) -> Result<SnapReport> {
    SKIP_AUTO_SNAP.with(|d| d.set(true));
    let r = make_versions(ws, message, only, None, ignore_issues, unmodified);
    SKIP_AUTO_SNAP.with(|d| d.set(false));
    r
}

/// `bitx tag`: like snap, on main, with semver names. `only` takes ids, names and patterns, each
/// optionally with the version to tag (`ui/button@2.0.0`).
pub fn tag(ws: &Workspace, message: &str, only: &[String], opts: &TagOpts) -> Result<SnapReport> {
    validate_tag_opts(opts)?;
    for o in only {
        if let Some((_, v)) = o.rsplit_once('@').filter(|(id, _)| !id.is_empty()) {
            validate_version(v)?;
        }
    }
    // a soft tag a release PR's CI already released (the lock isn't committed back): settled first, so it isn't
    // tagged a second time
    // (manifest mode: a release pull request's soft tags. A .bitmap workspace's soft tags are legacy's: never settled)
    if let Ok(settled) = if ws.is_manifest_mode() {
        settle_soft_tags(ws, Some(&crate::remote::Remote::new()))
    } else {
        Ok(Vec::new())
    } {
        for (id, v) in settled {
            crate::progress::log(&format!(
                "tag: {id}@{v} is already released: its soft tag is settled"
            ));
        }
    }
    make_versions(ws, message, only, Some(opts), None, false)
}

/// [`settle_released_soft_tags`], after fetching the objects of each component whose soft tag's exact version
/// the local scope doesn't have (with a remote; the fetch failing settles what's local).
pub fn settle_soft_tags(
    ws: &Workspace,
    remote: Option<&crate::remote::Remote>,
) -> Result<Vec<(ComponentId, String)>> {
    Ok(settle_soft_tags_checked(ws, remote)?.0)
}

/// [`settle_soft_tags`], and whether every lookup the remote was asked for answered (a component it doesn't have is
/// an answer; unreachable, refused or timed out isn't).
pub fn settle_soft_tags_checked(
    ws: &Workspace,
    remote: Option<&crate::remote::Remote>,
) -> Result<(Vec<(ComponentId, String)>, bool)> {
    if !ws.is_manifest_mode() {
        return Ok((Vec::new(), true));
    }
    let mut answered = true;
    // (new packages' too - a first release through the release pull request - and bit.lock's soft tags of new
    // packages deleted since, which the workspace leaves out until their scope says they were released)
    let soft = |ws: &Workspace| -> Result<Vec<(ComponentId, String)>> {
        let exact = |n: Option<&serde_json::Value>| {
            n.and_then(|n| n["version"].as_str())
                .filter(|v| Semver::parse(v).is_some())
                .map(String::from)
        };
        let mut out: Vec<(ComponentId, String)> = ws
            .bitmap()?
            .entries
            .iter()
            .filter(|e| !e.id().scope.is_empty())
            .filter_map(|e| Some((e.id(), exact(e.next_version())?)))
            .collect();
        for l in crate::workspace::manifest::read_lock(&ws.root)?.values() {
            let Some((id, v)) = l["id"]
                .as_str()
                .map(|i| ComponentId::parse_scoped(i).0)
                .filter(|i| !i.scope.is_empty())
                .zip(exact(l.get("nextVersion")))
            else {
                continue;
            };
            if !out.iter().any(|(i, _)| *i == id) {
                out.push((id, v));
            }
        }
        Ok(out)
    };
    // what the local scope has of the soft tag's version: (the model has the tag, its Version object is local)
    let local = |repo: &Repository, id: &ComponentId, v: &str| -> (bool, bool) {
        match ModelComponent::load(repo, id)
            .ok()
            .flatten()
            .and_then(|m| m.tags().into_iter().find(|(t, _)| t == v).map(|(_, h)| h))
        {
            Some(h) => (true, repo.has(&h)),
            None => (false, false),
        }
    };
    if let Some(remote) = remote {
        let opts = || crate::import::ImportOptions {
            objects_only: true,
            missing: Some(Default::default()),
            ..Default::default()
        };
        // the models without the tag (it may be released since), then the Version objects of the released ones
        let repo = Repository::open(&ws.scope_path)?;
        let mut models: Vec<String> = soft(ws)?
            .into_iter()
            .filter(|(id, v)| !local(&repo, id, v).0)
            .map(|(id, _)| id.to_string())
            .collect();
        // (and pending recoveries': their scope's head says whether they were released since)
        if let Some(b) = ws.bitmap().ok().filter(|b| b.lane_id().is_none()) {
            for e in b.entries.iter().filter(|e| {
                !e.is_new()
                    && !e.id().scope.is_empty()
                    && e.config()
                        .and_then(|c| c.get("teambit.component/remove"))
                        .is_some_and(|r| r["removed"] == false)
            }) {
                if !models.contains(&e.id().to_string()) {
                    models.push(e.id().to_string());
                }
            }
        }
        if !models.is_empty() {
            if let Err(e) = crate::import::import(ws, remote, &models, &opts()) {
                answered = false;
                crate::progress::log(&format!(
                    "tag: looking up whether the soft tags of {} are released: {e:#}",
                    models.join(", ")
                ));
            }
        }
        let repo = Repository::open(&ws.scope_path)?;
        let mut versions: Vec<String> = soft(ws)?
            .into_iter()
            .filter(|(id, v)| local(&repo, id, v) == (true, false))
            .map(|(id, v)| format!("{id}@{v}"))
            .collect();
        // a pending recovery behind its head: the Versions between them, which say whether it was released since
        // (the settle doesn't guess from Versions it doesn't have)
        versions.extend(recovery_history_missing(ws, &repo));
        if !versions.is_empty() {
            if let Err(e) = crate::import::import(ws, remote, &versions, &opts()) {
                answered = false;
                crate::progress::log(&format!(
                    "tag: fetching the released versions {}: {e:#}",
                    versions.join(", ")
                ));
            }
        }
    }
    Ok((settle_released_soft_tags(ws)?, answered))
}

/// Legacy's NewerVersionFound: each (component, the version the workspace has, the local head as a tag or hash).
fn newer_version_found(newer: &[(ComponentId, String, String)]) -> String {
    let each: Vec<String> = newer
        .iter()
        .map(|(id, current, latest)| {
            format!(
                "unable to tag {id}\ncurrent version {current} is older than the latest {latest}."
            )
        })
        .collect();
    format!("{}\nuse checkout to merge latest versions with current changes. you can also tag current changes as a newer version with the --ignore-newest-version flag", each.join("\n"))
}

pub(crate) const WORKSPACE_ROOT_ASPECT: &str = "teambit.workspace/workspace-root";

fn make_versions(
    ws: &Workspace,
    message: &str,
    only: &[String],
    tagging: Option<&TagOpts>,
    ignore_issues: Option<&str>,
    snap_unmodified: bool,
) -> Result<SnapReport> {
    let ignore_issues = ignore_issues.or(tagging.and_then(|t| t.ignore_issues.as_deref()));
    let ignored = |issue: &str| {
        ignore_issues.is_some_and(|l| l.split(',').map(str::trim).any(|i| i == "*" || i == issue))
    };
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    // a soft tag only records the next version in .bitmap: allowed on a lane (legacy); a real tag isn't
    if tagging.is_some_and(|o| !o.soft) && lane_id.is_some() {
        bail!("unable to tag when checked out to a lane, please switch to main, merge the lane and then tag again");
    }
    // (the heartbeat's phases: what a long snap was doing)
    let verb = if tagging.is_some() { "tag" } else { "snap" };
    crate::progress::mark(format!("{verb}: loading the workspace status"));
    let report = compute_status(ws)?;
    // legacy loads every workspace component for a snap/tag: any whose .bitmap version the local scope lacks
    // (model or Version object) while its remote has it stops it (ComponentsPendingImport), not only the targets
    for s in report
        .components
        .iter()
        .filter(|s| s.import_pending && !s.id.scope.is_empty() && !s.version.is_empty())
    {
        crate::status::ensure_not_pending_import(&s.id, &s.version)?;
    }
    // status may have synced .bitmap with the scope: snap from what it wrote
    let mut bitmap = ws.bitmap()?;
    // manifest mode: the versions the manifests declare, a package's first tag continues from
    let bases: HashMap<ComponentId, Semver> = if tagging.is_some() && ws.is_manifest_mode() {
        crate::workspace::manifest_version::bases(&ws.root, &bitmap)
    } else {
        HashMap::new()
    };
    let lane = match &lane_id {
        Some(id) => Some(
            Lane::load(&repo, id)?
                .ok_or_else(|| anyhow!("lane {id} is missing from the local scope"))?,
        ),
        None => None,
    };

    let by_id_or_pattern = |s: &ComponentStatus, o: &str| -> bool {
        match tagging {
            None => {
                o == s.id.to_string()
                    || o == s.id.name
                    || ComponentId::parse(o).0 == s.id
                    || (o.contains(['*', '?', '{', '['])
                        && crate::models::matches_pattern(&s.id, o))
            }
            Some(_) => crate::models::matches_pattern(&s.id, o),
        }
    };
    // legacy's component patterns: ids or globs, state filters (`$new`, `$modified`, `$localOnly`, …) and `AND`
    // between terms (`$modified AND bar/*`)
    let term_matches = |s: &ComponentStatus, o: &str| -> bool {
        o.split(" AND ")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .all(|t| match t.strip_prefix('$') {
                Some(state) => match state {
                    "new" => s.is_new,
                    "modified" => s.is_modified() && !s.is_new,
                    "localOnly" => s.local_only,
                    "softTagged" => s.soft_tagged,
                    "codeModified" => s.has_own_changes() && !s.is_new,
                    _ => false,
                },
                None => by_id_or_pattern(s, t),
            })
    };
    // comma-separated terms (a union) and `!term` exclusions
    let wanted = |s: &ComponentStatus| -> bool {
        if only.is_empty() {
            return true;
        }
        let terms: Vec<&str> = only
            .iter()
            .flat_map(|o| o.split(','))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        let (excluded, included): (Vec<&str>, Vec<&str>) =
            terms.into_iter().partition(|t| t.starts_with('!'));
        (included.is_empty() || included.iter().any(|t| term_matches(s, t)))
            && !excluded.iter().any(|t| term_matches(s, &t[1..]))
    };
    // a tag pattern that matches no workspace component is a mistake, not "nothing to tag" (legacy); internal snaps
    // (merges) keep "nothing to snap"
    if tagging.is_some() && !only.is_empty() && !report.components.iter().any(|s| wanted(s)) {
        bail!("no workspace component matches {}", only.join(", "));
    }
    // what legacy tags: new and modified components and, on main, those whose head is a snap
    // (--unmodified: every component; --snapped: only the snapped ones)
    // a deletion its scope already records (its head is a deletion, at any version) is never recorded again: an old
    // entry found again isn't a second deletion to release
    // (Some(true): deleted; Some(false): its head isn't a deletion; None: the local scope can't say - its head's
    // Version isn't here - and an unknown never lets a deletion through)
    // (on a lane, the head a deletion goes on is the lane's: its state is the lane head's, when the lane has the
    // component - main's head may not even be in the local scope)
    let already_deleted = |id: &ComponentId| -> Option<bool> {
        if let Some(h) = lane.as_ref().and_then(|l| l.head_of(id)) {
            return crate::import::deleted_state(&repo, h);
        }
        let Some(model) = ModelComponent::load(&repo, id).ok().flatten() else {
            return if id.scope.is_empty() {
                Some(false)
            } else {
                None
            };
        };
        match model.head().or_else(|| model.latest_tag().map(|(_, h)| h)) {
            Some(h) => crate::import::deleted_state(&repo, &h),
            None => Some(false),
        }
    };
    let pending = |s: &ComponentStatus| -> bool {
        // a deletion to record (bitx delete), whatever else - unless it's recorded already, or that's unknown
        if s.pending_delete {
            return match already_deleted(&s.id) {
                Some(false) => true,
                Some(true) => {
                    crate::progress::log(&format!(
                        "{verb}: {} is already deleted on its scope: not deleted again",
                        s.id
                    ));
                    false
                }
                None => {
                    eprintln!(" ⚠ {}: whether it's already deleted on its scope is unknown (its head isn't in the local scope): its deletion isn't recorded - run \"{BIT} import\" and {verb} again", s.id);
                    false
                }
            };
        }
        match tagging {
            None => snap_unmodified || s.is_new || s.is_modified(),
            // --persist: what the soft tag recorded, modified or not
            Some(o) if o.persist => s.soft_tagged,
            Some(o) => {
                let snapped = s.snapped_head.is_some() && !s.local_only;
                if o.snapped {
                    snapped
                } else {
                    o.unmodified || s.is_new || s.is_modified() || snapped
                }
            }
        }
    };
    let skipped = Vec::new();
    let mut candidates: Vec<&ComponentStatus> = Vec::new();
    for s in report.components.iter().filter(|s| wanted(s)) {
        if pending(s) {
            candidates.push(s);
        }
    }
    // a pull request's components its branch doesn't change: left out (snap_leaving_out) - a deletion or a
    // recovery is the branch's own, never left out
    LEAVE_OUT.with(|l| {
        if let Some((leave, keep_deps, left)) = l.borrow_mut().as_mut() {
            candidates.retain(|c| {
                // (whenever unsure, snapped: files that differ from the version it's on - main's released head, or
                // the lane's - are snapped whatever git says, so no lane keeps files that aren't the branch's)
                // (a recovery in `leave` is main's, pending its release: the branch's own changed its bit.lock entry)
                let out = leave.contains(&c.id)
                    && !c.pending_delete
                    && !c.is_new
                    && !c.files_modified()
                    && !*keep_deps;
                if out {
                    left.push(c.id.clone());
                }
                !out
            });
        }
    });
    // manifest mode, nothing named: a package with no files to version (all of them ignored - a fixture a test
    // generates) isn't one of the repo's to version - skipped, said
    if ws.is_manifest_mode() && only.is_empty() {
        let empty: Vec<String> = candidates
            .iter()
            .filter(|c| c.ignored_dir || c.no_files)
            .map(|c| c.id.to_string())
            .collect();
        if !empty.is_empty() {
            crate::progress::step(
                format!(
                    "skipped {} package{} with no files to version (all ignored): {}",
                    empty.len(),
                    if empty.len() == 1 { "" } else { "s" },
                    empty.join(", ")
                ),
                None,
            );
            candidates.retain(|c| !(c.ignored_dir || c.no_files));
        }
    }
    // an invalid component (no files left, its main file gone) can't be versioned (legacy refuses)
    let invalid: Vec<String> = candidates
        .iter()
        .filter(|c| c.is_invalid() && !c.pending_delete)
        .map(|c| c.id.to_string())
        .collect();
    if !invalid.is_empty() {
        bail!(
            "unable to {} invalid components (see \"{BIT} status\"): {}",
            if tagging.is_some() { "tag" } else { "snap" },
            invalid.join(", ")
        );
    }
    // components a merge left (unmerged.json) are snapped too, modified or not: their merge snap (only the ones
    // asked for, when components are named)
    let mut unmerged = crate::unmerged::Unmerged::load(&repo)?;
    let mut merge_snapped: Vec<ComponentId> = Vec::new();
    for s in report
        .components
        .iter()
        .filter(|s| unmerged.entry(&s.id).is_some() && wanted(s))
    {
        if !candidates.iter().any(|c| c.id == s.id) {
            candidates.push(s);
        }
    }
    if candidates.is_empty() {
        return Ok(SnapReport {
            snapped: vec![],
            lane: lane_id,
            skipped,
            manifests: vec![],
            notes: vec![],
        });
    }
    // a package in a directory bit.lock tracks another component in, whose deletion isn't released yet (or a live
    // one it replaced): never versioned silently as either - left out, said, with the ways out; the rest goes on
    let mut displaced_out = Vec::new();
    candidates.retain(|c| {
        let Some(e) = bitmap.entries.iter().find(|e| e.id() == c.id) else { return true };
        let Some((_, l)) = bitmap.displaced.iter().find(|(p, _)| p == e.root_dir()) else { return true };
        let other = l["id"].as_str().unwrap_or("another component");
        displaced_out.push((c.id.clone(), format!("left out: {} holds this package while bit.lock tracks {other} there (deleted, its deletion not released yet; or replaced) - move it to a directory of its own, or if it's {other} renamed, put its old name back and run \"{BIT} rename\"", e.root_dir())));
        false
    });
    for (id, why) in &displaced_out {
        eprintln!(" ⚠ {id}: {why}");
    }
    // a tag of a package whose name isn't its tracked component's, when the local scope can't tell whether it's the
    // same one (a fresh clone): refused until an import says
    if tagging.is_some() {
        for c in &candidates {
            let Some(e) = bitmap.entries.iter().find(|e| e.id() == c.id) else {
                continue;
            };
            if bitmap.unsure_packages.iter().any(|p| p == e.root_dir()) {
                bail!("{}: its package.json names another package than {}, and the local scope can't tell whether it's the same component (its version isn't here) - run \"{BIT} import\" first, then tag again", e.root_dir(), c.id);
            }
        }
    }
    if candidates.is_empty() {
        return Ok(SnapReport {
            snapped: vec![],
            lane: lane_id,
            skipped,
            manifests: vec![],
            notes: vec![],
        });
    }
    // auto-snap: workspace components that depend (transitively) on what's snapped get new versions
    // pointing at the new snaps (legacy auto-tag), snapped after their dependencies
    let by_id: HashMap<&ComponentId, &ComponentStatus> =
        report.components.iter().map(|c| (&c.id, c)).collect();
    let explicit: std::collections::HashSet<ComponentId> =
        candidates.iter().map(|c| c.id.clone()).collect();
    let mut in_set = explicit.clone();
    // --persist: the soft tag already took the dependents along
    let skip_auto =
        tagging.is_some_and(|o| o.skip_auto_tag || o.persist) || SKIP_AUTO_SNAP.with(|d| d.get());
    // each component's dependency-resolver config as its version recorded it, read once (not per dependency and round)
    let stored_cfgs: std::cell::RefCell<HashMap<ComponentId, Option<Value>>> = Default::default();
    while !skip_auto {
        let mut grew = false;
        for c in &report.components {
            if in_set.contains(&c.id) || c.is_new || c.local_only || c.version.is_empty() {
                continue;
            }
            // a dependency the component pins to a version in its own config (`deps set comp2@0.0.1`) doesn't take it
            // along: it keeps that version (legacy)
            // (the policy in .bitmap, else the one its version recorded)
            let stored_cfg = || -> Option<Value> {
                let load = || -> Option<Value> {
                    let m = ModelComponent::load(&repo, &c.id).ok().flatten()?;
                    let v = Version::load(&repo, &m.resolve(&c.version)?)
                        .ok()
                        .flatten()?;
                    v.value["extensions"]
                        .as_array()?
                        .iter()
                        .find(|e| {
                            ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT)
                        })
                        .map(|e| e["config"].clone())
                };
                stored_cfgs
                    .borrow_mut()
                    .entry(c.id.clone())
                    .or_insert_with(load)
                    .clone()
            };
            let pinned = |d: &ComponentId| -> bool {
                let pkg = crate::deps::detect::component_package_name(d);
                let pins = |dr: &Value| {
                    ["dependencies", "devDependencies", "peerDependencies"]
                        .iter()
                        .any(|f| {
                            let v = &dr["policy"][*f][&pkg];
                            v.as_str()
                                .or(v["version"].as_str())
                                .is_some_and(|v| v != "-" && v != "+")
                        })
                };
                bitmap
                    .entries
                    .iter()
                    .find(|e| e.id() == c.id)
                    .and_then(|e| e.config())
                    .and_then(|cfg| cfg.get(crate::fs_version::DEP_RESOLVER_ASPECT))
                    .is_some_and(pins)
                    || stored_cfg().is_some_and(|dr| pins(&dr))
            };
            if c.fs_component_deps
                .iter()
                .any(|d| in_set.contains(d) && !pinned(d))
            {
                in_set.insert(c.id.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    // the workspace-root component tracks the workspace's map: when it's modified (a new member changed the map,
    // a root file changed), snapping any member snaps the root along (legacy), as an auto-versioned component
    let root_id: Option<ComponentId> = bitmap
        .entries
        .iter()
        .find(|e| e.is_workspace_root())
        .map(|e| e.id());
    if let Some(rs) = root_id.as_ref().and_then(|r| by_id.get(r)) {
        if !in_set.is_empty()
            && !in_set.contains(&rs.id)
            && !rs.pending_delete
            && (rs.is_new || rs.is_modified())
        {
            in_set.insert(rs.id.clone());
        }
    }
    let mut order: Vec<&ComponentStatus> = Vec::new();
    let mut placed: std::collections::HashSet<ComponentId> = std::collections::HashSet::new();
    while placed.len() < in_set.len() {
        let before = placed.len();
        let mut ids: Vec<&ComponentId> = in_set.iter().filter(|i| !placed.contains(*i)).collect();
        ids.sort();
        for id in ids {
            let st = by_id[id];
            if st
                .fs_component_deps
                .iter()
                .all(|d| !in_set.contains(d) || placed.contains(d) || d == id)
            {
                placed.insert(id.clone());
                order.push(st);
            }
        }
        if placed.len() == before {
            // a cycle: snap the rest in id order
            let mut rest: Vec<&ComponentId> =
                in_set.iter().filter(|i| !placed.contains(*i)).collect();
            rest.sort();
            for id in rest {
                placed.insert(id.clone());
                order.push(by_id[id]);
            }
        }
    }

    // a new workspace component that a versioned one depends on (as a dependency or as an aspect) must be versioned
    // along (legacy throwWhenDepNotIncluded)
    for c in order.iter().filter(|c| !c.pending_delete) {
        let aspect_deps = c.issues.extensions.iter().filter_map(|(n, _, _)| {
            by_id
                .keys()
                .find(|k| k.to_string() == *n)
                .map(|k| (*k).clone())
        });
        for d in c.fs_component_deps.iter().cloned().chain(aspect_deps) {
            if d != c.id && !in_set.contains(&d) && by_id.get(&d).is_some_and(|s| s.is_new) {
                bail!("fatal: \"{}\" has a dependency \"{d}\".\nthis dependency was not included in the tag command.", c.id);
            }
        }
    }

    // like legacy: components with blocking issues (missing packages, relative imports, …) aren't snapped
    // (but the ones `--ignore-issues` names)
    let blocked: Vec<(ComponentId, Vec<(&'static str, Vec<String>)>)> = order
        .iter()
        .map(|c| {
            (
                c.id.clone(),
                c.issue_list()
                    .into_iter()
                    .filter(|(t, _)| !ignored(t))
                    .collect::<Vec<_>>(),
            )
        })
        .filter(|(_, issues)| !issues.is_empty())
        .collect();
    if !blocked.is_empty() {
        bail!("{}", blocking_issues_message(&blocked));
    }

    // a tag of a component whose local head is newer than the version the workspace has (another workspace exported a
    // newer version, imported here without a checkout) is refused before anything is computed, all of them in one
    // message: legacy's checkForNewerVersions (NewerVersionFound). --ignore-newest-version and --detach-head tag anyway
    // (on the old version: the head moves, or stays as the detached head). A snap is refused per component below (legacy addVersion), its own message
    // (--detach-head counts as --ignore-newest-version: snapping.main.runtime's tag sets
    // `ignoreNewestVersion = ignoreNewestVersion || detachHead || overrideHead`; a soft tag on a lane compares with the
    // lane's head - getHeadRegardlessOfLane - and a model without a head with its latest version)
    if tagging.is_some_and(|o| !o.ignore_newest && !o.detach_head) && !DETACH.with(|d| d.get()) {
        let mut newer: Vec<(ComponentId, String, String)> = Vec::new();
        for s in &order {
            let Some(entry) = bitmap.entries.iter().find(|e| e.id() == s.id) else {
                continue;
            };
            if entry.is_new() || entry.version().is_empty() {
                continue;
            }
            let Some(model) = ModelComponent::load(&repo, &s.id)? else {
                continue;
            };
            // (no tags yet: legacy's check doesn't apply - `listVersions()` is the tags)
            if model.tags().is_empty() {
                continue;
            }
            let lane_head = lane.as_ref().and_then(|l| l.head_of(&s.id).cloned());
            let Some(head) = lane_head
                .or_else(|| model.head())
                .or_else(|| model.latest_tag().map(|(_, h)| h))
            else {
                continue;
            };
            let latest = model.display_version(&head);
            if latest != entry.version()
                && model.resolve(entry.version()).as_deref() != Some(head.as_str())
            {
                newer.push((s.id.clone(), entry.version().to_string(), latest));
            }
        }
        if !newer.is_empty() {
            bail!("{}", newer_version_found(&newer));
        }
    }

    // --soft: what would be tagged, recorded in .bitmap (`nextVersion`, like legacy's
    // updateNextVersionOnBitmap): the release type or exact version, the message and author; no versions
    if let Some(o) = tagging.filter(|o| o.soft) {
        let who = Identity::load(&ws.root);
        let mut soft = Vec::new();
        for s in &order {
            let explicit_one = explicit.contains(&s.id);
            // --versions-file: its entry for the component, else its DEFAULT
            let from_file = o.versions.as_ref().and_then(|m| {
                m.get(&s.id.to_string())
                    .or_else(|| m.get("DEFAULT"))
                    .or_else(|| m.get("default"))
                    .cloned()
            });
            let version = if let Some(v) = from_file {
                v
            } else if explicit_one {
                let on_id = only
                    .iter()
                    .filter(|x| crate::models::matches_pattern(&s.id, x))
                    .find_map(|x| {
                        x.rsplit_once('@')
                            .filter(|(i, _)| !i.is_empty())
                            .map(|(_, v)| v.to_string())
                    });
                on_id.or_else(|| o.exact.clone()).unwrap_or_else(|| {
                    o.release_of(
                        &s.id,
                        ModelComponent::load(&repo, &s.id).ok().flatten().as_ref(),
                        bases.get(&s.id),
                    )
                })
            } else {
                o.auto_release_of(
                    &s.id,
                    ModelComponent::load(&repo, &s.id).ok().flatten().as_ref(),
                    bases.get(&s.id),
                )
            };
            // manifest mode: the exact version, as the tag would make it (a release PR shows the numbers, and the
            // manifests carry them); bitmap mode records the release type, as legacy does
            let version = if ws.is_manifest_mode() && Semver::parse(&version).is_none() {
                version_to_add(
                    ModelComponent::load(&repo, &s.id).ok().flatten().as_ref(),
                    &s.id,
                    &version,
                    None,
                    o.increment_by,
                    o.pre_id.as_deref(),
                    bases.get(&s.id),
                )?
            } else {
                version
            };
            let mut nv = json!({ "version": version, "message": message });
            if let Some(u) = &who.username {
                nv["username"] = u.clone().into();
            }
            if let Some(e) = &who.email {
                nv["email"] = e.clone().into();
            }
            if let Some(p) = &o.pre_id {
                nv["preRelease"] = p.clone().into();
            }
            let mut previous_version = String::new();
            for be in bitmap.entries.iter_mut().filter(|e| e.id() == s.id) {
                previous_version = be.version().to_string();
                be.value["nextVersion"] = nv.clone();
            }
            soft.push(Snapped {
                id: s.id.clone(),
                hash: String::new(),
                tag: Some(version),
                previous: String::new(),
                previous_version,
                files_changed: s.file_changes.len(),
                auto: !explicit_one,
                removed: s.pending_delete,
            });
        }
        ws.write_bitmap(&bitmap)?;
        // manifest mode: the versions written where the packages declare theirs (and the pins on them), as the tag
        // will - so the files already say what persisting releases
        let mut manifests = Vec::new();
        let mut notes = Vec::new();
        if ws.is_manifest_mode() {
            let planned: Vec<(ComponentId, String)> = soft
                .iter()
                .filter_map(|x| Some((x.id.clone(), x.tag.clone()?)))
                .filter(|(_, v)| Semver::parse(v).is_some())
                .collect();
            let written = crate::workspace::manifest_version::write(&ws.root, &bitmap, &planned)?;
            for (path, content) in &written.files {
                std::fs::write(path, content)?;
                manifests.push(
                    path.strip_prefix(&ws.root)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
            notes = written.notes;
        }
        return Ok(SnapReport {
            snapped: soft,
            lane: lane_id,
            skipped,
            manifests,
            notes,
        });
    }

    // each snapped component's .bitmap entry before the snap (staged-config keeps it for reset)
    let entries_before: HashMap<ComponentId, Value> = bitmap
        .entries
        .iter()
        .map(|e| (e.id(), e.value.clone()))
        .collect();
    let who = Identity::load(&ws.root);
    let mut ctx =
        crate::fs_version::WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    // every graph node of this snap, interned: big components have tens of thousands of edges, and the same
    // nodes appear in every component's graph
    let mut nodes = Nodes::default();
    let mut remote: Option<crate::remote::Remote> = None;
    // dependencies' objects fetched from their scopes (in memory, like legacy) and their flattened data,
    // shared by every component of this snap
    let mut fetched: HashMap<String, RawObject> = HashMap::new();
    // dependency versions found present (local or fetched) by `prefetch_versions`
    let mut present_versions: std::collections::HashSet<(ComponentId, String)> =
        std::collections::HashSet::new();
    // scopes this snap couldn't reach and versions no scope had: not asked again by the next dependent's round
    let mut fetch_memo = FetchMemo::default();
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let batch_id = uuid::Uuid::new_v4().to_string();
    let date = now_ms();
    let mut txn = Transaction::new();
    let mut snapped = Vec::new();
    let mut lane_heads: HashMap<ComponentId, String> = lane
        .as_ref()
        .map(|l| l.components.clone())
        .unwrap_or_default();

    crate::progress::mark(format!("{verb}: computing the new versions"));
    // 1. every new version's hash up front, so dependents record their dependencies' new snaps and the
    //    versions can be built in parallel
    struct Prep<'a> {
        s: &'a ComponentStatus,
        entry: crate::workspace::BitMapEntry,
        hash: String,
        model: Option<ModelComponent>,
        parent: Option<String>,
        /// what dependents, graphs and .bitmap record: the tag, or the hash for snaps
        name: String,
        tag: Option<String>,
    }
    let t_all = std::time::Instant::now();
    if let Some(l) = &lane {
        throw_for_deps_from_another_lane(&repo, &bitmap, l, &order)?;
    }
    let mut preps: Vec<Prep> = Vec::new();
    for s in &order {
        let entry = bitmap
            .entries
            .iter()
            .find(|e| e.id() == s.id)
            .unwrap()
            .clone();
        let (model, parent) = if entry.is_new() {
            (None, None)
        } else {
            let model = ModelComponent::load(&repo, &s.id)?
                .ok_or_else(|| anyhow!("{} is missing from the local scope", s.id))?;
            let parent = model
                .resolve(entry.version())
                .ok_or_else(|| anyhow!("{}@{} not found", s.id, entry.version()))?;
            // like legacy: on main, snapping from a version that isn't the head would fork the history. On a lane
            // the snap's parent is the version the workspace has, whatever the lane's head (legacy addVersion: a
            // head `bit import` moved ahead leaves the component merge-pending)
            let head = match &lane {
                Some(_) => None,
                None => model.head(),
            };
            // (-I: a hotfix tag on top of an older version)
            // (a resolved unrelated merge snaps on top of the history main knows, whatever the workspace was on)
            let resolving_unrelated = unmerged
                .entry(&s.id)
                .is_some_and(|e| e.get("unrelated").is_some_and(|u| !u.is_null()));
            // (legacy ModelComponent.addVersion's error, word for word: the version .bitmap has, the head's hash)
            if let Some(head) = head.filter(|h| {
                *h != parent
                    && !resolving_unrelated
                    && !tagging.is_some_and(|o| o.ignore_newest || o.detach_head)
                    && !DETACH.with(|d| d.get())
            }) {
                bail!(
                    "unable to add a new version for \"{}\" on main.\nthis version started from an older version ({}), and not from the head ({head}).\nplease run \"{BIT} checkout head\" to be up to date, then snap/tag your changes.\nif this is done intentionally, you can use --detach-head (or --override-head if available), but make sure you understand the implications as this is an experimental feature that may not be fully stable.",
                    s.id,
                    entry.version()
                );
            }
            (Some(model), Some(parent))
        };
        let hash = random_hash();
        let tag = match tagging {
            None => None,
            // --persist: the version the soft tag recorded (an exact version, or a release type)
            Some(o) if o.persist => {
                let nv = entry.next_version().cloned().unwrap_or(Value::Null);
                let recorded = nv["version"].as_str().unwrap_or("patch").to_string();
                let (release, exact) = if Semver::parse(&recorded).is_some() {
                    (o.release.clone(), Some(recorded))
                } else {
                    (recorded, None)
                };
                Some(version_to_add(
                    model.as_ref(),
                    &s.id,
                    &release,
                    exact.as_deref(),
                    1,
                    nv["preRelease"].as_str(),
                    bases.get(&s.id),
                )?)
            }
            // --versions-file: every component tagged has its version there
            // (its DEFAULT entry for the rest: a release type or an exact version)
            Some(o) if o.versions.is_some() => {
                let m = o.versions.as_ref().unwrap();
                let v = m
                    .get(&s.id.to_string())
                    .or_else(|| m.get("DEFAULT"))
                    .or_else(|| m.get("default"))
                    .ok_or_else(|| anyhow!("tag-data is missing for {}", s.id))?;
                Some(if Semver::parse(v).is_some() {
                    version_to_add(
                        model.as_ref(),
                        &s.id,
                        &o.release,
                        Some(v),
                        1,
                        None,
                        bases.get(&s.id),
                    )?
                } else {
                    version_to_add(model.as_ref(), &s.id, v, None, 1, None, bases.get(&s.id))?
                })
            }
            Some(o) => Some(if explicit.contains(&s.id) {
                // a version given on the id (`foo@1.0.0`) wins over --ver and the release type
                let on_id = only
                    .iter()
                    .filter(|x| crate::models::matches_pattern(&s.id, x))
                    .find_map(|x| {
                        x.rsplit_once('@')
                            .filter(|(i, _)| !i.is_empty())
                            .map(|(_, v)| v.to_string())
                    });
                version_to_add(
                    model.as_ref(),
                    &s.id,
                    &o.release_of(&s.id, model.as_ref(), bases.get(&s.id)),
                    on_id.as_deref().or(o.exact.as_deref()),
                    o.increment_by,
                    o.pre_id.as_deref(),
                    bases.get(&s.id),
                )?
            } else {
                // auto-tagged dependents: patch, unless told otherwise, tagging a pre-release, or their API changed
                // through their dependencies (`releases`)
                let release = o.auto_release_of(&s.id, model.as_ref(), bases.get(&s.id));
                version_to_add(
                    model.as_ref(),
                    &s.id,
                    &release,
                    None,
                    o.increment_by,
                    o.pre_id.as_deref(),
                    bases.get(&s.id),
                )?
            }),
        };
        let name = tag.clone().unwrap_or_else(|| hash.clone());
        preps.push(Prep {
            s,
            entry,
            hash,
            model,
            parent,
            name,
            tag,
        });
    }
    for p in &preps {
        if let Some(c) = ctx.components.get_mut(&p.s.id) {
            c.0 = p.name.clone();
        }
    }
    // the root every member is versioned in: `scope/root@version`, at the version the root gets in this snap
    // (or the one checked out); none when the workspace has no root component, or a new one not snapped here
    let root_pointer: Option<String> = root_id.as_ref().and_then(|r| {
        let version = preps
            .iter()
            .find(|p| &p.s.id == r)
            .map(|p| p.name.clone())
            .or_else(|| {
                by_id
                    .get(r)
                    .map(|s| s.version.clone())
                    .filter(|v| !v.is_empty())
            })?;
        let full = by_id
            .get(r)
            .map(|s| s.id.clone())
            .unwrap_or_else(|| r.clone());
        Some(format!("{full}@{version}"))
    });

    // what bitx install resolved: each component's package tree is recorded with its version - only when asked
    // (BITX_DEPS_GRAPH=1). Ripple installs a component from its recorded graph, and graphs of bitx's own installs
    // stopped Ripple's install of big components mid-way (its container ran out); without one Ripple resolves the
    // versions itself, as it did before graphs were recorded
    let installed = (std::env::var("BITX_DEPS_GRAPH").as_deref() == Ok("1"))
        .then(|| crate::deps_graph::InstalledGraph::load(&ws.root))
        .flatten();

    // manifest mode: the tags go into the package.json / Cargo.toml versions (and the ranges on them). Computed
    // before the files are read for the versions: a version holds its manifest with its own version in it (else
    // every package tagged would read as modified right after)
    let manifest_edits = if tagging.is_some() && ws.is_manifest_mode() {
        let tagged: Vec<(ComponentId, String)> = preps
            .iter()
            .filter_map(|p| Some((p.s.id.clone(), p.tag.clone()?)))
            .collect();
        crate::workspace::manifest_version::write(&ws.root, &bitmap, &tagged)?
    } else {
        Default::default()
    };
    let rel_key = |p: &std::path::Path| -> std::path::PathBuf {
        p.strip_prefix(&ws.root)
            .unwrap_or(p)
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect()
    };
    let edited: HashMap<std::path::PathBuf, &String> = manifest_edits
        .files
        .iter()
        .map(|(p, c)| (rel_key(p), c))
        .collect();

    crate::progress::mark(format!("{verb}: reading the versions' files and config"));
    // 2. the versions, in parallel: files as Sources (sorted by path like legacy) and every field legacy
    //    recomputes from the filesystem. A new component's first Version starts from the workspace's config
    struct BuiltVersion {
        v: Value,
        base: Version,
        sources: Vec<RawObject>,
        files: usize,
    }
    let built: Vec<BuiltVersion> = {
        use rayon::prelude::*;
        preps
            .par_iter()
            .map(|p| -> Result<BuiltVersion> {
                // a deletion: the version it's on, with the removal recorded (its files are gone from the workspace)
                if p.s.pending_delete {
                    let parent = p.parent.as_ref().ok_or_else(|| anyhow!("{} has no version to delete from", p.s.id))?;
                    let base = Version::load(&repo, parent)?.ok_or_else(|| anyhow!("Version {parent} of {} is missing", p.s.id))?;
                    let mut v = base.value.clone();
                    crate::env_aspects::keep_env_package_json(&mut v);
                    let cfg = p.entry.config().and_then(|c| c.get("teambit.component/remove").cloned()).unwrap_or_else(|| json!({ "removed": true }));
                    let exts = v["extensions"].as_array_mut().ok_or_else(|| anyhow!("Version {parent} has no extensions"))?;
                    match exts.iter_mut().find(|e| ext_id(e).as_deref() == Some("teambit.component/remove")) {
                        Some(e) => e["config"] = cfg,
                        None => exts.push(json!({ "name": "teambit.component/remove", "config": cfg, "data": {} })),
                    }
                    let files = base.value["files"].as_array().map_or(0, |f| f.len());
                    return Ok(BuiltVersion { v, base, sources: Vec::new(), files });
                }
                let base = match &p.parent {
                    None => new_component_base(&repo, &ctx, &p.entry, &ignore, &root_dirs)?,
                    Some(parent) => {
                        let mut base = Version::load(&repo, parent)?.ok_or_else(|| anyhow!("Version {parent} of {} is missing", p.s.id))?;
                        fill_env_aspects(&mut base, &repo, &ctx, &p.s.id, p.entry.main_file());
                        crate::env_aspects::keep_env_package_json(&mut base.value);
                        base
                    }
                };
                let prefix = format!("{}/", p.entry.root_dir());
                let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
                let mut files = component_files(&ignore, p.entry.root_dir(), &nested)?;
                // legacy walks breadth-first (root files, then each depth); within a depth its order follows
                // async I/O, so we sort each level for a deterministic equivalent. File order never affects hashing.
                files.sort_by(|a, b| {
                    let key = |p: &str| {
                        let depth = p.matches('/').count();
                        match p.rsplit_once('/') {
                            Some((d, n)) => (depth, d.to_string(), n.to_string()),
                            None => (0, String::new(), p.to_string()),
                        }
                    };
                    key(&a.relative_path).cmp(&key(&b.relative_path))
                });
                let old_files: HashMap<String, Value> = base.value["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["relativePath"].as_str().map(|p| (p.to_string(), f.clone())))
                    .collect();
                let mut file_entries = Vec::new();
                let mut hashes = std::collections::BTreeMap::new();
                let mut sources = Vec::new();
                for f in &files {
                    let raw = match edited.get(&rel_key(&f.abs)) {
                        Some(c) => c.as_bytes().to_vec(),
                        None => std::fs::read(&f.abs)?,
                    };
                    let src = RawObject::source(crate::workspace::files::contents_for_versioning(p.entry.root_dir(), &f.relative_path, normalize_eol(raw)));
                    hashes.insert(f.relative_path.clone(), src.hash.clone());
                    let name = f.relative_path.rsplit('/').next().unwrap_or(&f.relative_path).to_string();
                    let test = old_files.get(&f.relative_path).and_then(|o| o["test"].as_bool()).unwrap_or(false);
                    file_entries.push(json!({ "file": src.hash, "relativePath": f.relative_path, "name": name, "test": test }));
                    sources.push(src);
                }
                let built = crate::version_builder::build(&ctx, &p.entry, &files, &hashes, &base, file_entries)?;
                let mut v = built.value;
                align_env_data(&mut v, &repo, &ctx, &p.s.id, p.entry.main_file(), built.issues.env.as_deref());
                // the resolved package tree (legacy dependenciesGraphRef): computed below, once every version is built
                v.as_object_mut().unwrap().shift_remove("dependenciesGraphRef");
                Ok(BuiltVersion { v, base, sources, files: files.len() })
            })
            .collect::<Result<Vec<_>>>()?
    };
    crate::progress::mark(format!("{verb}: extracting code docs"));
    // code docs (legacy's `docs`): changed non-test files re-extracted by legacy's own parser from the installed
    // Bit runtime, in env hosts working through the snap's files together (a file parsed before is taken from the
    // workspace's docs cache); unchanged files keep the previous version's docs (legacy's docs cache does the same).
    // Without the runtime, the previous docs stay.
    let mut built = built;
    // the resolved package trees (legacy dependenciesGraphRef), complete: each component's packages, its component
    // dependencies' trees (workspace ones as injected packages, at the version this snap gives them) and its env's
    // root - from what bitx install resolved, shared by every component of the snap
    if let Some(mut g) = installed {
        let t = std::time::Instant::now();
        let in_batch: HashMap<ComponentId, usize> = preps
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.s.pending_delete)
            .map(|(i, p)| (p.s.id.clone(), i))
            .collect();
        let entries: Vec<&crate::workspace::BitMapEntry> = bitmap
            .entries
            .iter()
            .filter(|e| e.root_dir() != "." && e.is_available_on_current_lane())
            .collect();
        // every workspace component's Version: the one built here, else the one checked out
        let loaded: Vec<Option<(crate::workspace::BitMapEntry, Value, String)>> = {
            use rayon::prelude::*;
            entries
                .par_iter()
                .map(|e| {
                    let id = e.id();
                    if let Some(&i) = in_batch.get(&id) {
                        return Some(((*e).clone(), built[i].v.clone(), preps[i].name.clone()));
                    }
                    let version = e.version().to_string();
                    let m = ModelComponent::load(&repo, &id).ok()??;
                    let v = Version::load(&repo, &m.resolve(&version)?).ok()??;
                    Some(((*e).clone(), v.value, version))
                })
                .collect()
        };
        // packages stored graphs pinned that bitx's graph file has no integrity for (an install by an older bitx)
        if g.lacks_integrity() {
            use rayon::prelude::*;
            let more: Vec<(String, String)> = loaded
                .par_iter()
                .flatten()
                .filter_map(|(_, v, _)| {
                    repo.load(v["dependenciesGraphRef"].as_str()?)
                        .ok()
                        .flatten()?
                        .json_value()
                        .ok()
                })
                .flat_map_iter(|graph| {
                    graph["packages"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, p)| {
                            Some((
                                k.clone(),
                                p["resolution"]["integrity"].as_str()?.to_string(),
                            ))
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            g.add_integrity(more);
        }
        let mut env_roots: HashMap<(String, String), Vec<(String, String)>> = HashMap::new();
        let mut manifests = Vec::new();
        for (e, v, version) in loaded.into_iter().flatten() {
            let id = e.id();
            let pkg = v["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| ext_id(x).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT))
                .and_then(|x| x["data"]["packageName"].as_str().map(String::from))
                .unwrap_or_else(|| crate::deps::detect::component_package_name(&id));
            let mut m = crate::deps_graph::Manifest::from_version(
                &v,
                id,
                crate::deps_graph::graph_version(&version),
                pkg,
                e.root_dir().to_string(),
            );
            // the env's root: its package (an env that isn't a workspace or core one) and the peers it gives
            let as_version = Version {
                hash: String::new(),
                value: v,
            };
            // (a core env has no version: its built-in policy)
            if let Some((env, ver)) = crate::install::env_with_version(&as_version).or_else(|| {
                as_version
                    .env()
                    .map(|e| (e.split('@').next().unwrap_or(&e).to_string(), String::new()))
            }) {
                let root = env_roots.entry((env.clone(), ver.clone())).or_insert_with(|| {
                    // (an env whose policy can't be found: its root recorded without peers - said)
                    let mut root = crate::install::env_peers(ws, &env, &ver).unwrap_or_else(|| {
                        eprintln!(" ⚠ {env}{}'s env.jsonc couldn't be found (not installed?): the dependency graph recorded with this version has its env root without the env's peers", if ver.is_empty() { String::new() } else { format!("@{ver}") });
                        Vec::new()
                    });
                    let env_id = ComponentId::parse_scoped(&env).0;
                    if !crate::env_policy::is_core_env(&env) && !ctx.components.contains_key(&env_id) {
                        root.insert(0, (crate::deps::detect::component_package_name(&env_id), ver.clone()));
                    }
                    root
                });
                m.env_root = root.clone();
                // (legacy's pnpm lockfile: the env's root importer, `.bit_roots/<env id>` - `@<version>` for an env
                // that isn't a workspace component)
                let env_id = ComponentId::parse_scoped(&env).0;
                let dir = env.replace('/', "_");
                m.env_root_dir = Some(if ctx.components.contains_key(&env_id) || ver.is_empty() {
                    format!("node_modules/.bit_roots/{dir}")
                } else {
                    format!("node_modules/.bit_roots/{dir}@{ver}")
                });
            }
            manifests.push(m);
        }
        let package_of: HashMap<ComponentId, String> = manifests
            .iter()
            .map(|m| (m.id.clone(), m.package_name.clone()))
            .collect();
        let composer = g.composer(manifests);
        let graphs: Vec<Option<Vec<u8>>> = {
            use rayon::prelude::*;
            preps
                .par_iter()
                .map(|p| {
                    if p.s.pending_delete {
                        None
                    } else {
                        package_of.get(&p.s.id).and_then(|pkg| composer.graph(pkg))
                    }
                })
                .collect()
        };
        let n = graphs.iter().filter(|x| x.is_some()).count();
        for (b, bytes) in built.iter_mut().zip(graphs) {
            if let Some(bytes) = bytes {
                let src = RawObject::source(bytes);
                b.v["dependenciesGraphRef"] = src.hash.clone().into();
                b.sources.push(src);
            }
        }
        crate::progress::log(&format!(
            "snap: {n} dependencies graphs in {:?}",
            t.elapsed()
        ));
    }
    // crates, Python projects: each version's dependency graph, read from its language's own lock (uv.lock,
    // Cargo.lock - the tool's source of truth) - in bitx's own schema, which legacy Bit skips
    {
        let version_of: HashMap<ComponentId, String> = preps
            .iter()
            .map(|p| (p.s.id.clone(), p.name.clone()))
            .collect();
        // rootDir → the version it has after this snap (a path dependency's requirement, in a crate's recorded manifest)
        // (a vendored crate's: upstream's, from its Cargo.toml - its Bit version isn't its Cargo version)
        let vendored = crate::cargo::vendored_dirs(&ws.root);
        let dir_versions: HashMap<String, String> = bitmap
            .entries
            .iter()
            .map(|e| {
                let dir = crate::core_envs::normalize(e.root_dir());
                let v = if vendored.contains(&dir) {
                    crate::workspace::manifest_version::cargo_read(
                        &ws.root,
                        &ws.root.join(e.root_dir()),
                    )
                    .unwrap_or_default()
                } else {
                    version_of
                        .get(&e.id())
                        .cloned()
                        .unwrap_or_else(|| e.version().to_string())
                };
                (dir, v)
            })
            .collect();
        // per lock (its env, the directory it's in: a uv workspace's one, or an independent project's own)
        type LockKey = (crate::toolchain::Toolchain, std::path::PathBuf);
        let mut locks: HashMap<LockKey, Option<Value>> = HashMap::new();
        // per lock: a workspace package's lock purl → (`id@version`, its purl at that version)
        let mut components: HashMap<LockKey, HashMap<String, (String, String)>> = HashMap::new();
        // every lock the components are resolved by
        let entries: Vec<&crate::workspace::bitmap::BitMapEntry> = bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane())
            .collect();
        for e in &entries {
            let dir = ws.root.join(e.root_dir());
            let Some(env) = crate::core_envs::for_dir(&ws.root, &dir) else {
                continue;
            };
            let t = (env.toolchain(), env.lock_root(&ws.root, &dir));
            locks
                .entry(t.clone())
                .or_insert_with(|| env.lock_graph(&t.1).map(|(_, g)| g));
        }
        // each lock's workspace packages that are workspace components - also one another lock resolves (an independent
        // project's path dependency on a sibling: langchain-openai's lock has langchain-core from ../core)
        for (key, lock) in &locks {
            let Some(lock) = lock else { continue };
            for e in &entries {
                let dir = ws.root.join(e.root_dir());
                let Some(env) = crate::core_envs::for_dir(&ws.root, &dir)
                    .filter(|env| env.toolchain() == key.0)
                else {
                    continue;
                };
                let Some(name) = env.lock_name(&dir) else {
                    continue;
                };
                let Some(old) = lock["roots"][name.as_str()].as_str() else {
                    continue;
                };
                let version = version_of
                    .get(&e.id())
                    .cloned()
                    .unwrap_or_else(|| e.version().to_string());
                if version.is_empty() {
                    continue;
                }
                // (a vendored crate's package stays at upstream's version: only its component is at the snap's)
                let renamed = if vendored.contains(&crate::core_envs::normalize(e.root_dir())) {
                    old.to_string()
                } else {
                    format!(
                        "{}@{version}",
                        old.rsplit_once('@').map(|(p, _)| p).unwrap_or(old)
                    )
                };
                components
                    .entry(key.clone())
                    .or_default()
                    .insert(old.to_string(), (format!("{}@{version}", e.id()), renamed));
            }
        }
        for (b, p) in built.iter_mut().zip(preps.iter()) {
            if p.s.pending_delete {
                continue;
            }
            let dir = ws.root.join(p.entry.root_dir());
            let Some(env) = crate::core_envs::for_dir(&ws.root, &dir) else {
                continue;
            };
            let key = (env.toolchain(), env.lock_root(&ws.root, &dir));
            let t = env.toolchain();
            let (Some(Some(lock)), Some(name)) = (locks.get(&key), env.lock_name(&dir)) else {
                continue;
            };
            let Some(root) = lock["roots"][name.as_str()].as_str() else {
                continue;
            };
            // (the toolchain's version, asked once per workspace; the requirement, the component's own)
            let tools = env.toolchains(&ws.root, &dir);
            // (a crate's Cargo.toml with its workspace inheritance resolved: what sign builds it with)
            let mut manifests = serde_json::Map::new();
            if t == crate::toolchain::Toolchain::Cargo {
                if let Some(m) = crate::cargo::resolved_manifest(&ws.root, &dir) {
                    let is_vendored =
                        vendored.contains(&crate::core_envs::normalize(p.entry.root_dir()));
                    manifests.insert(
                        "Cargo.toml".into(),
                        Value::String(crate::cargo::at_versions(
                            &m,
                            p.entry.root_dir(),
                            &dir_versions,
                            is_vendored,
                        )),
                    );
                }
            }
            // (a Python project's build backend honours the repository's .gitignore files above it - dagster
            // force-includes a `tags/` package its root ignores: the rules that apply anywhere below, for sign)
            if t == crate::toolchain::Toolchain::Python {
                if let Some(rules) = crate::python::inherited_ignores(&ws.root, &dir) {
                    manifests.insert(".gitignore".into(), Value::String(rules));
                }
            }
            let mut workspace = serde_json::Map::new();
            if t == crate::toolchain::Toolchain::Cargo {
                if let Some(cfg) = crate::cargo::workspace_config(&ws.root) {
                    workspace.insert("Cargo.toml".into(), Value::String(cfg));
                }
            }
            if let Some(bytes) = crate::toolchain::version_graph(
                lock,
                root,
                components.get(&key).unwrap_or(&HashMap::new()),
                &tools,
                &manifests,
                &workspace,
            ) {
                let src = RawObject::source(bytes);
                b.v["dependenciesGraphRef"] = src.hash.clone().into();
                b.sources.push(src);
            }
        }
    }
    {
        let bit_dir = ws
            .root
            .join("node_modules")
            .join(crate::install::BIT_RUNTIME);
        // (each component's file contents read in parallel)
        type DocsTodo = (Vec<(usize, String, String)>, Vec<(usize, String)>);
        let per_component: Vec<DocsTodo> = {
            use rayon::prelude::*;
            built
                .par_iter()
                .enumerate()
                .map(|(i, b)| -> Result<DocsTodo> {
                    let (mut todo, mut mdx_todo) = (Vec::new(), Vec::new());
                    let doc_file = docs_doc_file(&b.v);
                    let old: HashMap<&str, &str> = b.base.value["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|f| Some((f["relativePath"].as_str()?, f["file"].as_str()?)))
                        .collect();
                    let bodies: HashMap<&str, &RawObject> =
                        b.sources.iter().map(|s| (s.hash.as_str(), s)).collect();
                    for f in b.v["files"].as_array().into_iter().flatten() {
                        let (Some(rel), Some(hash)) =
                            (f["relativePath"].as_str(), f["file"].as_str())
                        else {
                            continue;
                        };
                        // every non-test file, changed or not: legacy re-parses whenever its docs cache isn't fresh, and an
                        // older Bit's docs (in the previous version) may differ
                        let _ = &old;
                        if f["test"].as_bool() == Some(true) {
                            continue;
                        }
                        let body = match bodies.get(hash) {
                            Some(o) => o.body.clone(),
                            None => match repo.load(hash)? {
                                Some(o) => o.body,
                                None => continue,
                            },
                        };
                        let content = String::from_utf8_lossy(&body).into_owned();
                        if doc_file.as_deref() == Some(rel) {
                            mdx_todo.push((i, content.clone()));
                        }
                        todo.push((i, rel.to_string(), content));
                    }
                    Ok((todo, mdx_todo))
                })
                .collect::<Result<Vec<_>>>()?
        };
        // (component, relative path, content) of each changed, non-test file
        let mut todo: Vec<(usize, String, String)> = Vec::new();
        // (component, content) of each .md/.mdx docs file: legacy reads its doc by compiling it with MDX
        let mut mdx_todo: Vec<(usize, String)> = Vec::new();
        for (t, m) in per_component {
            todo.extend(t);
            mdx_todo.extend(m);
        }
        let mut mdx_docs: HashMap<usize, Value> = HashMap::new();
        let parsed: HashMap<(usize, String), Value> = if (todo.is_empty() && mdx_todo.is_empty())
            || !bit_dir.exists()
        {
            HashMap::new()
        } else {
            let files: Vec<Value> = todo.iter().map(|(i, rel, c)| json!({ "relative": rel, "path": ws.root.join(preps[*i].entry.root_dir()).join(rel), "content": c })).collect();
            let mdx: Vec<&String> = mdx_todo.iter().map(|(_, c)| c).collect();
            match docs_cached(&ws.root, &bit_dir, &files, &mdx) {
                Ok((results, mdx_results)) => {
                    for ((i, _), m) in mdx_todo.iter().zip(mdx_results) {
                        mdx_docs.insert(*i, m);
                    }
                    todo.iter()
                        .zip(results)
                        .map(|((i, rel, _), d)| ((*i, rel.clone()), d))
                        .collect()
                }
                Err(e) => {
                    crate::progress::log(&format!("snap: docs not re-extracted ({e:#})"));
                    HashMap::new()
                }
            }
        };
        for (i, b) in built.iter_mut().enumerate() {
            let parent_docs: Vec<Value> =
                b.base.value["docs"].as_array().cloned().unwrap_or_default();
            let mut docs = Vec::new();
            for f in b.v["files"].as_array().cloned().unwrap_or_default() {
                let Some(rel) = f["relativePath"].as_str() else {
                    continue;
                };
                if f["test"].as_bool() == Some(true) {
                    continue;
                }
                match parsed.get(&(i, rel.to_string())) {
                    Some(d) => docs.extend(d.as_array().cloned().unwrap_or_default()),
                    None => docs.extend(
                        parent_docs
                            .iter()
                            .filter(|d| d["filePath"].as_str() == Some(rel))
                            .cloned(),
                    ),
                }
            }
            b.v["docs"] = Value::Array(docs);
            // the docs aspect's doc: the frontmatter MDX read, none when the file doesn't compile
            if let Some(m) = mdx_docs.get(&i) {
                let exts = b.v["extensions"].as_array_mut().into_iter().flatten();
                for e in exts.filter(|e| ext_id(e).as_deref() == Some("teambit.docs/docs")) {
                    match m.as_object() {
                        Some(fm) => {
                            e["data"]["doc"]["props"] = fm
                                .iter()
                                .filter(|(_, v)| !crate::version_builder::js_falsy(v))
                                .map(|(k, v)| json!({ "name": k, "value": v }))
                                .collect()
                        }
                        None => e["data"] = json!({}),
                    }
                }
            }
        }
    }
    crate::progress::mark(format!("{verb}: asking the envs for their build tasks"));
    // whether each component is a workspace env by its files (an env file, env.jsonc, `registerEnv(`): read once per
    // component, in parallel - asked here and again where its Version is written
    let ws_env_id: Vec<bool> = {
        use rayon::prelude::*;
        preps
            .par_iter()
            .map(|p| ctx.is_env_id(&p.s.id.to_string()))
            .collect()
    };
    // the envs' build tasks (what legacy asks each env at snap time): one batch for every env not asked yet,
    // cached per env version (a workspace env as compiled in node_modules). Asking an env starts it in Bit's
    // runtime (~30s for a big env, every time on a fresh CI machine), so it's asked only when the parent's recorded
    // data could be stale: the parent was recorded with another env version whose code differs - not when the env
    // is the same version, or a workspace env snapped here only for its dependencies (its code unchanged); the
    // snap then keeps the parent's data, as the env would answer it
    {
        // workspace envs snapped in this batch without changes of their own: their version before the snap
        let unchanged_envs: HashMap<ComponentId, String> = built
            .iter()
            .zip(preps.iter())
            .filter(|(b, p)| is_env_component(&b.v) && !p.s.has_own_changes())
            .filter_map(|(_, p)| {
                ctx.bitmap_versions
                    .get(&p.s.id)
                    .filter(|v| !v.is_empty())
                    .map(|v| (p.s.id.clone(), v.clone()))
            })
            .collect();
        let same_code = |env: &str, parent_env: Option<&str>| -> bool {
            let Some(parent_env) = parent_env else {
                return false;
            };
            if parent_env == env {
                return true;
            }
            let (id, _) = env.rsplit_once('@').unwrap_or((env, ""));
            let cid = ComponentId::parse(id).0;
            unchanged_envs
                .get(&cid)
                .is_some_and(|before| parent_env == format!("{id}@{before}"))
        };
        // per env asked: whether every component asking it has a parent that recorded exactly this env, in data this
        // Bit reads as it is (not an older major's) - what an env that can't be asked here and now (offline, its probe
        // stopped) may fall back to. Anything else (a new component, a changed env, an env component's own
        // descriptor) would record another env's data into the new Version: the snap is refused instead
        let reusable: std::cell::RefCell<HashMap<String, bool>> = Default::default();
        // (whether an env's answer is cached: once per env, not per component on it)
        let cached_envs: std::cell::RefCell<HashMap<String, bool>> = Default::default();
        let envs: Vec<(String, bool, String)> = built
            .iter()
            .zip(preps.iter())
            .zip(ws_env_id.iter())
            .flat_map(|((b, p), &ws_env)| {
                let mut out = Vec::new();
                // (the parent as loaded for the build: filling in env aspects never touches the env's entries)
                let parent_env = p.parent.as_ref().and_then(|_| env_of(&b.base.value));
                // (and when the env's answer isn't cached: with a cold cache, the plan would fall back to the
                // parent's executed pipeline, which lacks the tasks the env skipped there - a test task for a
                // component without specs, a custom env task)
                // (a parent an older major of Bit made recorded the env's descriptor as that Bit computed it - the
                // env's name as its type, before the env's own type: the env is asked, as legacy computes it on load)
                let older_major = p.parent.is_some() && older_bit_major(&b.base.value);
                if let Some(env) = env_of(&b.v) {
                    let workspace = ctx.components.contains_key(
                        &ComponentId::parse_scoped(env.split('@').next().unwrap_or(&env)).0,
                    );
                    let is_cached = || {
                        *cached_envs
                            .borrow_mut()
                            .entry(env.clone())
                            .or_insert_with(|| {
                                crate::env_aspects::is_cached(&ws.root, &env, workspace)
                            })
                    };
                    if older_major || !same_code(&env, parent_env.as_deref()) || !is_cached() {
                        let exact = !older_major && parent_env.as_deref() == Some(env.as_str());
                        *reusable.borrow_mut().entry(env.clone()).or_insert(true) &= exact;
                        out.push((env, workspace, p.entry.main_file().to_string()));
                    }
                }
                // an env component being snapped with changes of its own, one its parent didn't record as an env (no
                // `self`), or one an older Bit recorded: it's asked about itself too (its self descriptor); one
                // snapped only for its dependencies keeps the parent's
                let env_component = is_env_component(&b.v) || ws_env;
                if env_component
                    && (p.parent.is_none()
                        || p.s.has_own_changes()
                        || !is_env_component(&b.v)
                        || older_major)
                {
                    reusable.borrow_mut().insert(p.s.id.to_string(), false);
                    out.push((p.s.id.to_string(), true, p.entry.main_file().to_string()));
                }
                out
            })
            .collect();
        // an env the probe couldn't load. Whether the env loads is legacy's NonLoadedEnv issue, which status reports
        // natively and which blocks the snap above (where legacy's would); a probe failure alone isn't that issue
        // (the probe isn't the workspace), so the snap goes on with the previous version's build data - said, not
        // silent, and not cached: the next snap asks again.
        // An env that couldn't be asked at all (offline - Bit would install its capsule from the registry - or its
        // probe stopped) is different: nothing says what it records. Its components go on only when their parents
        // recorded exactly that env; else the snap is refused (legacy fails to load the env too), never recording
        // another env's tasks into a Version that Ripple and `sign` then build from
        let reusable = reusable.into_inner();
        let mut refused: Vec<(String, String)> = Vec::new();
        for (env, why) in crate::env_aspects::prewarm(&ws.root, &envs) {
            if crate::env_aspects::is_unavailable(&why)
                && !reusable.get(&env).copied().unwrap_or(false)
            {
                refused.push((env, why));
                continue;
            }
            crate::ui::console::get().line(&format!(" ⚠ {env} couldn't be asked what it records on a snap ({why}): its components keep their previous versions' build plan"));
        }
        if !refused.is_empty() {
            let each: Vec<String> = refused
                .iter()
                .map(|(env, why)| {
                    let how = if why.contains(crate::env_aspects::OFFLINE_REFUSAL) {
                        "couldn't be loaded offline (Bit would install it from the registry)"
                    } else {
                        "couldn't be loaded (its probe was stopped, answering nothing)"
                    };
                    format!("env {env} {how}")
                })
                .collect();
            bail!(
                "{}\nwhat the env records on a snap (its build tasks) is unknown, and the components on it don't have a previous version with the same env to keep them from. connect and retry, or set BITX_ENV_PROBE_TIMEOUT for a longer wait, or keep these components out of the snap",
                each.join("\n")
            );
        }
    }
    let t_versions = t_all.elapsed();
    let file_counts: Vec<usize> = built.iter().map(|b| b.files).collect();

    crate::progress::mark(format!("{verb}: flattening dependencies"));
    // 3. flattened data (get-flattened-dependencies.ts, FlattenedEdgesGetter): the direct dependencies (runtime → prod,
    //    dev → dev, extensions → ext), merged into one graph with the previous versions' flattened edges and, for the
    //    dependencies those don't cover, the dependencies' own stored edges (local scope, or fetched in one request per
    //    scope, like importExternalDependenciesInBulk); each component's flattened data is its subgraph in it
    let parent_graphs: Vec<Option<ParentGraph>> = {
        use rayon::prelude::*;
        let no_fetched: HashMap<String, RawObject> = HashMap::new();
        let parsed: Vec<Option<(Nodes, Graph)>> = preps
            .par_iter()
            .zip(built.par_iter())
            .map(|(p, b)| -> Result<Option<(Nodes, Graph)>> {
                if p.model.is_none() {
                    return Ok(None);
                }
                let mut local = Nodes::default();
                let g = flattened_of(&repo, &no_fetched, &b.base, &mut local)?;
                Ok(Some((local, g)))
            })
            .collect::<Result<Vec<_>>>()?;
        parsed
            .into_iter()
            .map(|x| x.map(|(local, g)| ParentGraph::new(nodes.import(&local, g))))
            .collect()
    };
    // every direct dependency not snapped in this batch, fetched up front in one round (per scope, in parallel)
    // when not local - rather than one round per component
    // the workspace's apps: component → app (recorded below only when legacy knows its type)
    let apps_of: HashMap<ComponentId, crate::apps::App> = crate::apps::list(ws)
        .map(|l| l.apps.into_iter().map(|a| (a.id.clone(), a)).collect())
        .unwrap_or_default();
    // the scopes of the components versioned here: they keep a copy of what their components depend on
    let mut dependent_scopes: Vec<String> = preps
        .iter()
        .map(|p| p.s.id.scope.clone())
        .filter(|s| !s.is_empty())
        .collect();
    dependent_scopes.sort();
    dependent_scopes.dedup();
    {
        let in_batch: std::collections::HashSet<(ComponentId, String)> = preps
            .iter()
            .map(|p| (p.s.id.clone(), p.name.clone()))
            .collect();
        let mut all: Vec<(ComponentId, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for b in &built {
            let ids = ["dependencies", "devDependencies"]
                .into_iter()
                .flat_map(|k| {
                    b.v[k]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|d| d["id"].clone())
                });
            let exts = b.v["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    e.get("extensionId")
                        .filter(|x| x.is_object() && x["version"].is_string())
                        .cloned()
                });
            for d in ids.chain(exts) {
                let key = (
                    ComponentId::new(
                        d["scope"].as_str().unwrap_or(""),
                        d["name"].as_str().unwrap_or(""),
                    ),
                    d["version"].as_str().unwrap_or("").to_string(),
                );
                if !key.1.is_empty() && !in_batch.contains(&key) && seen.insert(key.clone()) {
                    all.push(key);
                }
            }
        }
        prefetch_versions(
            &repo,
            &mut remote,
            &mut fetched,
            &all,
            &dependent_scopes,
            &mut present_versions,
            &mut fetch_memo,
        )?;
    }
    let mut graphs: Vec<Graph> = Vec::with_capacity(preps.len());
    let mut self_nodes: Vec<u32> = Vec::with_capacity(preps.len());
    let mut versions: Vec<Value> = Vec::with_capacity(preps.len());
    // each component's own edges: the first edges of legacy's FlattenedEdgesGetter graph (see `MergedGraph`)
    let mut first_level: Vec<Vec<(u32, u32, u16)>> = Vec::with_capacity(preps.len());
    for (p, b) in preps.iter().zip(built) {
        let v = b.v;
        for src in b.sources {
            txn.object(src);
        }
        let self_node =
            nodes.id(&json!({ "scope": p.s.id.scope, "name": p.s.id.name, "version": p.name }));
        let mut direct: Vec<(Value, u32, u16)> = Vec::new();
        for (key, kind) in [("dependencies", "prod"), ("devDependencies", "dev")] {
            for d in v[key].as_array().into_iter().flatten() {
                let id = nodes.id(&d["id"]);
                direct.push((d["id"].clone(), id, nodes.kind(kind)));
            }
        }
        for e in v["extensions"].as_array().into_iter().flatten() {
            if let Some(eid) = e
                .get("extensionId")
                .filter(|x| x.is_object() && x["version"].is_string())
            {
                let id = nodes.id(eid);
                direct.push((eid.clone(), id, nodes.kind("ext")));
            }
        }
        let mut graph = Graph::default();
        let mut flat_seen: IdSet<u32> = IdSet::default();
        let mut edge_seen: IdSet<(u32, u32, u16)> = IdSet::default();
        // one edge per dependency, like legacy's graph (setEdge on an existing pair relabels it in place):
        // a dependency that's also an extension ends up `ext`, the last kind set
        let mut edge_at: IdMap<u32, usize> = IdMap::default();
        for (_, id, kind) in &direct {
            if flat_seen.insert(*id) {
                graph.flat.push(*id);
            }
            match edge_at.get(id) {
                Some(&i) => graph.edges[i].2 = *kind,
                None => {
                    edge_at.insert(*id, graph.edges.len());
                    graph.edges.push((self_node, *id, *kind));
                }
            }
        }
        for e in &graph.edges {
            edge_seen.insert(*e);
        }
        first_level.push(graph.edges.clone());
        graphs.push(graph);
        versions.push(v);
        self_nodes.push(self_node);
    }
    // legacy's FlattenedEdgesGetter: one graph of every source - each component's own dependencies (buildTheFirstLevel),
    // then the previous versions' flattened edges (addPreviousGraphs), then the stored edges of the dependencies none of
    // those covers (importMissingAndAddToGraph), and for one with no stored edges the direct edges of it and its
    // flattened dependencies (addComponentsWithMissingFlattenedEdges). An edge is set once per pair (setEdge on an
    // existing pair relabels it in place), a node's successors in the order their edges were set. Each component's
    // flattened dependencies and edges are then its successors' subgraph in it (populateFlattenedAndEdgesForComp) -
    // a dependency's edges from every source, a cycle closed whatever order the components were built in.
    {
        let mut merged = MergedGraph::default();
        for (root, edges) in self_nodes.iter().zip(&first_level) {
            merged.node(*root);
            for e in edges {
                merged.edge(*e);
            }
        }
        // populateMissingFromGraph: the graph's nodes but the components versioned here
        let batch_nodes: IdSet<u32> = self_nodes.iter().copied().collect();
        let mut missing: Vec<u32> = merged
            .order
            .iter()
            .copied()
            .filter(|n| !batch_nodes.contains(n))
            .collect();
        let mut covered: IdSet<u32> = IdSet::default();
        for pg in parent_graphs.iter().flatten() {
            for e in &pg.edges {
                merged.edge(*e);
            }
            // (a previous version's flattened dependencies count only when it has edges)
            if !pg.edges.is_empty() {
                covered.extend(pg.nodes.iter().copied());
            }
        }
        missing.retain(|n| !covered.contains(n));
        let key_of = |nodes: &Nodes, n: u32| -> (ComponentId, String) {
            let j = &nodes.json[n as usize];
            (
                ComponentId::new(
                    j["scope"].as_str().unwrap_or(""),
                    j["name"].as_str().unwrap_or(""),
                ),
                j["version"].as_str().unwrap_or("").to_string(),
            )
        };
        let keys: Vec<(ComponentId, String)> = missing
            .iter()
            .map(|n| key_of(&nodes, *n))
            .filter(|k| !k.1.is_empty())
            .collect();
        prefetch_versions(
            &repo,
            &mut remote,
            &mut fetched,
            &keys,
            &dependent_scopes,
            &mut present_versions,
            &mut fetch_memo,
        )?;
        let mut without_edges: Vec<(u32, Vec<u32>)> = Vec::new();
        for n in &missing {
            let (id, version) = key_of(&nodes, *n);
            if version.is_empty() {
                continue;
            }
            // (a version neither local nor fetched - offline - adds nothing: what the previous graphs have stays -
            // said, since the recorded graph misses its edges)
            let g = match stored_flattened(&repo, &fetched, &id, &version, &mut nodes) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!(" ⚠ the dependency graph recorded with this version misses {id}@{version}'s own dependencies: {e:#}");
                    continue;
                }
            };
            if g.edges.is_empty() && !g.flat.is_empty() {
                without_edges.push((*n, g.flat.clone()));
            }
            for e in &g.edges {
                merged.edge(*e);
            }
        }
        if !without_edges.is_empty() {
            let mut ids: Vec<u32> = Vec::new();
            let mut seen: IdSet<u32> = IdSet::default();
            for (n, flat) in &without_edges {
                for m in flat.iter().chain(std::iter::once(n)) {
                    if seen.insert(*m) {
                        ids.push(*m);
                    }
                }
            }
            let keys: Vec<(ComponentId, String)> = ids
                .iter()
                .map(|n| key_of(&nodes, *n))
                .filter(|k| !k.1.is_empty())
                .collect();
            prefetch_versions(
                &repo,
                &mut remote,
                &mut fetched,
                &keys,
                &dependent_scopes,
                &mut present_versions,
                &mut fetch_memo,
            )?;
            for n in ids {
                let (id, version) = key_of(&nodes, n);
                merged.node(n);
                for e in direct_edges(&repo, &fetched, &id, &version, n, &mut nodes) {
                    merged.edge(e);
                }
            }
        }
        for ((g, v), root) in graphs.iter_mut().zip(versions.iter_mut()).zip(&self_nodes) {
            *g = merged.successors_subgraph(*root);
            v["flattenedDependencies"] = Value::Array(
                g.flat
                    .iter()
                    .map(|n| nodes.json[*n as usize].clone())
                    .collect(),
            );
        }
    }
    // the edge files, serialized and hashed in parallel
    let edge_sources: Vec<RawObject> = {
        use rayon::prelude::*;
        graphs
            .par_iter()
            .map(|g| RawObject::source(nodes.edges_json(&g.edges).into_bytes()))
            .collect()
    };
    let t_graphs = t_all.elapsed() - t_versions;

    crate::progress::mark(format!("{verb}: writing the versions"));
    // 4. the rest of each Version, in order
    let mut unrecorded_pkg_envs: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    // each env's answer as it is now - its planned tasks, package.json changes, descriptor and preview settings - read
    // once per env, not per component on it (a workspace env's cache key reads its installed package each time)
    #[allow(clippy::type_complexity)]
    let mut env_answers: HashMap<
        String,
        (Option<Value>, Option<Value>, Option<Value>, Option<Value>),
    > = HashMap::new();
    for ((((p, mut v), src), n_files), &ws_env) in preps
        .iter()
        .zip(versions)
        .zip(edge_sources)
        .zip(file_counts)
        .zip(ws_env_id.iter())
    {
        v["flattenedEdgesRef"] = src.hash.clone().into();
        txn.object(src);
        let auto = !explicit.contains(&p.s.id);
        let obj = v.as_object_mut().unwrap();
        let mut log = Map::new();
        let merge_entry = unmerged.entry(&p.s.id).cloned();
        // --persist: the soft tag's message and author
        let soft_log = tagging
            .filter(|o| o.persist)
            .and_then(|_| p.entry.next_version().cloned());
        let msg = match &merge_entry {
            _ if soft_log
                .as_ref()
                .is_some_and(|n| n["message"].as_str().is_some_and(|m| !m.is_empty())) =>
            {
                soft_log.as_ref().unwrap()["message"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }
            // a merge snap without a message: `merge <lane>`
            Some(e) if message.is_empty() => crate::unmerged::Unmerged::snap_message(e),
            _ if auto && message.is_empty() => "bump dependencies versions".to_string(),
            _ if auto => format!("{message} (bump dependencies versions)"),
            _ => message.to_string(),
        };
        log.insert("message".into(), msg.into());
        log.insert("date".into(), date.clone().into());
        if let Some(u) = soft_log
            .as_ref()
            .and_then(|n| n["username"].as_str().map(String::from))
            .or_else(|| who.username.clone())
        {
            log.insert("username".into(), u.into());
        }
        if let Some(e) = soft_log
            .as_ref()
            .and_then(|n| n["email"].as_str().map(String::from))
            .or_else(|| who.email.clone())
        {
            log.insert("email".into(), e.into());
        }
        obj.insert("log".into(), Value::Object(log));
        obj.insert("parents".into(), json!(p.parent.iter().collect::<Vec<_>>()));
        obj.insert("bitVersion".into(), version_bit_version().into());
        // legacy's VersionMaker.setCurrentSchema: every version it makes is of the current schema, whatever its parent's
        obj.insert("schema".into(), CURRENT_VERSION_SCHEMA.into());
        // a version recording the component's deletion is never built (legacy addBuildStatus: skipped)
        let removes = obj
            .get("extensions")
            .and_then(|e| e.as_array())
            .is_some_and(|a| {
                a.iter().any(|e| {
                    ext_id(e).as_deref() == Some("teambit.component/remove")
                        && e["config"]["removed"] == true
                })
            });
        obj.insert(
            "buildStatus".into(),
            if removes { "skipped" } else { "pending" }.into(),
        );
        let mut origin = Map::new();
        origin.insert(
            "id".into(),
            json!({ "scope": p.s.id.scope, "name": p.s.id.name }),
        );
        if let (Some(lid), Some(l)) = (&lane_id, &lane) {
            origin.insert(
                "lane".into(),
                json!({ "scope": lid.scope, "name": lid.name, "hash": l.hash }),
            );
        }
        obj.insert("origin".into(), Value::Object(origin));
        obj.insert("batchId".into(), batch_id.clone().into());
        for k in ["squashed", "unrelated", "hidden"] {
            obj.remove(k);
        }
        // a new Version's log of later modifications starts empty (the parent's "sign" entries aren't ours)
        obj.insert("modified".into(), json!([]));
        // a merge snap: both heads as parents (or the squashed / unrelated form)
        if let Some(e) = &merge_entry {
            crate::unmerged::Unmerged::apply_to_version(
                e,
                obj,
                who.username.as_deref(),
                who.email.as_deref(),
                &date,
            );
            merge_snapped.push(p.s.id.clone());
        }
        // builder: what to run, not what ran - the env's build pipeline as it is now (legacy asks the env at snap
        // time, and an env version can add or drop tasks), else the parent's plan
        let so_far = Value::Object(obj.clone());
        // (the env's descriptor as the env gives it now - legacy calcDescriptor on load: type, id, name, icon - when its
        // answer is at hand: a core env, or the cached answer)
        let env_now = env_of(&so_far).map(|env| {
            env_answers
                .entry(env.clone())
                .or_insert_with(|| {
                    let workspace = ctx.components.contains_key(
                        &ComponentId::parse_scoped(env.split('@').next().unwrap_or(&env)).0,
                    );
                    (
                        crate::env_aspects::planned_tasks(&ws.root, &env, workspace),
                        crate::env_aspects::env_pkg_modification(&ws.root, &env, workspace),
                        crate::env_aspects::env_descriptor(&ws.root, &env, workspace),
                        crate::env_aspects::env_preview(&ws.root, &env, workspace),
                    )
                })
                .clone()
        });
        let (env_planned, env_pkg, env_descriptor, env_preview) = env_now.unwrap_or_default();
        // the preview settings, which legacy recomputes on every load (calcPreviewData): the env's answer, now at hand -
        // also for a Version whose env data came without them (the env asked natively, before the batch probe answered)
        // (not on a deletion: legacy runs no load slot for a soft-removed component, its Version is the parent's)
        let removed = obj
            .get("extensions")
            .and_then(|e| e.as_array())
            .is_some_and(|a| {
                a.iter().any(|e| {
                    ext_id(e).as_deref() == Some("teambit.component/remove")
                        && e["config"]["removed"] == true
                })
            });
        if !removed {
            if let (Some(preview), Some(exts)) = (
                env_preview,
                obj.get_mut("extensions").and_then(|e| e.as_array_mut()),
            ) {
                match exts
                    .iter_mut()
                    .find(|e| ext_id(e).as_deref() == Some(crate::env_aspects::PREVIEW_ASPECT))
                {
                    // the settings as the env gives them now (legacy recomputes them on every load), over what the base
                    // had - a parent's, or a sibling's copied when the env's code changed since; an env component's own
                    // support flags stay
                    Some(e) => {
                        if !e["data"].is_object() {
                            e["data"] = json!({});
                        }
                        for (k, v) in preview.as_object().into_iter().flatten() {
                            e["data"][k] = v.clone();
                        }
                        // the keys calcPreviewData always sets, undefined when the env gives none (no strategy): legacy's
                        // top-level upsert leaves them unset, so a stored value the env no longer gives goes (from a whole
                        // calcPreviewData answer only)
                        if let Some(d) = e["data"]
                            .as_object_mut()
                            .filter(|_| preview.get("doesScaling").is_some())
                        {
                            for k in [
                                "doesScaling",
                                "onlyOverview",
                                "useNameParam",
                                "strategyName",
                                "splitComponentBundle",
                            ] {
                                if preview.get(k).is_none() {
                                    d.shift_remove(k);
                                }
                            }
                        }
                    }
                    None => {
                        let at = preview_slot(exts);
                        exts.insert(at, json!({ "name": crate::env_aspects::PREVIEW_ASPECT, "config": {}, "data": preview }));
                    }
                }
            }
        }
        // an env component's own descriptor, as the env is now
        // (an env component: one whose parent recorded it as one, or one the workspace knows as an env - legacy's
        // isEnvRegistered - which an older Bit's parent may not have recorded)
        let env_component = is_env_component(&so_far) || ws_env;
        let env_self = env_component
            .then(|| crate::env_aspects::env_self(&ws.root, &p.s.id.to_string(), true))
            .flatten()
            .map(|mut s| {
                // legacy describes the env as it was loaded: at its .bitmap version before this snap - a new env has none,
                // and legacy records its bare id
                s["services"]["env"]["id"] =
                    match ctx.bitmap_versions.get(&p.s.id).filter(|v| !v.is_empty()) {
                        Some(version) => json!(format!("{}@{version}", p.s.id)),
                        None => json!(p.s.id.to_string()),
                    };
                s
            });
        // an env component's env.jsonc as recorded (legacy calculateEnvManifest); one that extends another env
        // keeps the merged manifest it had
        // (resolved: what it `extends` merged in, legacy recursivelyMergeWithParentManifest)
        // (any component with an env.jsonc file, like legacy - not only an env whose code ran)
        let env_jsonc = crate::env_policy::resolved_env_jsonc(&ws.root.join(p.entry.root_dir()));
        // an app component (an app file, registered in workspace.jsonc): the app it is (legacy calcAppOnLoad)
        if let Some(app) = apps_of.get(&p.s.id) {
            // (an app type legacy doesn't load - an installed aspect neither the component nor workspace.jsonc
            // configures - isn't recorded: legacy calculates the data only for apps it registered)
            let configured: std::collections::BTreeSet<String> = obj["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(ext_id)
                .map(|id| id.split('@').next().unwrap_or(&id).to_string())
                .collect();
            let known = crate::apps::legacy_registers(ws, app, &configured);
            if let Some(exts) = obj
                .get_mut("extensions")
                .and_then(|e| e.as_array_mut())
                .filter(|_| known)
            {
                let data = app_data(&app.name, app.application_type.as_deref());
                match exts.iter_mut().find(|e| ext_id(e).as_deref() == Some("teambit.harmony/application")) {
                    Some(e) => e["data"] = data,
                    None => exts.push(json!({ "name": "teambit.harmony/application", "config": {}, "data": data })),
                }
            }
        }
        // the workspace-root aspect: `isRoot` on the root, the root it was versioned in on a member (none, and a
        // stale pointer dropped, when the workspace has no root)
        if let Some(exts) = obj.get_mut("extensions").and_then(|e| e.as_array_mut()) {
            exts.retain(|e| ext_id(e).as_deref() != Some(WORKSPACE_ROOT_ASPECT));
            let data = if root_id.as_ref() == Some(&p.s.id) {
                Some(json!({ "isRoot": true }))
            } else {
                root_pointer.as_ref().map(|r| json!({ "root": r }))
            };
            if let Some(data) = data {
                exts.push(json!({ "name": WORKSPACE_ROOT_ASPECT, "config": {}, "data": data }));
            }
        }
        let env_name = obj
            .get("extensions")
            .and_then(|e| e.as_array())
            .and_then(|a| env_of_extensions(a));
        if let Some(exts) = obj.get_mut("extensions").and_then(|e| e.as_array_mut()) {
            // a new component whose env data came without a build plan (asking the env alone failed) still records the
            // env's plan once the batch probe has it: the builder entry where the env's aspects put it, after docs
            if let Some(planned) = env_planned.as_ref().filter(|_| {
                !exts
                    .iter()
                    .any(|e| ext_id(e).as_deref() == Some(crate::env_aspects::BUILDER_ASPECT))
            }) {
                let at = [
                    crate::env_aspects::DOCS_ASPECT,
                    crate::env_aspects::COMPOSITIONS_ASPECT,
                    crate::env_aspects::PREVIEW_ASPECT,
                ]
                .iter()
                .find_map(|n| exts.iter().position(|e| ext_id(e).as_deref() == Some(*n)))
                .map_or(exts.len(), |i| i + 1);
                exts.insert(at, json!({ "name": crate::env_aspects::BUILDER_ASPECT, "config": {}, "data": { "plannedTasks": planned } }));
            }
            for e in exts.iter_mut() {
                if ext_id(e).as_deref() == Some("teambit.pipelines/builder") {
                    let planned = env_planned
                        .clone()
                        .unwrap_or_else(|| planned_tasks(&repo, &e["data"]));
                    e["data"] = json!({ "plannedTasks": planned });
                }
                if ext_id(e).as_deref() == Some(crate::env_aspects::PKG_ASPECT) {
                    // the published package.json is a build's output: a new version has none until it's built
                    if let Some(d) = e["data"].as_object_mut() {
                        d.shift_remove("pkgJson");
                    }
                    // the package.json changes, as legacy recomputes them on load (mergePackageJsonProps): the env's
                    // props as the env makes them now (else the env's part the base kept), then the component's own
                    // `packageJson` config over them
                    if let Some(recorded) = e["data"].get("packageJsonModification") {
                        let merged = crate::env_aspects::merge_package_json_props(
                            env_pkg.as_ref().unwrap_or(recorded),
                            &e["config"]["packageJson"],
                        );
                        e["data"]["packageJsonModification"] = merged;
                    } else if let Some(m) = env_pkg.clone().or_else(|| {
                        // an entry without it (only the component's `packageJson` config): legacy computes it on load
                        let env = env_name.clone()?;
                        let workspace = ctx.components.contains_key(
                            &ComponentId::parse_scoped(env.split('@').next().unwrap_or(&env)).0,
                        );
                        crate::env_aspects::env_package_json(
                            &ws.root,
                            &env,
                            workspace,
                            p.entry.main_file(),
                        )
                    }) {
                        if e["data"].is_object() || e["data"].is_null() {
                            e["data"]["packageJsonModification"] =
                                crate::env_aspects::merge_package_json_props(
                                    &m,
                                    &e["config"]["packageJson"],
                                );
                        }
                    }
                    crate::package_naming::record(e, &ws.root, p.entry.root_dir(), &p.s.id);
                }
                if let (Some(d), Some("teambit.envs/envs")) =
                    (&env_descriptor, ext_id(e).as_deref())
                {
                    if e["data"]["id"].is_string() && d["id"] == e["data"]["id"] {
                        let mut data = Map::new();
                        for (k, v) in d.as_object().into_iter().flatten() {
                            data.insert(k.clone(), v.clone());
                        }
                        for (k, v) in e["data"].as_object().into_iter().flatten() {
                            if !d.get(k).is_some()
                                && !["type", "id", "name", "icon", "description"]
                                    .contains(&k.as_str())
                            {
                                data.insert(k.clone(), v.clone());
                            }
                        }
                        e["data"] = Value::Object(data);
                    }
                }
                // an env component's preview data has the env's preview support (legacy calculateDataForEnvComponent,
                // merged last into calcPreviewData): isScaling from the preview config, else true
                if env_self.is_some()
                    && ext_id(e).as_deref() == Some(crate::env_aspects::PREVIEW_ASPECT)
                    && e["data"].is_object()
                {
                    let is_scaling = e["config"]["isScaling"].as_bool().unwrap_or(true);
                    e["data"]["isScaling"] = is_scaling.into();
                    e["data"]["supportsOnlyOverview"] = true.into();
                    e["data"]["supportsUseNameParam"] = true.into();
                }
                if let (Some(s), Some("teambit.envs/envs")) = (&env_self, ext_id(e).as_deref()) {
                    if e["data"].is_object() {
                        e["data"]["self"] = s.clone();
                    }
                } else if env_self.is_none()
                    && ext_id(e).as_deref() == Some("teambit.envs/envs")
                    && e["data"]["self"]["services"]["env"]["id"].is_string()
                {
                    // the parent's descriptor (the env not asked: its code unchanged), describing the env as loaded
                    if let Some(version) =
                        ctx.bitmap_versions.get(&p.s.id).filter(|v| !v.is_empty())
                    {
                        e["data"]["self"]["services"]["env"]["id"] =
                            json!(format!("{}@{version}", p.s.id));
                    }
                }
                if let (Some(j), Some("teambit.envs/envs")) = (&env_jsonc, ext_id(e).as_deref()) {
                    if e["data"].is_object() {
                        e["data"]["resolvedEnvJsonc"] = j.clone();
                    }
                }
            }
        }
        // never silently: a version of a component on a non-core env without the env's package.json props (`type:
        // module`, `exports`) - the env couldn't be asked - is reported, and a build from it refuses to guess them
        // (local_build::package_json)
        if let Some(env) = env_name
            .as_deref()
            .filter(|e| !crate::env_policy::is_core_env(e.split('@').next().unwrap_or(e)))
        {
            let has_pkg = v["extensions"].as_array().is_some_and(|a| {
                a.iter().any(|e| {
                    ext_id(e).as_deref() == Some(crate::env_aspects::PKG_ASPECT)
                        && e["data"]["packageJsonModification"].is_object()
                })
            });
            if !has_pkg && unrecorded_pkg_envs.insert(env.to_string()) {
                crate::ui::console::get().line(&format!(
                    " ⚠ {env}'s package.json props aren't known here (see ~/.bitx/logs/bitx.log): its components' new versions don't record them, and a build from them fails until they do ({BIT} install, then snap again)"
                ));
            }
        }
        txn.object(RawObject::json(
            ObjectType::Version,
            p.hash.clone(),
            &reorder_version(v),
        )?);

        // .bitmap points at the snap (or tag); the lane head moves
        for be in bitmap.entries.iter_mut().filter(|e| e.id() == p.s.id) {
            be.value["version"] = p.name.clone().into();
            // a new component snapped on a lane exists only there (legacy): main doesn't get it on switch
            if lane_id.is_some() && p.entry.is_new() {
                be.value["onLanesOnly"] = true.into();
            }
            // a tag replaces what a soft tag recorded
            if tagging.is_some() {
                if let Some(o) = be.value.as_object_mut() {
                    o.shift_remove("nextVersion");
                }
            }
        }
        lane_heads.insert(p.s.id.clone(), p.hash.clone());
        let files_changed = if p.entry.is_new() {
            n_files
        } else {
            p.s.file_changes.len()
        };
        let previous = p.parent.clone().unwrap_or_default();
        let previous_version = match (&p.model, &p.parent) {
            (Some(m), Some(h)) => m.display_version(h),
            // a package's first tag, from the version its manifest had
            _ if p.tag.is_some() => bases
                .get(&p.s.id)
                .map(|v| v.to_string())
                .unwrap_or_default(),
            _ => String::new(),
        };
        snapped.push(Snapped {
            id: p.s.id.clone(),
            hash: p.hash.clone(),
            tag: p.tag.clone(),
            previous,
            previous_version,
            files_changed,
            auto,
            removed: p.s.pending_delete,
        });
    }
    crate::progress::log(&format!(
        "snap: {} components in {:?} (versions {t_versions:?}, flattened graphs {t_graphs:?})",
        snapped.len(),
        t_all.elapsed()
    ));
    // lane + lane history (on a lane); on main the Component head moves
    #[allow(clippy::type_complexity)]
    let mut pending_cascades: Option<(Vec<(String, String, String)>, Vec<String>)> = None;
    if let (Some(lid), Some(l)) = (&lane_id, &lane) {
        let mut lane_v = repo.load_required(&l.hash)?.json_value()?;
        let mut comps: Vec<Value> = lane_v["components"].as_array().cloned().unwrap_or_default();
        for sn in &snapped {
            match comps.iter_mut().find(|c| {
                c["id"]["scope"] == sn.id.scope.as_str() && c["id"]["name"] == sn.id.name.as_str()
            }) {
                Some(c) => c["head"] = sn.hash.clone().into(),
                None => comps.push(
                    json!({ "id": { "scope": sn.id.scope, "name": sn.id.name }, "head": sn.hash }),
                ),
            }
        }
        lane_v["components"] = Value::Array(comps.clone());
        // a hidden updateDependent snapped here is a lane component now (legacy promotes it): out of updateDependents
        if let Some(ud) = lane_v
            .get_mut("updateDependents")
            .and_then(|u| u.as_array_mut())
        {
            ud.retain(|u| {
                !snapped.iter().any(|sn| {
                    u.as_str()
                        .and_then(|x| x.rsplit_once('@'))
                        .is_some_and(|(id, _)| id == sn.id.to_string())
                })
            });
        }
        // the lane's hidden updateDependents depending on what was snapped: re-snapped on top of their cascade snaps
        // with the new versions (legacy's local cascade), transitively - the lane stays consistent
        let mut new_heads: HashMap<String, String> = snapped
            .iter()
            .map(|sn| (sn.id.to_string(), sn.hash.clone()))
            .collect();
        // (id, new cascade snap, the hidden head it replaced)
        let mut cascaded: Vec<(String, String, String)> = Vec::new();
        let mut hidden: Vec<(String, String)> = lane_v["updateDependents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| {
                u.as_str()?
                    .rsplit_once('@')
                    .map(|(i, h)| (i.to_string(), h.to_string()))
            })
            .collect();
        loop {
            let mut grew = false;
            for (hid, hh) in hidden.iter_mut() {
                if new_heads.contains_key(hid.as_str()) {
                    continue;
                }
                let Some(v) = Version::load(&repo, hh)? else {
                    continue;
                };
                let mut val = v.value.clone();
                let mut touched = false;
                let key = |o: &Value| {
                    format!(
                        "{}/{}",
                        o["scope"].as_str().unwrap_or_default(),
                        o["name"].as_str().unwrap_or_default()
                    )
                };
                for k in ["dependencies", "devDependencies"] {
                    for d in val[k].as_array_mut().into_iter().flatten() {
                        if let Some(nh) = new_heads.get(&key(&d["id"])) {
                            d["id"]["version"] = nh.clone().into();
                            touched = true;
                        }
                    }
                }
                for d in val["flattenedDependencies"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                {
                    if let Some(nh) = new_heads.get(&key(d)) {
                        d["version"] = nh.clone().into();
                    }
                }
                for e in val["extensions"].as_array_mut().into_iter().flatten() {
                    if ext_id(e).as_deref() != Some(crate::fs_version::DEP_RESOLVER_ASPECT) {
                        continue;
                    }
                    for d in e["data"]["dependencies"]
                        .as_array_mut()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(nh) = new_heads.get(&key(&d["componentId"])) {
                            d["componentId"]["version"] = nh.clone().into();
                            d["version"] = nh.clone().into();
                        }
                    }
                }
                if !touched {
                    continue;
                }
                let o = val.as_object_mut().expect("version");
                o.shift_remove("squashed");
                o.shift_remove("unrelated");
                o.insert("parents".into(), json!([hh.clone()]));
                o.insert("bitVersion".into(), version_bit_version().into());
                o.insert("schema".into(), CURRENT_VERSION_SCHEMA.into());
                let mut log = Map::new();
                if let Some(u) = &who.username {
                    log.insert("username".into(), u.clone().into());
                }
                if let Some(e) = &who.email {
                    log.insert("email".into(), e.clone().into());
                }
                log.insert("message".into(), "cascade the dependencies' snaps".into());
                log.insert("date".into(), now_ms().into());
                o.insert("log".into(), Value::Object(log));
                let nh = random_hash();
                txn.object(RawObject::json(
                    ObjectType::Version,
                    nh.clone(),
                    &reorder_version(val),
                )?);
                new_heads.insert(hid.clone(), nh.clone());
                cascaded.push((hid.clone(), nh.clone(), hh.clone()));
                *hh = nh;
                grew = true;
            }
            if !grew {
                break;
            }
        }
        if lane_v["updateDependents"].is_array() {
            lane_v["updateDependents"] = Value::Array(
                hidden
                    .iter()
                    .map(|(i, h)| Value::from(format!("{i}@{h}")))
                    .collect(),
            );
        }
        // (recorded once the snap is written: a fetch keeps them, a reset of these snaps undoes them)
        let cascade_record = (
            cascaded,
            snapped
                .iter()
                .map(|sn| sn.hash.clone())
                .collect::<Vec<String>>(),
        );
        txn.replace_object(RawObject::json(ObjectType::Lane, l.hash.clone(), &lane_v)?);

        let hist_hash = sha1_hex(format!("{}:LaneHistory", l.hash).as_bytes());
        let mut hist = match repo.load(&hist_hash)? {
            Some(o) => o.json_value()?,
            None => {
                json!({ "name": lid.name, "scope": lid.scope, "laneHash": l.hash, "history": {} })
            }
        };
        let mut hlog = Map::new();
        if let Some(u) = &who.username {
            hlog.insert("username".into(), u.clone().into());
        }
        if let Some(e) = &who.email {
            hlog.insert("email".into(), e.clone().into());
        }
        hlog.insert("message".into(), format!("snap ({message})").into());
        hlog.insert("date".into(), now_ms().into());
        let comp_strs: Vec<Value> = comps
            .iter()
            .map(|c| {
                format!(
                    "{}/{}@{}",
                    c["id"]["scope"].as_str().unwrap_or(""),
                    c["id"]["name"].as_str().unwrap_or(""),
                    c["head"].as_str().unwrap_or("")
                )
                .into()
            })
            .collect();
        let ud_strs: Value = lane_v["updateDependents"]
            .as_array()
            .cloned()
            .map(Value::Array)
            .unwrap_or_else(|| json!([]));
        // (keyed by the snap's batchId: a reset of these snaps removes the entry - legacy)
        hist["history"][batch_id.as_str()] = json!({ "log": Value::Object(hlog), "components": comp_strs, "updateDependents": ud_strs });
        txn.replace_object(RawObject::json(ObjectType::LaneHistory, hist_hash, &hist)?);
        pending_cascades = Some(cascade_record);
    }
    // first snaps: a Component object (with no head on a lane, where the lane holds it) and its index entry
    let new_ids: Vec<&Snapped> = snapped.iter().filter(|sn| sn.previous.is_empty()).collect();
    if !new_ids.is_empty() {
        let index_path = repo.path.join("index.json");
        let mut index_v = crate::repo::read_json_opt(&index_path)?
            .unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
        for sn in &new_ids {
            let owner = sn
                .id
                .scope
                .split_once('.')
                .map(|(o, _)| o)
                .unwrap_or(&sn.id.scope);
            let mut cv = json!({
                "name": sn.id.name, "scope": sn.id.scope, "versions": {}, "lang": "javascript", "deprecated": false,
                "bindingPrefix": format!("@{owner}"), "remotes": [], "schema": "2.0.0",
            });
            if lane.is_none() {
                if let Some(t) = &sn.tag {
                    cv["versions"] = json!({ t.clone(): sn.hash });
                }
                cv["state"] = json!({ "versions": { sn.tag.clone().unwrap_or_else(|| sn.hash.clone()): { "local": true } } });
                cv["head"] = sn.hash.clone().into();
            }
            let chash = sn.id.object_hash();
            txn.replace_object(RawObject::json(ObjectType::Component, chash.clone(), &cv)?);
            if let Some(items) = index_v["components"].as_array_mut() {
                if !items.iter().any(|i| i["hash"] == chash.as_str()) {
                    items.push(json!({ "id": { "scope": sn.id.scope, "name": sn.id.name }, "isSymlink": false, "hash": chash }));
                }
            }
        }
        txn.file(
            index_path,
            format!("{}\n", crate::json::stringify_indent(&index_v, 2)?),
        );
    }
    if lane.is_none() {
        for sn in snapped.iter().filter(|sn| !sn.previous.is_empty()) {
            let model = ModelComponent::load(&repo, &sn.id)?.unwrap();
            let mut mv = model.value.clone();
            // --detach-head: the head stays; the new version is the current detached head
            if (tagging.is_some_and(|o| o.detach_head) || DETACH.with(|d| d.get())) && !sn.auto {
                let history = mv["detachedHeads"]["history"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let mut history = history;
                if let Some(cur) = mv["detachedHeads"]["current"].as_str() {
                    history.push(cur.into());
                }
                mv["detachedHeads"] = json!({ "current": sn.hash, "history": history });
            } else {
                mv["head"] = sn.hash.clone().into();
            }
            if let Some(t) = &sn.tag {
                let versions = mv
                    .as_object_mut()
                    .unwrap()
                    .entry("versions")
                    .or_insert_with(|| json!({}));
                versions[t] = sn.hash.clone().into();
            }
            let state = mv
                .as_object_mut()
                .unwrap()
                .entry("state")
                .or_insert_with(|| json!({ "versions": {} }));
            state["versions"][sn.tag.as_ref().unwrap_or(&sn.hash)] = json!({ "local": true });
            txn.replace_object(RawObject::json(
                ObjectType::Component,
                model.hash.clone(),
                &component_order(mv),
            )?);
        }
    }

    // staged snaps
    let staged_path = repo.path.join("staged-snaps");
    let mut staged = std::fs::read_to_string(&staged_path).unwrap_or_default();
    for sn in &snapped {
        if !staged.is_empty() {
            staged.push('\n');
        }
        staged.push_str(&sn.hash);
    }
    txn.file(staged_path, staged);

    // staged-config/<lane>.json (scope/staged-config.ts): per snapped component its id at the new version,
    // its pending .bitmap config (merged on later snaps) and its .bitmap entry before the snap; the config
    // then leaves .bitmap (the Version carries it)
    let staged_cfg_path = match &lane_id {
        Some(l) => repo
            .path
            .join("staged-config")
            .join(&l.scope)
            .join(format!("{}.json", l.name)),
        None => repo.path.join("staged-config").join("main.json"),
    };
    let mut staged_cfg: Vec<Value> = crate::repo::read_json_opt(&staged_cfg_path)?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    for sn in &snapped {
        let before = entries_before.get(&sn.id).cloned().unwrap_or(Value::Null);
        let config = before
            .get("config")
            .cloned()
            .filter(|c| c.as_object().is_some_and(|o| !o.is_empty()));
        let same = |v: &Value| {
            v["id"]["scope"] == sn.id.scope.as_str() && v["id"]["name"] == sn.id.name.as_str()
        };
        match staged_cfg.iter_mut().find(|v| same(v)) {
            Some(existing) => {
                if let Some(cfg) = config {
                    let merged = existing
                        .as_object_mut()
                        .unwrap()
                        .entry("config")
                        .or_insert_with(|| json!({}));
                    for (k, v) in cfg.as_object().into_iter().flatten() {
                        merged[k] = v.clone();
                    }
                }
            }
            None => {
                // ComponentMap.toPlainObject order (nil fields dropped; isAvailableOnCurrentLane defaults to true)
                let mut map_obj = Map::new();
                for k in [
                    "defaultScope",
                    "mainFile",
                    "rootDir",
                    "wrapDir",
                    "exported",
                    "onLanesOnly",
                    "isAvailableOnCurrentLane",
                    "nextVersion",
                    "localOnly",
                    "config",
                ] {
                    match before.get(k) {
                        Some(v) if !v.is_null() => {
                            map_obj.insert(k.into(), v.clone());
                        }
                        _ if k == "isAvailableOnCurrentLane" => {
                            map_obj.insert(k.into(), json!(true));
                        }
                        _ => {}
                    }
                }
                let mut item = Map::new();
                item.insert("id".into(), json!({ "scope": sn.id.scope, "name": sn.id.name, "version": sn.tag.as_ref().unwrap_or(&sn.hash) }));
                if let Some(cfg) = config {
                    item.insert("config".into(), cfg);
                }
                item.insert("componentMapObject".into(), Value::Object(map_obj));
                staged_cfg.push(Value::Object(item));
            }
        }
        for be in bitmap.entries.iter_mut().filter(|e| e.id() == sn.id) {
            if let Some(o) = be.value.as_object_mut() {
                // a deletion meant for main (--update-main, a rename on a lane) keeps its marker: the entry stays in
                // the workspace as deleted until merging it into main removes it
                let keep = o
                    .get("config")
                    .and_then(|c| c.get("teambit.component/remove"))
                    .filter(|r| r["removeOnMain"] == true)
                    .cloned();
                o.shift_remove("config");
                if let Some(r) = keep {
                    o.insert("config".into(), json!({ "teambit.component/remove": r }));
                }
            }
        }
    }
    txn.file(
        staged_cfg_path,
        crate::json::stringify_indent(&Value::Array(staged_cfg), 2)?,
    );
    // a deletion snapped: the component leaves the workspace (legacy removes it from .bitmap; the scope has the
    // deleted version, which export sends)
    // (one deleted with --update-main stays, marked: it's meant for main, where merging it removes it)
    let deleted: std::collections::HashSet<ComponentId> = preps
        .iter()
        .filter(|p| {
            p.s.pending_delete
                && p.entry
                    .config()
                    .and_then(|c| c.get("teambit.component/remove"))
                    .is_none_or(|r| r["removeOnMain"] != true)
        })
        .map(|p| p.s.id.clone())
        .collect();
    if !deleted.is_empty() {
        // (files a merge left until this snap - lane merge --no-snap - go too)
        for e in bitmap
            .entries
            .iter()
            .filter(|e| deleted.contains(&e.id()) && e.root_dir() != ".")
        {
            let abs = ws.root.join(e.root_dir());
            if abs.is_dir() {
                let _ = std::fs::remove_dir_all(&abs);
            }
        }
        bitmap.entries.retain(|e| !deleted.contains(&e.id()));
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    // manifest mode: the tags go into the package.json / Cargo.toml versions (and the ranges on them), with the tag
    let mut manifests = Vec::new();
    for (path, content) in &manifest_edits.files {
        manifests.push(rel_key(path).to_string_lossy().replace('\\', "/"));
        txn.file(path.clone(), content.clone());
    }
    manifests.sort();
    let manifest_notes = manifest_edits.notes.clone();
    let t_commit = std::time::Instant::now();
    txn.commit(&repo)?;
    if let Some((cascades, by)) = &pending_cascades {
        crate::cascade::record(&repo, cascades, by)?;
    }
    // the merge snaps consumed their unmerged.json entries
    for id in &merge_snapped {
        unmerged.remove(id);
    }
    unmerged.write(&repo)?;
    if !merge_snapped.is_empty() {
        crate::config_merge::remove_snapped_conflicts(
            &ws.root,
            &merge_snapped,
            !unmerged.is_empty(),
        )?;
    }
    crate::progress::log(&format!("snap: written in {:?}", t_commit.elapsed()));
    let _ = lane_heads;
    // like legacy: the new versions' packages in node_modules get their version (created when missing)
    if !snapped.is_empty() {
        let ids: Vec<String> = snapped.iter().map(|s| s.id.to_string()).collect();
        if let Err(e) = crate::install::link(ws, &ids, None) {
            crate::progress::log(&format!("snap: linking the new versions: {e:#}"));
        }
    }
    Ok(SnapReport {
        snapped,
        lane: lane_id,
        skipped,
        manifests,
        notes: manifest_notes,
    })
}

/// A hasher for interned graph ids (`u32` nodes, `(u32, u32, u16)` edges): a big snap puts millions of them in
/// sets, where SipHash was most of the time. (FxHash's mix; the ids are small dense integers, not attacker input.)
#[derive(Default, Clone, Copy)]
struct IdHasher(u64);

impl IdHasher {
    fn add(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.add(u64::from(*b));
        }
    }
    fn write_u16(&mut self, n: u16) {
        self.add(u64::from(n));
    }
    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
}

type IdSet<T> = std::collections::HashSet<T, std::hash::BuildHasherDefault<IdHasher>>;
type IdMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<IdHasher>>;

/// Graph nodes interned by `scope/name@version`, with their JSON (as stored, and serialized once).
#[derive(Default)]
struct Nodes {
    ids: HashMap<String, u32>,
    keys: Vec<String>,
    json: Vec<Value>,
    /// the node as legacy's flattened edges serialize it (ComponentID.serialize, JSON.stringify'd)
    edge_json: Vec<String>,
    kinds: Vec<String>,
}

impl Nodes {
    fn id(&mut self, n: &Value) -> u32 {
        let key = format!(
            "{}/{}@{}",
            n["scope"].as_str().unwrap_or(""),
            n["name"].as_str().unwrap_or(""),
            n["version"].as_str().unwrap_or("")
        );
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        self.insert(key, n.clone())
    }

    /// A node from its parts, building its JSON only the first time it's seen.
    fn id_parts(
        &mut self,
        scope: &str,
        name: &str,
        version: Option<&str>,
        key_buf: &mut String,
    ) -> u32 {
        key_buf.clear();
        key_buf.push_str(scope);
        key_buf.push('/');
        key_buf.push_str(name);
        key_buf.push('@');
        key_buf.push_str(version.unwrap_or(""));
        if let Some(id) = self.ids.get(key_buf.as_str()) {
            return *id;
        }
        let mut m = Map::new();
        m.insert("scope".into(), scope.into());
        m.insert("name".into(), name.into());
        if let Some(v) = version {
            m.insert("version".into(), v.into());
        }
        self.insert(key_buf.clone(), Value::Object(m))
    }

    fn insert(&mut self, key: String, n: Value) -> u32 {
        let id = self.json.len() as u32;
        self.edge_json.push(edge_node_json(
            n["scope"].as_str().unwrap_or(""),
            n["name"].as_str().unwrap_or(""),
            n["version"].as_str().unwrap_or(""),
        ));
        self.json.push(n);
        self.keys.push(key.clone());
        self.ids.insert(key, id);
        id
    }

    /// A graph parsed with its own `Nodes` (on another thread), in this one's ids.
    fn import(&mut self, local: &Nodes, g: Graph) -> Graph {
        let map: Vec<u32> = (0..local.json.len())
            .map(|i| match self.ids.get(&local.keys[i]) {
                Some(id) => *id,
                None => self.insert(local.keys[i].clone(), local.json[i].clone()),
            })
            .collect();
        let kinds: Vec<u16> = local.kinds.iter().map(|k| self.kind(k)).collect();
        Graph {
            flat: g.flat.iter().map(|n| map[*n as usize]).collect(),
            edges: g
                .edges
                .iter()
                .map(|(a, b, k)| (map[*a as usize], map[*b as usize], kinds[*k as usize]))
                .collect(),
        }
    }

    /// A node in the compact `scope/name@version` form.
    fn id_compact(&mut self, s: &str) -> u32 {
        let (cid, ver) = ComponentId::parse(s);
        self.id(
            &json!({ "scope": cid.scope, "name": cid.name, "version": ver.unwrap_or_default() }),
        )
    }

    fn kind(&mut self, k: &str) -> u16 {
        match self.kinds.iter().position(|x| x == k) {
            Some(i) => i as u16,
            None => {
                self.kinds.push(k.to_string());
                (self.kinds.len() - 1) as u16
            }
        }
    }

    /// Flattened edges as legacy writes them (Version.flattenedEdgeToSource → depEdgeToObject, JSON.stringify):
    /// `[{"source":{"scope":…,"name":…,"version":…},"target":{…},"type":"prod"},…]`. Legacy reads the compact
    /// array form too, but writes this one, and the Source's hash is of these bytes.
    fn edges_json(&self, edges: &[(u32, u32, u16)]) -> String {
        let mut out = String::with_capacity(edges.len() * 200);
        out.push('[');
        for (i, (src, tgt, kind)) in edges.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"source\":");
            out.push_str(&self.edge_json[*src as usize]);
            out.push_str(",\"target\":");
            out.push_str(&self.edge_json[*tgt as usize]);
            out.push_str(",\"type\":");
            out.push_str(&serde_json::to_string(&self.kinds[*kind as usize]).unwrap_or_default());
            out.push('}');
        }
        out.push(']');
        out
    }
}

/// A node as ComponentID.serialize gives it: scope, name, version, each only when set.
fn edge_node_json(scope: &str, name: &str, version: &str) -> String {
    let mut m = Map::new();
    if !scope.is_empty() {
        m.insert("scope".into(), scope.into());
    }
    m.insert("name".into(), name.into());
    if !version.is_empty() {
        m.insert("version".into(), version.into());
    }
    serde_json::to_string(&Value::Object(m)).unwrap_or_default()
}

/// legacy's FlattenedEdgesGetter graph (a cleargraph Graph): nodes in the order they were set, each node's successors
/// in the order their edges were set, one edge per (source, target) - setting it again relabels it in place.
#[derive(Default)]
struct MergedGraph {
    order: Vec<u32>,
    known: IdSet<u32>,
    out: IdMap<u32, Vec<(u32, u16)>>,
    at: IdMap<(u32, u32), usize>,
}

impl MergedGraph {
    fn node(&mut self, n: u32) {
        if self.known.insert(n) {
            self.order.push(n);
        }
    }

    fn edge(&mut self, (src, tgt, kind): (u32, u32, u16)) {
        self.node(src);
        self.node(tgt);
        let list = self.out.entry(src).or_default();
        match self.at.get(&(src, tgt)) {
            Some(&i) => list[i].1 = kind,
            None => {
                self.at.insert((src, tgt), list.len());
                list.push((tgt, kind));
            }
        }
    }

    /// graph.successorsSubgraph(root) (cleargraph's _successorsSubgraphUtil): a depth-first walk with a stack, a node's
    /// successors in their edges' order; an edge is recorded when it's popped, a node the first time it's reached.
    /// The flattened dependencies are those nodes but the root.
    fn successors_subgraph(&self, root: u32) -> Graph {
        let mut res = Graph::default();
        let mut reached: IdSet<u32> = IdSet::default();
        let mut expanded: IdSet<u32> = IdSet::default();
        reached.insert(root);
        expanded.insert(root);
        let mut stack: Vec<(u32, u32, u16)> = self
            .out
            .get(&root)
            .into_iter()
            .flatten()
            .rev()
            .map(|x| (root, x.0, x.1))
            .collect();
        while let Some((parent, n, kind)) = stack.pop() {
            if reached.insert(n) {
                res.flat.push(n);
            }
            res.edges.push((parent, n, kind));
            if expanded.insert(n) {
                stack.extend(
                    self.out
                        .get(&n)
                        .into_iter()
                        .flatten()
                        .rev()
                        .map(|x| (n, x.0, x.1)),
                );
            }
        }
        res
    }
}

/// A Version's direct edges (its dependencies → prod, dev dependencies → dev, component extensions → ext), from the
/// local scope or the fetched objects: legacy's addComponentsWithMissingFlattenedEdges, for a dependency an old Bit
/// versioned without flattened edges.
fn direct_edges(
    repo: &Repository,
    fetched: &HashMap<String, RawObject>,
    id: &ComponentId,
    version: &str,
    node: u32,
    nodes: &mut Nodes,
) -> Vec<(u32, u32, u16)> {
    let local = ModelComponent::load(repo, id)
        .ok()
        .flatten()
        .and_then(|m| m.resolve(version))
        .and_then(|h| Version::load(repo, &h).ok().flatten());
    let Some(ver) = local
        .or_else(|| Version::from_raw(fetched.get(&resolve_fetched(fetched, id, version)?)?).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, kind) in [("dependencies", "prod"), ("devDependencies", "dev")] {
        for d in ver.value[key].as_array().into_iter().flatten() {
            let k = nodes.kind(kind);
            out.push((node, nodes.id(&d["id"]), k));
        }
    }
    for e in ver.value["extensions"].as_array().into_iter().flatten() {
        if let Some(eid) = e
            .get("extensionId")
            .filter(|x| x.is_object() && x["version"].is_string())
        {
            let k = nodes.kind("ext");
            out.push((node, nodes.id(eid), k));
        }
    }
    out
}

/// A component's flattened dependencies and edges, as interned nodes.
#[derive(Clone, Default)]
struct Graph {
    flat: Vec<u32>,
    edges: Vec<(u32, u32, u16)>,
}

/// A version's flattened graph, to read a dependency's subgraph from: the nodes it reaches through the
/// edges, and those edges (a dependency's own flattened data is exactly that part of its dependents' graph).
struct ParentGraph {
    nodes: IdSet<u32>,
    /// its flattened edges, in the order the Version stores them (the order legacy adds them to its graph)
    edges: Vec<(u32, u32, u16)>,
}

impl ParentGraph {
    fn new(g: Graph) -> Self {
        ParentGraph {
            nodes: g.flat.into_iter().collect(),
            edges: g.edges,
        }
    }
}

/// Fetch the Versions of `deps` the local scope doesn't have: one request per scope, scopes in parallel.
/// The objects stay in memory (nothing is added to the local scope), like legacy. A dependency its own scope
/// doesn't have (a scope that lost it) comes from `fallback` - the dependents' scopes, which keep a copy of what
/// their components depend on (legacy's fallback).
/// A snap on a lane may not depend on a snap outside the lane's (or main's) history - one of another lane the
/// workspace has checked out (legacy throwForDepsFromAnotherLaneForComp). A dependency snapped in this run, or one the
/// previous version had at the same snap when that version is of this history, was validated already.
fn throw_for_deps_from_another_lane(
    repo: &Repository,
    bitmap: &crate::workspace::bitmap::BitMap,
    lane: &Lane,
    order: &[&ComponentStatus],
) -> Result<()> {
    for c in order {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == c.id) else {
            continue;
        };
        // the previous version and its dependencies: read only for a component with a dependency to check (most have
        // none - a big snap read every Version here for nothing)
        let mut previous_and_deps: Option<(Option<String>, Vec<String>)> = None;
        let mut previous_in_history: Option<bool> = None;
        for dep in &c.fs_component_deps {
            if order.iter().any(|o| o.id == *dep) {
                continue;
            }
            // (exported, at a snap: a tag is main's)
            let Some(dep_entry) = bitmap
                .entries
                .iter()
                .find(|e| e.id() == *dep && !e.scope().is_empty())
            else {
                continue;
            };
            let version = dep_entry.version();
            if !crate::hash::is_hash(version) {
                continue;
            }
            if previous_and_deps.is_none() {
                let previous = if entry.is_new() {
                    None
                } else {
                    ModelComponent::load(repo, &c.id)?.and_then(|m| m.resolve(entry.version()))
                };
                let deps: Vec<String> = match previous
                    .as_deref()
                    .map(|h| Version::load(repo, h))
                    .transpose()?
                    .flatten()
                {
                    Some(v) => {
                        let (runtime, dev) = v.component_dependencies();
                        runtime.into_iter().chain(dev).collect()
                    }
                    None => Vec::new(),
                };
                previous_and_deps = Some((previous, deps));
            }
            let (previous, previous_deps) = previous_and_deps.as_ref().unwrap();
            if previous_deps
                .iter()
                .any(|d| *d == format!("{dep}@{version}"))
            {
                let in_history = match previous_in_history {
                    Some(b) => b,
                    None => *previous_in_history.insert(
                        previous
                            .as_deref()
                            .map_or(Ok(false), |h| is_part_of_lane_or_main(repo, lane, &c.id, h))?,
                    ),
                };
                if in_history {
                    continue;
                }
            }
            if !is_part_of_lane_or_main(repo, lane, dep, version)? {
                bail!(
                    "unable to tag/snap {}, it has a dependency {dep}@{version} which is not part of current lane \"{}\" history.\none option to resolve this is installing {dep} via \"{BIT} install\", which installs the version from main.\nanother option, in case this dependency is not in main yet is to remove all references of this dependency in the code and then tag/snap.",
                    c.id,
                    lane.id.name
                );
            }
        }
    }
    Ok(())
}

/// Whether `hash` of `id` is in `lane`'s history or main's (legacy Scope.isPartOfLaneHistoryOrMain). Without the
/// objects to tell, it counts as part of it.
fn is_part_of_lane_or_main(
    repo: &Repository,
    lane: &Lane,
    id: &ComponentId,
    hash: &str,
) -> Result<bool> {
    let lane_head = lane.head_of(id).or_else(|| lane.update_dependents.get(id));
    if lane_head.is_some_and(|h| h == hash) {
        return Ok(true);
    }
    let Some(model) = ModelComponent::load(repo, id)? else {
        return Ok(true);
    };
    if model.head().is_some_and(|h| h == hash) {
        return Ok(true);
    }
    let Some(version) = Version::load(repo, hash)? else {
        return Ok(true);
    };
    let origin = &version.value["origin"];
    if origin["lane"]["scope"] == lane.id.scope.as_str()
        && origin["lane"]["name"] == lane.id.name.as_str()
    {
        return Ok(true);
    }
    if origin.is_object() && origin["lane"].is_null() {
        return Ok(true);
    }
    let graph = crate::heads::VersionGraph::load(repo, id)?;
    for head in lane_head.cloned().into_iter().chain(model.head()) {
        if graph.ancestors(&head)?.iter().any(|h| h == hash) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a snap's fetch rounds learned that holds for the rest of it: each dependent asks for its dependencies in
/// its own round, and asking again what failed costs every round the same wait (offline: a DNS lookup that times
/// out per scope).
#[derive(Default)]
struct FetchMemo {
    /// scopes that failed with a network error (no DNS, no route, refused, timed out): unreachable for this snap
    unreachable: std::collections::HashSet<String>,
    /// `id@version`s every scope asked answered without (a genuine "not found", from reachable scopes)
    not_found: std::collections::HashSet<String>,
}

impl FetchMemo {
    /// Records a scope's failed fetch: a network error makes it unreachable, anything else (an error answer) doesn't.
    fn failed(&mut self, scope: &str, e: &anyhow::Error) {
        if crate::remote::is_unreachable(e) && self.unreachable.insert(scope.to_string()) {
            crate::progress::log(&format!(
                "snap: {scope} is unreachable ({e:#}): not asked again in this snap"
            ));
        }
    }
}

fn prefetch_versions(
    repo: &Repository,
    remote: &mut Option<crate::remote::Remote>,
    fetched: &mut HashMap<String, RawObject>,
    deps: &[(ComponentId, String)],
    fallback: &[String],
    present: &mut std::collections::HashSet<(ComponentId, String)>,
    memo: &mut FetchMemo,
) -> Result<()> {
    let have = |fetched: &HashMap<String, RawObject>, id: &ComponentId, version: &str| -> bool {
        let local = ModelComponent::load(repo, id)
            .ok()
            .flatten()
            .and_then(|m| m.resolve(version))
            .is_some_and(|h| repo.has(&h));
        local || resolve_fetched(fetched, id, version).is_some_and(|h| fetched.contains_key(&h))
    };
    // a version found (local or fetched) stays so for the rest of the snap: `present` keeps it from being looked
    // up again for every dependent
    let todo: Vec<(ComponentId, String)> = deps
        .iter()
        .filter(|k| !k.1.is_empty() && !present.contains(*k))
        .cloned()
        .collect();
    let deps = todo.as_slice();
    // what earlier snaps fetched (any workspace): versions don't change, so they're not asked for again
    // (each version looked up and read in parallel: a big snap has hundreds of dependencies)
    let found: Vec<Option<Vec<(String, RawObject)>>> = {
        use rayon::prelude::*;
        let fetched = &*fetched;
        deps.par_iter()
            .map(|key| {
                if have(fetched, &key.0, &key.1) {
                    None
                } else {
                    Some(dep_cache::entry(fetched, &key.0, &key.1))
                }
            })
            .collect()
    };
    for (key, f) in deps.iter().zip(found) {
        match f {
            None => {
                present.insert(key.clone());
            }
            Some(objs) => fetched.extend(objs),
        }
    }
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut wanted = 0;
    for (id, version) in deps {
        if !present.contains(&(id.clone(), version.clone())) && !have(fetched, id, version) {
            let s = format!("{id}@{version}");
            if memo.not_found.contains(&s) {
                continue;
            }
            wanted += 1;
            if memo.unreachable.contains(&id.scope) {
                continue;
            }
            let list = by_scope.entry(id.scope.clone()).or_default();
            if !list.contains(&s) {
                list.push(s);
            }
        }
    }
    // (only unreachable scopes have them: the dependents' scopes may still)
    if wanted == 0 || (by_scope.is_empty() && fallback.iter().all(|s| memo.unreachable.contains(s)))
    {
        return Ok(());
    }
    let r = remote.get_or_insert_with(crate::remote::Remote::new);
    let n: usize = by_scope.values().map(|v| v.len()).sum();
    if n > 0 {
        crate::progress::phase(
            format!(
                "fetching {n} dependency versions from {} scopes",
                by_scope.len()
            ),
            0,
        );
    }
    let opts = json!({ "type": "component", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true, "includeVersionHistory": false });
    let results: Vec<Result<Vec<crate::remote::RawFetched>>> = std::thread::scope(|sc| {
        let handles: Vec<_> = by_scope
            .iter()
            .map(|(scope, ids)| sc.spawn(|| r.fetch(scope, ids, opts.clone())))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow!("fetch thread panicked")))
            })
            .collect()
    });
    let mut first_err = None;
    // what a scope didn't answer about (skipped as unreachable, or failed): not known to be missing
    let mut unanswered: std::collections::HashSet<String> = deps
        .iter()
        .filter(|(id, _)| memo.unreachable.contains(&id.scope))
        .map(|(id, v)| format!("{id}@{v}"))
        .collect();
    for ((scope, ids), res) in by_scope.iter().zip(results) {
        match res {
            Ok(objs) => {
                for f in objs {
                    fetched.insert(f.hash.clone(), f.object);
                }
            }
            Err(e) => {
                memo.failed(scope, &e);
                unanswered.extend(ids.iter().cloned());
                first_err.get_or_insert(e);
            }
        }
    }
    // what's still missing: from the dependents' scopes
    let mut missing: Vec<String> = deps
        .iter()
        .filter(|(id, v)| !v.is_empty() && !have(fetched, id, v))
        .map(|(id, v)| format!("{id}@{v}"))
        .filter(|s| !memo.not_found.contains(s))
        .collect();
    missing.dedup();
    // (a version is "not found" only when every scope it was asked from answered without it)
    for scope in fallback {
        if missing.is_empty() {
            break;
        }
        if memo.unreachable.contains(scope) {
            unanswered.extend(missing.iter().cloned());
            continue;
        }
        let res = r.fetch(scope, &missing, opts.clone());
        if let Err(e) = &res {
            memo.failed(scope, e);
            unanswered.extend(missing.iter().cloned());
        }
        if let Ok(objs) = res {
            for f in objs {
                fetched.insert(f.hash.clone(), f.object);
            }
            missing.retain(|s| {
                let (id, v) = s
                    .rsplit_once('@')
                    .map(|(i, v)| (ComponentId::parse(i).0, v.to_string()))
                    .unwrap_or_default();
                let id = deps
                    .iter()
                    .find(|(d, _)| d.to_string() == s.rsplit_once('@').map(|(i, _)| i).unwrap_or(s))
                    .map(|(d, _)| d.clone())
                    .unwrap_or(id);
                !have(fetched, &id, &v)
            });
        }
    }
    memo.not_found
        .extend(missing.iter().filter(|s| !unanswered.contains(*s)).cloned());
    for (id, version) in deps {
        if !version.is_empty() {
            dep_cache::store(fetched, id, version);
        }
    }
    // a fetch that failed (offline, a scope down) doesn't fail the snap: what's still missing stays unfetched, and
    // each one's flattened dependencies come from the previous version's graph (legacy FlattenedEdgesGetter: "found
    // in previous versions"); only a dependency that graph lacks too fails, where its graph is read
    if !missing.is_empty() {
        let why = first_err.map(|e| format!("{e:#}")).unwrap_or_else(|| {
            if missing.iter().any(|s| unanswered.contains(s)) {
                "their scopes are unreachable".into()
            } else {
                "not found".into()
            }
        });
        crate::progress::log(&format!("snap: {} dependency versions not fetched ({why}): their flattened dependencies come from the previous versions", missing.len()));
    }
    Ok(())
}

/// `id@version`'s Version hash among the fetched objects: by the fetched component object, else as the snap cache
/// resolved it
fn resolve_fetched(
    fetched: &HashMap<String, RawObject>,
    id: &ComponentId,
    version: &str,
) -> Option<String> {
    if let Some(o) = fetched.get(&dep_cache::resolved_key(id, version)) {
        return String::from_utf8(o.body.clone()).ok();
    }
    ModelComponent::from_raw(fetched.get(&id.object_hash())?)
        .ok()?
        .resolve(version)
}

/// Dependency versions snaps fetched, on disk under ~/.bitx/cache/dep-versions, shared by workspaces: a Version's
/// flattened dependencies and edges never change (signing adds build data, which snap doesn't read), and neither
/// does what a tag points to. `index/<sha1(id@version)>` holds the Version's hash, `objects/<hash>` the Version and
/// its flattened refs as fetched (compressed). An entry is used only when complete.
mod dep_cache {
    use super::*;

    fn dir() -> std::path::PathBuf {
        crate::platform::bitx_dir()
            .join("cache")
            .join("dep-versions")
    }

    /// the key `fetched` keeps a cached resolution under (never an object hash)
    pub(super) fn resolved_key(id: &ComponentId, version: &str) -> String {
        format!("@resolved:{id}@{version}")
    }

    fn index_path(id: &ComponentId, version: &str) -> std::path::PathBuf {
        dir()
            .join("index")
            .join(crate::hash::sha1_hex(format!("{id}@{version}").as_bytes()))
    }

    fn refs(v: &RawObject) -> Vec<String> {
        let Ok(value) = serde_json::from_slice::<Value>(&v.body) else {
            return vec![];
        };
        ["flattenedDependenciesRef", "flattenedEdgesRef"]
            .iter()
            .filter_map(|k| value[*k].as_str().map(String::from))
            .collect()
    }

    fn read(hash: &str) -> Option<RawObject> {
        let bytes = std::fs::read(dir().join("objects").join(hash)).ok()?;
        let mut o = RawObject::decompress(&bytes).ok()?;
        o.hash = hash.to_string();
        Some(o)
    }

    /// The objects to add to `fetched` for `id@version` from the cache, keyed as `fetched` keeps them: its flattened
    /// refs, the Version and its resolution (none when the entry is missing or incomplete).
    pub(super) fn entry(
        fetched: &HashMap<String, RawObject>,
        id: &ComponentId,
        version: &str,
    ) -> Vec<(String, RawObject)> {
        let Some(hash) = std::fs::read_to_string(index_path(id, version))
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| crate::hash::is_hash(h))
        else {
            return vec![];
        };
        let Some(v) = read(&hash) else { return vec![] };
        let mut objs = vec![];
        for r in refs(&v) {
            match fetched.get(&r).cloned().or_else(|| read(&r)) {
                Some(o) => objs.push((o.hash.clone(), o)),
                None => return vec![], // incomplete: fetched again
            }
        }
        objs.push((hash.clone(), v));
        objs.push((
            resolved_key(id, version),
            RawObject::new(
                crate::object::ObjectType::Source,
                String::new(),
                hash.into_bytes(),
            ),
        ));
        objs
    }

    pub(super) fn store(fetched: &HashMap<String, RawObject>, id: &ComponentId, version: &str) {
        let index = index_path(id, version);
        if index.exists() {
            return;
        }
        let Some(hash) = resolve_fetched(fetched, id, version) else {
            return;
        };
        let Some(v) = fetched.get(&hash) else { return };
        let objects = dir().join("objects");
        if std::fs::create_dir_all(&objects).is_err()
            || std::fs::create_dir_all(index.parent().unwrap()).is_err()
        {
            return;
        }
        let write = |o: &RawObject| -> bool {
            let path = objects.join(&o.hash);
            if path.exists() {
                return true;
            }
            let Ok(bytes) = o.compress() else {
                return false;
            };
            // written whole, then renamed: a concurrent snap never reads half an object
            let tmp = objects.join(format!(".{}.{}", o.hash, std::process::id()));
            std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_ok()
        };
        for r in refs(v) {
            match fetched.get(&r) {
                Some(o) if write(o) => {}
                _ => return,
            }
        }
        if write(v) {
            let tmp = index.with_extension(format!("tmp{}", std::process::id()));
            if std::fs::write(&tmp, &hash).is_ok() {
                let _ = std::fs::rename(&tmp, &index);
            }
        }
    }
}

/// A stored version's flattened dependencies and edges (inline or by ref), from the local scope or the
/// objects `prefetch_versions` fetched.
fn stored_flattened(
    repo: &Repository,
    fetched: &HashMap<String, RawObject>,
    id: &ComponentId,
    version: &str,
    nodes: &mut Nodes,
) -> Result<Graph> {
    let local = ModelComponent::load(repo, id)?
        .and_then(|m| m.resolve(version))
        .map(|h| Version::load(repo, &h))
        .transpose()?
        .flatten();
    let ver = match local {
        Some(v) => v,
        None => {
            let h = resolve_fetched(fetched, id, version).ok_or_else(|| {
                anyhow!("{id}@{version} is not available locally or on {}", id.scope)
            })?;
            let obj = fetched
                .get(&h)
                .ok_or_else(|| anyhow!("{} didn't return {id}@{version}", id.scope))?;
            Version::from_raw(obj)?
        }
    };
    flattened_of(repo, fetched, &ver, nodes)
}

/// A Version's flattened dependencies and edges (inline, or by ref from the local scope / fetched objects).
fn flattened_of(
    repo: &Repository,
    fetched: &HashMap<String, RawObject>,
    ver: &Version,
    nodes: &mut Nodes,
) -> Result<Graph> {
    use std::borrow::Cow;
    #[derive(serde::Deserialize)]
    struct RawNode<'a> {
        #[serde(borrow)]
        scope: Cow<'a, str>,
        #[serde(borrow)]
        name: Cow<'a, str>,
        #[serde(borrow, default)]
        version: Option<Cow<'a, str>>,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum RawEdge<'a> {
        // compact form: [source, target, type]
        Compact(
            #[serde(borrow)] Cow<'a, str>,
            #[serde(borrow)] Cow<'a, str>,
            #[serde(borrow)] Cow<'a, str>,
        ),
        Full {
            #[serde(borrow)]
            source: RawNode<'a>,
            #[serde(borrow)]
            target: RawNode<'a>,
            #[serde(borrow, rename = "type")]
            kind: Cow<'a, str>,
        },
    }
    let mut key_buf = String::new();
    let load_obj = |h: &str| -> Result<Option<RawObject>> {
        if let Some(o) = fetched.get(h) {
            return Ok(Some(o.clone()));
        }
        repo.load(h)
    };
    let mut g = Graph::default();
    let mut flat_vals: Vec<Value> = ver
        .value
        .get("flattenedDependencies")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    if let Some(r) = ver.value["flattenedDependenciesRef"].as_str() {
        if let Some(o) = load_obj(r)? {
            flat_vals = serde_json::from_slice(&o.body)?;
        }
    }
    for x in &flat_vals {
        g.flat.push(match x.as_str() {
            Some(s) => nodes.id_compact(s),
            None => nodes.id(x),
        });
    }
    let mut add = |e: RawEdge, nodes: &mut Nodes| match e {
        RawEdge::Compact(a, b, k) => {
            let e = (nodes.id_compact(&a), nodes.id_compact(&b), nodes.kind(&k));
            g.edges.push(e);
        }
        RawEdge::Full {
            source,
            target,
            kind,
        } => {
            let s = nodes.id_parts(
                &source.scope,
                &source.name,
                source.version.as_deref(),
                &mut key_buf,
            );
            let t = nodes.id_parts(
                &target.scope,
                &target.name,
                target.version.as_deref(),
                &mut key_buf,
            );
            let e = (s, t, nodes.kind(&kind));
            g.edges.push(e);
        }
    };
    if let Some(r) = ver.value["flattenedEdgesRef"].as_str() {
        if let Some(o) = load_obj(r)? {
            for e in serde_json::from_slice::<Vec<RawEdge>>(&o.body)? {
                add(e, nodes);
            }
        }
    } else if let Some(inline) = ver.value.get("flattenedEdges").filter(|v| v.is_array()) {
        let text = serde_json::to_vec(inline)?;
        for e in serde_json::from_slice::<Vec<RawEdge>>(&text)? {
            add(e, nodes);
        }
    }
    Ok(g)
}

/// `docs_in_parallel`, for the files and docs files not parsed before: a file's docs are what the parser makes of its
/// content and relative path, kept by those (and the runtime's parser) in the workspace's
/// node_modules/.cache/bitx-docs.json - a snap of unchanged components then starts no host at all. One file, read
/// and written whole: thousands of small ones cost more than the parsing where file access is watched. All or
/// nothing as before: when parsing the rest fails, nothing is returned.
fn docs_cached(
    ws_root: &std::path::Path,
    bit_dir: &std::path::Path,
    files: &[Value],
    mdx: &[&String],
) -> Result<(Vec<Value>, Vec<Value>)> {
    use rayon::prelude::*;
    // (entries of files no snap asks for anymore stay until the cache outgrows this; then only this snap's stay)
    const MAX_ENTRIES: usize = 100_000;
    let path = ws_root
        .join("node_modules")
        .join(".cache")
        .join("bitx-docs.json");
    let parser = crate::platform::canonicalize(bit_dir)
        .unwrap_or_else(|_| bit_dir.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let key = |kind: &str, relative: &str, content: &str| {
        sha1_hex(format!("{parser}\0{kind}\0{relative}\0{content}").as_bytes())
    };
    let file_keys: Vec<String> = files
        .par_iter()
        .map(|f| {
            key(
                "docs",
                f["relative"].as_str().unwrap_or(""),
                f["content"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let mdx_keys: Vec<String> = mdx.par_iter().map(|c| key("mdx", "", c)).collect();
    let mut cache: Map<String, Value> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut file_docs: Vec<Option<Value>> =
        file_keys.iter().map(|k| cache.get(k).cloned()).collect();
    let mut mdx_docs: Vec<Option<Value>> = mdx_keys.iter().map(|k| cache.get(k).cloned()).collect();
    let file_misses: Vec<usize> = (0..files.len())
        .filter(|i| file_docs[*i].is_none())
        .collect();
    let mdx_misses: Vec<usize> = (0..mdx.len()).filter(|i| mdx_docs[*i].is_none()).collect();
    if !file_misses.is_empty() || !mdx_misses.is_empty() {
        let todo: Vec<Value> = file_misses.iter().map(|i| files[*i].clone()).collect();
        let todo_mdx: Vec<&String> = mdx_misses.iter().map(|i| mdx[*i]).collect();
        let (results, mdx_results) = docs_in_parallel(bit_dir, &todo, &todo_mdx)?;
        for (i, d) in file_misses.into_iter().zip(results) {
            cache.insert(file_keys[i].clone(), d.clone());
            file_docs[i] = Some(d);
        }
        for (i, m) in mdx_misses.into_iter().zip(mdx_results) {
            cache.insert(mdx_keys[i].clone(), m.clone());
            mdx_docs[i] = Some(m);
        }
        if cache.len() > MAX_ENTRIES {
            let used: std::collections::HashSet<&String> =
                file_keys.iter().chain(&mdx_keys).collect();
            cache.retain(|k, _| used.contains(k));
        }
        // (written whole, then renamed: a concurrent snap never reads half of it)
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        if path
            .parent()
            .is_some_and(|d| std::fs::create_dir_all(d).is_ok())
            && serde_json::to_vec(&cache).is_ok_and(|b| std::fs::write(&tmp, b).is_ok())
        {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    // (a short answer - never, the host answers every file - leaves the rest out, as before)
    Ok((
        file_docs.into_iter().map_while(|d| d).collect(),
        mdx_docs.into_iter().map_while(|d| d).collect(),
    ))
}

/// The code docs of `files` and the frontmatter of the `mdx` docs files, by legacy's parsers in env hosts. Each file
/// is parsed on its own, from its content and relative path (a big snap has hundreds, ~12ms each): several hosts
/// take small batches off a shared queue (a component's files can be much slower than another's), and the results
/// come back in the files' order. All or nothing, like a single host: one failing fails the batch.
fn docs_in_parallel(
    bit_dir: &std::path::Path,
    files: &[Value],
    mdx: &[&String],
) -> Result<(Vec<Value>, Vec<Value>)> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    // (a host takes ~0.4s to load the parsers: a small snap stays in one)
    const BATCH: usize = 8;
    const FILES_PER_HOST: usize = 40;
    let batches: Vec<&[Value]> = files.chunks(BATCH).collect();
    let hosts = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8)
        .min(files.len().div_ceil(FILES_PER_HOST))
        .max(1);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let done: std::sync::Mutex<Vec<Vec<Value>>> =
        std::sync::Mutex::new(vec![Vec::new(); batches.len()]);
    let job = |files: &[Value], mdx: &[&String]| json!({ "type": "docs", "bitDir": bit_dir, "files": files, "mdx": mdx });
    let mdx_results = std::thread::scope(|sc| -> Result<Vec<Value>> {
        let workers: Vec<_> = (0..hosts)
            .map(|_| {
                sc.spawn(|| -> Result<()> {
                    let host = crate::env_host::EnvHost::new();
                    while !failed.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(b) = batches.get(i) else { break };
                        let r = host
                            .call(job(b, &[]))
                            .inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
                        done.lock().unwrap()[i] =
                            r["results"].as_array().cloned().unwrap_or_default();
                    }
                    Ok(())
                })
            })
            .collect();
        let mdx_job = (!mdx.is_empty())
            .then(|| sc.spawn(|| crate::env_host::EnvHost::new().call(job(&[], mdx))));
        for w in workers {
            w.join()
                .unwrap_or_else(|_| Err(anyhow!("a docs host thread panicked")))?;
        }
        Ok(match mdx_job {
            Some(h) => h
                .join()
                .unwrap_or_else(|_| Err(anyhow!("a docs host thread panicked")))?["mdx"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            None => Vec::new(),
        })
    })?;
    Ok((
        done.into_inner().unwrap().into_iter().flatten().collect(),
        mdx_results,
    ))
}

/// A component whose configured env isn't the one its envs data records (`bitx env set`, a merge bringing another
/// env): the data the env contributes is the configured env's, like legacy recalculates it from the env it loads - a
/// Version whose envs config and data name different envs is one bit.cloud refuses ("env id X is different from the
/// id in the envs aspect config Y"). The builder's planned tasks, the package.json changes and the dependency graph
/// follow from the envs data later in the snap.
/// `calculated`: the env the component's config resolves to now ([`crate::fs_version::FsIssues::env`]) - with nothing on
/// the envs aspect's config, the first env among its aspects (legacy's calculateEnvId), which may not be the one an
/// older snap recorded (its env didn't load then, and Bit fell back to its default env).
pub(crate) fn align_env_data(
    v: &mut Value,
    repo: &Repository,
    ctx: &crate::fs_version::WorkspaceContext,
    id: &ComponentId,
    main_file: &str,
    calculated: Option<&str>,
) {
    use crate::env_aspects::PREVIEW_ASPECT;
    let bare = |s: &str| s.split('@').next().unwrap_or(s).to_string();
    let Some(exts) = v["extensions"].as_array() else {
        return;
    };
    let Some(envs) = exts
        .iter()
        .find(|e| ext_id(e).as_deref() == Some(crate::fs_version::ENVS_ASPECT))
    else {
        return;
    };
    let configured = envs["config"]["env"]
        .as_str()
        .map(bare)
        .or_else(|| calculated.map(bare));
    let (Some(configured), Some(recorded)) = (configured, envs["data"]["id"].as_str().map(bare))
    else {
        return;
    };
    if configured == recorded {
        return;
    }
    // the env with the version its extension entry pins (a custom env), else as configured (a core env)
    let env = exts
        .iter()
        .find_map(|e| {
            let x = &e["extensionId"];
            (x.is_object()
                && format!(
                    "{}/{}",
                    x["scope"].as_str().unwrap_or_default(),
                    x["name"].as_str().unwrap_or_default()
                ) == configured)
                .then(|| {
                    x["version"]
                        .as_str()
                        .map(|ver| format!("{configured}@{ver}"))
                })
                .flatten()
        })
        .unwrap_or_else(|| configured.clone());
    // an exported env is asked the way the snap asks envs (the batch probe, which loads it as the workspace does) before
    // its data is read; one at a time, so components realigned to the same env share one answer
    if env.contains('@')
        && !crate::env_policy::is_core_env(&env)
        && !ctx.components.contains_key(&ctx.parse_id(&configured).0)
    {
        static ASKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        let _ =
            crate::env_aspects::prewarm(&ctx.root, &[(env.clone(), false, main_file.to_string())]);
    }
    let wanted = crate::env_aspects::for_new_component(
        &ctx.root,
        repo,
        &ctx.components,
        id,
        &env,
        main_file,
    );
    let rel_paths: Vec<String> = v["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["relativePath"].as_str().map(String::from))
        .collect();
    let Some(exts) = v["extensions"].as_array_mut() else {
        return;
    };
    for (name, data) in wanted {
        // the dev-file patterns are the env's (keyed by aspect and env), and the files they match
        if name == crate::fs_version::DEV_FILES_ASPECT {
            let Some(e) = exts.iter_mut().find(|e| ext_id(e).as_deref() == Some(name)) else {
                continue;
            };
            let mut pat_map = Map::new();
            let mut files_map = Map::new();
            for (k, pats) in data["devPatterns"].as_object().into_iter().flatten() {
                let list: Vec<String> = pats
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str().map(String::from))
                    .collect();
                let set = crate::fs_version::dev_globset(&list);
                pat_map.insert(k.clone(), json!(list));
                files_map.insert(
                    k.clone(),
                    json!(rel_paths
                        .iter()
                        .filter(|p| set.is_match(p))
                        .collect::<Vec<_>>()),
                );
            }
            e["data"] = json!({ "devPatterns": Value::Object(pat_map), "devFiles": Value::Object(files_map) });
            continue;
        }
        if name != crate::fs_version::ENVS_ASPECT && name != PREVIEW_ASPECT {
            continue;
        }
        if let Some(e) = exts.iter_mut().find(|e| ext_id(e).as_deref() == Some(name)) {
            // an env component's own descriptor (`self`) stays: it describes the component, not its env
            let keep_self = e["data"].get("self").cloned();
            e["data"] = data;
            if let Some(s) = keep_self {
                e["data"]["self"] = s;
            }
        }
    }
}

/// Env aspects a stored version lacks (its first snap was made without them, e.g. preview, compositions
/// and docs by an older bitx) are added in legacy's order, before the builder, so the snap computes them.
/// A version an older Bit made (Version schema "1.0.0") lacks what Bit records now: legacy 2.2.x recomputes the
/// env's aspect data on load, so the schema aspect's data (appended after the stored aspects, where legacy's
/// upsert puts a new one) and the env's current preview settings are recorded.
pub(crate) fn fill_env_aspects(
    base: &mut Version,
    repo: &Repository,
    ctx: &crate::fs_version::WorkspaceContext,
    id: &ComponentId,
    main_file: &str,
) {
    use crate::env_aspects::{COMPOSITIONS_ASPECT, DOCS_ASPECT, PREVIEW_ASPECT, SCHEMA_ASPECT};
    let has = |v: &Version, name: &str| {
        v.value["extensions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|e| ext_id(e).as_deref() == Some(name)))
    };
    let lacks_env_aspects = ![PREVIEW_ASPECT, COMPOSITIONS_ASPECT, DOCS_ASPECT]
        .iter()
        .all(|n| has(base, n));
    let older_bit = base.value["schema"]
        .as_str()
        .is_some_and(|s| s != CURRENT_VERSION_SCHEMA);
    // a version without the schema aspect (an older Bit's, also one of schema "2.0.0"): legacy adds the aspects its load
    // computes after the stored ones, in the order it computes them
    let appends = older_bit || !has(base, SCHEMA_ASPECT);
    // a version without the pkg aspect's data (an older bitx's, its env data from a source without it): legacy records
    // it on every component, upserted after the stored aspects when it loads one that lacks it
    let lacks_pkg = !has(base, crate::env_aspects::PKG_ASPECT);
    if !lacks_env_aspects && !appends && !lacks_pkg {
        return;
    }
    // (the env at the version the Version pins: what the env component's own Version and the env's cache are keyed by)
    let Some(env) = env_of(&base.value).or_else(|| base.env()) else {
        return;
    };
    let wanted = crate::env_aspects::for_new_component(
        &ctx.root,
        repo,
        &ctx.components,
        id,
        &env,
        main_file,
    );
    let Some(exts) = base.value["extensions"].as_array_mut() else {
        return;
    };
    for (name, data) in wanted {
        if let Some(e) = exts.iter_mut().find(|e| ext_id(e).as_deref() == Some(name)) {
            // the preview settings as the env gives them now (legacy's preview data replaces the stored one on load)
            if appends
                && name == PREVIEW_ASPECT
                && data
                    .as_object()
                    .is_some_and(|d| d.keys().any(|k| e["data"].get(k).is_none()))
            {
                e["data"] = data;
            }
            continue;
        }
        // (only the missing pkg data, the env aspects all there: appended, as legacy's upsert adds it)
        if !lacks_env_aspects && !appends && name != crate::env_aspects::PKG_ASPECT {
            continue;
        }
        let at = if appends || !lacks_env_aspects {
            exts.len()
        } else {
            exts.iter()
                .position(|e| ext_id(e).as_deref() == Some(crate::env_aspects::BUILDER_ASPECT))
                .unwrap_or(exts.len())
        };
        exts.insert(at, json!({ "name": name, "config": {}, "data": data }));
    }
}

/// An env component: its envs data describes itself (`self`).
/// The .md/.mdx file the docs aspect read the component's doc from.
fn docs_doc_file(v: &Value) -> Option<String> {
    let exts = v["extensions"].as_array()?;
    let path = exts
        .iter()
        .find(|e| ext_id(e).as_deref() == Some("teambit.docs/docs"))?["data"]["doc"]["filePath"]
        .as_str()?;
    (path.ends_with(".md") || path.ends_with(".mdx")).then(|| path.to_string())
}

fn is_env_component(v: &Value) -> bool {
    v["extensions"].as_array().into_iter().flatten().any(|e| {
        ext_id(e).as_deref() == Some("teambit.envs/envs") && e["data"].get("self").is_some()
    })
}

/// A Version's env as `id@version` (the envs aspect's id, the version its extension entry pins).
/// Whether a Version was made by an older major of Bit (0.x, 1.x): what it recorded about its env is that Bit's view.
fn older_bit_major(v: &Value) -> bool {
    v["bitVersion"]
        .as_str()
        .is_some_and(|b| b.starts_with("0.") || b.starts_with("1."))
}

pub(crate) fn env_of(v: &Value) -> Option<String> {
    env_of_extensions(v["extensions"].as_array()?)
}

fn env_of_extensions(exts: &[Value]) -> Option<String> {
    let id = exts
        .iter()
        .find(|e| ext_id(e).as_deref() == Some("teambit.envs/envs"))?["data"]["id"]
        .as_str()?
        .to_string();
    let ver = exts.iter().find_map(|e| {
        let x = &e["extensionId"];
        (x.is_object()
            && format!(
                "{}/{}",
                x["scope"].as_str().unwrap_or_default(),
                x["name"].as_str().unwrap_or_default()
            ) == id)
            .then(|| x["version"].as_str().map(String::from))
            .flatten()
    });
    Some(match ver {
        Some(v) => format!("{id}@{v}"),
        None => id,
    })
}

/// The builder's `plannedTasks`: reuse the parent's when it had planned tasks; otherwise rebuild the plan
/// from the tasks it executed (bit.cloud recomputes the plan when it builds).
pub(crate) fn planned_tasks(_repo: &Repository, data: &Value) -> Value {
    if let Some(p) = data.get("plannedTasks") {
        return p.clone();
    }
    let pipeline = data["pipeline"].as_array().cloned().unwrap_or_default();
    Value::Array(crate::env_aspects::planned_from_pipeline(&pipeline))
}

/// Where legacy's load slot puts a preview entry a Version didn't have: appended after what the component configures
/// and what the slot added before it (envs, dependency resolver, dev files, schema, pkg), so before the trailing run of
/// entries the slot adds after it (compositions, docs, application, workspace root) and the builder's - never before
/// one of those the component configures itself, which keeps its configured place, ahead of the env aspects.
fn preview_slot(exts: &[Value]) -> usize {
    const LATER: [&str; 5] = [
        crate::env_aspects::COMPOSITIONS_ASPECT,
        crate::env_aspects::DOCS_ASPECT,
        crate::env_aspects::BUILDER_ASPECT,
        "teambit.harmony/application",
        WORKSPACE_ROOT_ASPECT,
    ];
    let mut at = exts.len();
    while at > 0 && ext_id(&exts[at - 1]).is_some_and(|n| LATER.contains(&n.as_str())) {
        at -= 1;
    }
    at
}

/// The application aspect's data for an app component (legacy calcAppOnLoad `{ appName, type: app.applicationType }`:
/// an app reporting no type - a plain bit-app - has `appName` alone, the undefined `type` never serialized).
fn app_data(app_name: &str, app_type: Option<&str>) -> Value {
    match app_type {
        Some(t) => json!({ "appName": app_name, "type": t }),
        None => json!({ "appName": app_name }),
    }
}

/// The starting point of a new component's first Version: no parent, so everything comes from the
/// workspace (variants / component config), with legacy's default env when none is configured.
pub(crate) fn new_component_base(
    repo: &Repository,
    ctx: &crate::fs_version::WorkspaceContext,
    entry: &crate::workspace::BitMapEntry,
    ignore: &WorkspaceIgnore,
    root_dirs: &[String],
) -> Result<Version> {
    let id = entry.id();
    let owner = id
        .scope
        .split_once('.')
        .map(|(o, _)| o.to_string())
        .unwrap_or_else(|| id.scope.clone());
    let skeleton = |extensions: Vec<Value>| {
        json!({
            "files": [], "mainFile": entry.main_file(), "bindingPrefix": format!("@{owner}"), "schema": "2.0.0", "docs": [],
            "dependencies": [], "devDependencies": [], "flattenedDependencies": [], "extensions": extensions,
            "packageDependencies": {}, "devPackageDependencies": {}, "peerPackageDependencies": {}, "overrides": {},
            "packageJsonChangedProps": {}, "modified": [],
        })
    };
    // first pass: which extensions the workspace configures for it
    let probe = Version {
        hash: String::new(),
        value: skeleton(vec![]),
    };
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs
        .iter()
        .filter(|d| d.starts_with(&prefix) && d.len() > prefix.len())
        .cloned()
        .collect();
    let files = component_files(ignore, entry.root_dir(), &nested)?;
    let hashes: std::collections::BTreeMap<String, String> = files
        .iter()
        .map(|f| (f.relative_path.clone(), String::new()))
        .collect();
    let (_, issues) = crate::fs_version::from_filesystem(ctx, entry, &files, &hashes, &probe)?;
    let env = issues
        .env
        .clone()
        .unwrap_or_else(|| "teambit.harmony/node".to_string());
    let env_bare = env.split('@').next().unwrap_or(&env).to_string();
    let mut exts: Vec<Value> = Vec::new();
    let mut has_envs = false;
    for (name, cfg, ver) in &issues.extensions {
        let cfg = if cfg.is_object() {
            cfg.clone()
        } else {
            json!({})
        };
        if name == crate::fs_version::ENVS_ASPECT {
            has_envs = true;
        }
        let mut e = if crate::fs_version::is_core_aspect_id(name) {
            json!({ "name": name, "config": cfg, "data": {} })
        } else {
            let (cid, _) = ctx.parse_id(name);
            json!({ "extensionId": { "scope": cid.scope, "name": cid.name, "version": ver }, "config": cfg, "data": {} })
        };
        if name == crate::fs_version::ENVS_ASPECT {
            e["data"] = json!({ "id": env_bare });
        }
        exts.push(e);
    }
    if !has_envs {
        exts.push(json!({ "name": crate::fs_version::ENVS_ASPECT, "config": {}, "data": { "id": env_bare } }));
    }
    if !issues
        .extensions
        .iter()
        .any(|(n, _, _)| n == crate::fs_version::DEP_RESOLVER_ASPECT)
    {
        exts.push(json!({ "name": crate::fs_version::DEP_RESOLVER_ASPECT, "config": {}, "data": { "packageName": crate::deps::detect::component_package_name(&id) } }));
    }
    // what the env contributes (type, dev patterns, pkg, planned build tasks), unless configured explicitly
    for (name, data) in crate::env_aspects::for_new_component(
        &ctx.root,
        repo,
        &ctx.components,
        &id,
        &env,
        entry.main_file(),
    ) {
        match exts.iter_mut().find(|e| ext_id(e).as_deref() == Some(name)) {
            Some(e) if name == crate::fs_version::ENVS_ASPECT => e["data"] = data,
            Some(e) if e["data"].as_object().is_some_and(|d| d.is_empty()) => e["data"] = data,
            Some(_) => {}
            None => exts.push(json!({ "name": name, "config": {}, "data": data })),
        }
    }
    Ok(Version {
        hash: String::new(),
        value: skeleton(exts),
    })
}

/// ModelComponent.toObject key order (state before head); unknown keys keep their place after.
pub(crate) fn component_order(v: Value) -> Value {
    const ORDER: &[&str] = &[
        "name",
        "scope",
        "versions",
        "lang",
        "deprecated",
        "bindingPrefix",
        "remotes",
        "schema",
        "state",
        "head",
    ];
    let Value::Object(mut m) = v else { return v };
    let mut out = Map::new();
    for k in ORDER {
        if let Some(val) = m.remove(*k) {
            out.insert((*k).to_string(), val);
        }
    }
    out.extend(m);
    Value::Object(out)
}

/// The `bitVersion` a Version made here records: the Bit runtime version the workspace is pinned to (what legacy
/// records as its own version), with bitx's version as semver build metadata (`2.2.164+bitx.0.1.0-alpha.2`) - a
/// snap made by bitx is told from a classic CLI's, while legacy's semver checks of it (version-validator's lt/gt)
/// ignore build metadata and still compare the runtime version.
/// The Version schema legacy 2.2.x writes (CURRENT_SCHEMA, SchemaName.Harmony2).
/// A new Version made from a scope's Version (no workspace: `update-dependencies`, `_tag`), for its flattened data.
pub(crate) struct ScopeVersion<'a> {
    pub id: &'a ComponentId,
    /// the version's name (its tag, else its hash)
    pub name: &'a str,
    /// the new Version, its direct dependencies already at their new versions
    pub value: &'a mut Value,
    /// the Version it was made from (its flattened edges are the previous graph)
    pub parent: Option<&'a Version>,
}

/// Each new Version's `flattenedDependencies` and `flattenedEdgesRef` as legacy's FlattenedDependenciesGetter /
/// FlattenedEdgesGetter compute them for versions made from a scope (snapping's `_addFlattenedDependenciesToComponents`,
/// what update-dependencies and tag-from-scope call): the same merged graph `bitx snap` builds - the components' own
/// dependencies first, then their previous versions' flattened edges, then the stored edges of the dependencies
/// neither covers (local, else fetched from their scopes). Returns the edge objects to write.
pub(crate) fn flatten_scope_versions(
    repo: &Repository,
    items: &mut [ScopeVersion<'_>],
) -> Result<Vec<RawObject>> {
    let mut nodes = Nodes::default();
    let mut remote: Option<crate::remote::Remote> = None;
    let mut fetched: HashMap<String, RawObject> = HashMap::new();
    let mut present_versions: std::collections::HashSet<(ComponentId, String)> =
        std::collections::HashSet::new();
    let mut fetch_memo = FetchMemo::default();
    let no_fetched: HashMap<String, RawObject> = HashMap::new();
    let mut parent_graphs: Vec<Option<ParentGraph>> = Vec::with_capacity(items.len());
    for it in items.iter() {
        match it.parent {
            Some(p) => {
                let mut local = Nodes::default();
                let g = flattened_of(repo, &no_fetched, p, &mut local)?;
                parent_graphs.push(Some(ParentGraph::new(nodes.import(&local, g))));
            }
            None => parent_graphs.push(None),
        }
    }
    let mut dependent_scopes: Vec<String> = items
        .iter()
        .map(|i| i.id.scope.clone())
        .filter(|s| !s.is_empty())
        .collect();
    dependent_scopes.sort();
    dependent_scopes.dedup();
    let in_batch: std::collections::HashSet<(ComponentId, String)> = items
        .iter()
        .map(|i| (i.id.clone(), i.name.to_string()))
        .collect();
    {
        let mut all: Vec<(ComponentId, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for it in items.iter() {
            let ids = ["dependencies", "devDependencies"]
                .into_iter()
                .flat_map(|k| {
                    it.value[k]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|d| d["id"].clone())
                });
            let exts = it.value["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    e.get("extensionId")
                        .filter(|x| x.is_object() && x["version"].is_string())
                        .cloned()
                });
            for d in ids.chain(exts) {
                let key = (
                    ComponentId::new(
                        d["scope"].as_str().unwrap_or(""),
                        d["name"].as_str().unwrap_or(""),
                    ),
                    d["version"].as_str().unwrap_or("").to_string(),
                );
                if !key.1.is_empty() && !in_batch.contains(&key) && seen.insert(key.clone()) {
                    all.push(key);
                }
            }
        }
        prefetch_versions(
            repo,
            &mut remote,
            &mut fetched,
            &all,
            &dependent_scopes,
            &mut present_versions,
            &mut fetch_memo,
        )?;
    }
    let mut self_nodes: Vec<u32> = Vec::with_capacity(items.len());
    let mut first_level: Vec<Vec<(u32, u32, u16)>> = Vec::with_capacity(items.len());
    for it in items.iter() {
        let self_node =
            nodes.id(&json!({ "scope": it.id.scope, "name": it.id.name, "version": it.name }));
        let mut direct: Vec<(u32, u16)> = Vec::new();
        for (key, kind) in [("dependencies", "prod"), ("devDependencies", "dev")] {
            for d in it.value[key].as_array().into_iter().flatten() {
                let id = nodes.id(&d["id"]);
                direct.push((id, nodes.kind(kind)));
            }
        }
        for e in it.value["extensions"].as_array().into_iter().flatten() {
            if let Some(eid) = e
                .get("extensionId")
                .filter(|x| x.is_object() && x["version"].is_string())
            {
                let id = nodes.id(eid);
                direct.push((id, nodes.kind("ext")));
            }
        }
        let mut edges: Vec<(u32, u32, u16)> = Vec::new();
        let mut edge_at: IdMap<u32, usize> = IdMap::default();
        for (id, kind) in direct {
            match edge_at.get(&id) {
                Some(&i) => edges[i].2 = kind,
                None => {
                    edge_at.insert(id, edges.len());
                    edges.push((self_node, id, kind));
                }
            }
        }
        first_level.push(edges);
        self_nodes.push(self_node);
    }
    let mut merged = MergedGraph::default();
    for (root, edges) in self_nodes.iter().zip(&first_level) {
        merged.node(*root);
        for e in edges {
            merged.edge(*e);
        }
    }
    let batch_nodes: IdSet<u32> = self_nodes.iter().copied().collect();
    let mut missing: Vec<u32> = merged
        .order
        .iter()
        .copied()
        .filter(|n| !batch_nodes.contains(n))
        .collect();
    let mut covered: IdSet<u32> = IdSet::default();
    for pg in parent_graphs.iter().flatten() {
        for e in &pg.edges {
            merged.edge(*e);
        }
        if !pg.edges.is_empty() {
            covered.extend(pg.nodes.iter().copied());
        }
    }
    missing.retain(|n| !covered.contains(n));
    let key_of = |nodes: &Nodes, n: u32| -> (ComponentId, String) {
        let j = &nodes.json[n as usize];
        (
            ComponentId::new(
                j["scope"].as_str().unwrap_or(""),
                j["name"].as_str().unwrap_or(""),
            ),
            j["version"].as_str().unwrap_or("").to_string(),
        )
    };
    let keys: Vec<(ComponentId, String)> = missing
        .iter()
        .map(|n| key_of(&nodes, *n))
        .filter(|k| !k.1.is_empty())
        .collect();
    prefetch_versions(
        repo,
        &mut remote,
        &mut fetched,
        &keys,
        &dependent_scopes,
        &mut present_versions,
        &mut fetch_memo,
    )?;
    let mut without_edges: Vec<(u32, Vec<u32>)> = Vec::new();
    for n in &missing {
        let (id, version) = key_of(&nodes, *n);
        if version.is_empty() {
            continue;
        }
        let Ok(g) = stored_flattened(repo, &fetched, &id, &version, &mut nodes) else {
            continue;
        };
        if g.edges.is_empty() && !g.flat.is_empty() {
            without_edges.push((*n, g.flat.clone()));
        }
        for e in &g.edges {
            merged.edge(*e);
        }
    }
    if !without_edges.is_empty() {
        let mut ids: Vec<u32> = Vec::new();
        let mut seen: IdSet<u32> = IdSet::default();
        for (n, flat) in &without_edges {
            for m in flat.iter().chain(std::iter::once(n)) {
                if seen.insert(*m) {
                    ids.push(*m);
                }
            }
        }
        let keys: Vec<(ComponentId, String)> = ids
            .iter()
            .map(|n| key_of(&nodes, *n))
            .filter(|k| !k.1.is_empty())
            .collect();
        prefetch_versions(
            repo,
            &mut remote,
            &mut fetched,
            &keys,
            &dependent_scopes,
            &mut present_versions,
            &mut fetch_memo,
        )?;
        for n in ids {
            let (id, version) = key_of(&nodes, n);
            merged.node(n);
            for e in direct_edges(repo, &fetched, &id, &version, n, &mut nodes) {
                merged.edge(e);
            }
        }
    }
    let mut sources = Vec::with_capacity(items.len());
    for (it, root) in items.iter_mut().zip(&self_nodes) {
        let g = merged.successors_subgraph(*root);
        it.value["flattenedDependencies"] = Value::Array(
            g.flat
                .iter()
                .map(|n| nodes.json[*n as usize].clone())
                .collect(),
        );
        let src = RawObject::source(nodes.edges_json(&g.edges).into_bytes());
        it.value["flattenedEdgesRef"] = src.hash.clone().into();
        if let Some(o) = it.value.as_object_mut() {
            o.shift_remove("flattenedEdges");
        }
        sources.push(src);
    }
    Ok(sources)
}

pub(crate) const CURRENT_VERSION_SCHEMA: &str = "2.0.0";

pub(crate) fn version_bit_version() -> String {
    format!(
        "{}+bitx.{}",
        crate::install::bit_runtime_version(),
        crate::remote::CLIENT_VERSION.replace('+', ".")
    )
}

/// A Version as legacy's toObject writes it: its keys, in its order, falsy values dropped like pickBy, and what a
/// parent copy carries that this Version replaced (inline edges, a flattened-deps object) left out.
pub(crate) fn reorder_version(v: Value) -> Value {
    const ORDER: &[&str] = &[
        "files",
        "mainFile",
        "bindingPrefix",
        "schema",
        "log",
        "docs",
        "dependencies",
        "devDependencies",
        "flattenedDependencies",
        "flattenedDependenciesRef",
        "flattenedEdges",
        "flattenedEdgesRef",
        "dependenciesGraphRef",
        "extensions",
        "packageDependencies",
        "devPackageDependencies",
        "peerPackageDependencies",
        "overrides",
        "buildStatus",
        "packageJsonChangedProps",
        "parents",
        "squashed",
        "unrelated",
        "bitVersion",
        "modified",
        "origin",
        "hidden",
        "batchId",
    ];
    let Value::Object(mut m) = v else { return v };
    // a Version starts as a copy of its parent: what the parent stored that this one replaces goes. Edges in their
    // own object leave none inline (toObject: flattenedEdges only without flattenedEdgesRef - an older Bit's parent
    // has them inline), and the flattened dependencies written inline replace a parent's object of them (a
    // ref-only Version keeps its ref)
    if m.get("flattenedEdgesRef").is_some_and(|r| r.is_string()) {
        m.shift_remove("flattenedEdges");
    }
    if m.get("flattenedDependencies").is_some_and(|f| f.is_array()) {
        m.shift_remove("flattenedDependenciesRef");
    }
    // each extension entry as legacy 2.2.164's ExtensionDataEntry.toModelObject writes it, whatever order its parent's
    // had: extensionId, config, data, legacyId, name, newExtensionId (the absent ones left out)
    if let Some(exts) = m.get_mut("extensions").and_then(|e| e.as_array_mut()) {
        for e in exts.iter_mut() {
            if let Value::Object(entry) = e {
                let mut ordered = Map::new();
                for k in [
                    "extensionId",
                    "config",
                    "data",
                    "legacyId",
                    "name",
                    "newExtensionId",
                ] {
                    if let Some(val) = entry.shift_remove(k) {
                        ordered.insert(k.to_string(), val);
                    }
                }
                ordered.append(entry);
                *entry = ordered;
            }
        }
    }
    // only what legacy's toObject writes: a key it doesn't know (an older schema's) isn't carried on
    let mut out = Map::new();
    for k in ORDER {
        if let Some(val) = m.shift_remove(*k) {
            let falsy = matches!(&val, Value::Null | Value::Bool(false))
                || val.as_str() == Some("")
                || val.as_i64() == Some(0);
            if !falsy {
                out.insert((*k).to_string(), val);
            }
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod preview_slot_tests {
    use super::*;

    fn exts(names: &[&str]) -> Vec<Value> {
        names
            .iter()
            .map(|n| json!({ "name": n, "config": {}, "data": {} }))
            .collect()
    }

    /// Legacy's load slot appends a missing preview entry after the env aspects computed before it, ahead of the
    /// compositions, docs and builder entries it appends later - and after one of those the component configures,
    /// which keeps its configured place before the env aspects.
    #[test]
    fn a_missing_preview_goes_where_legacys_load_slot_appends_it() {
        let plain = exts(&[
            "teambit.envs/envs",
            "teambit.component/dev-files",
            "teambit.pkg/pkg",
            "teambit.compositions/compositions",
            "teambit.docs/docs",
            "teambit.pipelines/builder",
        ]);
        assert_eq!(preview_slot(&plain), 3);
        let configured = exts(&[
            "teambit.docs/docs",
            "teambit.envs/envs",
            "teambit.component/dev-files",
            "teambit.pkg/pkg",
            "teambit.compositions/compositions",
        ]);
        assert_eq!(preview_slot(&configured), 4);
        assert_eq!(
            preview_slot(&exts(&["teambit.envs/envs", "teambit.pkg/pkg"])),
            2
        );
    }
}

#[cfg(test)]
mod fetch_memo_tests {
    use super::*;

    /// A dependency's scope that couldn't be reached isn't asked again by the next dependent's round; one that
    /// answered with an error is.
    #[test]
    fn only_an_unreachable_scope_is_remembered() {
        let mut memo = FetchMemo::default();
        memo.failed(
            "acme.ui",
            &anyhow::Error::new(crate::remote::Unreachable(
                "resolving scope \"acme.ui\": dns error".into(),
            )),
        );
        memo.failed(
            "acme.other",
            &anyhow!("fetching from acme.other: 500 internal error"),
        );
        assert!(memo.unreachable.contains("acme.ui"));
        assert!(!memo.unreachable.contains("acme.other"));
    }

    /// Offline: the second round skips the scope the first found unreachable (no request at all) and doesn't fail
    /// the snap; nothing it didn't answer about counts as "not found".
    #[test]
    fn an_unreachable_scope_is_asked_once_per_snap() {
        let dir =
            std::env::temp_dir().join(format!("bitx-fetch-memo-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::open(&dir).unwrap();
        let mut remote = None;
        let mut fetched = HashMap::new();
        let mut present = std::collections::HashSet::new();
        let mut memo = FetchMemo::default();
        memo.unreachable.insert("acme.ui".into());
        let deps = vec![(ComponentId::new("acme.ui", "button"), "1.0.0".to_string())];
        let t = std::time::Instant::now();
        prefetch_versions(
            &repo,
            &mut remote,
            &mut fetched,
            &deps,
            &["acme.ui".to_string()],
            &mut present,
            &mut memo,
        )
        .unwrap();
        assert!(remote.is_none(), "no request to an unreachable scope");
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
        assert!(memo.not_found.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod flattened_order_tests {
    use super::*;

    fn node(nodes: &mut Nodes, s: &str) -> u32 {
        nodes.id_compact(s)
    }

    /// Edges as legacy's flattenedEdgeToSource writes them: objects, ComponentID.serialize's key order, a node
    /// without a version has none.
    #[test]
    fn edges_are_written_as_legacy_objects() {
        let mut nodes = Nodes::default();
        let a = node(&mut nodes, "acme.ui/card@1.0.0");
        let b = nodes.id(&json!({ "scope": "acme.ui", "name": "button", "version": "" }));
        let prod = nodes.kind("prod");
        assert_eq!(
            nodes.edges_json(&[(a, b, prod)]),
            r#"[{"source":{"scope":"acme.ui","name":"card","version":"1.0.0"},"target":{"scope":"acme.ui","name":"button"},"type":"prod"}]"#
        );
        assert_eq!(nodes.edges_json(&[]), "[]");
    }

    /// cleargraph's successorsSubgraph: depth first, a node's successors in the order their edges were set, an edge
    /// recorded when it's popped, a node when first reached; the root is not its own dependency.
    #[test]
    fn flattened_data_follows_legacy_graph_walk() {
        let mut nodes = Nodes::default();
        let [root, a, b, c, d] =
            ["s/root@1", "s/a@1", "s/b@1", "s/c@1", "s/d@1"].map(|x| node(&mut nodes, x));
        let (prod, dev) = (nodes.kind("prod"), nodes.kind("dev"));
        // root → a, b (its own dependencies, first); then a previous graph: b → d, b → c, a → c, c → a (a cycle)
        let mut g = MergedGraph::default();
        for e in [
            (root, a, prod),
            (root, b, dev),
            (b, d, prod),
            (b, c, prod),
            (a, c, prod),
            (c, a, prod),
        ] {
            g.edge(e);
        }
        let out = g.successors_subgraph(root);
        assert_eq!(out.flat, vec![a, c, b, d]);
        assert_eq!(
            out.edges,
            vec![
                (root, a, prod),
                (a, c, prod),
                (c, a, prod),
                (root, b, dev),
                (b, d, prod),
                (b, c, prod)
            ]
        );
    }

    /// One edge per pair, as in legacy's graph: a pair set again keeps its place and takes the later type.
    #[test]
    fn a_pair_is_one_edge() {
        let mut nodes = Nodes::default();
        let [root, a, b] = ["s/root@1", "s/a@1", "s/b@1"].map(|n| node(&mut nodes, n));
        let (prod, ext) = (nodes.kind("prod"), nodes.kind("ext"));
        let mut g = MergedGraph::default();
        for e in [(root, a, prod), (root, b, prod), (root, a, ext)] {
            g.edge(e);
        }
        let out = g.successors_subgraph(root);
        assert_eq!(out.edges, vec![(root, a, ext), (root, b, prod)]);
    }

    /// A dependency's edges come from every source: one previous graph has a dependency's env edge, another component's
    /// previous graph has the dependency without it - the subgraph has the edge whichever graph reached it first.
    #[test]
    fn a_dependencys_edges_come_from_every_graph() {
        let mut nodes = Nodes::default();
        let [one, two, dep, env, lib] =
            ["s/one@2", "s/two@2", "o/dep@1", "o/env@1", "o/lib@1"].map(|n| node(&mut nodes, n));
        let (prod, ext) = (nodes.kind("prod"), nodes.kind("ext"));
        let mut g = MergedGraph::default();
        // first level: both components use dep
        g.edge((one, dep, prod));
        g.edge((two, dep, prod));
        // one's previous graph: dep → lib only; two's previous graph: dep → env (ext)
        g.edge((dep, lib, prod));
        g.edge((dep, env, ext));
        for root in [one, two] {
            let out = g.successors_subgraph(root);
            assert_eq!(out.flat, vec![dep, lib, env]);
            assert_eq!(
                out.edges,
                vec![(root, dep, prod), (dep, lib, prod), (dep, env, ext)]
            );
        }
    }
}

#[cfg(test)]
mod version_order_tests {
    use super::*;

    /// A bitx Version's `bitVersion` is the runtime version plus `+bitx.<version>` build metadata, valid semver
    /// (identifiers of [0-9A-Za-z-] only) so legacy's lt/gt read it as the runtime version.
    #[test]
    fn bit_version_marks_bitx_as_semver_build_metadata() {
        let v = version_bit_version();
        let (runtime, build) = v.split_once('+').expect("build metadata");
        assert_eq!(runtime, crate::install::bit_runtime_version());
        assert!(build.starts_with("bitx."));
        assert!(
            build
                .split('.')
                .all(|id| !id.is_empty()
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')),
            "{v}"
        );
    }

    #[test]
    fn a_version_keeps_only_what_legacy_writes() {
        // a copy of a parent an older Bit wrote: edges inline, an old schema's key, a stale flattened-deps object
        let v = json!({
            "lang": "javascript",
            "mainFile": "index.ts",
            "flattenedDependencies": [],
            "flattenedDependenciesRef": "aaaa",
            "flattenedEdges": [{ "source": {}, "target": {}, "type": "prod" }],
            "flattenedEdgesRef": "bbbb",
            "files": [],
            "hidden": false,
        });
        let out = reorder_version(v);
        let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "files",
                "mainFile",
                "flattenedDependencies",
                "flattenedEdgesRef"
            ]
        );
    }

    #[test]
    fn app_data_has_a_type_only_when_the_app_reports_one() {
        assert_eq!(app_data("gw", None), json!({ "appName": "gw" }));
        assert_eq!(
            app_data("api", Some("node")),
            json!({ "appName": "api", "type": "node" })
        );
    }

    #[test]
    fn a_version_without_inline_data_keeps_its_refs() {
        // (a hidden lane head re-saved as is: its flattened dependencies only in their object; no edges object)
        let out = reorder_version(
            json!({ "flattenedDependenciesRef": "aaaa", "flattenedEdges": [["a/b@1", "a/c@1", "prod"]] }),
        );
        assert_eq!(
            out,
            json!({ "flattenedDependenciesRef": "aaaa", "flattenedEdges": [["a/b@1", "a/c@1", "prod"]] })
        );
    }
}

#[allow(dead_code)]
fn ensure(cond: bool, msg: &str) -> Result<()> {
    if !cond {
        bail!("{msg}");
    }
    Ok(())
}

/// Legacy's ComponentsHaveIssues (builder): each blocked component with its issues under it - an issue's
/// description, how many items it has and the first few, not every one of them - then what fixes them, from legacy's
/// issue solutions, once per solution (`bitx status` lists every item).
pub(crate) fn blocking_issues_message(
    blocked: &[(ComponentId, Vec<(&'static str, Vec<String>)>)],
) -> String {
    const SHOWN: usize = 3;
    let cmd = |s: &str| {
        s.replace("\"bit ", &format!("\"{BIT} "))
            .replace("`bit ", &format!("`{BIT} "))
    };
    let mut out = String::from("issues found with the following components\n");
    let mut kinds: Vec<&str> = Vec::new();
    for (id, issues) in blocked {
        out.push_str(&format!("\n{id}\n"));
        for (t, data) in issues {
            if !kinds.contains(t) {
                kinds.push(t);
            }
            let description = crate::status::legacy_issue_text(t)
                .map(|(d, _)| d)
                .unwrap_or_else(|| crate::status::issue_text(t).0);
            let description = if description == "issue" {
                *t
            } else {
                description
            };
            let noun = match *t {
                "MissingPackagesDependenciesOnFs" | "MissingManuallyConfiguredPackages" => {
                    "packages"
                }
                "NonLoadedEnv" | "MultipleEnvs" | "RemovedEnv" => "envs",
                _ => "",
            };
            match data.len() {
                0 => out.push_str(&format!("       {description}\n")),
                1 => out.push_str(&format!("       {description}:\n          {}\n", data[0])),
                n => {
                    let count = if noun.is_empty() {
                        format!("{n}")
                    } else {
                        format!("{n} {noun}")
                    };
                    let more = if n > SHOWN {
                        format!(" and {} more", n - SHOWN)
                    } else {
                        String::new()
                    };
                    out.push_str(&format!(
                        "       {description} ({count}):\n          {}{more}\n",
                        data.iter()
                            .take(SHOWN)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
    }
    // what to do: legacy's solution of each kind of issue, once; `install --add-missing-deps` installs everything
    // `install` would, so it covers a failed env and manually set packages too
    let missing_packages = kinds.contains(&"MissingPackagesDependenciesOnFs");
    let mut fixes: Vec<String> = Vec::new();
    for t in &kinds {
        if missing_packages && matches!(*t, "NonLoadedEnv" | "MissingManuallyConfiguredPackages") {
            continue;
        }
        let solution = crate::status::legacy_issue_text(t)
            .map(|(_, s)| s)
            .unwrap_or_else(|| crate::status::issue_text(t).1);
        let fix = cmd(solution);
        if !fix.is_empty() && !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    out.push('\n');
    for f in &fixes {
        out.push_str(&format!("to fix: {f}\n"));
    }
    // the issues' names, which --ignore-issues takes
    out.push_str(&format!("to see every issue in full, run \"{BIT} status\" (to go on despite them: --ignore-issues \"{}\")", kinds.join(",")));
    out
}
