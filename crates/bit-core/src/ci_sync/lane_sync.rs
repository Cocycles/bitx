//! One lane against its git branch (legacy lane-sync-executor): the branch's committed `.bitmap` is the record of
//! which lane state it mirrors; the planner decides, the actions here write. Never errors out of `sync_lane`: a
//! failure is a HALTED line, so the lanes after it still run.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;

use super::config::SyncConfig;
use super::git::Git;
use super::planner::{plan_lane_sync, KeepReason, LaneSyncAction, LaneSyncInput, Ownership};
use super::{is_sync_authored_message, warn, HALT, LANE_HEAD_TRAILER, REFUSED, SYNC_COMMIT_MARKER};
use crate::checkout::Strategy;
use crate::models::ComponentId;
use crate::remote::Remote;
use crate::workspace::{BitMap, Workspace};

/// (host scope, lane name)
pub type LaneTarget = (String, String);

pub const ABSENT_ON_BRANCH: &str = "<absent>";
pub const ADOPTION_TRAILER: &str = "Bit-Adopted";

type LaneComps = Vec<(ComponentId, String)>;

/// sha1 over sorted `id@version` lines: one token, for the `Bit-Lane-Head` trailer too.
pub fn fingerprint(id_at_version: &[String]) -> String {
    let mut v = id_at_version.to_vec();
    v.sort();
    crate::hash::sha1_hex(v.join("\n").as_bytes())
}

pub fn lane_head_fingerprint(comps: &LaneComps) -> String {
    fingerprint(
        &comps
            .iter()
            .map(|(id, h)| format!("{id}@{h}"))
            .collect::<Vec<_>>(),
    )
}

/// What a branch's committed `.bitmap` says: the exported lane it points at, and `scope/name` → version.
#[derive(Debug, Clone, Default)]
pub struct BranchBitmap {
    pub lane: Option<String>,
    pub versions: BTreeMap<String, String>,
}

pub fn parse_branch_bitmap(content: Option<&str>) -> Option<BranchBitmap> {
    let content = content.filter(|c| !c.trim().is_empty())?;
    let bm = BitMap::parse(content).ok()?;
    let versions = bm
        .entries
        .iter()
        .filter(|e| !e.version().is_empty())
        .map(|e| (e.id().to_string(), e.version().to_string()))
        .collect();
    let exported = bm.lane.as_ref().is_some_and(|l| l["exported"] != false);
    let lane = if exported {
        bm.lane_id().filter(|l| !l.starts_with('/'))
    } else {
        None
    };
    Some(BranchBitmap { lane, versions })
}

pub fn branch_state_fingerprint(state: &BranchBitmap, ids: &[String]) -> String {
    fingerprint(
        &ids.iter()
            .map(|id| {
                format!(
                    "{id}@{}",
                    state
                        .versions
                        .get(id)
                        .map(String::as_str)
                        .unwrap_or(ABSENT_ON_BRANCH)
                )
            })
            .collect::<Vec<_>>(),
    )
}

pub fn build_sync_commit_message(lane: &str, head: &str, adopted: bool) -> String {
    let mut lines = vec![
        format!(
            "chore(bit-sync): sync lane {lane} @ {}",
            &head[..9.min(head.len())]
        ),
        String::new(),
        format!("{LANE_HEAD_TRAILER}: {head}"),
    ];
    if adopted {
        lines.push(format!("{ADOPTION_TRAILER}: true"));
    }
    lines.push(SYNC_COMMIT_MARKER.into());
    lines.join("\n")
}

fn short(h: &str) -> &str {
    &h[..9.min(h.len())]
}

#[derive(Default)]
struct BranchSyncState {
    state_commit: Option<String>,
    bitmap: Option<BranchBitmap>,
    has_dev_commits: bool,
    state_commit_bundles_sources: bool,
    tip_message: String,
    tip_sha: Option<String>,
}

enum Exported {
    Noop,
    Exported,
}

enum Recorded {
    Unreadable,
    Raced,
    Ok { lane_head: String },
}

pub struct LaneSyncExecutor<'a> {
    pub root: &'a Path,
    pub git: &'a Git,
    pub cfg: &'a SyncConfig,
    pub default_branch: &'a str,
    pub default_scope: &'a str,
    remote: Remote,
    fetched: Cell<bool>,
}

fn dry_run_line(lane: &str, action: &LaneSyncAction) -> String {
    match action {
        LaneSyncAction::Halt(r) => format!("{HALT} {lane} -> {r}"),
        a => format!("{lane} -> {}", action_name(a)),
    }
}

fn action_name(a: &LaneSyncAction) -> &'static str {
    match a {
        LaneSyncAction::Noop(_) => "noop",
        LaneSyncAction::ImportLane => "import-lane",
        LaneSyncAction::ExportBranch => "export-branch",
        LaneSyncAction::MergeDiverged => "merge-diverged",
        LaneSyncAction::AdoptBranch => "adopt-branch",
        LaneSyncAction::ClosePr { .. } => "close-pr",
        LaneSyncAction::Halt(_) => "halt",
    }
}

fn kept_because(k: KeepReason) -> &'static str {
    match k {
        KeepReason::UnmergedCommits => "it carries commits that are not in the default branch",
        KeepReason::TipNotASyncCommit => "its tip is not one of this reconciler's own commits, so the work in it may exist nowhere else",
        KeepReason::TipAdvancedDuringRun => "its tip advanced after the ownership evidence was read, so it may carry work this run never saw",
        KeepReason::AdoptedBranch => "it was adopted from a pre-existing branch, and only merging (not deleting) proves its history is safe to retire",
    }
}

impl<'a> LaneSyncExecutor<'a> {
    pub fn new(
        root: &'a Path,
        git: &'a Git,
        cfg: &'a SyncConfig,
        default_branch: &'a str,
        default_scope: &'a str,
    ) -> Self {
        Self {
            root,
            git,
            cfg,
            default_branch,
            default_scope,
            remote: Remote::new(),
            fetched: Cell::new(false),
        }
    }

    fn fetch_once(&self) -> Result<()> {
        if !self.fetched.get() {
            self.git.fetch_all()?;
            self.fetched.set(true);
        }
        Ok(())
    }

    fn ws(&self) -> Result<Workspace> {
        Workspace::find(self.root)
    }

    fn file_at(&self, rev: &str, path: &str) -> Option<String> {
        self.git
            .run(&["show", &format!("{rev}:./{path}")])
            .ok()
            .filter(|o| o.ok)
            .map(|o| o.stdout)
    }

    /// The lane a lane-mapped branch mirrors: its `.bitmap` pointer when that names a lane of this name.
    pub fn branch_lane_target(&self, branch: &str, lane: &str) -> LaneTarget {
        let _ = self.fetch_once();
        let pointer = parse_branch_bitmap(
            self.file_at(&format!("origin/{branch}"), ".bitmap")
                .as_deref(),
        )
        .and_then(|b| b.lane);
        match pointer.and_then(|p| super::config::parse_lane_target(&p, self.default_scope).ok()) {
            Some(t) if t.1 == lane => t,
            _ => (self.default_scope.to_string(), lane.to_string()),
        }
    }

    /// The lanes an `--all` run visits: the remote's lanes and the lane-mapped branches on origin.
    pub fn list_lanes_to_sync(&self) -> (Vec<LaneTarget>, Vec<String>) {
        if self.cfg.lanes.is_empty() {
            warn(
                "sync.lanes is empty — lane mirroring is disabled, reconciling the main scope only",
            );
            return (Vec::new(), Vec::new());
        }
        let mut errors = Vec::new();
        let mut targets: BTreeMap<String, LaneTarget> = BTreeMap::new();
        let scope = self.default_scope;
        match self.remote.list_lanes(scope, &[]) {
            Ok(lanes) => {
                for (id, _) in lanes {
                    targets.insert(format!("{scope}/{}", id.name), (scope.to_string(), id.name));
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("not found") {
                    warn(&format!("No lanes found on {scope} — reconciling lane-mapped branches and the main scope only"));
                } else {
                    errors.push(format!(
                        "{HALT} lanes -> could not list the lanes of {scope}: {msg}"
                    ));
                }
            }
        }
        match self.git.ok(&["ls-remote", "--heads", "origin"]) {
            Ok(out) => {
                for branch in out.lines().filter_map(|l| l.split('\t').nth(1)).filter_map(|r| r.trim().strip_prefix("refs/heads/")) {
                    if branch == self.default_branch || branch == self.cfg.main_sync_branch {
                        continue;
                    }
                    let Some(lane) = self.cfg.syncable_lane_for_branch(branch) else { continue };
                    let t = self.branch_lane_target(branch, &lane);
                    targets.insert(format!("{}/{}", t.0, t.1), t);
                }
            }
            Err(e) => errors.push(format!(
                "{HALT} lanes -> could not list the branches of \"origin\", so a lane deleted on bit.cloud may have kept an orphan branch and an open PR: {e:#}"
            )),
        }
        let mut lanes: Vec<LaneTarget> = targets
            .into_values()
            .filter(|(_, n)| n != "main" && self.cfg.should_sync_lane(n))
            .collect();
        lanes.sort_by(|a, b| a.1.cmp(&b.1));
        (lanes, errors)
    }

    /// A summary line; HALTED / REFUSED prefixed when the lane can't be reconciled.
    pub fn sync_lane(&self, target: &LaneTarget, dry_run: bool, explicit: bool) -> String {
        let lane_name = &target.1;
        let lane_id = format!("{}/{}", target.0, target.1);
        let branch = match self.cfg.lane_to_branch(lane_name) {
            Ok(b) => b,
            Err(e) => {
                let reason = format!("unexpected error: {e:#}");
                warn(&format!("Cannot sync lane {lane_id}: {reason}"));
                return format!("{HALT} {lane_name} -> {reason}");
            }
        };
        match self.reconcile(target, &lane_id, &branch, dry_run, explicit) {
            Ok(line) => line,
            Err(e) => self.halt(
                &lane_id,
                lane_name,
                &branch,
                &format!("unexpected error: {e:#}"),
                dry_run,
            ),
        }
    }

    fn halt(
        &self,
        lane_id: &str,
        lane_name: &str,
        branch: &str,
        reason: &str,
        dry_run: bool,
    ) -> String {
        warn(&format!(
            "Cannot sync lane {lane_id} automatically: {reason}"
        ));
        if dry_run {
            warn("Dry-run: the PR is not labelled or commented on");
        } else {
            warn(&format!(
                "No configured git host provider — skipping conflict label/comment for {branch}"
            ));
        }
        format!("{HALT} {lane_name} -> {reason}")
    }

    /// The lane's components on its hosting scope; None when the lane doesn't exist.
    fn remote_lane(&self, target: &LaneTarget) -> Result<Option<LaneComps>> {
        let id = format!("{}/{}", target.0, target.1);
        match self.remote.list_lanes(&target.0, std::slice::from_ref(&id)) {
            Ok(lanes) => Ok(lanes
                .into_iter()
                .find(|(l, _)| l.name == target.1 && l.scope == target.0)
                .map(|(_, c)| c)),
            Err(e) if format!("{e:#}").contains("not found") => Ok(None),
            Err(e) => anyhow::bail!("Failed to read lane {id} from the remote: {e:#}"),
        }
    }

    fn own(&self, comps: &LaneComps) -> LaneComps {
        comps
            .iter()
            .filter(|(id, _)| id.scope == self.default_scope)
            .cloned()
            .collect()
    }

    fn reconcile(
        &self,
        target: &LaneTarget,
        lane_id: &str,
        branch: &str,
        dry_run: bool,
        explicit: bool,
    ) -> Result<String> {
        let lane_name = target.1.as_str();
        self.fetch_once()?;
        let db = self.default_branch;
        if branch == db || branch == self.cfg.main_sync_branch {
            let what = if branch == db {
                "the repository's default branch"
            } else {
                "the main sync branch maintained by this command"
            };
            let reason = format!("lane {lane_id} maps to {branch}, which is {what}; the main scope is reconciled by \"bit ci sync --main\", never as a lane. Nothing was written");
            if explicit {
                warn(&format!("Cannot sync lane {lane_id}: {reason}"));
                return Ok(format!("{REFUSED} {lane_name} -> {reason}"));
            }
            let s = format!("{lane_name} -> skipped ({reason})");
            warn(&s);
            return Ok(s);
        }

        let remote_lane = self.remote_lane(target)?;
        let own = remote_lane
            .as_ref()
            .map(|c| self.own(c))
            .unwrap_or_default();
        let lane_head = remote_lane.as_ref().map(|_| lane_head_fingerprint(&own));
        let branch_exists = self.git.remote_branch_exists(branch);
        let state = if branch_exists {
            self.read_branch_sync_state(branch)?
        } else {
            BranchSyncState::default()
        };

        let mirrored = state.bitmap.as_ref().and_then(|b| b.lane.clone());
        let claim = match (&mirrored, &state.state_commit) {
            (Some(_), Some(sc)) => self.assess_ownership(branch, sc),
            _ => Ownership::InheritedOrNone,
        };
        let mirrored_live = (claim == Ownership::OwnLive)
            .then(|| mirrored.clone())
            .flatten();
        if lane_head.is_some() {
            if let Some(m) = mirrored_live.as_ref().filter(|m| m.as_str() != lane_id) {
                return Ok(self.halt(
                    lane_id,
                    lane_name,
                    branch,
                    &format!("branch {branch} mirrors lane {m}; refusing to plan for {lane_id} — two lanes with the same name in different scopes map to the same branch, and reconciling this one would overwrite the other lane's mirror"),
                    dry_run,
                ));
            }
        }

        let foreign: Vec<String> = remote_lane
            .as_ref()
            .map(|c| {
                c.iter()
                    .filter(|(id, _)| id.scope != self.default_scope)
                    .map(|(id, _)| id.to_string())
                    .collect()
            })
            .unwrap_or_default();
        if !foreign.is_empty() && own.is_empty() {
            return Ok(self.cross_scope_outcome(
                lane_id,
                lane_name,
                branch,
                branch_exists,
                &foreign,
                mirrored_live.as_deref() == Some(lane_id),
                explicit,
                dry_run,
            ));
        }
        if !foreign.is_empty() {
            warn(&format!(
                "{lane_name}: cross-scope lane — mirroring its {} {} component(s); {} component(s) from other scope(s) stay on the lane as package dependencies ({})",
                own.len(),
                self.default_scope,
                foreign.len(),
                cap(&foreign, 5).join(", ")
            ));
        }

        let lane_is_gone = branch_exists && lane_head.is_none();
        let ownership = if lane_is_gone && mirrored.as_deref() == Some(lane_id) {
            claim
        } else {
            Ownership::InheritedOrNone
        };
        let own_ids: Vec<String> = own.iter().map(|(id, _)| id.to_string()).collect();
        let last_synced = match (&remote_lane, &state.bitmap) {
            (Some(_), Some(bm)) if mirrored.as_deref() == Some(lane_id) => {
                Some(branch_state_fingerprint(bm, &own_ids))
            }
            _ => None,
        };
        let tip_is_sync = is_sync_authored_message(&state.tip_message);
        let independent = ownership == Ownership::OwnLive
            && state
                .state_commit
                .as_ref()
                .is_some_and(|sc| self.independent_history_below(sc));
        let may_carry_work = state.has_dev_commits || state.state_commit_bundles_sources;
        let names_different = last_synced.is_none()
            && may_carry_work
            && mirrored.as_ref().is_some_and(|m| m != lane_id)
            && !self.branch_bitmap_unchanged_since_fork(branch);

        let action = plan_lane_sync(&LaneSyncInput {
            lane_head: lane_head.clone(),
            branch_exists,
            last_synced_head: last_synced.clone(),
            has_dev_commits: state.has_dev_commits,
            state_commit_bundles_sources: state.state_commit_bundles_sources,
            tip_is_sync_commit: tip_is_sync,
            has_independent_history: independent,
            conflict_label_present: false,
            branch_names_different_lane: names_different,
            ownership: Some(ownership),
        });
        println!(
            "{lane_name} -> {} (branch: {branch}, lane head: {}, branch state: {}, dev commits: {}{}{})",
            action_name(&action),
            lane_head.as_deref().map(short).unwrap_or("none"),
            last_synced.as_deref().map(short).unwrap_or("none"),
            state.has_dev_commits,
            if state.state_commit_bundles_sources { " (+sources bundled into the state commit)" } else { "" },
            if lane_is_gone { format!(", branch claim: {}", ownership_name(ownership)) } else { String::new() }
        );
        if dry_run {
            let line = dry_run_line(lane_name, &action);
            warn(&format!("Dry-run: {line}"));
            return Ok(line);
        }
        Ok(match action {
            LaneSyncAction::Noop(r) => format!("{lane_name} -> noop ({r})"),
            LaneSyncAction::ImportLane => self.with_restore(|| {
                self.import_lane(
                    target,
                    lane_id,
                    branch,
                    branch_exists,
                    lane_head.as_deref().unwrap_or_default(),
                )
            }),
            LaneSyncAction::ExportBranch => self
                .with_restore(|| self.export_branch(target, lane_id, branch, remote_lane.as_ref())),
            LaneSyncAction::MergeDiverged => self.with_restore(|| {
                self.merge_diverged(target, lane_id, branch, remote_lane.as_ref())
            }),
            LaneSyncAction::AdoptBranch => {
                self.with_restore(|| self.adopt_branch(target, lane_id, branch))
            }
            LaneSyncAction::ClosePr {
                delete_branch,
                keep,
            } => self.close_pr(
                lane_id,
                lane_name,
                branch,
                delete_branch,
                keep,
                state.tip_sha.as_deref(),
            ),
            LaneSyncAction::Halt(r) => self.halt(lane_id, lane_name, branch, &r, false),
        })
    }

    /// An action, then git back on the default branch (and bit on main); its failure a HALTED line.
    fn with_restore(&self, f: impl FnOnce() -> Result<String>) -> String {
        let out = f();
        if let Err(e) = self.restore() {
            warn(&format!(
                "Could not restore the workspace after sync: {e:#}"
            ));
        }
        out.unwrap_or_else(|e| format!("{HALT} {e:#}"))
    }

    fn restore(&self) -> Result<()> {
        let db = self.default_branch;
        let start = if self.git.local_branch_exists(db) {
            None
        } else {
            Some(format!("origin/{db}"))
        };
        self.git.checkout_pristine(db, start.as_deref())
    }

    #[allow(clippy::too_many_arguments)]
    fn cross_scope_outcome(
        &self,
        lane_id: &str,
        lane_name: &str,
        branch: &str,
        branch_exists: bool,
        foreign: &[String],
        mid_flight: bool,
        explicit: bool,
        dry_run: bool,
    ) -> String {
        let ds = self.default_scope;
        let desc = cross_scope_description(foreign, ds);
        if mid_flight {
            let reason = format!(
                "every {ds} component left the lane after it was mirrored onto {branch}: {desc}; the branch and the lane can no longer be reconciled automatically — see the docs' Cross-scope lanes section"
            );
            return self.halt(lane_id, lane_name, branch, &reason, dry_run);
        }
        if explicit {
            let outcome = if branch_exists {
                format!("Nothing was written; the existing branch {branch} was left untouched")
            } else {
                "No branch was created and nothing was written".to_string()
            };
            let reason = format!(
                "nothing to mirror: {desc} — this repository reconciles only its own scope's slice of a lane, and this lane has none. See the docs' Cross-scope lanes section. {outcome}"
            );
            warn(&format!("Cannot sync lane {lane_id}: {reason}"));
            return format!("{REFUSED} {lane_name} -> {reason}");
        }
        let s = format!("{lane_name} -> skipped (nothing to mirror: {desc} — no branch created; see the docs' Cross-scope lanes section)");
        warn(&s);
        s
    }

    fn read_branch_sync_state(&self, branch: &str) -> Result<BranchSyncState> {
        let rev = format!("origin/{branch}");
        let tip_sha = self.git.rev(&rev);
        let tip_message = self.git.ok(&["log", &rev, "-n", "1", "--format=%B"])?;
        let state_commit = Some(self.git.ok(&[
            "log",
            &rev,
            "--first-parent",
            "-n",
            "1",
            "--format=%H",
            "--",
            ".bitmap",
        ])?)
        .filter(|s| !s.is_empty());
        let bitmap = parse_branch_bitmap(self.file_at(&rev, ".bitmap").as_deref());
        let range = match &state_commit {
            Some(sc) => format!("{sc}..{rev}"),
            None => format!("origin/{}..{rev}", self.default_branch),
        };
        let count = self.git.run(&["rev-list", &range, "--count"])?.stdout;
        let has_dev_commits = count.trim().parse::<u64>().map(|n| n > 0).unwrap_or(true);
        let bundles = !has_dev_commits
            && state_commit.is_some()
            && state_commit == tip_sha
            && self.sources_touched_since_previous_state(&rev);
        Ok(BranchSyncState {
            state_commit,
            bitmap,
            has_dev_commits,
            state_commit_bundles_sources: bundles,
            tip_message,
            tip_sha,
        })
    }

    fn sources_touched_since_previous_state(&self, rev: &str) -> bool {
        let prev = self
            .git
            .run(&[
                "log",
                rev,
                "--first-parent",
                "-n",
                "1",
                "--skip",
                "1",
                "--format=%H",
                "--",
                ".bitmap",
            ])
            .map(|o| o.stdout.trim().to_string())
            .unwrap_or_default();
        let base = if prev.is_empty() {
            self.git
                .run(&[
                    "merge-base",
                    &format!("origin/{}", self.default_branch),
                    rev,
                ])
                .map(|o| o.stdout.trim().to_string())
                .unwrap_or_default()
        } else {
            prev
        };
        if base.is_empty() {
            return true;
        }
        match self
            .git
            .run(&["diff", "--name-only", &format!("{base}..{rev}")])
        {
            Ok(o) if o.ok => o
                .stdout
                .lines()
                .map(str::trim)
                .any(|n| !n.is_empty() && n != ".bitmap"),
            _ => true,
        }
    }

    fn is_ancestor(&self, a: &str, b: &str) -> Result<bool> {
        let sha = self.git.ok(&["rev-parse", a])?;
        let base = self.git.ok(&["merge-base", a, b])?;
        anyhow::ensure!(
            !sha.is_empty() && !base.is_empty(),
            "could not compare {a} against {b}"
        );
        Ok(sha == base)
    }

    fn assess_ownership(&self, branch: &str, state_commit: &str) -> Ownership {
        let db = format!("origin/{}", self.default_branch);
        let r = (|| -> Result<Ownership> {
            if !self.is_ancestor(state_commit, &db)? {
                return Ok(Ownership::OwnLive);
            }
            if self.is_ancestor(&format!("origin/{branch}"), &db)? {
                return Ok(Ownership::OwnMerged);
            }
            Ok(Ownership::OwnSuperseded)
        })();
        r.unwrap_or_else(|e| {
            warn(&format!("Could not establish whether {branch} is already merged into {}, so its ownership could not be determined; treating it as inherited-or-none (no branch is retired, and the branch is not treated as any lane's live mirror): {e:#}", self.default_branch));
            Ownership::InheritedOrNone
        })
    }

    /// The oldest commit unique to the branch isn't bit-authored: a human made the branch first.
    fn independent_history_below(&self, state_commit: &str) -> bool {
        match self.git.run(&[
            "log",
            &format!("origin/{}..{state_commit}", self.default_branch),
            "--first-parent",
            "--reverse",
            "--format=%B%x1e",
        ]) {
            Ok(o) if o.ok => {
                let first = o
                    .stdout
                    .split('\x1e')
                    .map(str::trim)
                    .find(|m| !m.is_empty());
                first.is_some_and(|m| {
                    !(is_sync_authored_message(m)
                        && m.lines()
                            .any(|l| l.starts_with(&format!("{LANE_HEAD_TRAILER}: "))))
                })
            }
            _ => true,
        }
    }

    fn branch_bitmap_unchanged_since_fork(&self, branch: &str) -> bool {
        let Ok(base) = self.git.ok(&[
            "merge-base",
            &format!("origin/{}", self.default_branch),
            &format!("origin/{branch}"),
        ]) else {
            return false;
        };
        match (
            self.git.rev(&format!("origin/{branch}:./.bitmap")),
            self.git.rev(&format!("{base}:./.bitmap")),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// The workspace onto the lane: its files (`theirs`) or the branch's kept (`!theirs`).
    fn materialize_lane(&self, lane_id: &str, theirs: bool) -> Result<()> {
        let ws = self.ws()?;
        let on_target =
            |ws: &Workspace| ws.bitmap().ok().and_then(|b| b.lane_id()).as_deref() == Some(lane_id);
        if on_target(&ws) {
            warn(&format!("Workspace is already on {lane_id} — stepping off to main so the re-import actually runs"));
            self.switch("main", Strategy::ForceOurs)?;
        }
        self.switch(
            lane_id,
            if theirs {
                Strategy::ForceTheirs
            } else {
                Strategy::ForceOurs
            },
        )?;
        let ws = self.ws()?;
        if !on_target(&ws) {
            let now = ws.bitmap()?.lane_id().unwrap_or_else(|| "main".into());
            anyhow::bail!(
                "switching to lane {lane_id} reported success but the workspace is on \"{now}\""
            );
        }
        Ok(())
    }

    fn switch(&self, lane: &str, strategy: Strategy) -> Result<()> {
        let ws = self.ws()?;
        crate::switch::switch(
            &ws,
            &self.remote,
            &crate::switch::SwitchOptions {
                lane: lane.into(),
                skip_fetch: false,
                fetch: lane != "main",
                strategy,
                workspace_only: false,
                pattern: None,
                alias: None,
                scopes: Some(vec![self.default_scope.to_string()]),
            },
        )?;
        Ok(())
    }

    /// The current lane's object in the local scope (a cold runner never fetched it).
    fn ensure_lane_object(&self, lane_id: &str) -> Result<()> {
        let ws = self.ws()?;
        let repo = crate::repo::Repository::open(&ws.scope_path)?;
        let id = crate::heads::LaneId::parse(lane_id)
            .ok_or_else(|| anyhow::anyhow!("{lane_id} is not a lane id"))?;
        if crate::heads::Lane::load(&repo, &id)?.is_none() {
            let fetched = crate::import::fetch_lane(&repo, &self.remote, &id, true, true)?;
            crate::import::register_lane(&repo, &id, &fetched.hash, &fetched.components)?;
        }
        Ok(())
    }

    /// `bit status` holds something a snap/export would push (legacy hasUnsyncedWorkChanges).
    fn has_unsynced_work(&self) -> Result<bool> {
        let ws = self.ws()?;
        super::import_current_objects(&ws, &self.remote)?;
        let st = crate::status::status(&ws)?;
        Ok(!st.staged.is_empty()
            || !st.pending_update_dependents.is_empty()
            || !st.during_merge.is_empty()
            || st.components.iter().any(|c| {
                c.is_new
                    || c.is_modified()
                    || c.pending_delete
                    || c.is_invalid()
                    || c.import_pending
            }))
    }

    /// Snap the workspace onto its lane and export.
    fn snap_and_export(&self, message: &str) -> Result<Exported> {
        if let Some(lane) = self.ws()?.bitmap()?.lane_id() {
            self.ensure_lane_object(&lane)?;
        }
        let ws = self.ws()?;
        super::import_current_objects(&ws, &self.remote)?;
        let snapped = crate::snap::snap(&ws, message, &[])?;
        let ws = self.ws()?;
        let staged = !crate::status::status(&ws)?.staged.is_empty();
        if snapped.snapped.is_empty() && !staged {
            return Ok(Exported::Noop);
        }
        crate::export::export(&ws, &self.remote, false)?;
        Ok(Exported::Exported)
    }

    fn commit_all_and_push(&self, branch: &str, message: &str) -> Result<bool> {
        let base = self.git.rev(&format!("origin/{branch}"));
        self.git.add_all()?;
        self.git.ok(&[
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            message,
        ])?;
        let push = self
            .git
            .run(&["push", "origin", &format!("HEAD:refs/heads/{branch}")])?;
        if push.ok {
            println!("Pushed {branch}");
            return Ok(false);
        }
        let _ = self.git.run(&[
            "fetch",
            "origin",
            &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
        ]);
        let now = self.git.rev(&format!("origin/{branch}"));
        if now.is_none() || now == base {
            anyhow::bail!(
                "git push origin HEAD:refs/heads/{branch} failed: {}",
                push.stderr.trim()
            );
        }
        let _ = self
            .git
            .run(&["reset", "--hard", &format!("origin/{branch}")]);
        warn(&format!(
            "Push to {branch} was rejected and the branch has since moved — a concurrent run got there first; re-planning on the next sync. The rejection: {}",
            push.stderr.trim()
        ));
        Ok(true)
    }

    fn record_lane_head(
        &self,
        target: &LaneTarget,
        lane_id: &str,
        branch: &str,
        adopted: bool,
    ) -> Result<Recorded> {
        let Some(comps) = self.remote_lane(target)? else {
            return Ok(Recorded::Unreadable);
        };
        let head = lane_head_fingerprint(&self.own(&comps));
        if self.commit_all_and_push(branch, &build_sync_commit_message(lane_id, &head, adopted))? {
            return Ok(Recorded::Raced);
        }
        Ok(Recorded::Ok { lane_head: head })
    }

    fn lane_moved(&self, target: &LaneTarget, before: Option<&LaneComps>) -> Result<bool> {
        let Some(before) = before else {
            return Ok(false);
        };
        let now = self.remote_lane(target)?;
        Ok(now.map(|c| lane_head_fingerprint(&self.own(&c)))
            != Some(lane_head_fingerprint(&self.own(before))))
    }

    fn import_lane(
        &self,
        target: &LaneTarget,
        lane_id: &str,
        branch: &str,
        branch_exists: bool,
        lane_head: &str,
    ) -> Result<String> {
        let lane_name = &target.1;
        println!("Importing lane {lane_id} onto branch {branch}");
        let start = if branch_exists {
            format!("origin/{branch}")
        } else {
            format!("origin/{}", self.default_branch)
        };
        self.git.checkout_pristine(branch, Some(&start))?;
        if let Err(e) = self.materialize_lane(lane_id, true) {
            return Ok(self.halt(
                lane_id,
                lane_name,
                branch,
                &format!("failed to switch to lane {lane_id}: {e:#}"),
                false,
            ));
        }
        if self.commit_all_and_push(
            branch,
            &build_sync_commit_message(lane_id, lane_head, false),
        )? {
            warn(&format!(
                "No configured git host provider — skipping PR creation for {branch}"
            ));
            return Ok(format!("{lane_name} -> raced (branch push lost the race to a concurrent run; next run re-plans)"));
        }
        warn(&format!(
            "No configured git host provider — skipping PR creation for {branch}"
        ));
        Ok(format!(
            "{lane_name} -> import-lane (pushed {branch} @ lane {})",
            short(lane_head)
        ))
    }

    fn last_non_sync_commit_message(&self, branch: &str) -> String {
        let log = self
            .git
            .run(&[
                "log",
                &format!("origin/{branch}"),
                "--max-count=200",
                "--format=%B%x1e",
            ])
            .map(|o| o.stdout)
            .unwrap_or_default();
        log.split('\x1e')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .find(|m| !m.contains(SYNC_COMMIT_MARKER))
            .and_then(|m| m.lines().next().map(String::from))
            .unwrap_or_else(|| {
                format!(
                    "chore: sync {branch} into the lane (from {})",
                    self.default_branch
                )
            })
    }

    fn export_branch(
        &self,
        target: &LaneTarget,
        lane_id: &str,
        branch: &str,
        before: Option<&LaneComps>,
    ) -> Result<String> {
        let lane_name = &target.1;
        println!("Exporting branch {branch} onto lane {lane_id}");
        self.git
            .checkout_pristine(branch, Some(&format!("origin/{branch}")))?;
        if let Err(e) = self.materialize_lane(lane_id, false) {
            return Ok(self.halt(lane_id, lane_name, branch, &format!("failed to check branch {branch} against lane {lane_id} before exporting: {e:#}"), false));
        }
        if self.lane_moved(target, before)? {
            return Ok(format!("{lane_name} -> noop (lane {lane_id} moved while this run was planning; the next run re-plans)"));
        }
        if !self.has_unsynced_work()? {
            println!("Branch {branch}'s tree holds nothing lane {lane_id} is missing");
            return Ok(format!("{lane_name} -> noop (converged)"));
        }
        let message = self.last_non_sync_commit_message(branch);
        match self.snap_and_export(&message) {
            Err(e) => return Ok(self.halt(lane_id, lane_name, branch, &format!("failed to snap and export branch {branch} onto lane {lane_id}: {e:#}"), false)),
            Ok(Exported::Noop) => return Ok(format!("{lane_name} -> noop (bit status reported unsynced changes but the snap found nothing to record)")),
            Ok(Exported::Exported) => {}
        }
        Ok(match self.record_lane_head(target, lane_id, branch, false)? {
            Recorded::Raced => format!("{lane_name} -> raced (lane updated; branch ledger commit lost the push race — next run re-plans)"),
            Recorded::Unreadable => self.halt(lane_id, lane_name, branch, &format!("lane {lane_id} could not be read back from the remote after export"), false),
            Recorded::Ok { lane_head } => format!("{lane_name} -> export-branch (lane {lane_id} @ {}, branch {branch} updated)", short(&lane_head)),
        })
    }

    fn adopt_branch(&self, target: &LaneTarget, lane_id: &str, branch: &str) -> Result<String> {
        let lane_name = &target.1;
        warn(&format!("Adopting branch {branch}: lane {lane_id} exists, but the branch's committed .bitmap has no state for it (first contact)"));
        self.git
            .checkout_pristine(branch, Some(&format!("origin/{branch}")))?;
        if let Err(e) = self.materialize_lane(lane_id, false) {
            return Ok(self.halt(
                lane_id,
                lane_name,
                branch,
                &format!(
                    "failed to check branch {branch} against lane {lane_id} for adoption: {e:#}"
                ),
                false,
            ));
        }
        if self.has_unsynced_work()? {
            return Ok(self.halt(
                lane_id,
                lane_name,
                branch,
                &format!("branch has commits but its .bitmap records no state for this lane; cannot tell which side is newer (adopting would change lane {lane_id}'s content, not just record a pointer)"),
                false,
            ));
        }
        Ok(match self.record_lane_head(target, lane_id, branch, true)? {
            Recorded::Raced => format!("{lane_name} -> raced (lane untouched; adoption ledger commit lost the push race — next run re-plans)"),
            Recorded::Unreadable => self.halt(lane_id, lane_name, branch, &format!("lane {lane_id} could not be read back from the remote after adopting branch {branch}"), false),
            Recorded::Ok { lane_head } => {
                format!("{lane_name} -> adopt-branch (branch {branch} had no lane state; adopted onto lane {lane_id} @ {})", short(&lane_head))
            }
        })
    }

    /// `checkout head` of the lane into the branch's tree; the conflicted components and their conflicted file count.
    fn merge_lane_into_tree(
        &self,
        lane_id: &str,
        strategy: Strategy,
    ) -> Result<(Vec<String>, usize)> {
        let ws = self.ws()?;
        let current = ws.bitmap()?.lane_id();
        if current.as_deref() != Some(lane_id) {
            anyhow::bail!(
                "the branch's .bitmap points at \"{}\" rather than {lane_id}, so the lane's snaps cannot be merged into the branch's working tree",
                current.unwrap_or_else(|| "main".into())
            );
        }
        self.ensure_lane_object(lane_id)?;
        let ws = self.ws()?;
        super::import_current_objects(&ws, &self.remote)?;
        let label = if strategy == Strategy::Manual {
            "--manual".to_string()
        } else {
            format!(
                "--auto-merge-resolve {}",
                if strategy == Strategy::Ours {
                    "ours"
                } else {
                    "theirs"
                }
            )
        };
        println!(
            "Merging lane {lane_id} into the branch's working tree (bit checkout head {label})"
        );
        let scopes = [self.default_scope.to_string()];
        let r = crate::checkout::checkout_in_scopes(
            &ws,
            &self.remote,
            &crate::checkout::Options {
                to: crate::checkout::To::Head,
                patterns: Vec::new(),
                all: false,
                strategy,
                workspace_only: false,
            },
            Some(&scopes),
        )?;
        let mut conflicts = Vec::new();
        let mut files = 0;
        for c in &r.checked {
            // under ours/theirs the listed conflicts were resolved by the strategy
            if strategy == Strategy::Manual && !c.conflicts.is_empty() {
                files += c.conflicts.len();
                conflicts.push(c.id.to_string());
            }
        }
        Ok((conflicts, files))
    }

    fn merge_diverged(
        &self,
        target: &LaneTarget,
        lane_id: &str,
        branch: &str,
        before: Option<&LaneComps>,
    ) -> Result<String> {
        let lane_name = &target.1;
        warn(&format!("Diverged: lane {lane_id} and branch {branch} both moved since the last sync — attempting to converge"));
        let halt = |reason: String| self.halt(lane_id, lane_name, branch, &reason, false);
        self.git
            .checkout_pristine(branch, Some(&format!("origin/{branch}")))?;
        if self.lane_moved(target, before)? {
            return Ok(format!("{lane_name} -> noop (lane {lane_id} moved while this run was planning; the next run re-plans)"));
        }
        let (conflicts, files) = match self.merge_lane_into_tree(lane_id, Strategy::Manual) {
            Ok(r) => r,
            Err(e) => {
                return Ok(halt(format!(
                    "failed to merge lane {lane_id} into branch {branch}: {e:#}"
                )))
            }
        };
        let mut policy = String::new();
        if !conflicts.is_empty() {
            self.git
                .checkout_pristine(branch, Some(&format!("origin/{branch}")))?;
            let on_conflict = self.cfg.on_conflict;
            if on_conflict == super::config::OnConflict::Halt {
                return Ok(halt(format!(
                    "merge conflicts in: {}",
                    cap(&conflicts, 20).join(", ")
                )));
            }
            let (strategy, name, label) = if on_conflict == super::config::OnConflict::GitWins {
                (Strategy::Ours, "ours", "git-wins")
            } else {
                (Strategy::Theirs, "theirs", "lane-wins")
            };
            warn(&format!("Merge conflicts in {} — resolving by policy sync.onConflict \"{label}\" (bit merge strategy: {name})", cap(&conflicts, 20).join(", ")));
            match self.merge_lane_into_tree(lane_id, strategy) {
                Err(e) => return Ok(halt(format!("failed to merge lane {lane_id} into branch {branch} under sync.onConflict \"{label}\": {e:#}"))),
                Ok((left, _)) if !left.is_empty() => {
                    self.git.checkout_pristine(branch, Some(&format!("origin/{branch}")))?;
                    return Ok(halt(format!("merge conflicts in {} survived the \"{label}\" auto-resolution", cap(&left, 20).join(", "))));
                }
                Ok(_) => {}
            }
            policy = format!("conflicts auto-resolved: {label} on {files} file(s); ");
            println!(
                "Resolved {files} conflicted file(s) by \"{label}\" — snapping the merged tree"
            );
        } else {
            println!(
                "Merged lane {lane_id} into {branch} with no conflicts — snapping the merged tree"
            );
        }
        let exported = match self.snap_and_export(&format!("merge remote lane {lane_id} into {branch} {SYNC_COMMIT_MARKER}")) {
            Ok(e) => e,
            Err(e) => return Ok(halt(format!("merged lane {lane_id} into branch {branch} cleanly, but snapping/exporting the merged result failed: {e:#}"))),
        };
        Ok(match self.record_lane_head(target, lane_id, branch, false)? {
            Recorded::Raced => format!("{lane_name} -> raced ({policy}lane updated; branch ledger commit lost the push race — next run re-plans)"),
            Recorded::Unreadable => halt(format!("lane {lane_id} could not be read back from the remote after the merge export")),
            Recorded::Ok { lane_head } => {
                let clause = match exported {
                    Exported::Exported => "then exported",
                    Exported::Noop => "the merge left nothing new to export",
                };
                format!("{lane_name} -> merge-diverged ({policy}merged lane into branch, {clause}; lane {lane_id} @ {}, branch {branch} updated)", short(&lane_head))
            }
        })
    }

    fn close_pr(
        &self,
        lane_id: &str,
        lane_name: &str,
        branch: &str,
        delete: bool,
        keep: Option<KeepReason>,
        expected_tip: Option<&str>,
    ) -> String {
        let pr_clause = "no open PR";
        let mut keep = keep;
        let mut delete_at: Option<String> = None;
        if delete {
            let _ = self.git.run(&[
                "fetch",
                "origin",
                &format!("+refs/heads/{branch}:refs/remotes/origin/{branch}"),
            ]);
            let current = self.git.rev(&format!("refs/remotes/origin/{branch}"));
            if current.is_some() && current.as_deref() == expected_tip {
                delete_at = current;
            } else {
                keep = Some(KeepReason::TipAdvancedDuringRun);
                warn(&format!(
                    "Not retiring branch {branch}: its tip is now {} rather than the {} its ownership evidence was read from — it advanced during this run",
                    current.as_deref().unwrap_or("unreadable"),
                    expected_tip.unwrap_or("unknown")
                ));
            }
        }
        warn(&format!(
            "No configured git host provider — skipping PR close for {branch}"
        ));
        let Some(at) = delete_at else {
            let k = keep.unwrap_or(KeepReason::UnmergedCommits);
            return match k {
                KeepReason::TipNotASyncCommit => {
                    warn(&format!("lane removed remotely, but {branch}'s tip is not a bit ci sync commit — a developer wrote the branch's current bit state, so it is not safe to assume the branch is only our mirror; keeping it"));
                    format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} kept: its tip was not written by bit ci sync)")
                }
                KeepReason::TipAdvancedDuringRun | KeepReason::AdoptedBranch => format!(
                    "{lane_name} -> close-pr ({pr_clause}, branch {branch} kept: {})",
                    kept_because(k)
                ),
                KeepReason::UnmergedCommits => {
                    warn(&format!("lane removed remotely but branch carries unmerged commits; keeping branch {branch}"));
                    format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} kept: it carries commits missing from the default branch)")
                }
            };
        };
        let _ = lane_id;
        if branch == self.default_branch || branch == self.cfg.main_sync_branch {
            return format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} kept: deleting it is never allowed)");
        }
        let push = self.git.run(&[
            "push",
            &format!("--force-with-lease=refs/heads/{branch}:{at}"),
            "origin",
            &format!(":refs/heads/{branch}"),
        ]);
        match push {
            Ok(o) if o.ok => {
                format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} deleted)")
            }
            Ok(o) if super::git::is_stale_lease_rejection(&o.stderr) => {
                warn(&format!("Not retiring branch {branch}: the remote refused the lease on {at} — it advanced between the re-read and the delete"));
                format!(
                    "{lane_name} -> close-pr ({pr_clause}, branch {branch} kept: {})",
                    kept_because(KeepReason::TipAdvancedDuringRun)
                )
            }
            Ok(o) => {
                warn(&format!(
                    "Could not delete remote branch {branch}: {}",
                    o.stderr.trim()
                ));
                format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} left in place)")
            }
            Err(e) => {
                warn(&format!("Could not delete remote branch {branch}: {e:#}"));
                format!("{lane_name} -> close-pr ({pr_clause}, branch {branch} left in place)")
            }
        }
    }
}

fn ownership_name(o: Ownership) -> &'static str {
    match o {
        Ownership::OwnLive => "own-live",
        Ownership::OwnMerged => "own-merged",
        Ownership::OwnSuperseded => "own-superseded",
        Ownership::InheritedOrNone => "inherited-or-none",
    }
}

pub(crate) fn cap(entries: &[String], max: usize) -> Vec<String> {
    if entries.len() <= max {
        return entries.to_vec();
    }
    let mut v = entries[..max].to_vec();
    v.push(format!("…and {} more", entries.len() - max));
    v
}

fn cross_scope_description(foreign: &[String], default_scope: &str) -> String {
    let mut scopes: Vec<&str> = foreign
        .iter()
        .map(|id| id.split('/').next().unwrap_or_default())
        .collect();
    scopes.sort();
    scopes.dedup();
    format!("every component is from scope(s) {} (this repo maps scope {default_scope}); foreign components: {}", scopes.join(", "), cap(foreign, 5).join(", "))
}
