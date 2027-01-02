//! `cocycles.units`: the workspace, its units and their versions, and lanes.

mod components;

pub use components::*;

use crate::scope::{Host, Store};
use bit_core::heads::LaneId;
use bit_core::lanes::LaneInfo;
use harmony::{Api, Capability, Contributions, Error, Progress, Result, WriteGuard, WriteGuards};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How long a write waits for another write in the same workspace before failing with `conflict`.
const WRITE_WAIT: Duration = Duration::from_secs(300);

/// One writer per workspace (docs/harmony-2.md, D1): an exclusive file lock in the local scope, across threads and
/// processes (the UI server, an agent's parallel calls, another bitx). Worktrees are separate workspaces, so separate
/// locks. Outside a workspace there's nothing to protect.
struct WorkspaceWriteLock(Option<Arc<Workspace>>);

/// The lock file of the workspace whose write lock a parent bitx holds: set for the processes a lock holder starts
/// (a git hook, a build or lifecycle script, a test) - their own bitx writes in that workspace are part of the
/// parent's, and waiting on it would only time out.
const HELD_ENV: &str = "BITX_WRITE_LOCK_HELD";

/// [`HELD_ENV`] as this process got it from its parent - read before this process sets it for its own children.
static INHERITED: std::sync::LazyLock<Option<std::ffi::OsString>> = std::sync::LazyLock::new(|| std::env::var_os(HELD_ENV));

/// A process serving many callers at once (`bitx start`'s `/api/v1`): one call holding the lock doesn't make another
/// call's child processes part of it, so the lock isn't passed down there.
static SHARED_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Mark this process as serving many callers at once (see [`SHARED_PROCESS`]).
pub fn serving_many_callers() {
    SHARED_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The held lock: its file, and - when it passed the lock down to child processes - that undone on release.
struct HeldWriteLock {
    _file: std::fs::File,
    passed_down: bool,
}

impl Drop for HeldWriteLock {
    fn drop(&mut self) {
        if self.passed_down {
            std::env::remove_var(HELD_ENV);
        }
    }
}

impl WriteGuard for WorkspaceWriteLock {
    fn acquire(&self, method: &str, progress: &Progress) -> Result<Box<dyn Any + Send>> {
        let Some(ws) = &self.0 else { return Ok(Box::new(())) };
        // a child worktree never moves heads: the writes that would are refused before any work
        // (bitx_cap_worktree::guard; the commit guard is the last layer)
        use bitx_cap_worktree::guard;
        if guard::refused_method(method) {
            if let Some(r) = guard::refusal(&ws.ws.root, Some(method.to_string())) {
                return Err(Error::precondition_failed(r.to_string())
                    .hint(format!("run it in the parent {}", r.parent.display()))
                    .details(serde_json::json!({ "reason": guard::CHILD_WORKTREE, "parent": r.parent })));
            }
        }
        let path = ws.ws.scope_path.join("bitx-write.lock");
        let io = |e: std::io::Error| Error::internal(format!("locking {}: {e}", path.display()));
        // a local scope that isn't there (yet) or can't be written (read-only, shared): nothing to take, and the
        // command reports what it always did - the lock never adds a failure of its own
        let Ok(file) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path) else { return Ok(Box::new(())) };
        let held = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        // started by the bitx holding this workspace's lock: part of its write
        if INHERITED.as_deref() == Some(held.as_os_str()) {
            return Ok(Box::new(()));
        }
        let what = "the workspace's write lock";
        let got = bit_core::diag::lock::flock(&file, &path, what, Some(WRITE_WAIT), || {
            // (on stderr, as bitx's other locks say it: a command that waits silently looks hung)
            eprintln!("{}: waiting for another write in this workspace ({method})…", bit_core::program::BIT);
            let _ = progress.step("waiting for another write in this workspace");
        })
        .map_err(io)?;
        if !got {
            return Err(Error::conflict(format!("{method}: another write has held this workspace for over {} s", WRITE_WAIT.as_secs()))
                .hint("retry when it finishes"));
        }
        // a new write: what this process read for earlier ones (a server's earlier calls) is no base for this one's
        // merges (bit_core::scope_write::begin)
        bit_core::scope_write::begin(&ws.ws.scope_path, &ws.ws.root.join(bit_core::workspace::BITMAP));
        let passed_down = !SHARED_PROCESS.load(std::sync::atomic::Ordering::Relaxed);
        if passed_down {
            std::env::set_var(HELD_ENV, &held);
        }
        Ok(Box::new(HeldWriteLock { _file: file, passed_down }))
    }
}

/// The workspace around the host's directory: `.bitmap`, `workspace.jsonc` and its local scope.
pub struct Workspace {
    ws: bit_core::workspace::Workspace,
    store: Arc<Store>,
}

impl Workspace {
    /// bit-core's workspace, for capabilities that wrap bit-core functions.
    pub fn core(&self) -> &bit_core::workspace::Workspace {
        &self.ws
    }

    /// The remotes (import, export, fetch) as they apply in this workspace, whatever directory the process runs in.
    pub fn remote(&self) -> bit_core::remote::Remote {
        self.ws.remote()
    }

    /// The workspace's local scope.
    pub fn local_store(&self) -> anyhow::Result<Arc<bit_core::repo::Repository>> {
        self.store.open(&self.ws.scope_path)
    }

    pub fn info(&self, _: (), _: &Progress) -> anyhow::Result<WorkspaceInfo> {
        let ws = &self.ws;
        let lane = ws.bitmap()?.lane_id();
        let work_scope = ws.work_scope()?;
        Ok(WorkspaceInfo {
            root: ws.root.clone(),
            scope_path: ws.scope_path.clone(),
            default_scope: work_scope.as_ref().map(|s| s.scope().to_string()),
            default_scope_note: work_scope.as_ref().and_then(|s| s.note()),
            lane,
            manifest_mode: ws.is_manifest_mode(),
        })
    }

    /// Each component's state: new, modified, staged, outdated, and its issues.
    pub fn status(&self, _: StatusInput, _: &Progress) -> anyhow::Result<Status> {
        let r = bit_core::status::status(&self.ws)?;
        Ok(Status {
            lane: r.lane.as_ref().map(|l| l.to_string()),
            components: r
                .components
                .iter()
                .map(|c| UnitStatus {
                    id: c.id.to_string(),
                    version: c.version.clone(),
                    new: c.is_new,
                    modified: c.is_modified(),
                    pending_delete: c.pending_delete,
                    outdated_to: c.outdated_to.clone(),
                    issues: c.issue_list().into_iter().map(|(t, details)| Issue { kind: t.to_string(), details }).collect(),
                })
                .collect(),
            staged: r.staged.iter().map(|s| Staged { id: s.id.to_string(), versions: s.versions.clone() }).collect(),
            during_merge: r.during_merge.iter().map(|i| i.to_string()).collect(),
            report: r,
        })
    }

    /// The new units and those whose files changed, from their files alone: no dependency, config or API check
    /// (`bitx status --quick`, legacy's mini-status). Much faster than `status`.
    pub fn quick_status(&self, _: StatusInput, _: &Progress) -> anyhow::Result<QuickStatus> {
        let (modified, new) = bit_core::status::quick_status(&self.ws)?;
        let ids = |l: &[bit_core::models::ComponentId]| l.iter().map(|i| i.to_string()).collect();
        Ok(QuickStatus { modified: ids(&modified), new_components: ids(&new) })
    }
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StatusInput {}

/// `bitx status --quick --json`: legacy's `{ modified, newComponents }`.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuickStatus {
    /// units whose files changed (files only)
    pub modified: Vec<String>,
    /// units never snapped
    pub new_components: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Status {
    /// the checked-out lane, `scope/name`; absent on main
    pub lane: Option<String>,
    /// one per workspace component
    pub components: Vec<UnitStatus>,
    /// local versions not exported yet
    pub staged: Vec<Staged>,
    /// components in the middle of a merge (unresolved)
    pub during_merge: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::status::StatusReport,
}

#[derive(Serialize, JsonSchema)]
pub struct UnitStatus {
    pub id: String,
    /// the version the workspace is on (empty for new)
    pub version: String,
    pub new: bool,
    pub modified: bool,
    /// deleted, recorded by the next snap or tag
    pub pending_delete: bool,
    /// a newer head the workspace isn't on
    pub outdated_to: Option<String>,
    /// blocking issues: snap and tag refuse until they're fixed
    pub issues: Vec<Issue>,
}

#[derive(Serialize, JsonSchema)]
pub struct Issue {
    pub kind: String,
    pub details: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Staged {
    pub id: String,
    /// oldest first
    pub versions: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct WorkspaceInfo {
    pub root: PathBuf,
    /// the local scope's directory
    pub scope_path: PathBuf,
    /// the scope commands work in: workspace.jsonc's defaultScope, else the one scope of every component
    pub default_scope: Option<String>,
    /// why the default scope isn't workspace.jsonc's, when it isn't
    pub default_scope_note: Option<String>,
    /// `scope/name` when on a lane; absent on main
    pub lane: Option<String>,
    /// components come from package manifests (no .bitmap)
    pub manifest_mode: bool,
}

impl Capability for Workspace {
    const ID: &'static str = "cocycles.units/workspace";
    const ALIASES: &'static [&'static str] = &["teambit.workspace/workspace", "teambit.component/status"];
    type Deps = (Host, Store);
    type Config = serde_json::Value;
    fn new((host, store): (Arc<Host>, Arc<Store>), _: serde_json::Value) -> Result<Self> {
        let ws = bit_core::workspace::Workspace::find(&host.cwd).map_err(|e| {
            Error::not_found(format!("{e:#}")).hint("run `bitx init` to make this directory a workspace")
        })?;
        // (served for the host's directory: bit-core resolves remotes and relative paths there, not in the process's
        // current directory)
        let ws = ws.for_caller_in(&host.cwd);
        Ok(Workspace { ws, store })
    }
    fn api(api: &mut Api<Self>) {
        api.read("workspace.info", Self::info);
        api.read("workspace.status", Self::status);
        api.read("workspace.status-quick", Self::quick_status);
    }
    fn contribute(c: &mut Contributions) {
        c.add::<WriteGuards>(|app| Ok(Arc::new(WorkspaceWriteLock(app.get::<Workspace>().ok()))));
    }
}

/// Lanes: isolated lines of change across components, in the local scope and on remotes.
pub struct Lanes {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ListInput {
    /// also compute whether each lane is merged into main (slower)
    pub merged: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct LaneList {
    /// main first
    pub lanes: Vec<Lane>,
    /// the checked-out lane, `scope/name`; absent on main
    pub current: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ShowInput {
    /// `name`, `scope/name`, a local alias, or `main`; absent: the current lane
    pub name: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    /// lowercase letters, digits and `- _ $ !`
    pub name: String,
    /// the scope the lane exports to (default: the workspace's default scope)
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Created {
    /// `scope/name`
    pub id: String,
    pub hash: String,
    pub forked_from: Option<String>,
    pub components: usize,
    /// components whose unexported snaps on main moved to the new lane
    pub moved_from_main: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveInput {
    pub names: Vec<String>,
    /// remove even when the lane has changes main doesn't have
    #[serde(default)]
    pub force: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Removed {
    pub lane: String,
    /// it was exported: the remote lane stays
    pub exported: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Lane {
    /// `main`, or `scope/name`
    pub name: String,
    /// the local name, when it differs from the remote one
    pub alias: Option<String>,
    pub hash: String,
    /// exported to its scope (false: created locally)
    pub exported: bool,
    pub forked_from: Option<String>,
    pub components: Vec<LaneComponent>,
    /// whether every component's lane head is in main's history (only when asked for)
    pub merged: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub struct LaneComponent {
    pub id: String,
    pub head: String,
}

impl From<LaneInfo> for Lane {
    fn from(l: LaneInfo) -> Self {
        Lane {
            name: l.name(),
            alias: l.alias,
            hash: l.hash,
            exported: l.exported,
            forked_from: l.forked_from.map(|f| f.to_string()),
            components: l.components.into_iter().map(|(id, head)| LaneComponent { id: id.to_string(), head }).collect(),
            merged: l.merged,
        }
    }
}

// The methods return anyhow::Result so a CLI command calling them gets bit-core's errors exactly as before (same
// text, same chain); the exposed API turns them into typed errors (`harmony::Error: From<anyhow::Error>`).
impl Lanes {
    pub fn list(&self, input: ListInput, _: &Progress) -> anyhow::Result<LaneList> {
        let (lanes, current) = bit_core::lanes::list(self.workspace.core(), input.merged)?;
        Ok(LaneList { lanes: lanes.into_iter().map(Lane::from).collect(), current: current.map(|c| c.to_string()) })
    }

    pub fn show(&self, input: ShowInput, _: &Progress) -> anyhow::Result<Lane> {
        match bit_core::lanes::get(self.workspace.core(), input.name.as_deref()) {
            Ok(lane) => Ok(Lane::from(lane)),
            // bit-core reports a lane that isn't there as a plain error: typed here, its message unchanged
            Err(e) if self.is_missing(input.name.as_deref()) => {
                Err(Error::not_found(format!("{e:#}")).hint("lanes.list shows the local lanes").into())
            }
            Err(e) => Err(e),
        }
    }

    /// `name` doesn't resolve to a lane in the local scope.
    fn is_missing(&self, name: Option<&str>) -> bool {
        let (Some(name), Ok(repo)) = (name, self.workspace.local_store()) else { return false };
        match bit_core::lanes::resolve(&repo, name) {
            Err(_) => true,
            Ok(Some(id)) => matches!(bit_core::heads::Lane::load(&repo, &id), Ok(None)),
            Ok(None) => false,
        }
    }

    pub fn create(&self, input: CreateInput, p: &Progress) -> anyhow::Result<Created> {
        p.step("creating lane")?;
        let c = bit_core::lane::create(self.workspace.core(), &input.name, input.scope.as_deref())?;
        Ok(Created {
            id: c.id.to_string(),
            hash: c.hash,
            forked_from: c.forked_from.map(|f: LaneId| f.to_string()),
            components: c.components,
            moved_from_main: c.moved_from_main.iter().map(|id| id.to_string()).collect(),
        })
    }

    pub fn remove(&self, input: RemoveInput, p: &Progress) -> anyhow::Result<Vec<Removed>> {
        if input.names.is_empty() {
            return Err(Error::invalid_input("names is empty").into());
        }
        p.step("removing lanes")?;
        let report = bit_core::lanes::remove(self.workspace.core(), &input.names, input.force)?;
        Ok(report.removed.into_iter().map(|(id, exported)| Removed { lane: id.to_string(), exported }).collect())
    }

    pub fn rename(&self, input: RenameLaneInput, p: &Progress) -> anyhow::Result<RenamedLane> {
        p.step("renaming lane")?;
        let old = bit_core::lane::rename(self.workspace.core(), &input.new_name, input.lane.as_deref())?;
        Ok(RenamedLane { old, new: input.new_name })
    }

    /// A local name for a lane (never exported). Internal: CLI-only per docs/harmony-2.md.
    pub fn alias(&self, input: AliasInput, p: &Progress) -> anyhow::Result<String> {
        p.step("aliasing lane")?;
        Ok(bit_core::lane::alias(self.workspace.core(), &input.lane, &input.alias)?.to_string())
    }

    pub fn switch(&self, input: SwitchInput, p: &Progress) -> anyhow::Result<Switched> {
        p.step("switching")?;
        let opts = bit_core::switch::SwitchOptions {
            lane: input.lane,
            skip_fetch: input.skip_fetch,
            fetch: input.fetch,
            strategy: CheckoutStrategy::core(input.strategy),
            workspace_only: input.workspace_only,
            pattern: input.pattern,
            alias: input.alias,
            scopes: input.scopes,
        };
        let r = bit_core::switch::switch(self.workspace.core(), &self.workspace.remote(), &opts)?;
        Ok(Switched {
            lane: r.lane.as_ref().map(|l| l.to_string()),
            fetched: r.fetched,
            unavailable: r.unavailable.iter().map(|i| i.to_string()).collect(),
            checkout: r.checkout.clone().into(),
            report: r,
        })
    }

    pub fn merge(&self, input: LaneMergeInput, p: &Progress) -> anyhow::Result<LaneMerged> {
        p.step("merging lane")?;
        let opts = bit_core::lane_merge::LaneMergeOptions {
            lane: input.lane,
            pattern: input.pattern,
            workspace_only: input.workspace_only,
            strategy: input.strategy.map(MergeStrategy::core),
            no_snap: input.no_snap,
            no_auto_snap: input.no_auto_snap,
            message: input.message,
            skip_fetch: input.skip_fetch,
            squash: input.squash,
            ignore_config_changes: input.ignore_config_changes,
            defer_snap: input.defer_snap,
            detach_head: input.detach_head,
            resolve_unrelated: input.resolve_unrelated.map(MergeStrategy::core),
            include_deps: input.include_deps,
            exclude_non_lane_comps: input.exclude_non_lane_comps,
        };
        let r = bit_core::lane_merge::merge_lane(self.workspace.core(), &self.workspace.remote(), &opts)?;
        Ok(LaneMerged {
            from: r.other.clone(),
            into: r.current.clone(),
            components: components::merged_units(&r.components),
            added: r.added.iter().map(|i| i.to_string()).collect(),
            removed: r.removed.iter().map(|i| i.to_string()).collect(),
            snapped: components::snaps(&r.snapped),
            snap_skipped: r.snap_skipped.clone(),
            report: r,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameLaneInput {
    pub new_name: String,
    /// the lane to rename (default: the current one)
    #[serde(default)]
    pub lane: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct RenamedLane {
    pub old: String,
    pub new: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AliasInput {
    pub lane: String,
    pub alias: String,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SwitchInput {
    /// `main`, a lane id (`scope/name`) or a local lane's name
    pub lane: String,
    /// use only what the local scope has, fetching nothing
    pub skip_fetch: bool,
    /// fetch the target's heads before switching
    pub fetch: bool,
    /// how conflicts with local changes resolve (absent: a conflict stops the switch)
    pub strategy: Option<CheckoutStrategy>,
    /// only the components already in the workspace
    pub workspace_only: bool,
    /// only the lane's components matching this pattern
    pub pattern: Option<String>,
    /// a local name for the lane, when switching to a remote one
    pub alias: Option<String>,
    /// only the lane's components of these scopes
    pub scopes: Option<Vec<String>>,
}

impl From<&bit_core::switch::SwitchOptions> for SwitchInput {
    fn from(o: &bit_core::switch::SwitchOptions) -> Self {
        SwitchInput {
            lane: o.lane.clone(),
            skip_fetch: o.skip_fetch,
            fetch: o.fetch,
            strategy: CheckoutStrategy::of(o.strategy),
            workspace_only: o.workspace_only,
            pattern: o.pattern.clone(),
            alias: o.alias.clone(),
            scopes: o.scopes.clone(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct Switched {
    /// the lane switched to; absent: main
    pub lane: Option<String>,
    /// the target's heads were fetched first
    pub fetched: bool,
    /// components the target doesn't have (their files stay)
    pub unavailable: Vec<String>,
    pub checkout: CheckedOut,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::switch::SwitchReport,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LaneMergeInput {
    /// the lane to merge into the current one (`main` for main)
    pub lane: String,
    pub pattern: Option<String>,
    /// only the components already in the workspace
    pub workspace_only: bool,
    pub strategy: Option<MergeStrategy>,
    pub no_snap: bool,
    /// don't snap dependents along
    pub no_auto_snap: bool,
    pub message: Option<String>,
    pub skip_fetch: bool,
    /// squash the other lane's snaps (absent: the default for the direction)
    pub squash: Option<bool>,
    pub ignore_config_changes: bool,
    pub detach_head: bool,
    /// two histories without a snap in common: resolve as ours or theirs
    pub resolve_unrelated: Option<MergeStrategy>,
    pub include_deps: bool,
    pub exclude_non_lane_comps: bool,
    /// leave the snap to the caller (`pending_snap` in bit-core's report): the CLI installs first (in-process only)
    #[serde(skip)]
    pub defer_snap: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct LaneMerged {
    pub from: String,
    pub into: String,
    pub components: Vec<MergedUnit>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// snaps made: `id@hash`
    pub snapped: Vec<String>,
    pub snap_skipped: Option<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::lane_merge::LaneMergeReport,
}

impl Capability for Lanes {
    const ID: &'static str = "cocycles.units/lanes";
    const ALIASES: &'static [&'static str] = &["teambit.lanes/lanes", "teambit.lanes/merge-lanes"];
    type Deps = (Workspace,);
    type Config = serde_json::Value;
    fn new((workspace,): (Arc<Workspace>,), _: serde_json::Value) -> Result<Self> {
        Ok(Lanes { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("lanes.list", Self::list);
        api.read("lanes.show", Self::show);
        api.write("lanes.create", Self::create);
        api.sensitive_write("lanes.remove", Self::remove);
        api.write("lanes.rename", Self::rename);
        api.write("lanes.switch", Self::switch);
        api.write("lanes.merge", Self::merge);
    }
}
