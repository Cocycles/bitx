//! The workspace's configured aspects' main runtimes (legacy: Harmony loads every aspect configured at
//! workspace.jsonc's root when it loads the workspace - `bit use` adds them there). bitx runs them in the env host
//! (env_host.js `load-aspects`): each provider with its config and slots, its configured dependencies provided
//! first, Bit's own aspects standing in - so what the providers print shows, as in legacy, and the CLI commands they
//! register run. Only aspects that are workspace components or installed packages with a built main runtime load;
//! a workspace configuring none never starts the host.

use anyhow::Result;
use serde_json::{json, Value};

use crate::env_host::EnvHost;
use crate::models::ComponentId;
use crate::workspace::Workspace;

/// A command a configured aspect registered on the CLI.
pub struct AspectCommand {
    pub aspect: String,
    pub name: String,
    /// its `name` as declared (`my-cmd <arg> [opt]`)
    pub usage: String,
    pub description: String,
}

/// What loading the configured aspects did: what they printed, in order, and the commands they registered.
pub struct Loaded {
    pub logs: Vec<String>,
    pub commands: Vec<AspectCommand>,
}

/// What a command an aspect registered printed and returned, and its exit code.
pub struct CommandRun {
    pub logs: Vec<String>,
    pub output: String,
    pub code: i32,
}

/// The aspects configured at workspace.jsonc's root that bitx can load: not Bit's own, resolved to their package
/// (a workspace component's link, or the installed version) with a built main runtime. `{id, dir, config}` each,
/// in workspace.jsonc's order.
fn configured(ws: &Workspace) -> Result<Vec<Value>> {
    let Some(config) = ws.config()? else {
        return Ok(Vec::new());
    };
    let Some(root) = config.as_object() else {
        return Ok(Vec::new());
    };
    let nm = ws.root.join("node_modules");
    let mut out = Vec::new();
    for (key, value) in root {
        // ids only (`scope/name[@version]`), Bit's own aspects ship inside Bit
        if key.starts_with('$')
            || !key.contains('/')
            || crate::fs_version::is_core_aspect_id(key)
            || key.starts_with("teambit.")
        {
            continue;
        }
        let (id, version) = ComponentId::parse_scoped(key);
        let pkg = crate::deps::detect::component_package_name(&id);
        let dir =
            crate::compile::find_package_version(&nm, &pkg, version.as_deref().unwrap_or_default())
                .or_else(|| crate::compile::find_package_version(&nm, &pkg, ""));
        let Some(dir) = dir else { continue };
        let has_runtime = std::fs::read_dir(dir.join("dist"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .ends_with(".main.runtime.js")
            });
        if has_runtime {
            out.push(json!({ "id": key, "dir": dir, "config": if value.is_object() { value.clone() } else { json!({}) } }));
        }
    }
    Ok(out)
}

/// Loads the configured aspects (None: the workspace configures none bitx can load).
pub fn load(ws: &Workspace, host: &EnvHost) -> Result<Option<Loaded>> {
    let aspects = configured(ws)?;
    if aspects.is_empty() {
        return Ok(None);
    }
    let r = host.call(json!({ "type": "load-aspects", "aspects": aspects }))?;
    let strings = |v: &Value| {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from))
            .collect::<Vec<_>>()
    };
    let commands = r["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| AspectCommand {
            aspect: c["aspect"].as_str().unwrap_or_default().to_string(),
            name: c["name"].as_str().unwrap_or_default().to_string(),
            usage: c["usage"].as_str().unwrap_or_default().to_string(),
            description: c["description"].as_str().unwrap_or_default().to_string(),
        })
        .filter(|c| !c.name.is_empty())
        .collect();
    Ok(Some(Loaded {
        logs: strings(&r["logs"]),
        commands,
    }))
}

/// Runs `name`, when a configured aspect registered it, with `args` (positional arguments and flags as typed):
/// None when none did. The aspects load first (what they print is in `logs`).
pub fn run_command(ws: &Workspace, name: &str, args: &[String]) -> Result<Option<CommandRun>> {
    let host = EnvHost::new();
    let Some(loaded) = load(ws, &host)? else {
        return Ok(None);
    };
    if !loaded.commands.iter().any(|c| c.name == name) {
        return Ok(None);
    }
    let r = host.call(json!({ "type": "aspect-command", "name": name, "args": args }))?;
    let mut logs = loaded.logs;
    logs.extend(
        r["logs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from)),
    );
    Ok(Some(CommandRun {
        logs,
        output: r["output"].as_str().unwrap_or_default().to_string(),
        code: r["code"].as_i64().unwrap_or(0) as i32,
    }))
}
