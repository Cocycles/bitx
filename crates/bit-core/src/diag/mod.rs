//! Diagnostics in `~/.bitx/logs/bitx.log`, so a hang, a slow command or a failure can be understood from the log
//! alone: each command's start (version, build, OS, arguments, cwd, workspace) and end (exit code, duration, peak
//! memory, the error's whole chain), a summary of its HTTP requests ([`http`]) and child processes ([`proc`]), lock
//! waits with their holder ([`lock`]), and - for long commands - a heartbeat every 30 s saying what the command is
//! doing (its phase, [`crate::progress::mark`]), what's in flight and for how long. A healthy command adds a handful
//! of lines; the detail of every request and process is there with `--log debug` (or `BITX_LOG=debug`).
//! [`report`] collects the log and the environment for `bitx doctor --report`. The warnings and errors bitx's Node
//! hosts print are in it too ([`host`]).

pub mod host;
pub mod http;
pub mod lock;
pub mod proc;
pub mod redact;
pub mod report;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::progress;

/// How often the heartbeat writes a line.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

static ENDED: AtomicBool = AtomicBool::new(false);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// What [`end`] runs first, registered by what needs the command's end ([`on_end`]: cloud_workspace's `finish`), so
/// diag doesn't call up into it.
static ON_END: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();
/// heartbeat interval in ms (tests shorten it: `BITX_HEARTBEAT_MS`)
static HEARTBEAT_MS: AtomicU64 = AtomicU64::new(30_000);

/// The command's first lines: `[<time>] bitx <args> (pid N)`, then bitx's version and build, the OS, the cwd and the
/// workspace root (the nearest directory up with a workspace.jsonc). `--log debug`/`BITX_LOG=debug` turn on debug
/// lines. Called by the CLI's `main` before the command runs.
pub fn start(build: &str) {
    let _ = STARTED.set(Instant::now());
    // pnpm's engine (workspace.jsonc "installer": "pnpm") logs into this command's lines
    #[cfg(feature = "pnpm")]
    bit_pnpm::set_log_sink(|line| progress::log_file(line));
    let level = std::env::var("BITX_LOG").ok().or_else(|| {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--log").and_then(|i| args.get(i + 1).cloned()).or_else(|| args.iter().find_map(|a| a.strip_prefix("--log=").map(String::from)))
    });
    if level.as_deref().is_some_and(|l| matches!(l.to_ascii_lowercase().as_str(), "debug" | "trace" | "silly")) {
        progress::set_debug(true);
    }
    if let Some(ms) = std::env::var("BITX_HEARTBEAT_MS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0) {
        HEARTBEAT_MS.store(ms, Ordering::Relaxed);
    }
    let cwd = std::env::current_dir().ok();
    let ws = cwd.as_deref().and_then(workspace_root);
    let version = if build.is_empty() { crate::program::CLIENT_VERSION.to_string() } else { format!("{}+{build}", crate::program::CLIENT_VERSION) };
    let mut line = format!("bitx {version} {}/{}", std::env::consts::OS, std::env::consts::ARCH);
    if let Some(c) = &cwd {
        line.push_str(&format!(" cwd {}", c.display()));
    }
    match &ws {
        Some(w) if Some(w) != cwd.as_ref() => line.push_str(&format!(" workspace {}", w.display())),
        Some(_) => line.push_str(" (workspace root)"),
        None => line.push_str(" (no workspace)"),
    }
    progress::begin(&[line]);
}

/// The nearest directory from `dir` up with a workspace.jsonc (stat calls only).
fn workspace_root(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    dir.ancestors().find(|d| d.join("workspace.jsonc").is_file()).map(|d| d.to_path_buf())
}

/// How long the command has run.
pub fn uptime() -> Duration {
    STARTED.get().map(|t| t.elapsed()).unwrap_or_else(progress::elapsed)
}

/// Registers `f` to run first in [`end`] (once per process: a later registration is ignored).
pub fn on_end(f: fn()) {
    let _ = ON_END.set(f);
}

/// The command's last lines (once): its error's whole chain, the HTTP and process summaries, then
/// `exit <code> after <duration> (peak RSS N MB)`.
pub fn end(code: i32, error: Option<&anyhow::Error>) {
    if ENDED.swap(true, Ordering::SeqCst) {
        return;
    }
    // in a Bit Cloud cloud workspace: Bit Cloud told when the command changed the workspace (logged only, bounded)
    if let Some(f) = ON_END.get() {
        f();
    }
    if let Some(e) = error {
        let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
        progress::log_file(&format!("error: {}", chain.first().map(String::as_str).unwrap_or_default()));
        for cause in chain.iter().skip(1) {
            progress::log_file(&format!("  caused by: {cause}"));
        }
    }
    http::summary();
    proc::summary();
    let mut line = format!("exit {code} after {}", human(uptime()));
    if let Some(rss) = peak_rss() {
        line.push_str(&format!(" (peak RSS {} MB)", rss >> 20));
    }
    progress::log_file(&line);
}

/// End the process with `code`, its end logged first ([`end`]): instead of `std::process::exit`.
pub fn exit(code: i32) -> ! {
    end(code, None);
    std::process::exit(code)
}

/// A line for a panic: its message, where, and the backtrace (the panic hook's).
pub fn panicked(info: &std::panic::PanicHookInfo) {
    let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "(no message)".into());
    let at = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "?".into());
    let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
    if in_caught() {
        // (one its caller catches: a warning, the command goes on - not its end)
        progress::log_file(&format!("warning: a caught panic in thread '{thread}' at {at}: {msg}"));
        return;
    }
    progress::log_file(&format!("panic in thread '{thread}' at {at}: {msg}\n{}", std::backtrace::Backtrace::force_capture()));
    if thread == "main" {
        // (the process ends with 101 after the hook)
        ENDED.store(true, Ordering::SeqCst);
        let mut line = format!("exit 101 (panic) after {}", human(uptime()));
        if let Some(rss) = peak_rss() {
            line.push_str(&format!(" (peak RSS {} MB)", rss >> 20));
        }
        progress::log_file(&line);
    }
}

std::thread_local! {
    static CAUGHT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While alive, a panic on this thread is one its caller catches ([`caught`]): the panic hook logs a warning line,
/// not a crash, and the command's end isn't logged. Entered again on a thread the section starts (a reader's own
/// stack), with [`in_caught`] read before.
pub struct Caught(());

impl Caught {
    pub fn enter() -> Caught {
        CAUGHT.with(|c| c.set(c.get() + 1));
        Caught(())
    }
}

impl Drop for Caught {
    fn drop(&mut self) {
        CAUGHT.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Whether this thread is inside a [`caught`] section.
pub fn in_caught() -> bool {
    CAUGHT.with(|c| c.get() > 0)
}

/// `f`, its panic caught (`catch_unwind`) and logged as a warning, not as the command's crash.
pub fn caught<T>(f: impl FnOnce() -> T) -> std::thread::Result<T> {
    let _section = Caught::enter();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

/// A caught panic's message.
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "a panic".into())
}

/// A fault the e2e tests inject (`BITX_FAULT`, comma-separated names): a panic where `name` is listed.
pub fn fault(name: &str) {
    if std::env::var("BITX_FAULT").is_ok_and(|v| v.split(',').any(|f| f.trim() == name)) {
        panic!("injected fault: {name}");
    }
}

/// From a signal handler (Ctrl-C, SIGTERM, a closed terminal): one line saying where the command was - its phase,
/// how long it had run, what was in flight. Async-signal-safe: no lock is waited for, nothing allocated; written
/// with write(2) on the log's descriptor.
#[cfg(unix)]
pub fn on_signal(name: &str) {
    let fd = progress::LOG_FD.load(Ordering::Relaxed);
    if fd < 0 || ENDED.load(Ordering::Relaxed) {
        return;
    }
    let mut buf = [0u8; 512];
    let mut w = Buf { buf: &mut buf, len: 0 };
    let ms = uptime().as_millis();
    let _ = std::fmt::Write::write_fmt(&mut w, format_args!("{ms:>8} ms [{}]  {name}: stopped after {}.{}s", std::process::id(), ms / 1000, (ms % 1000) / 100));
    let mut phase = [0u8; 160];
    let n = progress::try_current_phase(&mut phase);
    if n > 0 {
        w.push(b", phase: ");
        w.push(&phase[..n]);
    }
    let _ = std::fmt::Write::write_fmt(&mut w, format_args!(" (in flight: {} HTTP requests, {} processes)\n", http::in_flight_count(), proc::in_flight_count()));
    let len = w.len;
    unsafe {
        libc::write(fd, buf.as_ptr() as *const libc::c_void, len);
    }
}

/// Windows' console handler runs on a thread of its own: an ordinary line.
#[cfg(not(unix))]
pub fn on_signal(name: &str) {
    if ENDED.load(Ordering::Relaxed) {
        return;
    }
    let phase = progress::current_phase().map(|(p, _)| format!(", phase: {p}")).unwrap_or_default();
    progress::log_file(&format!("{name}: stopped after {}{phase} (in flight: {} HTTP requests, {} processes)", human(uptime()), http::in_flight_count(), proc::in_flight_count()));
}

/// A fixed buffer `fmt::Write` writes into (truncating), for the signal handler.
#[cfg(unix)]
struct Buf<'a> {
    buf: &'a mut [u8],
    len: usize,
}

#[cfg(unix)]
impl Buf<'_> {
    fn push(&mut self, b: &[u8]) {
        let room = self.buf.len().saturating_sub(self.len + 1);
        let n = b.len().min(room);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
    }
}

#[cfg(unix)]
impl std::fmt::Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.push(s.as_bytes());
        Ok(())
    }
}

/// The commands that may run long (install, build, snap, tag, export, import, sign, ci, start's startup, test,
/// compile, …): a heartbeat line every 30 s while they run. (`start` stops it once it serves: [`heartbeat_stop`].)
pub fn long_running(command: &str) -> bool {
    matches!(command, "install" | "i" | "build" | "snap" | "tag" | "export" | "import" | "sign" | "ci" | "start" | "test" | "compile" | "update" | "checkout" | "merge" | "upgrade" | "clone" | "uninstall")
}

/// Start the heartbeat: every 30 s a line with the current phase and how long it has lasted, the elapsed time, and
/// the HTTP requests and child processes in flight. A daemon thread: it never keeps the process alive.
pub fn heartbeat() {
    HEARTBEAT.store(true, Ordering::Relaxed);
    watch();
}

/// No more heartbeat lines: a long-lived command (start, watch) past its startup.
pub fn heartbeat_stop() {
    HEARTBEAT.store(false, Ordering::Relaxed);
}

/// The watcher thread (started once, by the heartbeat or the first child process): processes running past a minute
/// get a line; with the heartbeat on, the heartbeat lines.
pub(crate) fn watch() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("bitx-diag-watch".into()).spawn(|| {
            let mut last_beat = Instant::now();
            loop {
                let every = Duration::from_millis(HEARTBEAT_MS.load(Ordering::Relaxed));
                std::thread::sleep(every.min(Duration::from_secs(5)));
                if ENDED.load(Ordering::Relaxed) {
                    return;
                }
                proc::report_slow();
                if HEARTBEAT.load(Ordering::Relaxed) && last_beat.elapsed() >= every {
                    last_beat = Instant::now();
                    progress::log_file(&heartbeat_line());
                }
            }
        });
    });
}

/// `heartbeat: 12m30s, phase "fetching packages" for 4m10s; HTTP in flight 3 (GET registry.npmjs.org/react 45s, …);
/// processes 1 (node 70s, pid 123)`
pub fn heartbeat_line() -> String {
    let mut line = format!("heartbeat: {}", human(uptime()));
    match progress::current_phase() {
        Some((p, d)) => line.push_str(&format!(", phase \"{p}\" for {}", human(d))),
        None => line.push_str(", no phase"),
    }
    let reqs = http::in_flight();
    if !reqs.is_empty() {
        let shown: Vec<String> = reqs.iter().take(5).map(|(what, d)| format!("{what} {}", human(*d))).collect();
        line.push_str(&format!("; HTTP in flight {} ({}{})", reqs.len(), shown.join(", "), if reqs.len() > 5 { ", …" } else { "" }));
    }
    let procs = proc::in_flight();
    if !procs.is_empty() {
        let shown: Vec<String> = procs.iter().take(5).map(|(what, pid, d)| format!("{what} {} pid {pid}", human(*d))).collect();
        line.push_str(&format!("; processes {} ({}{})", procs.len(), shown.join(", "), if procs.len() > 5 { ", …" } else { "" }));
    }
    line
}

/// `850ms`, `4.2s`, `3m05s`, `1h02m`
pub fn human(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", d.as_secs_f64())
    } else if ms < 3_600_000 {
        format!("{}m{:02}s", ms / 60_000, (ms / 1000) % 60)
    } else {
        format!("{}h{:02}m", ms / 3_600_000, (ms / 60_000) % 60)
    }
}

/// The process' peak resident memory in bytes (getrusage; None where it isn't known).
pub fn peak_rss() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
            return None;
        }
        let max = ru.ru_maxrss as u64;
        // (bytes on macOS, kilobytes elsewhere)
        if cfg!(target_os = "macos") {
            Some(max)
        } else {
            Some(max * 1024)
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_at_a_glance() {
        assert_eq!(human(Duration::from_millis(850)), "850ms");
        assert_eq!(human(Duration::from_millis(4210)), "4.2s");
        assert_eq!(human(Duration::from_secs(185)), "3m05s");
        assert_eq!(human(Duration::from_secs(3720)), "1h02m");
    }

    #[test]
    fn the_heartbeat_says_the_phase() {
        progress::mark("fetching packages");
        let line = heartbeat_line();
        assert!(line.starts_with("heartbeat: ") && line.contains("phase \"fetching packages\" for"), "{line}");
    }
}
