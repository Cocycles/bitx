//! `bitx run [app]`: find the app natively, compile what changed natively, then start it in the installed
//! Bit runtime loading only that app (run_app.js) — not the whole workspace like legacy `bit run`. A package-script
//! app (crate::apps) runs its own script instead, as `npm run` does: no Bit runtime.

use anyhow::{anyhow, bail, Context, Result};

use crate::apps::App;
use crate::workspace::Workspace;

const SCRIPT: &str = concat!(include_str!("runtime_harness.js"), include_str!("deps_cache_guard.js"), include_str!("run_app.js"));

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
            .ok_or_else(|| anyhow!("no app named \"{n}\" (apps: {})", list.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")))?,
        None => match list.apps.as_slice() {
            [one] => one.clone(),
            [] => bail!("no apps in this workspace"),
            many => bail!("several apps, pick one: {}", many.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")),
        },
    };
    // (an app its own dev script runs builds itself; a crate, a Python project, a Java module: its toolchain builds
    // what it runs)
    let compile = if compile && app.script.is_none() && core_toolchain(&app.app_type).is_none() { Some(crate::compile::compile(ws, &[], false)?) } else { None };
    Ok(Prepared { app, compile })
}

/// The toolchain of a core env's app (`apps::list` names its type after it).
fn core_toolchain(app_type: &str) -> Option<crate::toolchain::Toolchain> {
    use crate::toolchain::Toolchain;
    [Toolchain::Cargo, Toolchain::Python, Toolchain::Java].into_iter().find(|t| t.name() == app_type)
}

/// A crate, a Python project or a Java module run with its own toolchain, in the foreground: `cargo run -p`, the
/// project's script (`uv run`, else the workspace venv's Python), Gradle's `run` (the application plugin) or Maven's
/// compile and the module's runtime classpath for `java`. `PORT` is set when asked.
fn run_core(ws: &Workspace, app: &App, t: crate::toolchain::Toolchain, port: Option<u16>) -> Result<i32> {
    use crate::tools::{require, Tool};
    use crate::toolchain::Toolchain;
    let dir = ws.root.join(&app.root_dir);
    let what = format!("running {}", app.name);
    let mut cmd = match t {
        Toolchain::Cargo => {
            let name = crate::cargo::crate_name(&dir).ok_or_else(|| anyhow!("{}: no crate name in its Cargo.toml", app.id))?;
            let mut c = std::process::Command::new(require(Tool::Cargo, &what)?);
            c.args(["run", "-q", "-p", &name]).current_dir(&dir);
            c
        }
        Toolchain::Python => {
            let v = crate::python::read_pyproject(&dir).ok_or_else(|| anyhow!("{}: no pyproject.toml", app.id))?;
            let script = python_script(&v);
            let Some((name, target)) = script else {
                // a web service without a script: its framework's own server, as its docs run it
                let framework = python_framework(&dir).ok_or_else(|| anyhow!("{}: its pyproject.toml has no [project.scripts] entry to run, and no Flask, FastAPI or Django app it serves", app.id))?;
                if matches!(crate::python::install(&ws.root, std::slice::from_ref(&app.root_dir), false)?, crate::toolchain::Installed::Failed) {
                    bail!("{}: installing it into the workspace's .venv failed (the installer's output above)", app.id);
                }
                let python = crate::python::python(&ws.root)?;
                let importable = |m: &str| std::process::Command::new(&python).args(["-c", &format!("import {m}")]).current_dir(&dir).output().is_ok_and(|o| o.status.success());
                let args = framework_server(&dir, framework, port, &importable).ok_or_else(|| anyhow!("{}: FastAPI serves it, but neither its CLI nor uvicorn is installed: add `fastapi[standard]` (or uvicorn) to its dependencies", app.id))?;
                let mut c = std::process::Command::new(&python);
                c.args(&args).current_dir(&dir);
                if let Some(p) = port {
                    c.env("PORT", p.to_string());
                }
                return run_foreground(&mut c, &app.name);
            };
            match crate::tools::find(Tool::Uv) {
                Some(uv) => {
                    let mut c = std::process::Command::new(uv);
                    c.args(["run", "--project"]).arg(&dir).arg(&name).current_dir(&dir);
                    c
                }
                None => {
                    let (module, func) = target.split_once(':').ok_or_else(|| anyhow!("{}: script {name} isn't `module:function`", app.id))?;
                    // (the project installed into the workspace's venv first, with what it depends on - as `bitx
                    // install` does - so its script's imports resolve)
                    if matches!(crate::python::install(&ws.root, std::slice::from_ref(&app.root_dir), false)?, crate::toolchain::Installed::Failed) {
                        bail!("{}: installing it into the workspace's .venv failed (pip's output above)", app.id);
                    }
                    let mut c = std::process::Command::new(crate::python::python(&ws.root)?);
                    c.arg("-c").arg(format!("import sys; from {module} import {func}; sys.exit({func}())")).current_dir(&dir);
                    c
                }
            }
        }
        Toolchain::Java => return run_java(ws, app, &dir, port),
    };
    if let Some(p) = port {
        cmd.env("PORT", p.to_string());
    }
    run_foreground(&mut cmd, &app.name)
}

/// A Python project's first script (`[project.scripts]`, else Poetry's `[tool.poetry.scripts]`): its name and its
/// `module:function`.
fn python_script(v: &toml::Value) -> Option<(String, String)> {
    let table = v.get("project").and_then(|p| p.get("scripts")).or_else(|| v.get("tool")?.get("poetry")?.get("scripts")).and_then(|s| s.as_table())?;
    let (name, target) = table.iter().next()?;
    // (Poetry's long form: `{ callable = "pkg.cli:main" }`, `{ reference = … }`)
    let target = target.as_str().or_else(|| target.get("callable").or_else(|| target.get("reference")).and_then(|t| t.as_str())).unwrap_or_default();
    Some((name.clone(), target.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Framework {
    Django,
    FastApi,
    Flask,
}

/// The web framework a Python project serves with, from its runtime dependencies (not its extras or dev groups).
fn python_framework(dir: &std::path::Path) -> Option<Framework> {
    let deps: Vec<String> = crate::python::requirements(dir).into_iter().filter(|(_, optional)| !optional).map(|(n, _)| n).collect();
    let uses = |n: &str| deps.iter().any(|d| d == n);
    if dir.join("manage.py").is_file() && uses("django") {
        Some(Framework::Django)
    } else if uses("fastapi") {
        Some(Framework::FastApi)
    } else if uses("flask") {
        Some(Framework::Flask)
    } else {
        None
    }
}

/// The interpreter's arguments serving a Python web service that declares no script, by its framework: Django's
/// `manage.py runserver`, FastAPI's `fastapi run` (it finds `main.py`, `app.py`, `app/main.py`…) - else uvicorn on the
/// module such a file is - and Flask's `flask --app <package> run`, the package named after the project first.
/// `importable`: whether a module imports in the project's interpreter. None when FastAPI has no server installed.
fn framework_server(dir: &std::path::Path, framework: Framework, port: Option<u16>, importable: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let port_args = |flag: &str| port.map(|p| vec![flag.to_string(), p.to_string()]).unwrap_or_default();
    let own = crate::python::read_pyproject(dir).as_ref().and_then(crate::python::project_name).map(|n| crate::python::import_name(&n));
    let mut args: Vec<String>;
    match framework {
        Framework::Django => {
            args = vec!["manage.py".into(), "runserver".into()];
            args.extend(port.map(|p| p.to_string()));
        }
        Framework::FastApi if importable("fastapi_cli") => {
            args = vec!["-m".into(), "fastapi".into(), "run".into()];
            args.extend(port_args("--port"));
        }
        Framework::FastApi => {
            if !importable("uvicorn") {
                return None;
            }
            // (the files `fastapi run` looks in, then the project's own package's main.py)
            let mut candidates: Vec<String> = ["main.py", "app.py", "api.py", "app/main.py", "app/app.py", "app/api.py"].iter().map(|s| s.to_string()).collect();
            candidates.extend(own.iter().flat_map(|p| [format!("{p}/main.py"), format!("src/{p}/main.py")]));
            let file = candidates.into_iter().find(|f| dir.join(f).is_file())?;
            let module = file.trim_start_matches("src/").trim_end_matches(".py").replace('/', ".");
            args = vec!["-m".into(), "uvicorn".into(), format!("{module}:app")];
            args.extend(port_args("--port"));
        }
        Framework::Flask => {
            let modules = crate::python::top_level_modules(dir);
            let module = own.iter().chain(["app".to_string(), "wsgi".to_string()].iter()).find(|m| modules.contains(m)).cloned().or_else(|| modules.into_iter().next())?;
            args = vec!["-m".into(), "flask".into(), "--app".into(), module, "run".into()];
            args.extend(port_args("--port"));
        }
    }
    Some(args)
}

fn run_java(ws: &Workspace, app: &App, dir: &std::path::Path, port: Option<u16>) -> Result<i32> {
    use crate::java::BuildTool;
    let root = crate::java::build_root(&ws.root, dir).ok_or_else(|| anyhow!("{}: no Maven or Gradle build above it", app.id))?;
    let rel = dir.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let rel = if rel.is_empty() { ".".to_string() } else { rel };
    match crate::java::root_tool(&root) {
        Some(BuildTool::Gradle) => {
            if !crate::java::applies_application(dir) {
                bail!("{} is a Gradle project without the application plugin: apply it (`plugins {{ application }}`, `application {{ mainClass = \"…\" }}`) to run it", app.id);
            }
            let mut cmd = crate::java::command(&root, BuildTool::Gradle)?;
            cmd.args(crate::java::tasks(&root, &[rel], "run"));
            if let Some(p) = port {
                cmd.env("PORT", p.to_string());
            }
            run_foreground(&mut cmd, &app.name)
        }
        Some(BuildTool::Maven) => {
            let main = crate::java::main_class(dir).ok_or_else(|| anyhow!("{}: no class with a main method under src/main", app.id))?;
            let cp_file = ws.scope_path.join("tmp").join(format!("run-classpath-{}.txt", std::process::id()));
            std::fs::create_dir_all(cp_file.parent().unwrap_or(&ws.scope_path))?;
            let mut build = crate::java::command(&root, BuildTool::Maven)?;
            build.args(["-DskipTests", "compile", "dependency:build-classpath", "-Dmdep.includeScope=runtime"]).arg(format!("-Dmdep.outputFile={}", cp_file.display())).args(["-am", "-pl"]).arg(crate::java::maven_selector(&root, &rel));
            if !crate::children::run_tree(&mut build).context("running Maven")?.success() {
                bail!("{} didn't compile (Maven's output above)", app.id);
            }
            let deps = std::fs::read_to_string(&cp_file).unwrap_or_default();
            let _ = std::fs::remove_file(&cp_file);
            let sep = if cfg!(windows) { ";" } else { ":" };
            let classes = dir.join("target").join("classes");
            let classpath = if deps.trim().is_empty() { classes.display().to_string() } else { format!("{}{sep}{}", classes.display(), deps.trim()) };
            let mut cmd = std::process::Command::new(crate::tools::require(crate::tools::Tool::Java, &format!("running {}", app.name))?);
            cmd.arg("-cp").arg(classpath).arg(&main).current_dir(dir);
            if let Some(p) = port {
                cmd.env("PORT", p.to_string());
            }
            run_foreground(&mut cmd, &app.name)
        }
        None => bail!("{}: no Maven or Gradle build above it", app.id),
    }
}

/// Run in the foreground, stopped with bitx; its exit code.
fn run_foreground(cmd: &mut std::process::Command, name: &str) -> Result<i32> {
    // (its own process tree, the terminal handed over, stopped with bitx: `cargo run`'s, `uv run`'s and `gradle run`'s
    // children too)
    let status = crate::children::run_tree(cmd).with_context(|| format!("starting {name}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Start the app in the foreground; returns its exit code.
pub fn start(ws: &Workspace, app: &App, port: Option<u16>) -> Result<i32> {
    if let Some(script) = &app.script {
        return run_package_script(ws, app, script, port);
    }
    if let Some(t) = core_toolchain(&app.app_type) {
        return run_core(ws, app, t, port);
    }
    // (the files of the env and aspect versions Bit loads from the local scope: there before it loads them)
    crate::version_sources::heal(ws);
    // Bit's framework: the workspace's own (BITX_RUNTIME=full installs it there), else bitx's runtime in ~/.bitx -
    // never a global bit
    crate::install::heal_runtime_links(&ws.root);
    let mut bit_nm = ws.root.join("node_modules");
    if !bit_nm.join(crate::install::BIT_RUNTIME).join("package.json").exists() {
        bit_nm = crate::ui::runtime::bit_core().context("this app runs on Bit's framework")?;
    }
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!("Node.js is needed to run apps (none found on PATH)"))?;
    remove_stale_scripts();
    let script = std::env::temp_dir().join(format!("bitx-run-{}.cjs", std::process::id()));
    std::fs::write(&script, SCRIPT)?;
    // (a signal stopping bitx removes it too: the handlers end bitx before the removal below)
    crate::children::register_temp_file(&script);
    let mut cmd = crate::env_host::node_command(&node);
    // (Bit's engine: its scope requests through the network's proxy, node_env.rs)
    crate::node_env::engine_process(&mut cmd);
    // (its loading phases go into this command's lines of bitx.log: what a slow start spent its time on)
    cmd.envs(crate::progress::child_log_env(&format!("run: starting {} in Bit's runtime ({})", app.name, bit_nm.display())));
    cmd.arg(&script).arg(bit_nm.join("@teambit/bit")).arg(&ws.root).arg(app.id.to_string()).arg(&app.name);
    if let Some(p) = port {
        cmd.arg(p.to_string());
    }
    // the installed aspect registering the app's type, loaded first (else Bit doesn't know the type) - at the version
    // installed: a bare id makes Bit resolve it in the scope, fetching from the remote when the scope lacks it
    if let Some(aspect) = &app.type_aspect {
        cmd.env("BITX_RUN_TYPE_ASPECT", match &app.type_aspect_version {
            Some(v) => format!("{aspect}@{v}"),
            None => aspect.clone(),
        });
    }
    // the workspace components' package names, which the dev server's webpack watches (run_app.js): Bit gets them by
    // loading every workspace component. (A file: a few thousand names are over Linux's limit for one variable)
    let packages = std::env::temp_dir().join(format!("bitx-run-{}.packages.json", std::process::id()));
    let names: Option<Vec<String>> = ws.bitmap().ok().map(|b| b.entries.iter().map(|e| crate::deps::detect::component_package_name(&e.id())).collect());
    if let Some(names) = names {
        if std::fs::write(&packages, serde_json::to_string(&names)?).is_ok() {
            crate::children::register_temp_file(&packages);
            cmd.env("BITX_RUN_PACKAGES", &packages);
        }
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
    let status = crate::children::run_tree(&mut cmd).with_context(|| format!("starting {}", node.display()));
    for f in [&script, &packages] {
        let _ = std::fs::remove_file(f);
        crate::children::unregister_temp_file(f);
    }
    Ok(status?.code().unwrap_or(1))
}

/// A package-script app: its `pre<script>` then its script, as `npm run` runs them - from the package's directory,
/// its and the workspace's node_modules/.bin first on PATH, `npm_lifecycle_event` and `npm_package_name` set; a port
/// asked for is `PORT` (what Next.js, Vite's preview, Express apps and most dev servers read). Returns the exit code.
fn run_package_script(ws: &Workspace, app: &App, script: &str, port: Option<u16>) -> Result<i32> {
    let dir = ws.root.join(&app.root_dir);
    let pj: serde_json::Value = serde_json::from_str(crate::workspace::manifest::strip_bom(&std::fs::read_to_string(dir.join("package.json"))?))?;
    // (node_modules/.bin of its folder and every one above it up to the root, as npm runs a script)
    let path = crate::test_runner::script_path(&ws.root, &dir)?;
    let pre = format!("pre{script}");
    let steps: Vec<(&str, &str)> = [(pre.as_str(), pj["scripts"][&pre].as_str()), (script, pj["scripts"][script].as_str())]
        .into_iter()
        .filter_map(|(name, cmd)| Some((name, cmd?)))
        .collect();
    if steps.iter().all(|(name, _)| *name != script) {
        bail!("{}'s package.json has no \"{script}\" script", app.id);
    }
    for (name, command) in steps {
        let mut cmd = crate::platform::shell(command);
        cmd.current_dir(&dir).env("PATH", &path).env("npm_lifecycle_event", name);
        if let Some(n) = pj["name"].as_str() {
            cmd.env("npm_package_name", n);
        }
        if let Some(p) = port {
            cmd.env("PORT", p.to_string());
        }
        // (the shell and what it starts, stopped together: a shell doesn't pass a SIGTERM on to its dev server; on a
        // terminal it keeps the keyboard)
        let status = crate::children::run_tree(&mut cmd).with_context(|| format!("running {}'s {name} script ({command})", app.name))?;
        if !status.success() {
            return Ok(status.code().unwrap_or(1));
        }
    }
    Ok(0)
}

/// The scripts of earlier runs whose bitx is gone (`bitx-run-<pid>.cjs`, and its `bitx-run-<pid>.packages.json`): left
/// by one killed outright (SIGKILL), or by a version that didn't remove its script on a signal.
#[cfg(unix)]
fn remove_stale_scripts() {
    // signal 0: only whether the process exists (EPERM: it exists, someone else's)
    let alive = |pid: u32| unsafe { libc::kill(pid as i32, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) };
    let Ok(rd) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let rest = name.strip_prefix("bitx-run-");
        let pid = rest.and_then(|n| n.strip_suffix(".cjs").or_else(|| n.strip_suffix(".packages.json")));
        let Some(pid) = pid.and_then(|p| p.parse::<u32>().ok()) else { continue };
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

    #[test]
    fn a_python_service_without_a_script_runs_its_frameworks_server() {
        use super::{framework_server, python_framework, python_script, Framework};
        let root = std::env::temp_dir().join(format!("bitx-run-framework-{}", uuid::Uuid::new_v4().simple()));
        let all = |_: &str| true;
        // Flask: the package named after the project, not the first module alphabetically (config.py)
        let flask = root.join("blog");
        write(&flask.join("pyproject.toml"), "[project]\nname = \"blog\"\ndependencies = [\"flask>=3\"]\n");
        write(&flask.join("blog/__init__.py"), "def create_app(): ...\n");
        write(&flask.join("config.py"), "DEBUG = False\n");
        assert_eq!(python_framework(&flask), Some(Framework::Flask));
        assert_eq!(framework_server(&flask, Framework::Flask, Some(5100), &all).unwrap(), ["-m", "flask", "--app", "blog", "run", "--port", "5100"]);
        // ... else `app`
        let other = root.join("site-x");
        write(&other.join("pyproject.toml"), "[project]\nname = \"site-x\"\ndependencies = [\"flask\"]\n");
        write(&other.join("app.py"), "");
        write(&other.join("config.py"), "");
        assert_eq!(framework_server(&other, Framework::Flask, None, &all).unwrap(), ["-m", "flask", "--app", "app", "run"]);
        // FastAPI: its CLI, else uvicorn on the module `fastapi run` would find, else nothing
        let api = root.join("api");
        write(&api.join("pyproject.toml"), "[project]\nname = \"api\"\ndependencies = [\"fastapi[standard]<1.0\"]\n");
        write(&api.join("app/main.py"), "app = None\n");
        assert_eq!(python_framework(&api), Some(Framework::FastApi));
        assert_eq!(framework_server(&api, Framework::FastApi, None, &all).unwrap(), ["-m", "fastapi", "run"]);
        let uvicorn_only = |m: &str| m == "uvicorn";
        assert_eq!(framework_server(&api, Framework::FastApi, Some(8000), &uvicorn_only).unwrap(), ["-m", "uvicorn", "app.main:app", "--port", "8000"]);
        assert_eq!(framework_server(&api, Framework::FastApi, None, &|_| false), None);
        let site = root.join("site");
        write(&site.join("pyproject.toml"), "[project]\nname = \"site\"\ndependencies = [\"Django\"]\n");
        write(&site.join("manage.py"), "");
        assert_eq!(python_framework(&site), Some(Framework::Django));
        assert_eq!(framework_server(&site, Framework::Django, Some(8001), &all).unwrap(), ["manage.py", "runserver", "8001"]);
        // only runtime dependencies say: Flask in an extra or a dev group doesn't
        let lib = root.join("lib");
        write(&lib.join("pyproject.toml"), "[project]\nname = \"lib\"\ndependencies = [\"httpx\"]\n\n[project.optional-dependencies]\nweb = [\"flask\"]\n\n[dependency-groups]\ndev = [\"fastapi\"]\n");
        assert_eq!(python_framework(&lib), None);
        // Poetry's scripts are scripts
        let v: toml::Value = toml::from_str("[tool.poetry]\nname = \"cli\"\n\n[tool.poetry.scripts]\ncli = \"cli.main:run\"\n").unwrap();
        assert_eq!(python_script(&v), Some(("cli".to_string(), "cli.main:run".to_string())));
        let v: toml::Value = toml::from_str("[tool.poetry.scripts]\ncli = { callable = \"cli.main:run\" }\n").unwrap();
        assert_eq!(python_script(&v), Some(("cli".to_string(), "cli.main:run".to_string())));
        let _ = fs::remove_dir_all(&root);
    }

    /// An aspect Bit loads from its scope capsules (no dependencies installed there) resolves at the workspace's
    /// installed copy of the same package and version, so its own requires find its dependencies.
    #[test]
    fn an_aspect_capsule_resolves_at_the_workspaces_installed_copy() {
        let Some(node) = crate::env_host::node_binary() else { return };
        let root = std::env::temp_dir().join(format!("bitx-run-capsule-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nm = root.join("ws/node_modules");
        let pkg = nm.join(".pnpm/@acme+cfg@1.0.0/node_modules");
        write(&pkg.join("@acme/cfg/package.json"), r#"{ "name": "@acme/cfg", "version": "1.0.0" }"#);
        write(&pkg.join("@acme/cfg/dist/index.js"), "module.exports = require('cfg-dep');\n");
        write(&pkg.join("cfg-dep/package.json"), r#"{ "name": "cfg-dep", "version": "1.0.0" }"#);
        write(&pkg.join("cfg-dep/index.js"), "module.exports = 'found its dependency';\n");
        let capsule = root.join("cache/capsules/abc123/acme.x_cfg@1.0.0");
        write(&capsule.join("package.json"), r#"{ "name": "@acme/cfg", "version": "1.0.0" }"#);
        write(&capsule.join("dist/index.js"), "module.exports = require('cfg-dep');\n");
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
        let out = std::process::Command::new(node).arg(&script).output().unwrap();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "found its dependency", "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// A root process that may not chown (every chown refused with EPERM): write-file-atomic writing over an existing
    /// file - as Bit writes an object - fails without tolerateChownRefusal and succeeds with it, as do fs's Sync and
    /// promises chown and a graceful-fs copy loaded before it. Any other error is kept. With the write-file-atomic of
    /// an installed Bit runtime when there is one, else a stand-in doing what it does (keep the existing file's owner,
    /// ignore a refusal only when not root).
    #[test]
    fn a_root_process_that_may_not_chown_still_writes_over_a_file() {
        let Some(node) = crate::env_host::node_binary() else { return };
        let root = std::env::temp_dir().join(format!("bitx-run-chown-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let real = fs::read_dir(crate::platform::bitx_dir().join("runtime")).into_iter().flatten().flatten().find_map(|bit| {
            fs::read_dir(bit.path().join("node_modules/.pnpm")).ok()?.flatten().find_map(|e| {
                let p = e.path().join("node_modules/write-file-atomic");
                (e.file_name().to_string_lossy().starts_with("write-file-atomic@") && p.join("package.json").is_file()).then_some(p)
            })
        });
        // (graceful-fs copies fs's methods when it loads)
        write(&root.join("node_modules/graceful-fs/graceful-fs.js"), "const fs = require('fs');\nmodule.exports = { chown: fs.chown, chownSync: fs.chownSync };\n");
        let script = root.join("check.cjs");
        let body = r#"
const fs = require('fs');
const path = require('path');
const util = require('util');
const [mode, dir, wfaPath] = process.argv.slice(2);
process.getuid = () => 0;
const fail = (code, p) => Object.assign(new Error(`${code}: chown '${p}'`), { code });
const codeFor = (p) => (String(p).endsWith('missing') ? 'ENOENT' : 'EPERM');
fs.chown = (p, uid, gid, cb) => process.nextTick(cb, fail(codeFor(p), p));
fs.chownSync = (p) => { throw fail(codeFor(p), p); };
fs.promises.chown = async (p) => { throw fail(codeFor(p), p); };
const copy = require(path.join(dir, 'node_modules', 'graceful-fs', 'graceful-fs.js'));
const standIn = async (file, data) => {
  const st = fs.statSync(file);
  const tmp = `${file}.tmp`;
  fs.writeFileSync(tmp, data);
  try {
    await util.promisify(fs.chown)(tmp, st.uid, st.gid);
  } catch (err) {
    const nonroot = process.getuid() !== 0;
    if (!(err.code === 'ENOSYS' || (nonroot && (err.code === 'EPERM' || err.code === 'EINVAL')))) {
      fs.unlinkSync(tmp);
      throw err;
    }
  }
  fs.renameSync(tmp, file);
};
const writeAtomic = wfaPath ? require(wfaPath) : standIn;
if (mode === 'shim') tolerateChownRefusal();
const target = path.join(dir, 'object');
fs.writeFileSync(target, 'old');
const out = {};
const attempt = async (key, f) => { try { await f(); out[key] = 'ok'; } catch (e) { out[key] = e.code || String(e); } };
(async () => {
  await attempt('write', () => writeAtomic(target, 'new'));
  out.content = fs.readFileSync(target, 'utf8');
  await attempt('sync', () => fs.chownSync(target, 0, 0));
  await attempt('promises', () => fs.promises.chown(target, 0, 0));
  await attempt('copy', () => copy.chownSync(target, 0, 0));
  await attempt('other', () => util.promisify(fs.chown)(path.join(dir, 'missing'), 0, 0));
  console.log(JSON.stringify(out));
})();
"#;
        write(&script, &format!("{}\n{body}", include_str!("deps_cache_guard.js")));
        let run = |mode: &str| {
            let mut cmd = std::process::Command::new(&node);
            cmd.arg(&script).arg(mode).arg(&root);
            if let Some(real) = &real {
                cmd.arg(real);
            }
            let out = cmd.output().unwrap();
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
        };
        let without = run("none");
        let with = run("shim");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(without["write"], "EPERM", "{without}");
        assert_eq!(without["content"], "old", "{without}");
        assert_eq!(without["copy"], "EPERM", "{without}");
        assert_eq!(with["write"], "ok", "{with}");
        assert_eq!(with["content"], "new", "{with}");
        assert_eq!(with["sync"], "ok", "{with}");
        assert_eq!(with["promises"], "ok", "{with}");
        assert_eq!(with["copy"], "ok", "{with}");
        assert_eq!(with["other"], "ENOENT", "{with}");
    }
}
