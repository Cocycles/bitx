//! `bitx run [app]`: find the app natively, compile what changed natively, then start it in the installed
//! Bit runtime loading only that app (run_app.js) — not the whole workspace like legacy `bit run`. A package-script
//! app (crate::apps) runs its own script instead, as `npm run` does: no Bit runtime.

use anyhow::{anyhow, bail, Context, Result};

use crate::apps::App;
use crate::workspace::Workspace;

const SCRIPT: &str = concat!(
    include_str!("runtime_harness.js"),
    include_str!("deps_cache_guard.js"),
    include_str!("run_app.js")
);

pub struct Prepared {
    pub app: App,
    pub compile: Option<crate::compile::CompileReport>,
}

/// Resolve the app (by name or component id; the only one when `name` is None) and compile.
pub fn prepare(ws: &Workspace, name: Option<&str>, compile: bool) -> Result<Prepared> {
    let list = crate::apps::list(ws)?;
    let app = match name {
        Some(n) => list
            .apps
            .iter()
            .find(|a| a.name == n || a.id.to_string() == n || a.id.name == n)
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "no app named \"{n}\" (apps: {})",
                    list.apps
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
        None => match list.apps.as_slice() {
            [one] => one.clone(),
            [] => bail!("no apps in this workspace"),
            many => bail!(
                "several apps, pick one: {}",
                many.iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
    };
    // (an app its own dev script runs builds itself)
    let compile = if compile && app.script.is_none() {
        Some(crate::compile::compile(ws, &[], false)?)
    } else {
        None
    };
    Ok(Prepared { app, compile })
}

/// Start the app in the foreground; returns its exit code.
pub fn start(ws: &Workspace, app: &App, port: Option<u16>) -> Result<i32> {
    if let Some(script) = &app.script {
        return run_package_script(ws, app, script, port);
    }
    // Bit's framework: the workspace's own (BITX_RUNTIME=full installs it there), else bitx's runtime in ~/.bitx -
    // never a global bit
    let mut bit_nm = ws.root.join("node_modules");
    if !bit_nm
        .join(crate::install::BIT_RUNTIME)
        .join("package.json")
        .exists()
    {
        bit_nm = crate::ui::runtime::bit_core().context("this app runs on Bit's framework")?;
    }
    let node = crate::env_host::node_binary()
        .ok_or_else(|| anyhow!("Node.js is needed to run apps (none found on PATH)"))?;
    remove_stale_scripts();
    let script = std::env::temp_dir().join(format!("bitx-run-{}.cjs", std::process::id()));
    std::fs::write(&script, SCRIPT)?;
    // (a signal stopping bitx removes it too: the handlers end bitx before the removal below)
    crate::children::register_temp_file(&script);
    let mut cmd = crate::env_host::node_command(&node);
    // (its loading phases go into this command's lines of bitx.log: what a slow start spent its time on)
    cmd.envs(crate::progress::child_log_env(&format!(
        "run: starting {} in Bit's runtime ({})",
        app.name,
        bit_nm.display()
    )));
    cmd.arg(&script)
        .arg(bit_nm.join("@teambit/bit"))
        .arg(&ws.root)
        .arg(app.id.to_string())
        .arg(&app.name);
    if let Some(p) = port {
        cmd.arg(p.to_string());
    }
    // the installed aspect registering the app's type, loaded first (else Bit doesn't know the type) - at the version
    // installed: a bare id makes Bit resolve it in the scope, fetching from the remote when the scope lacks it
    if let Some(aspect) = &app.type_aspect {
        cmd.env(
            "BITX_RUN_TYPE_ASPECT",
            match &app.type_aspect_version {
                Some(v) => format!("{aspect}@{v}"),
                None => aspect.clone(),
            },
        );
    }
    // the Node that runs it first on PATH, for what the app spawns
    if let (Some(dir), Some(path)) = (node.parent(), std::env::var_os("PATH")) {
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(std::env::split_paths(&path));
        cmd.env("PATH", std::env::join_paths(paths)?);
    }
    // stopped with bitx, however bitx ends: a plain `kill` reaches bitx alone and used to leave the app serving on
    // its own, its port taken. Its whole tree, killed if it doesn't exit within a grace period: an app whose startup
    // blocks Node's event loop never runs its SIGTERM handler, and was left running. On a terminal it keeps the
    // keyboard (see `children::run_tree`).
    let status =
        crate::children::run_tree(&mut cmd).with_context(|| format!("starting {}", node.display()));
    let _ = std::fs::remove_file(&script);
    crate::children::unregister_temp_file(&script);
    Ok(status?.code().unwrap_or(1))
}

/// A package-script app: its `pre<script>` then its script, as `npm run` runs them - from the package's directory,
/// its and the workspace's node_modules/.bin first on PATH, `npm_lifecycle_event` and `npm_package_name` set; a port
/// asked for is `PORT` (what Next.js, Vite's preview, Express apps and most dev servers read). Returns the exit code.
fn run_package_script(ws: &Workspace, app: &App, script: &str, port: Option<u16>) -> Result<i32> {
    let dir = ws.root.join(&app.root_dir);
    let pj: serde_json::Value = serde_json::from_str(crate::workspace::manifest::strip_bom(
        &std::fs::read_to_string(dir.join("package.json"))?,
    ))?;
    // (node_modules/.bin of its folder and every one above it up to the root, as npm runs a script)
    let path = crate::test_runner::script_path(&ws.root, &dir)?;
    let pre = format!("pre{script}");
    let steps: Vec<(&str, &str)> = [
        (pre.as_str(), pj["scripts"][&pre].as_str()),
        (script, pj["scripts"][script].as_str()),
    ]
    .into_iter()
    .filter_map(|(name, cmd)| Some((name, cmd?)))
    .collect();
    if steps.iter().all(|(name, _)| *name != script) {
        bail!("{}'s package.json has no \"{script}\" script", app.id);
    }
    for (name, command) in steps {
        let mut cmd = crate::platform::shell(command);
        cmd.current_dir(&dir)
            .env("PATH", &path)
            .env("npm_lifecycle_event", name);
        if let Some(n) = pj["name"].as_str() {
            cmd.env("npm_package_name", n);
        }
        if let Some(p) = port {
            cmd.env("PORT", p.to_string());
        }
        // (the shell and what it starts, stopped together: a shell doesn't pass a SIGTERM on to its dev server; on a
        // terminal it keeps the keyboard)
        let status = crate::children::run_tree(&mut cmd)
            .with_context(|| format!("running {}'s {name} script ({command})", app.name))?;
        if !status.success() {
            return Ok(status.code().unwrap_or(1));
        }
    }
    Ok(0)
}

/// The scripts of earlier runs whose bitx is gone (`bitx-run-<pid>.cjs`): left by one killed outright (SIGKILL), or by
/// a version that didn't remove its script on a signal.
#[cfg(unix)]
fn remove_stale_scripts() {
    // signal 0: only whether the process exists (EPERM: it exists, someone else's)
    let alive = |pid: u32| unsafe {
        libc::kill(pid as i32, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    };
    let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(pid) = name
            .strip_prefix("bitx-run-")
            .and_then(|n| n.strip_suffix(".cjs"))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !alive(pid) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(not(unix))]
fn remove_stale_scripts() {}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    /// An aspect Bit loads from its scope capsules (no dependencies installed there) resolves at the workspace's
    /// installed copy of the same package and version, so its own requires find its dependencies.
    #[test]
    fn an_aspect_capsule_resolves_at_the_workspaces_installed_copy() {
        let Some(node) = crate::env_host::node_binary() else {
            return;
        };
        let root = std::env::temp_dir().join(format!("bitx-run-capsule-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nm = root.join("ws/node_modules");
        let pkg = nm.join(".pnpm/@acme+cfg@1.0.0/node_modules");
        write(
            &pkg.join("@acme/cfg/package.json"),
            r#"{ "name": "@acme/cfg", "version": "1.0.0" }"#,
        );
        write(
            &pkg.join("@acme/cfg/dist/index.js"),
            "module.exports = require('cfg-dep');\n",
        );
        write(
            &pkg.join("cfg-dep/package.json"),
            r#"{ "name": "cfg-dep", "version": "1.0.0" }"#,
        );
        write(
            &pkg.join("cfg-dep/index.js"),
            "module.exports = 'found its dependency';\n",
        );
        let capsule = root.join("cache/capsules/abc123/acme.x_cfg@1.0.0");
        write(
            &capsule.join("package.json"),
            r#"{ "name": "@acme/cfg", "version": "1.0.0" }"#,
        );
        write(
            &capsule.join("dist/index.js"),
            "module.exports = require('cfg-dep');\n",
        );
        let script = root.join("check.cjs");
        let entry = capsule.join("dist/index.js");
        write(
            &script,
            &format!(
                "{}\nredirectAspectCapsules({:?});\nconsole.log(require({:?}));\n",
                include_str!("runtime_harness.js"),
                nm.to_string_lossy(),
                entry.to_string_lossy()
            ),
        );
        let out = std::process::Command::new(node)
            .arg(&script)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "found its dependency",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
