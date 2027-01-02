//! The e2e harness, shared by every e2e crate (bitx-e2e names it `common`: each tests/<area>.rs has
//! `use crate::common;`; an area's own crate, crates/e2e/<area>, depends on it): each case gets its own directory with a private
//! `HOME`, a workspace and, when it needs one, scope directories as remotes (`file://`). It runs the bitx binary
//! named by `BITX_E2E_BIN`. bitx's package store and Bit runtime are linked in from the real `~/.bitx`, so a case
//! never downloads Bit. Cases assert on behavior (state read back as JSON, files, exit codes), not on output
//! wording. Scenarios follow Bit's own e2e suite (`e2e/**/*.e2e.ts`), as ported in teambit/bit#10813
//! (`native/cli/tests/e2e`).
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

pub use serde_json::{json, Value};

mod deps_cache;
mod registry_proxy;
mod serve;
mod standins;
#[allow(unused_imports)]
pub use deps_cache::*;
#[allow(unused_imports)]
pub use registry_proxy::registry_proxy;
#[allow(unused_imports)]
pub use serve::*;
#[allow(unused_imports)]
pub use standins::*;

pub const FOO_FIXTURE: &str = "module.exports = function foo() { return 'got foo'; }";

/// One workspace of a case. The first one owns the case directory (`root`): `home/`, its workspace `ws/`, remotes.
pub struct Helper {
    pub root: PathBuf,
    pub ws: PathBuf,
    owned: bool,
    /// what lives as long as the case (servers it started: `keep`)
    kept: std::sync::Mutex<Vec<Box<dyn std::any::Any + Send>>>,
}

/// One `bit` run.
pub struct Run {
    pub out: String,
    pub ok: bool,
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// The cases (by their directory) that reach the real registries, not the suite's caching proxy (`real_registry`).
static REAL_REGISTRY: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Whether bit.cloud is off for the suite (`BITX_BIT_CLOUD=off`, as CI runs it).
fn suite_bit_cloud_off() -> bool {
    std::env::var("BITX_BIT_CLOUD").is_ok_and(|v| v == "off")
}

/// The workspaces of this test process's live cases ([`settle_all`] waits on each).
static LIVE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Wait until bitx's detached background work (`refresh-heads` after a switch, `__complete-fetch` after a lane
/// import, `__api-types-refresh` after a status) no longer writes the workspace `ws`: it holds
/// `.bit/.bitx-background.lock` (the API verdicts' refresh `.bit/.bitx-api-refresh.lock`) while it runs, which
/// bitx's own commands wait on the same way. Before copying or removing a workspace, which bitx doesn't see.
pub fn wait_for_background(ws: &Path) {
    for lock in [ws.join(".bit").join(".bitx-background.lock"), ws.join(".bit").join(".bitx-api-refresh.lock")] {
        let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(&lock) else { continue };
        let started = std::time::Instant::now();
        while let Err(fs::TryLockError::WouldBlock) = f.try_lock() {
            assert!(started.elapsed() < std::time::Duration::from_secs(120), "bitx background work in {} still running after 2 minutes", ws.display());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// `cp -a src dst` (`dst` new) without bitx's lock files (`.bitx-*.lock`, in a scope directory: `src` itself or any
/// `.bit` in it): a copy never reads a lock some bitx process still holds - Windows locks are mandatory, so `cp`
/// fails on one - and a copy of a held lock means nothing anyway.
pub fn copy_dir_skipping_locks(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {}: {e}", dst.display()));
    let mut entries: Vec<_> = fs::read_dir(src).unwrap_or_else(|e| panic!("read {}: {e}", src.display())).map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let n = name.to_string_lossy();
        if n.starts_with(".bitx-") && n.ends_with(".lock") {
            continue;
        }
        let (from, to) = (e.path(), dst.join(&name));
        if n == ".bit" && e.file_type().unwrap().is_dir() {
            copy_dir_skipping_locks(&from, &to);
            continue;
        }
        let ok = Command::new(posix_tool("cp")).arg("-a").arg(&from).arg(&to).status().unwrap().success();
        assert!(ok, "cp -a {}", from.display());
    }
}

/// `fs::remove_dir_all`, tried again for up to 10 s while a file in it is in use: Windows doesn't delete a file
/// another process has open (os error 32), and a process that just ended, or the antivirus scanning what was just
/// written, can hold one a moment longer.
pub fn remove_dir_all_retrying(p: &Path) -> std::io::Result<()> {
    let started = std::time::Instant::now();
    loop {
        match fs::remove_dir_all(p) {
            Err(e) if e.raw_os_error() == Some(32) && started.elapsed() < std::time::Duration::from_secs(10) => std::thread::sleep(std::time::Duration::from_millis(100)),
            r => return r,
        }
    }
}

/// [`wait_for_background`] for every live case's workspaces in this test process (for helpers that get none).
pub fn settle_all() {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for ws in live {
        wait_for_background(&ws);
    }
}

/// `std::os::unix::fs::symlink`, portable: on Windows a directory or file symlink by what `src` points at (relative
/// to `dst`'s directory, as the link resolves it), which needs Developer Mode or admin.
pub fn symlink(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> std::io::Result<()> {
    let (src, dst) = (src.as_ref(), dst.as_ref());
    #[cfg(unix)]
    return std::os::unix::fs::symlink(src, dst);
    #[cfg(windows)]
    {
        // a relative target with '/' in it doesn't resolve on Windows: its separators are the platform's
        let src = PathBuf::from(src.to_string_lossy().replace('/', "\\"));
        let target = if src.is_absolute() { src.clone() } else { dst.parent().unwrap_or(Path::new(".")).join(&src) };
        if target.is_dir() { std::os::windows::fs::symlink_dir(&src, dst) } else { std::os::windows::fs::symlink_file(&src, dst) }
    }
}

/// chmod 755 (a script run as a command); nothing on Windows, where sh runs it by its shebang.
pub fn make_executable(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = p;
}

/// The POSIX shell for a case's shell lines: `/bin/sh`; on Windows Git's (see [`posix_tool`]).
pub fn sh_program() -> PathBuf {
    if cfg!(not(windows)) {
        return PathBuf::from("/bin/sh");
    }
    posix_tool("sh")
}

/// A POSIX command-line tool a case runs (`cp`, `sh`, `openssl`, `sha1sum`): from PATH; on Windows Git's
/// (`<Git>/usr/bin/<name>.exe`, beside the `git` the cases run anyway), whatever shell runs the tests.
pub fn posix_tool(name: &str) -> PathBuf {
    if cfg!(windows) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            if dir.join("git.exe").is_file() {
                // <Git>/cmd or <Git>/mingw64/bin
                for root in dir.ancestors().skip(1).take(2) {
                    let tool = root.join("usr").join("bin").join(format!("{name}.exe"));
                    if tool.is_file() {
                        return tool;
                    }
                }
            }
        }
    }
    PathBuf::from(name)
}

/// A Node package manager's command (`npm`, `npx`, `pnpm`, `yarn`): on Windows its `.cmd` shim, which a process
/// started without a shell only finds by its full name.
pub fn node_tool(name: &str) -> String {
    if cfg!(windows) { format!("{name}.cmd") } else { name.to_string() }
}

/// Python 3: `python3`; on Windows the `py -3` launcher (there `python3` is only the Microsoft Store's stub).
pub fn python() -> Command {
    if cfg!(windows) {
        let mut c = Command::new("py");
        c.arg("-3");
        c
    } else {
        Command::new("python3")
    }
}

/// The Python bitx runs a project's tests with when there's no venv (its system_python): `python` on Windows - which
/// may be another install than `py -3`'s (a runner's PATH Python 3.12, `py -3` a newer one) - `python3` elsewhere.
pub fn bitx_python() -> Command {
    Command::new(if cfg!(windows) { "python" } else { "python3" })
}

/// An interpreter on PATH of another minor version than the default Python's (as bitx takes it): its `3.11`, the default's
/// `3.13`; None when the machine has only one. As bitx finds them: `python3.N`, `python3`, `python` (`.exe` on
/// Windows) - CI's second Python is a whole install (its `python.exe` on Windows) at PATH's end.
pub fn other_python() -> Option<(String, String)> {
    let minor = |cmd: &mut Command| -> Option<String> {
        let out = cmd.arg("--version").output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        let v = text.split_whitespace().nth(1)?;
        let mut parts = v.split('.');
        Some(format!("{}.{}", parts.next()?, parts.next()?)).filter(|m| m.starts_with("3."))
    };
    let default = minor(&mut bitx_python()).or_else(|| minor(&mut python()))?;
    let mut others: Vec<String> = Vec::new();
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let stem = if cfg!(windows) { name.strip_suffix(".exe").unwrap_or("") } else { name.as_str() };
            let versioned = stem.strip_prefix("python3.").is_some_and(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit()));
            if versioned || stem == "python3" || stem == "python" {
                if let Some(m) = minor(&mut Command::new(e.path())).filter(|m| *m != default && !others.contains(m)) {
                    others.push(m);
                }
            }
        }
    }
    let key = |m: &str| m.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    others.sort_by_key(|m| key(m));
    others.pop().map(|m| (m, default))
}

/// Whether every case has to run (`CI` or `BITX_E2E_REQUIRE_TOOLS` set, not `0` / `false`): a missing tool fails
/// the case ([`require`]) instead of skipping it.
pub fn tools_required() -> bool {
    ["CI", "BITX_E2E_REQUIRE_TOOLS"].iter().any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty() && v != "0" && v != "false"))
}

/// Whether a case (or a part of one) that needs `tool` runs: `present`, it does. Missing, it fails the case when
/// [`tools_required`] - a passing case's stderr isn't shown, so a skip there would pass unseen - unless `tool` is
/// one of `BITX_E2E_SKIP_TOOLS` (comma-separated: what a runner may lack); else a loud banner, and false.
pub fn require(tool: &str, present: bool) -> bool {
    require_with(tool, present, "")
}

/// [`require`], with what was seen (a failed command's output) in the banner or the failure.
pub fn require_with(tool: &str, present: bool, detail: &str) -> bool {
    if present {
        if tool == "mvn" {
            hold_maven_lock();
        }
        return true;
    }
    let listed = std::env::var("BITX_E2E_SKIP_TOOLS").unwrap_or_default().split(',').any(|t| t.trim() == tool);
    let detail = if detail.trim().is_empty() { String::new() } else { format!("\n{}", detail.trim_end()) };
    if tools_required() && !listed {
        panic!("no {tool} on this machine, and CI / BITX_E2E_REQUIRE_TOOLS is set: the case would pass without running. Install {tool}, or add `{tool}` to BITX_E2E_SKIP_TOOLS (comma-separated) where it's missing on purpose{detail}");
    }
    eprintln!("\n*** SKIPPED: no {tool} on this machine - this case (or part of it) did NOT run ***{detail}\n");
    false
}

/// Taken for the rest of the case by the first [`require`] of `mvn` that finds it: two cases at once resolving the same
/// artifact into the machine's own `~/.m2` collide on Windows (on its `*.lastUpdated`, or with named file locks on
/// Maven's own `.locks` file) and one Maven gives up - so the cases that run Maven take turns. (Held in the case's
/// thread, which ends with it; a case running on the main thread - `--test-threads 1` - keeps holding it, harmlessly.)
fn hold_maven_lock() {
    use std::cell::RefCell;
    use std::sync::{Mutex, MutexGuard};
    static LOCK: Mutex<()> = Mutex::new(());
    thread_local!(static HELD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) });
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_none() {
            *held = Some(LOCK.lock().unwrap_or_else(|p| p.into_inner()));
        }
    });
}

/// `name` as a program to run: on Windows its `.cmd` / `.bat` shim when there's no `.exe` (`mvn.cmd`,
/// `gradle.bat`), which a process started without a shell only finds by its full name.
pub fn tool(name: &str) -> Command {
    if cfg!(windows) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            if dir.join(format!("{name}.exe")).is_file() {
                break;
            }
            for ext in ["cmd", "bat"] {
                let shim = dir.join(format!("{name}.{ext}"));
                if shim.is_file() {
                    return Command::new(shim);
                }
            }
        }
    }
    Command::new(name)
}

/// PATH without the directories holding any of `names` (a Windows `.exe` / `.cmd` / `.bat` too): a command run as
/// on a machine without them. (What else such a directory holds goes too: a case's tools stay elsewhere.)
pub fn path_without(names: &[&str]) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let holds = |d: &Path| names.iter().any(|n| ["", ".exe", ".cmd", ".bat"].iter().any(|e| d.join(format!("{n}{e}")).is_file()));
    let kept: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| !holds(d)).collect();
    std::env::join_paths(kept).unwrap().to_string_lossy().into_owned()
}

/// Whether `cmd` runs and succeeds.
pub fn succeeds(cmd: &mut Command) -> bool {
    cmd.stdin(std::process::Stdio::null()).output().is_ok_and(|o| o.status.success())
}

/// Whether `name --version` runs ([`tool`]: a Windows `.cmd` / `.bat` too).
pub fn has(name: &str) -> bool {
    succeeds(tool(name).arg("--version"))
}

/// Whether Python 3 runs ([`python`]: `py -3` on Windows, where `python3` is the Store's stub).
pub fn has_python() -> bool {
    succeeds(python().arg("--version"))
}

/// A program printing the SHA-1 of its stdin (`<hex>  -`): `shasum`, which macOS has; `sha1sum` from Git on
/// Windows, which has no `shasum`.
pub fn sha1_tool() -> PathBuf {
    if cfg!(windows) { posix_tool("sha1sum") } else { PathBuf::from("shasum") }
}

/// Remove the link at `p` itself, never what it points at (the harness's link to the real `~/.bitx/store`, say):
/// on Windows a directory link (a junction) goes with `remove_dir`, which `remove_file` refuses. Absent: nothing.
pub fn unlink(p: &Path) {
    if fs::remove_file(p).is_err() && fs::symlink_metadata(p).is_ok() {
        // (a real directory with files in it: remove_dir fails, and it stays)
        let _ = fs::remove_dir(p);
    }
}

/// A path as a shell line spells it: with forward slashes (Git's sh on Windows takes `C:/…`, and reads the
/// backslashes of `C:\…` as escapes).
pub fn shell_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// How long one bitx command of a case may run (`Helper::run`): `BITX_E2E_COMMAND_TIMEOUT` seconds (`0`: no limit),
/// else 20 minutes - far past any command's normal time, even on CI's Windows runners. A command that hangs fails its
/// case with what it printed, instead of holding its test file (and the CI shard running it) until the job's limit.
pub fn command_timeout() -> Option<std::time::Duration> {
    let secs = std::env::var("BITX_E2E_COMMAND_TIMEOUT").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(20 * 60);
    (secs > 0).then(|| std::time::Duration::from_secs(secs))
}

/// `cmd.output()` (stdin from nowhere, stdout and stderr read whole), bounded by `limit`: past it the command `bit
/// <line>` is killed - its process tree on Windows, where a killed process's children live on, holding its pipes - and
/// the case fails with the output it had so far.
pub fn output_within(mut cmd: Command, line: &str, limit: Option<std::time::Duration>) -> Output {
    use std::io::Read;
    use std::sync::{mpsc, Arc, Mutex};
    let Some(limit) = limit else { return cmd.output().unwrap() };
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let (done, ended) = mpsc::channel::<()>();
    // (each pipe read to its end on a thread of its own, into a buffer the case can still read when it's never closed)
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (into, done) = (buf.clone(), done.clone());
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut chunk = [0u8; 8192];
                while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                    into.lock().unwrap().extend_from_slice(&chunk[..n]);
                }
            }
            let _ = done.send(());
        });
        buf
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    drop(done);
    let deadline = std::time::Instant::now() + limit;
    let mut open = 2;
    while open > 0 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match ended.recv_timeout(left) {
            Ok(()) => open -= 1,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                #[cfg(windows)]
                let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
                let _ = child.kill();
                let _ = child.wait();
                // (what the readers got by now: a pipe a leftover process holds never ends)
                std::thread::sleep(std::time::Duration::from_millis(500));
                let out = format!("{}{}", String::from_utf8_lossy(&stdout.lock().unwrap()), String::from_utf8_lossy(&stderr.lock().unwrap()));
                panic!("`bit {line}` still running after {}s (BITX_E2E_COMMAND_TIMEOUT): stopped. Its output so far:\n{}", limit.as_secs(), strip_ansi(&out));
            }
        }
    }
    let status = child.wait().unwrap();
    let take = |b: Arc<Mutex<Vec<u8>>>| std::mem::take(&mut *b.lock().unwrap());
    Output { status, stdout: take(stdout), stderr: take(stderr) }
}

/// Whether Jest's output `out` has the result line `line` (`✓ name` / `✕ name`): on Windows Jest prints its fallback
/// glyphs, `√` and `×`.
pub fn jest_has(out: &str, line: &str) -> bool {
    out.contains(line) || out.contains(&line.replace('✓', "√").replace('✕', "×"))
}

/// Bit's runtime never prefetched by an install (`BITX_RUNTIME=lazy`): the cases set CI=1, where an install would
/// install it in the foreground, and elsewhere one would start a detached install - each case gets what it ran, and
/// nothing outlives it. Set for every bitx a case starts (a case testing the prefetch overrides it with `run_with`);
/// for the bitx processes a case spawns itself, too, through the test process's environment.
pub fn lazy_runtime_by_default() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("BITX_RUNTIME").is_none() {
            std::env::set_var("BITX_RUNTIME", "lazy");
        }
    });
}

/// The bitx binary under test: `BITX_E2E_BIN`.
/// The npm configuration and proxies of the machine running the suite never reach a case: no `npm_config_*` /
/// `pnpm_config_*` or proxy variables (setup-node's `NPM_CONFIG_USERCONFIG`, a developer's `HTTPS_PROXY`), and npm's
/// global config read from the case's home (a Homebrew or nvm one would route a case's installs elsewhere). A case
/// that needs one passes it.
pub fn isolate_npm_config(c: &mut Command, home: &Path) {
    const KEYS: [&str; 8] = ["https_proxy", "http_proxy", "proxy", "all_proxy", "no_proxy", "node_extra_ca_certs", "xdg_config_home", "prefix"];
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        let l = k.to_lowercase();
        if l.starts_with("npm_config_") || l.starts_with("pnpm_config_") || KEYS.contains(&l.as_str()) {
            c.env_remove(&k);
        }
    }
    c.env("NPM_CONFIG_GLOBALCONFIG", home.join(".npm-globalconfig"));
}

/// The binary under test, run as `bitx`: it spells the commands its output suggests with the name it runs as, and the
/// cases expect `bitx`. BITX_E2E_BIN itself when it's named bitx; else (cargo builds it as `bit`) a `bitx` link to it,
/// one per test process: a symlink in the temp directory, on Windows a hard link next to it (same volume, no copy).
pub fn bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let real = PathBuf::from(std::env::var("BITX_E2E_BIN").expect("BITX_E2E_BIN: the bitx binary to test"));
        if real.file_stem().is_some_and(|s| s == "bitx") {
            return real;
        }
        let Ok(real) = fs::canonicalize(&real) else { return real };
        #[cfg(windows)]
        let dir = real.parent().unwrap_or(Path::new(".")).join(format!("as-bitx-{}", std::process::id()));
        #[cfg(not(windows))]
        let dir = std::env::temp_dir().join(format!("bitx-e2e-bin-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let link = dir.join(if cfg!(windows) { "bitx.exe" } else { "bitx" });
        let _ = fs::remove_file(&link);
        #[cfg(windows)]
        fs::hard_link(&real, &link).or_else(|_| fs::copy(&real, &link).map(|_| ())).unwrap();
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        link
    })
    .clone()
}

/// The binary under test by its own path (named `bit` when cargo built it), not linked as `bitx`.
#[allow(dead_code)]
pub fn real_bin() -> PathBuf {
    PathBuf::from(std::env::var("BITX_E2E_BIN").expect("BITX_E2E_BIN: the bitx binary to test"))
}

/// The machine's Rust toolchain for a case's isolated HOME: rustup and cargo look under `$HOME/.rustup` and
/// `$HOME/.cargo` unless told otherwise, so a case running cargo (a crate's build) points them at the real ones.
#[allow(dead_code)]
pub fn toolchain_env() -> Vec<(&'static str, PathBuf)> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let of = |k: &str, dir: &str| std::env::var_os(k).map(PathBuf::from).unwrap_or_else(|| home.join(dir));
    vec![("RUSTUP_HOME", of("RUSTUP_HOME", ".rustup")), ("CARGO_HOME", of("CARGO_HOME", ".cargo"))]
}

impl Helper {
    /// A fresh case with an initialized workspace (`.bitmap`, default scope `my-scope`).
    pub fn new() -> Self {
        Self::new_with_scope("my-scope")
    }

    /// A fresh case with an initialized workspace whose default scope is `scope`.
    pub fn new_with_scope(scope: &str) -> Self {
        lazy_runtime_by_default();
        // a directory no case uses: Windows reuses process ids, and an earlier test binary's case under this one's id
        // can outlive its removal (a file still open in it) - the next name, rather than a case on top of its files
        let root = loop {
            let root = std::env::temp_dir().join(format!("bitx-e2e-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            let _ = fs::remove_dir_all(&root);
            if !root.exists() {
                break root;
            }
        };
        let home = root.join("home");
        fs::create_dir_all(home.join(".bitx")).unwrap();
        let real = PathBuf::from(std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).expect("HOME")).join(".bitx");
        if real.join("store").exists() {
            symlink(&real.join("store"), &home.join(".bitx").join("store")).unwrap();
        }
        // the runtime's existing installs are linked one by one, never the runtime directory itself: a case that
        // installs a runtime the user doesn't have (a new default preview version) installs it into its own HOME,
        // not half-way into the user's ~/.bitx/runtime
        if let Ok(rd) = fs::read_dir(real.join("runtime")) {
            fs::create_dir_all(home.join(".bitx/runtime")).unwrap();
            for e in rd.flatten() {
                symlink(&e.path(), &home.join(".bitx/runtime").join(e.file_name())).unwrap();
            }
        }
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(ws.clone());
        let h = Helper { root, ws, owned: true, kept: Default::default() };
        h.bit(&format!("init --bitmap --default-scope {scope}"));
        h.disable_missing_manually_configured_packages_issue();
        h
    }

    /// Legacy's e2e workspaces (`reInitWorkspace`) ignore MissingManuallyConfiguredPackages: the default env's forced
    /// packages (`@types/jest`, `@types/node`) aren't installed in a case's workspace. workspace.jsonc's
    /// `teambit.component/issues` `ignoreIssues`, as `workspaceJsonc.disableMissingManuallyConfiguredPackagesIssue()`.
    pub fn disable_missing_manually_configured_packages_issue(&self) {
        let p = self.ws.join("workspace.jsonc");
        let Ok(text) = fs::read_to_string(&p) else { return };
        if text.contains("teambit.component/issues") {
            return;
        }
        let Some(i) = text.find('{') else { return };
        let entry = "\n  \"teambit.component/issues\": { \"ignoreIssues\": [\"MissingManuallyConfiguredPackages\"] },";
        fs::write(&p, format!("{}{entry}{}", &text[..=i], &text[i + 1..])).unwrap();
    }

    /// A workspace whose default scope is the remote `remote` (a scope directory, created), so exports land there.
    pub fn with_remote(remote: &str) -> Self {
        let h = Self::new_with_scope(remote);
        h.remote(remote);
        h
    }

    /// A second, fresh workspace in this case (`name`), sharing its HOME and connected to its remotes: e.g. to import
    /// what the first one exported.
    pub fn another_workspace(&self, name: &str, default_scope: &str) -> Helper {
        let ws = self.root.join(name);
        fs::create_dir_all(&ws).unwrap();
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(ws.clone());
        let h = Helper { root: self.root.clone(), ws, owned: false, kept: Default::default() };
        h.bit(&format!("init --bitmap --default-scope {default_scope}"));
        h.disable_missing_manually_configured_packages_issue();
        for e in fs::read_dir(&self.root).unwrap().flatten() {
            let p = e.path();
            if p.join("objects").is_dir() && p.join("scope.json").is_file() && !p.join(".bit").exists() {
                h.connect(&e.file_name().to_string_lossy(), &p);
            }
        }
        h
    }

    /// This workspace moved to `name` in the case directory (a renamed project folder): the workspace there, sharing
    /// this case's HOME and remotes.
    pub fn move_to(&self, name: &str) -> Helper {
        self.settle();
        let ws = self.root.join(name);
        fs::rename(&self.ws, &ws).unwrap();
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(ws.clone());
        Helper { root: self.root.clone(), ws, owned: false, kept: Default::default() }
    }

    /// Wait for bitx's background work in this workspace ([`wait_for_background`]).
    pub fn settle(&self) {
        wait_for_background(&self.ws);
    }

    /// `bit status` outside CI - the API verdicts the cache lacks judged by the workspace's TypeScript in the background
    /// (`__api-types-refresh`) - and that judging waited for: the next status shows TypeScript's verdicts. (In CI, as
    /// the cases run, status shows syntax's and judges nothing.)
    pub fn judge_status_api(&self) -> Run {
        let Output { status, stdout, stderr } = self.command("status --log").env_remove("CI").output().unwrap();
        let r = Run { out: strip_ansi(&format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr))), ok: status.success() };
        assert!(r.ok, "{}", r.out);
        self.settle();
        r
    }

    /// Keep `v` (a server) running until the case ends.
    pub fn keep<T: Send + 'static>(&self, v: T) {
        self.kept.lock().unwrap().push(Box::new(v));
    }

    /// A bare scope as the remote `name` (`bitx init --bare <name>`, as legacy's e2e does with `bit init --bare`),
    /// connected to this workspace (`file://` in its scope.json): export goes there, import and fetch read from it.
    /// Created on first use.
    pub fn remote(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        if !dir.exists() {
            fs::create_dir_all(&dir).unwrap();
            let out = Command::new(bin()).current_dir(&dir).args(["init", "--bare", name]).env("HOME", self.root.join("home")).env("USERPROFILE", self.root.join("home")).env("LOCALAPPDATA", self.root.join("home").join("AppData").join("Local")).env("CI", "1").output().unwrap();
            assert!(out.status.success(), "bit init --bare {name} failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        }
        self.connect(name, &dir);
        dir
    }

    /// Point this workspace's scope.json at the scope directory `dir` as the remote `name`.
    pub fn connect(&self, name: &str, dir: &Path) {
        let p = self.ws.join(".bit").join("scope.json");
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        v["remotes"][name] = Value::String(format!("file://{}", dir.display()));
        fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    }

    /// The `Command` that runs `bit <line>` in the case's workspace and environment: stdout and stderr apart.
    pub fn command(&self, line: &str) -> Command {
        let mut c = Command::new(bin());
        c.current_dir(&self.ws)
            .args(split(line).into_iter().flat_map(|a| self.glob(a)))
            .env("HOME", self.root.join("home")).env("USERPROFILE", self.root.join("home")).env("LOCALAPPDATA", self.root.join("home").join("AppData").join("Local"))
            .env("CI", "1")
            .envs(toolchain_env())
            .env("BITX_RUNTIME", "lazy")
            // snaps record dependency graphs (opt-in in bitx): the cases cover them; one checks the default
            .env("BITX_DEPS_GRAPH", "1")
            // an install plan that breaks its invariants (a package without a dependency it declares) fails the case
            .env("BITX_STRICT_PLAN", "1")
            // a Version bit.cloud would refuse to store, about to be written by any command, fails the case (recorded
            // for `Drop` too: whatever the command was expected to do)
            .env("BITX_STRICT_VERSIONS", "1")
            .env("BITX_STRICT_VERSIONS_LOG", self.root.join(INVALID_VERSIONS_LOG))
            // (the case running it - the test's name - for bitx's debug records: `scripts/api-verdict-diff.sh`)
            .env("BITX_E2E_CASE", std::thread::current().name().unwrap_or_default())
            .env_remove("BITX_DEBUG")
            // run as bitx (`bin()`), whatever name a shim passed down to the suite
            .env_remove("BITX_INVOKED_AS");
        // the machine's own bit.cloud token and CI identity never reach a case (one that needs them passes them)
        for k in ["BIT_CLOUD_TOKEN", "BIT_CONFIG_USER_TOKEN", "BIT_CLOUD_ID_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_URL", "ACTIONS_ID_TOKEN_REQUEST_TOKEN"] {
            c.env_remove(k);
        }
        // the CI the suite itself runs in doesn't change bitx's output format (a case sets one with `run_with`)
        for k in ["GITHUB_ACTIONS", "GITHUB_STEP_SUMMARY", "GITLAB_CI", "TF_BUILD", "TEAMCITY_VERSION", "BUILDKITE", "BITBUCKET_BUILD_NUMBER", "CIRCLECI", "JENKINS_URL", "BITX_CI_FORMAT", "FORCE_COLOR"] {
            c.env_remove(k);
        }
        isolate_npm_config(&mut c, &self.root.join("home"));
        // the registries through the suite's caching proxy (see `registry_proxy`), unless the case needs the real ones
        if !REAL_REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).contains(&self.root) {
            c.envs(registry_proxy::proxy_env(suite_bit_cloud_off()));
        }
        c
    }

    /// This case's bitx reaches the real registries (npm's, bit.cloud's), not the suite's caching proxy: a case
    /// watching which hosts bitx asks.
    pub fn real_registry(&self) {
        REAL_REGISTRY.lock().unwrap_or_else(|e| e.into_inner()).push(self.root.clone());
    }

    /// `command(line)` with `env` set: bit.cloud turned off by `env` (`BITX_BIT_CLOUD=off`) takes the proxy's stand-in
    /// for bit.cloud's registry away too, unless `env` names one - with it, the stand-in would be the default registry.
    /// (A case turning bit.cloud off sets it here, not on `command`'s result.)
    pub fn command_with(&self, line: &str, env: &[(&str, &str)]) -> Command {
        let mut c = self.command(line);
        if env.iter().any(|(k, v)| *k == "BITX_BIT_CLOUD" && *v == "off") && !env.iter().any(|(k, _)| *k == "BITX_BIT_REGISTRY_URL") {
            c.env_remove("BITX_BIT_REGISTRY_URL");
        }
        c.envs(env.iter().copied());
        c
    }

    /// Run `bit <line>`; the output is stdout and stderr together, without colors.
    pub fn run(&self, line: &str) -> Run {
        let Output { status, stdout, stderr } = output_within(self.command(line), line, command_timeout());
        Run { out: strip_ansi(&format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr))), ok: status.success() }
    }

    /// `run` with extra environment variables (e.g. a registry URL override).
    pub fn run_with(&self, line: &str, env: &[(&str, &str)]) -> Run {
        let Output { status, stdout, stderr } = output_within(self.command_with(line, env), line, command_timeout());
        Run { out: strip_ansi(&format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr))), ok: status.success() }
    }

    /// Start `bit <line>` with extra environment variables, its stdout and stderr piped: a command that runs while the
    /// case does something else.
    pub fn spawn_with(&self, line: &str, env: &[(&str, &str)]) -> std::process::Child {
        self.command_with(line, env).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    }

    /// Run `bit <line>`, which must succeed.
    pub fn bit(&self, line: &str) -> String {
        let r = self.run(line);
        assert!(r.ok, "bit {line} failed:\n{}", r.out);
        r.out
    }

    /// Run `bit <line>`, which must fail; its output.
    pub fn fails(&self, line: &str) -> String {
        let r = self.run(line);
        assert!(!r.ok, "bit {line} succeeded:\n{}", r.out);
        r.out
    }

    /// `bit <line> --json`, parsed.
    pub fn json(&self, line: &str) -> Value {
        let out = self.bit(&format!("{line} --json"));
        let start = out.find(['[', '{']).unwrap_or(0);
        serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("bit {line} --json: {e}\n{out}"))
    }

    /// `bitx ide <endpoint>` with `{"args": args}` on stdin (an IDE's request): its stdout, which must be JSON only,
    /// parsed; Err: the error output of a failed call.
    pub fn ide(&self, endpoint: &str, args: Value) -> Result<Value, String> {
        use std::io::Write;
        let mut child = self
            .command(&format!("ide {endpoint}"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(serde_json::json!({ "args": args }).to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        if !out.status.success() {
            return Err(strip_ansi(&String::from_utf8_lossy(&out.stderr)));
        }
        Ok(serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("ide {endpoint}: stdout isn't JSON only ({e}):\n{}", String::from_utf8_lossy(&out.stdout))))
    }

    /// [`Helper::ide`], which must succeed.
    pub fn ide_ok(&self, endpoint: &str, args: Value) -> Value {
        self.ide(endpoint, args).unwrap_or_else(|e| panic!("ide {endpoint} failed:\n{e}"))
    }

    /// `bit list --json`: the entry of `id`.
    pub fn listed(&self, id: &str) -> Value {
        let list = self.json("list");
        list.as_array().into_iter().flatten().find(|c| c["id"] == id).cloned().unwrap_or_else(|| panic!("{id} not listed: {list}"))
    }

    /// `bit status --json`.
    pub fn status(&self) -> Value {
        self.json("status")
    }

    /// Writes into the case's own files only: a symlink on the way that leaves the case's directory (a package bitx
    /// linked from the user's real ~/.bitx/runtime or store) is replaced by a directory of the case's own, never
    /// written through - a stand-in must never land in the user's runtime.
    pub fn write(&self, relative: &str, data: &str) {
        let p = self.ws.join(relative);
        let root = fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let mut at = self.ws.clone();
        for part in Path::new(relative).components() {
            at.push(part);
            let is_link = fs::symlink_metadata(&at).map(|m| m.file_type().is_symlink()).unwrap_or(false);
            if is_link && !fs::canonicalize(&at).map(|t| t.starts_with(&root)).unwrap_or(true) {
                unlink(&at);
            }
        }
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    pub fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.ws.join(relative)).unwrap()
    }

    pub fn remove(&self, relative: &str) {
        let p = self.ws.join(relative);
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.ws.join(relative)
    }

    /// `git <args>` in the workspace, as a fixed author; panics when it fails
    pub fn git(&self, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.ws)
            .env("GIT_AUTHOR_NAME", "dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    }

    /// `.bitmap` as JSON (comment header skipped).
    pub fn bitmap(&self) -> Value {
        let s = self.read(".bitmap");
        serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap()
    }

    /// `createComponentBarFoo` + `addComponentBarFoo`: `bar/foo.js` tracked as `bar/foo`.
    pub fn bar_foo(&self) {
        self.write("bar/foo.js", FOO_FIXTURE);
        self.bit("add bar -i bar/foo");
    }

    /// `populateComponents(count)`: comp1 requires comp2 … requires compN, by package name (`@<scope>/compN`).
    pub fn populate(&self, count: usize) {
        self.populate_in("my-scope", count);
    }

    pub fn populate_in(&self, scope: &str, count: usize) {
        for i in 1..=count {
            let body = if i == count {
                format!("module.exports = () => 'comp{i}';")
            } else {
                let next = i + 1;
                format!("const comp{next} = require('@{scope}/comp{next}');\nmodule.exports = () => 'comp{i} and ' + comp{next}();")
            };
            self.write(&format!("comp{i}/index.js"), &body);
        }
        for i in 1..=count {
            self.bit(&format!("add comp{i}"));
        }
        self.bit("link");
    }

    /// A shell's glob expansion of one argument (`dir/*`: the workspace entries it matches), else the argument.
    fn glob(&self, arg: String) -> Vec<String> {
        let Some(prefix) = arg.strip_suffix("/*") else { return vec![arg] };
        let Ok(entries) = fs::read_dir(self.ws.join(prefix)) else { return vec![arg] };
        let mut out: Vec<String> = entries.flatten().map(|e| format!("{prefix}/{}", e.file_name().to_string_lossy())).collect();
        out.sort();
        out
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // the case's workspaces leave the live list; the owner waits for their background work before removing them
        let mine: Vec<PathBuf> = {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let (mine, rest) = live.drain(..).partition(|ws| if self.owned { ws.starts_with(&self.root) } else { *ws == self.ws });
            *live = rest;
            mine
        };
        for ws in &mine {
            wait_for_background(ws);
        }
        // a Version bit.cloud would refuse, written (attempted) by any of the case's commands, fails the case
        let invalid = self.owned.then(|| fs::read_to_string(self.root.join(INVALID_VERSIONS_LOG)).ok()).flatten();
        if self.owned && std::env::var_os("BITX_E2E_KEEP").is_none() {
            let _ = fs::remove_dir_all(&self.root);
        }
        if let Some(log) = invalid.filter(|_| !std::thread::panicking()) {
            panic!("bitx was about to write Versions bit.cloud would refuse to store (BITX_STRICT_VERSIONS):\n{log}");
        }
    }
}

/// Where a case's bitx records each Version it refused to write as invalid (`BITX_STRICT_VERSIONS_LOG`)
const INVALID_VERSIONS_LOG: &str = "invalid-versions.log";

/// Arguments as a shell would split them: whitespace, and double quotes around one argument.
fn split(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut has) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        args.push(cur);
    }
    args
}

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The TypeScript package the TypeScript-path cases link into a workspace: `BITX_E2E_TYPESCRIPT` (a package
/// directory), else the newest 5.x Bit's runtime installed under `$HOME/.bitx/runtime`, else under the user's own
/// `~/.bitx/runtime` (when the tests run with another `HOME`) - a 5.x first (the compiler API the worker uses), then
/// the newest other with `lib/typescript.js`. None when there's none: the case says SKIPPED
/// ([`skipped_without_typescript`]).
pub fn typescript_package() -> Option<PathBuf> {
    find_typescript(false)
}

/// [`typescript_package`], a 5.x only (`BITX_E2E_TYPESCRIPT` too): for the cases written against its compiler API.
pub fn typescript_5_package() -> Option<PathBuf> {
    find_typescript(true)
}

/// A version's numbers, compared as numbers (`5.10.1` after `5.9.3`): `typescript@5.10.1_x` → [5, 10, 1].
pub fn version_numbers(v: &str) -> Vec<u64> {
    let v = v.split(['_', '(', '+']).next().unwrap_or(v);
    let v = v.split('-').next().unwrap_or(v);
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn find_typescript(only_five: bool) -> Option<PathBuf> {
    if let Some(ts) = std::env::var_os("BITX_E2E_TYPESCRIPT").map(PathBuf::from) {
        let version = fs::read_to_string(ts.join("package.json")).ok().and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok()).and_then(|p| p["version"].as_str().map(String::from)).unwrap_or_default();
        if !ts.join("lib").join("typescript.js").is_file() {
            eprintln!("BITX_E2E_TYPESCRIPT={} has no lib/typescript.js: looking under ~/.bitx/runtime", ts.display());
        } else if only_five && !version.starts_with("5.") {
            eprintln!("BITX_E2E_TYPESCRIPT={} is TypeScript {version}, not 5.x: looking under ~/.bitx/runtime", ts.display());
        } else {
            return Some(ts);
        }
    }
    let own = Command::new("sh").arg("-c").arg("eval echo ~$(id -un)").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|h| !h.is_empty());
    for home in std::env::var("HOME").ok().into_iter().chain(own) {
        let runtime = PathBuf::from(home).join(".bitx").join("runtime");
        let (mut five, mut other): (Vec<(Vec<u64>, PathBuf)>, Vec<(Vec<u64>, PathBuf)>) = Default::default();
        for r in fs::read_dir(runtime).into_iter().flatten().flatten() {
            for e in fs::read_dir(r.path().join("node_modules").join(".pnpm")).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let ts = e.path().join("node_modules").join("typescript");
                let Some(version) = name.strip_prefix("typescript@") else { continue };
                if !ts.join("lib").join("typescript.js").is_file() {
                    continue;
                }
                let v = version_numbers(version);
                if v.first() == Some(&5) { five.push((v, ts)) } else { other.push((v, ts)) }
            }
        }
        five.sort();
        other.sort();
        if let Some((_, ts)) = five.pop().or_else(|| if only_five { None } else { other.pop() }) {
            return Some(ts);
        }
    }
    None
}

/// Says - loudly, on stderr - that a TypeScript-path case was skipped: no TypeScript was found
/// ([`typescript_package`]). With `CI` or `BITX_E2E_REQUIRE_TYPESCRIPT` set it fails the case instead: a passing
/// case's stderr isn't shown, so a skip there would pass unseen.
pub fn skipped_without_typescript(case: &str) {
    let message = format!("*** SKIPPED: {case}: no TypeScript found (BITX_E2E_TYPESCRIPT, $HOME/.bitx/runtime, ~/.bitx/runtime) - the TypeScript path did NOT run ***");
    if std::env::var_os("CI").is_some_and(|v| !v.is_empty()) || std::env::var_os("BITX_E2E_REQUIRE_TYPESCRIPT").is_some_and(|v| !v.is_empty()) {
        panic!("{message} (CI / BITX_E2E_REQUIRE_TYPESCRIPT is set: TypeScript is required)");
    }
    eprintln!("\n{message}\n");
}


/// An installed aspect registering app type `edge-host`, as `(path in the package, content)`: `@acme/edge.edge-host`
/// (component `acme.edge/edge-host@1.0.0`), its compiled dist registering the type (`getReactAppType('edge-host')` in
/// its main runtime, Babel's `_defineProperty(this, "name", 'edge-host')` in its app type).
pub fn edge_host_package_files() -> Vec<(&'static str, String)> {
    vec![
        (
            "package.json",
            json!({ "name": "@acme/edge.edge-host", "version": "1.0.0", "main": "dist/index.js", "componentId": { "scope": "acme.edge", "name": "edge-host", "version": "1.0.0" } }).to_string(),
        ),
        ("dist/index.js", "exports.EdgeHostAspect = { id: 'acme.edge/edge-host' };\n".to_string()),
        (
            "dist/edge-host.main.runtime.js",
            "\"use strict\";\nclass EdgeHostMain {\n  static async provider([react, app]) {\n    const appType = new (_edgeAppType().EdgeAppType)(react === null || react === void 0 ? void 0 : react.getReactAppType('edge-host'));\n    app.registerAppType(appType);\n  }\n}\nexports.EdgeHostMain = EdgeHostMain;\n".to_string(),
        ),
        (
            "dist/edge.app-type.js",
            "\"use strict\";\nclass EdgeAppType {\n  constructor(reactAppType) {\n    this.reactAppType = reactAppType;\n    _defineProperty(this, \"name\", 'edge-host');\n  }\n}\nexports.EdgeAppType = EdgeAppType;\n".to_string(),
        ),
    ]
}

/// A workspace component `portal` whose app file `portal.edge-host.ts` imports `@acme/edge.edge-host`
/// ([`edge_host_package_files`]), plus a `portal.helpers.ts` (the same shape, a suffix nothing registers).
pub fn edge_host_app_component(h: &Helper) {
    h.write("portal/portal.edge-host.ts", "import type { EdgeAppOptions } from '@acme/edge.edge-host';\n\nexport const Portal: EdgeAppOptions = {\n  name: 'portal',\n  port: 4100,\n};\n\nexport default Portal;\n");
    h.write("portal/index.ts", "export { Portal } from './portal.edge-host';\n");
    h.write("portal/portal.helpers.ts", "export const x = 1;\n");
    h.bit("add portal");
}

/// An app type only an installed aspect registers: the edge-host package in node_modules and the `portal` component
/// using it. Nothing in workspace.jsonc.
pub fn installed_app_type_fixture(h: &Helper) {
    for (path, content) in edge_host_package_files() {
        h.write(&format!("node_modules/@acme/edge.edge-host/{path}"), &content);
    }
    edge_host_app_component(h);
}
