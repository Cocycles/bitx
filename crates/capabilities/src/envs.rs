//! `cocycles.envs`: which env each component is on, and moving components between envs. The env model itself is
//! in docs/env-api.md and `crates/envs/*`; this capability wraps bit-core's env commands.

use crate::units::Workspace;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The workspace components' envs.
pub struct Env {
    workspace: Arc<Workspace>,
}

#[derive(Serialize, JsonSchema)]
pub struct EnvUse {
    /// `id@version` (core and workspace envs without a version)
    pub env: String,
    pub components: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetInput {
    /// a workspace component
    pub component: String,
    /// only these services, comma-separated (default: all)
    #[serde(default)]
    pub services: Option<String>,
    /// the services' output colored as on a terminal
    #[serde(default)]
    pub color: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct EnvInfo {
    pub env: String,
    pub services: Vec<Service>,
}

#[derive(Serialize, JsonSchema)]
pub struct Service {
    pub id: String,
    /// what the service renders about itself for this component
    pub content: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetInput {
    /// the components (pattern)
    pub pattern: String,
    /// the env's id, with or without a version
    pub env: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnsetInput {
    pub pattern: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaceInput {
    /// the env the components are on now
    pub current: String,
    /// the env they move to
    pub new: String,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateInput {
    /// the env (`id` for its latest, `id@version`); absent: every env the components use
    pub env: Option<String>,
    /// the components (default: all)
    pub pattern: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct EnvChange {
    /// the env as written into the config
    pub env: String,
    pub changed: Vec<String>,
    /// matched, but already as asked
    pub unchanged: Vec<String>,
    /// the files written (.bitmap, package.json files, workspace.jsonc)
    pub written: Vec<String>,
}

impl From<bit_core::env_cmd::EnvReport> for EnvChange {
    fn from(r: bit_core::env_cmd::EnvReport) -> Self {
        EnvChange {
            env: r.env,
            changed: r.changed.iter().map(ToString::to_string).collect(),
            unchanged: r.unchanged.iter().map(ToString::to_string).collect(),
            written: r.written,
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct EnvUpdate {
    /// each env version moved to, with the components moved to it
    pub updated: Vec<EnvUse>,
    pub already_up_to_date: Vec<String>,
}

impl Env {
    fn ws(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    /// The envs in use, the most used first, each with its components.
    pub fn list(&self, _: (), _: &Progress) -> anyhow::Result<Vec<EnvUse>> {
        let rows = bit_core::env_cmd::list(self.ws())?;
        Ok(rows.into_iter().map(|(env, ids)| EnvUse { env, components: ids.iter().map(ToString::to_string).collect() }).collect())
    }

    /// A component's env and what each of its services says about it (runs Bit's runtime).
    pub fn get(&self, input: GetInput, _: &Progress) -> anyhow::Result<EnvInfo> {
        let info = bit_core::env_get::env_get(self.ws(), &input.component, input.services.as_deref(), input.color)?;
        Ok(EnvInfo { env: info.env, services: info.services.into_iter().map(|s| Service { id: s.id, content: s.content }).collect() })
    }

    pub fn set(&self, input: SetInput, p: &Progress) -> anyhow::Result<EnvChange> {
        p.step("setting env")?;
        Ok(bit_core::env_cmd::set(self.ws(), &self.workspace.remote(), &input.pattern, &input.env)?.into())
    }

    /// The env set in .bitmap removed: the workspace's variants decide it again.
    pub fn unset(&self, input: UnsetInput, p: &Progress) -> anyhow::Result<EnvChange> {
        p.step("unsetting env")?;
        Ok(bit_core::env_cmd::unset(self.ws(), &input.pattern)?.into())
    }

    /// Every component on `current` moved to `new`.
    pub fn replace(&self, input: ReplaceInput, p: &Progress) -> anyhow::Result<EnvChange> {
        p.step("replacing env")?;
        Ok(bit_core::env_cmd::replace(self.ws(), &self.workspace.remote(), &input.current, &input.new)?.into())
    }

    /// The components on an env moved to its given or latest version.
    pub fn update(&self, input: UpdateInput, p: &Progress) -> anyhow::Result<EnvUpdate> {
        p.step("updating envs")?;
        let r = bit_core::env_cmd::update(self.ws(), &self.workspace.remote(), input.env.as_deref(), input.pattern.as_deref())?;
        Ok(EnvUpdate {
            updated: r.updated.into_iter().map(|(env, components)| EnvUse { env, components }).collect(),
            already_up_to_date: r.already_up_to_date,
        })
    }
}

impl Capability for Env {
    const ID: &'static str = "cocycles.envs/env";
    const ALIASES: &'static [&'static str] = &["teambit.envs/envs"];
    type Deps = (Workspace,);
    type Config = serde_json::Value;
    fn new((workspace,): (Arc<Workspace>,), _: serde_json::Value) -> Result<Self> {
        Ok(Env { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("env.list", Self::list);
        api.read("env.get", Self::get);
        api.write("env.set", Self::set);
        api.write("env.unset", Self::unset);
        api.write("env.replace", Self::replace);
        api.write("env.update", Self::update);
    }
}
