//! `cocycles.units`: the workspace and lanes.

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

impl WriteGuard for WorkspaceWriteLock {
    fn acquire(&self, method: &str, progress: &Progress) -> Result<Box<dyn Any + Send>> {
        let Some(ws) = &self.0 else { return Ok(Box::new(())) };
        let path = ws.ws.scope_path.join("bitx-write.lock");
        let io = |e: std::io::Error| Error::internal(format!("locking {}: {e}", path.display()));
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(io)?;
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
        Ok(Box::new(file))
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
    const ALIASES: &'static [&'static str] = &["teambit.workspace/workspace"];
    type Deps = (Host, Store);
    type Config = serde_json::Value;
    fn new((host, store): (Arc<Host>, Arc<Store>), _: serde_json::Value) -> Result<Self> {
        let ws = bit_core::workspace::Workspace::find(&host.cwd).map_err(|e| {
            Error::not_found(format!("{e:#}")).hint("run `bitx init` to make this directory a workspace")
        })?;
        Ok(Workspace { ws, store })
    }
    fn api(api: &mut Api<Self>) {
        api.read("workspace.info", Self::info);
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
}

impl Capability for Lanes {
    const ID: &'static str = "cocycles.units/lanes";
    const ALIASES: &'static [&'static str] = &["teambit.lanes/lanes"];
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
    }
}
