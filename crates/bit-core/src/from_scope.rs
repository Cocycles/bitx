//! Versions made in a bare scope, without a workspace - what Ripple CI runs after a build:
//! - `update-dependencies <data>` (legacy's `teambit.scope/update-dependencies`): Ripple's "update dependents" step.
//!   Each component in `data` gets a new snap (`--tag`: a tag) of its current version with the dependencies given at
//!   their exact versions (a lane's head for a lane component, else the highest tag the range allows), built as
//!   legacy's builder builds it (bitx's native build, `sign`'s), saved and pushed (`--push`). `--simulation`: the
//!   versions to snap and the dependencies are taken as given (Ripple's lane simulations; never pushed).
//! - `_tag <data>` (legacy's `TagFromScopeCmd`): Ripple's release after a merge to main. Each component's snap
//!   becomes a tag: its Version copied with the dependencies at their exact versions, the log of the snap it tags
//!   (the message given, else the snap's), its build data copied from the snap when every snap was built
//!   successfully (legacy's populateArtifactsFrom; the snaps marked `hidden`), else built again (`--rebuild`).
//!
//! The Version objects are legacy's: the component's Version as it was, the dependencies, the dependency-resolver
//! data and the aspects at their new versions, flattened dependencies and edges recomputed the way `bitx snap`
//! computes them (legacy's FlattenedEdgesGetter), a new log, parents, origin, build status and the build's data.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::hash::{is_hash, random_hash, sha1_hex};
use crate::heads::{Lane, LaneId};
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::remote::Remote;
use crate::repo::{Repository, Transaction};
use crate::semver::Semver;

/// An item of update-dependencies' data (legacy `DepUpdateItemRaw`).
#[derive(Debug, Clone, Default)]
pub struct DepUpdateItem {
    pub component_id: String,
    /// `scope/name@<version or range>` (Ripple sends its graph's semver policy, `^1.0.0`)
    pub dependencies: Vec<String>,
    pub version_to_tag: Option<String>,
    pub version_to_snap: Option<String>,
}

/// An item of `_tag`'s data (legacy `TagDataPerCompRaw`).
#[derive(Debug, Clone, Default)]
pub struct TagDataItem {
    pub component_id: String,
    pub dependencies: Vec<String>,
    pub version_to_tag: Option<String>,
    pub prerelease_id: Option<String>,
    pub message: Option<String>,
}

fn parse_array(data: &str) -> Result<Vec<Value>> {
    let parsed: Value = serde_json::from_str(data)
        .map_err(|e| anyhow!("failed parsing the data entered as JSON. err {e}"))?;
    let Value::Array(items) = parsed else {
        bail!("expect data to be an array")
    };
    Ok(items)
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().map(String::from))
        .collect()
}

fn opt_str(v: &Value) -> Option<String> {
    v.as_str().map(String::from).filter(|s| !s.is_empty())
}

/// update-dependencies' data, validated as legacy's parseData does.
pub fn parse_update_items(data: &str) -> Result<Vec<DepUpdateItem>> {
    let items = parse_array(data)?;
    for item in &items {
        if js_falsy(&item["componentId"]) {
            bail!("expect data item to have \"componentId\" prop");
        }
        if js_falsy(&item["dependencies"]) {
            bail!("expect data item to have \"dependencies\" prop");
        }
    }
    Ok(items
        .iter()
        .map(|i| DepUpdateItem {
            component_id: i["componentId"].as_str().unwrap_or_default().to_string(),
            dependencies: str_list(&i["dependencies"]),
            version_to_tag: opt_str(&i["versionToTag"]),
            version_to_snap: opt_str(&i["versionToSnap"]),
        })
        .collect())
}

/// `_tag`'s data, validated as legacy's parseData does.
pub fn parse_tag_items(data: &str) -> Result<Vec<TagDataItem>> {
    let items = parse_array(data)?;
    for item in &items {
        if js_falsy(&item["componentId"]) {
            bail!("expect data item to have \"componentId\" prop");
        }
    }
    Ok(items
        .iter()
        .map(|i| TagDataItem {
            component_id: i["componentId"].as_str().unwrap_or_default().to_string(),
            dependencies: str_list(&i["dependencies"]),
            version_to_tag: opt_str(&i["versionToTag"]),
            prerelease_id: opt_str(&i["prereleaseId"]),
            message: opt_str(&i["message"]),
        })
        .collect())
}

fn js_falsy(v: &Value) -> bool {
    crate::version_builder::js_falsy(v)
}

#[derive(Debug, Default, Clone)]
pub struct UpdateDepsOptions {
    /// tag instead of snap (legacy `--tag`)
    pub tag: bool,
    /// lane simulation (legacy `--simulation`): versions and dependencies as given, never pushed
    pub simulation: bool,
    /// export the new versions (legacy `--push`)
    pub push: bool,
    pub message: Option<String>,
    pub username: Option<String>,
    pub email: Option<String>,
    /// the lane the components are on (legacy `--lane`)
    pub lane: Option<String>,
    /// legacy `--skip-new-scope-validation`
    pub skip_new_scope_validation: bool,
    /// (tests, benchmarks) build what bitx runs natively, the build recorded as failed instead of failing the command
    pub partial: bool,
}

#[derive(Debug, Default, Clone)]
pub struct TagFromScopeOptions {
    pub push: bool,
    /// run the whole build instead of copying the snaps' build data (legacy `--rebuild-artifacts`; Ripple's
    /// `--rebuild`)
    pub rebuild_artifacts: bool,
    /// legacy `--ignore-last-pkg-json` (recorded for the build of the tag; the copied package artifacts are the snap's)
    pub ignore_last_pkg_json: bool,
    pub override_head: bool,
    pub detach_head: bool,
    pub ignore_newest_version: bool,
    /// the tag message for components whose data has none (legacy `-m`)
    pub message: Option<String>,
    /// the release type for components whose data has no versionToTag (legacy `--increment`/`--patch`/...)
    pub release: Option<String>,
    pub pre_id: Option<String>,
    pub increment_by: u32,
    /// legacy `--ver`: one exact version for every component without a versionToTag
    pub exact: Option<String>,
    pub partial: bool,
}

/// A component versioned by the run.
#[derive(Debug, Clone)]
pub struct Versioned {
    pub id: ComponentId,
    /// its new version's name: the tag, else the snap's hash
    pub version: String,
    pub hash: String,
    /// the version it was made from
    pub previous: String,
    /// update-dependencies: the dependencies given, at their resolved versions (legacy's report); `_tag`: the
    /// dependencies the run changed (`scope/name@version`)
    pub dependencies: Vec<String>,
}

#[derive(Debug, Default)]
pub struct FromScopeReport {
    pub versioned: Vec<Versioned>,
    /// `succeed` / `failed`
    pub build_status: String,
    /// the build's error, when it failed
    pub error: Option<String>,
    /// the build, when one ran (none: the snaps' build data copied)
    pub build: Option<crate::sign::SignReport>,
    /// the snaps marked hidden (`_tag` from built snaps)
    pub hidden: Vec<String>,
    /// pushed to the components' scopes (or the lane's)
    pub exported: bool,
    /// the packages published by the build
    pub published: Vec<String>,
}

pub(crate) fn require_bare_scope(scope_dir: &Path, msg: &str) -> Result<()> {
    if !crate::sign::is_bare_scope(scope_dir) {
        bail!("{msg}");
    }
    Ok(())
}

/// A workspace whose local scope is the bare scope, for the imports and the export (removed after).
pub(crate) struct TempWs {
    pub(crate) ws: crate::workspace::Workspace,
    dir: PathBuf,
}

impl TempWs {
    pub(crate) fn new(scope_dir: &Path, kind: &str) -> Result<Self> {
        let dir = scope_dir
            .join("tmp")
            .join(format!("{kind}-{}", uuid::Uuid::new_v4().simple()));
        let ws = crate::sign::build_workspace(scope_dir, &dir)?;
        Ok(Self { ws, dir })
    }
}

impl Drop for TempWs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(crate) fn scope_name(repo: &Repository) -> String {
    repo.scope_json()
        .ok()
        .flatten()
        .and_then(|s| s["name"].as_str().map(String::from))
        .unwrap_or_default()
}

/// legacy validateScopeIsNew: the scope has no components of its own (with a head) - it's a new bare scope that only
/// caches what it imported.
fn validate_scope_is_new(repo: &Repository) -> Result<()> {
    let name = scope_name(repo);
    for item in repo
        .read_index()?
        .components
        .iter()
        .filter(|c| !c.is_symlink)
    {
        let id = ComponentId::parse_scoped(&item.id()).0;
        if id.scope != name {
            continue;
        }
        if ModelComponent::load(repo, &id)?
            .and_then(|m| m.head())
            .is_some()
        {
            bail!(
                "unable to run update-dependencies command on an existing scope \"{name}\".\nplease create a new scope (bit init --bare) and run it from there.\nto bypass this error, use --skip-new-scope-validation flag (not recommended. it could corrupt the components irreversibly)"
            );
        }
    }
    Ok(())
}

/// The highest tag of `id` the range allows, prereleases included (legacy getExactVersionBySemverRange: semver's
/// maxSatisfying with includePrerelease). A hash is taken as it is.
fn exact_by_semver(repo: &Repository, id: &ComponentId, range: Option<&str>) -> Result<String> {
    let range = range.unwrap_or("*");
    if is_hash(range) {
        return Ok(range.to_string());
    }
    let shown = format!("{id}@{range}");
    let model = ModelComponent::load(repo, id)?.ok_or_else(|| {
        anyhow!("unable to find a version that satisfies \"{range}\" of \"{shown}\"")
    })?;
    let parsed = crate::install::range::Range::parse(if range == "latest" { "*" } else { range });
    let best = parsed.and_then(|r| {
        model
            .tags()
            .into_iter()
            .filter_map(|(t, _)| Semver::parse(&t).map(|v| (v, t)))
            .filter(|(v, _)| r.satisfies_including_prerelease(v))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, t)| t)
    });
    best.ok_or_else(|| {
        anyhow!("unable to find a version that satisfies \"{range}\" of \"{shown}\"")
    })
}

/// legacy getValidVersionOrReleaseType: an exact version, else a release type.
fn version_or_release(v: &str) -> Result<(String, Option<String>)> {
    if Semver::parse(v).is_some() {
        return Ok(("patch".into(), Some(v.to_string())));
    }
    const RELEASES: &[&str] = &[
        "major",
        "premajor",
        "minor",
        "preminor",
        "patch",
        "prepatch",
        "prerelease",
    ];
    if RELEASES.contains(&v) {
        return Ok((v.to_string(), None));
    }
    bail!("error: version {v} is not a valid semantic version. learn more: https://semver.org")
}

/// The Version `base` with the dependencies and aspects in `updated` (searched by id, the first one found) at their
/// versions, as legacy's updateDependenciesVersionsOfComponent changes them: the dependency entries (with the package
/// name the dependency-resolver data has for them), the aspects' ids, and the dependency-resolver data's component
/// entries. Returns the dependencies it changed (`scope/name@version`).
pub(crate) fn apply_dep_versions(
    v: &mut Value,
    id: &ComponentId,
    updated: &[(ComponentId, String)],
) -> Result<Vec<String>> {
    let find = |scope: &str, name: &str| {
        updated
            .iter()
            .find(|(u, _)| u.scope == scope && u.name == name)
            .map(|(_, ver)| ver.clone())
    };
    let key = |o: &Value| {
        (
            o["scope"].as_str().unwrap_or_default().to_string(),
            o["name"].as_str().unwrap_or_default().to_string(),
        )
    };
    let dr_packages: Vec<((String, String), String)> = v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT))
        .flat_map(|e| {
            e["data"]["dependencies"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|d| d["__type"] == "component" || d["componentId"].is_object())
        .filter_map(|d| {
            Some((
                key(&d["componentId"]),
                d["packageName"].as_str()?.to_string(),
            ))
        })
        .collect();
    let mut changed: Vec<String> = Vec::new();
    for field in ["dependencies", "devDependencies", "peerDependencies"] {
        for d in v[field].as_array_mut().into_iter().flatten() {
            let (scope, name) = key(&d["id"]);
            let Some(ver) = find(&scope, &name) else {
                continue;
            };
            let package = dr_packages.iter().find(|(k, _)| *k == (scope.clone(), name.clone())).map(|(_, p)| p.clone()).ok_or_else(|| {
                anyhow!("unable to find the package-name of \"{scope}/{name}\" dependency inside the dependency-resolver data of \"{id}\"")
            })?;
            d["id"] = json!({ "scope": scope, "name": name, "version": ver });
            d["packageName"] = json!(package);
            let s = format!("{scope}/{name}@{ver}");
            if !changed.contains(&s) {
                changed.push(s);
            }
        }
    }
    for e in v["extensions"].as_array_mut().into_iter().flatten() {
        if let Some(eid) = e.get_mut("extensionId").filter(|x| x.is_object()) {
            let (scope, name) = key(eid);
            if let Some(ver) = find(&scope, &name) {
                *eid = json!({ "scope": scope, "name": name, "version": ver });
            }
        }
        if ext_id(e).as_deref() != Some(crate::fs_version::DEP_RESOLVER_ASPECT) {
            continue;
        }
        for d in e["data"]["dependencies"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if !d["componentId"].is_object() {
                continue;
            }
            let (scope, name) = key(&d["componentId"]);
            if let Some(ver) = find(&scope, &name) {
                d["componentId"]["version"] = json!(ver);
                d["version"] = json!(ver);
                // (ComponentDependency.serialize: the id with its version)
                if d["id"].as_str().is_some_and(|i| {
                    i.starts_with(&format!("{scope}/{name}@")) || i == format!("{scope}/{name}")
                }) {
                    d["id"] = json!(format!("{scope}/{name}@{ver}"));
                }
            }
        }
    }
    Ok(changed)
}

/// A new Version being made from `base`.
pub(crate) struct Planned {
    pub(crate) id: ComponentId,
    pub(crate) model: ModelComponent,
    pub(crate) base_hash: String,
    pub(crate) base: Version,
    /// the tag, else the snap's hash
    pub(crate) name: String,
    pub(crate) tag: Option<String>,
    pub(crate) hash: String,
    pub(crate) value: Value,
    pub(crate) changed: Vec<String>,
    /// the parent recorded (legacy addVersion)
    pub(crate) parent: String,
}

/// The Version's fields a new version gets (legacy Version.fromComponent + addVersion; the same `bitx snap` sets).
/// `batch_id`: a VersionMaker run's (`_tag`); update-dependencies saves its versions without one.
pub(crate) fn new_version_fields(
    v: &mut Value,
    id: &ComponentId,
    log: Map<String, Value>,
    parent: &str,
    lane: Option<(&LaneId, &str)>,
    batch_id: Option<&str>,
) {
    let o = v.as_object_mut().expect("a Version is an object");
    o.insert("log".into(), Value::Object(log));
    o.insert("parents".into(), json!([parent]));
    o.insert(
        "bitVersion".into(),
        crate::snap::version_bit_version().into(),
    );
    o.insert("schema".into(), crate::snap::CURRENT_VERSION_SCHEMA.into());
    o.insert("buildStatus".into(), "pending".into());
    let mut origin = Map::new();
    origin.insert("id".into(), json!({ "scope": id.scope, "name": id.name }));
    if let Some((lid, hash)) = lane {
        origin.insert(
            "lane".into(),
            json!({ "scope": lid.scope, "name": lid.name, "hash": hash }),
        );
    }
    o.insert("origin".into(), Value::Object(origin));
    // (a new Version has none of its parent's history flags or modifications)
    for k in ["batchId", "squashed", "unrelated", "hidden"] {
        o.shift_remove(k);
    }
    o.insert("modified".into(), json!([]));
    if let Some(b) = batch_id {
        o.insert("batchId".into(), b.into());
    }
}

pub(crate) fn log_entry(
    message: &str,
    date: &str,
    username: Option<&str>,
    email: Option<&str>,
) -> Map<String, Value> {
    let mut log = Map::new();
    log.insert("message".into(), message.into());
    log.insert("date".into(), date.into());
    if let Some(u) = username {
        log.insert("username".into(), u.into());
    }
    if let Some(e) = email {
        log.insert("email".into(), e.into());
    }
    log
}

/// What the run changed in the scope, to put back when its build fails (legacy persists nothing then).
#[derive(Default)]
pub(crate) struct Undo {
    /// (hash, its previous compressed bytes, none: it didn't exist)
    objects: Vec<(String, Option<Vec<u8>>)>,
}

impl Undo {
    fn remember(&mut self, repo: &Repository, hash: &str) -> Result<()> {
        if !self.objects.iter().any(|(h, _)| h == hash) {
            self.objects
                .push((hash.to_string(), repo.read_compressed(hash)?));
        }
        Ok(())
    }

    pub(crate) fn apply(&self, repo: &Repository) {
        for (hash, bytes) in &self.objects {
            match bytes {
                Some(b) => {
                    let _ = repo.write_compressed(hash, b);
                }
                None => {
                    let _ = std::fs::remove_file(repo.object_path(hash));
                }
            }
        }
    }
}

/// Writes the planned Versions (with their edges) and moves the heads: the Component's on main, the Lane's on a lane
/// (a hidden updateDependent stays hidden - legacy addVersion keeps the entry's bucket).
pub(crate) fn write_versions(
    repo: &Repository,
    planned: &[Planned],
    edges: Vec<RawObject>,
    lane: Option<&Lane>,
    detach_head: bool,
    undo: &mut Undo,
) -> Result<()> {
    let mut txn = Transaction::new();
    for p in planned {
        undo.remember(repo, &p.hash)?;
        txn.replace_object(RawObject::json(
            ObjectType::Version,
            p.hash.clone(),
            &crate::snap::reorder_version(p.value.clone()),
        )?);
    }
    for e in edges {
        undo.remember(repo, &e.hash)?;
        txn.object(e);
    }
    match lane {
        Some(l) => {
            undo.remember(repo, &l.hash)?;
            let mut lv = repo.load_required(&l.hash)?.json_value()?;
            for p in planned {
                let entry = format!("{}@", p.id);
                let hidden = lv["updateDependents"].as_array().is_some_and(|u| {
                    u.iter()
                        .any(|x| x.as_str().is_some_and(|s| s.starts_with(&entry)))
                });
                let visible = lv["components"].as_array().is_some_and(|c| {
                    c.iter().any(|c| {
                        c["id"]["scope"] == p.id.scope.as_str()
                            && c["id"]["name"] == p.id.name.as_str()
                    })
                });
                if hidden && !visible {
                    for u in lv["updateDependents"].as_array_mut().into_iter().flatten() {
                        if u.as_str().is_some_and(|s| s.starts_with(&entry)) {
                            *u = json!(format!("{}@{}", p.id, p.hash));
                        }
                    }
                    continue;
                }
                if let Some(ud) = lv
                    .get_mut("updateDependents")
                    .and_then(|u| u.as_array_mut())
                {
                    ud.retain(|u| !u.as_str().is_some_and(|s| s.starts_with(&entry)));
                }
                if !lv["components"].is_array() {
                    lv["components"] = json!([]);
                }
                let comps = lv["components"].as_array_mut().expect("components");
                match comps.iter_mut().find(|c| {
                    c["id"]["scope"] == p.id.scope.as_str() && c["id"]["name"] == p.id.name.as_str()
                }) {
                    Some(c) => c["head"] = json!(p.hash),
                    None => comps.push(
                        json!({ "id": { "scope": p.id.scope, "name": p.id.name }, "head": p.hash }),
                    ),
                }
            }
            txn.replace_object(RawObject::json(ObjectType::Lane, l.hash.clone(), &lv)?);
        }
        None => {
            for p in planned {
                undo.remember(repo, &p.model.hash)?;
                let mut mv = ModelComponent::load(repo, &p.id)?
                    .ok_or_else(|| anyhow!("{} vanished from the scope", p.id))?
                    .value;
                if detach_head {
                    let mut history = mv["detachedHeads"]["history"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    if let Some(cur) = mv["detachedHeads"]["current"].as_str() {
                        history.push(cur.into());
                    }
                    mv["detachedHeads"] = json!({ "current": p.hash, "history": history });
                } else {
                    mv["head"] = json!(p.hash);
                }
                if let Some(t) = &p.tag {
                    let versions = mv
                        .as_object_mut()
                        .expect("component")
                        .entry("versions")
                        .or_insert_with(|| json!({}));
                    versions[t] = json!(p.hash);
                }
                let state = mv
                    .as_object_mut()
                    .expect("component")
                    .entry("state")
                    .or_insert_with(|| json!({ "versions": {} }));
                state["versions"][p.tag.as_ref().unwrap_or(&p.hash)] = json!({ "local": true });
                txn.replace_object(RawObject::json(
                    ObjectType::Component,
                    p.model.hash.clone(),
                    &crate::snap::component_order(mv),
                )?);
            }
        }
    }
    txn.commit(repo)
}

/// A LaneHistory entry (legacy updateLaneHistory: the lane's components and hidden dependents now, keyed by a new id).
pub(crate) fn add_lane_history(
    repo: &Repository,
    scope_dir: &Path,
    lane_id: &LaneId,
    message: &str,
) -> Result<()> {
    let lane = Lane::load(repo, lane_id)?.ok_or_else(|| anyhow!("the lane {lane_id} vanished"))?;
    let lv = repo.load_required(&lane.hash)?.json_value()?;
    let hist_hash = sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
    let mut hist = match repo.load(&hist_hash)? {
        Some(o) => o.json_value()?,
        None => {
            json!({ "name": lane_id.name, "scope": lane_id.scope, "laneHash": lane.hash, "history": {} })
        }
    };
    let who = crate::lane::Identity::load(scope_dir);
    let mut log = Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert("message".into(), message.into());
    log.insert("date".into(), crate::lane::now_ms().into());
    let components: Vec<Value> = lv["components"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            json!(format!(
                "{}/{}@{}",
                c["id"]["scope"].as_str().unwrap_or(""),
                c["id"]["name"].as_str().unwrap_or(""),
                c["head"].as_str().unwrap_or("")
            ))
        })
        .collect();
    let ud = lv["updateDependents"]
        .as_array()
        .cloned()
        .map(Value::Array)
        .unwrap_or_else(|| json!([]));
    if !hist["history"].is_object() {
        hist["history"] = json!({});
    }
    hist["history"][uuid::Uuid::new_v4().to_string()] =
        json!({ "log": Value::Object(log), "components": components, "updateDependents": ud });
    let mut txn = Transaction::new();
    txn.replace_object(RawObject::json(ObjectType::LaneHistory, hist_hash, &hist)?);
    txn.commit(repo)
}

/// The new versions built natively, as sign builds (each env's own tools, never Bit's runtime): the Versions get the
/// build's data and status (no `modified` entry: they were made by this run).
pub(crate) fn build(
    scope_dir: &Path,
    remote: &Remote,
    planned: &[Planned],
    partial: bool,
) -> Result<crate::sign::SignReport> {
    let ids: Vec<String> = planned
        .iter()
        .map(|p| format!("{}@{}", p.id, p.hash))
        .collect();
    let opts = crate::sign::SignOptions {
        original_scope: true,
        save_locally: true,
        partial,
        no_modified_log: true,
        ..Default::default()
    };
    crate::sign::sign(scope_dir, remote, &ids, &opts)?.ok_or_else(|| anyhow!("nothing was built"))
}

/// Pushes the scope's new versions to their scopes (on a lane: the lane, to its scope), as `bitx export` sends them;
/// `resend`: existing Versions that changed (the snaps a `_tag` marked hidden), sent along.
fn push(
    scope_dir: &Path,
    remote: &Remote,
    lane: Option<&LaneId>,
    resend: Vec<(ComponentId, String)>,
    origin: &'static str,
) -> Result<()> {
    let tmp = TempWs::new(scope_dir, "export")?;
    if let Some(l) = lane {
        let bitmap = json!({ "_bit_lane": { "id": { "name": l.name, "scope": l.scope }, "exported": true }, "$schema-version": "17.0.0" });
        std::fs::write(
            tmp.ws.root.join(".bitmap"),
            format!(
                "/* THIS IS A BIT-AUTO-GENERATED FILE. DO NOT EDIT. */\n\n{}\n",
                serde_json::to_string_pretty(&bitmap)?
            ),
        )?;
    }
    // (legacy's exportOrigin: `update-dependencies`, or `tag` for tag-from-scope)
    let opts = crate::export::ExportOptions {
        resend,
        origin: Some(origin),
        ..Default::default()
    };
    crate::export::export_with(&tmp.ws, remote, &opts).context("exporting the new versions")?;
    Ok(())
}

fn import_objects(tmp: &TempWs, remote: &Remote, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let fetch = crate::import::ImportOptions {
        objects_only: true,
        ..Default::default()
    };
    crate::import::import(&tmp.ws, remote, ids, &fetch)?;
    Ok(())
}

/// `update-dependencies <data>` from the bare scope at `scope_dir`.
pub fn update_dependencies(
    scope_dir: &Path,
    remote: &Remote,
    items: &[DepUpdateItem],
    opts: &UpdateDepsOptions,
) -> Result<FromScopeReport> {
    require_bare_scope(scope_dir, "update-dependencies command is not available from a workspace, please create a new bare-scope (bit init --bare) and run it from there")?;
    if opts.push && opts.simulation {
        bail!("you cannot use both --push and --simulation flags");
    }
    let repo = Repository::open(scope_dir)?;
    if !opts.skip_new_scope_validation {
        validate_scope_is_new(&repo)?;
    }
    let lane_id = match opts.lane.as_deref() {
        Some(l) => Some(
            LaneId::parse(l)
                .ok_or_else(|| anyhow!("--lane expects <scope>/<lane-name>, got \"{l}\""))?,
        ),
        None => None,
    };
    let tmp = TempWs::new(scope_dir, "update-dependencies")?;
    // 1. the lane (its components and hidden dependents, with what they reference), the components, and (not a
    //    simulation) the dependencies' Components at their latest - fresh from their scopes, to resolve the ranges
    if let Some(l) = &lane_id {
        crate::progress::phase(format!("importing the lane {l}"), 0);
        let fetched = crate::import::fetch_lane(&repo, remote, l, true, true)
            .with_context(|| format!("importing the lane {l}"))?;
        // the lane recorded in the scope (its components and hidden dependents with their remote heads), as a lane
        // import records it: the export later sends what's ahead of those
        let mut heads = fetched.components.clone();
        heads.extend(
            fetched.value["updateDependents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|u| u.as_str())
                .filter_map(|u| {
                    let (id, v) = ComponentId::parse_scoped(u);
                    Some((id, v?))
                }),
        );
        crate::import::register_lane(&repo, l, &fetched.hash, &heads)?;
    }
    let lane = match &lane_id {
        Some(l) => Some(
            Lane::load(&repo, l)?
                .ok_or_else(|| anyhow!("the lane {l} isn't in the scope after importing it"))?,
        ),
        None => None,
    };
    let parsed: Vec<(ComponentId, &DepUpdateItem)> = items
        .iter()
        .map(|i| (ComponentId::parse_scoped(&i.component_id).0, i))
        .collect();
    let on_lane = |id: &ComponentId| {
        lane.as_ref().and_then(|l| {
            l.components
                .get(id)
                .or_else(|| l.update_dependents.get(id))
                .cloned()
        })
    };
    let mut to_import: Vec<String> = parsed
        .iter()
        .filter(|(id, _)| on_lane(id).is_none())
        .map(|(id, _)| id.to_string())
        .collect();
    if !opts.simulation {
        for (_, item) in &parsed {
            for d in &item.dependencies {
                let (dep, _) = ComponentId::parse_scoped(d);
                if lane.as_ref().is_some_and(|l| {
                    l.components.contains_key(&dep) || l.update_dependents.contains_key(&dep)
                }) {
                    continue;
                }
                let s = dep.to_string();
                if !to_import.contains(&s) {
                    to_import.push(s);
                }
            }
        }
    }
    crate::progress::phase(
        format!(
            "importing {} component{} (the seeders of the update-dependencies process)",
            to_import.len(),
            if to_import.len() == 1 { "" } else { "s" }
        ),
        0,
    );
    import_objects(&tmp, remote, &to_import).context("importing the components to update")?;

    // 2. each component's new version: its current one (the lane's head on a lane), the dependencies at their exact
    //    versions, the version to snap (or tag)
    let date = crate::lane::now_ms();
    let log = log_entry(
        opts.message.as_deref().unwrap_or("update-dependencies"),
        &date,
        Some(opts.username.as_deref().unwrap_or("ci")),
        Some(opts.email.as_deref().unwrap_or("ci@bit.dev")),
    );
    let mut planned: Vec<Planned> = Vec::new();
    let mut deps_of: Vec<Vec<(ComponentId, String)>> = Vec::new();
    for (id, item) in &parsed {
        let model = ModelComponent::load(&repo, id)?
            .ok_or_else(|| anyhow!("component \"{id}\" was not found"))?;
        let id = model.id();
        let base_hash = on_lane(&id)
            .or_else(|| model.head())
            .ok_or_else(|| anyhow!("component \"{id}\" has no versions"))?;
        let base = Version::load(&repo, &base_hash)?
            .ok_or_else(|| anyhow!("the Version {base_hash} of {id} isn't in the scope"))?;
        let mut deps: Vec<(ComponentId, String)> = Vec::new();
        for d in &item.dependencies {
            let (dep, range) = ComponentId::parse_scoped(d);
            let version = if opts.simulation {
                // a simulation has the dependencies' objects from the earlier steps of its job at most: as given
                range.unwrap_or_default()
            } else if let Some(head) = lane.as_ref().and_then(|l| {
                l.components
                    .get(&dep)
                    .or_else(|| l.update_dependents.get(&dep))
            }) {
                head.clone()
            } else {
                exact_by_semver(&repo, &dep, range.as_deref())?
            };
            deps.push((dep, version));
        }
        let (name, tag, hash) = if opts.tag {
            let (release, exact) =
                version_or_release(item.version_to_tag.as_deref().unwrap_or("patch"))?;
            let tag = crate::snap::version_to_add(
                Some(&model),
                &id,
                &release,
                exact.as_deref(),
                1,
                None,
                None,
            )?;
            (tag.clone(), Some(tag), random_hash())
        } else {
            let hash = match &item.version_to_snap {
                Some(h) => {
                    if !is_hash(h) {
                        bail!("update-dependencies command received an invalid version {h} to snap. make sure it's a string, Hex and 40 characters long.");
                    }
                    if repo.has(h) {
                        bail!("unable to snap {id} with the specified hash {h}, it's already exists in the scope");
                    }
                    h.clone()
                }
                None => random_hash(),
            };
            (hash.clone(), None, hash)
        };
        let value = base.value.clone();
        planned.push(Planned {
            id,
            model,
            base_hash: base_hash.clone(),
            base,
            name,
            tag,
            hash,
            value,
            changed: Vec::new(),
            parent: base_hash,
        });
        deps_of.push(deps);
    }
    // 3. the dependencies at their versions (a component of the run depended on at its new version: the run's ids
    //    first, as legacy's updatedIds), the flattened data, the log and history fields
    let current: Vec<(ComponentId, String)> = planned
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    for (p, deps) in planned.iter_mut().zip(&deps_of) {
        let updated: Vec<(ComponentId, String)> = current
            .iter()
            .cloned()
            .chain(deps.iter().cloned())
            .collect();
        apply_dep_versions(&mut p.value, &p.id, &updated)?;
        // (legacy's report lists the dependencies it was given, at their resolved versions)
        p.changed = deps.iter().map(|(d, v)| format!("{d}@{v}")).collect();
        let lane_origin = lane.as_ref().map(|l| (&l.id, l.hash.as_str()));
        let parent = p.parent.clone();
        new_version_fields(&mut p.value, &p.id, log.clone(), &parent, lane_origin, None);
    }
    let edges = flatten(&repo, &mut planned)?;
    let mut undo = Undo::default();
    write_versions(&repo, &planned, edges, lane.as_ref(), false, &mut undo)?;
    // 4. the build (legacy: the whole pipeline, an error fails the command and nothing is saved)
    let report = match build(scope_dir, remote, &planned, opts.partial) {
        Ok(r) => r,
        Err(e) => {
            undo.apply(&repo);
            return Err(e.context("building the updated components"));
        }
    };
    if report.build_status != crate::sign::SUCCEED && !opts.partial {
        undo.apply(&repo);
        bail!(
            "{}",
            report
                .error
                .clone()
                .unwrap_or_else(|| "the build of the updated components failed".into())
        );
    }
    if let Some(l) = &lane_id {
        add_lane_history(&repo, scope_dir, l, "update-dependencies")?;
    }
    let mut out = finish(planned, Some(report));
    // 5. --push
    if opts.push {
        push(
            scope_dir,
            remote,
            lane_id.as_ref(),
            Vec::new(),
            "update-dependencies",
        )?;
        out.exported = true;
    }
    Ok(out)
}

pub(crate) fn flatten(repo: &Repository, planned: &mut [Planned]) -> Result<Vec<RawObject>> {
    let mut items: Vec<crate::snap::ScopeVersion<'_>> = planned
        .iter_mut()
        .map(|p| crate::snap::ScopeVersion {
            id: &p.id,
            name: &p.name,
            value: &mut p.value,
            parent: Some(&p.base),
        })
        .collect();
    crate::snap::flatten_scope_versions(repo, &mut items)
}

fn finish(planned: Vec<Planned>, build: Option<crate::sign::SignReport>) -> FromScopeReport {
    let (build_status, error, published) = match &build {
        Some(r) => (r.build_status.clone(), r.error.clone(), r.published.clone()),
        None => (crate::sign::SUCCEED.to_string(), None, Vec::new()),
    };
    FromScopeReport {
        versioned: planned
            .into_iter()
            .map(|p| Versioned {
                id: p.id,
                version: p.name,
                hash: p.hash,
                previous: p.base_hash,
                dependencies: p.changed,
            })
            .collect(),
        build_status,
        error,
        build,
        published,
        ..Default::default()
    }
}

/// `_tag <data>` from the bare scope at `scope_dir`.
pub fn tag_from_scope(
    scope_dir: &Path,
    remote: &Remote,
    items: &[TagDataItem],
    opts: &TagFromScopeOptions,
) -> Result<FromScopeReport> {
    require_bare_scope(scope_dir, "unable to run this command from a workspace, please create a new bare-scope and run it from there")?;
    let repo = Repository::open(scope_dir)?;
    let ignore_newest = opts.ignore_newest_version || opts.detach_head || opts.override_head;
    // legacy checkForNewerVersions: --ignore-newest-version without --detach-head moves the head (override)
    let override_head = opts.override_head || (opts.ignore_newest_version && !opts.detach_head);
    let tmp = TempWs::new(scope_dir, "tag")?;
    // 1. the components (at the versions given), then their dependencies at their latest, fresh - to resolve ranges
    let parsed: Vec<(ComponentId, Option<String>, &TagDataItem)> = items
        .iter()
        .map(|i| {
            let (id, v) = ComponentId::parse_scoped(&i.component_id);
            (id, v, i)
        })
        .collect();
    let seeders: Vec<String> = parsed
        .iter()
        .map(|(id, v, _)| {
            v.as_ref()
                .map(|v| format!("{id}@{v}"))
                .unwrap_or_else(|| id.to_string())
        })
        .collect();
    crate::progress::phase(
        format!(
            "importing {} component{} (the seeders to tag)",
            seeders.len(),
            if seeders.len() == 1 { "" } else { "s" }
        ),
        0,
    );
    import_objects(&tmp, remote, &seeders).context("importing the components to tag")?;
    let batch: Vec<&ComponentId> = parsed.iter().map(|(id, _, _)| id).collect();
    let mut deps_to_fetch: Vec<String> = Vec::new();
    for (id, ver, _) in &parsed {
        if let Some(v) = ver {
            let model = ModelComponent::load(&repo, id)?
                .ok_or_else(|| anyhow!("unable to find ModelComponent of {id}@{v}"))?;
            if let Some(head) = model.head() {
                if model.resolve(v).as_deref() != Some(head.as_str()) {
                    if !ignore_newest {
                        bail!("unable to tag \"{id}@{v}\", this version is older than the head {head}.\nif you're willing to lose the history from the head to the specified version, use --ignore-newest-version flag");
                    }
                    deps_to_fetch.push(id.to_string());
                }
            }
        }
    }
    for (_, _, item) in &parsed {
        for d in &item.dependencies {
            let s = ComponentId::parse_scoped(d).0.to_string();
            if !deps_to_fetch.contains(&s) {
                deps_to_fetch.push(s);
            }
        }
    }
    import_objects(&tmp, remote, &deps_to_fetch)
        .context("importing the dependencies of the components to tag")?;
    // 2. each tag: the version tagged, the dependencies (not tagged here) at the highest version their range allows
    let date = crate::lane::now_ms();
    // (legacy's VersionMaker: one batch id for the run's versions)
    let batch_id = uuid::Uuid::new_v4().to_string();
    let mut planned: Vec<Planned> = Vec::new();
    let mut deps_of: Vec<Vec<(ComponentId, String)>> = Vec::new();
    for (id, ver, item) in &parsed {
        let model = ModelComponent::load(&repo, id)?
            .ok_or_else(|| anyhow!("component \"{id}\" was not found"))?;
        let id = model.id();
        let base_hash = match ver {
            Some(v) => model
                .resolve(v)
                .ok_or_else(|| anyhow!("version {v} of {id} isn't in the scope"))?,
            None => model
                .head()
                .ok_or_else(|| anyhow!("{id} has no versions"))?,
        };
        let base = Version::load(&repo, &base_hash)?
            .ok_or_else(|| anyhow!("the Version {base_hash} of {id} isn't in the scope"))?;
        if base.value["buildStatus"].as_str().is_none() {
            bail!("tag-from-scope expect {id}@{base_hash} to have buildStatus");
        }
        let mut deps: Vec<(ComponentId, String)> = Vec::new();
        for d in &item.dependencies {
            let (dep, range) = ComponentId::parse_scoped(d);
            if batch.contains(&&dep) {
                continue;
            }
            deps.push((dep.clone(), exact_by_semver(&repo, &dep, range.as_deref())?));
        }
        let to_tag = item
            .version_to_tag
            .clone()
            .or_else(|| opts.exact.clone())
            .or_else(|| opts.release.clone())
            .unwrap_or_else(|| "patch".into());
        let (release, exact) = version_or_release(&to_tag)?;
        let tag = crate::snap::version_to_add(
            Some(&model),
            &id,
            &release,
            exact.as_deref(),
            opts.increment_by.max(1),
            item.prerelease_id.as_deref().or(opts.pre_id.as_deref()),
            None,
        )?;
        // legacy copyLogFromPreviousSnap: the snap's log, its message unless one is given, the date now
        let mut log: Map<String, Value> = base.value["log"].as_object().cloned().ok_or_else(|| anyhow!("addLogToComponents is set  copyLogFromPreviousSnap: true, but it is unable to find log in the previous snap"))?;
        let message = item
            .message
            .clone()
            .or_else(|| opts.message.clone())
            .filter(|m| !m.is_empty());
        if let Some(m) = message {
            log.insert("message".into(), m.into());
        }
        log.insert("date".into(), date.clone().into());
        let head = model.head();
        // legacy addVersion on main: the head as parent with --override-head, else the version tagged
        let parent = match (&head, override_head) {
            (Some(h), true) => h.clone(),
            _ => base_hash.clone(),
        };
        let mut value = base.value.clone();
        new_version_fields(&mut value, &id, log, &parent, None, Some(&batch_id));
        planned.push(Planned {
            id,
            model,
            base_hash,
            base,
            name: tag.clone(),
            tag: Some(tag),
            hash: random_hash(),
            value,
            changed: Vec::new(),
            parent,
        });
        deps_of.push(deps);
    }
    let tags: Vec<(ComponentId, String)> = planned
        .iter()
        .map(|p| (p.id.clone(), p.name.clone()))
        .collect();
    for (p, deps) in planned.iter_mut().zip(&deps_of) {
        let updated: Vec<(ComponentId, String)> =
            tags.iter().cloned().chain(deps.iter().cloned()).collect();
        p.changed = apply_dep_versions(&mut p.value, &p.id, &updated)?;
    }
    // 3. the build data: copied from the snaps when all of them were built successfully (legacy populateArtifactsFrom
    //    + combineBuildDataFrom), else the tags are built (--rebuild, or a snap not built yet)
    let populate = planned
        .iter()
        .all(|p| p.base.value["buildStatus"] == crate::sign::SUCCEED)
        && !opts.rebuild_artifacts;
    if populate {
        for p in planned.iter_mut() {
            p.value["buildStatus"] = json!(crate::sign::SUCCEED);
        }
    } else {
        for p in planned.iter_mut() {
            for e in p.value["extensions"].as_array_mut().into_iter().flatten() {
                if ext_id(e).as_deref() == Some("teambit.pipelines/builder") {
                    e["data"] = json!({});
                }
            }
        }
    }
    let edges = flatten(&repo, &mut planned)?;
    let mut undo = Undo::default();
    write_versions(&repo, &planned, edges, None, opts.detach_head, &mut undo)?;
    let mut hidden: Vec<(ComponentId, String)> = Vec::new();
    let mut published: Vec<String> = Vec::new();
    let report = if populate {
        // legacy's tag pipeline on the copied build (tagListener with populateArtifactsFrom: no build task runs, the
        // tag pipeline's do - PackComponents packs the tag, PublishComponents publishes it to an external registry);
        // a failed task fails the tag (throwOnError) and nothing is saved
        match tag_pipeline_on_copied_build(&repo, remote, &planned) {
            Ok(p) => published = p,
            Err(e) => {
                undo.apply(&repo);
                return Err(e);
            }
        }
        // the snaps tagged are marked hidden (legacy updateHiddenProp: `hidden`, a modified entry "marked as hidden")
        let who = crate::lane::Identity::load(scope_dir);
        let mut txn = Transaction::new();
        for p in &planned {
            let mut v = p.base.value.clone();
            v["hidden"] = json!(true);
            if !v["modified"].is_array() {
                v["modified"] = json!([]);
            }
            let mut m = Map::new();
            if let Some(u) = &who.username {
                m.insert("username".into(), u.clone().into());
            }
            if let Some(e) = &who.email {
                m.insert("email".into(), e.clone().into());
            }
            m.insert("message".into(), "marked as hidden".into());
            m.insert("date".into(), crate::lane::now_ms().into());
            v["modified"]
                .as_array_mut()
                .expect("modified")
                .push(Value::Object(m));
            undo.remember(&repo, &p.base_hash)?;
            txn.replace_object(RawObject::json(
                ObjectType::Version,
                p.base_hash.clone(),
                &v,
            )?);
            hidden.push((p.id.clone(), p.base_hash.clone()));
        }
        txn.commit(&repo)?;
        None
    } else {
        let r = match build(scope_dir, remote, &planned, opts.partial) {
            Ok(r) => r,
            Err(e) => {
                undo.apply(&repo);
                return Err(e.context("building the tags"));
            }
        };
        if r.build_status != crate::sign::SUCCEED && !opts.partial {
            undo.apply(&repo);
            bail!(
                "{}",
                r.error
                    .clone()
                    .unwrap_or_else(|| "the build of the tags failed".into())
            );
        }
        Some(r)
    };
    let mut out = finish(planned, report);
    out.published.extend(published);
    out.hidden = hidden.iter().map(|(id, h)| format!("{id}@{h}")).collect();
    if opts.push {
        push(scope_dir, remote, None, hidden, "tag")?;
        out.exported = true;
    }
    Ok(out)
}

/// legacy's tag pipeline on a tag whose build is copied from its snap (builder.tagListener with populateArtifactsFrom:
/// the build pipeline runs only the aspect tasks, the tag pipeline runs - pkg's PreparePackages, PackComponents and
/// PublishComponents - in a capsule holding the snap's artifacts), natively:
/// - PackComponents: the snap's package repacked as the tag - its files, with the package.json of the snap's build
///   (the pkg aspect's `pkgJson`; isolator.mergePkgJsonFromLastBuild) at the tag's version and componentId and with
///   the tag's dependency versions for the dependencies it has. (`--ignore-last-pkg-json`: the tag's own package.json.)
///   PreparePackages only writes the capsule's .npmignore: no report entry, and the snap's package already left out
///   what it ignores.
/// - PublishComponents: `npm publish <tarball> --quiet` (with a pre-release's `--tag <id>` and the pkg config's
///   `packageManagerPublishArgs`) when the component publishes to an external registry (its pkg config has
///   `packageJson.name` or `packageJson.publishConfig`, and not `avoidPublishToNPM`) - npm as a plain process, with
///   the user's npm config, as legacy's Publisher runs it.
/// The tag's builder data is then legacy's combineBuildDataFrom: these tasks' report, artifact and pkg data first, the
/// snap's others after. Returns the packages published (`name@version`).
fn tag_pipeline_on_copied_build(
    repo: &Repository,
    remote: &Remote,
    planned: &[Planned],
) -> Result<Vec<String>> {
    use crate::local_build::{now, PACK_ARTIFACT, PACK_DESCRIPTION};
    const PKG: &str = "teambit.pkg/pkg";
    const BUILDER: &str = "teambit.pipelines/builder";
    let mut published = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for p in planned {
        let mut v = Version::load(repo, &p.hash)?
            .ok_or_else(|| anyhow!("the Version {} vanished", p.hash))?;
        let tag = p.tag.clone().unwrap_or_else(|| p.name.clone());
        let name = crate::install::recorded_package_name(&v)
            .unwrap_or_else(|| crate::deps::detect::component_package_name(&p.id));
        let pack_start = now();
        let mut pack_errors: Vec<String> = Vec::new();
        let snap_builder = p.base.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some(BUILDER))
            .map(|e| e["data"].clone())
            .unwrap_or(Value::Null);
        // the package.json: the snap's build's (pkgJson), at the tag (legacy mergePkgJsonFromLastBuild)
        let dr = v.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT))
            .map(|e| e["data"].clone())
            .unwrap_or(Value::Null);
        let (deps, dev, peers) = crate::local_build::dependency_maps(&v, &dr);
        let last = snap_builder["aspectsData"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["aspectId"] == PKG)
            .map(|a| a["data"]["pkgJson"].clone())
            .filter(|p| p.is_object());
        let pj: Option<Value> = match last {
            Some(mut pj) => {
                pj["version"] = json!(tag);
                if pj["componentId"].is_object() {
                    pj["componentId"]["version"] = json!(tag);
                }
                for (key, current) in [
                    ("dependencies", &deps),
                    ("devDependencies", &dev),
                    ("peerDependencies", &peers),
                ] {
                    if let (Some(last), Some(cur)) = (pj[key].as_object_mut(), current.as_object())
                    {
                        for (dep, range) in last.iter_mut() {
                            if let Some(c) = cur.get(dep) {
                                *range = c.clone();
                            }
                        }
                    }
                }
                Some(pj)
            }
            None => {
                pack_errors.push(format!("getPkgJsonFromLastBuild, unable to find pkgJson of pkg aspect for {}@{}. to workaround this, use --ignore-last-pkg-json flag", p.id, p.base_hash));
                None
            }
        };
        // the capsule legacy packs: the component's files, the snap's artifacts but the pkg aspect's (isolator
        // getArtifacts with populateArtifactsFrom), the package.json above; less what its .npmignore leaves out
        let mut tar: Option<(String, Vec<u8>)> = None;
        if let Some(pj) = pj.as_ref() {
            match capsule_entries(repo, remote, &p.id, &v, &snap_builder) {
                Ok(mut entries) => {
                    entries.retain(|(rel, _)| rel != "package.json");
                    entries.push((
                        "package.json".into(),
                        crate::json::stringify_indent(pj, 2)?.into_bytes(),
                    ));
                    let rules = crate::local_build::npm_ignore_rules(v.env().as_deref());
                    entries.retain(|(rel, _)| {
                        rel == "package.json" || !crate::local_build::npm_ignored(&rules, rel)
                    });
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                    entries.dedup_by(|a, b| a.0 == b.0);
                    let tar_name = format!(
                        "package-tar/{}-{tag}.tgz",
                        name.trim_start_matches('@').replace('/', "-")
                    );
                    tar = Some((tar_name, crate::local_build::tarball(&entries)?));
                }
                Err(e) => pack_errors.push(format!("failed packing {}: {e:#}", p.id)),
            }
        }
        let pack_end = now();
        // PublishComponents
        let pkg_config = v.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some(PKG))
            .map(|e| e["config"].clone())
            .unwrap_or(Value::Null);
        let publishes = pkg_config["avoidPublishToNPM"] != true
            && (pkg_config["packageJson"]["name"]
                .as_str()
                .is_some_and(|n| !n.is_empty())
                || !crate::version_builder::js_falsy(&pkg_config["packageJson"]["publishConfig"])
                    && !pkg_config["packageJson"]["publishConfig"].is_null());
        let mut publish_report: Option<Value> = None;
        let mut published_pkg: Option<String> = None;
        if publishes && pack_errors.is_empty() {
            let start = now();
            let mut errors = Vec::new();
            if let Some((tar_name, bytes)) = &tar {
                match npm_publish(tar_name, bytes, &tag, &pkg_config) {
                    Ok(()) => {
                        published_pkg = Some(format!(
                            "{}@{tag}",
                            pj.as_ref()
                                .and_then(|p| p["name"].as_str())
                                .unwrap_or(&name)
                        ))
                    }
                    Err(e) => errors.push(e),
                }
            }
            publish_report = Some(
                json!({ "taskId": PKG, "taskName": "PublishComponents", "taskDescription": "Publishing components to the package registry", "startTime": start, "endTime": now(), "errors": errors, "warnings": [] }),
            );
            failures.extend(errors.iter().map(|e| format!("{}: {e}", p.id)));
        }
        failures.extend(pack_errors.iter().map(|e| format!("{}: {e}", p.id)));
        // the builder data: this run's first, then the snap's (combineBuildDataFrom)
        let (aspect, task, artifact) = PACK_ARTIFACT;
        let mut pipeline = vec![
            json!({ "taskId": aspect, "taskName": task, "taskDescription": PACK_DESCRIPTION, "startTime": pack_start, "endTime": pack_end, "errors": pack_errors, "warnings": [] }),
        ];
        pipeline.extend(publish_report);
        let mut artifacts: Vec<Value> = Vec::new();
        if let Some((tar_name, bytes)) = tar {
            let obj = RawObject::source(bytes);
            repo.write(&obj)?;
            artifacts.push(json!({ "name": artifact, "generatedBy": aspect, "storage": "default", "task": { "id": aspect, "name": task }, "files": [{ "relativePath": tar_name, "file": obj.hash }] }));
        }
        let mut pkg_data = Map::new();
        if let Some(pj) = &pj {
            pkg_data.insert("pkgJson".into(), pj.clone());
        }
        if let Some(pp) = &published_pkg {
            pkg_data.insert("publishedPackage".into(), json!(pp));
            published.push(pp.clone());
        }
        let mut aspects_data = vec![json!({ "aspectId": PKG, "data": Value::Object(pkg_data) })];
        for a in snap_builder["artifacts"].as_array().into_iter().flatten() {
            if !artifacts.iter().any(|x| {
                x["task"]["id"] == a["task"]["id"]
                    && x["task"]["name"] == a["task"]["name"]
                    && x["name"] == a["name"]
            }) {
                artifacts.push(a.clone());
            }
        }
        for a in snap_builder["aspectsData"].as_array().into_iter().flatten() {
            if !aspects_data.iter().any(|x| x["aspectId"] == a["aspectId"]) {
                aspects_data.push(a.clone());
            }
        }
        for t in snap_builder["pipeline"].as_array().into_iter().flatten() {
            if !pipeline
                .iter()
                .any(|x| x["taskId"] == t["taskId"] && x["taskName"] == t["taskName"])
            {
                pipeline.push(t.clone());
            }
        }
        for e in v.value["extensions"].as_array_mut().into_iter().flatten() {
            if ext_id(e).as_deref() == Some(BUILDER) {
                if !e["data"].is_object() {
                    e["data"] = json!({});
                }
                e["data"]["pipeline"] = Value::Array(pipeline.clone());
                e["data"]["artifacts"] = Value::Array(artifacts.clone());
                e["data"]["aspectsData"] = Value::Array(aspects_data.clone());
            }
        }
        repo.write_compressed(
            &p.hash,
            &RawObject::json(ObjectType::Version, p.hash.clone(), &v.value)?.compress()?,
        )?;
    }
    if !failures.is_empty() {
        bail!("the tag pipeline failed:\n{}", failures.join("\n"));
    }
    Ok(published)
}

/// The files of the capsule legacy packs a tag from (populateArtifactsFrom): the Version's own files and the files
/// of the snap's artifacts but the pkg aspect's (the snap's package), fetched from the component's scope when the
/// scope doesn't have them.
fn capsule_entries(
    repo: &Repository,
    remote: &Remote,
    id: &ComponentId,
    v: &Version,
    snap_builder: &Value,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mut wanted: Vec<(String, String)> = v
        .files()
        .into_iter()
        .map(|f| (f.relative_path, f.hash))
        .collect();
    for a in snap_builder["artifacts"].as_array().into_iter().flatten() {
        if a["generatedBy"] == "teambit.pkg/pkg" || a["task"]["id"] == "teambit.pkg/pkg" {
            continue;
        }
        for f in a["files"].as_array().into_iter().flatten() {
            if let (Some(rel), Some(h)) = (f["relativePath"].as_str(), f["file"].as_str()) {
                wanted.push((rel.to_string(), h.to_string()));
            }
        }
    }
    let missing: Vec<String> = wanted
        .iter()
        .filter(|(_, h)| !repo.has(h))
        .map(|(_, h)| h.clone())
        .collect();
    if !missing.is_empty() {
        crate::import::fetch_objects_into(repo, remote, &id.scope, None, &missing)
            .with_context(|| format!("fetching the artifacts of {id}"))?;
    }
    wanted
        .into_iter()
        .map(|(rel, h)| {
            Ok((
                rel.clone(),
                repo.load(&h)?
                    .ok_or_else(|| anyhow!("the file {rel} ({h}) isn't in the scope"))?
                    .body,
            ))
        })
        .collect()
}

/// legacy's Publisher.publishOneCapsule: `npm publish <tarball> --quiet`, a pre-release's identifier as its dist-tag,
/// then the pkg config's `packageManagerPublishArgs` - run where the tarball is, with the user's npm config.
fn npm_publish(
    tar_name: &str,
    bytes: &[u8],
    tag: &str,
    pkg_config: &Value,
) -> std::result::Result<(), String> {
    let dir = std::env::temp_dir().join(format!("bitx-publish-{}", uuid::Uuid::new_v4().simple()));
    let file = tar_name.rsplit('/').next().unwrap_or(tar_name).to_string();
    let run = || -> std::result::Result<(), String> {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(&file), bytes).map_err(|e| e.to_string())?;
        let mut args: Vec<String> = vec!["publish".into(), file.clone(), "--quiet".into()];
        // (getTagFlagForPreRelease: a pre-release whose first identifier isn't numeric)
        if let Some(id) = Semver::parse(tag)
            .and_then(|s| s.pre.first().cloned())
            .filter(|id| id.parse::<u64>().is_err())
        {
            args.extend(["--tag".to_string(), id]);
        }
        for a in pkg_config["packageManagerPublishArgs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str())
        {
            args.extend(a.split(' ').filter(|s| !s.is_empty()).map(String::from));
        }
        let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
        crate::progress::log(&format!(
            "_tag: {npm} {} at {}",
            args.join(" "),
            dir.display()
        ));
        let out = std::process::Command::new(npm)
            .args(&args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("failed running npm {}: {e}", args.join(" ")))?;
        if !out.status.success() {
            return Err(format!(
                "failed running npm {} at {}: {}{}",
                args.join(" "),
                dir.display(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(())
    };
    let r = run();
    let _ = std::fs::remove_dir_all(&dir);
    r
}
