//! The native build's output (`local_build`): what its tasks print - a tester's console, the TypeScript compiler's and
//! a bundler's warnings, a linter's report - shown as the runtime path's build shows Bit's builder's
//! (`build_pipeline::tee_output`): when the build shows everything ([`full_build_output`]: CI, other non-terminal
//! output, `--log`, BITX_BUILD_OUTPUT=all) each task's lines stream as they're printed, under legacy's task line
//! (`[Tester: JestTest] testing components`) - in CI a collapsible group of their own, opened at the task's first
//! line - and its result after (`✔ [Tester: JestTest] Completed successfully in 1.2s`). Either way every line goes to
//! the build's output log ([`output_log`]), the one the runtime path writes. In a terminal the build shows its phases
//! only, as before.
//!
//! A task's errors aren't streamed: they're reported once, with its result (the compiler's diagnostics, a linter's
//! errors) - the log has them too. Lines are whole: each process's output is read line by line, and when processes
//! run at once their lines are prefixed with what printed them.
//!
//! [`full_build_output`]: crate::build_pipeline::full_build_output
//! [`output_log`]: crate::build_pipeline::output_log

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

struct Task {
    /// legacy's progress line: `[Tester: JestTest] testing components`
    header: String,
    label: String,
    started: Instant,
    /// its header was printed (its group opened, in CI)
    opened: bool,
}

struct Sink {
    /// nested builds (a build's core-env part, then the rest) share one
    depth: usize,
    file: Option<std::io::BufWriter<std::fs::File>>,
    echo: bool,
    /// CI markers (`ci_format`), else plain lines on stderr (a terminal with `--log`)
    ci: bool,
    task: Option<Task>,
    /// processes whose output is being read now: more than one, and their lines are prefixed
    streams: usize,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
/// a build's output is being collected (cheap to check from the readers)
static ACTIVE: AtomicBool = AtomicBool::new(false);

fn sink() -> std::sync::MutexGuard<'static, Option<Sink>> {
    SINK.lock().unwrap_or_else(|p| p.into_inner())
}

/// The build output log, for writing: emptied by the command's first build, appended to by the rest - a sign that
/// builds some components natively and others through Bit's runtime leaves both in one log.
pub fn open_log() -> Option<std::fs::File> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    let path = crate::build_pipeline::output_log();
    let _ = std::fs::create_dir_all(path.parent()?);
    if STARTED.swap(true, Ordering::Relaxed) {
        std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
    } else {
        std::fs::File::create(&path).ok()
    }
}

/// A native build collecting its tasks' output, until dropped.
pub struct Session(());

/// Starts collecting the build's output (nested: the outer one's goes on).
pub fn session() -> Session {
    let mut s = sink();
    match s.as_mut() {
        Some(s) => s.depth += 1,
        None => {
            let echo = crate::build_pipeline::full_build_output();
            *s = Some(Sink { depth: 1, file: open_log().map(std::io::BufWriter::new), echo, ci: echo && crate::ci_format::format().is_some(), task: None, streams: 0 });
            ACTIVE.store(true, Ordering::Relaxed);
        }
    }
    Session(())
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut g = sink();
        let Some(s) = g.as_mut() else { return };
        s.depth -= 1;
        if s.depth > 0 {
            return;
        }
        close(s);
        if let Some(f) = s.file.as_mut() {
            let _ = f.flush();
        }
        *g = None;
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// Whether the build's tasks' output is shown as it's printed (a failure's message then needn't repeat it).
pub fn streaming() -> bool {
    ACTIVE.load(Ordering::Relaxed) && sink().as_ref().is_some_and(|s| s.echo)
}

/// A task of the build: its output goes under it, its result is printed by [`TaskLine::finish`].
pub struct TaskLine {
    live: bool,
}

/// Starts a task: `label` legacy's progress prefix (`[Tester: JestTest]`), `description` the task's.
pub fn task(label: &str, description: &str) -> TaskLine {
    let mut g = sink();
    let Some(s) = g.as_mut() else { return TaskLine { live: false } };
    close(s);
    let header = if description.is_empty() { label.to_string() } else { format!("{label} {description}") };
    if let Some(f) = s.file.as_mut() {
        let _ = writeln!(f, "{header}");
    }
    s.task = Some(Task { header, label: label.to_string(), started: Instant::now(), opened: false });
    TaskLine { live: true }
}

impl TaskLine {
    /// The task's header shown now: its processes write to the terminal themselves (a crate's cargo), not through
    /// the build - their output belongs under it.
    pub fn inherited(self) -> Self {
        if let Some(s) = sink().as_mut().filter(|_| self.live) {
            open(s);
        }
        self
    }

    /// The task ended: legacy's result line (`✔ [Pkg: PackComponents] Completed successfully in 0.1s`, `✖ [Tester:
    /// JestTest] task "teambit.defender/tester:JestTest" has failed in 2.3s`) - its group closed first.
    pub fn finish(mut self, id: &str, failed: bool) {
        self.end(Some((id, failed)));
    }

    fn end(&mut self, result: Option<(&str, bool)>) {
        if !std::mem::take(&mut self.live) {
            return;
        }
        let mut g = sink();
        let Some(s) = g.as_mut() else { return };
        let Some(t) = s.task.as_ref() else { return };
        let Some((id, failed)) = result else {
            close(s);
            s.task = None;
            return;
        };
        let took = crate::ci_format::duration(t.started.elapsed());
        let line = if failed { format!("✖ {} task \"{id}\" has failed in {took}", t.label) } else { format!("✔ {} Completed successfully in {took}", t.label) };
        close(s);
        s.task = None;
        if let Some(f) = s.file.as_mut() {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
        if s.echo {
            print(s, &line);
        }
    }
}

impl Drop for TaskLine {
    fn drop(&mut self) {
        self.end(None);
    }
}

/// A line of the running task's output (a schema's warning, a linter's report of warnings): logged, shown when the
/// build shows everything.
pub fn line(text: &str) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(s) = sink().as_mut() {
        for l in text.lines() {
            emit(s, None, l);
        }
    }
}

/// Text for the output log only: a task's errors, reported with its result.
pub fn log(text: &str) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(f) = sink().as_mut().and_then(|s| s.file.as_mut()) {
        for l in text.lines() {
            let _ = writeln!(f, "{l}");
        }
    }
}

/// `crate::diag::proc::output`, its stdout and stderr also streamed as the running task's lines while a build's
/// output is collected (`label`: what printed them, when processes run at once). Outside a build: just that.
pub fn output(cmd: &mut Command, label: &str) -> std::io::Result<Output> {
    output_with(cmd, label, None, |_| true)
}

/// [`output`] writing `stdin` to the process, its stdout's lines streamed when `shown` (a protocol's lines aren't);
/// stderr always.
pub fn output_with(cmd: &mut Command, label: &str, stdin: Option<&[u8]>, shown: fn(&str) -> bool) -> std::io::Result<Output> {
    if stdin.is_none() && !ACTIVE.load(Ordering::Relaxed) {
        return crate::diag::proc::output(cmd);
    }
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = crate::diag::proc::spawn(cmd)?;
    let tracked = crate::diag::proc::track(cmd, child.id());
    let (out, err, input) = (child.stdout.take(), child.stderr.take(), child.stdin.take());
    let counted = ACTIVE.load(Ordering::Relaxed);
    if counted {
        if let Some(s) = sink().as_mut() {
            s.streams += 1;
        }
    }
    let (stdout, stderr) = std::thread::scope(|scope| {
        let o = scope.spawn(|| pump(out, label, shown));
        let e = scope.spawn(|| pump(err, label, |_| true));
        if let (Some(mut i), Some(data)) = (input, stdin) {
            let _ = i.write_all(data);
        }
        (o.join().unwrap_or_default(), e.join().unwrap_or_default())
    });
    if counted {
        if let Some(s) = sink().as_mut() {
            s.streams = s.streams.saturating_sub(1);
        }
    }
    let status = child.wait()?;
    tracked.finish_output(&status, &stderr);
    Ok(Output { status, stdout, stderr })
}

/// Reads a process's stream to its end, each whole line emitted (when `shown`): the bytes it read.
fn pump(stream: Option<impl Read>, label: &str, shown: fn(&str) -> bool) -> Vec<u8> {
    let Some(stream) = stream else { return Vec::new() };
    let mut all = Vec::new();
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        all.extend_from_slice(&buf);
        if !ACTIVE.load(Ordering::Relaxed) {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim_end_matches(['\n', '\r']);
        if !shown(text) {
            continue;
        }
        if let Some(s) = sink().as_mut() {
            emit(s, Some(label), text);
        }
    }
    all
}

fn emit(s: &mut Sink, from: Option<&str>, text: &str) {
    let prefixed;
    let text = match from.filter(|f| s.streams > 1 && !f.is_empty()) {
        Some(f) => {
            prefixed = format!("[{f}] {text}");
            prefixed.as_str()
        }
        None => text,
    };
    if let Some(f) = s.file.as_mut() {
        let _ = writeln!(f, "{text}");
    }
    if s.echo {
        open(s);
        print(s, text);
    }
}

/// The running task's header, before its first line: its group in CI.
fn open(s: &mut Sink) {
    if !s.echo {
        return;
    }
    let ci = s.ci;
    let Some(t) = s.task.as_mut().filter(|t| !t.opened) else { return };
    t.opened = true;
    if ci {
        crate::ci_format::group(&t.header);
    } else {
        eprintln!("{}", t.header);
    }
}

fn close(s: &mut Sink) {
    if s.ci && s.task.as_ref().is_some_and(|t| t.opened) {
        crate::ci_format::end_group();
    }
    if let Some(t) = s.task.as_mut() {
        t.opened = false;
    }
}

fn print(s: &Sink, text: &str) {
    if s.ci {
        crate::ci_format::line(text);
    } else {
        eprintln!("{text}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A process's output, read line by line through the build's sink: the same bytes `Command::output` returns,
    /// each line in the log once, a line printed without its newline whole too.
    #[test]
    fn a_processs_output_is_kept_whole_and_logged_line_by_line() {
        let log = std::env::temp_dir().join(format!("bitx-build-output-{}.log", uuid::Uuid::new_v4().simple()));
        let file = std::fs::File::create(&log).unwrap();
        *sink() = Some(Sink { depth: 1, file: Some(std::io::BufWriter::new(file)), echo: false, ci: false, task: None, streams: 0 });
        ACTIVE.store(true, Ordering::Relaxed);
        let t = task("[Tester: StandIn]", "testing components");
        let out = output(Command::new("sh").args(["-c", "printf 'one\\ntwo\\n'; printf 'oops\\n' >&2; printf 'last'"]), "sh").unwrap();
        t.finish("teambit.defender/tester:StandIn", false);
        *sink() = None;
        ACTIVE.store(false, Ordering::Relaxed);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "one\ntwo\nlast");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "oops\n");
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.starts_with("[Tester: StandIn] testing components\n"), "{text}");
        for l in ["one", "two", "last", "oops"] {
            assert_eq!(text.lines().filter(|x| *x == l).count(), 1, "{l}: {text}");
        }
        assert!(text.lines().last().unwrap().starts_with("✔ [Tester: StandIn] Completed successfully in "), "{text}");
        let _ = std::fs::remove_file(&log);
    }
}
