//! `bitx checkout <to> [patterns]` (legacy `bit checkout`): move workspace components to another version
//! - `head` (after fetching the remote), `head~N`, `latest` (semver), a specific version - or `reset` them
//! to the version they're at, dropping local changes.
//!
//! A component without local changes gets the target's files (files the target doesn't have are deleted).
//! A modified one is merged file by file: base = the version it's at, ours = the workspace, theirs = the
//! target. Conflicts stop the checkout before anything is written unless a strategy is given: `manual`
//! (conflict markers), `ours` or `theirs`; `--force-ours` keeps the workspace files as they are and
//! `--force-theirs` overwrites them.
//!
//! On a lane `head` covers the lane's components: the remote lane's heads fast-forward the local lane, and
//! components new on the remote lane are brought into the workspace (unless `workspace_only`).

use std::collections::{BTreeMap, HashMap, HashSet};
use crate::program::BIT;
use std::fs;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::error::{conflict, invalid_input, not_found, precondition_failed};
use crate::heads::{diverge, Lane, LaneId, VersionGraph};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::remote::Remote;
use crate::repo::{Repository, Transaction};
use crate::workspace::bitmap::BitMapEntry;
use crate::workspace::files::{component_files, file_hash, WorkspaceIgnore};
use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum To {
    Head,
    /// `head~N`: N generations back from the head
    HeadBack(usize),
    Latest,
    Reset,
    Version(String),
}

impl To {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "head" => To::Head,
            "latest" => To::Latest,
            "reset" => To::Reset,
            _ => match s.strip_prefix("head~") {
                Some(n) => To::HeadBack(n.parse().map_err(|_| invalid_input(format!("\"{s}\": expected head~<number>")))?),
                None => To::Version(s.to_string()),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// conflicts stop the checkout
    #[default]
    None,
    Manual,
    Ours,
    Theirs,
    ForceOurs,
    ForceTheirs,
    /// `ForceOurs`, except for a component whose target has versions its own version lacks (it's behind the target,
    /// or diverged from it): its files are based on an older version, plus whatever the workspace changed - kept as
    /// they are under the target's version, they'd revert what the target changed. Those are checked out as without a
    /// strategy, from the version both share: unmodified since, the target's files; modified, merged with it; a
    /// conflict stops the checkout. (`ci merge`'s switch to main and checkout to main head: a committed .bitmap behind
    /// the scope's heads otherwise releases the older files on top of them.)
    ForceOursUnlessBehind,
}

impl Strategy {
    /// What `plan_files` applies to one component going from `from_hash` to `to_hash`, and the version its files
    /// merge from: `ForceOursUnlessBehind` resolved to `None` with the closest version `from_hash` and `to_hash`
    /// share - `from_hash` itself when it's behind, their fork point when they diverged (an auto-snap of a dependent
    /// on a lane forked from an older main version) - or to `ForceOurs` when the target has nothing the workspace's
    /// version lacks (an ancestor of it); any other strategy as it is, merged from `from_hash`.
    fn for_component(self, repo: &Repository, id: &ComponentId, from_hash: &str, to_hash: &str) -> (Strategy, String) {
        if self != Strategy::ForceOursUnlessBehind {
            return (self, from_hash.to_string());
        }
        // (a history the local scope can't walk: not known to be behind, kept as forceOurs keeps it)
        let common = if from_hash == to_hash { None } else { VersionGraph::load(repo, id).and_then(|g| g.common(from_hash, to_hash)).ok().flatten() };
        match common {
            Some(c) if c != to_hash => (Strategy::None, c),
            _ => (Strategy::ForceOurs, from_hash.to_string()),
        }
    }

    /// keeps the workspace's files (all of them, or all but those behind their target)
    fn forces_ours(self) -> bool {
        matches!(self, Strategy::ForceOurs | Strategy::ForceOursUnlessBehind)
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "manual" => Strategy::Manual,
            "ours" => Strategy::Ours,
            "theirs" => Strategy::Theirs,
            _ => return Err(invalid_input(format!("merge strategy is one of: manual, ours, theirs (got \"{s}\")"))),
        })
    }
}

pub struct Options {
    pub to: To,
    pub patterns: Vec<String>,
    pub all: bool,
    pub strategy: Strategy,
    /// `head` on a lane: don't bring in lane components that aren't in the workspace
    pub workspace_only: bool,
}

#[derive(Debug, Clone)]
pub struct Checked {
    pub id: ComponentId,
    /// display versions (tag or hash); `from` is empty for a component new to the workspace
    pub from: String,
    pub to: String,
    pub written: usize,
    pub removed: usize,
    /// files changed on both sides and merged cleanly
    pub merged: Vec<String>,
    /// files with conflicts, resolved by the strategy (`manual`: written with conflict markers)
    pub conflicts: Vec<String>,
    /// the conflicts that are binary files (legacy's binaryConflict): no markers - left as they are, unless `theirs`
    pub binary_conflicts: Vec<String>,
    /// files deleted on one side and changed on the other (legacy's deletedConflictFiles, not conflicts): the changed
    /// file is kept - the workspace's, or restored from the target (keeping a locally edited file the target deleted
    /// departs from legacy's checkout on purpose: see `plan_files`)
    pub deleted_conflicts: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CheckoutReport {
    pub checked: Vec<Checked>,
    /// components whose head is a deletion: removed from the workspace
    pub removed: Vec<ComponentId>,
    /// (component, why it wasn't checked out)
    pub skipped: Vec<(ComponentId, String)>,
    /// already at the target with no changes to drop
    pub up_to_date: usize,
    /// components whose local head diverged from the remote's (merge-pending): the checkout is refused
    pub merge_pending: Vec<ComponentId>,
    /// the remote couldn't be reached; the checkout used what the local scope has
    pub fetch_error: Option<String>,
    pub strategy: Strategy,
    /// what the checked-out components' dependencies did to workspace.jsonc's policy
    pub workspace_deps: Option<crate::config_merge::WorkspaceDepsUpdate>,
    /// components whose local config (.bitmap) conflicted with the checked-out version, left in the merge-conflict
    /// file (`manual`)
    pub config_conflicts: Vec<String>,
    /// what the checkout does to each component, planned before anything was written (user-facing checkout and
    /// switch only: [`Safety`])
    pub plan: Vec<crate::local_changes::ComponentPlan>,
    /// the unsnapped changes saved before they were touched
    pub safety_stash: Option<crate::local_changes::SafetyStash>,
    /// planned only (`--dry-run`): nothing was written
    pub dry_run: bool,
    /// `--dry-run`: the refusal the checkout would have stopped with
    pub refusal: Option<crate::local_changes::Refusal>,
}

/// One component's planned checkout.
pub(crate) struct Plan {
    pub(crate) id: ComponentId,
    pub(crate) root_dir: String,
    pub(crate) from_hash: Option<String>,
    pub(crate) from: String,
    pub(crate) to_hash: String,
    pub(crate) to: String,
    pub(crate) main_file: String,
    /// relative path → new content (`None`: delete)
    pub(crate) writes: BTreeMap<String, Option<Vec<u8>>>,
    pub(crate) merged: Vec<String>,
    pub(crate) conflicts: Vec<String>,
    /// the conflicts that are binary files (in `conflicts` too)
    pub(crate) binary_conflicts: Vec<String>,
    /// files deleted on one side and changed on the other, the changed one kept (not in `conflicts`)
    pub(crate) deleted_conflicts: Vec<String>,
    /// not in the workspace yet (new on the remote lane)
    pub(crate) new_entry: bool,
    /// files still holding conflict markers from an earlier merge (nothing is planned for the component)
    pub(crate) unresolved: Vec<String>,
    /// the component's files with unsnapped changes: modified, added or deleted since the version it merges from
    pub(crate) local_changes: Vec<String>,
}

impl Plan {
    fn empty(id: &ComponentId, entry: &BitMapEntry) -> Self {
        Plan {
            id: id.clone(),
            root_dir: entry.root_dir().to_string(),
            from_hash: None,
            from: String::new(),
            to_hash: String::new(),
            to: String::new(),
            main_file: String::new(),
            writes: BTreeMap::new(),
            merged: Vec::new(),
            conflicts: Vec::new(),
            binary_conflicts: Vec::new(),
            deleted_conflicts: Vec::new(),
            new_entry: false,
            unresolved: Vec::new(),
            local_changes: Vec::new(),
        }
    }
}

/// What the user-facing `checkout` and `switch` add to a checkout: a plan shown before anything changes, a refusal
/// when unsnapped changes don't carry over cleanly, and a safety stash of them (`crate::local_changes`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Safety {
    /// plan only: nothing is written
    pub dry_run: bool,
    /// refuse when unsnapped changes would conflict or be removed (no strategy given), stash them first otherwise
    pub enabled: bool,
}

pub fn checkout(ws: &Workspace, remote: &Remote, opts: &Options) -> Result<CheckoutReport> {
    checkout_in_scopes(ws, remote, opts, None)
}

/// `checkout`, bringing in only lane components of `scopes` (new to the workspace): `ci sync` mirrors a cross-scope
/// lane over its own scope's slice.
pub fn checkout_in_scopes(ws: &Workspace, remote: &Remote, opts: &Options, scopes: Option<&[String]>) -> Result<CheckoutReport> {
    checkout_with(ws, remote, opts, scopes, false, Safety::default())
}

/// `bitx checkout`: `checkout`, with each component's local config (.bitmap's `config`: `env set`, `deps set`…)
/// three-way merged with the checked-out version's (legacy #10916): a conflict stops the checkout like a file
/// conflict; `ours` keeps the local config, `theirs` drops the conflicted aspects from it (the version's apply),
/// `manual` drops them too and writes the conflicts to the merge-conflict file. Unsnapped changes are guarded
/// ([`Safety`]): a plan, a refusal when they don't carry over cleanly, a safety stash before they're touched.
pub fn checkout_merging_local_config(ws: &Workspace, remote: &Remote, opts: &Options) -> Result<CheckoutReport> {
    checkout_merging_local_config_with(ws, remote, opts, false)
}

/// [`checkout_merging_local_config`]; `dry_run`: the plan only, nothing written.
pub fn checkout_merging_local_config_with(ws: &Workspace, remote: &Remote, opts: &Options, dry_run: bool) -> Result<CheckoutReport> {
    checkout_with(ws, remote, opts, None, true, Safety { dry_run, enabled: true })
}

fn checkout_with(ws: &Workspace, remote: &Remote, opts: &Options, scopes: Option<&[String]>, merge_local_config: bool, safety: Safety) -> Result<CheckoutReport> {
    if matches!(opts.to, To::Version(_) | To::HeadBack(_)) && opts.patterns.is_empty() && !opts.all {
        return Err(invalid_input("specify the components to check out (ids, names or patterns), or --all"));
    }
    if opts.workspace_only && opts.to != To::Head {
        return Err(invalid_input(format!("--workspace-only only applies to \"{BIT} checkout head\"")));
    }
    ensure_workspace_config_resolved(ws)?;
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let lane_exported = bitmap.lane.as_ref().is_some_and(|l| l["exported"] != false);
    let matches = |id: &ComponentId| opts.patterns.is_empty() || opts.patterns.iter().any(|p| crate::models::matches_pattern(id, p));
    // (`reset` drops local changes on purpose: no guard, and no safety stash to become the latest `stash load` picks)
    let safety = Safety { enabled: safety.enabled && opts.to != To::Reset, ..safety };
    if safety.dry_run && opts.to == To::Reset {
        return Err(invalid_input(format!("--dry-run doesn't apply to \"{BIT} checkout reset\"")));
    }
    // `checkout reset` undoes a local delete too (its mark in .bitmap; the files come back with the version)
    if opts.to == To::Reset {
        // and the unsnapped config (deprecate, env set, deps set...): the version's config again (legacy resetConfig)
        let mut undeleted = false;
        for e in bitmap.entries.iter_mut().filter(|e| matches(&e.id()) && !e.is_new()) {
            if e.value.as_object_mut().and_then(|o| o.shift_remove("config")).is_some() {
                undeleted = true;
            }
        }
        if undeleted {
            ws.write_bitmap(&bitmap)?;
            bitmap = ws.bitmap()?;
        }
        // (a component.json is the component's config too: written again from the version)
        let reset_ids: Vec<ComponentId> = bitmap.entries.iter().filter(|e| !e.is_new()).map(|e| e.id()).filter(|id| matches(id)).collect();
        crate::eject_conf::rewrite_from_versions(ws, &reset_ids)?;
    }
    let mut report = CheckoutReport { strategy: opts.strategy, ..Default::default() };
    // `reset` writes each component's .bitmap version: an exported one the local scope lacks (a .bitmap from git, a
    // fresh clone) is fetched first, as legacy's component load imports it - else it was skipped, and the snap or tag
    // that followed stopped on objects the workspace never had
    if opts.to == To::Reset {
        let has_version = |e: &crate::workspace::BitMapEntry| ModelComponent::load(&repo, &e.id()).ok().flatten().is_some_and(|m| m.resolve(e.version()).is_some());
        let missing: Vec<ComponentId> = bitmap.entries.iter().filter(|e| matches(&e.id()) && !e.is_new() && !e.scope().is_empty() && !e.version().is_empty() && !has_version(e)).map(|e| e.id()).collect();
        if !missing.is_empty() {
            if let Err(e) = crate::import::fetch_main_heads(&repo, remote, &missing) {
                report.fetch_error = Some(format!("{e:#}"));
            }
            let wanted: Vec<(ComponentId, String)> = bitmap
                .entries
                .iter()
                .filter(|e| missing.contains(&e.id()))
                .filter_map(|e| ModelComponent::load(&repo, &e.id()).ok().flatten().and_then(|m| m.resolve(e.version())).map(|h| (e.id(), h)))
                .collect();
            if let Err(e) = prefetch_versions(&repo, remote, &wanted) {
                report.fetch_error.get_or_insert_with(|| format!("{e:#}"));
            }
        }
    }

    // 1. fetch: `head` gets the remote's heads first (the lane, or each component's scope on main)
    let mut remote_lane: Option<crate::import::FetchedLane> = None;
    // (`latest` on main too: the remote's tags, or its head when there are none - legacy importCurrentObjects)
    if opts.to == To::Head || (opts.to == To::Latest && lane_id.is_none()) {
        let fetched = match &lane_id {
            Some(l) if lane_exported => crate::import::fetch_lane(&repo, remote, l, false, false).map(|f| remote_lane = Some(f)),
            Some(_) => Ok(()),
            None => fetch_main_heads(ws, remote, &bitmap, &matches),
        };
        if let Err(e) = fetched {
            report.fetch_error = Some(format!("{e:#}"));
        }
        // (it writes .bitmap: not under --dry-run)
        if lane_id.is_none() && !safety.dry_run {
            sync_new_components(ws, remote, &repo, &mut bitmap, &matches)?;
        }
    }
    // a .bitmap (from git) naming an exported lane this scope never fetched: the fetched lane becomes the local one
    if let (Some(l), Some(rl)) = (&lane_id, &remote_lane) {
        if Lane::load(&repo, l)?.is_none() {
            crate::import::register_lane(&repo, l, &rl.hash, &rl.components)?;
        }
    }
    let mut lane = match &lane_id {
        Some(l) => Some(Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?),
        None => None,
    };
    // the remote lane's heads, fast-forwarding the local lane where it's behind
    let lane_moves = match (&remote_lane, lane.as_mut()) {
        (Some(rl), Some(l)) => sync_remote_lane(&repo, remote, l, rl, &matches, &mut report)?,
        _ => Vec::new(),
    };
    // a merge-pending component stops the whole checkout before anything moves (legacy throwForFailures)
    if !report.merge_pending.is_empty() {
        return Err(merge_pending_failure(&report.merge_pending));
    }

    // 2. plan every component: target version and the files to write, before anything is written
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let skipped_ids: Vec<ComponentId> = report.skipped.iter().map(|(id, _)| id.clone()).collect();
    let mut plans: Vec<Plan> = Vec::new();
    let mut removals: Vec<(ComponentId, String)> = Vec::new();
    // the removed components as the plan shows them (with their unsnapped changes), when guarded
    let mut removal_plans: Vec<crate::local_changes::ComponentPlan> = Vec::new();
    let mut made_available: Vec<ComponentId> = Vec::new();
    // recovered components whose files are up to date, onto their deleted head: (id, version)
    let mut moved_to: Vec<(ComponentId, String)> = Vec::new();
    let refs = crate::heads::RemoteRefs::new(&repo);
    crate::progress::phase(format!("comparing {} components with their target versions", bitmap.entries.iter().filter(|e| matches(&e.id())).count()), 0);
    for entry in &bitmap.entries {
        let id = entry.id();
        if !matches(&id) || skipped_ids.contains(&id) {
            continue;
        }
        if entry.is_new() || entry.version().is_empty() {
            if !opts.patterns.is_empty() {
                report.skipped.push((id, "new: it has no versions yet".into()));
            }
            continue;
        }
        // on a lane, `head` is about the lane's components; main components stay as they are
        if opts.to == To::Head && lane.as_ref().is_some_and(|l| !l.contains(&id)) {
            continue;
        }
        let Some(model) = ModelComponent::load(&repo, &id)? else {
            report.skipped.push((id, crate::cmds!("not in the local scope ({BIT} import it)").into()));
            continue;
        };
        let from_hash = model.resolve(entry.version()).ok_or_else(|| anyhow!("{id}: version {} isn't in the local scope", entry.version()))?;
        if opts.to == To::Head && lane.is_none() {
            let graph = VersionGraph::load(&repo, &id)?;
            crate::heads::ensure_local_head(&repo, &graph, &model, &id)?;
            // diverged from the remote (local snaps and remote snaps): merge-pending, stops the checkout (legacy)
            let remote_head = crate::heads::Heads::populate(&model, None, &refs)?.remote_head;
            if diverge(&graph, model.head().as_deref(), remote_head.as_deref())?.is_diverged() {
                report.merge_pending.push(id.clone());
                continue;
            }
        }
        let head = lane.as_ref().and_then(|l| l.head_of(&id).cloned()).or_else(|| model.head());
        let to_hash = match &opts.to {
            To::Head => head,
            To::Reset => Some(from_hash.clone()),
            // no tags: the head (legacy latestVersionIfExist || headIncludeRemote)
            To::Latest => model.latest_tag().map(|(_, h)| h).or(head),
            To::HeadBack(n) => {
                // first parents, from the VersionHistory (intermediate Version objects may not be local)
                let graph = VersionGraph::load(&repo, &id)?;
                let mut h = head;
                for _ in 0..*n {
                    h = match h {
                        Some(x) => graph.parents_of(&x)?.into_iter().next(),
                        None => None,
                    };
                }
                h
            }
            To::Version(v) => match model.resolve(v).or_else(|| repo.resolve_hash(v).ok().flatten()) {
                Some(h) => Some(h),
                None => {
                    report.skipped.push((id, format!("has no version {v}")));
                    continue;
                }
            },
        };
        let Some(to_hash) = to_hash else {
            report.skipped.push((id, format!("has no {}", describe(&opts.to))));
            continue;
        };
        // on main, a lane-only entry main has now at the very version the workspace has (merged there elsewhere):
        // nothing to write, only available on main from now on
        if opts.to == To::Head && lane.is_none() && to_hash == from_hash && entry.value["isAvailableOnCurrentLane"] == false && model.head().is_some() {
            made_available.push(id.clone());
        }
        // the head is a deletion (made elsewhere - one made here is pending, not checked out): the component leaves
        // the workspace (legacy); one deleted with --update-main stays until it reaches main
        // (a recovered one - `bitx recover` marked it `removed: false` - stays: checked out at that head, the recovery
        // still pending, as legacy's isRecovered entry)
        let recovered = entry.config().and_then(|c| c.get("teambit.component/remove")).is_some_and(|r| r["removed"] == false);
        if opts.to == To::Head && to_hash != from_hash && !recovered && crate::models::head_is_deleted(&repo, &to_hash) && !removes_on_main(&repo, &to_hash) {
            if safety.enabled {
                let base = Version::load(&repo, &from_hash)?;
                let on_disk = workspace_files(ws, &ignore, &root_dirs, entry)?;
                let unsnapped = base.as_ref().map(|b| changed_files(&version_files(b), &on_disk)).unwrap_or_default();
                let removed: Vec<String> = on_disk.keys().cloned().collect();
                removal_plans.push(crate::local_changes::ComponentPlan::removal(&id, model.display_version(&from_hash), model.display_version(&to_hash), unsnapped, removed));
            }
            removals.push((id.clone(), entry.root_dir().to_string()));
            continue;
        }
        // a recovered one behind its deleted head: the files of its last version before the deletion (a deletion's
        // Version may not keep them all - checked out, the rest would be removed from the workspace), the entry on the
        // deleted head, as `recover` leaves it
        if recovered && to_hash != from_hash && crate::models::head_is_deleted(&repo, &to_hash) {
            let graph = VersionGraph::load(&repo, &id)?;
            let mut live = Some(to_hash.clone());
            for _ in 0..1000 {
                match &live {
                    Some(h) if crate::models::head_is_deleted(&repo, h) => live = graph.parents_of(h)?.into_iter().next(),
                    _ => break,
                }
            }
            if let Some(live) = live.filter(|l| !crate::models::head_is_deleted(&repo, l)) {
                match plan_component(ws, &repo, remote, &ignore, &root_dirs, entry, &model, &from_hash, &live, opts, &mut report)? {
                    Some(mut plan) => {
                        plan.to_hash = to_hash.clone();
                        plan.to = model.display_version(&to_hash);
                        plans.push(plan);
                    }
                    None => moved_to.push((id.clone(), model.display_version(&to_hash))),
                }
                continue;
            }
        }
        if let Some(plan) = plan_component(ws, &repo, remote, &ignore, &root_dirs, entry, &model, &from_hash, &to_hash, opts, &mut report)? {
            plans.push(plan);
        }
    }

    // lane components new to the workspace
    if opts.to == To::Head && !opts.workspace_only {
        if let Some(l) = &lane {
            let missing: Vec<(ComponentId, String)> = l
                .components
                .iter()
                .filter(|(id, _)| matches(id) && bitmap.entries.iter().all(|e| e.id() != **id))
                .filter(|(id, _)| scopes.is_none_or(|s| s.contains(&id.scope)))
                // (deleted on the lane: not brought in)
                .filter(|(_, h)| !crate::models::head_is_deleted(&repo, h))
                .map(|(id, h)| (id.clone(), h.clone()))
                .collect();
            plans.extend(plan_new_components(ws, &repo, missing, &root_dirs, &mut report)?);
            plans.extend(plan_adopted(ws, &repo, &bitmap, l, opts.strategy, &root_dirs, &matches, &mut report)?);
        }
    }

    // (main's diverged components: the same failure as the lane's above)
    if !report.merge_pending.is_empty() {
        return Err(merge_pending_failure(&report.merge_pending));
    }
    if !opts.patterns.is_empty() && plans.is_empty() && removals.is_empty() && moved_to.is_empty() && report.skipped.is_empty() && report.up_to_date == 0 {
        return Err(not_found(format!("no workspace component matches {}", opts.patterns.join(", "))));
    }
    let config_conflicts = if merge_local_config { local_config_conflicts(&repo, &bitmap, &plans, opts) } else { Vec::new() };
    // unsnapped changes: the plan, and a refusal (before anything is written) when they don't carry over cleanly
    if safety.enabled {
        report.plan = crate::local_changes::summarize(&repo, &plans, opts.strategy);
        report.plan.extend(removal_plans);
        let refusal = crate::local_changes::check(&report.plan, opts.strategy, &describe(&opts.to));
        if safety.dry_run {
            report.dry_run = true;
            report.refusal = refusal;
            return Ok(report);
        }
        if let Some(r) = refusal {
            return Err(r.into_error());
        }
    }
    ensure_resolved(&plans, opts.strategy)?;
    if !config_conflicts.is_empty() && opts.strategy == Strategy::None {
        let list: Vec<String> = config_conflicts.iter().map(|r| format!("{} (config: {})", r.comp_id, r.conflicted_aspects().join(", "))).collect();
        return Err(conflict(format!(
            "automatic merge failed for {} component{}:\n  {}\nnothing was written. rerun with --auto-merge-resolve <manual|ours|theirs>",
            list.len(),
            if list.len() == 1 { "" } else { "s" },
            list.join("\n  ")
        )));
    }
    // the unsnapped changes about to be touched, saved first
    if safety.enabled {
        report.safety_stash = crate::local_changes::safety_stash(ws, &report.plan, &format!("checkout {}", describe(&opts.to)))?;
    }

    // 3. apply: files, then .bitmap / lane in one transaction
    let mut bitmap = bitmap;
    let mut txn = Transaction::new();
    write_plans(ws, &plans, &mut bitmap, &mut report)?;
    apply_local_config_conflicts(ws, &mut bitmap, &config_conflicts, opts.strategy, &mut report)?;
    for e in bitmap.entries.iter_mut() {
        if let Some((_, v)) = moved_to.iter().find(|(id, _)| *id == e.id()) {
            e.value["version"] = v.clone().into();
        }
    }
    for e in bitmap.entries.iter_mut().filter(|e| made_available.contains(&e.id())) {
        if let Some(o) = e.value.as_object_mut() {
            o.shift_remove("isAvailableOnCurrentLane");
            o.shift_remove("onLanesOnly");
        }
    }
    for (id, root_dir) in &removals {
        let abs = ws.root.join(root_dir);
        if root_dir != "." && abs.is_dir() {
            fs::remove_dir_all(&abs)?;
        }
        crate::platform::remove_link(&ws.root.join("node_modules").join(crate::deps::detect::component_package_name(id)));
        bitmap.entries.retain(|e| e.id() != *id);
        report.removed.push(id.clone());
    }
    update_workspace_policy(ws, &repo, &plans, &mut report)?;
    if let (Some(l), false) = (&lane, lane_moves.is_empty()) {
        txn.replace_object(lane_object_with(&repo, l, &lane_moves)?);
    }
    if let (Some(rl), Some(l)) = (&remote_lane, &lane_id) {
        let (path, content) = remote_lane_refs(&repo, l, &rl.components)?;
        txn.file(path, content);
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    Ok(report)
}

/// An aspect id without its version (`@scope/pkg@1.0.0` → `@scope/pkg`).
fn bare_aspect_id(s: &str) -> &str {
    match s.get(1..).and_then(|rest| rest.find('@')) {
        Some(i) => &s[..i + 1],
        None => s,
    }
}

/// The components whose local config (.bitmap's `config`) conflicts with the version they move to (legacy
/// getLocalConfigMergeResult): the workspace's side is the version it's at with the local config on top, merged
/// with `bitx merge`'s config merger; only the aspects set locally count (the others come from the version anyway).
fn local_config_conflicts(repo: &Repository, bitmap: &crate::workspace::bitmap::BitMap, plans: &[Plan], opts: &Options) -> Vec<crate::config_merge::ConfigMergeResult> {
    if opts.to == To::Reset || opts.strategy.forces_ours() || opts.strategy == Strategy::ForceTheirs {
        return Vec::new();
    }
    let ctx = crate::merge::MergeContext::new(bitmap, &[]);
    let no_lane = HashSet::new();
    plans
        .iter()
        .filter_map(|p| {
            let from = p.from_hash.as_deref().filter(|f| *f != p.to_hash)?;
            let entry = bitmap.entries.iter().find(|e| e.id() == p.id)?;
            let local = entry.value["config"].as_object().filter(|c| !c.is_empty())?;
            let base = Version::load(repo, from).ok().flatten()?;
            let other = Version::load(repo, &p.to_hash).ok().flatten()?;
            let current = with_local_config(&base, local);
            let merger = crate::config_merge::ConfigMerger {
                comp_id: p.id.to_string(),
                workspace_ids: &ctx.workspace_ids,
                other_lane_ids: &no_lane,
                current: &current,
                base: &base,
                other: &other,
                current_label: format!("{} modified", p.from),
                other_label: p.to.clone(),
                strategy: None,
            };
            let mut result = merger.merge();
            result.results.retain(|r| local.keys().any(|k| bare_aspect_id(k) == bare_aspect_id(&r.id)));
            // (a recovery's `removed: false` against the deleted head it recovers: the recovery is the point, kept)
            if local.get("teambit.component/remove").is_some_and(|r| r["removed"] == false) {
                result.results.retain(|r| bare_aspect_id(&r.id) != "teambit.component/remove");
            }
            result.has_conflicts().then_some(result)
        })
        .collect()
}

/// `base` with the local config on top: each aspect of the local config replaces that aspect's config (added when
/// the version doesn't have it).
fn with_local_config(base: &Version, local: &serde_json::Map<String, Value>) -> Version {
    let mut value = base.value.clone();
    if !value["extensions"].is_array() {
        value["extensions"] = Value::Array(Vec::new());
    }
    let exts = value["extensions"].as_array_mut().expect("array");
    for (key, config) in local {
        let bare = bare_aspect_id(key);
        match exts.iter_mut().find(|e| crate::models::ext_id(e).as_deref() == Some(bare)) {
            Some(e) => e["config"] = config.clone(),
            None => {
                let (cid, version) = ComponentId::parse(key);
                let mut ext_id = serde_json::json!({ "scope": cid.scope, "name": cid.name });
                if let Some(v) = version {
                    ext_id["version"] = v.into();
                }
                exts.push(serde_json::json!({ "extensionId": ext_id, "config": config, "data": {} }));
            }
        }
    }
    Version { hash: base.hash.clone(), value }
}

/// The strategy applied to the local config conflicts (legacy applyLocalConfigConflicts): `ours` keeps the local
/// config; `theirs` and `manual` drop the conflicted aspects from it (an env is two keys: `teambit.envs/envs` and the
/// env's own), `manual` writing the conflicts to the merge-conflict file.
fn apply_local_config_conflicts(ws: &Workspace, bitmap: &mut crate::workspace::bitmap::BitMap, conflicts: &[crate::config_merge::ConfigMergeResult], strategy: Strategy, report: &mut CheckoutReport) -> Result<()> {
    if conflicts.is_empty() || strategy == Strategy::Ours {
        return Ok(());
    }
    for r in conflicts {
        let Some(e) = bitmap.entries.iter_mut().find(|e| e.id().to_string() == r.comp_id) else { continue };
        let Some(obj) = e.value.as_object_mut() else { continue };
        let Some(config) = obj.get_mut("config").and_then(|c| c.as_object_mut()) else { continue };
        let mut ids: Vec<String> = Vec::new();
        for aspect in r.conflicted_aspects() {
            if aspect == "teambit.envs/envs" {
                if let Some(env) = config.get("teambit.envs/envs").and_then(|c| c["env"].as_str()) {
                    ids.push(bare_aspect_id(env).to_string());
                }
            }
            ids.push(bare_aspect_id(&aspect).to_string());
        }
        config.retain(|k, _| !ids.iter().any(|i| i == bare_aspect_id(k)));
        if config.is_empty() {
            obj.shift_remove("config");
        }
    }
    if strategy == Strategy::Manual {
        if let Some(content) = crate::config_merge::conflict_file(conflicts) {
            let path = ws.root.join("merge-conflict");
            // (an existing file - an earlier merge's - keeps its entries: these are added)
            let content = match fs::read_to_string(&path) {
                Ok(existing) if !existing.trim().is_empty() => format!("{}\n\n{}", existing.trim_end(), content.split_once("\n\n").map(|(_, b)| b).unwrap_or(&content)),
                _ => content,
            };
            fs::write(&path, content)?;
        }
        report.config_conflicts = conflicts.iter().map(|r| r.comp_id.clone()).collect();
    }
    Ok(())
}

/// legacy throwForFailures over merge-pending components: the checkout doesn't proceed.
fn merge_pending_failure(ids: &[ComponentId]) -> anyhow::Error {
    let failures: Vec<String> = ids.iter().map(|id| format!("{id} - component is merge-pending and cannot be checked out, run \"bit status\" for more info")).collect();
    precondition_failed(format!("unable to proceed due to the following failures:\n{}", failures.join("\n")))
}

/// Fetch the main heads of the workspace's exported components (matching `matches`) from their scopes.
pub(crate) fn fetch_main_heads(ws: &Workspace, remote: &Remote, bitmap: &crate::workspace::bitmap::BitMap, matches: &dyn Fn(&ComponentId) -> bool) -> Result<()> {
    let ids: Vec<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.scope().is_empty() && !e.local_only() && matches(&e.id()))
        .map(|e| e.id())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let repo = Repository::open(&ws.scope_path)?;
    crate::progress::phase(format!("fetching the latest heads of {} components", ids.len()), 0);
    crate::import::fetch_main_heads(&repo, remote, &ids)
}

/// `checkout head` on main: new components another workspace exported meanwhile (legacy syncNewComponents) - their
/// objects fetched from the defaultScope and .bitmap synced to the version there, so they're no longer new. A scope
/// that doesn't have them (really new) is fine.
fn sync_new_components(ws: &Workspace, remote: &Remote, repo: &Repository, bitmap: &mut crate::workspace::bitmap::BitMap, matches: &dyn Fn(&ComponentId) -> bool) -> Result<()> {
    let ids: Vec<ComponentId> = bitmap.entries.iter().filter(|e| e.is_new() && matches(&e.id())).map(|e| e.id()).filter(|id| !id.scope.is_empty()).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let _ = crate::import::fetch_main_heads(repo, remote, &ids);
    let heads: Vec<(ComponentId, String)> =
        ids.into_iter().filter_map(|id| ModelComponent::load(repo, &id).ok().flatten().and_then(|m| m.head().or_else(|| m.latest_tag().map(|(_, h)| h))).map(|h| (id, h))).collect();
    if heads.is_empty() {
        return Ok(());
    }
    let _ = prefetch_versions(repo, remote, &heads);
    crate::status::sync_bitmap_with_scope(ws, bitmap, repo)?;
    Ok(())
}

/// Fetch the target Versions the local scope doesn't have, and then their files, in parallel batches per
/// scope (one round trip each instead of two per component).
pub(crate) fn prefetch_versions(repo: &Repository, remote: &Remote, wanted: &[(ComponentId, String)]) -> Result<()> {
    use rayon::prelude::*;
    if !wanted.is_empty() {
        crate::progress::phase(format!("fetching {} versions", wanted.len()), 0);
    }
    let group = |pairs: Vec<(String, String)>| -> BTreeMap<String, Vec<String>> {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (scope, h) in pairs {
            let v = m.entry(scope).or_default();
            if !v.contains(&h) {
                v.push(h);
            }
        }
        m
    };
    let fetch_all = |m: BTreeMap<String, Vec<String>>| -> Result<()> {
        let results: Vec<Result<usize>> = m.par_iter().map(|(scope, hashes)| crate::import::fetch_objects_into(repo, remote, scope, None, hashes)).collect();
        results.into_iter().collect::<Result<Vec<_>>>().map(|_| ())
    };
    let missing: Vec<(String, String)> = wanted.iter().filter(|(id, h)| !id.scope.is_empty() && !repo.has(h)).map(|(id, h)| (id.scope.clone(), h.clone())).collect();
    if !missing.is_empty() {
        fetch_all(group(missing))?;
    }
    // (and their dependency graphs: the workspace moves to these versions - see has_workspace_version)
    let mut files: Vec<(String, String)> = Vec::new();
    for (id, h) in wanted {
        if let Some(v) = Version::load(repo, h)? {
            files.extend(v.files().into_iter().map(|f| f.hash).chain(v.graph_refs()).filter(|h| !repo.has(h)).map(|h| (id.scope.clone(), h)));
        }
    }
    if !files.is_empty() {
        fetch_all(group(files))?;
    }
    Ok(())
}

/// Fast-forward `lane` to the fetched remote lane's heads where it's behind (a component new on the remote
/// lane joins it); diverged components are skipped. Returns the moves, for the Lane object.
pub(crate) fn sync_remote_lane(
    repo: &Repository,
    remote: &Remote,
    lane: &mut Lane,
    rl: &crate::import::FetchedLane,
    matches: &dyn Fn(&ComponentId) -> bool,
    report: &mut CheckoutReport,
) -> Result<Vec<(ComponentId, String)>> {
    // full histories of the components that moved, so ancestry is known
    let moved: Vec<String> = rl
        .components
        .iter()
        .filter(|(id, h)| lane.head_of(id) != Some(h))
        .map(|(id, _)| crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes()))
        .collect();
    if !moved.is_empty() {
        let lid = lane.id.to_string();
        if let Err(e) = crate::import::fetch_objects_into(repo, remote, &lane.id.scope, Some(&lid), &moved) {
            report.fetch_error = Some(format!("{e:#}"));
        }
    }
    let mut moves: Vec<(ComponentId, String)> = Vec::new();
    for (id, remote_head) in &rl.components {
        if !matches(id) {
            continue;
        }
        match lane.head_of(id) {
            None => moves.push((id.clone(), remote_head.clone())),
            Some(local) if local == remote_head => {}
            Some(local) => {
                let graph = VersionGraph::load(repo, id)?;
                let d = diverge(&graph, Some(local), Some(remote_head))?;
                if d.is_diverged() {
                    report.merge_pending.push(id.clone());
                    report.skipped.push((id.clone(), crate::cmds!("diverged from the remote lane: snap history differs ({BIT} lane merge, or {BIT} reset)").into()));
                } else if d.is_target_ahead() {
                    moves.push((id.clone(), remote_head.clone()));
                }
            }
        }
    }
    for (id, h) in &moves {
        lane.components.insert(id.clone(), h.clone());
    }
    Ok(moves)
}

/// Plan one workspace component going from `from_hash` to `to_hash` (fetched when the local scope doesn't
/// have it). None: skipped (the reason is in the report) or nothing to do (counted as up to date).
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_component(
    ws: &Workspace,
    repo: &Repository,
    remote: &Remote,
    ignore: &WorkspaceIgnore,
    root_dirs: &[String],
    entry: &BitMapEntry,
    model: &ModelComponent,
    from_hash: &str,
    to_hash: &str,
    opts: &Options,
    report: &mut CheckoutReport,
) -> Result<Option<Plan>> {
    let id = entry.id();
    if !id.scope.is_empty() && !has_workspace_version(repo, to_hash) {
        // an older version than the local scope has, or only its Version object (as `log` and a merge's head fetch
        // keep one): fetch it, its files and its dependency graph - the workspace's version without its graph made
        // Bit's runtime (`run`) import it again from its scope, failing without a token
        if let Err(e) = fetch_workspace_version(repo, remote, &id, to_hash) {
            report.fetch_error = Some(format!("{e:#}"));
        }
    }
    let Some(target) = Version::load(repo, to_hash)? else {
        report.skipped.push((id, format!("{} isn't in the local scope ({BIT} import it)", model.display_version(to_hash))));
        return Ok(None);
    };
    // the workspace's version is the merge base (`ForceOursUnlessBehind`: the version it shares with the target):
    // without it (a cold scope) every file would read as modified
    let (strategy, base_hash) = opts.strategy.for_component(repo, &id, from_hash, to_hash);
    if from_hash != to_hash && !id.scope.is_empty() && !has_version_and_files(repo, &base_hash) {
        if let Err(e) = fetch_version(repo, remote, &id, &base_hash) {
            report.fetch_error = Some(format!("{e:#}"));
        }
    }
    let base = Version::load(repo, &base_hash)?;
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    let dir_exists = ws.root.join(entry.root_dir()).is_dir();
    let on_disk = if dir_exists { component_files(ignore, entry.root_dir(), &nested)? } else { Vec::new() };
    // legacy's labels (`<from> modified`, `<to>`), each side named after them: which one is the unsnapped work
    // (markers are found by their `<<<<<<< ` / `>>>>>>> ` prefix, by bitx and legacy alike - the label is free text)
    let labels = (format!("{} modified (yours, unsnapped)", model.display_version(from_hash)), format!("{} (incoming)", model.display_version(to_hash)));
    let own_opts;
    let file_opts = if strategy == opts.strategy {
        opts
    } else {
        own_opts = Options { to: opts.to.clone(), patterns: Vec::new(), all: opts.all, strategy, workspace_only: opts.workspace_only };
        &own_opts
    };
    let plan = plan_files(repo, &id, entry, base.as_ref(), &target, &on_disk, dir_exists, file_opts, &labels)?;
    let plan = Plan {
        from_hash: Some(from_hash.to_string()),
        from: model.display_version(from_hash),
        to_hash: to_hash.to_string(),
        to: model.display_version(to_hash),
        main_file: target.main_file().unwrap_or(entry.main_file()).to_string(),
        ..plan
    };
    if plan.writes.is_empty() && (from_hash == to_hash || opts.to == To::Reset) {
        report.up_to_date += 1;
        return Ok(None);
    }
    Ok(Some(plan))
}

/// Components the workspace tracks as new (never exported from here) that the lane has: adopted at the lane's head in
/// their own directories - the lane's files (force-theirs) or the workspace's kept (force-ours). Other strategies
/// leave them new.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_adopted(
    ws: &Workspace,
    repo: &Repository,
    bitmap: &crate::workspace::BitMap,
    lane: &Lane,
    strategy: Strategy,
    root_dirs: &[String],
    matches: &dyn Fn(&ComponentId) -> bool,
    report: &mut CheckoutReport,
) -> Result<Vec<Plan>> {
    if !strategy.forces_ours() && strategy != Strategy::ForceTheirs {
        return Ok(Vec::new());
    }
    let adopt: Vec<(ComponentId, String, String)> = bitmap
        .entries
        .iter()
        .filter(|e| e.is_new() && matches(&e.id()))
        .filter_map(|e| lane.head_of(&e.id()).map(|h| (e.id(), h.clone(), e.root_dir().to_string())))
        .filter(|(_, h, _)| !crate::models::head_is_deleted(repo, h))
        .collect();
    let mut plans = Vec::new();
    for (id, head, dir) in adopt {
        for mut plan in plan_new_components(ws, repo, vec![(id, head)], root_dirs, report)? {
            plan.root_dir = dir.clone();
            if strategy.forces_ours() {
                plan.writes.clear();
            }
            plans.push(plan);
        }
    }
    Ok(plans)
}

/// Components new to the workspace, at `head`, written into collision-free `defaultDirectory` dirs.
pub(crate) fn plan_new_components(
    ws: &Workspace,
    repo: &Repository,
    comps: Vec<(ComponentId, String)>,
    root_dirs: &[String],
    report: &mut CheckoutReport,
) -> Result<Vec<Plan>> {
    if comps.is_empty() {
        return Ok(Vec::new());
    }
    let default_dir = ws
        .config()?
        .and_then(|c| c["teambit.workspace/workspace"]["defaultDirectory"].as_str().map(String::from))
        .unwrap_or_else(|| "{scope}/{name}".into());
    let heads: HashMap<ComponentId, String> = comps.iter().cloned().collect();
    let mut planned: Vec<(ComponentId, String)> = comps.iter().map(|(id, _)| (id.clone(), crate::import::component_dir(&default_dir, id))).collect();
    planned.sort();
    crate::import::resolve_dirs(&mut planned, root_dirs);
    let mut plans = Vec::new();
    for (id, dir) in planned {
        let head = heads[&id].clone();
        let (Some(model), Some(target)) = (ModelComponent::load(repo, &id)?, Version::load(repo, &head)?) else {
            report.skipped.push((id, "new on the lane, but not in the local scope".into()));
            continue;
        };
        let mut writes = BTreeMap::new();
        for f in target.files() {
            writes.insert(f.relative_path.clone(), Some(repo.load_required(&f.hash)?.body));
        }
        plans.push(Plan {
            id,
            root_dir: dir,
            from_hash: None,
            from: String::new(),
            to_hash: head.clone(),
            to: model.display_version(&head),
            main_file: target.main_file().unwrap_or("index.ts").to_string(),
            writes,
            merged: Vec::new(),
            conflicts: Vec::new(),
            binary_conflicts: Vec::new(),
            deleted_conflicts: Vec::new(),
            new_entry: true,
            unresolved: Vec::new(),
            local_changes: Vec::new(),
        });
    }
    Ok(plans)
}

/// Conflicts stop everything before a file is written, unless a strategy resolves them.
/// workspace.jsonc with conflict markers (a merge's dependency conflicts) stops a checkout or switch, like legacy.
pub(crate) fn ensure_workspace_config_resolved(ws: &Workspace) -> Result<()> {
    if fs::read(ws.root.join(crate::workspace::WORKSPACE_JSONC)).is_ok_and(|b| has_conflict_markers(&b)) {
        return Err(conflict("please fix the conflicts in workspace.jsonc to continue"));
    }
    Ok(())
}

pub(crate) fn ensure_resolved(plans: &[Plan], strategy: Strategy) -> Result<()> {
    let leftover: Vec<String> = plans.iter().filter(|p| !p.unresolved.is_empty()).map(|p| format!("{} ({})", p.id, p.unresolved.join(", "))).collect();
    if !leftover.is_empty() {
        return Err(conflict(format!(
            "unresolved conflicts from an earlier merge in {} component{}:\n  {}\nnothing was written. resolve them first (or rerun with --force-ours to keep the files, --force-theirs to drop them)",
            leftover.len(),
            if leftover.len() == 1 { "" } else { "s" },
            leftover.join("\n  ")
        )));
    }
    let unresolved: Vec<String> = plans.iter().filter(|p| !p.conflicts.is_empty()).map(|p| format!("{} ({})", p.id, p.conflicts.join(", "))).collect();
    // (only a component behind its target was merged: never released with its older files, nor a guess between them)
    if !unresolved.is_empty() && strategy == Strategy::ForceOursUnlessBehind {
        return Err(conflict(format!(
            "{} component{} behind {} target version, and the workspace's files conflict with it:\n  {}\nnothing was written. \
             the target has changes their .bitmap version doesn't: kept as they are, the files would drop them. \
             check them out to it and resolve the conflicts ({BIT} checkout head), then commit .bitmap and the files; \
             or rerun with --auto-merge-resolve <manual|ours|theirs> or --force-theirs",
            unresolved.len(),
            if unresolved.len() == 1 { " is" } else { "s are" },
            if unresolved.len() == 1 { "its" } else { "their" },
            unresolved.join("\n  ")
        )));
    }
    if !unresolved.is_empty() && strategy == Strategy::None {
        return Err(conflict(format!(
            "automatic merge failed for {} component{}:\n  {}\nnothing was written. rerun with --auto-merge-resolve <manual|ours|theirs>, --force-ours or --force-theirs",
            unresolved.len(),
            if unresolved.len() == 1 { "" } else { "s" },
            unresolved.join("\n  ")
        )));
    }
    Ok(())
}

/// After the files are written: workspace.jsonc's dependency policy follows the checked-out components (legacy
/// updateDepsInWorkspaceConfig, for checkout and switch alike).
pub(crate) fn update_workspace_policy(ws: &Workspace, repo: &Repository, plans: &[Plan], report: &mut CheckoutReport) -> Result<()> {
    let Some(cfg) = ws.config()? else { return Ok(()) };
    let versions: Vec<Version> = plans.iter().filter_map(|p| Version::load(repo, &p.to_hash).ok().flatten()).collect();
    let mut update = crate::config_merge::checkout_policy_update(&cfg, &versions, report.strategy == Strategy::Ours, report.strategy == Strategy::Theirs);
    if update.updates.is_empty() && update.conflicts.is_empty() {
        return Ok(());
    }
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let src = fs::read_to_string(&path)?;
    fs::write(&path, crate::config_merge::apply_workspace_policy(&src, &mut update))?;
    report.workspace_deps = Some(update);
    Ok(())
}

/// Write the planned files and record the new versions (and new components) in `bitmap`.
pub(crate) fn write_plans(ws: &Workspace, plans: &[Plan], bitmap: &mut crate::workspace::bitmap::BitMap, report: &mut CheckoutReport) -> Result<()> {
    if !plans.is_empty() {
        crate::progress::phase(format!("writing {} components", plans.len()), 0);
    }
    for p in plans {
        let base = ws.root.join(&p.root_dir);
        // removals before writes: on a case-insensitive filesystem a case-only rename (foo.js → Foo.js) is one file,
        // and removing the old name after writing the new one would remove both
        let (removals, writes): (Vec<_>, Vec<_>) = p.writes.iter().partition(|(_, c)| c.is_none());
        for (rel, content) in removals.into_iter().chain(writes) {
            // the workspace-root component's .bitmap is the workspace's own: never written from a version
            if p.root_dir == crate::workspace::files::WORKSPACE_ROOT_DIR && rel == ".bitmap" {
                continue;
            }
            let path = base.join(rel);
            match content {
                Some(c) => {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&path, c).with_context(|| format!("writing {}", path.display()))?;
                }
                None => {
                    if path.exists() {
                        fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
                    }
                }
            }
        }
        if p.new_entry {
            // (a versionless entry the lane adopted: replaced)
            bitmap.entries.retain(|e| e.id() != p.id);
            bitmap.entries.push(BitMapEntry {
                key: p.id.name.clone(),
                value: json!({
                    "name": p.id.name,
                    "scope": p.id.scope,
                    "version": p.to,
                    "mainFile": p.main_file,
                    "rootDir": p.root_dir,
                    "onLanesOnly": true,
                    "isAvailableOnCurrentLane": true,
                }),
            });
        } else if p.from_hash.as_deref() != Some(p.to_hash.as_str()) {
            let on_main = bitmap.lane_id().is_none();
            for e in bitmap.entries.iter_mut().filter(|e| e.id() == p.id) {
                e.value["version"] = p.to.clone().into();
                e.value["mainFile"] = p.main_file.clone().into();
                // checked out at a version on main: it's available on main now (merged there from a lane)
                if on_main {
                    if let Some(o) = e.value.as_object_mut() {
                        if o.get("isAvailableOnCurrentLane") == Some(&false.into()) {
                            o.shift_remove("isAvailableOnCurrentLane");
                            o.shift_remove("onLanesOnly");
                        }
                    }
                }
            }
        }
        report.checked.push(Checked {
            id: p.id.clone(),
            from: p.from.clone(),
            to: p.to.clone(),
            written: p.writes.values().filter(|c| c.is_some()).count(),
            removed: p.writes.values().filter(|c| c.is_none()).count(),
            merged: p.merged.clone(),
            conflicts: p.conflicts.clone(),
            binary_conflicts: p.binary_conflicts.clone(),
            deleted_conflicts: p.deleted_conflicts.clone(),
        });
    }
    Ok(())
}

/// Other versions' files over workspace components, their .bitmap versions kept (legacy's checkout with
/// `skipUpdatingBitmap`: `revert`, `stash load`). Each target: (component, the version its files are
/// compared from, the version whose files to write). `to`: `Reset` makes the files exactly the target's;
/// anything else three-way merges the target with the workspace's changes since `from`.
pub(crate) fn write_versions_keeping_bitmap(ws: &Workspace, remote: &Remote, targets: &[(ComponentId, String, String)], to: To, strategy: Strategy) -> Result<CheckoutReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let opts = Options { to, patterns: vec![], all: false, strategy, workspace_only: true };
    let mut report = CheckoutReport { strategy, ..Default::default() };
    let mut plans = Vec::new();
    for (id, from, target) in targets {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == *id).cloned() else {
            report.skipped.push((id.clone(), "not in the workspace".into()));
            continue;
        };
        let Some(model) = ModelComponent::load(&repo, id)? else {
            report.skipped.push((id.clone(), "not in the local scope".into()));
            continue;
        };
        if let Some(mut p) = plan_component(ws, &repo, remote, &ignore, &root_dirs, &entry, &model, from, target, &opts, &mut report)? {
            // the files change, the version doesn't
            p.to_hash = from.clone();
            p.from_hash = Some(from.clone());
            p.main_file = entry.main_file().to_string();
            plans.push(p);
        }
    }
    ensure_resolved(&plans, strategy)?;
    write_plans(ws, &plans, &mut bitmap, &mut report)?;
    Ok(report)
}

/// Workspace components moved to other versions with their local changes merged in (legacy's `import --merge`):
/// each target is (component, the version to move to); base = the version in .bitmap, ours = the workspace,
/// theirs = the target, labeled `<base> modified` / `<target>`. Conflicts follow `strategy` (none: nothing written).
pub(crate) fn merge_versions(ws: &Workspace, remote: &Remote, targets: &[(ComponentId, String)], strategy: Strategy) -> Result<CheckoutReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut report = CheckoutReport { strategy, ..Default::default() };
    let mut plans = Vec::new();
    for (id, to_hash) in targets {
        let (Some(entry), Some(model)) = (bitmap.entries.iter().find(|e| e.id() == *id).cloned(), ModelComponent::load(&repo, id)?) else {
            report.skipped.push((id.clone(), "not in the workspace".into()));
            continue;
        };
        let from_hash = model.resolve(entry.version()).ok_or_else(|| anyhow!("{id}: version {} isn't in the local scope", entry.version()))?;
        let opts = Options { to: To::Version(to_hash.clone()), patterns: vec![], all: false, strategy, workspace_only: true };
        if let Some(p) = plan_component(ws, &repo, remote, &ignore, &root_dirs, &entry, &model, &from_hash, to_hash, &opts, &mut report)? {
            plans.push(p);
        }
    }
    ensure_resolved(&plans, strategy)?;
    write_plans(ws, &plans, &mut bitmap, &mut report)?;
    update_workspace_policy(ws, &repo, &plans, &mut report)?;
    ws.write_bitmap(&bitmap)?;
    Ok(report)
}

/// The Lane object with `moves` applied (heads moved, components added).
/// Bare `import` on an exported lane (legacy importCurrentObjects): the remote lane fetched and merged into the
/// local one - its heads where the local lane is behind (the workspace then shows them outdated), diverged ones left
/// for a merge (pending merge) - and the remote refs updated. Nothing is written to the workspace. The moves.
pub fn sync_current_lane(ws: &Workspace, remote: &Remote) -> Result<Vec<(ComponentId, String)>> {
    sync_current_lane_fetched(ws, remote).map(|(moves, _)| moves)
}

/// [`sync_current_lane`], with the remote lane as it was fetched (None: no exported lane to fetch) - its components
/// came with it at their remote lane heads, so a caller refreshing heads needn't ask for them again.
pub fn sync_current_lane_fetched(ws: &Workspace, remote: &Remote) -> Result<(Vec<(ComponentId, String)>, Option<crate::import::FetchedLane>)> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let Some(id) = bitmap.lane_id().and_then(|l| LaneId::parse(&l)) else { return Ok((Vec::new(), None)) };
    // an exported lane the local scope lost (a scope re-created): fetched and registered again, as it is remotely
    if Lane::load(&repo, &id)?.is_none() && bitmap.lane.as_ref().is_some_and(|l| l["exported"] != false) {
        let fetched = crate::import::fetch_lane(&repo, remote, &id, false, true)?;
        crate::import::register_lane(&repo, &id, &fetched.hash, &fetched.components)?;
        let (path, content) = remote_lane_refs(&repo, &id, &fetched.components)?;
        fs::write(path, content)?;
        return Ok((Vec::new(), Some(fetched)));
    }
    sync_lane_fetched(&repo, remote, &id)
}

/// The exported local lane `id` fast-forwarded to the remote lane's heads where it's behind (diverged components
/// left for a merge), its hidden updateDependents and remote refs updated. The moves.
pub(crate) fn sync_lane(repo: &Repository, remote: &Remote, id: &LaneId) -> Result<Vec<(ComponentId, String)>> {
    sync_lane_fetched(repo, remote, id).map(|(moves, _)| moves)
}

/// [`sync_lane`], with the remote lane as fetched (None: the lane isn't exported).
fn sync_lane_fetched(repo: &Repository, remote: &Remote, id: &LaneId) -> Result<(Vec<(ComponentId, String)>, Option<crate::import::FetchedLane>)> {
    let Some(mut lane) = Lane::load(repo, id)? else { return Ok((Vec::new(), None)) };
    if lane.is_new {
        return Ok((Vec::new(), None));
    }
    let fetched = crate::import::fetch_lane(repo, remote, id, false, false)?;
    let mut report = CheckoutReport::default();
    let moves = sync_remote_lane(repo, remote, &mut lane, &fetched, &|_| true, &mut report)?;
    let mut txn = Transaction::new();
    if !moves.is_empty() {
        txn.replace_object(lane_object_with(repo, &lane, &moves)?);
        txn.commit(repo)?;
        txn = Transaction::new();
    }
    if let Some(obj) = lane_with_remote_update_dependents(repo, &Lane::load(repo, id)?.unwrap_or(lane), &fetched.value)? {
        txn.replace_object(obj);
    }
    let (path, content) = remote_lane_refs(repo, id, &fetched.components)?;
    txn.file(path, content);
    txn.commit(repo)?;
    Ok((moves, Some(fetched)))
}

/// The local Lane with the remote lane's hidden updateDependents (Ripple owns them: the remote's are current - a
/// newer cascade, or none after it was dropped), when they differ. None: nothing to change.
pub(crate) fn lane_with_remote_update_dependents(repo: &Repository, lane: &Lane, remote_lane: &Value) -> Result<Option<RawObject>> {
    let mut v = repo.load_required(&lane.hash)?.json_value()?;
    let theirs = remote_lane["updateDependents"].clone();
    let theirs = if theirs.is_array() { theirs } else { json!([]) };
    let ours = if v["updateDependents"].is_array() { v["updateDependents"].clone() } else { json!([]) };
    if ours == theirs {
        return Ok(None);
    }
    // (a hidden entry the local lane promoted to a component stays a component; a cascade made here and not
    // exported yet stays as it is - the remote doesn't know it yet)
    let promoted: Vec<String> = v["components"].as_array().into_iter().flatten().filter_map(|c| Some(format!("{}/{}", c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?))).collect();
    let split = |u: &Value| u.as_str().and_then(|x| x.rsplit_once('@')).map(|(i, h)| (i.to_string(), h.to_string()));
    let local: Vec<(String, String)> = ours.as_array().into_iter().flatten().filter_map(split).filter(|(_, h)| crate::cascade::is_local(repo, h)).collect();
    let mut kept: Vec<Value> = theirs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| split(u).is_some_and(|(id, _)| !promoted.iter().any(|p| *p == id) && !local.iter().any(|(l, _)| *l == id)))
        .cloned()
        .collect();
    kept.extend(local.iter().map(|(i, h)| Value::from(format!("{i}@{h}"))));
    if Value::Array(kept.clone()) == ours {
        return Ok(None);
    }
    v["updateDependents"] = Value::Array(kept);
    Ok(Some(RawObject::json(ObjectType::Lane, lane.hash.clone(), &v)?))
}

pub(crate) fn lane_object_with(repo: &Repository, lane: &Lane, moves: &[(ComponentId, String)]) -> Result<RawObject> {
    let mut v = repo.load_required(&lane.hash)?.json_value()?;
    let comps = v["components"].as_array_mut().ok_or_else(|| anyhow!("lane {} is malformed", lane.id))?;
    for (id, head) in moves {
        match comps.iter_mut().find(|c| c["id"]["scope"] == id.scope.as_str() && c["id"]["name"] == id.name.as_str()) {
            Some(c) => c["head"] = head.clone().into(),
            None => comps.push(json!({ "id": { "scope": id.scope, "name": id.name }, "head": head })),
        }
    }
    // (a hidden updateDependent moved onto the lane is a lane component now)
    if let Some(ud) = v.get_mut("updateDependents").and_then(|u| u.as_array_mut()) {
        ud.retain(|u| !moves.iter().any(|(id, _)| u.as_str().and_then(|x| x.rsplit_once('@')).is_some_and(|(x, _)| x == id.to_string())));
    }
    RawObject::json(ObjectType::Lane, lane.hash.clone(), &v)
}

/// `refs/remotes/<scope>/<lane>`: the remote lane's heads.
pub(crate) fn remote_lane_refs(repo: &Repository, lane: &LaneId, comps: &[(ComponentId, String)]) -> Result<(std::path::PathBuf, String)> {
    let path = repo.path.join("refs").join("remotes").join(&lane.scope).join(&lane.name);
    let items: Vec<Value> = comps.iter().map(|(id, h)| json!({ "id": { "scope": id.scope, "name": id.name }, "head": h })).collect();
    fs::create_dir_all(path.parent().unwrap())?;
    Ok((path, crate::json::stringify_indent(&Value::Array(items), 2)?))
}

/// Whether the local scope has the Version object and every file it lists (`log` keeps a Version without its
/// files, which a checkout to it couldn't write).
pub fn has_version_and_files(repo: &Repository, hash: &str) -> bool {
    match Version::load(repo, hash) {
        Ok(Some(v)) => v.files().iter().all(|f| repo.has(&f.hash)),
        _ => false,
    }
}

/// Before reading a version's files: fetch from the component's scope the Version and the files the local scope
/// lacks (history fetched for `log` or a merge brings Versions without their files, as `log` shouldn't download
/// every version's files).
pub fn ensure_version(repo: &Repository, remote: &Remote, id: &ComponentId, hash: &str) -> Result<()> {
    if has_version_and_files(repo, hash) {
        return Ok(());
    }
    fetch_version(repo, remote, id, hash)
}

/// [`has_version_and_files`], and the objects of its dependency graph ([`Version::graph_refs`]): what a version the
/// workspace is at needs locally. Without its graph, Bit's runtime (`run`, which loads the app at the workspace's
/// version) takes the version for an incomplete one and imports it from its scope - failing where its runtime has
/// no token for that scope.
pub fn has_workspace_version(repo: &Repository, hash: &str) -> bool {
    match Version::load(repo, hash) {
        Ok(Some(v)) => v.files().iter().all(|f| repo.has(&f.hash)) && v.graph_refs().iter().all(|h| repo.has(h)),
        _ => false,
    }
}

/// Fetch one Version object of `id` (unless the local scope has it) and the files it references that the local
/// scope lacks, from the component's scope.
pub(crate) fn fetch_version(repo: &Repository, remote: &Remote, id: &ComponentId, hash: &str) -> Result<()> {
    fetch_version_objects(repo, remote, id, hash, false)
}

/// [`fetch_version`], with its dependency graph's objects: a version the workspace moves to
/// ([`has_workspace_version`]).
pub(crate) fn fetch_workspace_version(repo: &Repository, remote: &Remote, id: &ComponentId, hash: &str) -> Result<()> {
    fetch_version_objects(repo, remote, id, hash, true)
}

fn fetch_version_objects(repo: &Repository, remote: &Remote, id: &ComponentId, hash: &str, with_graph: bool) -> Result<()> {
    if !repo.has(hash) {
        crate::import::fetch_objects_into(repo, remote, &id.scope, None, &[hash.to_string()])?;
    }
    let ver = Version::load(repo, hash)?.ok_or_else(|| anyhow!("{} didn't return {id}@{hash}", id.scope))?;
    let mut refs: Vec<String> = ver.files().into_iter().map(|f| f.hash).collect();
    if with_graph {
        refs.extend(ver.graph_refs());
    }
    refs.retain(|h| !repo.has(h));
    if !refs.is_empty() {
        crate::import::fetch_objects_into(repo, remote, &id.scope, None, &refs)?;
    }
    Ok(())
}

fn describe(to: &To) -> String {
    match to {
        To::Head => "head".into(),
        To::HeadBack(n) => format!("version {n} generations back"),
        To::Latest => "tag".into(),
        To::Reset => "version".into(),
        To::Version(v) => format!("version {v}"),
    }
}

/// A version's files: relative path → file hash.
fn version_files(v: &Version) -> HashMap<String, String> {
    v.files().into_iter().map(|f| (f.relative_path, f.hash)).collect()
}

/// A component's files on disk: relative path → (hash as versioned, absolute path).
fn disk_hashes(entry: &BitMapEntry, on_disk: &[crate::workspace::files::ComponentFile]) -> Result<HashMap<String, (String, std::path::PathBuf)>> {
    let mut disk = HashMap::new();
    for f in on_disk {
        let h = if entry.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR && f.relative_path == ".bitmap" {
            crate::object::RawObject::source(crate::workspace::files::contents_for_versioning(".", ".bitmap", crate::workspace::files::normalize_eol(fs::read(&f.abs)?))).hash
        } else {
            file_hash(&f.abs)?
        };
        disk.insert(f.relative_path.clone(), (h, f.abs.clone()));
    }
    Ok(disk)
}

/// A workspace component's files on disk ([`disk_hashes`]); none when its directory is gone.
fn workspace_files(ws: &Workspace, ignore: &WorkspaceIgnore, root_dirs: &[String], entry: &BitMapEntry) -> Result<HashMap<String, (String, std::path::PathBuf)>> {
    if !ws.root.join(entry.root_dir()).is_dir() {
        return Ok(HashMap::new());
    }
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    disk_hashes(entry, &component_files(ignore, entry.root_dir(), &nested)?)
}

/// The workspace components among `ids` with unsnapped file changes (since their .bitmap version), each with how many
/// files changed.
pub(crate) fn unsnapped_files(ws: &Workspace, ids: &[ComponentId]) -> Result<Vec<(ComponentId, usize)>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut out = Vec::new();
    for e in bitmap.entries.iter().filter(|e| ids.contains(&e.id()) && !e.is_new()) {
        let Some(v) = ModelComponent::load(&repo, &e.id())?.and_then(|m| m.resolve(e.version())).and_then(|h| Version::load(&repo, &h).ok().flatten()) else { continue };
        let n = changed_files(&version_files(&v), &workspace_files(ws, &ignore, &root_dirs, e)?).len();
        if n > 0 {
            out.push((e.id(), n));
        }
    }
    Ok(out)
}

/// The files with unsnapped changes - modified, added or deleted on disk since `base` - sorted.
fn changed_files(base: &HashMap<String, String>, disk: &HashMap<String, (String, std::path::PathBuf)>) -> Vec<String> {
    let mut out: Vec<String> = disk.iter().filter(|(p, (h, _))| base.get(*p) != Some(h)).map(|(p, _)| p.clone()).chain(base.keys().filter(|p| !disk.contains_key(*p)).cloned()).collect();
    out.sort();
    out
}

/// The files to write for one component going from `base` (the version it's at) to `target`, given its
/// files on disk: overwrite when it has no local changes, else a three-way merge per file.
#[allow(clippy::too_many_arguments)]
/// Whether a file holds git-style conflict markers (`<<<<<<< ` … `>>>>>>> ` at line starts).
fn has_conflict_markers(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let at_line_start = |m: &str| text.starts_with(m) || text.contains(&format!("\n{m}"));
    at_line_start("<<<<<<< ") && at_line_start(">>>>>>> ")
}

fn plan_files(
    repo: &Repository,
    id: &ComponentId,
    entry: &BitMapEntry,
    base: Option<&Version>,
    target: &Version,
    on_disk: &[crate::workspace::files::ComponentFile],
    dir_exists: bool,
    opts: &Options,
    labels: &(String, String),
) -> Result<Plan> {
    let base_files: HashMap<String, String> = base.map(version_files).unwrap_or_default();
    let target_files: HashMap<String, String> = version_files(target);
    let disk = disk_hashes(entry, on_disk)?;
    // a component deleted here (bitx delete: its files gone on purpose) has no local work to merge: the target's
    // files are written as they are
    let deleted_here = !dir_exists && entry.is_soft_removed();
    let modified = !deleted_here
        && (!dir_exists || disk.len() != base_files.len() || disk.iter().any(|(p, (h, _))| base_files.get(p) != Some(h)));
    let local_changes = if modified { changed_files(&base_files, &disk) } else { Vec::new() };
    let load = |h: &str| -> Result<Vec<u8>> { Ok(repo.load_required(h).with_context(|| format!("a file of {id}"))?.body) };
    // a file still holding conflict markers from an earlier merge isn't merged again (markers would nest):
    // like git, resolve first. Discarding (--force-theirs, reset) or keeping (--force-ours) is fine.
    let merging = modified && opts.to != To::Reset && !matches!(opts.strategy, Strategy::ForceOurs | Strategy::ForceTheirs);
    if merging {
        let mut unresolved: Vec<&String> = disk.iter().filter(|(p, (h, _))| base_files.get(*p) != Some(h)).filter(|(_, (_, abs))| fs::read(abs).is_ok_and(|b| has_conflict_markers(&b))).map(|(p, _)| p).collect();
        unresolved.sort();
        if !unresolved.is_empty() {
            return Ok(Plan { unresolved: unresolved.into_iter().cloned().collect(), local_changes, ..Plan::empty(id, entry) });
        }
    }

    let mut plan = Plan { local_changes, ..Plan::empty(id, entry) };
    // `reset`, or no local changes, or --force-theirs: the target's files exactly
    let overwrite = opts.to == To::Reset || !modified || opts.strategy == Strategy::ForceTheirs;
    // --force-ours leaves the files of every component on disk as they are, changed or not - only its version moves
    // (legacy applyVersion); a component the workspace doesn't have yet is written
    if opts.strategy == Strategy::ForceOurs && opts.to != To::Reset && dir_exists {
        return Ok(plan);
    }
    // the target's files exactly: written where they differ, files the target doesn't have go (like legacy, files
    // added locally too)
    let overwrite_all = |plan: &mut Plan| -> Result<()> {
        plan.writes.clear();
        for (p, h) in &target_files {
            if disk.get(p).map(|(dh, _)| dh) != Some(h) {
                plan.writes.insert(p.clone(), Some(load(h)?));
            }
        }
        for p in disk.keys().filter(|p| !target_files.contains_key(*p)) {
            plan.writes.insert(p.clone(), None);
        }
        Ok(())
    };
    if overwrite {
        overwrite_all(&mut plan)?;
        return Ok(plan);
    }
    let mut paths: Vec<&String> = base_files.keys().chain(target_files.keys()).chain(disk.keys()).collect();
    paths.sort();
    paths.dedup();
    for p in paths {
        let b = base_files.get(p);
        let o = disk.get(p).map(|(h, _)| h);
        let t = target_files.get(p);
        if o == t || b == t {
            continue; // the same on both sides, or only the workspace changed it
        }
        if b == o {
            // only the target changed it
            match t {
                Some(t) => plan.writes.insert(p.clone(), Some(load(t)?)),
                None => plan.writes.insert(p.clone(), None),
            };
            continue;
        }
        // changed on both sides. Legacy merges the workspace's file with LF line endings (eol.lf, as it's versioned),
        // so a CRLF working copy merges cleanly; a file kept as it is keeps its own bytes
        let ours_raw = match disk.get(p) {
            Some((_, abs)) => Some(fs::read(abs)?),
            None => None,
        };
        let ours = ours_raw.clone().map(crate::workspace::files::normalize_eol);
        let theirs = match t {
            Some(t) => Some(load(t)?),
            None => None,
        };
        let base_content = match (&ours, &theirs, b) {
            (Some(_), Some(_), Some(b)) => load(b)?,
            _ => Vec::new(),
        };
        let resolved: Option<Vec<u8>> = match (&ours, &theirs) {
            // binary by git merge-file's rule (a NUL in the first 8000 bytes of base, ours or theirs), which legacy
            // reports as a binaryConflict: a conflict - no line merge, no markers; the workspace's file is left as is
            // (manual, ours), or the target's is taken (theirs). Without a strategy the checkout stops.
            (Some(o), Some(t)) if crate::merge::binary_for_merge(&base_content, o, t) => {
                plan.conflicts.push(p.clone());
                plan.binary_conflicts.push(p.clone());
                match opts.strategy {
                    Strategy::Theirs => Some(t.clone()),
                    _ => ours_raw.clone(),
                }
            }
            (Some(o), Some(t)) => {
                match crate::merge::merge_text(&base_content, o, t, &labels.0, &labels.1) {
                    Ok(m) => {
                        plan.merged.push(p.clone());
                        Some(m)
                    }
                    Err(conflicted) => {
                        plan.conflicts.push(p.clone());
                        match opts.strategy {
                            Strategy::Ours => ours_raw.clone(),
                            Strategy::Theirs => Some(t.clone()),
                            _ => Some(conflicted),
                        }
                    }
                }
            }
            // deleted on one side, changed on the other: not a conflict (legacy's deletedConflictFiles, which don't set
            // hasConflicts) - the changed file is kept, whatever the strategy: the workspace's, or the target's restored.
            // A deliberate departure from legacy's checkout, not parity: legacy is inconsistent here - its checkout
            // DELETES a locally edited file the target deleted (applyVersion runs removeFilesIfNeeded before
            // applyModifiedVersion), while its lane merge keeps it. bitx keeps it in both, so local work is never lost.
            _ => {
                plan.deleted_conflicts.push(p.clone());
                ours_raw.clone().or(theirs.clone())
            }
        };
        if resolved != ours_raw {
            plan.writes.insert(p.clone(), resolved);
        }
    }
    // `ours` with conflicts keeps every file of the component on disk as it is, the clean merges and the target's
    // own changes too (legacy applyVersion: "keep ours" writes nothing)
    if opts.strategy == Strategy::Ours && !plan.conflicts.is_empty() && dir_exists {
        plan.writes.clear();
        plan.merged.clear();
    }
    // `theirs` with conflicts takes the whole target version, not only the conflicting files (legacy applyVersion)
    if opts.strategy == Strategy::Theirs && !plan.conflicts.is_empty() {
        overwrite_all(&mut plan)?;
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// git merge-file's binary rule (buffer_is_binary): a NUL in the first 8000 bytes of any of the three.
    #[test]
    fn binary_for_merge_is_gits_rule() {
        use crate::merge::binary_for_merge;
        let text = b"a\r\nb\n".to_vec();
        assert!(!binary_for_merge(&text, &text, &text));
        let nul_at = |i: usize| {
            let mut b = vec![b'a'; 9000];
            b[i] = 0;
            b
        };
        assert!(binary_for_merge(&nul_at(7999), &text, &text));
        assert!(binary_for_merge(&text, &nul_at(0), &text));
        assert!(binary_for_merge(&text, &text, &nul_at(10)));
        assert!(!binary_for_merge(&nul_at(8000), &text, &text));
        // a PDF without a NUL that early is text to git (isbinaryfile's `%PDF-` check is for line endings only)
        assert!(!binary_for_merge(b"%PDF-1.6\r\n", &text, &text));
    }

    #[test]
    fn parses_targets() {
        assert_eq!(To::parse("head").unwrap(), To::Head);
        assert_eq!(To::parse("head~2").unwrap(), To::HeadBack(2));
        assert_eq!(To::parse("latest").unwrap(), To::Latest);
        assert_eq!(To::parse("reset").unwrap(), To::Reset);
        assert_eq!(To::parse("1.0.5").unwrap(), To::Version("1.0.5".into()));
        assert!(To::parse("head~x").is_err());
        assert!(Strategy::parse("both").is_err());
    }

    #[test]
    fn legacy_conflict_labels() {
        // git merge-file when git runs, else the in-process merge: the same markers either way
        let labeled = crate::merge::merge_text(b"a\nb\nc\n", b"a\nB1\nc\n", b"a\nB2\nc\n", "0.0.1 modified", "0.0.2").unwrap_err();
        assert_eq!(String::from_utf8(labeled).unwrap(), "a\n<<<<<<< 0.0.1 modified\nB1\n=======\nB2\n>>>>>>> 0.0.2\nc\n");
    }
}

/// Whether a Version is a deletion made with --update-main (meant for main: it stays in a lane's workspace).
pub(crate) fn removes_on_main(repo: &Repository, hash: &str) -> bool {
    Version::load(repo, hash).ok().flatten().is_some_and(|v| v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removeOnMain"] == true))
}
