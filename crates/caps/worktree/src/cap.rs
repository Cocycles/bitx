//! The capability: `cocycles.workspace/worktree`, exposing `workspace.worktree.{add,list,remove,prune}` (D1 in
//! `docs/harmony-2.md`). `add`, `remove` and `prune` write the parent workspace and take its write lock (the app's
//! write guards); `list` reads. Only in the app when `BITX_WORKTREES=1`.

use crate::apply::{self, ApplyInput, DiffInput, Report};
use crate::child::{self, AddInput, AddReport, ListEntry, PruneInput, RemoveInput, RemoveReport};
use bitx_cap_kernel::Host;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub struct Worktrees {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ListInput {}

#[derive(Serialize, JsonSchema)]
pub struct List {
    pub worktrees: Vec<ListEntry>,
}

impl Worktrees {
    pub fn add(&self, input: AddInput, _: &Progress) -> anyhow::Result<AddReport> {
        child::add(&self.host.cwd, &input)
    }
    pub fn list(&self, _: ListInput, _: &Progress) -> anyhow::Result<List> {
        Ok(List { worktrees: child::list(&self.host.cwd)? })
    }
    pub fn remove(&self, input: RemoveInput, _: &Progress) -> anyhow::Result<RemoveReport> {
        child::remove(&self.host.cwd, &input)
    }
    pub fn prune(&self, input: PruneInput, _: &Progress) -> anyhow::Result<RemoveReport> {
        child::prune(&self.host.cwd, &input)
    }
    /// What `apply` would change in the parent now (a read).
    pub fn diff(&self, input: DiffInput, _: &Progress) -> anyhow::Result<Report> {
        apply::diff(&self.host.cwd, &input)
    }
    /// The child's changes into the parent as unsnapped edits. A conflict is an `Ok` report with `ok: false` here
    /// (the CLI prints it and exits 1); the exposed method makes it a `conflict` error carrying the report.
    pub fn apply(&self, input: ApplyInput, _: &Progress) -> anyhow::Result<Report> {
        apply::apply(&self.host.cwd, &input)
    }
    fn apply_api(&self, input: ApplyInput, p: &Progress) -> anyhow::Result<Report> {
        let r = self.apply(input, p)?;
        if !r.ok {
            let msg = r.error.as_ref().and_then(|e| e["message"].as_str()).unwrap_or("conflicts").to_string();
            let mut details = serde_json::to_value(&r)?;
            details["reason"] = "apply-conflict".into();
            return Err(harmony::Error::conflict(msg).hint("resolve in the parent or the child, then apply again").details(details).into());
        }
        Ok(r)
    }
}

impl Capability for Worktrees {
    const ID: &'static str = "cocycles.workspace/worktree";
    type Deps = (Host,);
    type Config = ();
    fn new((host,): (Arc<Host>,), _: ()) -> Result<Self> {
        Ok(Worktrees { host })
    }
    fn api(api: &mut Api<Self>) {
        // (their errors carry their code and reason: harmony errors in the chain)
        api.write("workspace.worktree.add", Self::add);
        api.read("workspace.worktree.list", Self::list);
        api.write("workspace.worktree.remove", Self::remove);
        api.write("workspace.worktree.prune", Self::prune);
        api.read("workspace.worktree.diff", Self::diff);
        api.write("workspace.worktree.apply", Self::apply_api);
    }
}
