//! `bit script` (legacy scopes/workspace/scripts): scripts an env defines (`scripts()` returning
//! `Scripts.from({ name: 'shell command' | async (context) => {} })`), for the envs `teambit.workspace/scripts`
//! allows (`{ "envs": ["scope/env", "scope/env@1.0.0"] }`). The env's code runs in the env host; a shell command runs
//! here, from the workspace root.

use crate::program::BIT;
use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::env_host::EnvHost;
use crate::models::ComponentId;
use crate::workspace::Workspace;

const ASPECT: &str = "teambit.workspace/scripts";

/// One script: its shell command, or `None` for a function.
#[derive(Debug, Clone)]
pub struct Script {
    pub name: String,
    pub command: Option<String>,
}

/// An allowed env with the workspace components that use it, and its loaded main file.
pub struct EnvGroup {
    /// `scope/name[@version]`, as legacy's env id
    pub env_id: String,
    pub components: Vec<(ComponentId, String)>,
    main: Option<std::path::PathBuf>,
}

pub enum Groups {
    /// `teambit.workspace/scripts` allows no env
    NoConfig,
    NoComponents,
    Envs(Vec<EnvGroup>),
}

/// legacy isEnvAllowed: an exact match, or an allowed id without a version matching any version of it.
fn env_allowed(env_id: &str, allowed: &[String]) -> bool {
    allowed
        .iter()
        .any(|a| env_id == a || (!a.contains('@') && env_id.starts_with(&format!("{a}@"))))
}

/// The workspace components grouped by env (first appearance first), only the allowed envs.
pub fn groups(ws: &Workspace) -> Result<Groups> {
    let config = ws.config()?.unwrap_or(Value::Null);
    let allowed: Vec<String> = config[ASPECT]["envs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(String::from))
        .collect();
    if allowed.is_empty() {
        return Ok(Groups::NoConfig);
    }
    let comps = crate::compile::component_envs(ws)?;
    if comps.is_empty() {
        return Ok(Groups::NoComponents);
    }
    let mut out: Vec<EnvGroup> = Vec::new();
    for (id, root_dir, env) in comps {
        let Some((env, ver)) = env else { continue };
        let env_id = if ver.is_empty() {
            env.clone()
        } else {
            format!("{env}@{ver}")
        };
        if !env_allowed(&env_id, &allowed) {
            continue;
        }
        match out.iter_mut().find(|g| g.env_id == env_id) {
            Some(g) => g.components.push((id, root_dir)),
            None => out.push(EnvGroup {
                main: env_main(ws, &env, &ver),
                env_id,
                components: vec![(id, root_dir)],
            }),
        }
    }
    Ok(Groups::Envs(out))
}

/// An env's built main file in the workspace's node_modules; none for a core env (it ships inside Bit).
fn env_main(ws: &Workspace, env: &str, ver: &str) -> Option<std::path::PathBuf> {
    if crate::env_policy::is_core_env(env) {
        return None;
    }
    let nm = ws.root.join("node_modules");
    let pkg = crate::deps::detect::component_package_name(&ComponentId::parse_scoped(env).0);
    crate::compile::find_package_version(&nm, &pkg, ver)
        .or_else(|| crate::compile::find_package_version(&nm, &pkg, ""))
        .as_deref()
        .and_then(crate::compile::env_main_file)
}

/// An env's scripts; `None` when it defines none (or isn't built, so there is nothing to load).
pub fn env_scripts(host: &EnvHost, g: &EnvGroup) -> Result<Option<Vec<Script>>> {
    let Some(main) = &g.main else { return Ok(None) };
    let r = host.call(json!({ "type": "scripts", "envId": g.env_id, "envMain": main }))?;
    Ok(r["scripts"].as_array().map(|list| {
        list.iter()
            .map(|s| Script {
                name: s["name"].as_str().unwrap_or_default().to_string(),
                command: s["command"].as_str().map(String::from),
            })
            .collect()
    }))
}

/// A shell command's output (legacy execSync from the workspace root): stdout, or the error's stderr.
pub fn run_shell(ws: &Workspace, command: &str) -> std::result::Result<String, String> {
    let mut cmd = crate::platform::shell(command);
    match crate::diag::proc::output(cmd.current_dir(&ws.root)) {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).into_owned();
            Err(if err.is_empty() {
                format!("Command failed: {command}")
            } else {
                err
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// A function script, run in the env host with the env's components: what it logged, and its failure if it threw.
pub fn run_function(
    ws: &Workspace,
    host: &EnvHost,
    g: &EnvGroup,
    name: &str,
) -> Result<(Vec<String>, Option<String>)> {
    let Some(main) = &g.main else {
        bail!("{} isn't built (run {BIT} compile)", g.env_id)
    };
    let components: Vec<Value> = g.components.iter().map(|(id, dir)| json!({ "id": id.to_string(), "name": id.name, "scope": id.scope, "rootDir": ws.root.join(dir) })).collect();
    let r = host.call(json!({ "type": "script-run", "envId": g.env_id, "envMain": main, "name": name, "rootDir": ws.root, "components": components }))?;
    let logs = r["logs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(String::from))
        .collect();
    Ok((logs, r["failure"].as_str().map(String::from)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_env_is_allowed_by_its_exact_id_or_without_a_version() {
        let allowed = vec!["s/env".to_string(), "s/other@1.0.0".to_string()];
        assert!(env_allowed("s/env", &allowed));
        assert!(env_allowed("s/env@0.0.3", &allowed));
        assert!(env_allowed("s/other@1.0.0", &allowed));
        assert!(!env_allowed("s/other@1.0.1", &allowed));
        assert!(!env_allowed("s/other", &allowed));
        assert!(!env_allowed("s/env-two@1.0.0", &allowed));
    }
}
