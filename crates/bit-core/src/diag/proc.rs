//! Child processes, timed: [`output`] and [`status`] run a `Command` like std's do, and [`track`] follows a child the
//! caller spawned and waits for itself. Each process is a debug line (program, short args, cwd, pid, exit code,
//! duration); a failure is always logged, with its last 20 stderr lines when they were captured; one running past a
//! minute gets a line while it runs; the command's end has a summary. The heartbeat lists what's running.

use std::process::{Child, Command, ExitStatus, Output};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{human, redact};
use crate::progress;

/// A process running longer than this gets a line while it runs.
pub const SLOW: Duration = Duration::from_secs(60);

/// [`SLOW`], or `BITX_DIAG_SLOW_PROCESS_MS` (tests).
fn slow() -> Duration {
    static AT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        std::env::var("BITX_DIAG_SLOW_PROCESS_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(SLOW)
    })
}
/// The stderr lines a failure's line keeps.
const STDERR_TAIL: usize = 20;

struct Running {
    id: u64,
    what: String,
    pid: u32,
    started: Instant,
    reported: bool,
}

#[derive(Default)]
struct Stats {
    count: usize,
    failed: usize,
    failure_lines: usize,
    slowest: Vec<(Duration, String)>,
}

/// At most this many failure lines per command (the summary counts the rest).
const MAX_FAILURE_LINES: usize = 30;

static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());
static RUNNING_N: AtomicUsize = AtomicUsize::new(0);
static STATS: Mutex<Stats> = Mutex::new(Stats {
    count: 0,
    failed: 0,
    failure_lines: 0,
    slowest: Vec::new(),
});
static NEXT: AtomicU64 = AtomicU64::new(0);

/// `node env_host.js --port …` - the program's file name and its first arguments, each shortened, secrets masked.
pub fn describe(cmd: &Command) -> String {
    let program = std::path::Path::new(cmd.get_program())
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| cmd.get_program().to_string_lossy().into_owned());
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut shown: Vec<String> = redact::args(&args)
        .into_iter()
        .take(6)
        .map(|a| {
            // a path argument by its last two segments
            let a = if a.len() > 60 && a.contains(['/', '\\']) {
                format!(
                    "…/{}",
                    a.rsplit(['/', '\\'])
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join("/")
                )
            } else {
                a
            };
            if a.chars().count() > 80 {
                format!("{}…", a.chars().take(80).collect::<String>())
            } else {
                a
            }
        })
        .collect();
    if args.len() > 6 {
        shown.push(format!("(+{} args)", args.len() - 6));
    }
    if shown.is_empty() {
        program
    } else {
        format!("{program} {}", shown.join(" "))
    }
}

/// A child being followed: [`Tracked::finish`] (or [`Tracked::finish_output`]) records how it ended; dropped without
/// either, it's recorded as ended with no status known.
pub struct Tracked {
    id: u64,
    what: String,
    cwd: String,
    pid: u32,
    started: Instant,
    done: bool,
}

/// Follow a child the caller spawned (`cmd` as it was spawned, `child.id()`).
pub fn track(cmd: &Command, pid: u32) -> Tracked {
    let what = describe(cmd);
    let cwd = cmd
        .get_current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| ".".into());
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    RUNNING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Running {
            id,
            what: what.clone(),
            pid,
            started,
            reported: false,
        });
    RUNNING_N.fetch_add(1, Ordering::Relaxed);
    super::watch();
    Tracked {
        id,
        what,
        cwd,
        pid,
        started,
        done: false,
    }
}

impl Tracked {
    /// The child ended with `status`.
    pub fn finish(mut self, status: &ExitStatus) {
        self.end(Some(status), None);
    }

    /// The child ended with `status`, `stderr` its captured error output (the failure's line keeps its last lines).
    pub fn finish_output(mut self, status: &ExitStatus, stderr: &[u8]) {
        self.end(Some(status), Some(stderr));
    }

    /// The child was stopped by bitx (a host it no longer needs, killed): not a failure.
    pub fn stopped(mut self) {
        self.end(None, None);
    }

    /// The child's pid.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn end(&mut self, status: Option<&ExitStatus>, stderr: Option<&[u8]>) {
        if self.done {
            return;
        }
        self.done = true;
        let took = self.started.elapsed();
        RUNNING
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|r| r.id != self.id);
        RUNNING_N.fetch_sub(1, Ordering::Relaxed);
        let code = status.map(exit_text).unwrap_or_else(|| "stopped".into());
        let failed = status.is_some_and(|s| !s.success());
        let mut show_failure = false;
        {
            let mut s = STATS.lock().unwrap_or_else(|p| p.into_inner());
            s.count += 1;
            if failed {
                s.failed += 1;
                if s.failure_lines < MAX_FAILURE_LINES {
                    s.failure_lines += 1;
                    show_failure = true;
                }
            }
            if s.slowest.len() < 5 || s.slowest.last().is_some_and(|(d, _)| took > *d) {
                let name = self.what.split(' ').next().unwrap_or_default().to_string();
                s.slowest.push((took, format!("{name} {}", human(took))));
                s.slowest.sort_by(|a, b| b.0.cmp(&a.0));
                s.slowest.truncate(5);
            }
        }
        let line = format!(
            "process: {} (pid {}, in {}) {code} after {}",
            self.what,
            self.pid,
            self.cwd,
            human(took)
        );
        if show_failure {
            let mut line = line;
            if let Some(err) = stderr.filter(|e| !e.is_empty()) {
                let text = String::from_utf8_lossy(err);
                let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                let tail = &lines[lines.len().saturating_sub(STDERR_TAIL)..];
                line.push_str(&format!("; stderr (last {}):", tail.len()));
                for l in tail {
                    line.push_str("\n    ");
                    // (a tool's minified bundle or JSON blob on one line: its start is enough)
                    // (redacted before it's cut: a cut could leave a secret's start that no longer matches)
                    line.push_str(&crate::progress::clip(
                        &redact::text(&crate::ripple::strip_ansi(l)),
                        1024,
                    ));
                }
            }
            progress::log_file(&line);
        } else if took >= slow() {
            progress::log_file(&line);
        } else {
            progress::debug(&line);
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.end(None, None);
    }
}

fn exit_text(s: &ExitStatus) -> String {
    if let Some(c) = s.code() {
        return format!("exit {c}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = s.signal() {
            return format!("killed by signal {sig}");
        }
    }
    "ended".into()
}

/// `cmd.output()`, logged: a spawn failure, a failure with its stderr's last lines. As `Command::output`, stdout and
/// stderr are captured and stdin is closed - which this sets, so a caller that sets its own stdio uses [`spawn`] and
/// [`track`].
pub fn output(cmd: &mut Command) -> std::io::Result<Output> {
    let child = spawn_logged(cmd, true)?;
    let t = track(cmd, child.id());
    let out = child.wait_with_output()?;
    t.finish_output(&out.status, &out.stderr);
    Ok(out)
}

/// `cmd.status()`, logged.
pub fn status(cmd: &mut Command) -> std::io::Result<ExitStatus> {
    let mut child = spawn_logged(cmd, false)?;
    let t = track(cmd, child.id());
    let status = child.wait()?;
    t.finish(&status);
    Ok(status)
}

/// `cmd.spawn()` with a spawn failure logged; the caller follows the child with [`track`].
pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    spawn_logged(cmd, false)
}

fn spawn_logged(cmd: &mut Command, capture: bool) -> std::io::Result<Child> {
    if capture {
        // (as `Command::output` does)
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
    }
    cmd.spawn().inspect_err(|e| {
        let cwd = cmd
            .get_current_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| ".".into());
        progress::log_file(&format!(
            "process: {} (in {cwd}) didn't start: {e}",
            describe(cmd)
        ));
    })
}

/// Processes running past [`SLOW`] not reported yet: a line each (the watcher's).
pub(crate) fn report_slow() {
    let mut lines = Vec::new();
    {
        let mut g = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        for r in g
            .iter_mut()
            .filter(|r| !r.reported && r.started.elapsed() >= slow())
        {
            r.reported = true;
            lines.push(format!(
                "process: {} (pid {}) still running after {}",
                r.what,
                r.pid,
                human(r.started.elapsed())
            ));
        }
    }
    for l in lines {
        progress::log_file(&l);
    }
}

/// Processes running now: (description, pid, for how long), the oldest first.
pub fn in_flight() -> Vec<(String, u32, Duration)> {
    let g = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
    g.iter()
        .map(|r| {
            (
                r.what.split(' ').take(3).collect::<Vec<_>>().join(" "),
                r.pid,
                r.started.elapsed(),
            )
        })
        .collect()
}

/// How many processes run now (lock-free: from a signal handler).
pub fn in_flight_count() -> usize {
    RUNNING_N.load(Ordering::Relaxed)
}

/// The command's summary line, when it ran processes: `processes: 14 run, 0 failed; slowest: tsc 12.3s, …`.
pub fn summary() {
    let s = STATS.lock().unwrap_or_else(|p| p.into_inner());
    if s.count == 0 {
        return;
    }
    let slowest: Vec<&str> = s.slowest.iter().map(|(_, l)| l.as_str()).collect();
    progress::log_file(&format!(
        "processes: {} run, {} failed; slowest: {}",
        s.count,
        s.failed,
        slowest.join(", ")
    ));
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn descriptions_are_short_and_masked() {
        let mut c = Command::new("/usr/local/bin/node");
        c.arg("/very/long/path/that/goes/on/and/on/and/on/to/the/env/host/script/env_host.js")
            .arg("--token")
            .arg("abcdef123456");
        let d = describe(&c);
        assert!(
            d.starts_with("node …/script/env_host.js --token ***"),
            "{d}"
        );
    }

    #[test]
    fn a_failure_is_counted_and_its_process_leaves_the_running_list() {
        let mut c = Command::new("sh");
        c.args(["-c", "echo boom >&2; exit 3"]);
        let out = output(&mut c).unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "boom");
        assert!(STATS.lock().unwrap().failed >= 1);
        assert!(!in_flight()
            .iter()
            .any(|(w, _, _)| w.starts_with("sh -c echo boom")));
    }
}
