//! `_merge-lane <from-lane> [to-lane]` (legacy's private MergeLaneFromScopeCmd, `mergeFromScope` on MergeLanesMain;
//! removed from the public Bit repo in #9658): merge a remote lane into main or into another lane, or main into a
//! lane, from a bare scope - what Bit Cloud's change requests run in a capsule ("merge" and "update from main").
//!
//! Legacy's flow, step by step (merge-lanes.main.runtime: mergeFromScope → mergeLane; merging: getMergeStatus,
//! mergeSnaps, applyVersion):
//! - the target lane and the source lane are fetched with their components, main's heads of the merged components
//!   too; the source lane (not main) must be up to date with the target (`unable to merge, the following components
//!   are not up-to-date`);
//! - each component's status: already merged, removed, the target behind (taken as the source's head), or diverged
//!   (3-way merged: conflicts are reported, the merge isn't snapped);
//! - `--pattern` keeps some (their lane dependencies come along with `--include-deps`, else the merge is refused);
//! - into main the source's snaps are squashed into one (unless `--no-squash`): the head's parents become the snap
//!   it shares with main, the original ones kept in `squashed`;
//! - the heads move: main's Component heads (marked local), or the target lane's components (a lane's hidden
//!   updateDependent stays hidden; merging main only updates components the lane has), with a LaneHistory entry
//!   `merge from "<source>"`;
//! - `--push` exports the merged components (the target lane with them), as pushToScopes with `exportOrigin:
//!   lane-merge`.
//!
//! Diverged components without conflicts need a merge snap made from the scope (legacy's snapFromScope, which loads
//! the components' aspects): bitx doesn't make that one yet, and refuses such a merge before changing anything.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::heads::{Lane, LaneId, VersionGraph};
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::program::BIT;
use crate::remote::Remote;
use crate::repo::{Repository, Transaction};

const DEFAULT_LANE: &str = "main";
/// legacy compIsAlreadyMergedMsg
pub const ALREADY_MERGED: &str = "component is already merged";
/// legacy compHasBeenRemovedMsg
const REMOVED: &str = "component has been removed";
const EXCLUDED_BY_PATTERN: &str = "excluded by pattern";

#[derive(Debug, Default, Clone)]
pub struct MergeFromScopeOptions {
    /// `main`, `scope/name`, or a lane the scope tracks by its name
    pub from: String,
    /// `main` (the default) or `scope/name`
    pub to: Option<String>,
    pub pattern: Option<String>,
    pub push: bool,
    pub keep_readme: bool,
    pub no_squash: bool,
    pub include_deps: bool,
    /// legacy's `snapMessage` (`--title` / `--title-base64`, decoded): replaces the squashed head's message, followed
    /// by the squashed snaps' messages. Legacy's `--json` handler doesn't pass it.
    pub snap_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConflictPerId {
    pub id: String,
    pub files: Vec<String>,
    pub config: bool,
}

/// legacy PushToScopesResult
#[derive(Debug, Clone, Default)]
pub struct PushResult {
    /// the versions the remotes got, `scope/name@version`
    pub new_ids_on_remote: Vec<String>,
    /// the components exported, without a version, sorted
    pub exported: Vec<String>,
    pub updated_locally: Vec<String>,
    pub ripple_jobs: Vec<String>,
}

/// legacy MergeFromScopeResult
#[derive(Debug, Clone, Default)]
pub struct MergeFromScopeResult {
    pub merged_now: Vec<String>,
    pub merged_previously: Vec<String>,
    pub export: Option<PushResult>,
    /// (id, reason)
    pub unmerged: Vec<(String, String)>,
    pub conflicts: Vec<ConflictPerId>,
    pub snapped_ids: Vec<String>,
    pub auto_snapped_ids: Vec<String>,
}

impl MergeFromScopeResult {
    /// The object legacy's `--json` handler prints (its `data`): the result's keys in legacy's order, `exportedIds`
    /// last (`{...results, ...}` appends the new key), `mergeSnapError` left out when there's none.
    pub fn to_json(&self) -> Value {
        let ids = |v: &[String]| Value::Array(v.iter().map(|s| json!(s)).collect());
        let mut export = Map::new();
        if let Some(e) = &self.export {
            export.insert("newIdsOnRemote".into(), ids(&e.new_ids_on_remote));
            export.insert("exported".into(), ids(&e.exported));
            export.insert("updatedLocally".into(), ids(&e.updated_locally));
            export.insert("rippleJobs".into(), ids(&e.ripple_jobs));
        } else {
            // `{...undefined, exported: [], updatedLocally: undefined, newIdsOnRemote: undefined}`
            export.insert("exported".into(), json!([]));
        }
        let mut o = Map::new();
        o.insert("mergedNow".into(), ids(&self.merged_now));
        o.insert("mergedPreviously".into(), ids(&self.merged_previously));
        o.insert("exportResult".into(), Value::Object(export));
        o.insert("unmerged".into(), Value::Array(self.unmerged.iter().map(|(id, reason)| json!({ "id": id, "reason": reason })).collect()));
        o.insert("conflicts".into(), Value::Array(self.conflicts.iter().map(|c| json!({ "id": c.id, "files": c.files, "config": c.config })).collect()));
        o.insert("snappedIds".into(), ids(&self.snapped_ids));
        o.insert("autoSnappedIds".into(), ids(&self.auto_snapped_ids));
        o.insert("exportedIds".into(), ids(self.export.as_ref().map(|e| e.exported.as_slice()).unwrap_or_default()));
        Value::Object(o)
    }
}

/// legacy's `--json` output when the merge throws
pub fn error_json(message: &str) -> Value {
    json!({ "code": 1, "error": message })
}

/// A component's merge status (legacy ComponentMergeStatus).
#[derive(Debug, Clone)]
enum Status {
    /// legacy's `unchangedMessage` (legitimately: not a failure)
    Unchanged { msg: String, legit: bool },
    /// the target is behind (or doesn't have it): it takes the source's head
    TakeOther {
        /// the snap the two sides share
        common: Option<String>,
        /// the source's snaps the target doesn't have, newest first
        target_only: Vec<String>,
        diverged: bool,
    },
    /// both moved: a 3-way merge
    Diverged { current: String, common: String, target_only: Vec<String> },
}

#[derive(Debug, Clone)]
struct CompStatus {
    id: ComponentId,
    /// the source's head (legacy's `id.version`)
    other_head: String,
    status: Status,
}

impl CompStatus {
    fn id_str(&self) -> String {
        format!("{}@{}", self.id, self.other_head)
    }
    fn unchanged(&self) -> Option<(&str, bool)> {
        match &self.status {
            Status::Unchanged { msg, legit } => Some((msg.as_str(), *legit)),
            _ => None,
        }
    }
}

/// `main` → None; `scope/name`; else a lane the scope tracks or has by that name (legacy parseLaneIdFromString).
fn parse_lane_id(repo: &Repository, s: &str) -> Result<Option<LaneId>> {
    if s.contains('/') {
        return Ok(Some(LaneId::parse(s).ok_or_else(|| anyhow!("invalid lane id \"{s}\""))?));
    }
    if s == DEFAULT_LANE {
        return Ok(None);
    }
    if let Some(sj) = repo.scope_json()? {
        if let Some(t) = sj["lanes"]["tracking"].as_array().and_then(|t| t.iter().find(|t| t["localLane"] == s)) {
            if let (Some(scope), Some(name)) = (t["remoteScope"].as_str(), t["remoteLane"].as_str()) {
                return Ok(Some(LaneId { scope: scope.into(), name: name.into() }));
            }
        }
    }
    let found: Vec<LaneId> = repo.read_index()?.lanes.iter().filter(|l| l.name == s).filter_map(|l| Some(LaneId { scope: l.scope.clone()?, name: l.name.clone() })).collect();
    match found.as_slice() {
        [one] => Ok(Some(one.clone())),
        [] => bail!("lane \"{s}\" was not found locally. Please try with scope name, e.g. my-org.my-scope/{s}"),
        _ => bail!("found more than one lane with the name \"{s}\", please specify the scope in a form of \"<scope>/<name>\""),
    }
}

/// legacy fetchLaneWithItsComponents: the lane and everything its components (and hidden dependents) reference,
/// recorded as a lane import records it (the remote lane's heads in refs/remotes, so the export sends what's ahead).
fn fetch_lane_with_components(repo: &Repository, remote: &Remote, lane: &LaneId) -> Result<()> {
    crate::progress::phase(format!("importing the lane {lane}"), 0);
    let fetched = crate::import::fetch_lane(repo, remote, lane, true, true).map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("not found") || msg.contains("was not found") {
            anyhow!("lane \"{}\" was not found in scope \"{}\"", lane.name, lane.scope)
        } else {
            e
        }
    })?;
    let mut heads = fetched.components.clone();
    heads.extend(fetched.value["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).filter_map(|u| {
        let (id, v) = ComponentId::parse_scoped(u);
        Some((id, v?))
    }));
    crate::import::register_lane(repo, lane, &fetched.hash, &heads)
}

/// A lane's components in the Lane object's order; with `include_update_dependents`, its hidden updateDependents
/// after them (legacy toComponentIdsIncludeUpdateDependents).
fn lane_ids(repo: &Repository, lane: &Lane, include_update_dependents: bool) -> Result<Vec<(ComponentId, String)>> {
    let mut out = crate::lane_merge::lane_components(repo, lane)?;
    if include_update_dependents {
        let v = repo.load_required(&lane.hash)?.json_value()?;
        for u in v["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str()) {
            let (id, ver) = ComponentId::parse_scoped(u);
            if let Some(ver) = ver {
                if !out.iter().any(|(x, _)| *x == id) {
                    out.push((id, ver));
                }
            }
        }
    }
    Ok(out)
}

/// The Version `hash` of `id`, fetched (with its files) from the lane's scope, else the component's, when missing.
fn ensure_version(repo: &Repository, remote: &Remote, id: &ComponentId, hash: &str, lane: Option<&LaneId>) -> Result<Version> {
    if !repo.has(hash) {
        if let Some(l) = lane {
            let _ = crate::import::fetch_objects_into(repo, remote, &l.scope, Some(&l.to_string()), &[hash.to_string()]);
        }
        if !repo.has(hash) {
            let _ = crate::import::fetch_objects_into(repo, remote, &id.scope, None, &[hash.to_string()]);
        }
    }
    let v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("the Version {hash} of {id} was not found"))?;
    let missing: Vec<String> = v.files().into_iter().map(|f| f.hash).filter(|h| !repo.has(h)).collect();
    if !missing.is_empty() {
        if let Some(l) = lane {
            let _ = crate::import::fetch_objects_into(repo, remote, &l.scope, Some(&l.to_string()), &missing);
        }
        let still: Vec<String> = missing.into_iter().filter(|h| !repo.has(h)).collect();
        if !still.is_empty() {
            let _ = crate::import::fetch_objects_into(repo, remote, &id.scope, None, &still);
        }
    }
    Ok(v)
}

fn remove_config(v: &Version) -> Value {
    v.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some("teambit.component/remove")).map(|e| e["config"].clone()).unwrap_or(Value::Null)
}

/// legacy Version.isRemoved
fn is_removed(v: &Version) -> bool {
    remove_config(v)["removed"] == true
}

/// legacy Version.shouldRemoveFromMain
fn remove_on_main(v: &Version) -> bool {
    remove_config(v)["removeOnMain"] == true
}

/// legacy NoCommonSnap
fn no_common_snap(id: &ComponentId) -> String {
    format!(
        "fatal: local and remote of \"{id}\" don't have any snap in common, which means, they're not related.\nIf this component was exported before, it might happen when the objects were missing locally.\nIn this case, the suggested solution is to reset the local tags, run \"{BIT} import\" to fetch all objects and then tag and export.\nAnother case of this error is when locally this component was created for the first time and the remote already has a component with the same name.\nIn this case, you might want to remove the local component and import the remote.\nAnother case of this error is when a lane has a component and the remote of that component has also a component with the same name. to fix this, use \"--resolve-unrelated\" flag for \"{BIT} lane merge\" command"
    )
}

/// legacy getDivergeData between two heads: (common snap, source-only, target-only), or NoCommonSnap.
fn divergence(repo: &Repository, id: &ComponentId, source: Option<&str>, target: &str) -> Result<std::result::Result<(Option<String>, Vec<String>, Vec<String>), String>> {
    let graph = VersionGraph::load(repo, id)?;
    let Some(source) = source else {
        return Ok(Ok((None, vec![], graph.ancestors(target)?)));
    };
    if source == target {
        return Ok(Ok((Some(source.to_string()), vec![], vec![])));
    }
    let Some(common) = graph.common(source, target)? else { return Ok(Err(no_common_snap(id))) };
    let d = crate::heads::diverge(&graph, Some(source), Some(target))?;
    Ok(Ok((Some(common), d.source_only, d.target_only)))
}

/// The flattened dependencies of a Version (legacy loadFlattenedDependencies): `flattenedDependencies`, else the
/// object `flattenedDependenciesRef` points to.
fn flattened_deps(repo: &Repository, v: &Version) -> Result<Vec<(ComponentId, Option<String>)>> {
    let mut vals: Vec<Value> = v.value["flattenedDependencies"].as_array().cloned().unwrap_or_default();
    if let Some(r) = v.value["flattenedDependenciesRef"].as_str() {
        if let Some(o) = repo.load(r)? {
            vals = serde_json::from_slice(&o.body)?;
        }
    }
    Ok(vals
        .iter()
        .filter_map(|d| match d.as_str() {
            Some(s) => {
                let (id, ver) = ComponentId::parse_scoped(s);
                Some((id, ver))
            }
            None => Some((ComponentId::new(d["scope"].as_str()?, d["name"].as_str()?), d["version"].as_str().map(String::from))),
        })
        .collect())
}

/// legacy filterIdsFromPoolIdsByPattern: comma-separated patterns (a version ignored, `!` excludes) matched against
/// `scope/name` (multimatch: each pattern's matches in the pool's order, then the next pattern's).
fn filter_by_pattern(pattern: &str, ids: &[ComponentId]) -> Result<Vec<ComponentId>> {
    let mut patterns: Vec<String> = pattern.split(',').map(|p| p.trim().to_string()).collect();
    if patterns.iter().all(|p| p.starts_with('!')) {
        patterns.insert(0, "**".into());
    }
    let matcher = |p: &str| -> Option<globset::GlobMatcher> { globset::GlobBuilder::new(p).literal_separator(true).build().ok().map(|g| g.compile_matcher()) };
    let mut out: Vec<ComponentId> = Vec::new();
    for p in &patterns {
        let p = p.split('@').next().unwrap_or_default();
        let (negated, p) = match p.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, p),
        };
        let Some(m) = matcher(p) else { continue };
        if negated {
            out.retain(|id| !m.is_match(id.to_string()));
        } else {
            for id in ids.iter().filter(|id| m.is_match(id.to_string())) {
                if !out.contains(id) {
                    out.push(id.clone());
                }
            }
        }
    }
    if out.is_empty() {
        bail!("unable to find any component matching the \"{pattern}\" pattern");
    }
    Ok(out)
}

/// legacy isIdOnLane: whether `version` of `id` was made on the lane (`lane_head`: the lane's head of it, from its
/// components) rather than on main.
fn is_id_on_lane(repo: &Repository, id: &ComponentId, version: Option<&str>, lane_head: Option<&String>) -> Result<bool> {
    let Some(main_head) = ModelComponent::load(repo, id)?.and_then(|m| m.head()) else { return Ok(true) };
    let Some(version) = version else { return Ok(false) };
    if main_head == version || !crate::hash::is_hash(version) {
        return Ok(false);
    }
    let Some(lane_head) = lane_head else { return Ok(false) };
    crate::lane_merge::is_id_on_lane(repo, id, version, lane_head)
}

/// The merge from the bare scope at `scope_dir`.
pub fn merge_from_scope(scope_dir: &Path, remote: &Remote, opts: &MergeFromScopeOptions) -> Result<MergeFromScopeResult> {
    crate::from_scope::require_bare_scope(scope_dir, "unable to run this command from a workspace, please create a new bare-scope and run it from there")?;
    let repo = Repository::open(scope_dir)?;
    let scope_name = crate::from_scope::scope_name(&repo);
    let from_id = parse_lane_id(&repo, &opts.from)?;
    let to_str = opts.to.as_deref().unwrap_or(DEFAULT_LANE);
    let to_id = if to_str == DEFAULT_LANE { None } else { Some(LaneId::parse(to_str).ok_or_else(|| anyhow!("invalid lane id \"{to_str}\", expect \"/\" to separate scope and name"))?) };
    let lane_str = |l: &Option<LaneId>| l.as_ref().map(|l| l.to_string()).unwrap_or_else(|| format!("{scope_name}/{DEFAULT_LANE}"));
    let from_str = lane_str(&from_id);
    // legacy validateMergeFlags
    if from_id == to_id {
        bail!("unable to merge lane \"{from_str}\", you're already at this lane. to get updates, simply run \"{BIT} checkout head\"");
    }
    let to_main = to_id.is_none();
    let include_update_dependents = to_main;
    let should_squash = to_main && !opts.no_squash;

    // 1. legacy resolveMergeContext (fetchCurrent, excludeNonLaneComps)
    if let Some(t) = &to_id {
        fetch_lane_with_components(&repo, remote, t)?;
    }
    let current_lane = match &to_id {
        Some(t) => Some(Lane::load(&repo, t)?.ok_or_else(|| anyhow!("lane \"{}\" was not found in scope \"{}\"", t.name, t.scope))?),
        None => None,
    };
    let other_lane = match &from_id {
        None => {
            let lane = current_lane.as_ref().expect("merging main goes into a lane");
            let ids: Vec<ComponentId> = lane_ids(&repo, lane, false)?.into_iter().map(|(id, _)| id).collect();
            crate::progress::phase(format!("fetching main's heads of {} components", ids.len()), 0);
            crate::import::fetch_main_heads(&repo, remote, &ids)?;
            None
        }
        Some(f) => {
            fetch_lane_with_components(&repo, remote, f)?;
            let lane = Lane::load(&repo, f)?.ok_or_else(|| anyhow!("lane \"{}\" was not found in scope \"{}\"", f.name, f.scope))?;
            if to_main {
                let ids: Vec<ComponentId> = lane_ids(&repo, &lane, include_update_dependents)?.into_iter().map(|(id, _)| id).collect();
                crate::progress::phase(format!("fetching main's heads of {} components", ids.len()), 0);
                crate::import::fetch_main_heads(&repo, remote, &ids)?;
            }
            Some(lane)
        }
    };
    let ids_to_merge: Vec<(ComponentId, String)> = match &other_lane {
        None => {
            let lane = current_lane.as_ref().expect("a lane");
            let mut out = Vec::new();
            for (id, _) in lane_ids(&repo, lane, false)? {
                let model = ModelComponent::load(&repo, &id)?.ok_or_else(|| anyhow!("component \"{id}\" was not found"))?;
                // (probably never merged to main)
                if let Some(h) = model.head() {
                    out.push((id, h));
                }
            }
            out
        }
        Some(l) => lane_ids(&repo, l, include_update_dependents)?,
    };
    // the heads compared, and what comparing them needs, fetched in bulk
    let current_head_of = |id: &ComponentId| -> Option<String> {
        match &current_lane {
            Some(l) => l.head_of(id).cloned(),
            None => ModelComponent::load(&repo, id).ok().flatten().and_then(|m| m.head()),
        }
    };
    let pairs: Vec<(ComponentId, String, String)> = ids_to_merge.iter().filter_map(|(id, h)| Some((id.clone(), current_head_of(id)?, h.clone()))).collect();
    crate::lane_merge::prefetch_for_compare(&repo, remote, &pairs, to_id.as_ref(), from_id.as_ref());

    // 2. legacy throwIfNotUpToDate: a lane merged must have every snap of the target (lanes.diffStatus' upToDate)
    if let Some(other) = &other_lane {
        let mut not_up_to_date: Vec<String> = Vec::new();
        for (id, source_head) in crate::lane_merge::lane_components(&repo, other)? {
            let source = ensure_version(&repo, remote, &id, &source_head, from_id.as_ref())?;
            if is_removed(&source) {
                continue;
            }
            let target_head = match &current_lane {
                Some(l) => l.components.get(&id).cloned(),
                None => ModelComponent::load(&repo, &id)?.and_then(|m| m.head()),
            };
            let Some(target_head) = target_head else { continue };
            let target = ensure_version(&repo, remote, &id, &target_head, to_id.as_ref())?;
            if is_removed(&target) {
                continue;
            }
            // (no snap in common: legacy's SnapsDistance with the error isn't target-ahead)
            if let Ok((_, _, target_only)) = divergence(&repo, &id, Some(&source_head), &target_head)? {
                if !target_only.is_empty() {
                    not_up_to_date.push(id.to_string());
                }
            }
        }
        if !not_up_to_date.is_empty() {
            bail!("unable to merge, the following components are not up-to-date:\n{}", not_up_to_date.join("\n"));
        }
    }

    // 3. legacy getMergeStatus: per component, in order; the diverged ones first
    crate::progress::phase(format!("comparing {} components with {from_str}", ids_to_merge.len()), ids_to_merge.len());
    let mut need_merge: Vec<CompStatus> = Vec::new();
    let mut not_need_merge: Vec<CompStatus> = Vec::new();
    for (id, other_head) in &ids_to_merge {
        crate::progress::tick();
        let st = |status: Status| CompStatus { id: id.clone(), other_head: other_head.clone(), status };
        let unchanged = |msg: String, legit: bool| st(Status::Unchanged { msg, legit });
        let Some(model) = ModelComponent::load(&repo, id)? else {
            not_need_merge.push(unchanged(format!("component {id}@{other_head} is on the lane/main but its objects were not found, please re-import the lane"), false));
            continue;
        };
        let other = ensure_version(&repo, remote, id, other_head, from_id.as_ref())?;
        let id_on_current = current_lane.as_ref().and_then(|l| l.head_of(id).cloned());
        if is_removed(&other) {
            let should_merge = id_on_current.is_some() || (remove_on_main(&other) && model.head().is_some());
            if !should_merge {
                not_need_merge.push(unchanged(REMOVED.into(), true));
                continue;
            }
        }
        let current_id = match &current_lane {
            Some(_) => id_on_current.clone(),
            None => model.head(),
        };
        let Some(current) = current_id else {
            // not on the target: compared with main's head (legacy getDivergeData without a source head)
            let (common, target_only, diverged) = match divergence(&repo, id, model.head().as_deref(), other_head)? {
                Ok((c, s, t)) => {
                    let diverged = !s.is_empty() && !t.is_empty();
                    (c, t, diverged)
                }
                Err(_) => (None, vec![], false),
            };
            not_need_merge.push(st(Status::TakeOther { common, target_only, diverged }));
            continue;
        };
        let current_v = ensure_version(&repo, remote, id, &current, to_id.as_ref())?;
        if is_removed(&current_v) {
            // legacy: removed on the target - it stays removed unless the source (a lane) is ahead, i.e. recovered it;
            // main: unless it was removed with --update-main
            let target_not_ahead = matches!(divergence(&repo, id, model.head().as_deref(), other_head)?, Ok((_, _, ref t)) if t.is_empty());
            let ignore = if other_lane.is_some() { target_not_ahead } else { !remove_on_main(&current_v) };
            if ignore {
                not_need_merge.push(unchanged(REMOVED.into(), true));
                continue;
            }
        }
        match divergence(&repo, id, Some(&current), other_head)? {
            Err(e) => not_need_merge.push(unchanged(format!("unable to traverse history. error: {e}"), false)),
            Ok((common, source_only, target_only)) => {
                let (source_ahead, target_ahead) = (!source_only.is_empty(), !target_only.is_empty());
                if source_ahead && target_ahead {
                    let common = common.expect("diverged with a common snap");
                    need_merge.push(st(Status::Diverged { current, common, target_only }));
                } else if source_ahead || !target_ahead {
                    not_need_merge.push(unchanged(ALREADY_MERGED.into(), true));
                } else {
                    not_need_merge.push(st(Status::TakeOther { common, target_only, diverged: false }));
                }
            }
        }
    }
    let mut statuses: Vec<CompStatus> = need_merge;
    statuses.extend(not_need_merge);

    // 4. --pattern (legacy filterComponentsStatus)
    if let Some(pattern) = &opts.pattern {
        let pool: Vec<ComponentId> = ids_to_merge.iter().map(|(id, _)| id.clone()).collect();
        let picked = filter_by_pattern(pattern, &pool)?;
        statuses = filter_components_status(&repo, remote, &statuses, &picked, &pool, opts.include_deps, other_lane.as_ref(), from_id.as_ref(), should_squash)?;
        for (id, h) in &ids_to_merge {
            if !statuses.iter().any(|c| c.id == *id) {
                statuses.push(CompStatus { id: id.clone(), other_head: h.clone(), status: Status::Unchanged { msg: EXCLUDED_BY_PATTERN.into(), legit: true } });
            }
        }
    }
    // legacy throwForFailures
    let failures: Vec<String> = statuses.iter().filter_map(|c| c.unchanged().filter(|(_, legit)| !legit).map(|(msg, _)| format!("{} - {msg}", c.id_str()))).collect();
    if !failures.is_empty() {
        bail!("unable to proceed due to the following failures:\n{}", failures.join("\n"));
    }
    let succeeded: Vec<&CompStatus> = statuses.iter().filter(|c| c.unchanged().is_none()).collect();

    // 5. the diverged: 3-way merged (files and config, as legacy's threeWayMerge and ComponentConfigMerger)
    let current_name = to_id.as_ref().map(|l| l.to_string()).unwrap_or_else(|| DEFAULT_LANE.to_string());
    let other_name = from_id.as_ref().map(|l| l.to_string()).unwrap_or_else(|| DEFAULT_LANE.to_string());
    let mut conflicts_of: BTreeMap<ComponentId, (Vec<String>, bool)> = BTreeMap::new();
    {
        let workspace_ids: BTreeMap<String, String> = current_lane.as_ref().map(|l| crate::lane_merge::lane_components(&repo, l)).transpose()?.unwrap_or_default().into_iter().map(|(id, h)| (id.to_string(), format!("{id}@{h}"))).collect();
        let other_lane_ids: HashSet<String> = other_lane.as_ref().map(|l| crate::lane_merge::lane_components(&repo, l)).transpose()?.unwrap_or_default().into_iter().map(|(id, h)| format!("{id}@{h}")).collect();
        let ctx = crate::merge::MergeContext { workspace_ids, other_lane_ids };
        for c in &succeeded {
            let Status::Diverged { current, common, .. } = &c.status else { continue };
            let load = |h: &str, lane: Option<&LaneId>| ensure_version(&repo, remote, &c.id, h, lane);
            let (base, cur, oth) = (load(common, to_id.as_ref().or(from_id.as_ref()))?, load(current, to_id.as_ref())?, load(&c.other_head, from_id.as_ref())?);
            let current_label = format!("{current} ({})", if current_name == other_name { "current" } else { &current_name });
            let other_label = format!("{} ({})", c.other_head, if other_name == current_name { "incoming" } else { &other_name });
            let lane_key = from_id.as_ref().map(|l| (l.scope.clone(), l.name.clone())).unwrap_or_else(|| (c.id.scope.clone(), DEFAULT_LANE.into()));
            let plan = crate::merge::plan_merge(&repo, &c.id, "", &(current_label, other_label), &c.other_head, lane_key, &base, &cur, &oth, Some(crate::merge::Strategy::Manual), &ctx)?;
            conflicts_of.insert(c.id.clone(), (plan.conflicts.clone(), plan.config.has_conflicts()));
        }
    }
    let left_conflicts = conflicts_of.values().any(|(files, config)| !files.is_empty() || *config);
    let clean_diverged: Vec<String> = succeeded.iter().filter(|c| matches!(c.status, Status::Diverged { .. })).map(|c| c.id.to_string()).collect();
    if !left_conflicts && !clean_diverged.is_empty() {
        bail!(
            "unable to merge {other_name} into {current_name}: the following components diverged and need a merge snap, which {BIT} _merge-lane doesn't make from a bare scope yet (merge them in a workspace with \"{BIT} lane merge\"):\n{}",
            clean_diverged.join("\n")
        );
    }

    // 6. squash into main (legacy squashSnaps / squashOneComp)
    let mut txn = Transaction::new();
    let who = crate::lane::Identity::load(scope_dir);
    let date = crate::lane::now_ms();
    if should_squash {
        let other = from_id.as_ref().expect("squashing merges a lane");
        let other_lane_json = json!({ "scope": other.scope, "name": other.name });
        for c in &succeeded {
            // (diverged ones aren't squashed here: their merge snap would be)
            let Status::TakeOther { common, target_only, diverged: false } = &c.status else { continue };
            if target_only.is_empty() {
                continue;
            }
            let replace = match &opts.snap_message {
                Some(title) => {
                    let missing: Vec<String> = target_only.iter().filter(|h| !repo.has(h)).cloned().collect();
                    if !missing.is_empty() {
                        let _ = crate::import::fetch_objects_into(&repo, remote, &other.scope, Some(&other.to_string()), &missing);
                    }
                    let messages: Vec<String> = target_only.iter().filter_map(|h| Version::load(&repo, h).ok().flatten()).map(|v| v.message().to_string()).filter(|m| !m.is_empty()).map(|m| format!("[*] {m}")).collect();
                    Some(format!("{title}\n{}", messages.join("\n")))
                }
                None => None,
            };
            if let Some(obj) = crate::lane_merge::squash_version(&repo, &c.id, &c.other_head, common.as_deref(), target_only.len(), !to_main, &other_lane_json, &who, &date, replace.as_deref())? {
                let (vh_hash, mut vh) = crate::export::load_version_history(&repo, &c.id)?;
                crate::export::add_to_version_history(&mut vh, &c.other_head, &obj.json_value()?)?;
                txn.replace_object(RawObject::json(ObjectType::VersionHistory, vh_hash, &vh)?);
                txn.replace_object(obj);
            }
        }
    }
    // 7. the source lane's head artifacts (legacy importHeadArtifactsFromLane, they go to the components' scopes)
    if let (Some(other), Some(_)) = (&from_id, &other_lane) {
        import_head_artifacts(&repo, remote, other, &statuses)?;
    }

    // 8. legacy applyVersion: the heads move
    let mut result = MergeFromScopeResult::default();
    let mut lane_value = current_lane.as_ref().map(|l| repo.load_required(&l.hash).and_then(|o| o.json_value())).transpose()?;
    let display = |id: &ComponentId, hash: &str| -> String {
        let tag = ModelComponent::load(&repo, id).ok().flatten().and_then(|m| m.tag_of(hash));
        format!("{id}@{}", tag.unwrap_or_else(|| hash.to_string()))
    };
    for c in &succeeded {
        match &c.status {
            Status::Diverged { current, .. } => {
                // left during a merge (legacy's unmerged entry), not moved
                let (files, config) = conflicts_of.get(&c.id).cloned().unwrap_or_default();
                if !files.is_empty() || config {
                    result.conflicts.push(ConflictPerId { id: display(&c.id, current), files, config });
                } else {
                    result.merged_now.push(display(&c.id, current));
                }
            }
            Status::TakeOther { .. } => {
                match lane_value.as_mut() {
                    Some(lv) => add_to_lane(lv, &c.id, &c.other_head, from_id.is_none()),
                    None => {
                        let m = ModelComponent::load(&repo, &c.id)?.ok_or_else(|| anyhow!("component \"{}\" was not found", c.id))?;
                        let mut v = m.value.clone();
                        // legacy setHead + markVersionAsLocal (key order: ..., state, head)
                        let o = v.as_object_mut().expect("a component");
                        o.shift_remove("head");
                        let state = o.entry("state").or_insert_with(|| json!({}));
                        let versions = state.as_object_mut().expect("state").entry("versions").or_insert_with(|| json!({}));
                        if let Some(vs) = versions.as_object_mut() {
                            vs.insert(c.other_head.clone(), json!({ "local": true }));
                        }
                        o.insert("head".into(), c.other_head.clone().into());
                        txn.replace_object(RawObject::json(ObjectType::Component, m.hash.clone(), &v)?);
                    }
                }
                result.merged_now.push(display(&c.id, &c.other_head));
            }
            Status::Unchanged { .. } => {}
        }
    }
    // the target lane records the merge (legacy mergeSnaps: `merge from "<source>"`), moved or not
    if let (Some(lane), Some(lv)) = (&current_lane, &lane_value) {
        txn.replace_object(crate::lane::history_with_entry(&repo, lane, lv, &who, &format!("merge from \"{from_str}\""))?);
        txn.replace_object(RawObject::json(ObjectType::Lane, lane.hash.clone(), lv)?);
    }
    txn.commit(&repo)?;
    for c in &statuses {
        if let Some((msg, _)) = c.unchanged() {
            if msg == ALREADY_MERGED {
                result.merged_previously.push(c.id_str());
            }
            result.unmerged.push((c.id_str(), msg.to_string()));
        }
    }

    // 9. the lane readme: legacy removes it from a workspace, which a bare scope doesn't have
    if let Some(other) = &other_lane {
        let lv = repo.load_required(&other.hash)?.json_value()?;
        if !opts.keep_readme && lv["readmeComponent"].is_object() {
            bail!("This command can only be run inside a bit workspace. Please check that you are inside a bit workspace and then re-run (to initialize a new workspace please use {BIT} init)");
        }
    }
    // 10. snaps the merged heads reference that a squash (or the lane) kept on the lane scope only
    if let Some(other) = &from_id {
        import_missing_referenced_deps(&repo, remote, other, &result.merged_now)?;
    }

    // 11. --push (not with conflicts left)
    if opts.push && result.conflicts.is_empty() {
        let only: BTreeSet<ComponentId> = result.merged_now.iter().map(|s| ComponentId::parse_scoped(s).0).collect();
        result.export = Some(push(scope_dir, remote, to_id.as_ref(), only)?);
    }
    Ok(result)
}

/// legacy filterComponentsStatus: the statuses of the picked components (in the pattern's order), and - merging a
/// lane - their versions to merge checked for dependencies the lane changed that the pattern leaves out: added with
/// `include_deps`, else the merge is refused (MissingCompsToMerge).
#[allow(clippy::too_many_arguments)]
fn filter_components_status(
    repo: &Repository,
    remote: &Remote,
    statuses: &[CompStatus],
    picked: &[ComponentId],
    pool: &[ComponentId],
    include_deps: bool,
    other_lane: Option<&Lane>,
    other_id: Option<&LaneId>,
    should_squash: bool,
) -> Result<Vec<CompStatus>> {
    let not_picked: Vec<&ComponentId> = pool.iter().filter(|id| !picked.contains(id)).collect();
    let mut filtered: Vec<CompStatus> = Vec::new();
    let mut deps_to_add: Vec<ComponentId> = Vec::new();
    // dependency → its dependents, in the order found
    let mut missing_from_head: Vec<(String, Vec<String>)> = Vec::new();
    let mut missing_from_history: Vec<String> = Vec::new();
    let mut to_check: Vec<(ComponentId, Vec<String>)> = Vec::new();
    for id in picked {
        let st = statuses.iter().find(|c| c.id == *id).ok_or_else(|| anyhow!("filterComponentsStatus: unable to find {id} in component-status"))?;
        filtered.push(st.clone());
        let Some(lane) = other_lane else { continue };
        let target_only = match &st.status {
            Status::Unchanged { .. } => continue,
            Status::TakeOther { target_only, .. } | Status::Diverged { target_only, .. } => target_only.clone(),
        };
        if target_only.is_empty() {
            continue;
        }
        let versions = if should_squash { vec![lane.head_of(id).cloned().ok_or_else(|| anyhow!("filterComponentsStatus: unable to find head for {id}"))?] } else { target_only };
        to_check.push((id.clone(), versions));
    }
    let Some(lane) = other_lane else { return Ok(filtered) };
    for (id, versions) in &to_check {
        for version in versions {
            let v = ensure_version(repo, remote, id, version, other_id)?;
            let deps = flattened_deps(repo, &v)?;
            let outside: Vec<&(ComponentId, Option<String>)> = deps.iter().filter(|(d, _)| not_picked.contains(&d)).collect();
            let mut on_lane: Vec<ComponentId> = Vec::new();
            for (dep, ver) in outside {
                if is_id_on_lane(repo, dep, ver.as_deref(), lane.components.get(dep))? {
                    on_lane.push(dep.clone());
                }
            }
            if on_lane.is_empty() {
                continue;
            }
            if include_deps {
                deps_to_add.extend(on_lane);
            } else if lane.head_of(id) == Some(version) {
                for dep in on_lane {
                    let dep = dep.to_string();
                    match missing_from_head.iter_mut().find(|(d, _)| *d == dep) {
                        Some((_, of)) => of.push(id.to_string()),
                        None => missing_from_head.push((dep, vec![id.to_string()])),
                    }
                }
            } else {
                missing_from_history.extend(on_lane.iter().map(|d| d.to_string()));
            }
        }
    }
    if !missing_from_head.is_empty() || !missing_from_history.is_empty() {
        let mut uniq: Vec<String> = Vec::new();
        for d in missing_from_history {
            if !uniq.contains(&d) {
                uniq.push(d);
            }
        }
        let head = if missing_from_head.is_empty() {
            String::new()
        } else {
            format!(
                "The following are missing dependencies from the head version:\n{}",
                missing_from_head.iter().map(|(d, of)| format!("{d} => (dependency of: {})", of.join(", "))).collect::<Vec<_>>().join("\n")
            )
        };
        let history = if uniq.is_empty() { String::new() } else { format!("\nThe following are dependencies from previous versions, which you can avoid merging by using --squash flag:\n{}", uniq.join("\n")) };
        bail!("Failed to merge the lane partially as some components have dependencies which were not included.\nconsider adding \"--include-deps\" flag to include them.\n\n{head}\n{history}");
    }
    let mut added: Vec<ComponentId> = Vec::new();
    for dep in deps_to_add {
        if added.contains(&dep) {
            continue;
        }
        let st = statuses.iter().find(|c| c.id == dep).ok_or_else(|| anyhow!("filterComponentsStatus: unable to find {dep} in component-status"))?;
        filtered.push(st.clone());
        added.push(dep);
    }
    Ok(filtered)
}

/// legacy addToCurrentLane: the lane's entry of `id` gets `head` - a hidden updateDependent stays hidden; merging main,
/// a component the lane doesn't have isn't added.
fn add_to_lane(lv: &mut Value, id: &ComponentId, head: &str, from_main: bool) {
    let same = |c: &Value| c["id"]["scope"] == id.scope.as_str() && c["id"]["name"] == id.name.as_str();
    let entry = format!("{id}@");
    let on_lane = lv["components"].as_array().is_some_and(|cs| cs.iter().any(same));
    let hidden = lv["updateDependents"].as_array().is_some_and(|u| u.iter().any(|x| x.as_str().is_some_and(|s| s.starts_with(&entry))));
    if from_main && !on_lane && !hidden {
        return;
    }
    if hidden && !on_lane {
        for u in lv["updateDependents"].as_array_mut().into_iter().flatten() {
            if u.as_str().is_some_and(|s| s.starts_with(&entry)) {
                *u = json!(format!("{id}@{head}"));
            }
        }
        return;
    }
    if !lv["components"].is_array() {
        lv["components"] = json!([]);
    }
    let comps = lv["components"].as_array_mut().expect("components");
    match comps.iter_mut().find(|c| same(c)) {
        Some(c) => c["head"] = json!(head),
        None => comps.push(json!({ "id": { "scope": id.scope, "name": id.name }, "head": head })),
    }
}

/// legacy importHeadArtifactsFromLane (throwIfMissing): the artifacts of the source lane's heads, from the lane's
/// scope, else the components' own.
fn import_head_artifacts(repo: &Repository, remote: &Remote, lane: &LaneId, statuses: &[CompStatus]) -> Result<()> {
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for c in statuses {
        let Some(v) = Version::load(repo, &c.other_head)? else { continue };
        for e in v.value["extensions"].as_array().into_iter().flatten() {
            for a in e["data"]["artifacts"].as_array().into_iter().flatten() {
                for f in a["files"].as_array().into_iter().flatten() {
                    if let Some(h) = f["file"].as_str().filter(|h| !repo.has(h)) {
                        missing.entry(c.id.scope.clone()).or_default().push(h.to_string());
                    }
                }
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let all: Vec<String> = missing.values().flatten().cloned().collect();
    let _ = crate::import::fetch_objects_into(repo, remote, &lane.scope, Some(&lane.to_string()), &all);
    for (scope, hashes) in &missing {
        let left: Vec<String> = hashes.iter().filter(|h| !repo.has(h)).cloned().collect();
        if !left.is_empty() {
            let _ = crate::import::fetch_objects_into(repo, remote, scope, None, &left);
        }
    }
    let left: Vec<&String> = all.iter().filter(|h| !repo.has(h)).collect();
    if !left.is_empty() {
        bail!("failed fetching artifacts for lane {lane}, the following objects are missing: {}", left.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

/// legacy importMissingReferencedDeps: same-scope snaps the merged components' main heads reference (flattened) that
/// the scope doesn't have - kept on the lane scope after a squash - fetched from the lane's scope with what they
/// reference, so the export can send them.
fn import_missing_referenced_deps(repo: &Repository, remote: &Remote, lane: &LaneId, merged: &[String]) -> Result<()> {
    let mut checked: HashSet<String> = HashSet::new();
    let mut candidates: Vec<String> = Vec::new();
    for s in merged {
        let id = ComponentId::parse_scoped(s).0;
        let Some(head) = ModelComponent::load(repo, &id)?.and_then(|m| m.head()) else { continue };
        let Some(v) = Version::load(repo, &head)? else { continue };
        for (dep, ver) in flattened_deps(repo, &v)? {
            let Some(ver) = ver.filter(|v| crate::hash::is_hash(v)) else { continue };
            if dep.scope != id.scope || !checked.insert(ver.clone()) {
                continue;
            }
            candidates.push(ver);
        }
    }
    let missing: Vec<String> = candidates.into_iter().filter(|h| !repo.has(h)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let lane_str = lane.to_string();
    let _ = crate::import::fetch_objects_into(repo, remote, &lane.scope, Some(&lane_str), &missing);
    let mut sub: Vec<String> = Vec::new();
    for h in &missing {
        let Some(o) = repo.load(h)? else { continue };
        let v = o.json_value()?;
        let mut refs: Vec<String> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect();
        refs.extend(["flattenedEdgesRef", "dependenciesGraphRef", "flattenedDependenciesRef"].iter().filter_map(|k| v[*k].as_str().map(String::from)));
        for r in refs {
            if checked.insert(r.clone()) && !repo.has(&r) {
                sub.push(r);
            }
        }
    }
    if !sub.is_empty() {
        let _ = crate::import::fetch_objects_into(repo, remote, &lane.scope, Some(&lane_str), &sub);
    }
    Ok(())
}

/// legacy pushToScopes from the bare scope (`exportOrigin: lane-merge`): the merged components to their scopes, or
/// the target lane with them to the lane's scope.
fn push(scope_dir: &Path, remote: &Remote, lane: Option<&LaneId>, only: BTreeSet<ComponentId>) -> Result<PushResult> {
    let tmp = crate::from_scope::TempWs::new(scope_dir, "export")?;
    if let Some(l) = lane {
        let bitmap = json!({ "_bit_lane": { "id": { "name": l.name, "scope": l.scope }, "exported": true }, "$schema-version": "17.0.0" });
        std::fs::write(tmp.ws.root.join(".bitmap"), format!("/* THIS IS A BIT-AUTO-GENERATED FILE. DO NOT EDIT. */\n\n{}\n", serde_json::to_string_pretty(&bitmap)?))?;
    }
    let opts = crate::export::ExportOptions { origin: Some("lane-merge"), only: Some(only), ..Default::default() };
    let report = crate::export::export_with(&tmp.ws, remote, &opts)?;
    let mut out = PushResult { ripple_jobs: report.ripple_jobs.clone(), ..Default::default() };
    let mut exported: BTreeSet<String> = BTreeSet::new();
    for comps in report.by_scope.values() {
        for c in comps {
            exported.insert(c.id.to_string());
            out.new_ids_on_remote.extend(c.version_names.iter().map(|v| format!("{}@{v}", c.id)));
        }
    }
    out.exported = exported.into_iter().collect();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape_without_push() {
        let r = MergeFromScopeResult { merged_now: vec!["s/a@1".into()], unmerged: vec![("s/b@x".into(), ALREADY_MERGED.into())], merged_previously: vec!["s/b@x".into()], ..Default::default() };
        let v = r.to_json();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["mergedNow", "mergedPreviously", "exportResult", "unmerged", "conflicts", "snappedIds", "autoSnappedIds", "exportedIds"]);
        assert_eq!(v["exportResult"], json!({ "exported": [] }));
        assert_eq!(v["unmerged"], json!([{ "id": "s/b@x", "reason": "component is already merged" }]));
    }

    #[test]
    fn json_shape_with_push() {
        let r = MergeFromScopeResult { export: Some(PushResult { new_ids_on_remote: vec!["s/a@h".into()], exported: vec!["s/a".into()], ..Default::default() }), ..Default::default() };
        let v = r.to_json();
        let keys: Vec<&String> = v["exportResult"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["newIdsOnRemote", "exported", "updatedLocally", "rippleJobs"]);
        assert_eq!(v["exportedIds"], json!(["s/a"]));
    }

    #[test]
    fn patterns_follow_multimatch() {
        let ids = vec![ComponentId::new("s", "a"), ComponentId::new("s", "ui/b"), ComponentId::new("t", "c")];
        let names = |v: Vec<ComponentId>| v.into_iter().map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(names(filter_by_pattern("t/c, s/a@abc", &ids).unwrap()), ["t/c", "s/a"]);
        assert_eq!(names(filter_by_pattern("s/**", &ids).unwrap()), ["s/a", "s/ui/b"]);
        assert_eq!(names(filter_by_pattern("!s/a", &ids).unwrap()), ["s/ui/b", "t/c"]);
        assert!(filter_by_pattern("x/y", &ids).unwrap_err().to_string().contains("unable to find any component matching the \"x/y\" pattern"));
    }
}
