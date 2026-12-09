//! A package's own npm script (`build`, `test`), run as `npm run <name>` runs it: its `pre<name>` and `post<name>`
//! around it, in the package's folder, with node_modules/.bin of that folder and the ones above it on PATH, and npm's
//! lifecycle variables set. Manifest mode builds a package with the script its repo already uses (tsup, tsdx, vite,
//! tsc …) instead of a Bit env's compiler: a repo adopting Bit keeps building exactly as it did.
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;

/// The package.json's script `name`, when it has one
pub fn script(dir: &Path, name: &str) -> Option<String> {
    let pj: Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    pj["scripts"][name].as_str().filter(|s| !s.trim().is_empty()).map(String::from)
}

/// The user agent scripts see: the repo's own package manager (package.json `packageManager`, else its lockfile) with
/// bitx after it - `pnpm/11.5.2 bitx/0.1.0 darwin arm64`; npm's when the repo has none
pub fn user_agent(root: &Path) -> String {
    let pj: Value = std::fs::read(root.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let declared = pj["packageManager"].as_str().and_then(|s| s.split('+').next()).and_then(|s| s.split_once('@')).map(|(n, v)| (n.to_string(), v.to_string()));
    let (pm, version) = declared.unwrap_or_else(|| {
        let pm = if root.join("pnpm-lock.yaml").is_file() || root.join("pnpm-workspace.yaml").is_file() {
            "pnpm"
        } else if root.join("yarn.lock").is_file() {
            "yarn"
        } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
            "bun"
        } else {
            "npm"
        };
        (pm.to_string(), "0.0.0".to_string())
    });
    format!("{pm}/{version} bitx/{} {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH)
}

/// One script run: whether it passed, its output (stdout then stderr, per step), how long it took
pub struct ScriptRun {
    pub ok: bool,
    pub output: String,
    pub took: Duration,
}

/// Runs `pre<name>`, `<name>` and `post<name>` (those the package has) in `dir`, stopping at the first that fails.
/// No terminal input: a tool that watches when it has one (vitest) runs once.
pub fn run(root: &Path, dir: &Path, name: &str) -> Result<ScriptRun> {
    run_within(root, dir, name, None)
}

/// [`run`], each step given at most `timeout`: one still running then is stopped with everything it started (a dev
/// server, a watcher), and the run fails saying so
pub fn run_within(root: &Path, dir: &Path, name: &str, timeout: Option<Duration>) -> Result<ScriptRun> {
    let started = Instant::now();
    let pj: Value = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let path = crate::test_runner::script_path(root, dir)?;
    let mut output = String::new();
    let mut ok = true;
    for step in [format!("pre{name}"), name.to_string(), format!("post{name}")] {
        let Some(line) = pj["scripts"][&step].as_str().filter(|s| !s.trim().is_empty()) else { continue };
        output.push_str(&format!("> {step}: {line}\n"));
        let mut cmd = step_command(root, dir, &pj, &path, &step, line);
        cmd.stdin(std::process::Stdio::null());
        let (status, out, err) = output_within(&mut cmd, timeout)?;
        output.push_str(&String::from_utf8_lossy(&out));
        output.push_str(&String::from_utf8_lossy(&err));
        match status {
            Some(st) if st.success() => {}
            Some(_) => {
                ok = false;
                break;
            }
            None => {
                output.push_str(&format!("\n{step} didn't finish within {}s: stopped (BITX_LIFECYCLE_TIMEOUT sets the limit)\n", timeout.unwrap_or_default().as_secs()));
                ok = false;
                break;
            }
        }
    }
    Ok(ScriptRun { ok, output, took: started.elapsed() })
}

/// [`run`] with its output going straight to bitx's own (a long CI step shows as it goes): whether every step passed
pub fn run_live(root: &Path, dir: &Path, name: &str) -> Result<bool> {
    let pj: Value = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let path = crate::test_runner::script_path(root, dir)?;
    for step in [format!("pre{name}"), name.to_string(), format!("post{name}")] {
        let Some(line) = pj["scripts"][&step].as_str().filter(|s| !s.trim().is_empty()) else { continue };
        println!("> {step}: {line}");
        let status = step_command(root, dir, &pj, &path, &step, line).stdin(std::process::Stdio::null()).status()?;
        if !status.success() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One script step's command, as npm runs it: in the package's folder, node_modules/.bin above it on PATH, npm's
/// lifecycle variables set
fn step_command(root: &Path, dir: &Path, pj: &Value, path: &std::ffi::OsStr, step: &str, line: &str) -> std::process::Command {
    let mut cmd = crate::platform::shell(line);
    cmd.current_dir(dir)
            .env("PATH", path)
            .env("npm_lifecycle_event", &step)
            .env("npm_lifecycle_script", line)
            .env("npm_package_name", pj["name"].as_str().unwrap_or(""))
            .env("npm_package_version", pj["version"].as_str().unwrap_or(""))
            .env("npm_package_json", dir.join("package.json"))
            // (where npm was run: the workspace's root, which a postinstall tool reads to find the project)
            .env("INIT_CWD", root)
            // the repo's own package manager, as it would report itself (`only-allow pnpm` checks it)
            .env("npm_config_user_agent", user_agent(root))
            // a script calling pnpm (`pnpm run clean`) doesn't make pnpm install first: node_modules is bitx's, and
            // pnpm would take it for out of date and lay it out again (rewriting pnpm-lock.yaml)
            .env("pnpm_config_verify_deps_before_run", "false")
            .env("npm_config_verify_deps_before_run", "false");
    cmd
}

/// `cmd`'s exit status and output; None for the status when `timeout` passed first - the command and every process
/// it started (its process group, on Unix) are killed then
fn output_within(cmd: &mut std::process::Command, timeout: Option<Duration>) -> Result<(Option<std::process::ExitStatus>, Vec<u8>, Vec<u8>)> {
    use std::io::Read;
    let Some(limit) = timeout else {
        let out = cmd.output()?;
        return Ok((Some(out.status), out.stdout, out.stderr));
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?;
    // each pipe read as it comes, into a buffer shared with this thread
    let read = |mut r: Box<dyn Read + Send>| {
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = buf.clone();
        let handle = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                into.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        (buf, handle)
    };
    let out = child.stdout.take().map(|o| read(Box::new(o)));
    let err = child.stderr.take().map(|e| read(Box::new(e)));
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if started.elapsed() >= limit {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            // (Windows: the whole tree - npm → cmd → node - not just the shell)
            #[cfg(windows)]
            let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // a process the script left running (a daemon it started) can hold the pipes open: what's been read within a
    // moment is the output - the install never waits on it
    let grace = Instant::now();
    while [&out, &err].iter().any(|r| r.as_ref().is_some_and(|(_, h)| !h.is_finished())) && grace.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let take = |r: &Option<(std::sync::Arc<std::sync::Mutex<Vec<u8>>>, std::thread::JoinHandle<()>)>| r.as_ref().map(|(b, _)| b.lock().unwrap().clone()).unwrap_or_default();
    Ok((status, take(&out), take(&err)))
}

/// How a manifest-mode workspace's tests run in CI (`ci verify`): the repo's own test command where it has one, the
/// components' envs for the rest
#[derive(Debug, Default)]
pub struct RepoTests {
    /// the root package.json has a `test` script: the repo's own test command - it covers its packages (a root `test`
    /// usually runs them: `turbo test`, `nx run-many -t test`, `pnpm -r test`)
    pub root_script: bool,
    /// without one: the packages with their own `test` script, run each
    pub package_scripts: Vec<std::path::PathBuf>,
    /// without a root test script: the components with no test script of their own, by their env's tester
    pub env_ids: Vec<String>,
}

pub fn repo_tests(ws: &crate::workspace::Workspace) -> Result<RepoTests> {
    // the repo's test command is the whole of its tests: its runner finds every spec file (a root Vitest or Jest run
    // collects them across the packages, a component bitx created among them) - the envs run none on top of it
    if script(&ws.root, "test").is_some() {
        return Ok(RepoTests { root_script: true, ..Default::default() });
    }
    let mut out = RepoTests::default();
    for e in ws.bitmap()?.entries.iter().filter(|e| !e.is_workspace_root()) {
        let dir = ws.root.join(e.root_dir());
        if dir != ws.root && script(&dir, "test").is_some() {
            out.package_scripts.push(dir);
        } else {
            out.env_ids.push(e.id().to_string());
        }
    }
    out.package_scripts = dependency_order(&out.package_scripts);
    Ok(out)
}

/// For each of `dirs` (package folders), the indexes of the others it depends on (by package.json name, in any
/// dependency field)
fn workspace_deps(dirs: &[std::path::PathBuf]) -> Vec<Vec<usize>> {
    let read = |d: &std::path::PathBuf| std::fs::read(d.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
    let pjs: Vec<Value> = dirs.iter().map(read).collect();
    let names: Vec<Option<&str>> = pjs.iter().map(|p| p["name"].as_str()).collect();
    pjs.iter()
        .enumerate()
        .map(|(i, pj)| {
            let mut d: Vec<usize> = Vec::new();
            for f in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
                for k in pj[f].as_object().into_iter().flat_map(|o| o.keys()) {
                    if let Some(j) = names.iter().position(|n| *n == Some(k.as_str())).filter(|j| *j != i && !d.contains(j)) {
                        d.push(j);
                    }
                }
            }
            d
        })
        .collect()
}

/// How many package scripts run at once: `BITX_BUILD_JOBS`, else 4 (pnpm's workspace concurrency), at most the CPUs
pub fn jobs() -> usize {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    std::env::var("BITX_BUILD_JOBS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or_else(|| 4.min(cpus))
}

/// Runs `work` for each of `dirs`, up to `jobs` at once, a package starting once the workspace packages it depends on
/// are done (a failure doesn't hold back the others: their own build reports what's missing); `done` gets each result
/// as it finishes, in this thread
pub fn run_parallel<T: Send>(dirs: &[std::path::PathBuf], jobs: usize, work: impl Fn(&std::path::Path) -> T + Sync, mut done: impl FnMut(&std::path::Path, T)) {
    let deps = workspace_deps(dirs);
    let n = dirs.len();
    let mut finished = vec![false; n];
    let mut started = vec![false; n];
    let (tx, rx) = std::sync::mpsc::channel::<(usize, T)>();
    std::thread::scope(|scope| {
        let mut running = 0usize;
        let mut finished_count = 0usize;
        while finished_count < n {
            // what's ready - all its dependencies finished; a cycle: the first one left
            let mut ready: Vec<usize> = (0..n).filter(|i| !started[*i] && deps[*i].iter().all(|j| finished[*j])).collect();
            if ready.is_empty() && running == 0 {
                ready = (0..n).filter(|i| !started[*i]).take(1).collect();
            }
            for i in ready {
                if running >= jobs.max(1) {
                    break;
                }
                started[i] = true;
                running += 1;
                let tx = tx.clone();
                let dir = &dirs[i];
                let work = &work;
                scope.spawn(move || {
                    let r = work(dir);
                    let _ = tx.send((i, r));
                });
            }
            let Ok((i, r)) = rx.recv() else { break };
            running -= 1;
            finished[i] = true;
            finished_count += 1;
            done(&dirs[i], r);
        }
    });
}

/// `dirs` (package folders) ordered so a package comes after the workspace packages it depends on (by package.json
/// name, in any dependency field) - a cycle keeps the remaining ones in the order given
pub fn dependency_order(dirs: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    let deps = workspace_deps(dirs);
    let mut done = vec![false; dirs.len()];
    let mut out = Vec::new();
    while out.len() < dirs.len() {
        let ready: Vec<usize> = (0..dirs.len()).filter(|i| !done[*i] && deps[*i].iter().all(|j| done[*j])).collect();
        // a cycle: the first one left goes next
        let next = if ready.is_empty() { (0..dirs.len()).filter(|i| !done[*i]).take(1).collect() } else { ready };
        for i in next {
            done[i] = true;
            out.push(dirs[i].clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_see_the_repos_own_package_manager() {
        let tmp = std::env::temp_dir().join(format!("bitx-ua-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("package.json"), r#"{ "packageManager": "pnpm@11.5.2+sha512.abc" }"#).unwrap();
        assert!(user_agent(&tmp).starts_with("pnpm/11.5.2 bitx/"), "{}", user_agent(&tmp));
        std::fs::write(tmp.join("package.json"), "{}").unwrap();
        std::fs::write(tmp.join("yarn.lock"), "").unwrap();
        assert!(user_agent(&tmp).starts_with("yarn/0.0.0 bitx/"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_package_comes_after_its_workspace_dependencies() {
        let tmp = std::env::temp_dir().join(format!("bitx-pkg-order-{}", std::process::id()));
        let w = |d: &str, pj: &str| {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
            std::fs::write(tmp.join(d).join("package.json"), pj).unwrap();
        };
        w("app", r#"{ "name": "app", "dependencies": { "ui": "workspace:*", "react": "^19" } }"#);
        w("ui", r#"{ "name": "ui", "dependencies": { "core": "workspace:*" } }"#);
        w("core", r#"{ "name": "core" }"#);
        let order = dependency_order(&[tmp.join("app"), tmp.join("ui"), tmp.join("core")]);
        let names: Vec<String> = order.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["core", "ui", "app"]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parallel_runs_respect_the_dependency_order() {
        let tmp = std::env::temp_dir().join(format!("bitx-pkg-par-{}", std::process::id()));
        let w = |d: &str, pj: &str| {
            std::fs::create_dir_all(tmp.join(d)).unwrap();
            std::fs::write(tmp.join(d).join("package.json"), pj).unwrap();
        };
        w("app", r#"{ "name": "app", "dependencies": { "ui": "workspace:*" } }"#);
        w("ui", r#"{ "name": "ui", "dependencies": { "core": "workspace:*" } }"#);
        w("core", r#"{ "name": "core" }"#);
        w("other", r#"{ "name": "other" }"#);
        let dirs = [tmp.join("app"), tmp.join("ui"), tmp.join("core"), tmp.join("other")];
        let mut order = Vec::new();
        run_parallel(&dirs, 4, |d| { std::thread::sleep(std::time::Duration::from_millis(20)); d.file_name().unwrap().to_string_lossy().into_owned() }, |_, name| order.push(name));
        let pos = |n: &str| order.iter().position(|x| x == n).unwrap();
        assert!(pos("core") < pos("ui") && pos("ui") < pos("app"), "{order:?}");
        assert_eq!(order.len(), 4);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pre_and_post_scripts_run_around_it_and_a_failure_stops() {
        let tmp = std::env::temp_dir().join(format!("bitx-pkg-script-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("package.json"), r#"{ "name": "p", "scripts": { "prebuild": "echo one", "build": "echo two && exit 3", "postbuild": "echo three" } }"#).unwrap();
        let r = run(&tmp, &tmp, "build").unwrap();
        assert!(!r.ok);
        assert!(r.output.contains("one") && r.output.contains("two") && !r.output.contains("three\n"), "{}", r.output);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
