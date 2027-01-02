//! The capability: `cocycles.workspace/worktree`, exposing `workspace.worktree.{add,list,remove,prune}` (D1 in
//! `docs/harmony-2.md`). `add`, `remove` and `prune` write the parent workspace and take its write lock (the app's
//! write guards); `list` reads. Only in the app when `BITX_WORKTREES=1`.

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
    }
}
