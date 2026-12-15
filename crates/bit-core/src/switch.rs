//! `bitx switch <lane>` (legacy `bit switch`, scopes/lanes/lanes/switch-lanes.ts): check the workspace out
//! to another lane, or to `main`.
//!
//! Offline-first: a lane or main the local scope has is planned from the local state. When that state looks
//! stale (a component would go back to an ancestor of its version, or a merge conflicts), or the lane isn't
//! local, or `fetch`, the remote lane is fetched first (and each component's main head). Then every
//! component goes to its head there: the lane's components to their lane heads, the others to their head on
//! main. A component the target doesn't have (a lane-only component, switching to main) keeps its files and
//! becomes unavailable on the current lane. Local changes are merged into the version checked out, like
//! `bitx checkout`. Lane components that aren't in the workspace are brought in (unless `workspace_only`).

use crate::program::BIT;
use anyhow::{anyhow, bail, Result};
use serde_json::json;

use crate::checkout::{CheckoutReport, Options, Strategy, To};
use crate::heads::{Lane, LaneId, VersionGraph};
use crate::models::{ComponentId, ModelComponent};
use crate::remote::Remote;
use crate::repo::{Repository, Transaction};
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

pub struct SwitchOptions {
    /// `main`, a lane id (`scope/name`) or the name of a local lane
    pub lane: String,
    /// use the lane / main state already in the local scope, fetching nothing (not even versions it lacks)
    pub skip_fetch: bool,
    /// fetch the target's heads before switching (else a lane or main the local scope has is switched to as
    /// it is - offline-first - and only a lane it doesn't have, or a local state that looks stale, is fetched)
    pub fetch: bool,
    pub strategy: Strategy,
    /// only the components already in the workspace
    pub workspace_only: bool,
    /// only the lane's components matching this pattern (comma separated, `!` excludes) - into an empty workspace
    pub pattern: Option<String>,
    /// a local name for the lane (`bitx lane alias`), when switching to a remote one
    pub alias: Option<String>,
    /// only the lane's components of these scopes are brought into the workspace (`ci sync` mirrors a cross-scope
    /// lane over its own scope's slice)
    pub scopes: Option<Vec<String>>,
}

pub struct SwitchReport {
    /// the target's heads were fetched first (`--fetch`, a lane the local scope didn't have, or a local state
    /// that looked stale)
    pub fetched: bool,
    /// the target lane's bit.lock came back (from when the workspace last left it)
    pub lock_restored: bool,
    /// the lane switched to; None: main
    pub lane: Option<LaneId>,
    pub checkout: CheckoutReport,
    /// components the target doesn't have: their files stay, unavailable on the current lane
    pub unavailable: Vec<ComponentId>,
}

pub fn switch(ws: &Workspace, remote: &Remote, opts: &SwitchOptions) -> Result<SwitchReport> {
    crate::checkout::ensure_workspace_config_resolved(ws)?;
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let current = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let target = crate::lanes::resolve(&repo, &opts.lane)?;
    // on main with staged components, legacy refuses first (throwForStagedComponents, before any other check), its text
    if current.is_none() {
        let staged = crate::export::staged(&repo, &bitmap, None)?;
        if !staged.is_empty() {
            bail!(
                "unable to switch/create a new lane, please export or reset the following components first: {}",
                staged.iter().map(|s| s.id.to_string()).collect::<Vec<_>>().join(", ")
            );
        }
    }
    if opts.pattern.is_some() && bitmap.entries.iter().any(|e| e.root_dir() != ".") {
        bail!("--pattern only works when the workspace is empty");
    }
    if target == current {
        let name = target
            .as_ref()
            .map(|l| l.to_string())
            .unwrap_or_else(|| "main".into());
        bail!("already checked out to \"{name}\". to be up to date with the remote lane, run \"{BIT} checkout head\"");
    }
    let checkout_opts = Options {
        to: To::Head,
        patterns: Vec::new(),
        all: true,
        strategy: opts.strategy,
        workspace_only: opts.workspace_only,
    };
    let local = match &target {
        Some(l) => Lane::load(&repo, l)?,
        None => None,
    };
    if let (Some(l), true, None) = (&target, opts.skip_fetch, &local) {
        bail!("lane {l} isn't in the local scope; run without --skip-fetch to fetch it");
    }
    // offline-first: what the local scope has is switched to as it is; the network only for a lane it doesn't
    // have (or when asked) - the CLI refreshes the remote heads afterwards, in the background. Unless what the
    // local scope has looks stale: a component would go back to an ancestor of its version (e.g. the lane was
    // merged to main on the remote and main here wasn't updated since), or a merge conflicts. Then the target's
    // heads are fetched and it's planned again, so it's switched to the head on the remote, like legacy
    let mut fetch_first = !opts.skip_fetch && (opts.fetch || (target.is_some() && local.is_none()));
    let mut planned = plan(
        ws,
        &repo,
        remote,
        opts,
        &bitmap,
        target.as_ref(),
        local,
        &checkout_opts,
        fetch_first,
    )?;
    if !fetch_first && !opts.skip_fetch && planned.maybe_stale {
        fetch_first = true;
        let local = match &target {
            Some(l) => Lane::load(&repo, l)?,
            None => None,
        };
        planned = plan(
            ws,
            &repo,
            remote,
            opts,
            &bitmap,
            target.as_ref(),
            local,
            &checkout_opts,
            true,
        )?;
    }
    let Planned {
        mut report,
        lane,
        lane_moves,
        remote_heads,
        plans,
        unavailable,
        lane_only,
        ..
    } = planned;
    crate::checkout::ensure_resolved(&plans, opts.strategy)?;

    // 3. apply: files, then .bitmap (versions, availability, the lane) and the Lane in one transaction
    crate::progress::phase("writing", 0);
    let mut bitmap = bitmap;
    crate::checkout::write_plans(ws, &plans, &mut bitmap, &mut report)?;
    crate::checkout::update_workspace_policy(ws, &repo, &plans, &mut report)?;
    // syncWithIds: available unless the target lacks it; onLanesOnly for lane components main doesn't have
    for e in bitmap.entries.iter_mut() {
        let id = e.id();
        let available = !unavailable.contains(&id);
        let on_lanes_only = lane_only.contains(&id);
        if let Some(obj) = e.value.as_object_mut() {
            obj.shift_remove("isAvailableOnCurrentLane");
            obj.shift_remove("onLanesOnly");
            if on_lanes_only {
                obj.insert("onLanesOnly".into(), true.into());
            }
            if !available || on_lanes_only {
                obj.insert("isAvailableOnCurrentLane".into(), available.into());
            }
        }
    }
    bitmap.lane = match (&target, &lane) {
        (Some(id), Some(l)) => {
            Some(json!({ "id": { "name": id.name, "scope": id.scope }, "exported": !l.is_new }))
        }
        _ => None,
    };
    let mut txn = Transaction::new();
    if let (Some(l), false) = (&lane, lane_moves.is_empty()) {
        txn.replace_object(crate::checkout::lane_object_with(&repo, l, &lane_moves)?);
    }
    if let (Some(id), Some(heads)) = (&target, &remote_heads) {
        let (path, content) = crate::checkout::remote_lane_refs(&repo, id, heads)?;
        txn.file(path, content);
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    // bit.lock goes with the lane (the install afterwards starts from the versions the target had)
    let name = |l: &Option<LaneId>| {
        l.as_ref()
            .map(|l| l.to_string())
            .unwrap_or_else(|| "main".into())
    };
    let lock_restored =
        crate::install::swap_lock_for_lane(&ws.root, &name(&current), &name(&target))?;
    if let (Some(alias), Some(id)) = (&opts.alias, &target) {
        crate::lane::alias(ws, &id.to_string(), alias)?;
    }
    Ok(SwitchReport {
        lane: target,
        checkout: report,
        unavailable,
        lock_restored,
        fetched: fetch_first,
    })
}

/// What a switch would do, planned before anything is written: the fetched (or local) target and every
/// component's plan.
struct Planned {
    report: CheckoutReport,
    lane: Option<Lane>,
    lane_moves: Vec<(ComponentId, String)>,
    remote_heads: Option<Vec<(ComponentId, String)>>,
    plans: Vec<crate::checkout::Plan>,
    unavailable: Vec<ComponentId>,
    /// components on the lane only (no head on main): .bitmap's onLanesOnly
    lane_only: Vec<ComponentId>,
    /// planned from the local state only, and it may be behind the remote: a component would go back to an
    /// ancestor of its version, or a merge conflicts
    maybe_stale: bool,
}

#[allow(clippy::too_many_arguments)]
fn plan(
    ws: &Workspace,
    repo: &Repository,
    remote: &Remote,
    opts: &SwitchOptions,
    bitmap: &crate::workspace::bitmap::BitMap,
    target: Option<&LaneId>,
    local: Option<Lane>,
    checkout_opts: &Options,
    fetch_first: bool,
) -> Result<Planned> {
    let mut report = CheckoutReport {
        strategy: opts.strategy,
        ..Default::default()
    };

    // 1. fetch, in parallel: each component's main head, and the target lane (registered after both)
    crate::progress::phase("fetching", 0);
    let (main_fetched, lane_fetched) = if !fetch_first {
        (Ok(()), None)
    } else {
        std::thread::scope(|sc| {
            // a lane created here and not exported yet has nothing on the remote to fetch
            let exported = !local.as_ref().is_some_and(|l| l.is_new);
            let lane_job = target.filter(|_| exported).map(|l| {
                sc.spawn(|| crate::import::fetch_lane(repo, remote, l, false, local.is_none()))
            });
            let main = crate::checkout::fetch_main_heads(ws, remote, bitmap, &|_| true);
            let lane = lane_job.map(|j| {
                j.join()
                    .unwrap_or_else(|_| Err(anyhow!("fetching the lane panicked")))
            });
            (main, lane)
        })
    };
    if let Err(e) = main_fetched {
        report.fetch_error = Some(format!("{e:#}"));
    }
    let mut lane: Option<Lane> = None;
    let mut lane_moves: Vec<(ComponentId, String)> = Vec::new();
    let mut remote_heads: Option<Vec<(ComponentId, String)>> = None;
    if let Some(l) = target {
        if let Some(fetched) = lane_fetched {
            match fetched {
                Ok(fetched) => {
                    if local.is_none() {
                        crate::import::register_lane(repo, l, &fetched.hash, &fetched.components)?;
                    }
                    remote_heads = Some(fetched.components.clone());
                    if let Some(mut loc) = local {
                        lane_moves = crate::checkout::sync_remote_lane(
                            repo,
                            remote,
                            &mut loc,
                            &fetched,
                            &|_| true,
                            &mut report,
                        )?;
                        lane = Some(loc);
                    }
                }
                Err(e) if local.is_some() => report.fetch_error = Some(format!("{e:#}")),
                Err(e) => return Err(e.context(format!("fetching lane {l}"))),
            }
        }
        if lane.is_none() {
            lane = Some(
                Lane::load(repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?,
            );
        }
    }

    // 2. plan: every component to its head on the target, before anything is written
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let skipped_ids: Vec<ComponentId> = report.skipped.iter().map(|(id, _)| id.clone()).collect();
    let mut plans = Vec::new();
    let mut unavailable: Vec<ComponentId> = Vec::new();
    let mut lane_only: Vec<ComponentId> = Vec::new();
    // only a plan from the local state (nothing fetched, and fetching allowed) is checked for staleness
    let check_stale = !fetch_first && !opts.skip_fetch;
    let mut maybe_stale = false;
    // the versions to check out, fetched in batches first (not one by one while planning)
    let mut wanted: Vec<(ComponentId, String)> = Vec::new();
    for entry in bitmap
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.version().is_empty())
    {
        let id = entry.id();
        if let Some(model) = ModelComponent::load(repo, &id)? {
            if let Some(h) = lane
                .as_ref()
                .and_then(|l| l.head_of(&id).cloned())
                .or_else(|| model.head())
            {
                wanted.push((id, h));
            }
        }
    }
    crate::progress::phase(
        format!(
            "fetching {} versions",
            wanted.iter().filter(|(_, h)| !repo.has(h)).count()
        ),
        0,
    );
    if !opts.skip_fetch {
        if let Err(e) = crate::checkout::prefetch_versions(repo, remote, &wanted) {
            report.fetch_error = Some(format!("{e:#}"));
        }
    }
    crate::progress::phase("planning", bitmap.entries.len());
    for entry in &bitmap.entries {
        crate::progress::tick();
        let id = entry.id();
        if entry.is_new() || entry.version().is_empty() || skipped_ids.contains(&id) {
            continue;
        }
        let Some(model) = ModelComponent::load(repo, &id)? else {
            report.skipped.push((
                id,
                crate::cmds!("not in the local scope ({BIT} import it)").into(),
            ));
            continue;
        };
        let main_head = model.head();
        let lane_head = lane.as_ref().and_then(|l| l.head_of(&id).cloned());
        if lane_head.is_some() && main_head.is_none() {
            lane_only.push(id.clone());
        }
        let Some(to_hash) = lane_head.or(main_head) else {
            unavailable.push(id);
            continue;
        };
        let Some(from_hash) = model.resolve(entry.version()) else {
            report.skipped.push((
                id.clone(),
                format!("version {} isn't in the local scope", entry.version()),
            ));
            continue;
        };
        if check_stale && !maybe_stale && from_hash != to_hash {
            maybe_stale = VersionGraph::load(repo, &id)?
                .ancestors(&from_hash)?
                .contains(&to_hash);
        }
        if let Some(mut plan) = crate::checkout::plan_component(
            ws,
            repo,
            remote,
            &ignore,
            &root_dirs,
            entry,
            &model,
            &from_hash,
            &to_hash,
            checkout_opts,
            &mut report,
        )? {
            // manifest mode: a package deleted from the repo (git doesn't have its files) stays deleted - its version
            // follows the target, its files aren't written back
            if ws.is_manifest_mode()
                && entry.is_soft_removed()
                && !ws.root.join(entry.root_dir()).is_dir()
            {
                plan.writes.clear();
            }
            plans.push(plan);
        }
    }
    if !opts.workspace_only {
        if let Some(l) = &lane {
            let missing: Vec<(ComponentId, String)> = l
                .components
                .iter()
                .filter(|(id, _)| bitmap.entries.iter().all(|e| e.id() != **id))
                .filter(|(id, _)| {
                    opts.pattern
                        .as_deref()
                        .is_none_or(|p| matches_pattern_list(id, p))
                })
                .filter(|(id, _)| opts.scopes.as_ref().is_none_or(|s| s.contains(&id.scope)))
                // a component deleted on the lane isn't brought into the workspace (legacy)
                .filter(|(_, h)| !crate::import::head_is_deleted(repo, h))
                .map(|(id, h)| (id.clone(), h.clone()))
                .collect();
            for (id, _) in &missing {
                if ModelComponent::load(repo, id)?
                    .and_then(|m| m.head())
                    .is_none()
                {
                    lane_only.push(id.clone());
                }
            }
            plans.extend(crate::checkout::plan_new_components(
                ws,
                repo,
                missing,
                &root_dirs,
                &mut report,
            )?);
            let pattern_ok = |id: &ComponentId| {
                opts.pattern
                    .as_deref()
                    .is_none_or(|p| matches_pattern_list(id, p))
            };
            plans.extend(crate::checkout::plan_adopted(
                ws,
                repo,
                bitmap,
                l,
                opts.strategy,
                &root_dirs,
                &pattern_ok,
                &mut report,
            )?);
        }
    }
    maybe_stale |= check_stale && plans.iter().any(|p| !p.conflicts.is_empty());
    Ok(Planned {
        report,
        lane,
        lane_moves,
        remote_heads,
        plans,
        unavailable,
        lane_only,
        maybe_stale,
    })
}

/// A component pattern list: comma separated, `!` excludes (like legacy's).
fn matches_pattern_list(id: &ComponentId, patterns: &str) -> bool {
    let items: Vec<&str> = patterns
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let hit =
        |p: &str| crate::models::matches_pattern(id, p) || id.to_string() == p || id.name == p;
    let (excl, incl): (Vec<&str>, Vec<&str>) = items.iter().partition(|p| p.starts_with('!'));
    (incl.is_empty() || incl.iter().any(|p| hit(p))) && !excl.iter().any(|p| hit(p[1..].trim()))
}

/// The remote heads of the current lane and of main, fetched into the local scope (what an offline-first switch
/// leaves for later): `bitx status` then shows what moved. The local lane and the workspace stay as they are.
pub fn refresh_heads(ws: &Workspace, remote: &Remote) -> Result<()> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let on_exported_lane = bitmap
        .lane_id()
        .and_then(|l| LaneId::parse(&l))
        .and_then(|l| Lane::load(&repo, &l).ok().flatten())
        .is_some_and(|l| !l.is_new);
    if on_exported_lane {
        crate::lane::fetch(ws, remote, None, false)?;
    }
    crate::checkout::fetch_main_heads(ws, remote, &bitmap, &|_| true)
}

/// Components a lane created, unavailable on main after switching there, back to new components (legacy's
/// `bitMap.resetLaneComponentsToNew` + `scope.removeMany`): the `.bitmap` entry a new component's (no scope or
/// version, the scope as defaultScope) and the lane-only Component out of the local scope, so the next tag gives
/// them their first version on main (what `bitx ci merge` releases from a lane). The ids reset.
pub fn reset_lane_components_to_new(ws: &Workspace) -> Result<Vec<ComponentId>> {
    let mut bitmap = ws.bitmap()?;
    if bitmap.lane_id().is_some() {
        return Ok(Vec::new());
    }
    let repo = Repository::open(&ws.scope_path)?;
    let mut txn = Transaction::new();
    let mut reset = Vec::new();
    for e in bitmap
        .entries
        .iter_mut()
        .filter(|e| !e.is_available_on_current_lane())
    {
        let id = e.id();
        let mut fresh = serde_json::Map::new();
        fresh.insert("name".into(), json!(id.name));
        fresh.insert("scope".into(), json!(""));
        fresh.insert("version".into(), json!(""));
        fresh.insert("defaultScope".into(), json!(id.scope));
        fresh.insert("mainFile".into(), json!(e.main_file()));
        fresh.insert("rootDir".into(), json!(e.root_dir()));
        e.value = serde_json::Value::Object(fresh);
        if let Some(m) = ModelComponent::load(&repo, &id)? {
            txn.remove_object(m.hash.clone());
        }
        reset.push(id);
    }
    if reset.is_empty() {
        return Ok(reset);
    }
    let index_path = repo.path.join("index.json");
    if let Some(mut index) = crate::repo::read_json_opt(&index_path)? {
        if let Some(comps) = index["components"].as_array_mut() {
            comps.retain(|c| {
                !reset.iter().any(|id| {
                    c["id"]["scope"] == id.scope.as_str() && c["id"]["name"] == id.name.as_str()
                })
            });
        }
        txn.file(
            index_path,
            format!("{}\n", crate::json::stringify_indent(&index, 2)?),
        );
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    Ok(reset)
}
