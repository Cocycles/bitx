//! Live progress for long commands: the core reports what it's doing (a phase, optionally counts), the CLI
//! draws it (an in-place line on a terminal, plain lines otherwise). Reporting is cheap and global so
//! deep code (fetch loops, compile workers) can report without threading a handle through.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

static PHASE: Mutex<Option<String>> = Mutex::new(None);
static DONE: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);
/// bumped on every phase change (the renderer prints each phase once when it can't redraw)
static GENERATION: AtomicUsize = AtomicUsize::new(0);

/// Start a phase (`"fetching packages"`); `total` > 0 shows `done/total`. Every phase is also logged.
pub fn phase(name: impl Into<String>, total: usize) {
    let name = name.into();
    log(&name);
    *PHASE.lock().unwrap() = Some(name);
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(total, Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// The current phase's text changed (bytes sent so far): redrawn in place, not logged or printed as a new phase.
pub fn update(name: impl Into<String>) {
    *PHASE.lock().unwrap() = Some(name.into());
}

static LOG_START: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// the global `--log` flag: log lines are printed to the console too (stderr), as legacy's `--log` does
static LOG_TO_CONSOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Print every log line to the console as well as to the log file (the global `--log` flag).
pub fn log_to_console() {
    LOG_TO_CONSOLE.store(true, Ordering::Relaxed);
}

/// Whether log lines go to the console too (the global `--log` flag)
pub fn logs_to_console() -> bool {
    LOG_TO_CONSOLE.load(Ordering::Relaxed)
}

/// Append a line to `~/.bitx/logs/bitx.log` (milliseconds since the command started, then the line):
/// what a slow command was doing, after the fact.
pub fn log(line: &str) {
    if LOG_TO_CONSOLE.load(Ordering::Relaxed) {
        eprintln!("{line}");
    }
    log_file(line);
}

/// `log` without the console under `--log`: for a line the caller prints itself (the command's error, which `--log`
/// would otherwise show twice).
pub fn log_file(line: &str) {
    use std::io::Write;
    // unit tests never write into the user's log
    if cfg!(test) {
        return;
    }
    let ms = {
        let mut start = LOG_START.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let t = *start.get_or_insert_with(std::time::Instant::now);
        t.elapsed().as_millis()
    };
    let dir = crate::platform::bitx_dir().join("logs");
    let path = dir.join("bitx.log");
    if ms == 0 {
        let _ = std::fs::create_dir_all(&dir);
        // keep it small: start over past 5 MB
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 << 20) {
            let _ = std::fs::remove_file(&path);
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "\n[{now}] bitx {} (pid {})", args.join(" "), std::process::id());
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        // one write per line: parallel fetches log at once
        let _ = f.write_all(format!("{ms:>8} ms  {line}\n").as_bytes());
    }
}

/// For a child process that logs into this command's lines of `~/.bitx/logs/bitx.log` (Bit's runtime, while `bitx run`
/// loads an app): `BITX_LOG_FILE` and `BITX_LOG_ORIGIN_MS` (the Unix time, in ms, the lines' milliseconds count from).
/// Logs `line` first, which starts this command's lines when it's the first.
pub fn child_log_env(line: &str) -> Vec<(&'static str, String)> {
    log(line);
    if cfg!(test) {
        return Vec::new();
    }
    let Some(start) = *LOG_START.lock().unwrap() else { return Vec::new() };
    let origin = std::time::SystemTime::now().checked_sub(start.elapsed()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis());
    let Some(origin) = origin else { return Vec::new() };
    let file = crate::platform::bitx_dir().join("logs").join("bitx.log");
    vec![("BITX_LOG_FILE", file.to_string_lossy().into_owned()), ("BITX_LOG_ORIGIN_MS", origin.to_string())]
}

static STEPS: Mutex<Vec<(String, Option<std::time::Duration>)>> = Mutex::new(Vec::new());

/// A finished step worth keeping on screen (`uploaded 94.3 MB`, how long it took): the CLI prints it
/// above the live line, so a long command leaves a record of what it did.
pub fn step(line: impl Into<String>, took: Option<std::time::Duration>) {
    let line = line.into();
    log(&match took {
        Some(d) => format!("✓ {line} ({:.1}s)", d.as_secs_f64()),
        None => format!("✓ {line}"),
    });
    STEPS.lock().unwrap().push((line, took));
}

/// The finished steps not printed yet.
pub fn take_steps() -> Vec<(String, Option<std::time::Duration>)> {
    std::mem::take(&mut *STEPS.lock().unwrap())
}

/// One more item of the current phase done.
pub fn tick() {
    DONE.fetch_add(1, Ordering::Relaxed);
}

/// `n` more items of the current phase done.
pub fn advance(n: usize) {
    DONE.fetch_add(n, Ordering::Relaxed);
}

/// Nothing in progress (the command is printing its result).
pub fn clear() {
    *PHASE.lock().unwrap() = None;
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// (phase, done, total, generation)
pub fn snapshot() -> (Option<String>, usize, usize, usize) {
    (PHASE.lock().unwrap().clone(), DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed), GENERATION.load(Ordering::Relaxed))
}
