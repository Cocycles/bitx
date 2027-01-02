//! A tester's process: its output streamed to the terminal, or, while a build captures the testers' output
//! ([`captured`]: `test_runner::run_captured`), kept instead. The envs' own runners (core_envs: pytest, Maven, Gradle,
//! cargo) and test_runner's testers (Jest, Vitest, Mocha, an env's tester) all start theirs here.

use std::process::{Command, ExitStatus, Output};

/// How a captured tester runs: its output kept, and (in a build) streamed as the build's task lines
/// (`build_output::output`).
type Run = fn(&mut Command, &str) -> std::io::Result<Output>;

thread_local! {
    /// set by `captured`: the testers' output goes here instead of the terminal
    static CAPTURE: std::cell::RefCell<Option<(String, Run)>> = const { std::cell::RefCell::new(None) };
}

/// A tester's run: streamed to the terminal, or kept for [`captured`] (in a build, also its output's lines as they're
/// printed: `build_output`).
pub fn exec(cmd: &mut Command) -> std::io::Result<ExitStatus> {
    let Some(run) = CAPTURE.with(|c| c.borrow().as_ref().map(|(_, run)| *run)) else {
        return crate::diag::proc::status(cmd);
    };
    let out = run(cmd, "tester")?;
    CAPTURE.with(|c| {
        if let Some((buf, _)) = c.borrow_mut().as_mut() {
            buf.push_str(&String::from_utf8_lossy(&out.stdout));
            buf.push_str(&String::from_utf8_lossy(&out.stderr));
        }
    });
    Ok(out.status)
}

/// `f`, with the testers it starts (on this thread) run by `run` and their output kept instead of streamed: its result
/// and that output.
pub fn captured<T>(run: Run, f: impl FnOnce() -> T) -> (T, String) {
    CAPTURE.with(|c| *c.borrow_mut() = Some((String::new(), run)));
    let r = f();
    let output = CAPTURE.with(|c| c.borrow_mut().take()).map(|(buf, _)| buf).unwrap_or_default();
    (r, output)
}
