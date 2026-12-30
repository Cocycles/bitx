//! `bitx lane merge <lane> [pattern]` (legacy scopes/lanes/merge-lanes): bring another lane's (or main's)
//! component heads into the current lane (or main). Per component: already merged; fast-forward (the other
//! head checked out - squashed into main by default); new here (written into the workspace); or diverged
//! (3-way merged like `bitx merge`, snapped with both heads, squashed into main). The state before is kept
//! in `<scope>/last-merged` for `bitx lane merge-abort`.

use std::fs;
use crate::program::BIT;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::heads::{diverge, Lane, LaneId, VersionGraph};
use crate::merge::{ComponentMerge, Outcome, Strategy};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::repo::{Repository, Transaction};
use crate::unmerged::Unmerged;
use crate::workspace::Workspace;

pub struct LaneMergeOptions {
    /// the lane to merge: `main`, `scope/name` or a local lane's name
    pub lane: String,
    pub pattern: Option<String>,
    /// only components already in the workspace
    pub workspace_only: bool,
    pub strategy: Option<Strategy>,
    /// nothing snapped; target-ahead components are merged (not fast-forwarded) too
    pub no_snap: bool,
    /// diverged merges aren't snapped (fast-forwards still apply)
    pub no_auto_snap: bool,
    pub message: Option<String>,
    pub skip_fetch: bool,
    /// Some(true) --squash, Some(false) --no-squash, None: squash into main only
    pub squash: Option<bool>,
    /// merge components whose config changed since their snap (their changes are kept)
    pub ignore_config_changes: bool,
    /// leave the merge snaps to the caller (`pending_snap`), e.g. to install dependencies first like legacy
    pub defer_snap: bool,
    /// `--detach-head`: the merge snap on main doesn't move the head (it becomes the detached head)
    pub detach_head: bool,
    /// `--resolve-unrelated [ours|theirs]`: components whose histories share no snap are merged anyway - the snap
    /// continues the history main knows, and records the other one as `unrelated`
    pub resolve_unrelated: Option<Strategy>,
    /// a partial merge (`pattern`) of a lane brings the picked components' dependencies the lane changed too; without
    /// it, such a merge is refused
    pub include_deps: bool,
    /// merging main into a lane: only the lane's components, not the workspace's main ones
    pub exclude_non_lane_comps: bool,
}

pub struct LaneMergeReport {
    pub other: String,
    pub current: String,
    pub components: Vec<ComponentMerge>,
    /// components new to the workspace (written into it)
    pub added: Vec<ComponentId>,
    /// components the other side deleted: removed from the workspace (the merge snap records the deletion)
    pub removed: Vec<ComponentId>,
    pub snapped: Vec<(ComponentId, String, bool)>,
    pub snap_skipped: Option<String>,
    pub squashed: usize,
    /// (component, why it wasn't merged): legitimately skipped
    pub skipped: Vec<(ComponentId, String)>,
    /// what the user should know about: the skipped components that keep the lane from being merged into main
    pub warnings: Vec<String>,
    /// workspace.jsonc dependency policy changes from the merged dependencies
    pub workspace_deps: crate::config_merge::WorkspaceDepsUpdate,
    /// with `defer_snap`: the components to snap now
    pub pending_snap: Vec<String>,
    /// files were written (fast-forwards, new components, merges)
    pub changed_workspace: bool,
}

/// legacy's error name for two histories without a snap in common
pub const NO_COMMON_SNAP: &str = "NoCommonSnap";

pub fn merge_lane(ws: &Workspace, remote: &crate::remote::Remote, opts: &LaneMergeOptions) -> Result<LaneMergeReport> {
    let tracked_before: HashSet<ComponentId> = ws.bitmap()?.entries.iter().map(|e| e.id()).collect();
    let report = merge_lane_inner(ws, remote, opts)?;
    // a component the merge brought into the workspace isn't a package dependency any more (legacy
    // removeFromWorkspaceConfig, as import does)
    let repo = Repository::open(&ws.scope_path)?;
    let added: Vec<Version> = ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| !tracked_before.contains(&e.id()) && !e.version().is_empty())
        .filter_map(|e| ModelComponent::load(&repo, &e.id()).ok().flatten().and_then(|m| m.resolve(e.version())).and_then(|h| Version::load(&repo, &h).ok().flatten()))
        .collect();
    if !added.is_empty() {
        crate::import::remove_packages_from_policy(ws, &added)?;
    }
    // snaps the merged heads still pin that a squash took out of their own history (a dependency kept at an older
    // lane snap): fetched from the merged lane's scope, so they're local for the export (legacy
    // importMissingReferencedDeps)
    if let Some(other) = resolve_lane(&repo, ws, &opts.lane)? {
        let bitmap = ws.bitmap()?;
        let mut missing: Vec<String> = Vec::new();
        for e in bitmap.entries.iter().filter(|e| !e.version().is_empty()) {
            let Some(h) = ModelComponent::load(&repo, &e.id())?.and_then(|m| m.resolve(e.version())) else { continue };
            let Some(v) = Version::load(&repo, &h)? else { continue };
            for k in ["dependencies", "devDependencies"] {
                for d in v.value[k].as_array().into_iter().flatten() {
                    if let Some(dv) = d["id"]["version"].as_str().filter(|x| crate::hash::is_hash(x) && !repo.has(x)) {
                        missing.push(dv.to_string());
                    }
                }
            }
        }
        missing.sort();
        missing.dedup();
        if !missing.is_empty() {
            let lane_str = other.to_string();
            let _ = crate::import::fetch_objects_into(&repo, remote, &other.scope, Some(&lane_str), &missing);
            // and the files they reference
            let refs: Vec<String> = missing
                .iter()
                .filter_map(|h| Version::load(&repo, h).ok().flatten())
                .flat_map(|v| v.files().into_iter().map(|f| f.hash))
                .filter(|h| !repo.has(h))
                .collect();
            if !refs.is_empty() {
                let _ = crate::import::fetch_objects_into(&repo, remote, &other.scope, Some(&lane_str), &refs);
            }
        }
    }
    Ok(report)
}

fn merge_lane_inner(ws: &Workspace, remote: &crate::remote::Remote, opts: &LaneMergeOptions) -> Result<LaneMergeReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let current_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let current_lane = match &current_id {
        Some(l) => Some(Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?),
        None => None,
    };
    let other_id = resolve_lane(&repo, ws, &opts.lane)?;
    if other_id == current_id {
        bail!("unable to merge lane \"{}\", you're already at this lane. to get updates, simply run \"{BIT} checkout head\"", opts.lane);
    }
    let current_name = current_id.as_ref().map(|l| l.to_string()).unwrap_or_else(|| "main".into());
    let other_name = other_id.as_ref().map(|l| l.to_string()).unwrap_or_else(|| "main".into());
    let should_squash = opts.squash == Some(true) || (current_id.is_none() && opts.squash != Some(false));

    // the other side's heads
    let other_heads: Vec<(ComponentId, String)> = match &other_id {
        Some(l) => {
            let local = Lane::load(&repo, l)?;
            let fetch = !opts.skip_fetch && local.as_ref().is_none_or(|x| !x.is_new);
            if fetch {
                let fetched = crate::import::fetch_lane(&repo, remote, l, false, false)?;
                match &local {
                    None => {
                        crate::import::register_lane(&repo, l, &fetched.hash, &fetched.components)?;
                        fetched.components
                    }
                    // a lane we have locally: its own heads (snaps not exported yet, like a merge snap, are part
                    // of it), unless the remote moved past them
                    Some(lane) => {
                        let mine: BTreeMap<ComponentId, String> = lane_components(&repo, lane)?.into_iter().collect();
                        let mut out: Vec<(ComponentId, String)> = fetched
                            .components
                            .into_iter()
                            .map(|(id, theirs)| match mine.get(&id) {
                                // (whether the remote moved past ours may need the remote lane's newer snaps first)
                                Some(own)
                                    if *own != theirs
                                        && !remote_is_ahead(&repo, &id, own, &theirs)
                                        && !(crate::import::fetch_missing_history(&repo, remote, &id, &theirs, Some(l)).is_ok() && remote_is_ahead(&repo, &id, own, &theirs)) =>
                                {
                                    (id, own.clone())
                                }
                                _ => (id, theirs),
                            })
                            .collect();
                        let have: BTreeSet<ComponentId> = out.iter().map(|(id, _)| id.clone()).collect();
                        out.extend(mine.into_iter().filter(|(id, _)| !have.contains(id)));
                        out
                    }
                }
            } else {
                let lane = local.ok_or_else(|| anyhow!("lane {l} isn't in the local scope (drop --skip-fetch to fetch it)"))?;
                lane_components(&repo, &lane)?
            }
        }
        None => {
            // main: the lane's components and the workspace's other exported ones, at their main heads
            let mut ids: BTreeSet<ComponentId> = current_lane.as_ref().map(|l| l.components.keys().cloned().collect()).unwrap_or_default();
            if !opts.exclude_non_lane_comps || current_lane.is_none() {
                ids.extend(bitmap.entries.iter().filter(|e| !e.is_new() && !e.id().scope.is_empty()).map(|e| e.id()));
            }
            let ids: Vec<ComponentId> = ids.into_iter().collect();
            if !opts.skip_fetch {
                crate::progress::phase(format!("fetching main's heads of {} components", ids.len()), 0);
                crate::import::fetch_main_heads(&repo, remote, &ids)?;
            }
            ids.into_iter().filter_map(|id| ModelComponent::load(&repo, &id).ok().flatten().and_then(|m| m.head()).map(|h| (id, h))).collect()
        }
    };

    let ctx = crate::merge::MergeContext::new(&bitmap, if other_id.is_some() { &other_heads } else { &[] });
    let ws_load = crate::merge::WorkspaceLoad::new(ws, &bitmap)?;
    let status = crate::status::status(ws)?;
    let unmerged = Unmerged::load(&repo)?;
    let mut failures: Vec<String> = Vec::new();
    let mut report = LaneMergeReport { other: other_name.clone(), current: current_name.clone(), components: vec![], added: vec![], removed: vec![], snapped: vec![], snap_skipped: None, squashed: 0, skipped: vec![], warnings: vec![], workspace_deps: Default::default(), pending_snap: vec![], changed_workspace: false };
    let mut plans: Vec<crate::merge::Plan> = Vec::new();
    // (id, current head, other head, common snap, target-only count)
    let mut fast_forward: Vec<(ComponentId, String, String, Option<String>, usize)> = Vec::new();
    // --detach-head of diverged components: fast-forwarded as detached heads (main's head stays)
    let mut detached: Vec<ComponentId> = Vec::new();
    // --resolve-unrelated: (id, current head, other head, the lane's head now, the unrelated head, its lane, the
    // other lane, theirs)
    #[allow(clippy::type_complexity)]
    let mut unrelated: Vec<(ComponentId, String, String, String, String, Value, Value, bool)> = Vec::new();
    let mut new_comps: Vec<(ComponentId, String)> = Vec::new();
    // components the other side deleted: they leave the workspace, and the merge snap records the deletion
    let mut deletions: Vec<(ComponentId, String)> = Vec::new();
    // the unmerged.json entries of the deletions the lane changed since: their snap is a merge snap
    let mut deletion_merges: Vec<Value> = Vec::new();
    // --update-main deletions merged like any version: the workspace drops them afterwards
    let mut update_main_deletions: Vec<ComponentId> = Vec::new();
    // (legacy filterIdsFromPoolIdsByPattern over the components to merge: nothing matching is an error, not "nothing
    // to merge")
    let mut pattern_ids: Option<HashSet<ComponentId>> = match &opts.pattern {
        Some(p) => {
            let pool: Vec<ComponentId> = other_heads.iter().map(|(id, _)| id.clone()).collect();
            let picked = crate::deprecation::filter_ids(ws, &bitmap.entries, &pool, p)?;
            if picked.is_empty() {
                return Err(crate::pattern::no_match(p));
            }
            Some(picked.into_iter().collect())
        }
        None => None,
    };
    // a partial merge of a lane: the lane's changed dependencies of the picked components come along (--include-deps)
    // or the merge is refused
    if let (Some(picked), true) = (pattern_ids.as_mut(), other_id.is_some()) {
        let current_heads: BTreeMap<ComponentId, String> = other_heads
            .iter()
            .filter_map(|(id, _)| {
                let head = current_lane.as_ref().and_then(|l| l.head_of(id).cloned()).or_else(|| ModelComponent::load(&repo, id).ok().flatten().and_then(|m| m.head()))?;
                Some((id.clone(), head))
            })
            .collect();
        let deps = lane_deps_outside_pattern(&repo, remote, &other_heads, &current_heads, picked, should_squash)?;
        if opts.include_deps {
            picked.extend(deps.into_iter().map(|(dep, _, _)| dep));
        } else if !deps.is_empty() {
            bail!("{}", missing_comps_to_merge(&deps));
        }
    }
    // everything the comparison needs, in bulk: its per-component fetches below then find it local
    let walked: HashSet<ComponentId> = if opts.skip_fetch {
        HashSet::new()
    } else {
        let pairs: Vec<(ComponentId, String, String)> = other_heads
            .iter()
            .filter(|(id, _)| pattern_ids.as_ref().is_none_or(|s| s.contains(id)))
            .filter_map(|(id, other_head)| {
                let model = ModelComponent::load(&repo, id).ok().flatten()?;
                let entry = bitmap.entries.iter().find(|e| e.id() == *id);
                let current = current_lane.as_ref().and_then(|l| l.head_of(id).cloned()).or_else(|| entry.and_then(|e| model.resolve(e.version()))).or_else(|| model.head())?;
                Some((id.clone(), current, other_head.clone()))
            })
            .collect();
        prefetch_for_compare(&repo, remote, &pairs, current_id.as_ref(), other_id.as_ref())
    };
    crate::progress::phase(format!("comparing {} components with {other_name}", other_heads.len()), other_heads.len());
    for (id, other_head) in &other_heads {
        crate::progress::tick();
        if pattern_ids.as_ref().is_some_and(|s| !s.contains(id)) {
            report.skipped.push((id.clone(), "excluded by pattern".into()));
            continue;
        }
        let entry = bitmap.entries.iter().find(|e| e.id() == *id);
        if opts.workspace_only && entry.is_none() {
            report.skipped.push((id.clone(), "not in the workspace".into()));
            continue;
        }
        let model = ModelComponent::load(&repo, id)?;
        if model.is_none() {
            failures.push(format!("{id} - it's on {other_name} but its objects were not found, please re-import the lane"));
            continue;
        }
        let model = model.unwrap();
        // deletions (legacy): one the other side made comes into the workspace as a deletion, or not at all when the
        // workspace doesn't have the component; one this side made isn't undone by the other side's changes
        // (bitx recover first)
        if Version::load(&repo, other_head)?.is_none() {
            let _ = crate::checkout::fetch_version(&repo, remote, id, other_head);
        }
        // a deletion made with --update-main is meant for main too: it merges like any version (onto main's head,
        // into another lane's object) - only the workspace drops the component (below, after the merge)
        let remove_on_main = |h: &str| Version::load(&repo, h).ok().flatten().is_some_and(|v| v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removeOnMain"] == true));
        let other_deleted = crate::import::head_is_deleted(&repo, other_head) && !remove_on_main(other_head);
        let our_head = current_lane.as_ref().and_then(|l| l.head_of(id)).cloned();
        // (recovered - bitx recover marks it `removed: false` - it merges again)
        let recovered = entry.is_some_and(|e| e.config().and_then(|c| c.get("teambit.component/remove")).is_some_and(|r| r["removed"] == false));
        // deleted here and not snapped yet (the workspace's version isn't the deletion): nothing to merge it with
        // (legacy refuses); a deletion with --update-main merges like any version
        let marked_deleted = entry.is_some_and(|e| e.config().and_then(|c| c.get("teambit.component/remove")).is_some_and(|r| r["removed"] == true && r["removeOnMain"] != true));
        let version_deleted = entry.and_then(|e| model.resolve(e.version())).is_some_and(|h| crate::import::head_is_deleted(&repo, &h));
        if marked_deleted && !version_deleted {
            failures.push(format!("{id} - component is locally deleted, please snap and export first or undo by {BIT} recover"));
            continue;
        }
        // deleted on this lane (snapped): it stays deleted, unless the other lane is ahead (it recovered it there) or
        // their histories are unrelated - then the other side's version is taken (legacy merge-status-provider)
        let ours_deleted = (!recovered && our_head.as_deref().is_some_and(|h| crate::import::head_is_deleted(&repo, h)) && !our_head.as_deref().is_some_and(|h| remove_on_main(h)))
            || (marked_deleted && version_deleted);
        let deleted_but_unrelated = ours_deleted && other_id.is_some() && our_head.as_deref().is_some_and(|h| unrelated_to(&repo, remote, id, h, other_head, &current_id, &other_id));
        if ours_deleted && !deleted_but_unrelated && !(other_id.is_some() && our_head.as_deref().is_some_and(|h| remote_is_ahead(&repo, id, h, other_head))) {
            report.skipped.push((id.clone(), format!("deleted on {current_name} ({BIT} recover it to merge it)")));
            continue;
        }
        // (not in the workspace - deleted from it: the other side's version comes in, recorded as unrelated to ours)
        if let (true, None, Some(cur), Some(h)) = (deleted_but_unrelated, entry, &current_id, &our_head) {
            if opts.resolve_unrelated.is_none() {
                failures.push(format!("{id} - its histories on {current_name} and {other_name} have no snap in common (--resolve-unrelated merges them anyway)"));
                continue;
            }
            let lane_json = |l: &LaneId| json!({ "scope": l.scope, "name": l.name });
            let other_lane = other_id.as_ref().map(lane_json).unwrap_or_else(|| json!({ "scope": id.scope, "name": "main" }));
            new_comps.push((id.clone(), other_head.clone()));
            unrelated.push((id.clone(), h.clone(), other_head.clone(), other_head.clone(), h.clone(), lane_json(cur), other_lane, false));
            continue;
        }
        if crate::import::head_is_deleted(&repo, other_head) && !other_deleted {
            update_main_deletions.push(id.clone());
        }
        if other_deleted {
            // legacy merge-status-provider: the deletion comes in for a component of the current lane only - one
            // that isn't on it (main's, in the workspace; anything, merging into main) is skipped ("soft-removed")
            let on_current = current_lane.as_ref().is_some_and(|l| l.components.contains_key(id));
            match (entry, &our_head) {
                (Some(e), Some(ours)) if on_current && e.value["isAvailableOnCurrentLane"] != false => {
                    // the lane changed it since: a merge snap of the deletion, both heads its parents (legacy merges
                    // it as any diverged component, the remove aspect's config coming with the merged config)
                    if let Some(entry) = deletion_merge_entry(&repo, remote, id, (ours, other_head), &other_id, (&current_name, &other_name), should_squash, &ctx)? {
                        deletion_merges.push(entry);
                    }
                    deletions.push((id.clone(), e.root_dir().to_string()));
                }
                _ => report.skipped.push((id.clone(), format!("deleted on {other_name}"))),
            }
            continue;
        }
        if unmerged.entry(id).is_some() {
            failures.push(format!("{id} - it's during a merge already: snap it (or {BIT} merge --resolve / --abort, {BIT} lane merge-abort)"));
            continue;
        }
        // the current head: the lane's, else the workspace's version, else main's (a lane-only component
        // unavailable on main has none)
        let available = entry.is_some_and(|e| e.value["isAvailableOnCurrentLane"] != false);
        let current_head = current_lane
            .as_ref()
            .and_then(|l| l.head_of(id).cloned())
            .or_else(|| if available { entry.and_then(|e| model.resolve(e.version())) } else { None })
            .or_else(|| if entry.is_some() && !available { None } else { model.head() });
        let Some(current_head) = current_head else {
            new_comps.push((id.clone(), other_head.clone()));
            continue;
        };
        if entry.is_none() {
            // known to the scope but not in the workspace: brought in at the merged head
            new_comps.push((id.clone(), other_head.clone()));
            continue;
        }
        let st = status.components.iter().find(|s| s.id == *id);
        if st.is_some_and(|s| s.files_modified()) {
            failures.push(format!("{id} - it's modified: snap or tag it first"));
            continue;
        }
        if !opts.ignore_config_changes && st.is_some_and(|s| !s.modified_reasons.is_empty()) {
            failures.push(format!("{id} - it has config changes: snap or tag it first (or --ignore-config-changes)"));
            continue;
        }
        let mut graph = VersionGraph::load(&repo, id)?;
        // (the merge reads both heads' files; history fetched for an earlier step may have brought a head without them)
        // (a lane snap may only be on the lane's scope: failing that, what matters is the Version itself)
        for h in [&current_head, other_head] {
            if let Err(e) = crate::checkout::ensure_version(&repo, remote, id, h) {
                if Version::load(&repo, h)?.is_none() {
                    return Err(e);
                }
            }
        }
        // heads that look unrelated may only lack history the local scope doesn't have (a main version whose
        // parents were never fetched): the component's VersionHistory from its scope, then look again
        if !opts.skip_fetch && !walked.contains(id) && !share_history(&graph, &current_head, other_head)? {
            let history = crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
            let _ = crate::import::fetch_objects_into(&repo, remote, &id.scope, None, &[history]);
            graph = VersionGraph::load(&repo, id)?;
            // still apart: the snaps themselves, from each side's lane scope then the component's own (a lane in
            // another scope keeps only its own snaps)
            if !share_history(&graph, &current_head, other_head)? {
                let _ = crate::import::fetch_missing_history(&repo, remote, id, &current_head, current_id.as_ref());
                let _ = crate::import::fetch_missing_history(&repo, remote, id, other_head, other_id.as_ref());
                graph = VersionGraph::load(&repo, id)?;
            }
        }
        let d = match diverge(&graph, Some(&current_head), Some(other_head)) {
            Ok(d) => d,
            Err(e) => {
                failures.push(format!("{id} - unable to traverse history: {e:#}"));
                continue;
            }
        };
        let common = graph.common(&current_head, other_head)?;
        // --no-snap merges a target-ahead component instead of fast-forwarding it (legacy handleTargetAheadAsDiverged),
        // unless it's off the current lane: its history there is main's own, nothing to merge
        let off_lane = current_lane.as_ref().is_some_and(|l| l.head_of(id).is_none());
        let treat_as_diverged = d.is_diverged() || (opts.no_snap && d.is_target_ahead() && common.is_some() && !off_lane);
        // --detach-head into main of a diverged component (legacy): no merge snap - the other head, squashed onto the
        // common snap, becomes the detached head; main's head stays
        if treat_as_diverged && opts.detach_head && current_id.is_none() {
            if let Some(c) = &common {
                fast_forward.push((id.clone(), current_head, other_head.clone(), Some(c.clone()), d.target_only.len()));
                detached.push(id.clone());
                continue;
            }
        }
        if !treat_as_diverged {
            if d.is_target_ahead() {
                fast_forward.push((id.clone(), current_head, other_head.clone(), common, d.target_only.len()));
            } else {
                report.components.push(ComponentMerge { id: id.clone(), outcome: Outcome::AlreadyMerged, merged: vec![], conflicts: vec![], config_conflicts: vec![] });
            }
            continue;
        }
        let Some(common) = common else {
            // (deleted on this side: the other side's version is taken - legacy handleNoCommonSnap)
            match (opts.resolve_unrelated.map(|st| if ours_deleted { Strategy::Theirs } else { st }), &current_id) {
                (Some(strategy), Some(cur)) => {
                    // legacy handleNoCommonSnap: the side main's head is part of is the one the lane keeps; the other
                    // is recorded as unrelated
                    let model = ModelComponent::load(&repo, id)?;
                    let main_head = model.as_ref().and_then(|m| m.head());
                    let other_lane = other_id.as_ref().map(|l| json!({ "scope": l.scope, "name": l.name })).unwrap_or_else(|| json!({ "scope": id.scope, "name": "main" }));
                    let cur_lane = json!({ "scope": cur.scope, "name": cur.name });
                    let (on_lane, unrelated_head, unrelated_lane) = match &main_head {
                        Some(mh) => {
                            let locally = graph.common(&current_head, mh)?.is_some();
                            let remotely = graph.common(other_head, mh)?.is_some();
                            if !locally && !remotely {
                                failures.push(format!("{id} - unable to traverse its history: main's head {mh} isn't in either lane's history. it was probably created on each lane separately and exists on main too: merge main into one of the lanes first"));
                                continue;
                            }
                            if locally { (current_head.clone(), other_head.clone(), cur_lane) } else { (other_head.clone(), current_head.clone(), cur_lane) }
                        }
                        None if strategy == Strategy::Theirs => (other_head.clone(), current_head.clone(), cur_lane),
                        None => (current_head.clone(), other_head.clone(), other_lane.clone()),
                    };
                    unrelated.push((id.clone(), current_head.clone(), other_head.clone(), on_lane, unrelated_head, unrelated_lane, other_lane, strategy == Strategy::Theirs));
                }
                (Some(_), None) => failures.push(format!("{id} - unable to resolve unrelated when on main: switch to {other_name} and run \"{BIT} lane merge main --resolve-unrelated\"")),
                _ => failures.push(format!("{id} - its histories on {current_name} and {other_name} have no snap in common (--resolve-unrelated merges them anyway)")),
            }
            continue;
        };
        crate::checkout::ensure_version(&repo, remote, id, &common)?;
        let load = |h: &str| -> Result<Version> { Version::load(&repo, h)?.ok_or_else(|| anyhow!("Version {h} of {id} isn't in the local scope")) };
        let (base, current, other) = (load(&common)?, load(&current_head)?, load(other_head)?);
        let e = entry.expect("in the workspace");
        let labels = (format!("{} ({current_name})", e.version()), format!("{other_head} ({other_name})"));
        let lane_key = other_id.as_ref().map(|l| (l.scope.clone(), l.name.clone())).unwrap_or_else(|| (id.scope.clone(), "main".into()));
        let loaded = ws_load.current(&repo, e);
        plans.push(crate::merge::plan_merge(&repo, id, e.root_dir(), &labels, other_head, lane_key, &base, &current, &other, opts.strategy, &ctx, loaded.as_ref())?);
    }
    // main into a lane: the lane's hidden updateDependents take main's changes too (legacy 2.3: they're part of every
    // merge), merge-snapped from the scope - the ones not in the workspace (the workspace merges those). The ones left
    // behind main are told: the lane can't be merged into main until they're merged
    let hidden_merge = match (&other_id, &current_lane) {
        (None, Some(lane)) => {
            let in_workspace: HashSet<ComponentId> = bitmap.entries.iter().map(|e| e.id()).collect();
            let not_now = if opts.no_snap || opts.no_auto_snap { Some("--no-snap") } else if opts.workspace_only { Some("--workspace-only") } else { None };
            let mut hidden_failures = Vec::new();
            let failures_to = if not_now.is_some() { &mut hidden_failures } else { &mut failures };
            let hm = crate::merge_lane_scope::plan_hidden_merge(&repo, remote, lane, opts.skip_fetch, pattern_ids.as_ref(), &in_workspace, &ctx, failures_to)?;
            let (hm, skipped) = match not_now {
                Some(flag) => (None, hm.skip_all(&format!("not merged with {flag}"))),
                None => {
                    let skipped = hm.skipped.clone();
                    (Some(hm), skipped)
                }
            };
            for (id, why) in skipped {
                let why = format!("a hidden updateDependent of the lane, behind main and not merged ({why}): the lane can't be merged into main until it is");
                report.warnings.push(format!("{id}: {why}"));
                report.skipped.push((id, why));
            }
            hm
        }
        _ => None,
    };
    if !failures.is_empty() {
        bail!("unable to proceed due to the following failures:\n{}", failures.join("\n"));
    }

    crate::progress::phase("writing the merge", 0);
    // the state before, for `bitx lane merge-abort`
    save_last_merged(ws, &repo, current_lane.as_ref())?;

    let mut txn = Transaction::new();
    let who = crate::lane::Identity::load(&ws.root);
    let date = crate::lane::now_ms();
    let other_lane_json = match &other_id {
        Some(l) => json!({ "scope": l.scope, "name": l.name }),
        None => json!({ "scope": "", "name": "main" }),
    };
    let mut lane_moves: Vec<(ComponentId, String)> = Vec::new();
    let mut main_moves: Vec<(ComponentId, String)> = Vec::new();

    // fast-forwards: squashed (into main by default), then checked out to the other head
    let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut co_report = crate::checkout::CheckoutReport::default();
    let mut co_plans = Vec::new();
    let co_opts = crate::checkout::Options { to: crate::checkout::To::Head, patterns: vec![], all: true, strategy: crate::checkout::Strategy::None, workspace_only: false };
    for (id, current_head, other_head, common, target_only) in &fast_forward {
        if should_squash {
            if let Some(obj) = squash_version(&repo, id, other_head, common.as_deref(), *target_only, current_id.is_some(), &other_lane_json, &who, &date, None)? {
                let (vh_hash, mut vh) = crate::export::load_version_history(&repo, id)?;
                crate::export::add_to_version_history(&mut vh, other_head, &obj.json_value()?)?;
                txn.replace_object(RawObject::json(ObjectType::VersionHistory, vh_hash, &vh)?);
                txn.replace_object(obj);
                report.squashed += 1;
            }
        }
        let model = ModelComponent::load(&repo, id)?.expect("loaded above");
        let entry = bitmap.entries.iter().find(|e| e.id() == *id).expect("in the workspace").clone();
        if let Some(plan) = crate::checkout::plan_component(ws, &repo, remote, &ignore, &root_dirs, &entry, &model, current_head, other_head, &co_opts, &mut co_report)? {
            co_plans.push(plan);
        }
        // main's components that aren't on the lane only move in the workspace (legacy keeps them off it)
        let on_lane = current_lane.as_ref().is_some_and(|l| l.head_of(id).is_some());
        if current_id.is_some() && (on_lane || other_id.is_some()) {
            lane_moves.push((id.clone(), other_head.clone()));
        } else if current_id.is_none() {
            main_moves.push((id.clone(), other_head.clone()));
        }
        report.components.push(ComponentMerge { id: id.clone(), outcome: Outcome::FastForward { to: other_head.clone() }, merged: vec![], conflicts: vec![], config_conflicts: vec![] });
    }
    // components new here: written into the workspace at the other head
    if !new_comps.is_empty() {
        for (id, h) in &new_comps {
            if should_squash {
                if let Some(obj) = squash_version(&repo, id, h, None, usize::MAX, current_id.is_some(), &other_lane_json, &who, &date, None)? {
                    let (vh_hash, mut vh) = crate::export::load_version_history(&repo, id)?;
                    crate::export::add_to_version_history(&mut vh, h, &obj.json_value()?)?;
                    txn.replace_object(RawObject::json(ObjectType::VersionHistory, vh_hash, &vh)?);
                    txn.replace_object(obj);
                    report.squashed += 1;
                }
            }
            if current_id.is_some() {
                lane_moves.push((id.clone(), h.clone()));
            } else {
                main_moves.push((id.clone(), h.clone()));
            }
            report.added.push(id.clone());
        }
        for mut p in crate::checkout::plan_new_components(ws, &repo, new_comps.clone(), &root_dirs, &mut co_report)? {
            // already in the .bitmap (a lane-only component, unavailable here): written into its directory
            if let Some(e) = bitmap.entries.iter().find(|e| e.id() == p.id) {
                p.root_dir = e.root_dir().to_string();
                p.new_entry = false;
            }
            co_plans.push(p);
        }
    }
    // unrelated, resolved: "theirs" writes the other side's files; either way the lane keeps the head main knows
    for (id, current_head, other_head, on_lane, _, _, _, theirs) in &unrelated {
        if *theirs {
            let model = ModelComponent::load(&repo, id)?.ok_or_else(|| anyhow!("{id} isn't in the local scope"))?;
            let entry = bitmap.entries.iter().find(|e| e.id() == *id).ok_or_else(|| anyhow!("{id} isn't in the workspace"))?.clone();
            let theirs_opts = crate::checkout::Options { to: crate::checkout::To::Head, patterns: vec![], all: true, strategy: crate::checkout::Strategy::Theirs, workspace_only: false };
            if let Some(plan) = crate::checkout::plan_component(ws, &repo, remote, &ignore, &root_dirs, &entry, &model, current_head, other_head, &theirs_opts, &mut co_report)? {
                co_plans.push(plan);
            }
        }
        lane_moves.push((id.clone(), on_lane.clone()));
    }
    // manifest mode: every file this merge writes or deletes, as it was (merge-abort puts back exactly those - and
    // never touches a file the merge didn't write); files of the user's that aren't Bit's (a package that isn't
    // versioned yet) it would overwrite stop it first
    if ws.is_manifest_mode() {
        let mut removed_dirs: Vec<String> = update_main_deletions.iter().filter_map(|id| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| e.root_dir().to_string())).collect();
        if !(opts.no_snap || opts.no_auto_snap) {
            removed_dirs.extend(deletions.iter().map(|(_, d)| d.clone()));
        }
        let writes: Vec<(String, Option<&[u8]>)> = co_plans
            .iter()
            .flat_map(|p| p.writes.iter().map(move |(rel, c)| (join_rel(&p.root_dir, rel), c.as_deref())))
            .chain(plans.iter().flat_map(|p| p.writes.iter().map(move |(rel, c)| (join_rel(&p.root_dir, rel), c.as_deref()))))
            .collect();
        if let Err(e) = refuse_untracked_overwrites(ws, &repo, &bitmap, &co_plans) {
            let _ = std::fs::remove_dir_all(repo.path.join("last-merged"));
            return Err(e);
        }
        record_merge_writes(ws, &repo, &writes, &removed_dirs)?;
    }
    crate::checkout::write_plans(ws, &co_plans, &mut bitmap, &mut co_report)?;
    // on main, the merged components are main's now; on a lane, the lane's (available here)
    for e in bitmap.entries.iter_mut().filter(|e| main_moves.iter().any(|(id, _)| *id == e.id())) {
        if let Some(o) = e.value.as_object_mut() {
            o.remove("onLanesOnly");
            o.remove("isAvailableOnCurrentLane");
        }
    }
    for e in bitmap.entries.iter_mut().filter(|e| lane_moves.iter().any(|(id, _)| *id == e.id())) {
        if let Some(o) = e.value.as_object_mut() {
            o.remove("isAvailableOnCurrentLane");
        }
    }

    // diverged: files, unmerged.json entries (squashed into main), the merge-conflict file
    let mut unmerged = Unmerged::load(&repo)?;
    for e in &deletion_merges {
        unmerged.add(e.clone())?;
    }
    let mut any_markers = false;
    let mut configs: Vec<crate::config_merge::ConfigMergeResult> = plans.iter().map(|p| p.config.clone()).collect();
    report.workspace_deps = crate::config_merge::write_outcome(ws, &mut configs)?;
    let any_config_conflicts = configs.iter().any(|c| c.has_conflicts());
    for (p, config) in plans.iter().zip(&configs) {
        for (rel, content) in &p.writes {
            let abs = ws.root.join(&p.root_dir).join(rel);
            match content {
                Some(c) => {
                    if let Some(parent) = abs.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&abs, c)?;
                }
                None => {
                    let _ = std::fs::remove_file(&abs);
                }
            }
        }
        let mut e = Map::new();
        e.insert("id".into(), json!({ "name": p.id.name, "scope": p.id.scope }));
        e.insert("head".into(), p.other_head.clone().into());
        e.insert("laneId".into(), json!({ "scope": p.lane_id.0, "name": p.lane_id.1 }));
        e.insert("shouldSquash".into(), should_squash.into());
        if !(opts.strategy == Some(Strategy::Ours) && !p.conflicts.is_empty()) {
            e.insert("mergedConfig".into(), Value::Object(config.merged_config()));
        }
        if p.left_markers {
            e.insert("unmergedPaths".into(), json!(p.conflicts));
        }
        unmerged.add(Value::Object(e))?;
        any_markers |= p.left_markers;
        let outcome = if p.left_markers || config.has_conflicts() { Outcome::Conflicts } else { Outcome::Merged };
        report.components.push(ComponentMerge { id: p.id.clone(), outcome, merged: p.merged.clone(), conflicts: p.conflicts.clone(), config_conflicts: config.conflicted_aspects() });
    }

    for (id, _, other_head, on_lane, unrelated_head, unrelated_lane, other_lane, _) in &unrelated {
        unmerged.add(json!({
            "id": { "name": id.name, "scope": id.scope },
            "head": other_head,
            "laneId": other_lane,
            "unrelated": { "unrelatedHead": unrelated_head, "headOnCurrentLane": on_lane, "unrelatedLaneId": unrelated_lane },
        }))?;
        report.components.push(ComponentMerge { id: id.clone(), outcome: Outcome::Merged, merged: vec![], conflicts: vec![], config_conflicts: vec![] });
    }
    // heads: the lane's moved; on main, each component's head (and marked local, to export)
    // the current lane records the merge in its history, moved or not (legacy `merge from "<lane>"`)
    if let Some(lane) = &current_lane {
        let lane_obj = if lane_moves.is_empty() { repo.load_required(&lane.hash)? } else { crate::checkout::lane_object_with(&repo, lane, &lane_moves)? };
        let other_name = other_id.as_ref().map_or_else(|| "main".to_string(), |l| l.to_string());
        txn.replace_object(crate::lane::history_with_entry(&repo, lane, &lane_obj.json_value()?, &who, &format!("merge from \"{other_name}\""))?);
        if !lane_moves.is_empty() {
            txn.replace_object(lane_obj);
        }
    }
    for (id, head) in &main_moves {
        if let Some(m) = ModelComponent::load(&repo, id)? {
            // the lane's snaps the merge brings into main are unexported there, not only the head legacy marks
            let brought = crate::heads::merged_into_main(&repo, id, head, m.head().as_deref())?;
            // legacy's key order: ..., state, head
            let mut v = m.value.clone();
            if detached.contains(id) {
                // detachedHeads.setHead: the head stays, this one is the detached head (marked local, to export)
                let mut heads = crate::models::DetachedHeads::of(&v);
                heads.set_head(head);
                heads.write_to(&mut v);
                if !v["state"]["versions"].is_object() {
                    v["state"]["versions"] = json!({});
                }
                if let Some(vs) = v["state"]["versions"].as_object_mut() {
                    for b in &brought {
                        vs.entry(m.tag_of(b).unwrap_or_else(|| b.clone())).or_insert_with(|| json!({ "local": true }));
                    }
                    vs.insert(head.clone(), json!({ "local": true }));
                }
                txn.replace_object(RawObject::json(ObjectType::Component, m.hash.clone(), &v)?);
                continue;
            }
            let o = v.as_object_mut().expect("component");
            o.shift_remove("head");
            let state = o.entry("state").or_insert_with(|| json!({}));
            let versions = state.as_object_mut().expect("state").entry("versions").or_insert_with(|| json!({}));
            if let Some(vs) = versions.as_object_mut() {
                for b in &brought {
                    vs.entry(m.tag_of(b).unwrap_or_else(|| b.clone())).or_insert_with(|| json!({ "local": true }));
                }
                vs.insert(head.clone(), json!({ "local": true }));
            }
            o.insert("head".into(), head.clone().into());
            txn.replace_object(RawObject::json(ObjectType::Component, m.hash.clone(), &v)?);
        }
    }
    // --update-main deletions merged in: their version is on the head now; the workspace drops the component
    for id in &update_main_deletions {
        if let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) {
            let abs = ws.root.join(e.root_dir());
            if e.root_dir() != "." && abs.is_dir() {
                fs::remove_dir_all(&abs)?;
            }
            crate::platform::remove_link(&ws.root.join("node_modules").join(crate::deps::detect::component_package_name(id)));
        }
        bitmap.entries.retain(|e| e.id() != *id);
        report.removed.push(id.clone());
    }
    // the other side's deletions: marked deleted in .bitmap (as bitx delete does) and their files removed
    for (id, root_dir) in &deletions {
        for e in bitmap.entries.iter_mut().filter(|e| e.id() == *id) {
            let o = e.value.as_object_mut().expect("entry");
            let config = o.entry("config").or_insert_with(|| json!({}));
            if let Some(c) = config.as_object_mut() {
                c.insert("teambit.component/remove".into(), json!({ "removed": true }));
            }
        }
        // (--no-snap: the files stay until the snap that records the deletion, like legacy)
        if !(opts.no_snap || opts.no_auto_snap) {
            crate::platform::remove_link(&ws.root.join("node_modules").join(crate::deps::detect::component_package_name(id)));
            let abs = ws.root.join(root_dir);
            if root_dir != "." && abs.is_dir() {
                fs::remove_dir_all(&abs)?;
            }
        }
        report.removed.push(id.clone());
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    unmerged.write(&repo)?;
    // the hidden updateDependents first: snapping the workspace's components below cascades onto their new heads
    let hidden_snapped: Vec<(ComponentId, String, bool)> = match hidden_merge {
        Some(hm) => crate::merge_lane_scope::apply_hidden_merge(&ws.scope_path, remote, hm, opts.message.as_deref(), &who)
            .map_err(|e| anyhow!("merging main into the lane's hidden updateDependents failed: {e:#}\nthe workspace's part of the merge is written: undo it with \"{BIT} lane merge-abort\""))?
            .into_iter()
            .map(|(id, h)| (id, h, true))
            .collect(),
        None => vec![],
    };

    // the merge snaps (the deletions too)
    let snap_ids: Vec<String> =
        plans.iter().map(|p| p.id.to_string()).chain(deletions.iter().map(|(id, _)| id.to_string())).chain(unrelated.iter().map(|u| u.0.to_string())).collect();
    report.snap_skipped = if snap_ids.is_empty() {
        None
    } else if opts.no_snap || opts.no_auto_snap {
        Some(crate::cmds!("not snapped (--no-snap): snap them when ready ({BIT} snap)").into())
    } else if any_markers {
        Some(crate::cmds!("conflicts are left in files: resolve them, then {BIT} snap (it completes the merge)").into())
    } else if any_config_conflicts {
        Some(crate::cmds!("configuration conflicts are in the merge-conflict file: resolve them, then {BIT} snap (it completes the merge)").into())
    } else if opts.defer_snap {
        report.pending_snap = snap_ids.clone();
        None
    } else {
        let r = if opts.detach_head { crate::snap::snap_detached(ws, opts.message.as_deref().unwrap_or(""), &snap_ids)? } else { crate::snap::snap(ws, opts.message.as_deref().unwrap_or(""), &snap_ids)? };
        report.snapped = r.snapped.iter().map(|s| (s.id.clone(), s.hash.clone(), plans.iter().any(|p| p.id == s.id))).collect();
        None
    };
    report.snapped.extend(hidden_snapped);
    report.changed_workspace = !plans.is_empty() || !co_plans.is_empty() || !deletions.is_empty();
    report.components.sort_by_key(|c| c.id.to_string());
    Ok(report)
}

/// Squash a fast-forwarded head (legacy squashOneComp): its parents become the common snap (else, onto a
/// lane, main's head; else none), the original parents kept in `squashed`, a log entry in `modified`.
/// The Version's hash doesn't cover parents, so it's rewritten in place. None: nothing to squash.
#[allow(clippy::too_many_arguments)]
pub(crate) fn squash_version(
    repo: &Repository,
    id: &ComponentId,
    head: &str,
    common: Option<&str>,
    target_only: usize,
    onto_lane: bool,
    other_lane: &Value,
    who: &crate::lane::Identity,
    date: &str,
    replace_message: Option<&str>,
) -> Result<Option<RawObject>> {
    let Some(v) = Version::load(repo, head)? else { return Ok(None) };
    let parents: Vec<Value> = v.value["parents"].as_array().cloned().unwrap_or_default();
    if target_only == 1 && common.is_some() && parents.len() == 1 {
        return Ok(None);
    }
    let new_parents: Vec<Value> = match common {
        Some(c) => vec![c.into()],
        None if onto_lane => ModelComponent::load(repo, id)?.and_then(|m| m.head()).map(|h| vec![Value::from(h)]).unwrap_or_default(),
        None => vec![],
    };
    let mut value = v.value.clone();
    value["parents"] = Value::Array(new_parents);
    value["squashed"] = json!({ "previousParents": parents, "laneId": other_lane });
    let mut log = Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert("date".into(), date.into());
    let lane_str = format!("{}/{}", other_lane["scope"].as_str().unwrap_or_default(), other_lane["name"].as_str().unwrap_or_default());
    log.insert("message".into(), format!("squashed during merge from {}", lane_str.trim_start_matches('/')).into());
    let modified = value.as_object_mut().expect("version").entry("modified").or_insert_with(|| json!([]));
    if let Some(m) = modified.as_array_mut() {
        m.push(Value::Object(log));
    }
    // legacy setSquashed's replaceMessage: a second modification entry keeps the original message
    if let Some(msg) = replace_message {
        let original = value["log"]["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("<empty>").to_string();
        if let Some(m) = value["modified"].as_array_mut() {
            m.push(json!({ "date": crate::lane::now_ms(), "message": format!("squashing: replacing the original log.message, which was: \"{original}\"") }));
        }
        value["log"]["message"] = json!(msg);
    }
    // the Version as legacy writes one it loaded (Version.parse + toObject): a dependency keeps its id and relative
    // paths only, the fields in toObject's order
    for k in ["dependencies", "devDependencies"] {
        for d in value[k].as_array_mut().into_iter().flatten() {
            if let Some(o) = d.as_object_mut() {
                o.shift_remove("packageName");
                o.shift_remove("versionRange");
            }
        }
    }
    let value = crate::snap::reorder_version(value);
    Ok(Some(RawObject::json(ObjectType::Version, head.to_string(), &value)?))
}

/// The other side deleted a component the current lane changed since (`ours` and `theirs` diverged): the
/// unmerged.json entry that makes the snap recording the deletion a merge snap - both heads its parents, `merge
/// <lane>` its message, the merged config (the remove aspect's included) applied - as legacy merges it like any
/// diverged component. None when they didn't diverge.
#[allow(clippy::too_many_arguments)]
fn deletion_merge_entry(
    repo: &Repository,
    remote: &crate::remote::Remote,
    id: &ComponentId,
    (ours, theirs): (&str, &str),
    other_id: &Option<LaneId>,
    (current_name, other_name): (&str, &str),
    should_squash: bool,
    ctx: &crate::merge::MergeContext,
) -> Result<Option<Value>> {
    let graph = VersionGraph::load(repo, id)?;
    let Ok(d) = diverge(&graph, Some(ours), Some(theirs)) else { return Ok(None) };
    if !d.is_diverged() {
        return Ok(None);
    }
    let Some(common) = graph.common(ours, theirs)? else { return Ok(None) };
    for h in [ours, theirs, common.as_str()] {
        let _ = crate::checkout::ensure_version(repo, remote, id, h);
    }
    let load = |h: &str| -> Result<Version> { Version::load(repo, h)?.ok_or_else(|| anyhow!("Version {h} of {id} isn't in the local scope")) };
    let (base, current, other) = (load(&common)?, load(ours)?, load(theirs)?);
    let (scope, name) = other_id.as_ref().map(|l| (l.scope.clone(), l.name.clone())).unwrap_or_else(|| (id.scope.clone(), "main".into()));
    let labels = (format!("{ours} ({current_name})"), format!("{theirs} ({other_name})"));
    let plan = crate::merge::plan_merge(repo, id, "", &labels, theirs, (scope.clone(), name.clone()), &base, &current, &other, Some(Strategy::Manual), ctx, None)?;
    Ok(Some(json!({
        "id": { "name": id.name, "scope": id.scope },
        "head": theirs,
        "laneId": { "scope": scope, "name": name },
        "shouldSquash": should_squash,
        "mergedConfig": Value::Object(plan.config.merged_config()),
    })))
}

/// `<scope>/last-merged` (legacy LastMerged): .bitmap, workspace.jsonc, the current lane object, staged-snaps
/// and the lane's staged config before the merge - either tool's merge-abort restores it. A manifest-mode workspace
/// has no .bitmap: what stands for it is bit.lock (saved below) and the scope's local lane state; the manifests
/// are component files, which merge-abort's checkout puts back.
fn save_last_merged(ws: &Workspace, repo: &Repository, lane: Option<&Lane>) -> Result<()> {
    let dir = repo.path.join("last-merged");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    if ws.is_manifest_mode() {
        let state = crate::workspace::manifest::state_path(&ws.scope_path);
        if state.exists() {
            std::fs::copy(&state, dir.join(MANIFEST_STATE))?;
        }
    } else {
        std::fs::copy(ws.root.join(crate::workspace::BITMAP), dir.join("bitmap"))?;
    }
    if ws.root.join(crate::workspace::WORKSPACE_JSONC).exists() {
        std::fs::copy(ws.root.join(crate::workspace::WORKSPACE_JSONC), dir.join("workspace.jsonc"))?;
    }
    // bitx's own: the install after the merge records the merged versions' packages in bit.lock
    if ws.root.join(crate::workspace::manifest::LOCK).exists() {
        std::fs::copy(ws.root.join(crate::workspace::manifest::LOCK), dir.join("bit.lock"))?;
    }
    if let Some(l) = lane {
        if let Some(bytes) = repo.read_compressed(&l.hash)? {
            std::fs::write(dir.join("lane"), bytes)?;
        }
    }
    if repo.path.join("staged-snaps").exists() {
        std::fs::copy(repo.path.join("staged-snaps"), dir.join("staged-snaps"))?;
    }
    let staged_config = staged_config_path(repo, lane.map(|l| &l.id));
    if staged_config.exists() {
        std::fs::copy(&staged_config, dir.join("staged-config.json"))?;
    }
    // merging into main moves main's heads, which live in the components' objects: those too
    if lane.is_none() {
        let comps = dir.join("components");
        std::fs::create_dir_all(&comps)?;
        for e in ws.bitmap()?.entries.iter() {
            let hash = e.id().object_hash();
            if let Some(bytes) = repo.read_compressed(&hash)? {
                std::fs::write(comps.join(&hash), bytes)?;
            }
        }
    }
    Ok(())
}

/// last-merged's copy of a manifest-mode workspace's local lane state
const MANIFEST_STATE: &str = "workspace-state.json";
/// last-merged's record of a manifest-mode merge's writes: each file it writes or deletes (`files/<n>`: the file as
/// it was), and the directories it creates
const WRITES: &str = "writes.json";

fn join_rel(root_dir: &str, rel: &str) -> String {
    if root_dir.is_empty() || root_dir == crate::workspace::files::WORKSPACE_ROOT_DIR { rel.to_string() } else { format!("{root_dir}/{rel}") }
}

/// A merge into a package Bit doesn't version here (new in this workspace, only on another lane, or a directory the
/// merge would create a package in that has files) stops before overwriting or deleting its files when they differ from the merge's: they
/// are the user's, and nothing could bring them back (as checkout stops on conflicts).
fn refuse_untracked_overwrites(ws: &Workspace, repo: &Repository, bitmap: &crate::workspace::bitmap::BitMap, plans: &[crate::checkout::Plan]) -> Result<()> {
    let mut clashes: Vec<String> = Vec::new();
    for p in plans {
        let entry = bitmap.entries.iter().find(|e| e.id() == p.id);
        // (not versioned here: new, or only on another lane - its files kept on this one)
        let unversioned = p.new_entry || entry.is_some_and(|e| e.version().is_empty() || !e.is_available_on_current_lane());
        if !unversioned {
            continue;
        }
        // a lane-only one's kept files are Bit's own when they're the version it was checked out at
        let checked_out: HashMap<String, Vec<u8>> = entry
            .filter(|e| !p.new_entry && !e.version().is_empty())
            .and_then(|e| {
                let model = ModelComponent::load(repo, &p.id).ok().flatten()?;
                let hash = model.resolve(e.version()).unwrap_or_else(|| e.version().to_string());
                Version::load(repo, &hash).ok().flatten()
            })
            .map(|v| v.files().into_iter().filter_map(|f| Some((f.relative_path.clone(), repo.load_required(&f.hash).ok()?.body))).collect())
            .unwrap_or_default();
        for (rel, content) in &p.writes {
            let path = join_rel(&p.root_dir, rel);
            let Ok(existing) = std::fs::read(ws.root.join(&path)) else { continue };
            if content.as_deref() != Some(existing.as_slice()) && checked_out.get(rel) != Some(&existing) {
                clashes.push(path);
            }
        }
    }
    if clashes.is_empty() {
        return Ok(());
    }
    clashes.sort();
    let shown = if clashes.len() > 8 { format!("{}\n  … +{} more", clashes[..8].join("\n  "), clashes.len() - 8) } else { clashes.join("\n  ") };
    bail!("the merge would overwrite files of packages Bit doesn't version here, which differ from the merged ones and from the versions they were checked out at:\n  {shown}\nnothing was written. move them away (or snap them first), then merge again")
}

/// Into last-merged ([`WRITES`]): each file the merge writes (`writes`: workspace-relative path → its new content,
/// None to delete) or removes with a directory (`removed_dirs`), as it is now, with a hash of what the merge writes;
/// and the directories the merge creates.
fn record_merge_writes(ws: &Workspace, repo: &Repository, writes: &[(String, Option<&[u8]>)], removed_dirs: &[String]) -> Result<()> {
    let dir = repo.path.join("last-merged");
    if !dir.is_dir() {
        return Ok(());
    }
    let files_dir = dir.join("files");
    std::fs::create_dir_all(&files_dir)?;
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut created_dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut add = |rel: String, wrote: Option<&[u8]>, entries: &mut Vec<serde_json::Value>| -> Result<()> {
        if rel.contains("..") || !seen.insert(rel.clone()) {
            return Ok(());
        }
        let abs = ws.root.join(&rel);
        let backup = match std::fs::read(&abs) {
            Ok(bytes) => {
                let name = entries.len().to_string();
                std::fs::write(files_dir.join(&name), bytes)?;
                Some(name)
            }
            Err(_) => None,
        };
        // the directories it creates for a new file
        if backup.is_none() && wrote.is_some() {
            let mut at = std::path::Path::new(&rel).parent();
            while let Some(d) = at.filter(|d| !d.as_os_str().is_empty()) {
                if ws.root.join(d).exists() {
                    break;
                }
                created_dirs.insert(d.to_string_lossy().replace('\\', "/"));
                at = d.parent();
            }
        }
        entries.push(serde_json::json!({ "path": rel, "backup": backup, "wrote": wrote.map(crate::hash::sha1_hex) }));
        Ok(())
    };
    for (rel, content) in writes {
        add(rel.clone(), *content, &mut entries)?;
    }
    for d in removed_dirs.iter().filter(|d| !d.is_empty() && d.as_str() != "." && !d.contains("..")) {
        for f in walk_files(&ws.root.join(d)) {
            let rel = f.strip_prefix(&ws.root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
            add(rel, None, &mut entries)?;
        }
    }
    let record = serde_json::json!({ "files": entries, "createdDirs": created_dirs.into_iter().collect::<Vec<_>>() });
    std::fs::write(dir.join(WRITES), crate::json::stringify_indent(&record, 2)?)?;
    Ok(())
}

/// The files under `dir` (not node_modules)
fn walk_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() && e.file_name() != "node_modules" => stack.push(p),
                Ok(t) if t.is_file() => out.push(p),
                _ => {}
            }
        }
    }
    out
}

/// What `lane merge-abort` did with the merge's files.
#[derive(Debug, Default)]
pub struct MergeAbort {
    /// directories removed (the merge created them, and they held only its files)
    pub removed: Vec<String>,
    /// files and directories of the merge's left as they are: (path, why)
    pub kept: Vec<(String, String)>,
}

/// Manifest mode: each file the merge wrote or deleted back as it was - one changed since the merge stays, and says
/// so - and each directory it created removed once empty (one holding anything else stays, and says so). Nothing
/// else in the workspace is touched.
fn restore_merge_writes(ws: &Workspace, dir: &std::path::Path, out: &mut MergeAbort) -> Result<()> {
    let Some(record) = crate::repo::read_json_opt(&dir.join(WRITES))? else { return Ok(()) };
    for f in record["files"].as_array().into_iter().flatten() {
        let Some(rel) = f["path"].as_str().filter(|r| !r.contains("..")) else { continue };
        let abs = ws.root.join(rel);
        let now = std::fs::read(&abs).ok();
        let wrote = f["wrote"].as_str();
        // still as the merge left it: written with that content, or deleted
        let as_merged = match (wrote, &now) {
            (Some(h), Some(b)) => crate::hash::sha1_hex(b) == h,
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        match f["backup"].as_str() {
            Some(name) => {
                let before = std::fs::read(dir.join("files").join(name))?;
                if now.as_deref() == Some(before.as_slice()) {
                    continue;
                }
                if as_merged || now.is_none() {
                    if let Some(parent) = abs.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&abs, before)?;
                } else {
                    out.kept.push((rel.to_string(), "changed since the merge".into()));
                }
            }
            None => match now {
                None => {}
                Some(_) if as_merged => std::fs::remove_file(&abs)?,
                Some(_) => out.kept.push((rel.to_string(), "the merge created it, and it changed since".into())),
            },
        }
    }
    // the directories it created, deepest first: gone once empty
    let mut dirs: Vec<&str> = record["createdDirs"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).filter(|d| !d.contains("..")).collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.len()));
    let tops: Vec<&str> = dirs.iter().copied().filter(|d| !dirs.iter().any(|o| o != d && d.starts_with(&format!("{o}/")))).collect();
    for d in &dirs {
        let _ = std::fs::remove_dir(ws.root.join(d));
    }
    for d in tops {
        if ws.root.join(d).exists() {
            out.kept.push((d.to_string(), "it has files the merge didn't write".into()));
        } else {
            out.removed.push(d.to_string());
        }
    }
    Ok(())
}

fn staged_config_path(repo: &Repository, lane: Option<&LaneId>) -> std::path::PathBuf {
    match lane {
        Some(l) => repo.path.join("staged-config").join(&l.scope).join(format!("{}.json", l.name)),
        None => repo.path.join("staged-config").join("main.json"),
    }
}

/// Restore `name` from last-merged to `to`, or remove `to` when the snapshot had none.
fn restore_or_remove(dir: &std::path::Path, name: &str, to: &std::path::Path) -> Result<()> {
    if dir.join(name).exists() {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(dir.join(name), to)?;
    } else if to.exists() {
        std::fs::remove_file(to)?;
    }
    Ok(())
}

/// `bitx lane merge-abort`: the workspace back to the state before the last lane merge.
/// `bitx lane merge-move <new-lane>` (legacy, experimental): the current merge state - the merge snaps, the merge
/// still in progress, the workspace - moves to a new lane forked from the current one; the current lane goes back to
/// what it was before the last lane merge.
pub fn merge_move(ws: &Workspace, new_name: &str, scope: Option<&str>) -> Result<crate::lane::CreatedLane> {
    let repo = Repository::open(&ws.scope_path)?;
    let dir = repo.path.join("last-merged");
    let current = ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)).ok_or_else(|| anyhow!("merge-move works on a lane: the current lane is the one reset"))?;
    let lane = Lane::load(&repo, &current)?.ok_or_else(|| anyhow!("lane {current} isn't in the local scope"))?;
    let before = std::fs::read(dir.join("lane")).map_err(|_| anyhow!("unable to merge-move: there's no lane-merge to move (or {BIT} export ran since)"))?;
    // the new lane starts from the current state, then the current lane is put back
    let created = crate::lane::create(ws, new_name, scope)?;
    let path = repo.object_path(&lane.hash);
    let _ = std::fs::remove_file(&path);
    repo.write_compressed(&lane.hash, &before)?;
    Ok(created)
}

pub fn merge_abort(ws: &Workspace, remote: &crate::remote::Remote) -> Result<MergeAbort> {
    let repo = Repository::open(&ws.scope_path)?;
    let dir = repo.path.join("last-merged");
    if !dir.is_dir() {
        bail!("unable to abort the last lane-merge: there's no lane-merge to abort (or {BIT} export ran since)");
    }
    // (manifest mode: bit.lock stands for .bitmap)
    let manifest_mode = ws.is_manifest_mode();
    if !manifest_mode && !dir.join("bitmap").exists() {
        bail!("unable to abort the last lane-merge: the bitmap is missing from {}", dir.display());
    }
    if manifest_mode && !dir.join("bit.lock").exists() {
        bail!("unable to abort the last lane-merge: bit.lock is missing from {}", dir.display());
    }
    let current = ws.bitmap()?;
    let lane_id = current.lane_id().and_then(|l| LaneId::parse(&l));
    if let Some(l) = &lane_id {
        let lane = Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?;
        let bytes = std::fs::read(dir.join("lane")).map_err(|_| anyhow!("unable to abort the last lane-merge: the lane is missing from {}", dir.display()))?;
        repo.write_compressed(&lane.hash, &bytes)?;
        // the hidden snaps the merge made are gone with it
        let hidden: Vec<String> = repo.load_required(&lane.hash)?.json_value()?["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect();
        crate::cascade::keep_only(&repo, l, &hidden)?;
    }
    restore_or_remove(&dir, "staged-snaps", &repo.path.join("staged-snaps"))?;
    // main's heads as they were (a merge into main moved them)
    if lane_id.is_none() {
        for e in std::fs::read_dir(dir.join("components")).into_iter().flatten().flatten() {
            let hash = e.file_name().to_string_lossy().to_string();
            let path = repo.object_path(&hash);
            let _ = std::fs::remove_file(&path);
            repo.write_compressed(&hash, &std::fs::read(e.path())?)?;
        }
    }
    restore_or_remove(&dir, "staged-config.json", &staged_config_path(&repo, lane_id.as_ref()))?;
    // components the merge added: their directories go
    let mut out = MergeAbort::default();
    if manifest_mode {
        // (only what the merge itself created goes: discovery also finds the packages the user added)
        std::fs::copy(dir.join("bit.lock"), ws.root.join(crate::workspace::manifest::LOCK))?;
        restore_or_remove(&dir, MANIFEST_STATE, &crate::workspace::manifest::state_path(&ws.scope_path))?;
        restore_merge_writes(ws, &dir, &mut out)?;
    } else {
        std::fs::copy(dir.join("bitmap"), ws.root.join(crate::workspace::BITMAP))?;
        let old_dirs: HashSet<String> = ws.bitmap()?.entries.iter().map(|e| e.root_dir().to_string()).collect();
        for e in current.entries.iter().filter(|e| e.root_dir() != "." && !old_dirs.contains(e.root_dir())) {
            let _ = std::fs::remove_dir_all(ws.root.join(e.root_dir()));
            out.removed.push(e.root_dir().to_string());
        }
    }
    if dir.join("workspace.jsonc").exists() {
        std::fs::copy(dir.join("workspace.jsonc"), ws.root.join(crate::workspace::WORKSPACE_JSONC))?;
    }
    // (a snapshot taken before bitx kept bit.lock has none: the current one stays)
    if dir.join("bit.lock").exists() {
        std::fs::copy(dir.join("bit.lock"), ws.root.join(crate::workspace::manifest::LOCK))?;
    }
    let mut unmerged = Unmerged::load(&repo)?;
    unmerged.remove_all();
    unmerged.write(&repo)?;
    let _ = std::fs::remove_file(ws.root.join("merge-conflict"));
    std::fs::remove_dir_all(&dir)?;
    // the files back to the restored versions (manifest mode: done above, file by file)
    if !manifest_mode {
        let _ = crate::checkout::checkout(ws, remote, &crate::checkout::Options { to: crate::checkout::To::Reset, patterns: vec![], all: true, strategy: crate::checkout::Strategy::None, workspace_only: false });
    }
    Ok(out)
}

/// A workspace component main has snaps for that the current lane doesn't (legacy's pending updates from main)
#[derive(Debug, Clone)]
pub struct PendingUpdate {
    pub id: ComponentId,
    /// snaps on main only
    pub main_ahead: usize,
    /// snaps on the lane only (> 0: diverged)
    pub lane_ahead: usize,
    /// the snaps on main only, and on the lane only (legacy's divergeData snapsOnTargetOnly / snapsOnSourceOnly)
    pub main_snaps: Vec<String>,
    pub lane_snaps: Vec<String>,
    /// the last snap both have, when diverged
    pub common: Option<String>,
    /// why the histories couldn't be compared
    pub error: Option<String>,
}

/// `bitx status --updates` (legacy `bit status --lanes`, listUpdatesFromMainPending): on a lane, the workspace's
/// exported components whose main head has snaps their checked-out version doesn't. Fetches main's heads and
/// histories into the scope (as a merge would); nothing in the workspace changes.
pub fn updates_from_main(ws: &Workspace, remote: &crate::remote::Remote) -> Result<Vec<PendingUpdate>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    if bitmap.lane_id().is_none() {
        return Ok(vec![]);
    }
    // a component during a merge resolves first, before more updates from main
    let unmerged = Unmerged::load(&repo)?;
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| !e.is_new() && !e.id().scope.is_empty() && unmerged.entry(&e.id()).is_none()).collect();
    let ids: Vec<ComponentId> = entries.iter().map(|e| e.id()).collect();
    crate::progress::phase(format!("fetching main's heads of {} components", ids.len()), 0);
    crate::import::fetch_main_heads(&repo, remote, &ids)?;
    // the histories the scope doesn't have yet (a main head its local graph doesn't know), all scopes at once
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in &entries {
        let id = e.id();
        let Some(main_head) = ModelComponent::load(&repo, &id)?.and_then(|m| m.head()) else { continue };
        if !VersionGraph::load(&repo, &id).is_ok_and(|g| g.knows(&main_head)) {
            by_scope.entry(id.scope.clone()).or_default().push(crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes()));
        }
    }
    if !by_scope.is_empty() {
        use rayon::prelude::*;
        crate::progress::phase(format!("fetching the histories of {} components", by_scope.values().map(|v| v.len()).sum::<usize>()), 0);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(32).build()?;
        pool.install(|| {
            by_scope.par_iter().for_each(|(scope, hashes)| {
                let _ = crate::import::fetch_objects_into(&repo, remote, scope, None, hashes);
            })
        });
    }
    crate::progress::phase("comparing histories", 0);
    let compare = |e: &&crate::workspace::bitmap::BitMapEntry| -> Option<PendingUpdate> {
        let id = e.id();
        let model = ModelComponent::load(&repo, &id).ok()??;
        let main_head = model.head()?;
        let lane_head = model.resolve(e.version())?;
        let graph = VersionGraph::load(&repo, &id).ok()?;
        match diverge(&graph, Some(&lane_head), Some(&main_head)) {
            Ok(d) if d.target_only.is_empty() => None,
            Ok(d) => {
                let common = if d.is_diverged() { graph.common(&lane_head, &main_head).ok()? } else { None };
                // diverged with no snap in common (created on each side separately): legacy's NoCommonSnap
                let error = (d.is_diverged() && common.is_none()).then(|| NO_COMMON_SNAP.to_string());
                Some(PendingUpdate { id, main_ahead: d.target_only.len(), lane_ahead: d.source_only.len(), main_snaps: d.target_only.clone(), lane_snaps: d.source_only.clone(), common, error })
            }
            Err(err) => Some(PendingUpdate { id, main_ahead: 0, lane_ahead: 0, main_snaps: vec![], lane_snaps: vec![], common: None, error: Some(format!("{err:#}")) }),
        }
    };
    let mut out: Vec<PendingUpdate> = {
        use rayon::prelude::*;
        entries.par_iter().filter_map(compare).collect()
    };
    out.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
    Ok(out)
}

/// `bitx status --lanes` (legacy updatesFromForked): on a lane forked from another lane, the components that lane
/// has snaps for that the current lane doesn't. Reads the forked-from lane on its remote and fetches the histories
/// it needs; nothing in the workspace changes.
pub fn updates_from_forked(ws: &Workspace, remote: &crate::remote::Remote) -> Result<Vec<PendingUpdate>> {
    let repo = Repository::open(&ws.scope_path)?;
    let Some(current_id) = ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)) else { return Ok(vec![]) };
    let Some(current) = Lane::load(&repo, &current_id)? else { return Ok(vec![]) };
    let Some(forked) = current.forked_from.clone() else { return Ok(vec![]) };
    let lanes = match remote.list_lanes(&forked.scope, &[forked.to_string()]) {
        Ok(l) => l,
        Err(e) if format!("{e:#}").contains("was not found") => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let Some((_, forked_comps)) = lanes.into_iter().find(|(id, _)| id.name == forked.name) else { return Ok(vec![]) };
    // histories the scope doesn't have yet (the forked lane's newer snaps), per scope
    let mut by_scope: BTreeMap<(String, Option<String>), Vec<String>> = BTreeMap::new();
    for (id, head) in &forked_comps {
        if !VersionGraph::load(&repo, id).is_ok_and(|g| g.knows(head)) {
            by_scope.entry((id.scope.clone(), None)).or_default().push(crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes()));
        }
    }
    crate::import::fetch_objects_bulk(&repo, remote, &by_scope);
    let mut out = Vec::new();
    for (id, forked_head) in &forked_comps {
        let Some(ours) = current.head_of(id).cloned() else { continue };
        if ours == *forked_head {
            continue;
        }
        let graph = VersionGraph::load(&repo, id)?;
        match diverge(&graph, Some(&ours), Some(forked_head)) {
            Ok(d) if d.target_only.is_empty() => {}
            Ok(d) => {
                let common = if d.is_diverged() { graph.common(&ours, forked_head)? } else { None };
                let error = (d.is_diverged() && common.is_none()).then(|| NO_COMMON_SNAP.to_string());
                out.push(PendingUpdate { id: id.clone(), main_ahead: d.target_only.len(), lane_ahead: d.source_only.len(), main_snaps: d.target_only.clone(), lane_snaps: d.source_only.clone(), common, error });
            }
            Err(err) => out.push(PendingUpdate { id: id.clone(), main_ahead: 0, lane_ahead: 0, main_snaps: vec![], lane_snaps: vec![], common: None, error: Some(format!("{err:#}")) }),
        }
    }
    out.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
    Ok(out)
}

/// A lane's components in the Lane object's order (legacy keeps it).
pub(crate) fn lane_components(repo: &Repository, lane: &Lane) -> Result<Vec<(ComponentId, String)>> {
    let v = repo.load_required(&lane.hash)?.json_value()?;
    Ok(v["components"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .filter_map(|c| Some((ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?), c["head"].as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default())
}

/// `main`, `scope/name`, or a local lane's name.
pub(crate) fn resolve_lane(repo: &Repository, ws: &Workspace, s: &str) -> Result<Option<LaneId>> {
    if s == crate::heads::DEFAULT_LANE {
        return Ok(None);
    }
    if let Some(id) = LaneId::parse(s) {
        return Ok(Some(id));
    }
    // a local name or alias (scope.json's tracking), like legacy parseLaneIdFromString
    if let Some(sj) = crate::repo::read_json_opt(&repo.path.join("scope.json"))? {
        if let Some(t) = sj["lanes"]["tracking"].as_array().and_then(|t| t.iter().find(|t| t["localLane"] == s)) {
            if let (Some(scope), Some(name)) = (t["remoteScope"].as_str(), t["remoteLane"].as_str()) {
                return Ok(Some(LaneId { scope: scope.into(), name: name.into() }));
            }
        }
    }
    let index = repo.read_index()?;
    let found: Vec<LaneId> = index.lanes.iter().filter(|l| l.name == s).filter_map(|l| Some(LaneId { scope: l.scope.clone()?, name: l.name.clone() })).collect();
    match found.as_slice() {
        [one] => Ok(Some(one.clone())),
        [] => Ok(Some(LaneId { scope: ws.default_scope()?.ok_or_else(|| anyhow!("lane \"{s}\": use its full id (scope/{s})"))?, name: s.to_string() })),
        _ => bail!("more than one local lane is named \"{s}\": use the full id"),
    }
}

/// The dependencies of the picked components' versions to merge (the head only when squashing) that the other
/// lane changed and the pattern leaves out (legacy filterComponentsStatus): (dependency, dependent, from its head).
fn lane_deps_outside_pattern(
    repo: &Repository,
    remote: &crate::remote::Remote,
    other_heads: &[(ComponentId, String)],
    current_heads: &BTreeMap<ComponentId, String>,
    picked: &HashSet<ComponentId>,
    should_squash: bool,
) -> Result<Vec<(ComponentId, ComponentId, bool)>> {
    let other_head_of: BTreeMap<&ComponentId, &String> = other_heads.iter().map(|(id, h)| (id, h)).collect();
    let mut out: Vec<(ComponentId, ComponentId, bool)> = Vec::new();
    let mut picked_sorted: Vec<&ComponentId> = picked.iter().collect();
    picked_sorted.sort_by_key(|id| id.to_string());
    for id in picked_sorted {
        let Some(other_head) = other_head_of.get(id).map(|h| h.to_string()) else { continue };
        let targets: Vec<String> = match current_heads.get(id) {
            _ if should_squash => vec![other_head.clone()],
            Some(current) => diverge(&VersionGraph::load(repo, id)?, Some(current), Some(&other_head))?.target_only,
            None => vec![other_head.clone()],
        };
        for version in targets {
            if current_heads.get(id) == Some(&version) {
                continue;
            }
            if Version::load(repo, &version)?.is_none() {
                let _ = crate::checkout::fetch_version(repo, remote, id, &version);
            }
            let Some(v) = Version::load(repo, &version)? else { continue };
            for d in v.value["flattenedDependencies"].as_array().into_iter().flatten() {
                let (Some(scope), Some(name), Some(dep_version)) = (d["scope"].as_str(), d["name"].as_str(), d["version"].as_str()) else { continue };
                let dep = ComponentId::new(scope, name);
                if picked.contains(&dep) || !other_head_of.contains_key(&dep) || out.iter().any(|(x, _, _)| *x == dep) {
                    continue;
                }
                if is_id_on_lane(repo, &dep, dep_version, other_head_of[&dep])? {
                    out.push((dep, id.clone(), version == other_head));
                }
            }
        }
    }
    Ok(out)
}

/// Whether `version` of `id` was made on the lane whose head is `lane_head` rather than on main (legacy
/// Scope.isIdOnLane).
pub(crate) fn is_id_on_lane(repo: &Repository, id: &ComponentId, version: &str, lane_head: &str) -> Result<bool> {
    let Some(main_head) = ModelComponent::load(repo, id)?.and_then(|m| m.head()) else { return Ok(true) };
    if main_head == version || !crate::hash::is_hash(version) {
        return Ok(false);
    }
    if lane_head == version {
        return Ok(true);
    }
    Ok(diverge(&VersionGraph::load(repo, id)?, Some(lane_head), Some(&main_head))?.source_only.iter().any(|h| h == version))
}

/// legacy MissingCompsToMerge
fn missing_comps_to_merge(deps: &[(ComponentId, ComponentId, bool)]) -> String {
    let mut from_head: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut from_history: Vec<String> = Vec::new();
    for (dep, dependent, head) in deps {
        if *head {
            from_head.entry(dep.to_string()).or_default().push(dependent.to_string());
        } else if !from_history.contains(&dep.to_string()) {
            from_history.push(dep.to_string());
        }
    }
    let head_str = if from_head.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = from_head.iter().map(|(d, of)| format!("{d} => (dependency of: {})", of.join(", "))).collect();
        format!("The following are missing dependencies from the head version:\n{}", items.join("\n"))
    };
    let history_str = if from_history.is_empty() {
        String::new()
    } else {
        format!("\nThe following are dependencies from previous versions, which you can avoid merging by using --squash flag:\n{}", from_history.join("\n"))
    };
    format!("Failed to merge the lane partially as some components have dependencies which were not included.\nconsider adding \"--include-deps\" flag to include them.\n\n{head_str}\n{history_str}")
}

/// Whether `ours` and `theirs` of `id` share no snap, after fetching the history the local scope may lack.
fn unrelated_to(repo: &Repository, remote: &crate::remote::Remote, id: &ComponentId, ours: &str, theirs: &str, ours_lane: &Option<LaneId>, theirs_lane: &Option<LaneId>) -> bool {
    let shared = || VersionGraph::load(repo, id).and_then(|g| share_history(&g, ours, theirs)).unwrap_or(true);
    if shared() {
        return false;
    }
    let _ = crate::import::fetch_missing_history(repo, remote, id, ours, ours_lane.as_ref());
    let _ = crate::import::fetch_missing_history(repo, remote, id, theirs, theirs_lane.as_ref());
    !shared()
}

/// The objects comparing `pairs` (component, current head, other head) needs, fetched in bulk before the
/// per-component comparison (legacy importObjectsFromMainIfExist, then importWithoutDeps of the common snaps - a
/// few requests per scope, not several per component):
/// 1. the heads missing locally, with the VersionHistory of each component whose history doesn't list both heads -
///    from the component's scope, and from each lane's scope with the lane (a lane in another scope keeps its own
///    snaps' history);
/// 2. for heads that still share no snap (the histories are genuinely incomplete), the snaps themselves, walked in
///    parallel across components;
/// 3. the common snaps and the files of the heads and common snaps.
///
/// The comparison's own fetches then find everything local. Returns the components whose history was walked in
/// step 2 (the comparison doesn't walk it again).
pub(crate) fn prefetch_for_compare(repo: &Repository, remote: &crate::remote::Remote, pairs: &[(ComponentId, String, String)], current: Option<&LaneId>, other: Option<&LaneId>) -> HashSet<ComponentId> {
    use rayon::prelude::*;
    type Wanted = BTreeMap<(String, Option<String>), Vec<String>>;
    let want = |w: &mut Wanted, scope: &str, lane: Option<&LaneId>, hash: String| w.entry((scope.to_string(), lane.map(|l| l.to_string()))).or_default().push(hash);
    let history_hash = |id: &ComponentId| crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let pairs: Vec<&(ComponentId, String, String)> = pairs.iter().filter(|(id, _, _)| !id.scope.is_empty()).collect();
    if pairs.is_empty() {
        return HashSet::new();
    }
    crate::progress::phase(format!("fetching the histories of {} components", pairs.len()), 0);
    let mut wanted = Wanted::new();
    for (id, cur, oth) in &pairs {
        // (a head from its component's scope, and from its lane's when the lane is elsewhere: a lane's snaps are there)
        for (h, lane) in [(cur, current), (oth, other)] {
            if !repo.has(h) {
                want(&mut wanted, &id.scope, None, h.clone());
                if let Some(l) = lane.filter(|l| l.scope != id.scope) {
                    want(&mut wanted, &l.scope, Some(l), h.clone());
                }
            }
        }
        if VersionGraph::load(repo, id).is_ok_and(|g| g.knows(cur) && g.knows(oth)) {
            continue;
        }
        want(&mut wanted, &id.scope, None, history_hash(id));
        for lane in [current, other].into_iter().flatten().filter(|l| l.scope != id.scope) {
            want(&mut wanted, &lane.scope, Some(lane), history_hash(id));
        }
    }
    dedup_wanted(&mut wanted);
    crate::import::fetch_objects_bulk(repo, remote, &wanted);

    let apart: Vec<&&(ComponentId, String, String)> = pairs.iter().filter(|(id, cur, oth)| !VersionGraph::load(repo, id).and_then(|g| share_history(&g, cur, oth)).unwrap_or(true)).collect();
    if !apart.is_empty() {
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(8).build() {
            pool.install(|| {
                apart.par_iter().for_each(|(id, cur, oth)| {
                    let _ = crate::import::fetch_missing_history(repo, remote, id, cur, current);
                    let _ = crate::import::fetch_missing_history(repo, remote, id, oth, other);
                })
            });
        }
    }

    // the common snaps, then every file the heads and common snaps reference that isn't local
    let commons: Vec<(&ComponentId, Option<String>)> = pairs.par_iter().map(|(id, cur, oth)| (id, VersionGraph::load(repo, id).ok().and_then(|g| g.common(cur, oth).ok().flatten()))).collect();
    let mut wanted = Wanted::new();
    for (id, common) in &commons {
        if let Some(c) = common.as_ref().filter(|c| !repo.has(c)) {
            want(&mut wanted, &id.scope, None, c.clone());
        }
    }
    crate::import::fetch_objects_bulk(repo, remote, &wanted);
    let mut wanted = Wanted::new();
    for ((id, cur, oth), (_, common)) in pairs.iter().zip(&commons) {
        for (h, lane) in [(Some(cur), current), (Some(oth), other), (common.as_ref(), None)] {
            let Some(h) = h else { continue };
            for f in Version::load(repo, h).ok().flatten().map(|v| v.files()).unwrap_or_default() {
                if !repo.has(&f.hash) {
                    want(&mut wanted, &id.scope, None, f.hash.clone());
                    if let Some(l) = lane.filter(|l| l.scope != id.scope) {
                        want(&mut wanted, &l.scope, Some(l), f.hash);
                    }
                }
            }
        }
    }
    dedup_wanted(&mut wanted);
    crate::import::fetch_objects_bulk(repo, remote, &wanted);
    apart.into_iter().map(|(id, _, _)| id.clone()).collect()
}

/// Each scope's hashes asked once.
fn dedup_wanted(wanted: &mut BTreeMap<(String, Option<String>), Vec<String>>) {
    for hashes in wanted.values_mut() {
        hashes.sort();
        hashes.dedup();
    }
}

/// Whether two heads have a snap in common.
fn share_history(graph: &VersionGraph, a: &str, b: &str) -> Result<bool> {
    Ok(graph.common(a, b)?.is_some())
}

/// Whether `theirs` descends from `own` (the remote lane moved on from our head).
fn remote_is_ahead(repo: &Repository, id: &ComponentId, own: &str, theirs: &str) -> bool {
    crate::heads::VersionGraph::load(repo, id).and_then(|g| g.ancestors(theirs)).is_ok_and(|a| a.iter().any(|h| h == own))
}
