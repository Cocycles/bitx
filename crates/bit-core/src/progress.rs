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
    *LAST_PHASE.lock().unwrap_or_else(|p| p.into_inner()) =
        Some((name.clone(), std::time::Instant::now()));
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
/// debug lines ([`debug`]) are written too: `--log debug`, or `BITX_LOG=debug`
static DEBUG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// the log file, opened once (O_APPEND) by the first line
static LOG_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
/// the log's descriptor, for a line written from a signal handler (no lock, no allocation); -1 before the first line
#[cfg(unix)]
pub(crate) static LOG_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// the last phase this command entered, and when: what the heartbeat and an interrupt report (kept by [`clear`])
static LAST_PHASE: Mutex<Option<(String, std::time::Instant)>> = Mutex::new(None);

/// Print every log line to the console as well as to the log file (the global `--log` flag).
pub fn log_to_console() {
    LOG_TO_CONSOLE.store(true, Ordering::Relaxed);
}

/// Whether log lines go to the console too (the global `--log` flag)
pub fn logs_to_console() -> bool {
    LOG_TO_CONSOLE.load(Ordering::Relaxed)
}

/// Write [`debug`] lines too (`--log debug`, `BITX_LOG=debug`).
pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::Relaxed);
}

/// Whether [`debug`] lines are written.
pub fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

/// Append a line to `~/.bitx/logs/bitx.log` (milliseconds since the command started, this process' pid, then the
/// line, secrets redacted): what a slow command was doing, after the fact.
pub fn log(line: &str) {
    if LOG_TO_CONSOLE.load(Ordering::Relaxed) {
        eprintln!("{line}");
    }
    log_file(line);
}

/// A line only worth writing when asked for (`--log debug`, `BITX_LOG=debug`): each HTTP request, each process.
pub fn debug(line: &str) {
    // (the file only: `--log`'s console output stays what it was)
    if DEBUG.load(Ordering::Relaxed) {
        log_file(line);
    }
}

/// A log-only phase: what the heartbeat (and an interrupt) report the command is doing, and a line in the log - not
/// drawn on the console, unlike [`phase`] (which a non-terminal prints as a line of the command's output).
pub fn mark(name: impl Into<String>) {
    let name = name.into();
    // (the file only: `--log`'s console output stays what it was)
    log_file(&format!("phase: {name}"));
    *LAST_PHASE.lock().unwrap_or_else(|p| p.into_inner()) = Some((name, std::time::Instant::now()));
}

/// The phase the command last entered ([`phase`] or [`mark`]) and how long ago.
pub fn current_phase() -> Option<(String, std::time::Duration)> {
    LAST_PHASE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|(n, t)| (n.clone(), t.elapsed()))
}

/// [`current_phase`]'s name without waiting for its lock (None when it's held): from a signal handler.
pub(crate) fn try_current_phase(buf: &mut [u8]) -> usize {
    let Ok(g) = LAST_PHASE.try_lock() else {
        return 0;
    };
    let Some((n, _)) = g.as_ref() else { return 0 };
    let n = n.as_bytes();
    let len = n.len().min(buf.len());
    buf[..len].copy_from_slice(&n[..len]);
    len
}

/// Time since the command started (its first log line), zero before.
pub fn elapsed() -> std::time::Duration {
    LOG_START
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .map(|t| t.elapsed())
        .unwrap_or_default()
}

/// The log file: `~/.bitx/logs/bitx.log`.
pub fn log_path() -> std::path::PathBuf {
    crate::platform::bitx_dir().join("logs").join("bitx.log")
}

/// Past this size the log is rotated (at a command's start): `bitx.log` → `bitx.log.1` → `bitx.log.2`.
pub const ROTATE_AT: u64 = 10 << 20;
/// The files kept: `bitx.log` and this many rotated ones.
pub const ROTATED_KEPT: usize = 2;

/// Rotate `path` when it's past `limit` bytes: `path.1` becomes `path.2` (the oldest dropped), `path` becomes
/// `path.1`. Concurrent bitx processes may all try: the log is first renamed to a name of this process' own, which
/// only one of them can do, so a rotation never drops a file another one just rotated.
pub fn rotate(path: &std::path::Path, limit: u64, kept: usize) {
    if !std::fs::metadata(path).is_ok_and(|m| m.len() > limit) {
        return;
    }
    let with = |suffix: String| {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        std::path::PathBuf::from(s)
    };
    let claimed = with(format!(".rotating-{}", std::process::id()));
    if std::fs::rename(path, &claimed).is_err() {
        return;
    }
    for i in (1..kept).rev() {
        let _ = std::fs::rename(with(format!(".{i}")), with(format!(".{}", i + 1)));
    }
    if kept == 0 {
        let _ = std::fs::remove_file(&claimed);
    } else {
        let _ = std::fs::rename(&claimed, with(".1".into()));
    }
}

/// Start this command's lines: rotate the log when it's big, then the header (`[<time>] bitx <args> (pid N)`, the
/// arguments redacted) and `details` under it. Called once, by the CLI's start ([`crate::diag::start`]); without it
/// the first line writes the header.
pub fn begin(details: &[String]) {
    if cfg!(test) {
        return;
    }
    {
        let mut start = LOG_START.lock().unwrap_or_else(|p| p.into_inner());
        if start.is_some() {
            return;
        }
        *start = Some(std::time::Instant::now());
    }
    write_header(details);
}

fn write_header(details: &[String]) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    rotate(&path, ROTATE_AT, ROTATED_KEPT);
    let args = crate::diag::redact::args(&std::env::args().skip(1).collect::<Vec<_>>());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut text = format!("\n[{now}] bitx {} (pid {pid})\n", args.join(" "));
    for d in details {
        text.push_str(&format_line(0, &crate::diag::redact::text(d)));
    }
    write_raw(text.as_bytes());
}

/// A logged line's longest (bytes): longer ones end with `…[N bytes]`.
pub const MAX_LINE: usize = 4096;
/// A logged message's longest, once redacted (a multi-line backtrace fits).
const MAX_MESSAGE: usize = 64 * 1024;

/// `s` cut to at most `max` bytes (at a char boundary), saying how much was left out.
pub fn clip(s: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if s.len() <= max {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    std::borrow::Cow::Owned(format!("{}…[{} bytes]", &s[..end], s.len() - end))
}

fn format_line(ms: u128, line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(MAX_MESSAGE) + 24);
    let pid = std::process::id();
    // one line per line: a multi-line message (a backtrace) keeps the prefix on each, so the lines stay attributable
    // when processes write at once
    for l in line.split('\n') {
        out.push_str(&format!("{ms:>8} ms [{pid}]  {}\n", clip(l, MAX_LINE)));
    }
    out
}

/// set when the log can't be written (its path isn't a regular file): nothing is tried again
static LOG_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether `path` can take the log: missing (it's created), or a regular file (through a link too).
pub fn usable_log(path: &std::path::Path) -> bool {
    match std::fs::metadata(path) {
        Ok(m) => m.is_file(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// One write(2) on the O_APPEND file: concurrent bitx processes (an IDE's) never interleave within a line.
fn write_raw(bytes: &[u8]) {
    use std::io::Write;
    let mut guard = LOG_FILE.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        if LOG_OFF.load(Ordering::Relaxed) {
            return;
        }
        let path = log_path();
        // a FIFO, a device or a directory where the log goes would block or fail every command: no log then
        if !usable_log(&path) {
            LOG_OFF.store(true, Ordering::Relaxed);
            return;
        }
        // (non-blocking: a FIFO put there between the check and the open fails the open instead of hanging it)
        let open = |p: &std::path::Path| {
            let mut o = std::fs::OpenOptions::new();
            o.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.custom_flags(libc::O_NONBLOCK);
            }
            o.open(p)
        };
        let f = open(&path).or_else(|_| {
            let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
            open(&path)
        });
        let Ok(f) = f else { return };
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            LOG_FD.store(f.as_raw_fd(), Ordering::Relaxed);
        }
        *guard = Some(f);
    }
    if let Some(f) = guard.as_mut() {
        let _ = f.write_all(bytes);
    }
}

/// `log` without the console under `--log`: for a line the caller prints itself (the command's error, which `--log`
/// would otherwise show twice).
pub fn log_file(line: &str) {
    // unit tests never write into the user's log
    if cfg!(test) {
        return;
    }
    let (ms, first) = {
        let mut start = LOG_START
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first = start.is_none();
        let t = *start.get_or_insert_with(std::time::Instant::now);
        (t.elapsed().as_millis(), first)
    };
    if first {
        write_header(&[]);
    }
    // (redacted whole, then cut: a cut first could leave a secret's start that no longer matches; redaction is linear)
    write_raw(format_line(ms, &clip(&crate::diag::redact::text(line), MAX_MESSAGE)).as_bytes());
}

/// For a child process that logs into this command's lines of `~/.bitx/logs/bitx.log` (Bit's runtime, while `bitx run`
/// loads an app): `BITX_LOG_FILE` and `BITX_LOG_ORIGIN_MS` (the Unix time, in ms, the lines' milliseconds count from).
/// Logs `line` first, which starts this command's lines when it's the first.
pub fn child_log_env(line: &str) -> Vec<(&'static str, String)> {
    log(line);
    if cfg!(test) {
        return Vec::new();
    }
    let Some(start) = *LOG_START.lock().unwrap() else {
        return Vec::new();
    };
    let origin = std::time::SystemTime::now()
        .checked_sub(start.elapsed())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis());
    let Some(origin) = origin else {
        return Vec::new();
    };
    let file = log_path();
    if !usable_log(&file) {
        return Vec::new();
    }
    vec![
        ("BITX_LOG_FILE", file.to_string_lossy().into_owned()),
        ("BITX_LOG_ORIGIN_MS", origin.to_string()),
        ("BITX_LOG_PID", std::process::id().to_string()),
    ]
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
    (
        PHASE.lock().unwrap().clone(),
        DONE.load(Ordering::Relaxed),
        TOTAL.load(Ordering::Relaxed),
        GENERATION.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_rotates_past_its_size_keeping_its_last_files() {
        let d = std::env::temp_dir().join(format!("bitx-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("bitx.log");
        let read = |n: &str| std::fs::read_to_string(d.join(n)).ok();
        // under the limit: left alone
        std::fs::write(&log, "small").unwrap();
        rotate(&log, 10, 2);
        assert_eq!(read("bitx.log").as_deref(), Some("small"));
        for gen in [
            "first run, long enough",
            "second run, long enough",
            "third run, long enough",
        ] {
            std::fs::write(&log, gen).unwrap();
            rotate(&log, 10, 2);
            assert!(read("bitx.log").is_none(), "rotated away");
        }
        // bitx.log.1 the newest, .2 the one before; the oldest dropped, nothing left behind
        assert_eq!(
            read("bitx.log.1").as_deref(),
            Some("third run, long enough")
        );
        assert_eq!(
            read("bitx.log.2").as_deref(),
            Some("second run, long enough")
        );
        let names: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn long_lines_are_cut_saying_how_much_was_left_out() {
        let s = "x".repeat(MAX_LINE + 10);
        let line = format_line(1, &s);
        assert!(
            line.len() < MAX_LINE + 100 && line.trim_end().ends_with("…[10 bytes]"),
            "{}",
            &line[line.len() - 40..]
        );
        assert_eq!(clip("héllo", 2), "h…[5 bytes]");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_a_directory_is_no_log() {
        let d = std::env::temp_dir().join(format!("bitx-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let fifo = d.join("bitx.log");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        assert!(!usable_log(&fifo));
        assert!(!usable_log(&d));
        assert!(usable_log(&d.join("missing.log")));
        std::fs::write(d.join("file.log"), "").unwrap();
        assert!(usable_log(&d.join("file.log")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_multi_line_message_keeps_its_prefix_on_each_line() {
        let s = format_line(42, "panic: boom\n   0: frame");
        let pid = std::process::id();
        assert_eq!(
            s,
            format!("      42 ms [{pid}]  panic: boom\n      42 ms [{pid}]     0: frame\n")
        );
    }
}
