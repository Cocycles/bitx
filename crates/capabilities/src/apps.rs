//! `cocycles.build/app-runtime`: the workspace's apps (components with an app file, read statically) and running
//! them locally.
//!
//! Only `apps.list` is exposed. Running an app blocks until the app exits (a dev server runs until stopped), which an
//! HTTP or MCP call can't wait for: `apps.run` comes with job handles (docs/harmony-2.md, D1). Until then the CLI
//! calls [`Apps::prepare`] and [`Apps::start`] directly.

use crate::units::Workspace;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

pub struct Apps {
    workspace: Arc<Workspace>,
}

#[derive(Serialize, JsonSchema)]
pub struct AppList {
    pub apps: Vec<AppInfo>,
    /// the app types looked for (file suffixes `*.<type>.*`)
    pub app_types: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct AppInfo {
    /// what `bitx run <name>` takes
    pub name: String,
    /// the name couldn't be read statically: it's the component's name
    pub inferred_name: bool,
    /// node, react, a package script's runner…
    pub app_type: String,
    /// the component, without a version
    pub component: String,
    /// its version: a tag, a snap hash, or empty when new
    pub version: String,
    pub env: Option<String>,
    /// the component's directory, relative to the workspace
    pub root_dir: String,
    /// the app file, relative to `root_dir`
    pub file: String,
    pub port: Option<u16>,
}

impl From<&bit_core::apps::App> for AppInfo {
    fn from(a: &bit_core::apps::App) -> Self {
        AppInfo {
            name: a.name.clone(),
            inferred_name: a.inferred_name,
            app_type: a.app_type.clone(),
            component: a.id.to_string(),
            version: a.version.clone(),
            env: a.env.clone(),
            root_dir: a.root_dir.clone(),
            file: a.file.clone(),
            port: a.port,
        }
    }
}

impl Apps {
    pub fn list(&self, _: (), _: &Progress) -> anyhow::Result<AppList> {
        let list = bit_core::apps::list(self.workspace.core())?;
        Ok(AppList { apps: list.apps.iter().map(AppInfo::from).collect(), app_types: list.app_types })
    }

    /// Resolves the app (by name or component id; the only one when `name` is None) and compiles the workspace's
    /// components unless `compile` is false. Writes compiled output: callers hold the write lock for it.
    pub fn prepare(&self, name: Option<&str>, compile: bool, p: &Progress) -> anyhow::Result<bit_core::run::Prepared> {
        p.step("preparing the app")?;
        bit_core::run::prepare(self.workspace.core(), name, compile)
    }

    /// Runs a prepared app in the foreground until it exits; its exit code. Never under the write lock: the app runs
    /// for as long as the user keeps it, and may run bitx itself.
    pub fn start(&self, app: &bit_core::apps::App, port: Option<u16>) -> anyhow::Result<i32> {
        bit_core::run::start(self.workspace.core(), app, port)
    }

    fn list_api(&self, input: (), p: &Progress) -> Result<AppList> {
        self.list(input, p).map_err(crate::scope::classify)
    }
}

impl Capability for Apps {
    const ID: &'static str = "cocycles.build/app-runtime";
    const ALIASES: &'static [&'static str] = &["teambit.harmony/application"];
    type Deps = (Workspace,);
    type Config = serde_json::Value;
    fn new((workspace,): (Arc<Workspace>,), _: serde_json::Value) -> Result<Self> {
        Ok(Apps { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("apps.list", Self::list_api);
    }
}
