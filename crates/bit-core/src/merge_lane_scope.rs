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
//! Diverged components without conflicts get a merge snap made from the scope (legacy's snapFromScope with the merged
//! config, files and dependencies), and the lane's components depending on them are snapped along. Aspects whose data
//! both sides changed - legacy loads the aspects to calculate it again - make the merge refused before anything
//! changes.
//!
//! bitx's `--allow-deps-only-behind` (into main): a component main moved past whose net change since the snap it
//! shares with the lane is dependency versions only isn't "not up-to-date": it gets a merge snap on main (see
//! [`behind_reasons`] and `deps_only_merged_value`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::heads::{Lane, LaneId, VersionGraph};
use crate::models::{ext_id, flattened_deps, ComponentId, ModelComponent, Version};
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
    /// build the merge snaps (legacy `--build`; its `--json` handler doesn't pass it)
    pub build: bool,
    /// (tests) with `build`: what bitx builds natively, the rest recorded as failed rather than failing the snaps
    pub partial: bool,
    /// (bitx only, into main) a component main moved past the lane is merged when main's net change since their
    /// common snap is dependency versions only: a merge snap of the lane's files and config with main's newer
    /// dependency versions, parents main's head and the lane's. Anything else main changed still refuses the merge.
    pub allow_deps_only_behind: bool,
}

/// `_merge-lane --allow-deps-only-behind`, as an environment variable (`1` / `true`): a capsule can set it whatever
/// binary its image runs, as Bit's CLI ignores it and refuses an option it doesn't know.
pub const ALLOW_DEPS_ONLY_BEHIND_ENV: &str = "BITX_MERGE_ALLOW_DEPS_ONLY_BEHIND";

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
    /// the merge snaps failed (legacy's mergeSnapError: the merge itself stays, nothing is exported)
    pub merge_snap_error: Option<String>,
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
        if let Some(e) = &self.merge_snap_error {
            o.insert("mergeSnapError".into(), json!({ "message": e, "stack": format!("Error: {e}") }));
        }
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

/// legacy filterIdsFromPoolIdsByPattern (`crate::pattern`, without a workspace): comma-separated patterns (a version
/// ignored, `!` excludes, `{a,b}` braces), each pattern's matches in the pool's order, then the next pattern's.
fn filter_by_pattern(pattern: &str, ids: &[ComponentId]) -> Result<Vec<ComponentId>> {
    let out = crate::pattern::Pattern::parse(pattern).filter(ids)?;
    if out.is_empty() {
        return Err(crate::pattern::no_match(pattern));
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

    // 2. legacy throwIfNotUpToDate: a lane merged must have every snap of the target (lanes.diffStatus' upToDate);
    // with --allow-deps-only-behind into main, but for main's snaps that changed dependency versions only
    let allow_deps_only = opts.allow_deps_only_behind && to_main;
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
            if let Ok((common, _, target_only)) = divergence(&repo, &id, Some(&source_head), &target_head)? {
                if target_only.is_empty() {
                    continue;
                }
                if !allow_deps_only {
                    not_up_to_date.push(id.to_string());
                    continue;
                }
                let why = match &common {
                    Some(c) => behind_reasons(&ensure_version(&repo, remote, &id, c, None)?.value, &target.value),
                    None => vec!["no snap in common with the lane".to_string()],
                };
                if !why.is_empty() {
                    not_up_to_date.push(format!("{id} (main changed: {})", why.join("; ")));
                }
            }
        }
        if !not_up_to_date.is_empty() {
            if allow_deps_only {
                bail!(
                    "unable to merge, the following components are not up-to-date and main changed more than their dependency versions (merge main into the lane first):\n{}",
                    not_up_to_date.join("\n")
                );
            }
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
    let mut diverged: Vec<Diverged> = Vec::new();
    // (--allow-deps-only-behind) the diverged ones main moved past on dependency versions only, and why the others
    // can't be
    let mut deps_only: Vec<DepsOnly> = Vec::new();
    let mut main_changed: BTreeMap<ComponentId, Vec<String>> = BTreeMap::new();
    {
        let workspace_ids: BTreeMap<String, String> = current_lane.as_ref().map(|l| crate::lane_merge::lane_components(&repo, l)).transpose()?.unwrap_or_default().into_iter().map(|(id, h)| (id.to_string(), format!("{id}@{h}"))).collect();
        let other_lane_ids: HashSet<String> = other_lane.as_ref().map(|l| crate::lane_merge::lane_components(&repo, l)).transpose()?.unwrap_or_default().into_iter().map(|(id, h)| format!("{id}@{h}")).collect();
        let ctx = crate::merge::MergeContext { workspace_ids, other_lane_ids };
        for c in &succeeded {
            let Status::Diverged { current, common, target_only } = &c.status else { continue };
            let load = |h: &str, lane: Option<&LaneId>| ensure_version(&repo, remote, &c.id, h, lane);
            let (base, cur, oth) = (load(common, to_id.as_ref().or(from_id.as_ref()))?, load(current, to_id.as_ref())?, load(&c.other_head, from_id.as_ref())?);
            if allow_deps_only {
                let why = behind_reasons(&base.value, &cur.value);
                if why.is_empty() {
                    deps_only.push(DepsOnly { id: c.id.clone(), current: current.clone(), other: c.other_head.clone(), common: common.clone(), target_only: target_only.clone(), cur, value: Value::Null, base, oth });
                    continue;
                }
                main_changed.insert(c.id.clone(), why);
            }
            let current_label = format!("{current} ({})", if current_name == other_name { "current" } else { &current_name });
            let other_label = format!("{} ({})", c.other_head, if other_name == current_name { "incoming" } else { &other_name });
            let lane_key = from_id.as_ref().map(|l| (l.scope.clone(), l.name.clone())).unwrap_or_else(|| (c.id.scope.clone(), DEFAULT_LANE.into()));
            let plan = crate::merge::plan_merge(&repo, &c.id, "", &(current_label, other_label), &c.other_head, lane_key, &base, &cur, &oth, Some(crate::merge::Strategy::Manual), &ctx, None)?;
            conflicts_of.insert(c.id.clone(), (plan.conflicts.clone(), plan.config.has_conflicts()));
            diverged.push(Diverged { id: c.id.clone(), current: current.clone(), other: c.other_head.clone(), base, cur, oth, plan });
        }
    }
    let left_conflicts = conflicts_of.values().any(|(files, config)| !files.is_empty() || *config);
    // the merge snaps (legacy snapFromScope), checked before anything changes: aspects whose data both sides changed
    // need the aspects loaded to calculate it again, which a bare scope does with Bit's runtime
    let snap_merges = !left_conflicts && !diverged.is_empty();
    if snap_merges {
        if to_main {
            let list = diverged.iter().map(|d| match main_changed.get(&d.id) {
                Some(why) => format!("{} (main changed: {})", d.id, why.join("; ")),
                None => d.id.to_string(),
            });
            bail!("unable to merge {other_name} into main: the following components diverged:\n{}", list.collect::<Vec<_>>().join("\n"));
        }
        let conflicted: Vec<String> = diverged.iter().flat_map(|d| data_conflicts(&d.base, &d.cur, &d.oth).into_iter().map(move |(aspect, why)| format!("{} ({aspect}: {why})", d.id))).collect();
        if !conflicted.is_empty() {
            bail!(
                "unable to merge {other_name} into {current_name}: the data of these aspects changed on both sides, and calculating it again needs the aspects loaded, which {BIT} _merge-lane doesn't do from a bare scope (merge them in a workspace with \"{BIT} lane merge\"):\n{}",
                conflicted.join("\n")
            );
        }
    }
    // --allow-deps-only-behind: a component main changed more than dependency versions of refuses the merge (even
    // with conflicts, which a merge into main otherwise reports and leaves); the merge snaps' contents are decided
    // before anything changes, a dependency the lane and main both changed refusing it
    if allow_deps_only && !main_changed.is_empty() {
        let list: Vec<String> = main_changed.iter().map(|(id, why)| format!("{id} (main changed: {})", why.join("; "))).collect();
        bail!("unable to merge {other_name} into main: the following components diverged:\n{}", list.join("\n"));
    }
    if !deps_only.is_empty() {
        // a recorded dependency graph only a workspace can build (a crate's, a Java or Python module's) can't follow
        // the merged dependencies here: the merge snaps, and the snaps along, would land on main unbuildable
        let lane = from_id.as_ref();
        let auto: Vec<(ComponentId, String, Version)> = match lane {
            Some(other) => {
                let moved: Vec<(ComponentId, String)> = succeeded.iter().filter(|c| matches!(c.status, Status::TakeOther { .. })).map(|c| (c.id.clone(), c.other_head.clone())).collect();
                let merged_ids: Vec<ComponentId> = deps_only.iter().map(|d| d.id.clone()).collect();
                deps_only_auto_snaps(&repo, remote, &moved, other, &merged_ids)?
            }
            None => Vec::new(),
        };
        // the lane heads' graphs, and main's head's where the lane's head records none (same env on both sides, else
        // it isn't deps-only: the lane head's graph says which kind it is), fetched at once
        let main_too = |d: &DepsOnly| d.oth.value["dependenciesGraphRef"].as_str().is_none();
        let mut wanted: Vec<(&ComponentId, &Value, Option<&LaneId>)> = deps_only.iter().map(|d| (&d.id, &d.oth.value, lane)).collect();
        wanted.extend(deps_only.iter().filter(|d| main_too(d)).map(|d| (&d.id, &d.cur.value, None)));
        wanted.extend(auto.iter().map(|(id, _, v)| (id, &v.value, lane)));
        prefetch_graphs(&repo, remote, &wanted);
        let mut graphs: Vec<String> = Vec::new();
        for d in &deps_only {
            let why = unrebuildable_graph(&repo, &d.oth.value).or_else(|| if main_too(d) { unrebuildable_graph(&repo, &d.cur.value) } else { None });
            if let Some(why) = why {
                graphs.push(format!("{} ({why})", d.id));
            }
        }
        for (id, _, v) in &auto {
            if let Some(why) = unrebuildable_graph(&repo, &v.value) {
                graphs.push(format!("{id} (snapped along: {why})"));
            }
        }
        if !graphs.is_empty() {
            bail!(
                "unable to merge {other_name} into main: these components main moved past on dependency versions only, or depending on them, can't get a merge snap in a scope (merge main into the lane first):\n{}",
                graphs.join("\n")
            );
        }
        // the components the merge moves on main (legacy's merge-set): a dependency on one of them gets its new head
        let mut merge_set: HashSet<String> = succeeded.iter().filter(|c| matches!(c.status, Status::TakeOther { .. })).map(|c| c.id.to_string()).collect();
        merge_set.extend(deps_only.iter().map(|d| d.id.to_string()));
        let mut both: Vec<String> = Vec::new();
        for d in deps_only.iter_mut() {
            match deps_only_merged_value(&d.base, &d.cur, &d.oth, &merge_set) {
                Ok(v) => d.value = v,
                Err(conflicts) => both.extend(conflicts.into_iter().map(|c| format!("{} ({c})", d.id))),
            }
        }
        if !both.is_empty() {
            bail!(
                "unable to merge {other_name} into main: both the lane and main changed these dependencies of components main moved past on dependency versions only (merge main into the lane first):\n{}",
                both.join("\n")
            );
        }
    }

    // the lane readme: legacy removes it from a workspace, which a bare scope doesn't have - refused before anything
    // is written (legacy fails there after its merge)
    if let Some(other) = &other_lane {
        let lv = repo.load_required(&other.hash)?.json_value()?;
        if !opts.keep_readme && lv["readmeComponent"].is_object() {
            bail!("This command can only be run inside a bit workspace. Please check that you are inside a bit workspace and then re-run (to initialize a new workspace please use {BIT} init)");
        }
    }

    // 6. squash into main (legacy squashSnaps / squashOneComp)
    let mut txn = Transaction::new();
    let who = crate::global_config::Identity::load(scope_dir);
    let date = bitx_time::now_ms();
    if should_squash {
        let other = from_id.as_ref().expect("squashing merges a lane");
        let other_lane_json = json!({ "scope": other.scope, "name": other.name });
        // (diverged ones aren't squashed here: their merge snap would be; but the lane head a deps-only merge snap
        // gets as its second parent is, onto the snap it shares with main)
        let to_squash = succeeded
            .iter()
            .filter_map(|c| match &c.status {
                Status::TakeOther { common, target_only, diverged: false } => Some((&c.id, &c.other_head, common.clone(), target_only)),
                _ => None,
            })
            .chain(deps_only.iter().map(|d| (&d.id, &d.other, Some(d.common.clone()), &d.target_only)));
        for (id, other_head, common, target_only) in to_squash {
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
            if let Some(obj) = crate::lane_merge::squash_version(&repo, id, other_head, common.as_deref(), target_only.len(), !to_main, &other_lane_json, &who, &date, replace.as_deref())? {
                let (vh_hash, mut vh) = crate::models::load_version_history(&repo, id)?;
                crate::models::add_to_version_history(&mut vh, other_head, &obj.json_value()?)?;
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
                } else if deps_only.iter().any(|d| d.id == c.id) {
                    // a deps-only merge into main reports the lane's head, as a merge into main of a component main
                    // hadn't moved does (Bit Cloud matches each lane component at its lane head in mergedNow to
                    // complete the change request); the merge snap is in snappedIds
                    result.merged_now.push(display(&c.id, &c.other_head));
                } else {
                    result.merged_now.push(display(&c.id, current));
                }
                // a deps-only merge snap's second parent, the lane's head, and the lane's snaps it brings into main
                // are unexported there (as a lane head main moves to); the head moves with the merge snap
                if deps_only.iter().any(|d| d.id == c.id) {
                    let m = ModelComponent::load(&repo, &c.id)?.ok_or_else(|| anyhow!("component \"{}\" was not found", c.id))?;
                    let brought = crate::heads::merged_into_main(&repo, &c.id, &c.other_head, m.head().as_deref())?;
                    let mut v = m.value.clone();
                    let state = v.as_object_mut().expect("a component").entry("state").or_insert_with(|| json!({}));
                    let versions = state.as_object_mut().expect("state").entry("versions").or_insert_with(|| json!({}));
                    if let Some(vs) = versions.as_object_mut() {
                        for b in brought.iter().chain(std::iter::once(&c.other_head)) {
                            vs.entry(m.tag_of(b).unwrap_or_else(|| b.clone())).or_insert_with(|| json!({ "local": true }));
                        }
                    }
                    txn.replace_object(RawObject::json(ObjectType::Component, m.hash.clone(), &v)?);
                }
            }
            Status::TakeOther { .. } => {
                match lane_value.as_mut() {
                    Some(lv) => add_to_lane(lv, &c.id, &c.other_head, from_id.is_none()),
                    None => {
                        let m = ModelComponent::load(&repo, &c.id)?.ok_or_else(|| anyhow!("component \"{}\" was not found", c.id))?;
                        // the lane's snaps the merge brings into main are unexported there (heads::merged_into_main)
                        let brought = crate::heads::merged_into_main(&repo, &c.id, &c.other_head, m.head().as_deref())?;
                        let mut v = m.value.clone();
                        // legacy setHead + markVersionAsLocal (key order: ..., state, head)
                        let o = v.as_object_mut().expect("a component");
                        o.shift_remove("head");
                        let state = o.entry("state").or_insert_with(|| json!({}));
                        let versions = state.as_object_mut().expect("state").entry("versions").or_insert_with(|| json!({}));
                        if let Some(vs) = versions.as_object_mut() {
                            for b in &brought {
                                vs.entry(m.tag_of(b).unwrap_or_else(|| b.clone())).or_insert_with(|| json!({ "local": true }));
                            }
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
    // (--allow-deps-only-behind: what the merge writes, remembered so a failed merge snap puts it all back)
    let mut deps_only_undo = crate::from_scope::Undo::default();
    if !deps_only.is_empty() {
        for h in txn.hashes() {
            deps_only_undo.remember(&repo, &h)?;
        }
    }
    txn.commit(&repo)?;
    // legacy snapResolvedComponents: the merge snaps, and the lane's components that depend on them snapped along
    if snap_merges {
        let lane = Lane::load(&repo, to_id.as_ref().expect("a lane"))?.ok_or_else(|| anyhow!("the lane {current_name} vanished"))?;
        // the components the merge updated, at the versions applyVersion loaded them (legacy's updatedComponents)
        let updated: Vec<(ComponentId, String)> = succeeded
            .iter()
            .filter_map(|c| match &c.status {
                Status::TakeOther { .. } => Some((c.id.clone(), c.other_head.clone())),
                Status::Diverged { current, .. } => Some((c.id.clone(), current.clone())),
                Status::Unchanged { .. } => None,
            })
            .collect();
        let ctx = SnapContext { scope_dir, remote, lane: &lane, updated: &updated, other_lane: from_id.as_ref(), message: opts.snap_message.as_deref(), build: opts.build, partial: opts.partial, who: &who };
        match snap_merged(&repo, &ctx, &diverged) {
            Ok(snapped) => {
                for (id, hash) in &snapped.merged {
                    let s = format!("{id}@{hash}");
                    if let Some(m) = result.merged_now.iter_mut().find(|m| ComponentId::parse_scoped(m).0 == *id) {
                        *m = s.clone();
                    }
                    result.snapped_ids.push(s);
                }
                result.auto_snapped_ids = snapped.auto.iter().map(|(id, h)| format!("{id}@{h}")).collect();
            }
            Err(e) => result.merge_snap_error = Some(format!("{e:#}")),
        }
    }
    // --allow-deps-only-behind: the merge snaps on main, and the components the merge moves that depend on them
    // snapped along
    if !deps_only.is_empty() {
        let moved: Vec<(ComponentId, String)> = succeeded.iter().filter(|c| matches!(c.status, Status::TakeOther { .. })).map(|c| (c.id.clone(), c.other_head.clone())).collect();
        let other_lane = from_id.as_ref().expect("merging a lane into main");
        let ctx = MainSnapContext { scope_dir, remote, moved: &moved, other_lane, message: opts.snap_message.as_deref(), build: opts.build, partial: opts.partial, who: &who };
        // a merge snap that fails (its build) fails the merge: nothing it wrote stays - the heads, the squashed lane
        // heads, the versions marked local - and nothing is exported
        let snapped = match snap_deps_only_into_main(&repo, &ctx, &deps_only, &mut deps_only_undo) {
            Ok(s) => s,
            Err(e) => {
                deps_only_undo.apply(&repo);
                bail!("unable to merge {other_name} into main: the merge snaps of the components main moved past on dependency versions only failed, nothing was merged:\n{e:#}");
            }
        };
        // (mergedNow keeps the lane's heads: the merge snaps are in snappedIds)
        result.snapped_ids.extend(snapped.merged.iter().map(|(id, hash)| format!("{id}@{hash}")));
        result.auto_snapped_ids = snapped.auto.iter().map(|(id, h)| format!("{id}@{h}")).collect();
    }
    for c in &statuses {
        if let Some((msg, _)) = c.unchanged() {
            if msg == ALREADY_MERGED {
                result.merged_previously.push(c.id_str());
            }
            result.unmerged.push((c.id_str(), msg.to_string()));
        }
    }

    // 9. (the lane readme is refused before anything is written)
    // 10. snaps the merged heads reference that a squash (or the lane) kept on the lane scope only; with deps-only
    // merge snaps, a failure here puts the merge back too
    if let Some(other) = &from_id {
        if let Err(e) = import_missing_referenced_deps(&repo, remote, other, &result.merged_now) {
            if !deps_only.is_empty() {
                deps_only_undo.apply(&repo);
            }
            return Err(e);
        }
    }

    // 11. --push (not with conflicts left)
    if opts.push && result.conflicts.is_empty() && result.merge_snap_error.is_none() {
        // (the components snapped along go too: the lane references their new snaps)
        let only: BTreeSet<ComponentId> = result.merged_now.iter().chain(&result.auto_snapped_ids).map(|s| ComponentId::parse_scoped(s).0).collect();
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

// ---------------------------------------------------------------------------------------------------------------
// The merge snaps from the scope (legacy merging: MergeStatusProvider.getComponentMergeStatus + mergeDependencies,
// applyVersion + prepareScopeComponentForMergeSnap + setLaneVersionsOfDeps, then snapping.snapFromScope with the
// merged config and makeVersion's VersionMaker, its auto-snap of the lane's dependents included).

/// A diverged component: the three Versions and their 3-way merge.
pub(crate) struct Diverged {
    id: ComponentId,
    /// the target lane's head
    current: String,
    /// the source's head
    other: String,
    base: Version,
    cur: Version,
    oth: Version,
    plan: crate::merge::Plan,
}

struct SnapContext<'a> {
    scope_dir: &'a Path,
    remote: &'a Remote,
    lane: &'a Lane,
    /// the components the merge updated, at the version applyVersion loaded each (legacy's updatedComponents)
    updated: &'a [(ComponentId, String)],
    /// the source lane (none: main)
    other_lane: Option<&'a LaneId>,
    message: Option<&'a str>,
    build: bool,
    partial: bool,
    who: &'a crate::global_config::Identity,
}

struct Snapped {
    merged: Vec<(ComponentId, String)>,
    auto: Vec<(ComponentId, String)>,
}

const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
const BUILDER: &str = "teambit.pipelines/builder";
const ENVS: &str = "teambit.envs/envs";

/// legacy ExtensionDataEntry.stringId: a core aspect's name, else the id with its version
fn string_id(e: &Value) -> String {
    let bare = ext_id(e).unwrap_or_default();
    match e["extensionId"]["version"].as_str().filter(|v| !v.is_empty()) {
        Some(v) if e["name"].as_str().is_none() => format!("{bare}@{v}"),
        _ => bare,
    }
}

fn find_ext<'a>(exts: &'a [Value], bare: &str) -> Option<&'a Value> {
    exts.iter().find(|e| ext_id(e).as_deref() == Some(bare))
}

fn ext_version(e: &Value) -> Option<String> {
    e["extensionId"]["version"].as_str().filter(|v| !v.is_empty()).map(String::from)
}

fn exts_of(v: &Version) -> Vec<Value> {
    v.value["extensions"].as_array().cloned().unwrap_or_default()
}

/// legacy mergeExtensionsData: the current aspects with the data only the other side changed copied over, and the
/// aspects whose data can't be merged that way (aspect, reason).
fn merge_extensions_data(base: &Version, cur: &Version, oth: &Version) -> (Vec<Value>, Vec<(String, String)>) {
    let (be, mut ce, oe) = (exts_of(base), exts_of(cur), exts_of(oth));
    let mut conflicts: Vec<(String, String)> = Vec::new();
    let null = Value::Null;
    for c in ce.iter_mut() {
        let sid = string_id(c);
        if sid == DEP_RESOLVER || sid == BUILDER {
            continue;
        }
        let bare = ext_id(c).unwrap_or_default();
        let (b, o) = (find_ext(&be, &bare), find_ext(&oe, &bare));
        let Some(o) = o else {
            conflicts.push((sid, "missing in other".into()));
            continue;
        };
        if ext_version(c) != ext_version(o) {
            if b.and_then(ext_version) == ext_version(o) {
                continue;
            }
            conflicts.push((sid, format!("version changed. base: {}, other: {}", b.and_then(ext_version).unwrap_or_else(|| "undefined".into()), ext_version(o).unwrap_or_else(|| "undefined".into()))));
            continue;
        }
        let (cd, od) = (c.get("data").unwrap_or(&null), o.get("data").unwrap_or(&null));
        if cd == od {
            continue;
        }
        let Some(b) = b else {
            conflicts.push((sid, "no base-version. conflicted in data".into()));
            continue;
        };
        let bd = b.get("data").unwrap_or(&null);
        if bd == od {
            continue;
        }
        if bd == cd {
            c["data"] = od.clone();
            continue;
        }
        conflicts.push((sid, "conflicted in data since base-version".into()));
    }
    for o in &oe {
        if find_ext(&ce, &ext_id(o).unwrap_or_default()).is_none() {
            conflicts.push((string_id(o), "missing in current".into()));
        }
    }
    (ce, conflicts)
}

fn data_conflicts(base: &Version, cur: &Version, oth: &Version) -> Vec<(String, String)> {
    merge_extensions_data(base, cur, oth).1
}

/// The dependency-resolver data's entries of a Version.
fn dr_entries(v: &Value) -> Vec<Value> {
    v["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER)).and_then(|e| e["data"]["dependencies"].as_array().cloned()).unwrap_or_default()
}

fn dep_key(d: &Value) -> String {
    format!("{}/{}", d["id"]["scope"].as_str().unwrap_or_default(), d["id"]["name"].as_str().unwrap_or_default())
}

fn dep_id_str(d: &Value) -> String {
    match d["id"]["version"].as_str() {
        Some(v) => format!("{}@{v}", dep_key(d)),
        None => dep_key(d),
    }
}

/// legacy getDependenciesOfVersion: the component dependencies with the package names the dependency-resolver data
/// has for them (as a component loaded from the scope has them).
fn comp_deps_of(v: &Version) -> Vec<(String, Value)> {
    let entries = dr_entries(&v.value);
    let mut out = Vec::new();
    for field in ["dependencies", "devDependencies"] {
        for d in v.value[field].as_array().into_iter().flatten() {
            let mut d = d.clone();
            if d["packageName"].as_str().is_none() {
                let id = dep_id_str(&d);
                if let Some(p) = entries.iter().find(|e| e["id"].as_str() == Some(id.as_str())).and_then(|e| e["packageName"].as_str()) {
                    d["packageName"] = json!(p);
                }
            }
            out.push((field.to_string(), d));
        }
    }
    out
}

fn pkg_deps_of(v: &Version) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for field in ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"] {
        for (name, ver) in v.value[field].as_object().into_iter().flatten() {
            out.push((name.clone(), field.to_string(), ver.clone()));
        }
    }
    out
}

/// legacy mergeValue: the 3-way result of one key (none: absent)
fn merge_value<T: Clone>(base: Option<&T>, cur: Option<&T>, oth: Option<&T>, eq: &dyn Fn(&T, &T) -> bool) -> Option<T> {
    let equal = |a: Option<&T>, b: Option<&T>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => eq(a, b),
        _ => false,
    };
    if equal(cur, oth) {
        return cur.cloned();
    }
    if equal(base, cur) {
        return oth.cloned();
    }
    if equal(base, oth) {
        return cur.cloned();
    }
    cur.cloned()
}

/// legacy mergeDependencies (manual strategy): the resolved dependencies of the sides, 3-way merged per dependency
/// (its field part of what's compared). A dependency on a component of the current lane isn't compared by version.
fn merge_dependencies(base: &Version, cur: &Version, oth: &Version, lane_ids: &HashSet<String>, imports: Option<&Imports>) -> (Vec<(String, Value)>, Vec<(String, String, Value)>) {
    let to_map = |v: Vec<(String, Value)>| -> Vec<(String, (String, Value))> { v.into_iter().map(|(f, d)| (dep_key(&d), (f, d))).collect() };
    let (b, c, o) = (to_map(comp_deps_of(base)), to_map(comp_deps_of(cur)), to_map(comp_deps_of(oth)));
    let get = |m: &Vec<(String, (String, Value))>, k: &str| m.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    let same = |a: &(String, Value), b: &(String, Value)| -> bool {
        let (da, db) = (&a.1, &b.1);
        let ids = if lane_ids.contains(&dep_key(da)) { dep_key(da) == dep_key(db) } else { da["id"] == db["id"] };
        a.0 == b.0 && ids && da["packageName"] == db["packageName"] && da["versionRange"] == db["versionRange"] && da["relativePaths"] == db["relativePaths"]
    };
    let mut keys: Vec<String> = c.iter().map(|(k, _)| k.clone()).collect();
    for (k, _) in &o {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    let mut comps: Vec<(String, Value)> = keys.iter().filter_map(|k| merge_value(get(&b, k).as_ref(), get(&c, k).as_ref(), get(&o, k).as_ref(), &same)).collect();
    if let Some(imports) = imports {
        let triple = |v: Vec<(String, (String, Value))>| -> Vec<(String, String, Value)> { v.into_iter().map(|(k, (f, d))| (k, f, d)).collect() };
        let entries: Vec<(String, String, Value)> = comps.into_iter().map(|(f, d)| (dep_key(&d), f, d)).collect();
        let (to, tc, tb) = (triple(o.clone()), triple(c.clone()), triple(b.clone()));
        let name_of = |_k: &str, d: &Value| d["packageName"].as_str().map(String::from);
        comps = apply_imports(entries, [&to, &tc, &tb], &name_of, ["dependencies", "devDependencies", "peerDependencies"], imports).into_iter().map(|(_, f, d)| (f, d)).collect();
    }
    let (pb, pc, po) = (pkg_deps_of(base), pkg_deps_of(cur), pkg_deps_of(oth));
    let pget = |m: &Vec<(String, String, Value)>, k: &str| m.iter().find(|(x, _, _)| x == k).map(|(_, f, v)| (f.clone(), v.clone()));
    let mut pkeys: Vec<String> = pc.iter().map(|(k, _, _)| k.clone()).collect();
    for (k, _, _) in &po {
        if !pkeys.contains(k) {
            pkeys.push(k.clone());
        }
    }
    let peq = |a: &(String, Value), b: &(String, Value)| a == b;
    let mut pkgs: Vec<(String, String, Value)> = pkeys.iter().filter_map(|k| merge_value(pget(&pb, k).as_ref(), pget(&pc, k).as_ref(), pget(&po, k).as_ref(), &peq).map(|(f, v)| (k.clone(), f, v))).collect();
    if let Some(imports) = imports {
        let name_of = |k: &str, _v: &Value| Some(k.to_string());
        pkgs = apply_imports(pkgs, [&po, &pc, &pb], &name_of, ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"], imports);
    }
    (comps, pkgs)
}

/// The merged files: the current component's entries with the merge's changes (legacy applyModifiedVersion), and the
/// Source objects of new contents. A file taken as the other side has it keeps its object.
fn merged_files(repo: &Repository, d: &Diverged) -> Result<(Vec<Value>, Vec<RawObject>)> {
    let mut files: Vec<Value> = d.cur.value["files"].as_array().cloned().unwrap_or_default();
    let other_files: Vec<Value> = d.oth.value["files"].as_array().cloned().unwrap_or_default();
    let mut sources: Vec<RawObject> = Vec::new();
    let read = |h: &str| -> Option<Vec<u8>> { repo.load(h).ok().flatten().map(|o| o.body) };
    for (path, content) in &d.plan.writes {
        let in_other = other_files.iter().find(|f| f["relativePath"].as_str() == Some(path.as_str()));
        match content {
            None => files.retain(|f| f["relativePath"].as_str() != Some(path.as_str())),
            Some(bytes) => {
                // the other side's object when the content is its (legacy writes the file it took from there)
                let hash = match in_other.and_then(|f| f["file"].as_str()).filter(|h| read(h).is_some_and(|b| crate::workspace::files::normalize_eol(b) == *bytes)) {
                    Some(h) => h.to_string(),
                    None => {
                        let obj = RawObject::source(bytes.clone());
                        let h = obj.hash.clone();
                        sources.push(obj);
                        h
                    }
                };
                match files.iter_mut().find(|f| f["relativePath"].as_str() == Some(path.as_str())) {
                    Some(f) => f["file"] = json!(hash),
                    None => {
                        let mut entry = in_other.cloned().unwrap_or_else(|| json!({ "relativePath": path, "name": path.rsplit('/').next().unwrap_or(path), "test": false }));
                        entry["file"] = json!(hash);
                        files.push(entry);
                    }
                }
            }
        }
    }
    Ok((files, sources))
}

/// legacy ExtensionDataList.adjustEnvsOnConfigObject + fromConfigObject + extractAutoDepsFromConfig + mergeConfigs
/// with the component's own (addAspectsFromConfigObject): the merged config's aspects first, with their data kept,
/// then the rest; the dependency-resolver policy's auto-detected entries (`force: false`) returned, by package name.
fn apply_merged_config(exts: Vec<Value>, mut conf: Map<String, Value>) -> (Vec<Value>, BTreeMap<String, String>) {
    let mut auto: BTreeMap<String, String> = BTreeMap::new();
    if conf.is_empty() {
        return (exts, auto);
    }
    if let Some(env) = conf.get(ENVS).and_then(|e| e["env"].as_str()).map(String::from) {
        let id = env.split('@').next().unwrap_or(&env).to_string();
        let specific = conf[ENVS]["__specific"] == true;
        let mut e = Map::new();
        e.insert("env".into(), json!(id));
        if specific {
            e.insert("__specific".into(), json!(true));
        }
        conf.insert(ENVS.into(), Value::Object(e));
        conf.insert(env.clone(), if specific { json!({ "__specific": true }) } else { json!({}) });
    }
    let core = |k: &str| crate::deps::core_aspects::is_core_aspect_id(k);
    let mut from_conf: Vec<Value> = Vec::new();
    for (k, cfg) in &conf {
        if k.starts_with("file:") {
            continue;
        }
        let mut cfg = cfg.clone();
        if k == DEP_RESOLVER {
            if let Some(policy) = cfg.get_mut("policy").and_then(|p| p.as_object_mut()) {
                for key in ["dependencies", "devDependencies", "peerDependencies"] {
                    let Some(list) = policy.get(key).and_then(|l| l.as_array()).cloned() else { continue };
                    for d in list.iter().filter(|d| d["force"] != true) {
                        if let (Some(n), Some(v)) = (d["name"].as_str(), d["version"].as_str()) {
                            auto.insert(n.to_string(), v.to_string());
                        }
                    }
                    let forced: Vec<&Value> = list.iter().filter(|d| d["force"] == true).collect();
                    if forced.is_empty() {
                        policy.shift_remove(key);
                    } else {
                        let mut m = Map::new();
                        for d in forced {
                            m.insert(d["name"].as_str().unwrap_or_default().to_string(), d["version"].clone());
                        }
                        policy.insert(key.into(), Value::Object(m));
                    }
                }
            }
        }
        let entry = if core(k) {
            json!({ "config": cfg, "data": {}, "name": k })
        } else {
            let (id, ver) = ComponentId::parse_scoped(k);
            let mut eid = Map::new();
            eid.insert("scope".into(), json!(id.scope));
            eid.insert("name".into(), json!(id.name));
            if let Some(v) = ver {
                eid.insert("version".into(), json!(v));
            }
            json!({ "extensionId": Value::Object(eid), "config": cfg, "data": {} })
        };
        from_conf.push(entry);
    }
    // (the env the merged config replaces leaves, as a workspace drops the env of a config of lower precedence)
    let new_env = conf.get(ENVS).and_then(|e| e["env"].as_str()).map(String::from);
    let current_env = find_ext(&exts, ENVS).and_then(|e| e["config"]["env"].as_str().or(e["data"]["id"].as_str()).map(String::from));
    let replaced = match (&new_env, &current_env) {
        (Some(n), Some(c)) if n != c => Some(c.clone()),
        _ => None,
    };
    let mut out: Vec<Value> = Vec::new();
    for mut e in from_conf {
        let bare = ext_id(&e).unwrap_or_default();
        if let Some(orig) = find_ext(&exts, &bare) {
            if !orig["data"].is_null() {
                e["data"] = orig["data"].clone();
            }
        }
        out.push(e);
    }
    for e in exts {
        let bare = ext_id(&e).unwrap_or_default();
        if replaced.as_deref() == Some(bare.as_str()) || out.iter().any(|o| ext_id(o).as_deref() == Some(bare.as_str())) {
            continue;
        }
        out.push(e);
    }
    out.retain(|e| e["config"] != "-");
    (out, auto)
}

/// legacy UpdateDepsAspectsSaveIntoDepsResolver's extractDepsFromLegacy, on the merged dependencies: the current
/// data's entries, a component's or package's version and lifecycle as merged, the ones the merge dropped removed,
/// the ones it added taken from the other side's data.
fn rebuild_dr_data(v: &mut Value, other: &Version) {
    let comp_lifecycle: Vec<(String, String, Value)> = ["dependencies", "devDependencies"]
        .iter()
        .flat_map(|f| v[*f].as_array().cloned().unwrap_or_default().into_iter().map(move |d| (dep_key(&d), if *f == "dependencies" { "runtime".to_string() } else { "dev".to_string() }, d)))
        .collect();
    let pkgs: Vec<(String, String, Value)> = [("packageDependencies", "runtime"), ("devPackageDependencies", "dev"), ("peerPackageDependencies", "peer")]
        .iter()
        .flat_map(|(f, l)| v[*f].as_object().cloned().unwrap_or_default().into_iter().map(move |(n, ver)| (n, l.to_string(), ver)))
        .collect();
    let other_entries = dr_entries(&other.value);
    let Some(ext) = v["extensions"].as_array_mut().and_then(|a| a.iter_mut().find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))) else { return };
    let current: Vec<Value> = ext["data"]["dependencies"].as_array().cloned().unwrap_or_default();
    let comp_key = |e: &Value| format!("{}/{}", e["componentId"]["scope"].as_str().unwrap_or_default(), e["componentId"]["name"].as_str().unwrap_or_default());
    let is_comp = |e: &Value| e["__type"] == "component" && e["isExtension"] != true && e["lifecycle"] != "peer";
    let set_comp = |e: &mut Value, lifecycle: &str, d: &Value| {
        let ver = d["id"]["version"].clone();
        e["componentId"]["version"] = ver.clone();
        e["version"] = ver;
        e["id"] = json!(dep_id_str(d));
        e["lifecycle"] = json!(lifecycle);
    };
    let mut out: Vec<Value> = Vec::new();
    let mut done_comps: HashSet<String> = HashSet::new();
    let mut done_pkgs: HashSet<(String, String)> = HashSet::new();
    let mut last_comp = 0usize;
    for e in &current {
        if is_comp(e) {
            let k = comp_key(e);
            if let Some((_, l, d)) = comp_lifecycle.iter().find(|(x, _, _)| *x == k) {
                let mut e = e.clone();
                set_comp(&mut e, l, d);
                out.push(e);
                done_comps.insert(k);
                last_comp = out.len();
            }
        } else if e["__type"] == "package" {
            let n = e["id"].as_str().unwrap_or_default().to_string();
            // (a package in two lifecycles - dev and peer - has an entry of each: matched by its lifecycle first, by
            // name when the merge moved it to another)
            let lifecycle = e["lifecycle"].as_str().unwrap_or_default();
            let found = pkgs.iter().find(|(x, l, _)| *x == n && l == lifecycle).or_else(|| pkgs.iter().find(|(x, l, _)| *x == n && !done_pkgs.contains(&(n.clone(), l.clone()))));
            if let Some((_, l, ver)) = found {
                let mut e = e.clone();
                e["version"] = ver.clone();
                e["lifecycle"] = json!(l);
                out.push(e);
                done_pkgs.insert((n, l.clone()));
            }
        } else {
            out.push(e.clone());
        }
    }
    for (k, l, d) in comp_lifecycle.iter().filter(|(k, _, _)| !done_comps.contains(k)) {
        let mut e = other_entries.iter().find(|e| is_comp(e) && comp_key(e) == *k).cloned().unwrap_or_else(|| {
            json!({ "id": "", "version": "", "__type": "component", "lifecycle": l, "source": "auto", "componentId": { "scope": d["id"]["scope"], "name": d["id"]["name"] }, "isExtension": false, "packageName": d["packageName"] })
        });
        set_comp(&mut e, l, d);
        out.insert(last_comp, e);
        last_comp += 1;
    }
    for (n, l, ver) in pkgs.iter().filter(|(n, l, _)| !done_pkgs.contains(&(n.clone(), l.clone()))) {
        let other_pkg = |same_lifecycle: bool| other_entries.iter().find(|e| e["__type"] == "package" && e["id"].as_str() == Some(n.as_str()) && (!same_lifecycle || e["lifecycle"].as_str() == Some(l.as_str()))).cloned();
        let mut e = other_pkg(true).or_else(|| other_pkg(false)).unwrap_or_else(|| json!({ "id": n, "version": "", "__type": "package", "lifecycle": l, "source": "auto" }));
        e["version"] = ver.clone();
        e["lifecycle"] = json!(l);
        out.push(e);
    }
    ext["data"]["dependencies"] = Value::Array(out);
}

/// The merge snaps of `diverged` on the lane, and the lane's components depending on them snapped along.
fn snap_merged(repo: &Repository, ctx: &SnapContext, diverged: &[Diverged]) -> Result<Snapped> {
    let lane_ids_all: Vec<(ComponentId, String)> = lane_ids(repo, ctx.lane, true)?;
    let lane_keys: HashSet<String> = lane_ids_all.iter().map(|(id, _)| id.to_string()).collect();
    let tag_or = |id: &ComponentId, h: &str| ModelComponent::load(repo, id).ok().flatten().and_then(|m| m.tag_of(h)).unwrap_or_else(|| h.to_string());
    let batch_id = uuid::Uuid::new_v4().to_string();
    let date = bitx_time::now_ms();
    let (user, email) = (ctx.who.username.as_deref(), ctx.who.email.as_deref());
    let mut planned: Vec<crate::from_scope::Planned> = Vec::new();

    for d in diverged {
        let mut v = d.cur.value.clone();
        // the aspects' data merged (data only the other side changed), the files, the dependencies
        let (exts, _) = merge_extensions_data(&d.base, &d.cur, &d.oth);
        v["extensions"] = Value::Array(exts);
        let (files, sources) = merged_files(repo, d)?;
        v["files"] = Value::Array(files);
        // (the merged contents are written now: Source objects are immutable, and the imports are read from them)
        for src in &sources {
            if !repo.has(&src.hash) {
                repo.write(src)?;
            }
        }
        let imports = imports_of_merge(repo, d, v["files"].as_array().map(|a| a.as_slice()).unwrap_or_default());
        let (comps, pkgs) = merge_dependencies(&d.base, &d.cur, &d.oth, &lane_keys, imports.as_ref());
        for field in ["dependencies", "devDependencies"] {
            let list: Vec<Value> = comps
                .iter()
                .filter(|(f, _)| f == field)
                .map(|(_, dep)| {
                    let mut dep = dep.clone();
                    // legacy setLaneVersionsOfDeps: a dependency on a lane component gets the lane's version
                    let id = ComponentId::new(dep["id"]["scope"].as_str().unwrap_or_default(), dep["id"]["name"].as_str().unwrap_or_default());
                    if let Some(h) = ctx.lane.head_of(&id) {
                        dep["id"]["version"] = json!(tag_or(&id, h));
                    }
                    dep
                })
                .collect();
            v[field] = Value::Array(list);
        }
        for field in ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"] {
            let mut m = Map::new();
            for (n, _, ver) in pkgs.iter().filter(|(_, f, _)| f == field) {
                m.insert(n.clone(), ver.clone());
            }
            v[field] = Value::Object(m);
        }
        // the merged config (legacy addAspectsFromConfigObject) and the auto-detected versions it sets
        let exts: Vec<Value> = v["extensions"].as_array().cloned().unwrap_or_default();
        let (exts, auto) = apply_merged_config(exts, d.plan.config.merged_config());
        v["extensions"] = Value::Array(exts);
        // the components the merge updated, at their versions (snapFromScope's snapData.dependencies), then the
        // auto-detected versions of the merged config (addDeps)
        let updated: Vec<(String, String)> = ctx.updated.iter().map(|(id, h)| (id.to_string(), tag_or(id, h))).collect();
        for field in ["dependencies", "devDependencies"] {
            for dep in v[field].as_array_mut().into_iter().flatten() {
                if let Some((_, ver)) = updated.iter().find(|(k, _)| *k == dep_key(dep)) {
                    dep["id"]["version"] = json!(ver);
                }
                if let Some(ver) = dep["packageName"].as_str().and_then(|p| auto.get(p)) {
                    dep["id"]["version"] = json!(ver);
                }
            }
        }
        for field in ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"] {
            if let Some(m) = v[field].as_object_mut() {
                for (n, ver) in m.iter_mut() {
                    if let Some(a) = auto.get(n) {
                        *ver = json!(a);
                    }
                }
            }
        }
        for e in v["extensions"].as_array_mut().into_iter().flatten() {
            let Some(bare) = e["extensionId"].is_object().then(|| ext_id(e)).flatten() else { continue };
            if let Some((_, ver)) = updated.iter().find(|(k, _)| *k == bare) {
                e["extensionId"]["version"] = json!(ver);
            }
        }
        rebuild_dr_data(&mut v, &d.oth);
        // not built: the builder's data is what the build will run (legacy setUnbuiltBuilderData)
        for e in v["extensions"].as_array_mut().into_iter().flatten() {
            if ext_id(e).as_deref() == Some(BUILDER) {
                let planned_tasks = crate::snap::planned_tasks(repo, &e["data"]);
                e["data"] = json!({ "plannedTasks": planned_tasks });
            }
        }
        let other_lane = match ctx.other_lane {
            Some(l) => l.to_string(),
            None => format!("{}/{DEFAULT_LANE}", d.id.scope),
        };
        let message = ctx.message.filter(|m| !m.is_empty()).map(String::from).unwrap_or_else(|| format!("merge {other_lane}"));
        crate::from_scope::new_version_fields(&mut v, &d.id, crate::from_scope::log_entry(&message, &date, user, email), &d.current, Some((&ctx.lane.id, ctx.lane.hash.as_str())), Some(&batch_id));
        if let Some(ps) = v["parents"].as_array_mut() {
            ps.push(json!(d.other));
        }
        let model = ModelComponent::load(repo, &d.id)?.ok_or_else(|| anyhow!("component \"{}\" was not found", d.id))?;
        let hash = crate::hash::random_hash();
        planned.push(crate::from_scope::Planned { id: d.id.clone(), model, base_hash: d.current.clone(), base: Version { hash: d.cur.hash.clone(), value: d.cur.value.clone() }, name: hash.clone(), tag: None, hash, value: v, changed: Vec::new(), parent: d.current.clone() });
    }
    let merged_ids: Vec<ComponentId> = planned.iter().map(|p| p.id.clone()).collect();

    // the lane's components depending on them, directly or through other lane components (legacy
    // getLaneAutoTagIdsFromScope / getAutoTagInfoFromComponents)
    let mut candidates: Vec<(ComponentId, String, Version)> = Vec::new();
    for (id, head) in &lane_ids_all {
        if merged_ids.contains(id) {
            continue;
        }
        let v = ensure_version(repo, ctx.remote, id, head, Some(&ctx.lane.id))?;
        if is_removed(&v) {
            continue;
        }
        candidates.push((id.clone(), head.clone(), v));
    }
    let deps_of = |v: &Version| -> Vec<ComponentId> {
        let mut out: Vec<ComponentId> = ["dependencies", "devDependencies"].iter().flat_map(|f| v.value[*f].as_array().cloned().unwrap_or_default()).map(|d| ComponentId::parse_scoped(&dep_key(&d)).0).collect();
        out.extend(dr_entries(&v.value).iter().filter(|e| e["__type"] == "component" && e["lifecycle"] == "peer").filter_map(|e| Some(ComponentId::new(e["componentId"]["scope"].as_str()?, e["componentId"]["name"].as_str()?))));
        out
    };
    let triggered = |start: &ComponentId| -> bool {
        let mut seen: HashSet<ComponentId> = HashSet::new();
        let mut stack: Vec<ComponentId> = vec![start.clone()];
        while let Some(x) = stack.pop() {
            if !seen.insert(x.clone()) {
                continue;
            }
            if x != *start && merged_ids.contains(&x) {
                return true;
            }
            if let Some((_, _, v)) = candidates.iter().find(|(c, _, _)| *c == x) {
                stack.extend(deps_of(v));
            }
        }
        false
    };
    let auto_ids: Vec<ComponentId> = candidates.iter().filter(|(id, _, _)| triggered(id)).map(|(id, _, _)| id.clone()).collect();
    for (id, head, base) in candidates.into_iter().filter(|(id, _, _)| auto_ids.contains(id)) {
        let mut v = base.value.clone();
        // (not one of the components snapped: no planned tasks of its own, legacy getPlannedTasks has none for it)
        for e in v["extensions"].as_array_mut().into_iter().flatten() {
            if ext_id(e).as_deref() == Some(BUILDER) {
                e["data"] = json!({});
            }
        }
        let message = match ctx.message.filter(|m| !m.is_empty()) {
            Some(m) => format!("{m} (bump dependencies versions)"),
            None => "bump dependencies versions".to_string(),
        };
        crate::from_scope::new_version_fields(&mut v, &id, crate::from_scope::log_entry(&message, &date, user, email), &head, Some((&ctx.lane.id, ctx.lane.hash.as_str())), Some(&batch_id));
        let model = ModelComponent::load(repo, &id)?.ok_or_else(|| anyhow!("component \"{id}\" was not found"))?;
        let hash = crate::hash::random_hash();
        planned.push(crate::from_scope::Planned { id, model, base_hash: head.clone(), base, name: hash.clone(), tag: None, hash, value: v, changed: Vec::new(), parent: head });
    }
    // legacy updateDependenciesVersions: the batch's components depended on at their new versions
    let batch: Vec<(ComponentId, String)> = planned.iter().map(|p| (p.id.clone(), p.hash.clone())).collect();
    for p in planned.iter_mut() {
        crate::from_scope::apply_dep_versions(&mut p.value, &p.id, &batch)?;
    }
    let edges = crate::from_scope::flatten(repo, &mut planned)?;
    let mut undo = crate::from_scope::Undo::default();
    crate::from_scope::write_versions(repo, &planned, edges, Some(ctx.lane), false, &mut undo)?;
    // --build: the merge snaps built as sign builds them; a failed build saves none of them (legacy throws before
    // persisting)
    if ctx.build {
        match crate::from_scope::build(ctx.scope_dir, ctx.remote, &planned, ctx.partial) {
            Ok(r) if r.build_status == crate::sign::SUCCEED || ctx.partial => {}
            Ok(r) => {
                undo.apply(repo);
                bail!("{}", r.error.unwrap_or_else(|| "the build of the merge snaps failed".into()));
            }
            Err(e) => {
                undo.apply(repo);
                return Err(e);
            }
        }
    }
    let msg = match ctx.message.filter(|m| !m.is_empty()) {
        Some(m) => format!("snap ({m})"),
        None => "snap".to_string(),
    };
    crate::from_scope::add_lane_history(repo, ctx.scope_dir, &ctx.lane.id, &msg)?;
    let auto = planned.iter().filter(|p| !merged_ids.contains(&p.id)).map(|p| (p.id.clone(), p.hash.clone())).collect();
    let merged = planned.iter().filter(|p| merged_ids.contains(&p.id)).map(|p| (p.id.clone(), p.hash.clone())).collect();
    Ok(Snapped { merged, auto })
}

// ---------------------------------------------------------------------------------------------------------------
// --allow-deps-only-behind (bitx only): merging a lane into main when main moved past its components on dependency
// versions only - typically the dependents another lane's merge snapped, with nothing but their dependencies bumped.
// Main's net change from the snap a component shares with the lane (B) to main's head (M) is classified; when it's
// dependency versions only, the merge snap is the lane head's (L) files, config and aspects, with the dependency
// versions main bumped and the lane didn't, parents M and L.

/// A diverged component main moved past on dependency versions only.
struct DepsOnly {
    id: ComponentId,
    /// main's head (M)
    current: String,
    /// the lane's head (L)
    other: String,
    /// the snap they share (B)
    common: String,
    /// the lane's snaps main doesn't have, newest first
    target_only: Vec<String>,
    base: Version,
    cur: Version,
    oth: Version,
    /// the merge snap's Version before its new fields (deps_only_merged_value)
    value: Value,
}

/// Version fields a new snap rewrites, or that are calculated from the others: never a change of their own.
const DERIVED_FIELDS: &[&str] = &[
    "log",
    "parents",
    "squashed",
    "unrelated",
    "modified",
    "hidden",
    "origin",
    "batchId",
    "bitVersion",
    "schema",
    "buildStatus",
    "flattenedDependencies",
    "flattenedDependenciesRef",
    "flattenedEdges",
    "flattenedEdgesRef",
    "dependenciesGraphRef",
];
const COMP_DEP_FIELDS: [&str; 4] = ["dependencies", "devDependencies", "peerDependencies", "extensionDependencies"];
const PKG_DEP_FIELDS: [&str; 3] = ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"];
const POLICY_FIELDS: [&str; 3] = ["dependencies", "devDependencies", "peerDependencies"];

fn ext_of<'a>(v: &'a Value, bare: &str) -> Option<&'a Value> {
    v["extensions"].as_array().and_then(|a| a.iter().find(|e| ext_id(e).as_deref() == Some(bare)))
}

/// A package version or range as a registry resolves it (`1.2.3`, `^1.0.0`, `>=1 <2`, `1.x`, `*`), alone or as a
/// policy value's `version`: not an alias (`npm:other@1`), a URL, `file:`, `git+`, `workspace:`, a dist-tag or a
/// path - those change what's installed, not its version.
fn plain_version(v: &Value) -> bool {
    let s = match v {
        Value::String(s) => s.as_str(),
        Value::Object(o) => match o.get("version").and_then(|x| x.as_str()) {
            Some(s) => s,
            None => return false,
        },
        _ => return false,
    };
    semver_range(s)
}

/// node-semver's range grammar, strictly: `||` alternatives, each a hyphen range (`1.2.3 - 2.0.0`) or whitespace
/// separated comparators (`>=1.2.3 <2`, `^1.0.0`, `~1.2`, `1.x`, `*`, `=v1.2.3`; an operator may stand apart from its
/// version, `>= 1.2.3`). Versions may be partial or x-ranges; a full one may have a prerelease and build.
fn semver_range(s: &str) -> bool {
    const OPS: [&str; 8] = ["<=", ">=", "~>", "<", ">", "=", "~", "^"];
    s.split("||").all(|alt| {
        let toks: Vec<&str> = alt.split_whitespace().collect();
        if toks.is_empty() {
            return false;
        }
        if toks.len() == 3 && toks[1] == "-" {
            return semver_partial(toks[0]) && semver_partial(toks[2]);
        }
        let mut i = 0;
        while i < toks.len() {
            let t = toks[i];
            let rest = OPS.iter().find_map(|op| t.strip_prefix(op)).unwrap_or(t);
            if rest.is_empty() {
                // an operator alone: its version is the next token
                match toks.get(i + 1) {
                    Some(next) if semver_partial(next) => i += 2,
                    _ => return false,
                }
                continue;
            }
            if !semver_partial(rest) {
                return false;
            }
            i += 1;
        }
        true
    })
}

/// `v`? major(.minor(.patch(-prerelease)?(+build)?)?)?, each number `0` or without a leading zero, or `x` / `X` /
/// `*`; a prerelease or build only after a full numeric version.
fn semver_partial(t: &str) -> bool {
    let t = t.strip_prefix('v').unwrap_or(t);
    let (core, build) = match t.split_once('+') {
        Some((c, b)) => (c, Some(b)),
        None => (t, None),
    };
    let (core, pre) = match core.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (core, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let number = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && (p == "0" || !p.starts_with('0'));
    let x = |p: &str| matches!(p, "x" | "X" | "*");
    if parts.len() > 3 || !parts.iter().all(|p| number(p) || x(p)) {
        return false;
    }
    let idents = |s: &str| !s.is_empty() && s.split('.').all(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if pre.is_some() || build.is_some() {
        if parts.len() != 3 || !parts.iter().all(|p| number(p)) {
            return false;
        }
        if pre.is_some_and(|p| !idents(p)) || build.is_some_and(|b| !idents(b)) {
            return false;
        }
    }
    true
}

/// A dependency version value without its version when it's a plain one ([`plain_version`]): `"1.0.0"`, or a
/// policy's `{ version, resolveFromEnv }`. Anything else is kept, so changing it is a change.
fn mask_version(v: &mut Value) {
    if !plain_version(v) {
        return;
    }
    match v {
        Value::Object(o) => {
            o.insert("version".into(), json!("*"));
        }
        _ => *v = json!("*"),
    }
}

/// `{ dependencies: { name: version }, devDependencies, peerDependencies }` (a dependency-resolver config's policy, a
/// Version's overrides) with the plain versions masked.
fn mask_version_maps(m: Option<&mut Value>) {
    let Some(m) = m else { return };
    for field in POLICY_FIELDS {
        if let Some(map) = m.get_mut(field).and_then(Value::as_object_mut) {
            map.values_mut().for_each(mask_version);
        }
    }
}

/// An aspect entry as compared for a deps-only change: the builder's data (the build) left out, the
/// dependency-resolver's data mirror of the dependencies left out (its peer components are compared apart) and its
/// policies' plain versions masked.
fn normalized_ext(e: &Value) -> Value {
    let mut e = e.clone();
    match ext_id(&e).as_deref() {
        Some(BUILDER) => {
            if let Some(o) = e.as_object_mut() {
                o.shift_remove("data");
            }
        }
        Some(DEP_RESOLVER) => {
            mask_version_maps(e.get_mut("config").and_then(|c| c.get_mut("policy")));
            if let Some(d) = e.get_mut("data").and_then(Value::as_object_mut) {
                d.shift_remove("dependencies");
            }
            for p in e.get_mut("data").and_then(|d| d.get_mut("policy")).and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(value) = p.get_mut("value") {
                    mask_version(value);
                }
            }
        }
        _ => {}
    }
    e
}

/// The peer component dependencies (they live in the dependency-resolver's data only): `scope/name` → entry.
fn peer_components(v: &Value) -> BTreeMap<String, Value> {
    dr_entries(v)
        .into_iter()
        .filter(|e| e["__type"] == "component" && e["lifecycle"] == "peer")
        .map(|e| (format!("{}/{}", e["componentId"]["scope"].as_str().unwrap_or_default(), e["componentId"]["name"].as_str().unwrap_or_default()), e))
        .collect()
}

/// What main changed from `base` to `main` besides dependency versions (empty: nothing else). The net change counts,
/// not the snaps between them. Dependency versions are the component dependencies' versions (the same dependencies
/// otherwise), the package dependencies' versions (the same packages) and the dependency-resolver policies'
/// versions; everything else is a change: files, an aspect or env added, removed or at another version, any other
/// config or aspect data (the build's aside).
pub(crate) fn behind_reasons(base: &Value, main: &Value) -> Vec<String> {
    let mut why: Vec<String> = Vec::new();
    let null = Value::Null;
    let field = |v: &Value, k: &str| -> Value { v.get(k).cloned().unwrap_or(Value::Null) };
    // files: path → entry
    let files = |v: &Value| -> BTreeMap<String, Value> { v["files"].as_array().into_iter().flatten().map(|f| (f["relativePath"].as_str().unwrap_or_default().to_string(), f.clone())).collect() };
    let (bf, mf) = (files(base), files(main));
    let changed_files: BTreeSet<&String> = bf.keys().chain(mf.keys()).filter(|p| bf.get(*p) != mf.get(*p)).collect();
    if !changed_files.is_empty() {
        why.push(format!("files {}", changed_files.into_iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    // component dependencies: the same ones, but for their versions (and version ranges)
    for f in COMP_DEP_FIELDS {
        let deps = |v: &Value| -> BTreeMap<String, Value> {
            v[f].as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    let mut d = d.clone();
                    if let Some(id) = d["id"].as_object_mut() {
                        id.shift_remove("version");
                    }
                    if let Some(o) = d.as_object_mut() {
                        o.shift_remove("versionRange");
                    }
                    (dep_key(&d), d)
                })
                .collect()
        };
        let (bd, md) = (deps(base), deps(main));
        let mut keys: Vec<&String> = bd.keys().chain(md.keys()).filter(|k| bd.get(*k) != md.get(*k)).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            why.push(match (bd.contains_key(k), md.contains_key(k)) {
                (false, _) => format!("{f} {k} added"),
                (_, false) => format!("{f} {k} removed"),
                _ => format!("{f} {k} changed more than its version"),
            });
        }
    }
    // peer component dependencies (the dependency-resolver's data): the same ones, but for their versions
    let peers = |v: &Value| -> BTreeMap<String, Value> {
        peer_components(v)
            .into_iter()
            .map(|(k, mut e)| {
                if let Some(o) = e.as_object_mut() {
                    for f in ["id", "version", "versionRange"] {
                        o.shift_remove(f);
                    }
                }
                if let Some(c) = e.get_mut("componentId").and_then(Value::as_object_mut) {
                    c.shift_remove("version");
                }
                (k, e)
            })
            .collect()
    };
    let (bp, mp) = (peers(base), peers(main));
    let peer_keys: BTreeSet<&String> = bp.keys().chain(mp.keys()).filter(|k| bp.get(*k) != mp.get(*k)).collect();
    for k in peer_keys {
        why.push(match (bp.contains_key(k), mp.contains_key(k)) {
            (false, _) => format!("peer component {k} added"),
            (_, false) => format!("peer component {k} removed"),
            _ => format!("peer component {k} changed more than its version"),
        });
    }
    // package dependencies: the same packages, a plain version to a plain version
    for f in PKG_DEP_FIELDS {
        let pkgs = |v: &Value| -> BTreeMap<String, Value> { v[f].as_object().into_iter().flatten().map(|(n, x)| (n.clone(), x.clone())).collect() };
        let (bn, mn) = (pkgs(base), pkgs(main));
        for n in mn.keys().filter(|n| !bn.contains_key(*n)) {
            why.push(format!("{f} {n} added"));
        }
        for (n, b) in &bn {
            match mn.get(n) {
                None => why.push(format!("{f} {n} removed")),
                Some(m) if m != b && !(plain_version(b) && plain_version(m)) => why.push(format!("{f} {n} {} → {}", show(Some(b)), show(Some(m)))),
                _ => {}
            }
        }
    }
    // overrides (`deps set`): their plain versions are dependency versions
    let overrides = |v: &Value| -> Value {
        let mut o = field(v, "overrides");
        mask_version_maps(Some(&mut o));
        o
    };
    if overrides(base) != overrides(main) {
        why.push("overrides".into());
    }
    // aspects, by id
    let exts = |v: &Value| -> BTreeMap<String, Value> { v["extensions"].as_array().into_iter().flatten().map(|e| (ext_id(e).unwrap_or_default(), e.clone())).collect() };
    let (be, me) = (exts(base), exts(main));
    let mut ids: Vec<&String> = be.keys().chain(me.keys()).collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        let (Some(b), Some(m)) = (be.get(id), me.get(id)) else {
            why.push(format!("aspect {id} {}", if be.contains_key(id) { "removed" } else { "added" }));
            continue;
        };
        if ext_version(b) != ext_version(m) {
            why.push(format!("aspect {id} version {} → {}", ext_version(b).unwrap_or_else(|| "none".into()), ext_version(m).unwrap_or_else(|| "none".into())));
            continue;
        }
        let (nb, nm) = (normalized_ext(b), normalized_ext(m));
        if nb.get("config").unwrap_or(&null) != nm.get("config").unwrap_or(&null) {
            why.push(format!("aspect {id} config"));
        } else if nb.get("data").unwrap_or(&null) != nm.get("data").unwrap_or(&null) {
            why.push(format!("aspect {id} data"));
        } else if nb != nm {
            why.push(format!("aspect {id}"));
        }
    }
    // anything else
    let handled = |k: &str| DERIVED_FIELDS.contains(&k) || COMP_DEP_FIELDS.contains(&k) || PKG_DEP_FIELDS.contains(&k) || ["files", "extensions", "overrides"].contains(&k);
    let mut keys: Vec<&String> = base.as_object().into_iter().flatten().chain(main.as_object().into_iter().flatten()).map(|(k, _)| k).filter(|k| !handled(k)).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        if field(base, k) != field(main, k) {
            why.push(k.clone());
        }
    }
    why
}

/// A dependency version, 3-way: main's when only main changed it, else the lane's; both changed it differently:
/// none (refused). A dependency base or main doesn't have stays the lane's.
fn merge_dep_version(base: Option<&Value>, lane: &Value, main: Option<&Value>) -> std::result::Result<Option<Value>, ()> {
    let (Some(b), Some(m)) = (base, main) else { return Ok(None) };
    if m == b || m == lane {
        return Ok(None);
    }
    if lane == b {
        return Ok(Some(m.clone()));
    }
    Err(())
}

fn show(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => "none".into(),
    }
}

/// A Version without its resolved package tree (`dependenciesGraphRef`).
fn drop_dependencies_graph(v: &mut Value) {
    if let Some(o) = v.as_object_mut() {
        o.shift_remove("dependenciesGraphRef");
    }
}

/// A component dependency's version (at `version_path` in the entry) with its `versionRange`, compared as one.
fn comp_spec(e: &Value, version_path: &[&str]) -> Value {
    let version = version_path.iter().fold(e, |v, k| &v[*k]).clone();
    json!({ "version": version, "range": e.get("versionRange").cloned().unwrap_or(Value::Null) })
}

/// `versionRange` set to `range`, or left out when it's null.
fn set_range(e: &mut Value, range: &Value) {
    if range.is_null() {
        if let Some(o) = e.as_object_mut() {
            o.shift_remove("versionRange");
        }
    } else {
        e["versionRange"] = range.clone();
    }
}

/// A [`comp_spec`] as a conflict shows it: the version, and its range when it has one.
fn show_spec(s: Option<&Value>) -> String {
    match s {
        None => "none".into(),
        Some(s) if s["range"].is_null() => show(Some(&s["version"])),
        Some(s) => format!("{} (range {})", show(Some(&s["version"])), show(Some(&s["range"]))),
    }
}

/// The merge snap's Version (before its new fields) of a component main moved past on dependency versions only: the
/// lane head's, with the dependency versions main bumped since `base` and the lane didn't - component and package
/// dependencies and the dependency-resolver policies - and the dependency-resolver data following them. A dependency
/// on a component the merge moves (`merge_set`) is left for its new head. Both sides changed a dependency
/// differently: the conflicts (`<dependency>: base <v>, lane <v>, main <v>`).
fn deps_only_merged_value(base: &Version, main: &Version, lane: &Version, merge_set: &HashSet<String>) -> std::result::Result<Value, Vec<String>> {
    let mut v = lane.value.clone();
    let mut conflicts: Vec<String> = Vec::new();
    // the component dependencies whose spec was taken from main: key → its range (the DR data follows it)
    let mut taken_ranges: BTreeMap<String, Value> = BTreeMap::new();
    let comp_entry = |val: &Value, key: &str| -> Option<Value> { COMP_DEP_FIELDS.iter().flat_map(|f| val[*f].as_array().cloned().unwrap_or_default()).find(|d| dep_key(d) == key) };
    for f in COMP_DEP_FIELDS {
        for d in v.get_mut(f).and_then(Value::as_array_mut).into_iter().flatten() {
            let k = dep_key(d);
            if merge_set.contains(&k) {
                continue;
            }
            // (a version and its range are one spec: main's range change alone is taken too, and both sides
            // changing either refuses)
            let (b, m) = (comp_entry(&base.value, &k).map(|e| comp_spec(&e, &["id", "version"])), comp_entry(&main.value, &k).map(|e| comp_spec(&e, &["id", "version"])));
            let lane_spec = comp_spec(d, &["id", "version"]);
            match merge_dep_version(b.as_ref(), &lane_spec, m.as_ref()) {
                Ok(Some(spec)) => {
                    d["id"]["version"] = spec["version"].clone();
                    set_range(d, &spec["range"]);
                    taken_ranges.insert(k, spec["range"].clone());
                }
                Ok(None) => {}
                Err(()) => conflicts.push(format!("{k}: base {}, lane {}, main {}", show_spec(b.as_ref()), show_spec(Some(&lane_spec)), show_spec(m.as_ref()))),
            }
        }
    }
    // (by name and lifecycle field: a package can be in two - dev and peer - at different versions; by name alone when
    // the base doesn't have it in that field, the lane having moved it)
    let pkg_version = |val: &Value, field: Option<&str>, name: &str| -> Option<Value> {
        match field {
            Some(f) => val[f].get(name).cloned(),
            None => PKG_DEP_FIELDS.iter().find_map(|f| val[*f].get(name).cloned()),
        }
    };
    for f in PKG_DEP_FIELDS {
        for (name, ver) in v.get_mut(f).and_then(Value::as_object_mut).into_iter().flatten() {
            let field = base.value[f].get(name.as_str()).is_some().then_some(f);
            let (b, m) = (pkg_version(&base.value, field, name), pkg_version(&main.value, field, name));
            match merge_dep_version(b.as_ref(), ver, m.as_ref()) {
                Ok(Some(x)) => *ver = x,
                Ok(None) => {}
                Err(()) => conflicts.push(format!("{name}: base {}, lane {}, main {}", show(b.as_ref()), show(Some(ver)), show(m.as_ref()))),
            }
        }
    }
    // name → version maps: the overrides (`deps set`), a dependency-resolver config's policy
    let merge_version_maps = |lane_maps: Option<&mut Value>, base_maps: &Value, main_maps: &Value, label: &str, conflicts: &mut Vec<String>| {
        let Some(lane_maps) = lane_maps else { return };
        for f in POLICY_FIELDS {
            for (name, ver) in lane_maps.get_mut(f).and_then(Value::as_object_mut).into_iter().flatten() {
                let (b, m) = (base_maps.get(f).and_then(|x| x.get(name)), main_maps.get(f).and_then(|x| x.get(name)));
                match merge_dep_version(b, ver, m) {
                    Ok(Some(x)) => *ver = x,
                    Ok(None) => {}
                    Err(()) => conflicts.push(format!("{name} ({f} {label}): base {}, lane {}, main {}", show(b), show(Some(ver)), show(m))),
                }
            }
        }
    };
    let null = Value::Null;
    merge_version_maps(v.get_mut("overrides"), base.value.get("overrides").unwrap_or(&null), main.value.get("overrides").unwrap_or(&null), "overrides", &mut conflicts);
    // the dependency-resolver: its config's policy, its data's policy entries and peer components
    let (bdr, mdr) = (ext_of(&base.value, DEP_RESOLVER).cloned().unwrap_or(Value::Null), ext_of(&main.value, DEP_RESOLVER).cloned().unwrap_or(Value::Null));
    let (bpeers, mpeers) = (peer_components(&base.value), peer_components(&main.value));
    if let Some(e) = v.get_mut("extensions").and_then(Value::as_array_mut).and_then(|a| a.iter_mut().find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))) {
        let policy_of = |dr: &Value| dr.get("config").and_then(|c| c.get("policy")).cloned().unwrap_or(Value::Null);
        merge_version_maps(e.get_mut("config").and_then(|c| c.get_mut("policy")), &policy_of(&bdr), &policy_of(&mdr), "policy", &mut conflicts);
        let entry_version = |dr: &Value, p: &Value| -> Option<Value> {
            dr["data"]["policy"].as_array().and_then(|a| a.iter().find(|x| x["dependencyId"] == p["dependencyId"] && x["lifecycleType"] == p["lifecycleType"])).and_then(|x| x["value"].get("version").cloned())
        };
        for p in e.get_mut("data").and_then(|d| d.get_mut("policy")).and_then(Value::as_array_mut).into_iter().flatten() {
            let Some(lane_ver) = p.get("value").and_then(|x| x.get("version")).cloned() else { continue };
            let (b, m) = (entry_version(&bdr, p), entry_version(&mdr, p));
            match merge_dep_version(b.as_ref(), &lane_ver, m.as_ref()) {
                Ok(Some(x)) => p["value"]["version"] = x,
                Ok(None) => {}
                Err(()) => conflicts.push(format!("{} (policy): base {}, lane {}, main {}", show(Some(&p["dependencyId"])), show(b.as_ref()), show(Some(&lane_ver)), show(m.as_ref()))),
            }
        }
        for d in e.get_mut("data").and_then(|d| d.get_mut("dependencies")).and_then(Value::as_array_mut).into_iter().flatten() {
            if d["__type"] != "component" || d["lifecycle"] != "peer" {
                continue;
            }
            let k = format!("{}/{}", d["componentId"]["scope"].as_str().unwrap_or_default(), d["componentId"]["name"].as_str().unwrap_or_default());
            if merge_set.contains(&k) {
                continue;
            }
            let spec = |x: &Value| comp_spec(x, &["componentId", "version"]);
            let (b, m) = (bpeers.get(&k).map(spec), mpeers.get(&k).map(spec));
            let lane_spec = spec(d);
            match merge_dep_version(b.as_ref(), &lane_spec, m.as_ref()) {
                Ok(Some(s)) => {
                    let x = s["version"].clone();
                    d["componentId"]["version"] = x.clone();
                    d["version"] = x.clone();
                    if let Some(s) = x.as_str() {
                        d["id"] = json!(format!("{k}@{s}"));
                    }
                    set_range(d, &s["range"]);
                }
                Ok(None) => {}
                Err(()) => conflicts.push(format!("{k} (peer): base {}, lane {}, main {}", show_spec(b.as_ref()), show_spec(Some(&lane_spec)), show_spec(m.as_ref()))),
            }
        }
    }
    if !conflicts.is_empty() {
        conflicts.sort();
        conflicts.dedup();
        return Err(conflicts);
    }
    // the lane head's resolved package tree is of its own dependencies, not the merged ones: a snap made in a scope
    // has none (the tree comes from a workspace's install, as legacy's scope snaps)
    drop_dependencies_graph(&mut v);
    rebuild_dr_data(&mut v, main);
    // (rebuild_dr_data sets the DR data's component versions, not their ranges)
    if !taken_ranges.is_empty() {
        for e in v["extensions"].as_array_mut().into_iter().flatten().filter(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER)) {
            for d in e.get_mut("data").and_then(|d| d.get_mut("dependencies")).and_then(Value::as_array_mut).into_iter().flatten() {
                if d["__type"] != "component" || d["lifecycle"] == "peer" {
                    continue;
                }
                let k = format!("{}/{}", d["componentId"]["scope"].as_str().unwrap_or_default(), d["componentId"]["name"].as_str().unwrap_or_default());
                if let Some(r) = taken_ranges.get(&k) {
                    set_range(d, r);
                }
            }
        }
    }
    Ok(v)
}

struct MainSnapContext<'a> {
    scope_dir: &'a Path,
    remote: &'a Remote,
    /// the components the merge moved main's heads of, to the lane's heads
    moved: &'a [(ComponentId, String)],
    other_lane: &'a LaneId,
    message: Option<&'a str>,
    build: bool,
    partial: bool,
    who: &'a crate::global_config::Identity,
}

/// The deps-only merge snaps on main (parents main's head and the lane's), and the components the merge moved that
/// depend on them, directly or through each other, snapped along (`bump dependencies versions`) so main has one
/// version of each in the graph. With `build`, built before anything is saved, as the lane merge snaps.
/// The components the merge moves (`moved`: id, lane head) that depend on a deps-only merge snap (`merged_ids`),
/// directly or through other moved ones - snapped along ("bump dependencies versions") - at their lane heads.
fn deps_only_auto_snaps(repo: &Repository, remote: &Remote, moved: &[(ComponentId, String)], other_lane: &LaneId, merged_ids: &[ComponentId]) -> Result<Vec<(ComponentId, String, Version)>> {
    let mut candidates: Vec<(ComponentId, String, Version)> = Vec::new();
    for (id, head) in moved {
        let v = ensure_version(repo, remote, id, head, Some(other_lane))?;
        if !is_removed(&v) {
            candidates.push((id.clone(), head.clone(), v));
        }
    }
    // (a peer component dependency is in the dependency-resolver's data only)
    let deps_of = |v: &Version| -> Vec<ComponentId> {
        let mut out: Vec<ComponentId> = ["dependencies", "devDependencies", "peerDependencies"].iter().flat_map(|f| v.value[*f].as_array().cloned().unwrap_or_default()).map(|d| ComponentId::parse_scoped(&dep_key(&d)).0).collect();
        out.extend(peer_components(&v.value).into_keys().map(|k| ComponentId::parse_scoped(&k).0));
        out
    };
    let triggered = |start: &ComponentId| -> bool {
        let mut seen: HashSet<ComponentId> = HashSet::new();
        let mut stack: Vec<ComponentId> = vec![start.clone()];
        while let Some(x) = stack.pop() {
            if !seen.insert(x.clone()) {
                continue;
            }
            if x != *start && merged_ids.contains(&x) {
                return true;
            }
            if let Some((_, _, v)) = candidates.iter().find(|(c, _, _)| *c == x) {
                stack.extend(deps_of(v));
            }
        }
        false
    };
    let auto_ids: Vec<ComponentId> = candidates.iter().filter(|(id, _, _)| triggered(id)).map(|(id, _, _)| id.clone()).collect();
    Ok(candidates.into_iter().filter(|(id, _, _)| auto_ids.contains(id)).collect())
}

/// The schema of `v`'s recorded dependency graph (`dependenciesGraphRef`), as this scope has it: `bitx/1` for a
/// language component's (a crate's Cargo.toml, a Java module's, a Python package's), `2.0` (or legacy's earlier
/// `1.0`) for an npm tree; None without one; `?` when it can't be read (see [`prefetch_graphs`]).
fn graph_schema(repo: &Repository, v: &Value) -> Option<String> {
    let r = v["dependenciesGraphRef"].as_str()?;
    let g = repo.load(r).ok().flatten().and_then(|o| o.json_value().ok());
    Some(g.and_then(|g| g["schemaVersion"].as_str().map(String::from)).unwrap_or_else(|| "?".into()))
}

/// The dependency graphs of `versions` (each with the lane to fetch it from, None: main) this scope doesn't have,
/// fetched at once: one request per scope and lane.
fn prefetch_graphs(repo: &Repository, remote: &Remote, versions: &[(&ComponentId, &Value, Option<&LaneId>)]) {
    let mut missing: BTreeMap<(String, Option<String>), Vec<String>> = BTreeMap::new();
    for (id, v, lane) in versions {
        if let Some(r) = v["dependenciesGraphRef"].as_str().filter(|r| !repo.has(r)) {
            let hashes = missing.entry((id.scope.clone(), lane.map(|l| l.to_string()))).or_default();
            if !hashes.iter().any(|h| h == r) {
                hashes.push(r.to_string());
            }
        }
    }
    for ((scope, lane), hashes) in missing {
        let _ = crate::import::fetch_objects_into(repo, remote, &scope, lane.as_deref(), &hashes);
    }
}

/// Why a deps-only merge snap (or a snap along) of a version can't be made here: its recorded dependency graph is a
/// bitx one (`bitx/…`: a language component's - a crate's Cargo.toml lives in it), which only a workspace can build.
/// Any other graph is an npm tree (`2.0`, legacy's `1.0` before it), dropped from the snap. A graph that can't be read
/// refuses only a core env's component (whose graph is a bitx one); an npm component's is dropped all the same.
fn unrebuildable_graph(repo: &Repository, v: &Value) -> Option<String> {
    let schema = graph_schema(repo, v)?;
    if schema.starts_with("bitx/") {
        return Some(format!("its dependency graph ({schema}) can't be rebuilt in a scope"));
    }
    let core_env = crate::models::env_of(v).is_some_and(|e| crate::core_envs::descriptor_of(&e).is_some());
    (schema == "?" && core_env).then(|| "its dependency graph couldn't be read".to_string())
}

fn snap_deps_only_into_main(repo: &Repository, ctx: &MainSnapContext, deps_only: &[DepsOnly], undo: &mut crate::from_scope::Undo) -> Result<Snapped> {
    let tag_or = |id: &ComponentId, h: &str| ModelComponent::load(repo, id).ok().flatten().and_then(|m| m.tag_of(h)).unwrap_or_else(|| h.to_string());
    let batch_id = uuid::Uuid::new_v4().to_string();
    let date = bitx_time::now_ms();
    let (user, email) = (ctx.who.username.as_deref(), ctx.who.email.as_deref());
    let mut planned: Vec<crate::from_scope::Planned> = Vec::new();
    for d in deps_only {
        let mut v = d.value.clone();
        // not built: the builder's data is what the build will run (legacy setUnbuiltBuilderData)
        for e in v["extensions"].as_array_mut().into_iter().flatten() {
            if ext_id(e).as_deref() == Some(BUILDER) {
                let planned_tasks = crate::snap::planned_tasks(repo, &e["data"]);
                e["data"] = json!({ "plannedTasks": planned_tasks });
            }
        }
        let message = ctx.message.filter(|m| !m.is_empty()).map(String::from).unwrap_or_else(|| format!("merge {}", ctx.other_lane));
        crate::from_scope::new_version_fields(&mut v, &d.id, crate::from_scope::log_entry(&message, &date, user, email), &d.current, None, Some(&batch_id));
        if let Some(ps) = v["parents"].as_array_mut() {
            ps.push(json!(d.other));
        }
        let model = ModelComponent::load(repo, &d.id)?.ok_or_else(|| anyhow!("component \"{}\" was not found", d.id))?;
        let hash = crate::hash::random_hash();
        planned.push(crate::from_scope::Planned { id: d.id.clone(), model, base_hash: d.current.clone(), base: Version { hash: d.cur.hash.clone(), value: d.cur.value.clone() }, name: hash.clone(), tag: None, hash, value: v, changed: Vec::new(), parent: d.current.clone() });
    }
    let merged_ids: Vec<ComponentId> = planned.iter().map(|p| p.id.clone()).collect();
    for (id, head, base) in deps_only_auto_snaps(repo, ctx.remote, ctx.moved, ctx.other_lane, &merged_ids)? {
        let mut v = base.value.clone();
        // (its dependencies move to the merge snaps: the lane head's package tree isn't theirs)
        drop_dependencies_graph(&mut v);
        // (as the lane merge's: no planned tasks of its own)
        for e in v["extensions"].as_array_mut().into_iter().flatten() {
            if ext_id(e).as_deref() == Some(BUILDER) {
                e["data"] = json!({});
            }
        }
        let message = match ctx.message.filter(|m| !m.is_empty()) {
            Some(m) => format!("{m} (bump dependencies versions)"),
            None => "bump dependencies versions".to_string(),
        };
        crate::from_scope::new_version_fields(&mut v, &id, crate::from_scope::log_entry(&message, &date, user, email), &head, None, Some(&batch_id));
        let model = ModelComponent::load(repo, &id)?.ok_or_else(|| anyhow!("component \"{id}\" was not found"))?;
        let hash = crate::hash::random_hash();
        planned.push(crate::from_scope::Planned { id, model, base_hash: head.clone(), base, name: hash.clone(), tag: None, hash, value: v, changed: Vec::new(), parent: head });
    }
    // the merge-set's versions: the moved components at the lane's heads, the snapped ones at their new snaps
    let mut batch: Vec<(ComponentId, String)> = planned.iter().map(|p| (p.id.clone(), p.hash.clone())).collect();
    for (id, head) in ctx.moved {
        if !batch.iter().any(|(b, _)| b == id) {
            batch.push((id.clone(), tag_or(id, head)));
        }
    }
    for p in planned.iter_mut() {
        crate::from_scope::apply_dep_versions(&mut p.value, &p.id, &batch)?;
    }
    let edges = crate::from_scope::flatten(repo, &mut planned)?;
    // (the caller puts back everything the merge wrote, this too, when this fails)
    crate::from_scope::write_versions(repo, &planned, edges, None, false, undo)?;
    if ctx.build {
        let r = crate::from_scope::build(ctx.scope_dir, ctx.remote, &planned, ctx.partial)?;
        if r.build_status != crate::sign::SUCCEED && !ctx.partial {
            bail!("{}", r.error.unwrap_or_else(|| "the build of the merge snaps failed".into()));
        }
    }
    let auto = planned.iter().filter(|p| !merged_ids.contains(&p.id)).map(|p| (p.id.clone(), p.hash.clone())).collect();
    let merged = planned.iter().filter(|p| merged_ids.contains(&p.id)).map(|p| (p.id.clone(), p.hash.clone())).collect();
    Ok(Snapped { merged, auto })
}


/// legacy getImportsOfMerge: the packages the merged files import (name → runtime/dev, by legacy's dev files), and
/// the ones each side's files import. None when a file can't be parsed (legacy leaves the dependencies uncorrected).
struct Imports {
    merged: Vec<(String, &'static str)>,
    sides: HashSet<String>,
    /// legacy withPolicyOfMerge: packages the merged policy ignores or forces
    of_policy: HashSet<String>,
}

fn imported_packages(files: &[(String, Vec<u8>)], is_dev: &dyn Fn(&str) -> bool) -> Option<Vec<(String, &'static str)>> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for (path, content) in files {
        let src = String::from_utf8_lossy(content);
        let ext = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        let specs = crate::deps::scan_file(path, &src).unwrap_or_default();
        let style = ["css", "scss", "sass", "less", "styl"].contains(&ext.as_str());
        let kind = if is_dev(path) { "dev" } else { "runtime" };
        for spec in specs {
            if style && !spec.starts_with('~') {
                continue;
            }
            if spec.starts_with('.') || spec.starts_with('/') || spec.starts_with('#') || spec.contains('!') || spec.starts_with("http:") || spec.starts_with("https:") || crate::deps::is_builtin(&spec) {
                continue;
            }
            let name = crate::deps::package_name(spec.trim_start_matches('~')).to_string();
            if name.is_empty() {
                continue;
            }
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some((_, t)) if *t == "runtime" => {}
                Some((_, t)) => *t = kind,
                None => out.push((name, kind)),
            }
        }
    }
    Some(out)
}

fn file_contents(repo: &Repository, files: &[Value]) -> Vec<(String, Vec<u8>)> {
    files.iter().filter_map(|f| Some((f["relativePath"].as_str()?.to_string(), repo.load(f["file"].as_str()?).ok().flatten()?.body))).collect()
}

/// legacy's dev files of a component: its dev-files data (the files, and each aspect's patterns)
fn dev_file_matcher(v: &Value) -> impl Fn(&str) -> bool {
    let data = v["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some("teambit.component/dev-files")).map(|e| e["data"].clone()).unwrap_or(Value::Null);
    let files: HashSet<String> = data["devFiles"].as_object().into_iter().flatten().flat_map(|(_, l)| l.as_array().cloned().unwrap_or_default()).filter_map(|x| x.as_str().map(String::from)).collect();
    let patterns: Vec<(Vec<globset::GlobMatcher>, Vec<globset::GlobMatcher>)> = data["devPatterns"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(_, l)| {
            let all: Vec<String> = l.as_array().cloned().unwrap_or_default().into_iter().filter_map(|x| x.as_str().map(String::from)).collect();
            let m = |p: &str| globset::GlobBuilder::new(p).literal_separator(false).build().ok().map(|g| g.compile_matcher());
            (all.iter().filter(|p| !p.starts_with('!')).filter_map(|p| m(p)).collect(), all.iter().filter_map(|p| p.strip_prefix('!')).filter_map(m).collect())
        })
        .collect();
    move |p: &str| files.contains(p) || patterns.iter().any(|(inc, exc)| inc.iter().any(|g| g.is_match(p)) && !exc.iter().any(|g| g.is_match(p)))
}

fn policy_sets(v: &Version) -> (HashSet<String>, HashSet<String>) {
    let policy: Vec<Value> = v.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER)).and_then(|e| e["data"]["policy"].as_array().cloned()).unwrap_or_default();
    let ignored = |e: &Value| e["value"]["version"] == "-";
    let names = |f: &dyn Fn(&Value) -> bool| policy.iter().filter(|e| f(e)).filter_map(|e| e["dependencyId"].as_str().map(String::from)).collect::<HashSet<String>>();
    (names(&|e| ignored(e)), names(&|e| e["force"] == true && !ignored(e)))
}

fn imports_of_merge(repo: &Repository, d: &Diverged, merged_files: &[Value]) -> Option<Imports> {
    let is_dev = dev_file_matcher(&d.cur.value);
    let merged = imported_packages(&file_contents(repo, merged_files), &is_dev)?;
    let mut sides: HashSet<String> = HashSet::new();
    for v in [&d.base, &d.cur, &d.oth] {
        let files: Vec<Value> = v.value["files"].as_array().cloned().unwrap_or_default();
        sides.extend(imported_packages(&file_contents(repo, &files), &|_| false)?.into_iter().map(|(n, _)| n));
    }
    let (bp, cp, op) = (policy_sets(&d.base), policy_sets(&d.cur), policy_sets(&d.oth));
    let set_on_merge = |b: bool, c: bool, o: bool| merge_value(Some(&b), Some(&c), Some(&o), &|x: &bool, y: &bool| x == y).unwrap_or(false);
    let all: HashSet<String> = bp.0.iter().chain(&bp.1).chain(&cp.0).chain(&cp.1).chain(&op.0).chain(&op.1).cloned().collect();
    let of_policy = all.into_iter().filter(|n| set_on_merge(bp.0.contains(n), cp.0.contains(n), op.0.contains(n)) || set_on_merge(bp.1.contains(n), cp.1.contains(n), op.1.contains(n))).collect();
    Some(Imports { merged, sides, of_policy })
}

/// "@types/foo" → "foo", "@types/scope__foo" → "@scope/foo"
fn typed_package_name(name: &str) -> Option<String> {
    let typed = name.strip_prefix("@types/")?;
    Some(match typed.split_once("__") {
        Some((s, n)) => format!("@{s}/{n}"),
        None => typed.to_string(),
    })
}

fn types_package_name(name: &str) -> String {
    match name.strip_prefix('@').and_then(|r| r.split_once('/')) {
        Some((s, n)) => format!("@types/{s}__{n}"),
        None => format!("@types/{name}"),
    }
}

/// legacy applyImports: the dependencies that come from imports follow the merged files (`entries`: (key, field,
/// value) in order; `sides`: other, current and base, to take a dependency from when the 3-way merge dropped it).
fn apply_imports(entries: Vec<(String, String, Value)>, sides: [&Vec<(String, String, Value)>; 3], name_of: &dyn Fn(&str, &Value) -> Option<String>, fields: [&str; 3], imports: &Imports) -> Vec<(String, String, Value)> {
    let merged_get = |n: &str| imports.merged.iter().find(|(x, _)| x == n).map(|(_, t)| *t);
    let imported_name = |n: &str| typed_package_name(n).unwrap_or_else(|| n.to_string());
    let from_imports = |n: &str| merged_get(&imported_name(n)).is_some() || imports.sides.contains(&imported_name(n));
    let with_field = |mut e: (String, String, Value), n: &str| {
        if let Some(t) = merged_get(n) {
            if e.1 != fields[2] {
                e.1 = (if t == "dev" { fields[1] } else { fields[0] }).to_string();
            }
        }
        e
    };
    let mut out = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    for e in entries {
        let Some(name) = name_of(&e.0, &e.2) else {
            out.push(e);
            continue;
        };
        if imports.of_policy.contains(&name) {
            out.push(e);
            continue;
        }
        if from_imports(&name) && merged_get(&imported_name(&name)).is_none() {
            continue;
        }
        names.insert(name.clone());
        out.push(with_field(e, &name));
    }
    let imported: Vec<String> = imports.merged.iter().flat_map(|(n, _)| [n.clone(), types_package_name(n)]).collect();
    for name in imported {
        if names.contains(&name) || imports.of_policy.contains(&name) {
            continue;
        }
        let Some(from_side) = sides.iter().find_map(|s| s.iter().find(|(k, _, v)| name_of(k, v).as_deref() == Some(name.as_str())).cloned()) else { continue };
        names.insert(name.clone());
        out.push(with_field(from_side, &name));
    }
    out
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

    fn version_with(dep_version: &str, pkg_version: &str, file: &str) -> Value {
        json!({
            "files": [{ "relativePath": "index.ts", "file": file, "name": "index.ts", "test": false }],
            "mainFile": "index.ts",
            "log": { "message": "x" },
            "parents": ["p"],
            "dependencies": [{ "id": { "scope": "s", "name": "dep", "version": dep_version }, "relativePaths": [], "packageName": "@s/dep" }],
            "packageDependencies": { "lodash": pkg_version },
            "extensions": [
                { "name": DEP_RESOLVER, "config": { "policy": { "dependencies": { "lodash": pkg_version } } }, "data": {
                    "dependencies": [{ "__type": "component", "componentId": { "scope": "s", "name": "dep", "version": dep_version }, "version": dep_version, "id": format!("s/dep@{dep_version}"), "lifecycle": "runtime", "packageName": "@s/dep" }],
                    "policy": [{ "dependencyId": "lodash", "lifecycleType": "runtime", "value": { "version": pkg_version } }]
                } },
                { "name": BUILDER, "config": {}, "data": { "pipeline": [dep_version] } },
                { "extensionId": { "scope": "s", "name": "my-env", "version": "1.0.0" }, "config": {}, "data": {} }
            ]
        })
    }

    #[test]
    fn behind_on_dependency_versions_only() {
        let base = version_with("0.0.1", "1.0.0", "f1");
        // component, package and policy versions, the builder's data, the derived fields: nothing else changed
        let mut main = version_with("0.0.2", "1.1.0", "f1");
        main["log"] = json!({ "message": "bump" });
        main["parents"] = json!(["q"]);
        assert_eq!(behind_reasons(&base, &main), Vec::<String>::new());
        // a file
        let main = version_with("0.0.2", "1.0.0", "f2");
        assert_eq!(behind_reasons(&base, &main), ["files index.ts"]);
        // an env bump
        let mut main = version_with("0.0.1", "1.0.0", "f1");
        main["extensions"][2]["extensionId"]["version"] = json!("2.0.0");
        assert_eq!(behind_reasons(&base, &main), ["aspect s/my-env version 1.0.0 → 2.0.0"]);
        // a dependency added, a package removed, other config
        let mut main = version_with("0.0.1", "1.0.0", "f1");
        main["dependencies"].as_array_mut().unwrap().push(json!({ "id": { "scope": "s", "name": "other", "version": "1.0.0" } }));
        main["packageDependencies"] = json!({});
        main["extensions"][2]["config"] = json!({ "a": 1 });
        main["overrides"] = json!({ "x": 1 });
        assert_eq!(behind_reasons(&base, &main), ["dependencies s/other added", "packageDependencies lodash removed", "overrides", "aspect s/my-env config"]);
    }

    #[test]
    fn deps_only_merge_takes_mains_versions_the_lane_did_not_change() {
        let base = Version { hash: "b".into(), value: version_with("0.0.1", "1.0.0", "f1") };
        let main = Version { hash: "m".into(), value: version_with("0.0.2", "1.1.0", "f1") };
        // the lane changed the file only
        let lane = Version { hash: "l".into(), value: version_with("0.0.1", "1.0.0", "f-lane") };
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        assert_eq!(v["files"][0]["file"], "f-lane");
        assert_eq!(v["dependencies"][0]["id"]["version"], "0.0.2");
        assert_eq!(v["packageDependencies"]["lodash"], "1.1.0");
        let dr = ext_of(&v, DEP_RESOLVER).unwrap();
        assert_eq!(dr["config"]["policy"]["dependencies"]["lodash"], "1.1.0");
        assert_eq!(dr["data"]["policy"][0]["value"]["version"], "1.1.0");
        assert_eq!(dr["data"]["dependencies"][0]["version"], "0.0.2");
        // both changed the component dependency: refused; a merged component's version isn't compared
        let lane = Version { hash: "l".into(), value: version_with("0.0.3", "1.0.0", "f-lane") };
        assert_eq!(deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap_err(), ["s/dep: base 0.0.1, lane 0.0.3, main 0.0.2"]);
        let merge_set: HashSet<String> = ["s/dep".to_string()].into();
        assert_eq!(deps_only_merged_value(&base, &main, &lane, &merge_set).unwrap()["dependencies"][0]["id"]["version"], "0.0.3");
        // the same change on both sides isn't a conflict
        let lane = Version { hash: "l".into(), value: version_with("0.0.2", "1.1.0", "f-lane") };
        assert!(deps_only_merged_value(&base, &main, &lane, &HashSet::new()).is_ok());
    }

    // verify-267
    #[test]
    fn v267_package_value_swapped_for_an_alias_is_a_real_change() {
        let base = version_with("0.0.1", "1.0.0", "f1");
        let mut main = version_with("0.0.1", "npm:evil-lodash@9.9.9", "f1");
        main["log"] = json!({ "message": "bump" });
        let why = behind_reasons(&base, &main);
        assert!(why.contains(&"packageDependencies lodash 1.0.0 → npm:evil-lodash@9.9.9".to_string()), "{why:?}");
        assert!(why.contains(&format!("aspect {DEP_RESOLVER} config")), "{why:?}");
        // a URL, a file, git, workspace protocol, a dist-tag: not versions either; a range is
        for other in ["https://example.com/lodash.tgz", "file:../lodash", "git+https://example.com/l.git", "workspace:*", "latest"] {
            assert!(!behind_reasons(&base, &version_with("0.0.1", other, "f1")).is_empty(), "{other}");
        }
        for range in ["^1.1.0", "~1.0.1", ">=1.0.0 <2.0.0", "1.x"] {
            assert_eq!(behind_reasons(&base, &version_with("0.0.1", range, "f1")), Vec::<String>::new(), "{range}");
        }
    }

    #[test]
    fn v267_overrides_and_peer_components_merge_3_way() {
        let mut b = version_with("0.0.1", "1.0.0", "f1");
        let mut m = version_with("0.0.1", "1.0.0", "f1");
        let mut l = version_with("0.0.1", "1.0.0", "f-lane");
        let peer = |ver: &str| json!({ "id": format!("s/peer@{ver}"), "version": ver, "__type": "component", "lifecycle": "peer", "componentId": { "scope": "s", "name": "peer", "version": ver }, "isExtension": false, "packageName": "@s/peer" });
        for (v, o, p) in [(&mut b, "1.0.0", "0.0.1"), (&mut m, "1.1.0", "0.0.2"), (&mut l, "1.0.0", "0.0.1")] {
            v["overrides"] = json!({ "dependencies": { "lodash": o } });
            v["extensions"][0]["data"]["dependencies"].as_array_mut().unwrap().push(peer(p));
        }
        assert_eq!(behind_reasons(&b, &m), Vec::<String>::new());
        let (base, main) = (Version { hash: "b".into(), value: b.clone() }, Version { hash: "m".into(), value: m.clone() });
        let v = deps_only_merged_value(&base, &main, &Version { hash: "l".into(), value: l.clone() }, &HashSet::new()).unwrap();
        assert_eq!(v["overrides"]["dependencies"]["lodash"], "1.1.0");
        let p = peer_components(&v);
        assert_eq!(p["s/peer"]["version"], "0.0.2");
        assert_eq!(p["s/peer"]["id"], "s/peer@0.0.2");
        // both changed the peer: refused
        l["extensions"][0]["data"]["dependencies"].as_array_mut().unwrap().pop();
        l["extensions"][0]["data"]["dependencies"].as_array_mut().unwrap().push(peer("0.0.3"));
        assert_eq!(deps_only_merged_value(&base, &main, &Version { hash: "l".into(), value: l }, &HashSet::new()).unwrap_err(), ["s/peer (peer): base 0.0.1, lane 0.0.3, main 0.0.2"]);
        // a peer added on main is a change
        let mut m2 = m.clone();
        m2["extensions"][0]["data"]["dependencies"].as_array_mut().unwrap().push(json!({ "__type": "component", "lifecycle": "peer", "componentId": { "scope": "s", "name": "other", "version": "1.0.0" } }));
        assert_eq!(behind_reasons(&b, &m2), ["peer component s/other added"]);
    }

    #[test]
    fn v267_merge_value_leaves_the_dr_config_untouched_when_it_has_no_policy() {
        let mut b = version_with("0.0.1", "1.0.0", "f1");
        let mut m = version_with("0.0.2", "1.0.0", "f1");
        let mut l = version_with("0.0.1", "1.0.0", "f-lane");
        for v in [&mut b, &mut m, &mut l] {
            v["extensions"][0]["config"] = json!({});
        }
        let (base, main, lane) = (Version { hash: "b".into(), value: b }, Version { hash: "m".into(), value: m }, Version { hash: "l".into(), value: l });
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        assert_eq!(ext_of(&v, DEP_RESOLVER).unwrap()["config"], json!({}), "{}", ext_of(&v, DEP_RESOLVER).unwrap()["config"]);
    }

    #[test]
    fn v267r_plain_version_probe() {
        let accepted = [
            "v1.2.3", "=1.2.3", "=v1.2.3", " 1.2.3 ", "1.2.3\t", "\t^1.0.0", "1.0.0-beta.1", "1.0.0-rc-1+build.5", "1.2.3+build", "1.2.3 - 2.0.0", "*", "x", "1.x", "1.2.X", "1", "1.2",
            "^1.0.0", "~1.2", "~>1.2.3", ">=1.2.3 <2.0.0", ">= 1.2.3", "<=2", "^1.0.0 || ^2.0.0", "1.2.3\n",
        ];
        for p in accepted {
            assert!(plain_version(&json!(p)), "{p:?} should be a version or range");
        }
        let rejected = [
            "vnext", "x-evil", "Xyz", "v", "=", "1abc", "^1.0.0 || evil", "1.2.3 || npm:x", "next", "latest", "", " ", "01.2.3", "1.2.3.4", "1.x-beta", "1.2-beta", "1.2.3-", "1.2.3+", "1.2.3-beta..1", "||", "1.2.3 ||",
            "npm:lodash@1", "file:../x", "git+https://e.com/x.git", "workspace:*", "https://e.com/x.tgz", "1.2.3 - ", ">=",
        ];
        for p in rejected {
            assert!(!plain_version(&json!(p)), "{p:?} isn't a version or range");
        }
        let base = version_with("0.0.1", "1.0.0", "f1");
        for p in ["vnext", "x-evil", "^1.0.0 || evil"] {
            assert!(!behind_reasons(&base, &version_with("0.0.1", p, "f1")).is_empty(), "1.0.0 -> {p:?} is a real change");
        }
        let mut b = base.clone();
        b["overrides"] = json!({ "dependencies": { "lodash": "1.0.0" } });
        let mut m = b.clone();
        m["overrides"] = json!({ "dependencies": { "lodash": "-" } });
        // an override removing the dependency (`-`) isn't a version
        assert_eq!(behind_reasons(&b, &m), ["overrides"]);
        let mut l = b.clone();
        l["overrides"] = json!({ "dependencies": { "lodash": "1.2.0" } });
        let mut m = b.clone();
        m["overrides"] = json!({ "dependencies": { "lodash": "1.1.0" } });
        let r = deps_only_merged_value(&Version { hash: "b".into(), value: b.clone() }, &Version { hash: "m".into(), value: m.clone() }, &Version { hash: "l".into(), value: l }, &HashSet::new());
        assert!(r.is_err());
        let mut l2 = b.clone();
        l2.as_object_mut().unwrap().shift_remove("overrides");
        let r = deps_only_merged_value(&Version { hash: "b".into(), value: b.clone() }, &Version { hash: "m".into(), value: m }, &Version { hash: "l".into(), value: l2 }, &HashSet::new()).unwrap();
        // the lane dropped its overrides: they stay dropped (the lane's config)
        assert!(r.get("overrides").is_none(), "{}", r["overrides"]);
    }

    #[test]
    fn v267_merge_value_adds_no_null_fields() {
        let base = Version { hash: "b".into(), value: version_with("0.0.1", "1.0.0", "f1") };
        let main = Version { hash: "m".into(), value: version_with("0.0.2", "1.0.0", "f1") };
        let lane = Version { hash: "l".into(), value: version_with("0.0.1", "1.0.0", "f-lane") };
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        let nulls: Vec<&String> = v.as_object().unwrap().iter().filter(|(_, x)| x.is_null()).map(|(k, _)| k).collect();
        assert!(nulls.is_empty(), "top-level null fields added: {nulls:?}");
    }

    /// Deprecation, removal, an env set in config, mainFile, an aspect's own data: none is a dependency version.
    #[test]
    fn behind_on_config_deprecation_removal_or_env_is_a_real_change() {
        let base = version_with("0.0.1", "1.0.0", "f1");
        let with_ext = |e: Value| {
            let mut m = version_with("0.0.2", "1.1.0", "f1");
            m["extensions"].as_array_mut().unwrap().push(e);
            m
        };
        let mut b_dep = base.clone();
        b_dep["extensions"].as_array_mut().unwrap().push(json!({ "name": "teambit.component/deprecation", "config": { "deprecate": false }, "data": {} }));
        let m_dep = {
            let mut m = version_with("0.0.2", "1.1.0", "f1");
            m["extensions"].as_array_mut().unwrap().push(json!({ "name": "teambit.component/deprecation", "config": { "deprecate": true, "newId": null }, "data": {} }));
            m
        };
        assert_eq!(behind_reasons(&b_dep, &m_dep), ["aspect teambit.component/deprecation config"]);
        assert_eq!(behind_reasons(&base, &with_ext(json!({ "name": "teambit.component/remove", "config": { "removed": true }, "data": {} }))), ["aspect teambit.component/remove added"]);
        assert_eq!(behind_reasons(&base, &with_ext(json!({ "name": "teambit.envs/envs", "config": { "env": "s/other-env" }, "data": {} }))), ["aspect teambit.envs/envs added"]);
        let mut m = version_with("0.0.2", "1.1.0", "f1");
        m["mainFile"] = json!("other.ts");
        assert_eq!(behind_reasons(&base, &m), ["mainFile"]);
        let mut m = version_with("0.0.2", "1.1.0", "f1");
        m["extensions"][2]["data"] = json!({ "x": 1 });
        assert_eq!(behind_reasons(&base, &m), ["aspect s/my-env data"]);
        let mut m = version_with("0.0.2", "1.1.0", "f1");
        m["extensions"][0]["data"]["packageManager"] = json!("yarn");
        assert_eq!(behind_reasons(&base, &m), [format!("aspect {DEP_RESOLVER} data")]);
    }

    /// A component dependency's range changed on main alone (its version the same) is a dependency version: the merge
    /// takes it, in the Version and the DR data; both sides changing its range differently is refused.
    #[test]
    fn deps_only_merge_takes_mains_range_change_and_refuses_both_changed_ranges() {
        let with_range = |file: &str, range: Option<&str>| {
            let mut v = version_with("0.0.1", "1.0.0", file);
            if let Some(r) = range {
                v["dependencies"][0]["versionRange"] = json!(r);
                v["extensions"][0]["data"]["dependencies"][0]["versionRange"] = json!(r);
            }
            v
        };
        let base = Version { hash: "b".into(), value: with_range("f1", Some("^0.0.1")) };
        let main = Version { hash: "m".into(), value: with_range("f1", Some("~0.0.1")) };
        assert_eq!(behind_reasons(&base.value, &main.value), Vec::<String>::new());
        let lane = Version { hash: "l".into(), value: with_range("f-lane", Some("^0.0.1")) };
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        assert_eq!(v["dependencies"][0]["versionRange"], "~0.0.1", "{v}");
        assert_eq!(v["dependencies"][0]["id"]["version"], "0.0.1", "{v}");
        assert_eq!(ext_of(&v, DEP_RESOLVER).unwrap()["data"]["dependencies"][0]["versionRange"], "~0.0.1", "{v}");
        // main dropped the range: dropped
        let main_none = Version { hash: "m".into(), value: with_range("f1", None) };
        let v = deps_only_merged_value(&base, &main_none, &lane, &HashSet::new()).unwrap();
        assert!(v["dependencies"][0].get("versionRange").is_none(), "{v}");
        // the lane changed the range too, differently: refused, the ranges shown
        let lane2 = Version { hash: "l".into(), value: with_range("f-lane", Some(">=0.0.1")) };
        assert_eq!(deps_only_merged_value(&base, &main, &lane2, &HashSet::new()).unwrap_err(), ["s/dep: base 0.0.1 (range ^0.0.1), lane 0.0.1 (range >=0.0.1), main 0.0.1 (range ~0.0.1)"]);
        // the lane changed the range, main didn't: the lane's
        let v = deps_only_merged_value(&base, &base, &lane2, &HashSet::new()).unwrap();
        assert_eq!(v["dependencies"][0]["versionRange"], ">=0.0.1", "{v}");
    }

    /// The lane head's resolved package tree isn't the merged dependencies': the merge snap has none (as a snap made in
    /// a scope).
    #[test]
    fn deps_only_merge_drops_the_lanes_dependencies_graph() {
        let base = Version { hash: "b".into(), value: version_with("0.0.1", "1.0.0", "f1") };
        let main = Version { hash: "m".into(), value: version_with("0.0.2", "1.1.0", "f1") };
        let mut l = version_with("0.0.1", "1.0.0", "f-lane");
        l["dependenciesGraphRef"] = json!("0123456789abcdef0123456789abcdef01234567");
        let v = deps_only_merged_value(&base, &main, &Version { hash: "l".into(), value: l }, &HashSet::new()).unwrap();
        assert!(v.get("dependenciesGraphRef").is_none(), "{v}");
        assert_eq!(v["packageDependencies"]["lodash"], "1.1.0");
    }

    /// A package in two lifecycles (react as a dev dependency and a peer): main's peer change is taken, the dev one
    /// kept, and each DR data entry keeps its lifecycle.
    #[test]
    fn deps_only_merge_matches_packages_by_lifecycle() {
        let with_react = |file: &str, dev: &str, peer: &str| {
            let mut v = version_with("0.0.1", "1.0.0", file);
            v["devPackageDependencies"] = json!({ "react": dev });
            v["peerPackageDependencies"] = json!({ "react": peer });
            let deps = v["extensions"][0]["data"]["dependencies"].as_array_mut().unwrap();
            deps.push(json!({ "id": "react", "version": dev, "__type": "package", "lifecycle": "dev", "source": "auto" }));
            deps.push(json!({ "id": "react", "version": peer, "__type": "package", "lifecycle": "peer", "source": "auto" }));
            v
        };
        let base = Version { hash: "b".into(), value: with_react("f1", "18.2.0", "^18.0.0") };
        let main = Version { hash: "m".into(), value: with_react("f1", "18.2.0", "^18.0.0 || ^19.0.0") };
        assert_eq!(behind_reasons(&base.value, &main.value), Vec::<String>::new());
        let lane = Version { hash: "l".into(), value: with_react("f-lane", "18.2.0", "^18.0.0") };
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        assert_eq!(v["devPackageDependencies"]["react"], "18.2.0", "{v}");
        assert_eq!(v["peerPackageDependencies"]["react"], "^18.0.0 || ^19.0.0", "{v}");
        let react: Vec<(String, String)> = ext_of(&v, DEP_RESOLVER).unwrap()["data"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["id"] == "react")
            .map(|d| (d["lifecycle"].as_str().unwrap().to_string(), d["version"].as_str().unwrap().to_string()))
            .collect();
        assert_eq!(react, [("dev".to_string(), "18.2.0".to_string()), ("peer".to_string(), "^18.0.0 || ^19.0.0".to_string())]);
        // the lane changed the dev one, main the peer: both kept
        let lane = Version { hash: "l".into(), value: with_react("f-lane", "18.3.0", "^18.0.0") };
        let v = deps_only_merged_value(&base, &main, &lane, &HashSet::new()).unwrap();
        assert_eq!((v["devPackageDependencies"]["react"].as_str(), v["peerPackageDependencies"]["react"].as_str()), (Some("18.3.0"), Some("^18.0.0 || ^19.0.0")));
    }

    /// A bitx graph (`bitx/…`: a crate's Cargo.toml lives in it) can't be rebuilt in a scope: the deps-only merge
    /// refuses it. Any other graph is an npm tree - `2.0`, legacy's `1.0` (Dec 2024 - Mar 2025), a schema this bitx
    /// doesn't know - dropped from the merge snap. A graph that can't be read refuses a core env's component only.
    #[test]
    fn unrebuildable_graph_refuses_bitx_graphs_only() {
        let dir = std::env::temp_dir().join(format!("bitx-graph-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::open(&dir).unwrap();
        let graph = |schema: &str| {
            let o = RawObject::source(serde_json::to_vec(&json!({ "schemaVersion": schema, "packages": {} })).unwrap());
            repo.write(&o).unwrap();
            json!({ "dependenciesGraphRef": o.hash })
        };
        assert_eq!(unrebuildable_graph(&repo, &graph("bitx/1")).as_deref(), Some("its dependency graph (bitx/1) can't be rebuilt in a scope"));
        assert_eq!(unrebuildable_graph(&repo, &graph("bitx/2")).as_deref(), Some("its dependency graph (bitx/2) can't be rebuilt in a scope"));
        for npm in ["2.0", "1.0", "3.0-future"] {
            assert_eq!(unrebuildable_graph(&repo, &graph(npm)), None, "{npm}");
        }
        assert_eq!(unrebuildable_graph(&repo, &json!({})), None);
        // not in the scope (not fetched): an npm component's is dropped, a core env's refuses
        let missing = |env: &str| {
            json!({ "dependenciesGraphRef": "0123456789abcdef0123456789abcdef01234567", "extensions": [
                { "name": "teambit.envs/envs", "config": {}, "data": { "id": env } }
            ] })
        };
        assert_eq!(unrebuildable_graph(&repo, &missing("teambit.react/react")), None);
        let rust = crate::core_envs::descriptor(crate::toolchain::Toolchain::Cargo).id;
        assert_eq!(unrebuildable_graph(&repo, &missing(rust)).as_deref(), Some("its dependency graph couldn't be read"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patterns_follow_multimatch() {
        let ids = vec![ComponentId::new("s", "a"), ComponentId::new("s", "ui/b"), ComponentId::new("t", "c")];
        let names = |v: Vec<ComponentId>| v.into_iter().map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(names(filter_by_pattern("t/c, s/a@abc", &ids).unwrap()), ["t/c", "s/a"]);
        assert_eq!(names(filter_by_pattern("s/**", &ids).unwrap()), ["s/a", "s/ui/b"]);
        assert_eq!(names(filter_by_pattern("!s/a", &ids).unwrap()), ["s/ui/b", "t/c"]);
        // braces keep their commas
        assert_eq!(names(filter_by_pattern("s/{a,ui/b}, !s/ui/**", &ids).unwrap()), ["s/a"]);
        assert!(filter_by_pattern("x/y", &ids).unwrap_err().to_string().contains("unable to find any component matching the \"x/y\" pattern"));
    }
}
