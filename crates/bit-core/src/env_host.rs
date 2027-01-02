//! The env host: a Node process running an env's own code (its compilers) for what bitx doesn't do
//! natively. Started on first use, one request at a time over JSON lines (env_host.js).
//!
//! While a request runs, the host says it's alive every few seconds (its event loop is free: the env's code is
//! awaiting, not stuck); a host silent for the idle limit (`BITX_ENV_HOST_TIMEOUT`, seconds; 10 minutes) is stopped
//! and the request fails naming it - an env compiler stuck in a loop held install's compile step forever. A long
//! request that keeps the host responsive (a big compile, a type-aware lint) isn't cut, however long it takes.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

// (deps_cache_guard.js appended: the Babel name resolution an old env's compiler needs, shared with the build host)
const SCRIPT: &str = concat!(include_str!("env_host.js"), include_str!("deps_cache_guard.js"));

struct Proc {
    child: Child,
    /// the script, in a private temp file (a `-e` argument would hit Windows command-line limits)
    script: PathBuf,
    stdin: ChildStdin,
    /// the host's stdout, line by line (read on a thread of its own, so a silent host can be waited on with a limit);
    /// disconnected at its end
    lines: Receiver<String>,
    next_id: u64,
    /// the process in the log (bitx.log: its end, a heartbeat's in-flight list)
    tracked: crate::diag::proc::Tracked,
}

#[derive(Default)]
pub struct EnvHost {
    proc: Mutex<Option<Proc>>,
    /// how long the host may stay silent during a request (None: [`idle_limit`])
    idle: Option<Duration>,
    /// the directory whose workspace's runtime links are healed before the host starts (None: the process's current
    /// directory, the CLI's)
    caller_dir: Option<PathBuf>,
}

/// How long the host may go without a word during a request (`BITX_ENV_HOST_TIMEOUT`, seconds; 10 minutes)
fn idle_limit() -> Duration {
    Duration::from_secs(std::env::var("BITX_ENV_HOST_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|n: &u64| *n > 0).unwrap_or(600))
}

/// How often the host says it's alive during a request: often enough for any idle limit
fn heartbeat_every(idle: Duration) -> Duration {
    (idle / 4).clamp(Duration::from_millis(100), Duration::from_secs(5))
}

impl EnvHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// A host for work in `ws`: the links healed before it starts are `ws`'s caller's workspace's
    /// ([`crate::workspace::Workspace::caller_dir`]), not the process's current directory's.
    pub fn for_workspace(ws: &crate::workspace::Workspace) -> Self {
        Self { proc: Mutex::new(None), idle: None, caller_dir: ws.caller_dir.clone() }
    }

    /// Run one job; `Err` when the host couldn't start or the env's code threw.
    pub fn call(&self, mut job: Value) -> Result<Value> {
        let idle = self.idle.unwrap_or_else(idle_limit);
        let mut guard = self.proc.lock().unwrap();
        if guard.is_none() {
            *guard = Some(spawn(heartbeat_every(idle), self.caller_dir.as_deref())?);
        }
        let started = std::time::Instant::now();
        let what = format!("{} {} {}", job["type"].as_str().unwrap_or_default(), job["writerId"].as_str().unwrap_or_default(), job["envId"].as_str().unwrap_or_default());
        let p = guard.as_mut().unwrap();
        p.next_id += 1;
        job["id"] = Value::from(p.next_id);
        // one job per line: Node's readline also breaks lines at U+2028/U+2029, which JSON leaves unescaped
        let line = serde_json::to_string(&job)?.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        writeln!(p.stdin, "{line}").context("writing to the env host")?;
        p.stdin.flush()?;
        // the answer, past the host's heartbeats (`{"alive":<id>}`)
        let line = loop {
            match p.lines.recv_timeout(idle) {
                Ok(l) if l.starts_with("{\"alive\":") => continue,
                Ok(l) => break l,
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some(p) = guard.take() {
                        stop(p, false);
                    }
                    return Err(anyhow!("the env host exited"));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(p) = guard.take() {
                        stop(p, true);
                    }
                    return Err(anyhow!(
                        "the env {}'s code didn't answer its {} request{}: its Node process gave no sign of life for {}s (stuck in the env's code) and was stopped (BITX_ENV_HOST_TIMEOUT sets the limit, in seconds)",
                        job["envId"].as_str().filter(|e| !e.is_empty()).unwrap_or("(no env id)"),
                        job["type"].as_str().unwrap_or("?"),
                        job["componentId"].as_str().or(job["writerId"].as_str()).map(|c| format!(" ({c})")).unwrap_or_default(),
                        idle.as_secs()
                    ));
                }
            }
        };
        let r: Value = serde_json::from_str(&line).context("env host response")?;
        if started.elapsed().as_millis() > 1000 {
            crate::progress::log(&format!("env host: {what} took {} ms", started.elapsed().as_millis()));
        }
        match r["error"].as_str() {
            Some(e) => Err(anyhow!("{}", e.lines().take(8).collect::<Vec<_>>().join("\n"))),
            None => Ok(r),
        }
    }
}

impl EnvHost {
    /// End the running host (if any): the next job starts a fresh one.
    pub fn restart(&self) {
        if let Some(p) = self.proc.lock().unwrap().take() {
            finish(p);
        }
    }
}

impl Drop for EnvHost {
    fn drop(&mut self) {
        if let Some(p) = self.proc.lock().unwrap().take() {
            finish(p);
        }
    }
}

/// The host ended (`killed`: stopped at the idle limit) or gone: it and what it started are killed, its script removed
fn stop(mut p: Proc, killed: bool) {
    crate::children::kill_tree(&mut p.child);
    match p.child.wait() {
        Ok(status) if !killed => p.tracked.finish(&status),
        _ => p.tracked.stopped(),
    }
    crate::children::unregister_tree(p.child.id());
    let _ = std::fs::remove_file(&p.script);
    crate::children::unregister_temp_file(&p.script);
}

/// Closing stdin ends the host; one that hasn't exited after 5 s is killed.
fn finish(mut p: Proc) {
    drop(p.stdin);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match p.child.try_wait() {
            Ok(Some(status)) => {
                p.tracked.finish(&status);
                break;
            }
            Err(_) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                crate::children::kill_tree(&mut p.child);
                if let Ok(status) = p.child.wait() {
                    crate::progress::log_file("env host: didn't end within 5 s of its input closing: killed");
                    p.tracked.finish(&status);
                }
                break;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    crate::children::unregister_tree(p.child.id());
    let _ = std::fs::remove_file(&p.script);
    crate::children::unregister_temp_file(&p.script);
}

fn spawn(heartbeat: Duration, caller_dir: Option<&Path>) -> Result<Proc> {
    let node = node_binary().ok_or_else(|| anyhow!("Node.js is needed to run this env's own compiler (none found on PATH)"))?;
    let script = std::env::temp_dir().join(format!("bitx-env-host-{}-{}.cjs", std::process::id(), uuid::Uuid::new_v4().simple()));
    std::fs::write(&script, SCRIPT).context("writing the env host script")?;
    // (removed when the host ends - and when a signal ends bitx, as one always ends `start` and `watch`: each left
    // its script in the temp dir)
    crate::children::register_temp_file(&script);
    // stdout carries the protocol; whatever the env's code prints goes to stderr
    let mut cmd = node_command(&node);
    // linters loading TypeScript programs need more than Node's default heap (an explicit NODE_OPTIONS one wins)
    if !std::env::var("NODE_OPTIONS").is_ok_and(|o| o.contains("max-old-space-size")) {
        cmd.arg("--max-old-space-size=8192");
    }
    // (the workspace's links the runtime's layout left dangling: re-pointed before env code requires them; found
    // read-only - starting an env host never creates or repairs a local scope, whatever directory bitx runs in)
    // (the caller's workspace: the process's current directory's in the CLI)
    let dir = caller_dir.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok());
    if let Some(ws) = dir.and_then(|d| crate::workspace::Workspace::peek(&d)) {
        crate::install::heal_runtime_links(&ws.root);
    }
    // Bit's core aspects (`@teambit/compiler`...), always there for env code in legacy: the installed runtime's
    if let Some(nm) = crate::ui::runtime::bit_core_if_installed() {
        cmd.env("BITX_BIT_RUNTIME_NM", nm);
    }
    cmd.env("BITX_ENV_HOST_HEARTBEAT_MS", heartbeat.as_millis().to_string());
    cmd.arg(&script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // (its own process group, stopped with bitx however bitx ends - what the env's code started too)
    crate::children::own_tree(&mut cmd);
    let mut child = crate::diag::proc::spawn(&mut cmd).with_context(|| format!("starting {}", node.display()))?;
    crate::children::register_tree(&child);
    // what the env's code prints goes on to the terminal as it did, and its warnings and errors into bitx.log
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            crate::diag::host::HostLog::tee("env host", err, |bytes| {
                use std::io::Write;
                let mut e = std::io::stderr().lock();
                let _ = e.write_all(bytes);
                let _ = e.flush();
            })
        });
    }
    let tracked = crate::diag::proc::track(&cmd, child.id());
    crate::progress::debug(&format!("env host: {} (pid {})", node.display(), child.id()));
    Ok(start(child, script, tracked))
}

/// A started host's [`Proc`]: its stdout read line by line on a thread of its own
fn start(mut child: Child, script: PathBuf, tracked: crate::diag::proc::Tracked) -> Proc {
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(|l| l.ok()) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    Proc { child, script, stdin, lines, next_id: 0, tracked }
}

/// Where the Node processes bitx starts keep their compile cache (Node's `NODE_COMPILE_CACHE`): one dir per Node
/// version and flags inside it, made by Node.
pub fn node_compile_cache() -> PathBuf {
    crate::platform::bitx_dir().join("cache").join("node-compile")
}

/// A Node process to start (`node`: its binary), with Node's compile cache on: the V8 code of the modules it loads
/// (Bit's runtime, an env, TypeScript, a test runner) is kept and the next process skips compiling them, and the
/// processes it starts (test workers, bundler threads) inherit it. Node checks each entry against its file's content;
/// a Node older than 22.1 ignores the variable, and a cache the user set (or `NODE_DISABLE_COMPILE_CACHE`) wins.
pub fn node_command(node: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(node);
    if std::env::var_os("NODE_COMPILE_CACHE").is_none() {
        let dir = node_compile_cache();
        prune_compile_cache(&dir);
        cmd.env("NODE_COMPILE_CACHE", dir);
    }
    cmd
}

/// The compile cache kept small, at most once a day and in the background: entries not written for 30 days go
/// (a host script's temp path, a Node no longer used; a live entry is just written again), and the dirs they empty.
fn prune_compile_cache(dir: &std::path::Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let dir = dir.to_path_buf();
    ONCE.call_once(|| {
        let stamp = dir.join(".pruned");
        let age = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age(&stamp).is_some_and(|a| a < DAY) || !dir.is_dir() {
            return;
        }
        std::thread::spawn(move || {
            let _ = std::fs::write(&stamp, "");
            for version in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
                for entry in std::fs::read_dir(version.path()).into_iter().flatten().flatten() {
                    if age(&entry.path()).is_some_and(|a| a > 30 * DAY) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
                // (only when empty)
                let _ = std::fs::remove_dir(version.path());
            }
        });
    });
}

/// The workspace's `node_modules/@teambit/*` links out of the workspace whose target is gone: a Bit install another
/// tool linked Bit's core aspects from (legacy's global install, how older installs linked them) that isn't on this
/// machine, or a workspace that came from another one. Envs importing those aspects then fail to load (`Cannot find
/// package '@teambit/generator'`); `bitx install` replaces them with links into bitx's runtime. Only the links are
/// read, wherever they point. Their names, sorted.
pub fn dangling_global_bit_links(root: &Path) -> Vec<String> {
    let nm = root.join("node_modules");
    let Ok(rd) = std::fs::read_dir(nm.join("@teambit")) else { return Vec::new() };
    let outside = |t: &Path| t.is_absolute() && !t.starts_with(&nm) && !t.starts_with(root);
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| std::fs::read_link(e.path()).is_ok_and(|t| outside(&t)) && !e.path().exists())
        .map(|e| format!("@teambit/{}", e.file_name().to_string_lossy()))
        .collect();
    out.sort();
    out
}

/// `node` on PATH (`node.exe` on Windows)
pub fn node_binary() -> Option<PathBuf> {
    crate::platform::which("node")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// a stand-in host (`sh -c <script>`) for `call`, silent for at most `idle`
    fn stand_in(script: &str, idle: Duration) -> EnvHost {
        let path = std::env::temp_dir().join(format!("bitx-env-host-standin-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, "").unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let child = cmd.spawn().unwrap();
        let tracked = crate::diag::proc::track(&cmd, child.id());
        EnvHost { proc: Mutex::new(Some(start(child, path, tracked))), idle: Some(idle), caller_dir: None }
    }

    /// the stand-in's script file
    fn script_of(host: &EnvHost) -> PathBuf {
        host.proc.lock().unwrap().as_ref().unwrap().script.clone()
    }

    /// a host that exits mid-request: the request fails, and its script file goes with it
    #[test]
    fn a_host_that_exits_leaves_no_script() {
        let host = stand_in("read line; exit 3", Duration::from_secs(30));
        let script = script_of(&host);
        assert!(script.exists());
        let e = host.call(serde_json::json!({ "type": "env-compile", "envId": "acme.envs/gone" })).unwrap_err().to_string();
        assert!(e.contains("exited"), "{e}");
        assert!(!script.exists(), "{}", script.display());
    }

    /// a host that takes a request and never answers, nor says it's alive: stopped at the idle limit, the error
    /// naming the env and the request; the next request starts a fresh host
    #[test]
    fn a_host_that_never_answers_is_stopped() {
        let host = stand_in("read line; exec sleep 600", Duration::from_secs(1));
        let pid = host.proc.lock().unwrap().as_ref().unwrap().child.id();
        let started = std::time::Instant::now();
        let e = host.call(serde_json::json!({ "type": "env-compile", "envId": "acme.envs/stuck", "componentId": "acme.ui/button" })).unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert!(e.contains("acme.envs/stuck") && e.contains("env-compile") && e.contains("acme.ui/button") && e.contains("BITX_ENV_HOST_TIMEOUT"), "{e}");
        assert!(host.proc.lock().unwrap().is_none());
        // (killed and reaped: no such process anymore)
        assert_ne!(unsafe { libc::kill(pid as i32, 0) }, 0);
    }

    /// a request longer than the idle limit, the host saying it's alive all along, isn't cut
    #[test]
    fn a_long_request_that_shows_life_is_waited_for() {
        let script = r#"read line; for i in 1 2 3 4 5 6; do echo '{"alive":1}'; sleep 0.5; done; echo '{"id":1,"ok":true}'; read line"#;
        let host = stand_in(script, Duration::from_secs(1));
        let r = host.call(serde_json::json!({ "type": "env-compile", "envId": "acme.envs/slow" })).unwrap();
        assert_eq!(r["ok"], true);
    }

    /// An env's Babel compiler whose build task's base (`@teambit/compilation.compiler-task`) requires a Bit core aspect
    /// that isn't linked (an import's install on a machine without Bit's runtime): the compiler still loads and
    /// transpiles. A missing package that isn't a core aspect still fails the compile.
    #[test]
    fn a_compiler_whose_task_needs_an_unlinked_core_aspect_still_transpiles() {
        let base = std::env::temp_dir().join(format!("bitx-env-host-core-aspect-{}", uuid::Uuid::new_v4().simple()));
        let env = base.join("env");
        let write = |rel: &str, text: &str| {
            let p = base.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let task = |missing: &str| {
            write("env/node_modules/@teambit/compilation.compiler-task/package.json", r#"{ "name": "@teambit/compilation.compiler-task", "main": "dist/index.js" }"#);
            write("env/node_modules/@teambit/compilation.compiler-task/dist/index.js", &format!("require('{missing}');\nexports.CompilerTask = class {{}};\n"));
        };
        write("env/package.json", r#"{ "name": "env" }"#);
        write("env/node_modules/@teambit/compilation.babel-compiler/package.json", r#"{ "name": "@teambit/compilation.babel-compiler", "main": "dist/index.js" }"#);
        // (as the real package: the compiler, then its task on compiler-task)
        write("env/node_modules/@teambit/compilation.babel-compiler/dist/index.js", "exports.BabelCompiler = require('./babel-compiler').BabelCompiler;\nexports.BabelTask = require('./babel-task').BabelTask;\n");
        write("env/node_modules/@teambit/compilation.babel-compiler/dist/babel-task.js", "const { CompilerTask } = require('@teambit/compilation.compiler-task');\nexports.BabelTask = { create: () => CompilerTask.from({}) };\n");
        write(
            "env/node_modules/@teambit/compilation.babel-compiler/dist/babel-compiler.js",
            "exports.BabelCompiler = class { static create() { return new this(); } isFileSupported() { return true; } transpileFile(c, o) { return [{ outputText: c.toUpperCase(), outputPath: o.filePath.replace(/\\.ts$/, '.js') }]; } };\n",
        );
        let job = || serde_json::json!({ "type": "babel", "envDir": env, "babelConfig": base.join("babel.config.js"), "file": "a.ts", "componentDir": base, "content": "export const a = 1;" });
        // (a core aspect no Bit runtime has either: the same with or without one on this machine)
        task("@teambit/bitx-no-such-core-aspect");
        let r = EnvHost::new().call(job()).unwrap();
        assert_eq!(r["outputs"][0]["path"], "a.js", "{r}");
        assert_eq!(r["outputs"][0]["text"], "EXPORT CONST A = 1;", "{r}");
        task("@teambit/toolbox.no-such-package");
        let e = EnvHost::new().call(job()).unwrap_err().to_string();
        assert!(e.contains("@teambit/toolbox.no-such-package"), "{e}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn core_aspect_links_into_a_missing_bit_install_are_found() {
        let base = std::env::temp_dir().join(format!("bitx-global-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ws");
        let teambit = root.join("node_modules/@teambit");
        std::fs::create_dir_all(&teambit).unwrap();
        let global = base.join("home/.global-bit/node_modules/@teambit");
        std::fs::create_dir_all(global.join("harmony")).unwrap();
        // one into an install that's there, two into where nothing is (one into another tool's dir), one link in the
        // workspace that's gone (an install's own business, not a missing Bit install)
        std::os::unix::fs::symlink(global.join("harmony"), teambit.join("harmony")).unwrap();
        std::os::unix::fs::symlink(global.join("generator"), teambit.join("generator")).unwrap();
        std::os::unix::fs::symlink(base.join("home/.bvm/links/bit/node_modules/@teambit/cli"), teambit.join("cli")).unwrap();
        std::os::unix::fs::symlink(root.join("node_modules/.pnpm/x/node_modules/@teambit/y"), teambit.join("y")).unwrap();
        assert_eq!(dangling_global_bit_links(&root), vec!["@teambit/cli".to_string(), "@teambit/generator".to_string()]);
        assert!(dangling_global_bit_links(&root.join("nothing-here")).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }
}
