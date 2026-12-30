//! `cocycles.scope`: where bitx runs (host) and the object store.

use bit_core::repo::Repository;
use harmony::{Capability, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What only the host knows. Always provided by the host ([`harmony::AppBuilder::provide`]), never built.
pub struct Host {
    /// the directory the command runs in (the workspace is found from here)
    pub cwd: PathBuf,
}

impl Capability for Host {
    const ID: &'static str = "cocycles.scope/host";
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Err(harmony::Error::internal("the host provides cocycles.scope/host"))
    }
}

/// Object stores, opened once per path. A store isn't tied to a workspace: a workspace's local scope, a bare
/// scope served over HTTP and the global caches are all stores. Store-level locks (shared across worktrees) go here.
pub struct Store {
    open: Mutex<HashMap<PathBuf, Arc<Repository>>>,
}

impl Store {
    /// The store at `path`, opened (and recovered from an interrupted write) on first use.
    pub fn open(&self, path: &Path) -> anyhow::Result<Arc<Repository>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(repo) = open.get(path) {
            return Ok(repo.clone());
        }
        let repo = Arc::new(Repository::open(path)?);
        open.insert(path.to_path_buf(), repo.clone());
        Ok(repo)
    }
}

impl Capability for Store {
    const ID: &'static str = "cocycles.scope/store";
    const ALIASES: &'static [&'static str] = &["teambit.scope/scope"];
    type Deps = ();
    type Config = serde_json::Value;
    fn new(_: (), _: serde_json::Value) -> Result<Self> {
        Ok(Store { open: Mutex::new(HashMap::new()) })
    }
}
