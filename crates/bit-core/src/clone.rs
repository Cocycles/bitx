//! `bitx clone <id> [dir]`: a new workspace out of what bit.cloud has, the way `git clone` makes a working tree out
//! of a repository. What `id` names decides what comes:
//! - a workspace-root component (legacy `bit clone`): the root files at the root, and every component the root's
//!   versioned `.bitmap` lists, each into the directory it records (a version on the root id pins the root files);
//! - another component (`org.scope/name[@version]`): that component, at the version or its head;
//! - a scope (`org.scope`, or a dotless scope a remote names): all its components;
//! - an org (`org`, no dot): the components of all its scopes (listed on bit.cloud, read only).
//!
//! `--lane` clones as of that lane (its components at their heads there, the workspace on it), and with no id, the
//! lane itself: exactly its components. The workspace is a bitmap one (`bitx init --bitmap`), the legacy CLI's too.

use crate::platform::Canonical;
use crate::program::BIT;
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::heads::LaneId;
use crate::import::{import, ImportOptions};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::files::WORKSPACE_ROOT_DIR;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct CloneOptions {
    /// `scope/name`: the workspace comes out on this lane, the components at their heads there
    pub lane: Option<String>,
    /// the url of the scope hosting the components, when it isn't a known remote
    pub remote: Option<String>,
    /// a scope's or an org's components matching this pattern only (`bitx pattern`'s: `ui/**`, `org.scope/*`)
    pub pattern: Option<String>,
    /// an org's scopes and component counts, before anything is imported: an error refuses the clone
    pub confirm: Option<Box<dyn Fn(&OrgPlan) -> Result<()>>>,
}

/// What an org clone is about to import.
pub struct OrgPlan {
    pub org: String,
    /// each scope with components to import, and how many
    pub scopes: Vec<(String, usize)>,
    pub components: usize,
    /// scopes that could not be listed, with why
    pub failed: Vec<(String, String)>,
}

/// What `bitx clone <id>` names. A workspace root and a component look alike: told apart once the component is
/// fetched (`CloneKind`).
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Component {
        id: ComponentId,
        version: Option<String>,
    },
    Scope(String),
    Org(String),
    /// `--lane` with no id: the lane itself
    Lane(LaneId),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CloneKind {
    WorkspaceRoot,
    Component,
    Scope,
    Org,
    Lane,
}

pub struct CloneResult {
    pub kind: CloneKind,
    /// what was cloned: the root or the component (`scope/name@version`), the scope, the org or the lane
    pub root: String,
    pub dir: PathBuf,
    pub components: Vec<String>,
    /// ids that were to come and the remote doesn't have (never exported, or exported elsewhere)
    pub missing: Vec<String>,
    pub lane: Option<LaneId>,
    /// an org's scopes that could not be listed, with why
    pub failed_scopes: Vec<(String, String)>,
    /// deprecated components a scope or an org clone left out
    pub deprecated: usize,
    /// a lane clone's objects not needed to work (histories), to fetch in the background
    pub pending: Vec<String>,
}

impl CloneResult {
    /// The scopes the cloned components are from.
    pub fn scopes(&self) -> usize {
        self.components
            .iter()
            .filter_map(|c| c.split_once('/').map(|(s, _)| s))
            .collect::<BTreeSet<_>>()
            .len()
    }
}

/// One component the root's map lists: its id and the directory it records.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntry {
    pub id: String,
    pub root_dir: String,
}

/// What `id` names, from its shape alone (nothing is asked of bit.cloud): with a `/` after the scope, a component;
/// with a dot, or a scope a remote names (`is_remote`), a scope; else an org. No id: the lane `--lane` names.
pub fn parse_target(
    id: Option<&str>,
    lane: Option<&str>,
    is_remote: impl Fn(&str) -> bool,
) -> Result<Target> {
    let Some(raw) = id else {
        let l = lane.ok_or_else(|| anyhow!("nothing to clone: give a workspace, a component, a scope or an org (or --lane <org.scope/lane>)"))?;
        return LaneId::parse(l).map(Target::Lane).ok_or_else(|| anyhow!("unable to clone lane \"{l}\", the lane must be given with its scope, e.g. \"my-org.my-scope/{l}\""));
    };
    if raw.is_empty()
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./@".contains(c))
    {
        bail!("unable to clone \"{raw}\", it is not a Bit id (org.scope/name, org.scope or org)");
    }
    if raw.contains('/') {
        let (mut cid, version) = ComponentId::parse(raw);
        // the id always starts with its scope here, a dotless one (a scope directory) included
        if cid.scope.is_empty() {
            if let Some((scope, name)) = cid.name.split_once('/') {
                cid = ComponentId::new(scope, name);
            }
        }
        if cid.scope.is_empty() || cid.name.is_empty() {
            bail!(
                "unable to clone \"{raw}\", the id needs its scope, e.g. my-org.my-scope/{}",
                cid.name
            );
        }
        return Ok(Target::Component { id: cid, version });
    }
    if raw.contains('@') {
        bail!("unable to clone \"{raw}\", a scope or an org has no version (a component does: org.scope/name@version)");
    }
    if raw.starts_with('.') || raw.ends_with('.') {
        bail!("unable to clone \"{raw}\", it is not a Bit id (org.scope/name, org.scope or org)");
    }
    Ok(if raw.contains('.') || is_remote(raw) {
        Target::Scope(raw.to_string())
    } else {
        Target::Org(raw.to_string())
    })
}

/// The directory a clone goes to when none is given: the last segment of the id - the component's name, the scope's
/// name (without its org), the org's, or the lane's.
pub fn default_dir(target: &Target) -> String {
    match target {
        Target::Component { id, .. } => id.name.rsplit('/').next().unwrap_or(&id.name).to_string(),
        Target::Scope(s) => s.split_once('.').map_or(s.as_str(), |(_, n)| n).to_string(),
        Target::Org(o) => o.clone(),
        Target::Lane(l) => l.name.rsplit('/').next().unwrap_or(&l.name).to_string(),
    }
}

/// Whether an org's clone asks before importing: more than this many components.
pub const ORG_CONFIRM_ABOVE: usize = 50;

pub fn clone(raw_id: Option<&str>, dir: Option<&str>, opts: &CloneOptions) -> Result<CloneResult> {
    if let Some(l) = &opts.lane {
        if !l.contains('/') {
            bail!("unable to clone from lane \"{l}\", the lane must be given with its scope, e.g. \"my-org.my-scope/{l}\"");
        }
    }
    let remote_name = opts
        .remote
        .as_deref()
        .map(crate::file_remote::resolve_url)
        .transpose()?
        .map(|(n, _)| n);
    let probe = Remote::new();
    let target = parse_target(raw_id, opts.lane.as_deref(), |s| {
        probe.is_configured_remote(s) || remote_name.as_deref() == Some(s)
    })?;
    if opts.pattern.is_some() && !matches!(target, Target::Scope(_) | Target::Org(_)) {
        bail!("--pattern filters the components of a scope or an org ({BIT} clone <org.scope | org> --pattern <glob>)");
    }
    let cwd = std::env::current_dir()?;
    let target_dir = resolve_through_existing_ancestors(
        &cwd.join(
            dir.map(String::from)
                .unwrap_or_else(|| default_dir(&target)),
        ),
    );
    if let Some(ws) = nearest_existing(&target_dir).and_then(|d| Workspace::find(&d).ok()) {
        bail!(
            "unable to clone into \"{}\", it is inside the workspace at \"{}\".\na clone creates a workspace of its own, run it outside any workspace",
            target_dir.display(),
            ws.root.display()
        );
    }
    let topmost_created = topmost_absent_dir(&target_dir);
    let created = ensure_empty_dir(&target_dir)?;
    let result = (|| -> Result<CloneResult> {
        std::env::set_current_dir(&target_dir)?;
        clone_into(&target_dir, &target, opts)
    })();
    if result.is_err() {
        let _ = std::env::set_current_dir(&cwd);
        if created {
            let _ = std::fs::remove_dir_all(topmost_created.as_deref().unwrap_or(&target_dir));
        } else if let Ok(entries) = std::fs::read_dir(&target_dir) {
            for e in entries.flatten() {
                let p = e.path();
                let _ = if p.is_dir() && !p.is_symlink() {
                    std::fs::remove_dir_all(&p)
                } else {
                    crate::platform::remove_symlink(&p)
                };
            }
        }
    }
    result
}

fn clone_into(target: &Path, what: &Target, opts: &CloneOptions) -> Result<CloneResult> {
    let default_scope = match what {
        Target::Component { id, .. } => Some(id.scope.clone()),
        Target::Scope(s) => Some(s.clone()),
        Target::Lane(l) => Some(l.scope.clone()),
        Target::Org(_) => None,
    };
    crate::workspace::init::init(
        target,
        &crate::workspace::init::InitOptions {
            default_scope,
            name: None,
            bitmap: true,
            ..Default::default()
        },
    )?;
    let ws = Workspace::find(target)?;
    if let Some(url) = &opts.remote {
        let (name, url) = crate::file_remote::resolve_url(url)?;
        crate::file_remote::add_remote(&ws.scope_path, &name, &url)?;
    }
    let remote = Remote::new();
    let repo = Repository::open(&ws.scope_path)?;
    let mut result = CloneResult {
        kind: CloneKind::Component,
        root: String::new(),
        dir: target.to_path_buf(),
        components: Vec::new(),
        missing: Vec::new(),
        lane: None,
        failed_scopes: Vec::new(),
        deprecated: 0,
        pending: Vec::new(),
    };

    // the lane itself: exactly its components, at their heads there, the workspace switched to it (`bitx lane import`)
    if let Target::Lane(l) = what {
        let r = crate::import::import_lane(&ws, &remote, &l.to_string(), false)
            .with_context(|| format!("unable to clone lane {l}"))?;
        result.kind = CloneKind::Lane;
        result.root = l.to_string();
        result.components = r
            .components
            .iter()
            .map(|i| format!("{}@{}", i.id, i.version))
            .collect();
        result.lane = Some(l.clone());
        result.pending = r.pending;
        link_components(target, &result);
        return Ok(result);
    }

    // 1. as of a lane: set before anything is imported, so the components come at their heads there
    let mut lane_comps: Vec<ComponentId> = Vec::new();
    if let Some(l) = &opts.lane {
        let id = LaneId::parse(l).ok_or_else(|| anyhow!("\"{l}\" isn't a lane id (scope/name)"))?;
        let fetched = crate::import::fetch_lane(&repo, &remote, &id, false, true)
            .with_context(|| format!("unable to clone from lane {id}"))?;
        crate::import::register_lane(&repo, &id, &fetched.hash, &fetched.components)?;
        let mut bitmap = ws.bitmap()?;
        bitmap.lane =
            Some(json!({ "id": { "name": id.name, "scope": id.scope }, "exported": true }));
        ws.write_bitmap(&bitmap)?;
        lane_comps = fetched.components.into_iter().map(|(c, _)| c).collect();
        result.lane = Some(id);
    }

    match what {
        Target::Component { id, version } => clone_component(
            target,
            &ws,
            &remote,
            &repo,
            id,
            version.as_deref(),
            &mut result,
        )?,
        Target::Scope(scope) => {
            result.kind = CloneKind::Scope;
            result.root = scope.clone();
            let listed = scope_ids(
                &remote,
                scope,
                opts.pattern.as_deref(),
                &mut result.deprecated,
            )
            .with_context(|| format!("unable to clone scope {scope}"))?;
            let ids =
                with_lane_components(listed, &lane_comps, |s| s == scope, opts.pattern.as_deref());
            if ids.is_empty() {
                bail!(
                    "unable to clone scope {scope}, it has no components{}",
                    pattern_note(opts.pattern.as_deref())
                );
            }
            import_each(&ws, &remote, &ids, &HashMap::new(), &mut result);
        }
        Target::Org(org) => {
            result.kind = CloneKind::Org;
            result.root = org.clone();
            let scopes = org_scopes(org)?;
            if scopes.is_empty() {
                bail!("unable to clone org \"{org}\", bit.cloud lists no scopes of it you can read (is the name right? are you logged in?)");
            }
            let mut per_scope: Vec<(String, Vec<String>)> = Vec::new();
            for scope in &scopes {
                match scope_ids(
                    &remote,
                    scope,
                    opts.pattern.as_deref(),
                    &mut result.deprecated,
                ) {
                    Ok(ids) => per_scope.push((scope.clone(), ids)),
                    Err(e) => result.failed_scopes.push((
                        scope.clone(),
                        format!("{e:#}")
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    )),
                }
            }
            let mut ids: Vec<String> = Vec::new();
            for (s, scope_ids) in &mut per_scope {
                let all = with_lane_components(
                    std::mem::take(scope_ids),
                    &lane_comps,
                    |x| x == s,
                    opts.pattern.as_deref(),
                );
                ids.extend(all.iter().cloned());
                *scope_ids = all;
            }
            per_scope.retain(|(_, ids)| !ids.is_empty());
            if ids.is_empty() {
                bail!(
                    "unable to clone org \"{org}\", its {} scope{} have no components{}: {}",
                    scopes.len(),
                    if scopes.len() == 1 { "" } else { "s" },
                    pattern_note(opts.pattern.as_deref()),
                    scopes.join(", ")
                );
            }
            let plan = OrgPlan {
                org: org.clone(),
                scopes: per_scope
                    .iter()
                    .map(|(s, ids)| (s.clone(), ids.len()))
                    .collect(),
                components: ids.len(),
                failed: result.failed_scopes.clone(),
            };
            if let Some(confirm) = &opts.confirm {
                confirm(&plan)?;
            }
            import_each(&ws, &remote, &ids, &HashMap::new(), &mut result);
        }
        Target::Lane(_) => unreachable!("cloned above"),
    }
    if result.components.is_empty() && !result.missing.is_empty() {
        bail!(
            "unable to clone {}, none of its components could be imported:\n  {}",
            result.root,
            result.missing.join("\n  ")
        );
    }
    link_components(target, &result);
    Ok(result)
}

/// A component: a workspace root brings its workspace, any other comes alone into a new one.
fn clone_component(
    target: &Path,
    ws: &Workspace,
    remote: &Remote,
    repo: &Repository,
    root_id: &ComponentId,
    pinned: Option<&str>,
    result: &mut CloneResult,
) -> Result<()> {
    let asked = match pinned {
        Some(v) => format!("{root_id}@{v}"),
        None => root_id.to_string(),
    };
    // its objects first: a workspace-root component is told by its version
    let fetched = import(ws, remote, std::slice::from_ref(&asked), &ImportOptions { objects_only: true, ..Default::default() })
        .map_err(|e| anyhow!("unable to clone, the remote scope \"{}\" does not have \"{asked}\" (was it exported?)\n({e:#})", root_id.scope))?;
    let version = fetched
        .first()
        .map(|i| i.version.clone())
        .ok_or_else(|| anyhow!("unable to clone, \"{asked}\" was not imported"))?;
    let model = ModelComponent::load(repo, root_id)?
        .ok_or_else(|| anyhow!("unable to clone, \"{asked}\" was not imported"))?;
    let hash = model
        .resolve(&version)
        .ok_or_else(|| anyhow!("unable to clone, {root_id} has no version {version}"))?;
    let ver = Version::load(repo, &hash)?
        .ok_or_else(|| anyhow!("unable to clone, Version {hash} of {root_id} is missing"))?;
    let versioned = format!("{root_id}@{version}");
    result.root = versioned.clone();
    if !crate::import::is_workspace_root_version(&ver) {
        result.kind = CloneKind::Component;
        let imported = import(
            ws,
            remote,
            std::slice::from_ref(&asked),
            &ImportOptions::default(),
        )
        .with_context(|| format!("unable to clone {asked}"))?;
        result.components.extend(
            imported
                .into_iter()
                .map(|i| format!("{}@{}", i.id, i.version)),
        );
        return Ok(());
    }
    result.kind = CloneKind::WorkspaceRoot;
    let entries = match ver
        .files()
        .into_iter()
        .find(|f| f.relative_path == ".bitmap")
    {
        Some(f) => read_versioned_bitmap_entries(&String::from_utf8_lossy(
            &repo.load_required(&f.hash)?.body,
        )),
        None => Vec::new(),
    };
    // the root files, at the root (over the workspace.jsonc the init just wrote; the root brings the workspace's own
    // package.json, legacy's clone inits without one)
    let _ = std::fs::remove_file(target.join("package.json"));
    import(
        ws,
        remote,
        std::slice::from_ref(&versioned),
        &ImportOptions {
            path: Some(WORKSPACE_ROOT_DIR.into()),
            ..Default::default()
        },
    )?;
    // the members, each into the directory the map records
    let dirs = resolve_write_to_path_per_id(&entries, root_id)?;
    throw_for_overlapping_dirs(&dirs)?;
    let ws = Workspace::find(target)?;
    if !dirs.is_empty() {
        let ids: Vec<String> = dirs.iter().map(|(id, _)| id.clone()).collect();
        import_each(&ws, remote, &ids, &dirs.iter().cloned().collect(), result);
    }
    Ok(())
}

/// Imports `ids` at once, else - something failed - one at a time, to tell the ones the remote lacks from the rest.
fn import_each(
    ws: &Workspace,
    remote: &Remote,
    ids: &[String],
    path_per_id: &HashMap<String, String>,
    result: &mut CloneResult,
) {
    let opts = |ids: &[String]| ImportOptions {
        path_per_id: path_per_id
            .iter()
            .filter(|(k, _)| ids.contains(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        ..Default::default()
    };
    match import(ws, remote, ids, &opts(ids)) {
        Ok(imported) => result.components.extend(
            imported
                .into_iter()
                .map(|i| format!("{}@{}", i.id, i.version)),
        ),
        Err(_) => {
            for id in ids {
                match import(
                    ws,
                    remote,
                    std::slice::from_ref(id),
                    &opts(std::slice::from_ref(id)),
                ) {
                    Ok(imported) => result.components.extend(
                        imported
                            .into_iter()
                            .map(|i| format!("{}@{}", i.id, i.version)),
                    ),
                    Err(_) => result.missing.push(id.clone()),
                }
            }
        }
    }
}

/// The components' packages linked into node_modules, as an import links them.
fn link_components(target: &Path, result: &CloneResult) {
    if !result.components.is_empty() {
        if let Ok(ws) = Workspace::find(target) {
            let _ = crate::install::link(&ws, &[], None);
        }
    }
}

/// A scope's components (its list, as `bitx list <scope>` reads it), the ones matching `pattern`; deprecated ones are
/// left out and counted, as `bitx import <scope>/**` leaves them.
fn scope_ids(
    remote: &Remote,
    scope: &str,
    pattern: Option<&str>,
    deprecated: &mut usize,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (id, is_deprecated) in remote.list(scope, Some("**"))? {
        if id.scope != scope || pattern.is_some_and(|p| !crate::models::matches_pattern(&id, p)) {
            continue;
        }
        if is_deprecated {
            *deprecated += 1;
            continue;
        }
        out.push(id.to_string());
    }
    Ok(out)
}

/// `ids`, with the components of the lane (cloned as of it) in the scopes `in_scope` takes that main doesn't have yet.
fn with_lane_components(
    mut ids: Vec<String>,
    lane: &[ComponentId],
    in_scope: impl Fn(&str) -> bool,
    pattern: Option<&str>,
) -> Vec<String> {
    for c in lane {
        let s = c.to_string();
        if in_scope(&c.scope)
            && pattern.is_none_or(|p| crate::models::matches_pattern(c, p))
            && !ids.contains(&s)
        {
            ids.push(s);
        }
    }
    ids
}

fn pattern_note(pattern: Option<&str>) -> String {
    pattern
        .map(|p| format!(" matching \"{p}\""))
        .unwrap_or_default()
}

/// An org's scopes, from bit.cloud (legacy listScopesByOwner, as `bitx import --owner` reads them): read only, with
/// the user's token. `BITX_BIT_CLOUD=off` allows only a local API (loopback), for tests.
fn org_scopes(org: &str) -> Result<Vec<String>> {
    let api = crate::remote::GlobalConfig::load().symphony_url();
    if crate::remote::bit_cloud_off() && !crate::ripple::is_loopback(&api) {
        bail!("unable to clone org \"{org}\": bit.cloud is off (BITX_BIT_CLOUD=off) and an org's scopes are listed there");
    }
    let mut scopes = crate::import::owner_scopes(org)
        .with_context(|| format!("unable to list the scopes of org \"{org}\""))?;
    scopes.sort();
    scopes.dedup();
    Ok(scopes)
}

/// The components a versioned `.bitmap` lists (legacy readVersionedBitmapEntries): `scope/name` and rootDir; entries
/// not available on the lane it was versioned on are left out.
pub fn read_versioned_bitmap_entries(raw: &str) -> Vec<MapEntry> {
    let body = raw.find('{').map_or(raw, |i| &raw[i..]);
    let Ok(Value::Object(map)) = crate::workspace::jsonc::parse(body) else {
        return Vec::new();
    };
    map.iter()
        .filter(|(k, v)| !k.starts_with('_') && !k.starts_with('$') && v.is_object())
        .filter(|(_, v)| v["isAvailableOnCurrentLane"] != false)
        .map(|(k, v)| {
            let name = v["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(k);
            let scope = v["scope"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| v["defaultScope"].as_str().filter(|s| !s.is_empty()));
            let id = match scope {
                Some(s) => format!("{s}/{name}"),
                None => name.to_string(),
            };
            MapEntry {
                id,
                root_dir: v["rootDir"].as_str().unwrap_or_default().to_string(),
            }
        })
        .collect()
}

const RESERVED_DIRS: &[&str] = &[".bit", ".git", ".bittmp", "node_modules"];

/// Each member's directory, workspace-relative - one inside the workspace, none reserved, the root's "." only for
/// the root itself.
pub fn resolve_write_to_path_per_id(
    entries: &[MapEntry],
    root_id: &ComponentId,
) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut root_seen = false;
    for e in entries {
        if e.root_dir == WORKSPACE_ROOT_DIR {
            let name = e.id.split_once('/').map_or(e.id.as_str(), |(_, n)| n);
            if root_seen || name != root_id.name {
                bail!("unable to clone, the root component lists \"{}\" at the workspace root, which only \"{root_id}\" occupies", e.id);
            }
            root_seen = true;
            continue;
        }
        if out.iter().any(|(id, _)| *id == e.id) {
            bail!(
                "unable to clone, the root component lists \"{}\" more than once",
                e.id
            );
        }
        let p = Path::new(&e.root_dir);
        let mut parts: Vec<String> = Vec::new();
        let mut usable = !e.root_dir.is_empty() && !p.is_absolute();
        for c in p.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_string_lossy().to_string()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if parts.pop().is_none() {
                        usable = false;
                    }
                }
                _ => usable = false,
            }
        }
        if !usable
            || parts.is_empty()
            || parts
                .iter()
                .any(|s| RESERVED_DIRS.contains(&s.to_lowercase().as_str()))
        {
            bail!("unable to clone, the root component lists \"{}\" at \"{}\", which is not a directory inside the workspace", e.id, e.root_dir);
        }
        out.push((e.id.clone(), parts.join("/")));
    }
    Ok(out)
}

pub fn throw_for_overlapping_dirs(dirs: &[(String, String)]) -> Result<()> {
    let mut by_dir: HashMap<String, &str> = HashMap::new();
    for (id, dir) in dirs {
        if let Some(other) = by_dir.insert(dir.to_lowercase(), id) {
            bail!("unable to clone, the root component lists \"{id}\" at \"{dir}\", which overlaps the directory it lists \"{other}\" at");
        }
    }
    for (id, dir) in dirs {
        let mut parent = Path::new(dir).parent();
        while let Some(p) = parent.filter(|p| !p.as_os_str().is_empty()) {
            if let Some(owner) = by_dir.get(&p.to_string_lossy().to_lowercase()) {
                bail!("unable to clone, the root component lists \"{id}\" at \"{dir}\", which overlaps the directory it lists \"{owner}\" at");
            }
            parent = p.parent();
        }
    }
    Ok(())
}

fn nearest_existing(p: &Path) -> Option<PathBuf> {
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c.exists() {
            return Some(c.to_path_buf());
        }
        cur = c.parent();
    }
    None
}

/// `dir` with its nearest existing ancestor's symlinks resolved (so the workspace-above check sees the real place).
fn resolve_through_existing_ancestors(dir: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = dir.to_path_buf();
    loop {
        if let Ok(real) = cur.canonical() {
            let mut out = real;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                cur = parent.to_path_buf();
            }
            _ => return dir.to_path_buf(),
        }
    }
}

fn topmost_absent_dir(dir: &Path) -> Option<PathBuf> {
    if dir.exists() {
        return None;
    }
    let mut top = dir.to_path_buf();
    while let Some(p) = top.parent() {
        if p.exists() {
            break;
        }
        top = p.to_path_buf();
    }
    Some(top)
}

/// Creates the directory (true) or checks the existing one is an empty real directory (false).
fn ensure_empty_dir(dir: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Err(_) => {
            std::fs::create_dir_all(dir)?;
            Ok(true)
        }
        Ok(m) if m.file_type().is_symlink() => bail!("unable to clone into \"{}\", it is a symbolic link and the workspace would be written through it", dir.display()),
        Ok(m) if !m.is_dir() => bail!("unable to clone into \"{}\", it is not a directory", dir.display()),
        Ok(_) => {
            if std::fs::read_dir(dir)?.next().is_some() {
                bail!("unable to clone into \"{}\", the directory is not empty", dir.display());
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_by_shape() {
        let remote = |s: &str| s == "local-scope";
        let t = |id: &str| parse_target(Some(id), None, remote).unwrap();
        assert_eq!(
            t("my-org.s/ui/button@1.0.0"),
            Target::Component {
                id: ComponentId::new("my-org.s", "ui/button"),
                version: Some("1.0.0".into())
            }
        );
        assert_eq!(
            t("local-scope/comp"),
            Target::Component {
                id: ComponentId::new("local-scope", "comp"),
                version: None
            }
        );
        assert_eq!(t("my-org.s"), Target::Scope("my-org.s".into()));
        assert_eq!(t("local-scope"), Target::Scope("local-scope".into()));
        assert_eq!(t("my-org"), Target::Org("my-org".into()));
        assert_eq!(
            parse_target(None, Some("my-org.s/dev"), remote).unwrap(),
            Target::Lane(LaneId {
                scope: "my-org.s".into(),
                name: "dev".into()
            })
        );
        assert!(parse_target(None, None, remote).is_err());
        assert!(parse_target(Some("my-org@1.0.0"), None, remote).is_err());
        assert!(parse_target(Some("a b"), None, remote).is_err());
        let d = |id: &str| default_dir(&t(id));
        assert_eq!(
            (
                d("my-org.s/ui/button"),
                d("my-org.s"),
                d("my-org"),
                d("local-scope")
            ),
            (
                "button".into(),
                "s".into(),
                "my-org".into(),
                "local-scope".into()
            )
        );
    }

    #[test]
    fn map_entries_skip_lane_only_and_meta() {
        let raw = r#"/* header */
{
    "comp1": { "name": "comp1", "scope": "", "defaultScope": "s", "rootDir": "comp1" },
    "other": { "name": "other", "scope": "x", "rootDir": "o", "isAvailableOnCurrentLane": false },
    "ws-root": { "name": "ws-root", "scope": "s", "rootDir": "." },
    "$schema-version": "17.0.0"
}"#;
        let e = read_versioned_bitmap_entries(raw);
        assert_eq!(
            e,
            vec![
                MapEntry {
                    id: "s/comp1".into(),
                    root_dir: "comp1".into()
                },
                MapEntry {
                    id: "s/ws-root".into(),
                    root_dir: ".".into()
                }
            ]
        );
    }

    #[test]
    fn dirs_are_inside_and_not_overlapping() {
        let root = ComponentId::new("s", "ws-root");
        let e = |id: &str, d: &str| MapEntry {
            id: id.into(),
            root_dir: d.into(),
        };
        assert!(resolve_write_to_path_per_id(&[e("s/a", "../out")], &root).is_err());
        assert!(resolve_write_to_path_per_id(&[e("s/a", "node_modules/a")], &root).is_err());
        assert!(resolve_write_to_path_per_id(&[e("s/a", ".")], &root).is_err());
        let ok =
            resolve_write_to_path_per_id(&[e("s/ws-root", "."), e("s/a", "./a/")], &root).unwrap();
        assert_eq!(ok, vec![("s/a".to_string(), "a".to_string())]);
        assert!(throw_for_overlapping_dirs(&[
            ("a".into(), "x".into()),
            ("b".into(), "x/y".into())
        ])
        .is_err());
    }
}
