//! `bit env get <component>` (legacy scopes/envs/envs/envs.cmd.ts GetEnvCmd): what each of the component's env's
//! services says about it. The services are Bit's own aspects, each rendering itself from the env (the compiler's
//! id and config, the tester's, linter's, formatter's, preview's dev server, pkg's package.json props, the
//! dependency policy, generator templates, apps, scripts, …): bitx asks them in the installed Bit runtime
//! (env_get.js) and prints the answer.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use crate::workspace::Workspace;

const SCRIPT: &str = concat!(include_str!("runtime_harness.js"), include_str!("deps_cache_guard.js"), include_str!("env_get.js"));

/// One service's section: its aspect id and what it rendered (possibly empty).
pub struct ServiceInfo {
    pub id: String,
    pub content: String,
}

pub struct EnvInfo {
    pub env: String,
    pub services: Vec<ServiceInfo>,
}

/// The env of the workspace component `pattern` matches, with its services' sections (`services`: only those ids).
/// `color`: whether the services color their output (chalk, highlighted JSON) as on a terminal.
pub fn env_get(ws: &Workspace, pattern: &str, services: Option<&str>, color: bool) -> Result<EnvInfo> {
    let bitmap = ws.bitmap()?;
    let Some(entry) = crate::show::find_entry(ws, &bitmap.entries, pattern) else { bail!("component for env {pattern} was not found") };
    // (the files of the env and aspect versions Bit loads from the local scope: there before it loads them)
    crate::version_sources::heal(ws);
    // Bit's framework: the workspace's own, else bitx's runtime in ~/.bitx (as `bitx run` loads it)
    crate::install::heal_runtime_links(&ws.root);
    let mut bit_nm = ws.root.join("node_modules");
    if !bit_nm.join(crate::install::BIT_RUNTIME).join("package.json").exists() {
        bit_nm = crate::ui::runtime::bit_core().context("the env's services are Bit's own aspects")?;
    }
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!("Node.js is needed to ask the env's services (none found on PATH)"))?;
    let script = std::env::temp_dir().join(format!("bitx-env-get-{}.cjs", std::process::id()));
    std::fs::write(&script, SCRIPT)?;
    let mut cmd = crate::env_host::node_command(&node);
    crate::node_env::engine_process(&mut cmd);
    cmd.arg(&script).arg(bit_nm.join(crate::install::BIT_RUNTIME)).arg(&ws.root).arg(entry.id().to_string()).arg(services.unwrap_or_default());
    cmd.env("FORCE_COLOR", if color { "1" } else { "0" });
    crate::progress::phase(format!("loading Bit's runtime to ask {}'s env services", entry.id()), 0);
    let out = crate::diag::proc::output(&mut cmd).with_context(|| format!("starting {}", node.display()));
    let _ = std::fs::remove_file(&script);
    let out = out?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("asking the env's services failed:\n{}", err.trim());
    }
    // (what bitx's own code in the runtime said - a missing file it fetched as Bit loaded a component - passed on)
    for line in String::from_utf8_lossy(&out.stderr).lines().filter(|l| l.starts_with("bitx: ")) {
        eprintln!("{line}");
        crate::progress::log(&format!("env get: {line}"));
    }
    let v: Value = serde_json::from_slice(&out.stdout).context("reading the env's services")?;
    let services = v["services"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| ServiceInfo { id: s["id"].as_str().unwrap_or_default().to_string(), content: s["content"].as_str().unwrap_or_default().to_string() })
        .collect();
    Ok(EnvInfo { env: v["env"].as_str().unwrap_or_default().to_string(), services })
}
