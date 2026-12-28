//! The warnings and errors bitx's Node hosts print - the build host, the env host, the preview dev servers (their
//! bundlers' compile errors among them) - into `~/.bitx/logs/bitx.log`, each a message of its own with the host's name:
//! a line that says it's a warning or an error (`⚠ …`, `TypeError: …`, `ERROR in …`, `[compile error] …`), with the
//! lines that belong to it (an uncaught exception's stack, the indented lines under a warning). Everything else they
//! print - progress, status, the tasks' own output - stays where it went before. Redacted and cut like every logged
//! line ([`crate::progress::log_file`]); each message at most [`MAX_MESSAGE`] bytes and [`MAX_LINES`] lines, at most
//! [`MAX_MESSAGES`] per host, and one that repeats (a compile error on every rebuild) once - a line at the end counts
//! what was left out. A host that prints no warning adds nothing.

use std::collections::HashSet;
use std::sync::mpsc;
use std::time::Duration;

/// A message's longest, in bytes (longer ones end with `…[N bytes]`).
pub const MAX_MESSAGE: usize = 2048;
/// A message's most lines (a stack's first frames say where).
pub const MAX_LINES: usize = 20;
/// The most messages logged for one host process.
pub const MAX_MESSAGES: usize = 40;
/// How long a message waits for more of its lines (the next line of a stack) before it's logged.
const SETTLE: Duration = Duration::from_millis(300);

/// Whether the (ANSI-free) line `l` starts a warning or an error.
pub fn starts_message(l: &str) -> bool {
    let t = l.trim_start();
    // warnings every healthy start prints (the rspack dev server's on the HMR plugin its config adds)
    if t.contains("\"hot: true\" automatically applies HMR plugin") {
        return false;
    }
    // (a tag first - `[preview] `, `[my-env] ` - is the host's or the logger's: what follows says)
    let t = match t.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((tag, rest)) if !tag.is_empty() && !tag.contains(' ') || tag == "compile error" => {
            if tag == "compile error" {
                return true;
            }
            let lower = tag.to_ascii_lowercase();
            if matches!(lower.as_str(), "error" | "err" | "warn" | "warning" | "fatal") {
                return true;
            }
            rest.trim_start()
        }
        _ => t,
    };
    // Node's deprecation notices: every start of an older webpack env prints the same few
    if t.contains("DeprecationWarning") || t.starts_with("(Use `node --trace-") {
        return false;
    }
    if t.starts_with(['⚠', '✖', '×', '✗', '✘', '❌']) {
        return true;
    }
    for word in ["ERROR in ", "WARNING in ", "Module build failed", "Module not found", "Uncaught ", "UnhandledPromiseRejection", "Unhandled promise rejection"] {
        if t.starts_with(word) {
            return true;
        }
    }
    let lower: String = t.chars().take(10).collect::<String>().to_ascii_lowercase();
    for word in ["error:", "error ", "error[", "warning:", "warning ", "warn:", "warn ", "fatal:", "fatal "] {
        if lower.starts_with(word) {
            return true;
        }
    }
    // (node:123) Warning: …, (node:123) MaxListenersExceededWarning: …
    if let Some(rest) = t.strip_prefix("(node:").and_then(|r| r.split_once(") ")).map(|(_, r)| r) {
        return error_name(rest);
    }
    error_name(t)
}

/// `TypeError: …`, `Error [ERR_X]: …`, `SomeException: …`: a name ending in Error, Exception or Warning, then `:`
/// or ` [`.
fn error_name(t: &str) -> bool {
    let end = t.find([':', ' ', '[']).unwrap_or(t.len());
    let (name, rest) = t.split_at(end);
    let ident = !name.is_empty() && name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ident && ["Error", "Exception", "Warning"].iter().any(|s| name.ends_with(s)) && (rest.starts_with(':') || rest.starts_with(" [") || rest.starts_with('['))
}

/// Gathers a host's lines into messages; `emit` gets each message to log (`<host>: <message>`).
pub struct Collector<F: FnMut(String)> {
    name: String,
    emit: F,
    lines: Vec<String>,
    /// a `[compile error]` block: its lines run to a blank line, indented or not
    block: bool,
    more_lines: usize,
    logged: usize,
    seen: HashSet<u64>,
    repeated: usize,
    dropped: usize,
}

impl<F: FnMut(String)> Collector<F> {
    pub fn new(name: impl Into<String>, emit: F) -> Self {
        Collector { name: name.into(), emit, lines: Vec::new(), block: false, more_lines: 0, logged: 0, seen: HashSet::new(), repeated: 0, dropped: 0 }
    }

    /// One line the host printed.
    pub fn line(&mut self, raw: &str) {
        let clean = crate::ripple::strip_ansi(raw.trim_end_matches(['\r', '\n']));
        let l = clean.trim_end();
        // (inside a block, an error's own lines - `TypeError: …` under "Module build failed" - are the block's)
        let in_block = self.block && !l.is_empty() && !l.trim_start().starts_with("[compile error]");
        if !in_block && starts_message(l) {
            self.flush();
            self.block = l.trim_start().starts_with("[compile error]");
            self.lines.push(l.trim_start().to_string());
            return;
        }
        if self.lines.is_empty() {
            return;
        }
        // what belongs to the message: an indented line (a stack frame, a warning's detail), or any line but a blank
        // one in a block
        let belongs = if self.block { !l.is_empty() } else { !l.is_empty() && l.starts_with([' ', '\t']) };
        if !belongs {
            self.flush();
            return;
        }
        if self.lines.len() < MAX_LINES {
            self.lines.push(l.to_string());
        } else {
            self.more_lines += 1;
        }
    }

    /// The message gathered so far, logged (when it's new and the host's budget allows).
    pub fn flush(&mut self) {
        if self.lines.is_empty() {
            return;
        }
        let mut text = self.lines.join("\n");
        if self.more_lines > 0 {
            text.push_str(&format!("\n  … {} more line{}", self.more_lines, if self.more_lines == 1 { "" } else { "s" }));
        }
        self.lines.clear();
        self.more_lines = 0;
        self.block = false;
        let key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut h);
            h.finish()
        };
        if !self.seen.insert(key) {
            self.repeated += 1;
            return;
        }
        if self.logged >= MAX_MESSAGES {
            self.dropped += 1;
            return;
        }
        self.logged += 1;
        (self.emit)(format!("{}: {}", self.name, crate::progress::clip(&text, MAX_MESSAGE)));
    }

    /// The host's output ended: the last message, and what was left out.
    pub fn finish(&mut self) {
        self.flush();
        let mut parts = Vec::new();
        if self.repeated > 0 {
            parts.push(format!("{} repeated message{}", self.repeated, if self.repeated == 1 { "" } else { "s" }));
        }
        if self.dropped > 0 {
            parts.push(format!("{} more past the first {MAX_MESSAGES}", self.dropped));
        }
        if !parts.is_empty() {
            (self.emit)(format!("{}: not logged: {}", self.name, parts.join(", ")));
        }
        self.repeated = 0;
        self.dropped = 0;
    }
}

/// A host's lines given to bitx.log's [`Collector`] on a thread of its own: a message is logged once its next line
/// starts something else, or after a short pause (an exception's stack is printed at once), and the rest when the
/// handle is dropped.
pub struct HostLog {
    tx: Option<mpsc::Sender<String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HostLog {
    /// For the host `name` ("build host", "env host", "preview <env>").
    pub fn new(name: impl Into<String>) -> HostLog {
        let name = name.into();
        let (tx, rx) = mpsc::channel::<String>();
        let thread = std::thread::Builder::new()
            .name("bitx-host-log".into())
            .spawn(move || {
                let mut c = Collector::new(name, |m| crate::progress::log_file(&m));
                loop {
                    match rx.recv_timeout(SETTLE) {
                        Ok(line) => c.line(&line),
                        Err(mpsc::RecvTimeoutError::Timeout) => c.flush(),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                c.finish();
            })
            .ok();
        HostLog { tx: Some(tx), thread }
    }

    /// One line the host printed (its bytes, lossily).
    pub fn line(&self, line: &str) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(line.to_string());
        }
    }

    /// `out`'s lines given to a new [`HostLog`] for `name`, each also passed on as it is to `pass` (the terminal, a log
    /// file), until `out` ends: on the calling thread.
    pub fn tee(name: impl Into<String>, out: impl std::io::Read, mut pass: impl FnMut(&[u8])) {
        use std::io::BufRead;
        let log = HostLog::new(name);
        let mut r = std::io::BufReader::new(out);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    pass(&buf);
                    log.line(&String::from_utf8_lossy(&buf));
                }
            }
        }
    }
}

impl Drop for HostLog {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(lines: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        {
            let mut c = Collector::new("preview teambit.react/react-env@1.0.132", |m| out.push(m));
            for l in lines {
                c.line(l);
            }
            c.finish();
        }
        out
    }

    #[test]
    fn warnings_and_errors_start_messages_the_rest_doesnt() {
        for l in [
            "⚠ Bit couldn't load the env acme.envs/react, so 3 components build with teambit.harmony/node instead",
            "TypeError: validate is not a function",
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find package 'x'",
            "[compile error] Module build failed (from ./node_modules/babel-loader/lib/index.js):",
            "ERROR in ./src/index.tsx 3:0",
            "WARNING in asset size limit",
            "(node:123) MaxListenersExceededWarning: Possible EventEmitter memory leak",
            "[my-env] error: cannot load the compiler",
            "[warn] something",
            "\u{1b}[31m✖\u{1b}[0m failed",
            "Uncaught exception in the dev server",
            "error: the env has no preview",
            "Warning: the tsconfig has no include",
        ] {
            assert!(starts_message(&crate::ripple::strip_ansi(l)), "{l}");
        }
        for l in [
            "[preview] teambit.react/react-env@1.0.132: env loaded in 490 ms, job 2 ms later",
            "(node:75671) [DEP_WEBPACK_JAVASCRIPT_MODULES_PLUGIN] DeprecationWarning: webpack.JavascriptModulesPlugin has moved",
            "(Use `node --trace-deprecation ...` to show where the warning was created)",
            "compiling 180 components",
            "    at Object.<anonymous> (/x/y.js:1:1)",
            "✔ (3/11) [Tester: JestTest] Completed successfully in 7s",
            "[rspack-dev-server] \"hot: true\" automatically applies HMR plugin",
            "[rspack-dev-server] warn: [rspack-dev-server] \"hot: true\" automatically applies HMR plugin, you don't have to add it manually",
            "no errors",
            "ErrorBoundary rendered",
            "",
        ] {
            assert!(!starts_message(l), "{l}");
        }
    }

    #[test]
    fn an_uncaught_exception_is_one_message_with_its_stack() {
        let out = collect(&[
            "/x/node_modules/terser-webpack-plugin/dist/index.js:12",
            "    validate(schema, options);",
            "    ^",
            "",
            "TypeError: validate is not a function",
            "    at new TerserPlugin (/x/node_modules/terser-webpack-plugin/dist/index.js:12:5)",
            "    at Object.<anonymous> (/x/env.js:3:1)",
            "",
            "Node.js v24.15.0",
        ]);
        assert_eq!(out, vec!["preview teambit.react/react-env@1.0.132: TypeError: validate is not a function\n    at new TerserPlugin (/x/node_modules/terser-webpack-plugin/dist/index.js:12:5)\n    at Object.<anonymous> (/x/env.js:3:1)".to_string()]);
    }

    #[test]
    fn a_compile_error_block_runs_to_its_blank_line_and_repeats_are_counted() {
        let block = ["[compile error] Module build failed (from ./loader.js):", "TypeError: validate is not a function", "at Object.loader (/x/loader.js:4:3)", ""];
        let mut lines: Vec<&str> = Vec::new();
        lines.extend(block);
        lines.push("[preview] rebuilt");
        lines.extend(block);
        let out = collect(&lines);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0], "preview teambit.react/react-env@1.0.132: [compile error] Module build failed (from ./loader.js):\nTypeError: validate is not a function\nat Object.loader (/x/loader.js:4:3)");
        assert_eq!(out[1], "preview teambit.react/react-env@1.0.132: not logged: 1 repeated message");
    }

    #[test]
    fn nothing_on_success() {
        assert!(collect(&["[preview] x: env loaded in 3 ms", "[preview] x: first build 900 ms", "    indented but under no message", "compiled"]).is_empty());
    }

    #[test]
    fn a_message_is_capped_in_lines_and_bytes_and_a_host_in_messages() {
        let mut lines = vec!["Error: big".to_string()];
        lines.extend((0..100).map(|i| format!("    at frame{i} ({})", "x".repeat(200))));
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let out = collect(&refs);
        assert_eq!(out.len(), 1);
        assert!(out[0].len() <= MAX_MESSAGE + 64 + "preview teambit.react/react-env@1.0.132: ".len(), "{}", out[0].len());
        assert!(out[0].lines().count() <= MAX_LINES + 1);
        assert!(out[0].contains("…["), "cut at its bytes: {}", &out[0][out[0].len() - 40..]);

        let many: Vec<String> = (0..MAX_MESSAGES + 5).map(|i| format!("Error: number {i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let out = collect(&refs);
        assert_eq!(out.len(), MAX_MESSAGES + 1);
        assert_eq!(out.last().unwrap(), &format!("preview teambit.react/react-env@1.0.132: not logged: 5 more past the first {MAX_MESSAGES}"));
    }
}
