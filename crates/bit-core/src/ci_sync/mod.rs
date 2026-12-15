//! `bitx ci sync` (legacy `bit ci sync`): reconciles Bit lanes and the main scope with git branches (and, with a git
//! host configured, pull requests). Stateless: each run compares a lane's remote head with what the branch's
//! committed .bitmap records and converges.
//!
//! bitx runs the PR-less path: no git host provider is wired, so the git half of every action runs and PR operations
//! are reported as skipped.

pub mod config;
pub mod git;
pub mod init;
pub mod lane_sync;
pub mod main_sync;
pub mod planner;

use std::path::Path;

use anyhow::{bail, Result};

use crate::workspace::Workspace;
use config::{parse_lane_target, SyncConfig};
use git::Git;

pub const HALT: &str = "HALTED";
pub const REFUSED: &str = "REFUSED";
pub const SYNC_COMMIT_MARKER: &str = "[bit-sync]";
pub const LANE_HEAD_TRAILER: &str = "Bit-Lane-Head";

/// A warning line (legacy consoleWarning / formatWarningSummary), on stderr.
pub fn warn(msg: &str) {
    eprintln!("⚠ {msg}");
}

/// The marker alone on its own line: a commit this reconciler wrote.
pub fn is_sync_authored_message(message: &str) -> bool {
    message
        .lines()
        .any(|l| l.trim_end_matches('\r') == SYNC_COMMIT_MARKER)
}

/// The objects of every version `.bitmap` records, fetched where the local scope lacks them (legacy
/// importCurrentObjects): a cold runner would otherwise read each component as unloadable or modified.
pub(crate) fn import_current_objects(ws: &Workspace, remote: &crate::remote::Remote) -> Result<()> {
    use crate::models::{ModelComponent, Version};
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    let bm = ws.bitmap()?;
    let exported: Vec<_> = bm
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.id().scope.is_empty())
        .collect();
    // main's heads too (and refs/remotes/<scope>/main): a model that came only from a lane fetch would otherwise read
    // its main tags as local, unexported versions
    let ids: Vec<_> = exported.iter().map(|e| e.id()).collect();
    if !ids.is_empty() {
        let _ = crate::import::fetch_main_heads(&repo, remote, &ids);
    }
    let resolve = |e: &crate::workspace::bitmap::BitMapEntry| -> Result<Option<String>> {
        let model = ModelComponent::load(&repo, &e.id())?;
        Ok(model
            .and_then(|m| m.resolve(e.version()))
            .or_else(|| (e.version().len() == 40).then(|| e.version().to_string())))
    };
    // the versions and their files in bulk (parallel batches per scope); one by one below only what that missed
    let complete =
        |hash: &str| -> Result<bool> {
            Ok(Version::load(&repo, hash)?
                .is_some_and(|v| v.files().iter().all(|f| repo.has(&f.hash))))
        };
    let wanted: Vec<(crate::models::ComponentId, String)> = exported
        .iter()
        .filter_map(|e| Some((e.id(), resolve(e).ok().flatten()?)))
        .filter(|(_, h)| !complete(h).unwrap_or(false))
        .collect();
    if !wanted.is_empty() {
        let _ = crate::checkout::prefetch_versions(&repo, remote, &wanted);
    }
    for e in exported {
        let id = e.id();
        let Some(hash) = resolve(e)? else { continue };
        if !complete(&hash)? {
            crate::checkout::fetch_version(&repo, remote, &id, &hash)?;
        }
    }
    Ok(())
}

#[derive(Debug, Default, Clone)]
pub struct SyncOptions {
    pub lane: Option<String>,
    pub branch: Option<String>,
    pub all: bool,
    pub main: bool,
    pub dry_run: bool,
    pub init: bool,
}

fn ten(files: &[String]) -> String {
    format!(
        "{}{}",
        files
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        if files.len() > 10 { ", …" } else { "" }
    )
}

/// The run: its summary lines joined, or an error naming the halted (or refused) targets — every target is still
/// attempted first.
pub fn sync(root: &Path, opts: &SyncOptions) -> Result<String> {
    if opts.init {
        if opts.lane.is_some() || opts.branch.is_some() || opts.all || opts.main || opts.dry_run {
            bail!("bit ci sync --init cannot be combined with a lane argument, --branch, --all, --main or --dry-run: it only scaffolds onboarding files (workflows + workspace.jsonc config) and exits — it never reconciles");
        }
        return init::init(&Workspace::find(root)?);
    }
    let narrower = opts
        .lane
        .as_ref()
        .map(|l| format!("a lane argument (\"{l}\")"))
        .or_else(|| opts.branch.as_ref().map(|b| format!("--branch (\"{b}\")")))
        .or_else(|| opts.main.then(|| "--main".to_string()));
    if opts.all {
        if let Some(n) = narrower {
            bail!("--all cannot be combined with {n}: --all reconciles every mapped lane plus the main scope, and is what runs when no target is given");
        }
    }
    let selectors: Vec<String> = [
        opts.lane
            .as_ref()
            .map(|l| format!("a lane argument (\"{l}\")")),
        opts.branch.as_ref().map(|b| format!("--branch (\"{b}\")")),
        opts.main.then(|| "--main".to_string()),
    ]
    .into_iter()
    .flatten()
    .collect();
    if selectors.len() > 1 {
        let winner = if opts.main {
            "--main".to_string()
        } else {
            format!(
                "--branch (\"{}\")",
                opts.branch.as_deref().unwrap_or_default()
            )
        };
        bail!(
            "{} cannot be combined with {}: each selects the single target this run reconciles, and only {winner} would have run — the rest would be silently dropped, leaving a run that reports success while a target you named was never visited",
            selectors[0],
            selectors[1..].join(" or with ")
        );
    }

    let ws = Workspace::find(root)?;
    let raw = ws
        .config()?
        .map(|c| c["teambit.git/ci"]["sync"].clone())
        .unwrap_or(serde_json::Value::Null);
    let cfg = SyncConfig::resolve(&raw)?;
    let default_scope = ws.default_scope()?.unwrap_or_default();
    let g = Git::new(&ws.root);
    let default_branch = g.detect_default_branch().unwrap_or_else(|| {
        println!("Unable to detect default branch, using 'master'");
        "master".into()
    });

    let dirty = g.dirty_files().unwrap_or_default();
    if opts.dry_run && !dirty.is_empty() {
        bail!(
            "bit ci sync --dry-run refuses to run: the working tree has {} uncommitted change(s), and computing the plan force-checkouts branches and removes untracked files, which would discard them. Commit or stash them first: {}",
            dirty.len(),
            ten(&dirty)
        );
    }
    if !dirty.is_empty() {
        warn(&format!(
            "the working tree has {} uncommitted change(s). \"bit ci sync\" force-checkouts branches and removes untracked files (except .bit/ and node_modules/), so these will be discarded: {}",
            dirty.len(),
            ten(&dirty)
        ));
    }
    let has_origin = g.run(&["remote", "get-url", "origin"]).is_ok_and(|o| o.ok);
    warn(&format!(
        "no git host provider is configured{} — skipping all pull request operations",
        if has_origin {
            ""
        } else {
            " (and the \"origin\" remote could not be read)"
        }
    ));

    let main_sync = main_sync::MainSyncExecutor {
        root: &ws.root,
        git: &g,
        cfg: &cfg,
        default_branch: &default_branch,
        default_scope: &default_scope,
    };
    let lanes =
        lane_sync::LaneSyncExecutor::new(&ws.root, &g, &cfg, &default_branch, &default_scope);

    if opts.main {
        return summarize(vec![main_sync.run(opts.dry_run)]);
    }
    if let Some(branch) = &opts.branch {
        if *branch == default_branch {
            return Ok(format!("branch {branch} is the default branch — reconcile it with \"bit ci sync --main\"; nothing to do"));
        }
        if *branch == cfg.main_sync_branch {
            return Ok(format!(
                "branch {branch} is the main sync branch maintained by this command; nothing to do"
            ));
        }
        let Some(lane) = cfg.syncable_lane_for_branch(branch) else {
            return Ok(format!(
                "branch {branch} does not map to a valid lane name; nothing to do"
            ));
        };
        if let Some(skip) = not_syncable(&lane, &cfg, &default_branch)? {
            return Ok(format!("{skip} (branch {branch})"));
        }
        let target = lanes.branch_lane_target(branch, &lane);
        return summarize(vec![lanes.sync_lane(&target, opts.dry_run, false)]);
    }
    if let Some(lane) = &opts.lane {
        let target = parse_lane_target(lane, &default_scope)?;
        if let Some(skip) = not_syncable(&target.1, &cfg, &default_branch)? {
            return Ok(skip);
        }
        return summarize(vec![lanes.sync_lane(&target, opts.dry_run, true)]);
    }

    let mut lines = Vec::new();
    let (targets, errors) = lanes.list_lanes_to_sync();
    lines.extend(errors);
    let names: Vec<&str> = targets.iter().map(|(_, n)| n.as_str()).collect();
    println!(
        "Reconciling {} mapped lane(s) of {default_scope}{}",
        targets.len(),
        if names.is_empty() {
            String::new()
        } else {
            format!(": {}", names.join(", "))
        }
    );
    for t in &targets {
        lines.push(lanes.sync_lane(t, opts.dry_run, false));
    }
    lines.push(main_sync.run(opts.dry_run));
    summarize(lines)
}

/// Why a lane name must not reach the lane executor (legacy laneNotSyncableReason).
fn not_syncable(lane: &str, cfg: &SyncConfig, default_branch: &str) -> Result<Option<String>> {
    if lane == "main" {
        return Ok(Some("\"main\" is not a lane — reconcile the main scope with \"bit ci sync --main\"; nothing to do".into()));
    }
    let branch = cfg.lane_to_branch(lane)?;
    if branch == default_branch {
        return Ok(Some(format!("lane {lane} maps to the default branch {branch} — reconcile it with \"bit ci sync --main\"; nothing to do")));
    }
    if branch == cfg.main_sync_branch {
        return Ok(Some(format!("lane {lane} maps to {branch}, the main sync branch maintained by this command; nothing to do")));
    }
    if !cfg.should_sync_lane(lane) {
        return Ok(Some(format!(
            "lane {lane} is not matched by the sync config (lanes: {}); nothing to do",
            serde_json::to_string(&cfg.lanes)?
        )));
    }
    Ok(None)
}

/// legacy summarizeSync: any halt (then any refusal) fails the run, after every target ran.
fn summarize(lines: Vec<String>) -> Result<String> {
    let summary = lines.join("\n");
    let halted = lines.iter().filter(|l| l.starts_with(HALT)).count();
    if halted > 0 {
        bail!("bit ci sync could not reconcile {halted} target(s):\n{summary}");
    }
    let refused: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix(REFUSED))
        .map(str::trim)
        .collect();
    if !refused.is_empty() {
        bail!("{}", refused.join("\n"));
    }
    Ok(summary)
}
