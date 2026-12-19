//! What every Node.js process bitx starts gets in its environment, for hosts that load their own code into them
//! (a sandbox's network guard, a scrub of secrets from apps' environments).
//!
//! bitx never clears or rebuilds a child's environment: every process it starts - the apps of `run`, the dev
//! servers and previews of `start`, the env host, Bit's runtime, build tasks, testers, package scripts and what they
//! start - inherits bitx's own, `NODE_OPTIONS` included (the one change: an install's lifecycle scripts don't get
//! bitx's `BIT_*` tokens). On top of that:
//!
//! - `BITX_NODE_OPTIONS`: Node options bitx puts in front of `NODE_OPTIONS` (once) before it starts anything, so a
//!   preload (`--require /path/guard.cjs`) runs first in every Node process under bitx, whatever `NODE_OPTIONS` the
//!   caller set. Without it bitx's processes see `NODE_OPTIONS` as given (but for the preload below).
//! - `BITX_COMMAND`: the bitx command running (`run`, `start`, `build`, …) - what a preload checked in legacy's
//!   `process.argv[2]` (`bit run`), which a Node process under native bitx doesn't have.
//! - a `--require` preload of bitx's in `NODE_OPTIONS` (after the caller's own) that drops only the `punycode`
//!   deprecation (DEP0040): Bit's runtime and the envs' tools trigger it through their dependencies, never the user's
//!   code, and every Node process printed it - ~140 lines of a CI run's log. Every other warning still shows, on
//!   every Node version (a preload, not a flag an older Node refuses); a `NODE_OPTIONS` that asks for deprecations
//!   (`--trace-deprecation`, `--throw-deprecation`, `--pending-deprecation`) gets no preload.

use std::ffi::OsString;

pub const NODE_OPTIONS_ENV: &str = "BITX_NODE_OPTIONS";
pub const COMMAND_ENV: &str = "BITX_COMMAND";

/// `NODE_OPTIONS` with `prefix` in front - unless it's there already (a bitx started by a bitx process).
pub fn with_prefix(prefix: &str, current: Option<&str>) -> String {
    let prefix = prefix.trim();
    let current = current.unwrap_or_default().trim();
    if prefix.is_empty() || current == prefix || current.starts_with(&format!("{prefix} ")) {
        return current.to_string();
    }
    if current.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix} {current}")
    }
}

/// The command a bitx command line runs: its first word that isn't a flag (None: `bitx`, `bitx --version`).
pub fn command_of(args: &[OsString]) -> Option<String> {
    let mut words = args.iter().skip(1).filter_map(|a| a.to_str());
    while let Some(a) = words.next() {
        // (the global flag that takes a value)
        if a == "--token" {
            words.next();
            continue;
        }
        if !a.starts_with('-') {
            return Some(a.to_string());
        }
    }
    None
}

/// Sets bitx's own `NODE_OPTIONS` (`BITX_NODE_OPTIONS` first) and `BITX_COMMAND`, which every process it starts
/// inherits. Called first thing in `main`, before any thread starts.
pub fn prepare(args: &[OsString]) {
    if let Some(cmd) = command_of(args) {
        std::env::set_var(COMMAND_ENV, cmd);
    }
    if let Some(prefix) = std::env::var(NODE_OPTIONS_ENV).ok().filter(|p| !p.trim().is_empty()) {
        let current = std::env::var("NODE_OPTIONS").ok();
        std::env::set_var("NODE_OPTIONS", with_prefix(&prefix, current.as_deref()));
    }
    let current = std::env::var("NODE_OPTIONS").ok();
    if let Some(options) = without_punycode_warning(current.as_deref(), &punycode_preload) {
        std::env::set_var("NODE_OPTIONS", options);
    }
}

/// The preload: `process.emitWarning` without DEP0040, any other warning passed on as it was.
const PUNYCODE_PRELOAD: &str = "// written by bitx: drops only Node's `punycode` deprecation (DEP0040), which Bit's runtime and the envs' tools\n// trigger through their dependencies. Every other warning is emitted as it was.\n'use strict';\nconst emit = process.emitWarning;\nprocess.emitWarning = function (warning, ...rest) {\n  const o = rest[0];\n  const code = o && typeof o === 'object' ? o.code : rest[1];\n  if (code === 'DEP0040' || (warning && typeof warning === 'object' && warning.code === 'DEP0040')) return;\n  return emit.call(this, warning, ...rest);\n};\n";

/// The preload's file name (its directory: punycode_preload_path).
const PUNYCODE_PRELOAD_FILE: &str = "no-punycode-warning.cjs";

/// The preload's path: `~/.bitx/node/node_modules/bitx/`, inside a `node_modules` because the preload loads into
/// every Node process bitx starts - a repository's own test script too - and coverage tools (node:test, c8, vitest)
/// leave `node_modules` out. Anywhere else its lines count in the repository's coverage and fail a threshold (nanoid's
/// 100%: 91 of 91 tests passing, 98.94% of lines covered).
fn punycode_preload_path(bitx_dir: &std::path::Path) -> std::path::PathBuf {
    bitx_dir.join("node").join("node_modules").join("bitx").join(PUNYCODE_PRELOAD_FILE)
}

/// The preload's `--require` option (its path quoted when it has a space), written when missing or out of date; None
/// when it can't be written.
fn punycode_preload() -> Option<String> {
    let path = punycode_preload_path(&crate::platform::bitx_dir());
    if std::fs::read_to_string(&path).ok().as_deref() != Some(PUNYCODE_PRELOAD) {
        std::fs::create_dir_all(path.parent()?).ok()?;
        // (another bitx may write it at the same time: written aside, then moved in place)
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, PUNYCODE_PRELOAD).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    Some(require_option(&path.to_string_lossy()))
}

/// `--require <path>` as `NODE_OPTIONS` reads it: a path with a space or a quote quoted, and inside the quotes `\`
/// and `"` escaped (Node's parser reads a backslash there as an escape: a Windows path would lose its separators).
fn require_option(path: &str) -> String {
    if !path.contains([' ', '"', '\'']) {
        return format!("--require {path}");
    }
    format!("--require \"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `NODE_OPTIONS` with the preload (`preload`'s option) after the caller's own, unless it's there already (a bitx
/// started by a bitx process) or the options ask for deprecations; None: left as it is.
fn without_punycode_warning(current: Option<&str>, preload: &dyn Fn() -> Option<String>) -> Option<String> {
    let current = current.unwrap_or_default().trim();
    let wants_deprecations = ["--trace-deprecation", "--throw-deprecation", "--pending-deprecation"].iter().any(|f| current.contains(f));
    if wants_deprecations || current.contains(PUNYCODE_PRELOAD_FILE) {
        return None;
    }
    let option = preload()?;
    Some(if current.is_empty() { option } else { format!("{current} {option}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_goes_first_once() {
        assert_eq!(with_prefix("--require /g.cjs", None), "--require /g.cjs");
        assert_eq!(with_prefix("--require /g.cjs", Some("--max-old-space-size=4096")), "--require /g.cjs --max-old-space-size=4096");
        // a nested bitx doesn't add it again
        assert_eq!(with_prefix("--require /g.cjs", Some("--require /g.cjs --max-old-space-size=4096")), "--require /g.cjs --max-old-space-size=4096");
        assert_eq!(with_prefix("--require /g.cjs", Some("--require /g.cjs")), "--require /g.cjs");
        // a NODE_OPTIONS that merely mentions it later still gets it first
        assert_eq!(with_prefix("--require /g.cjs", Some("--inspect --require /g.cjs")), "--require /g.cjs --inspect --require /g.cjs");
        assert_eq!(with_prefix("  ", Some("--inspect")), "--inspect");
    }

    /// The guarantee the module doc makes: no process bitx starts gets a cleared environment, or a NODE_OPTIONS
    /// other than bitx's own - a change that does breaks this, not a sandbox's preload silently.
    #[test]
    fn no_spawn_clears_the_environment_or_sets_node_options() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut offenders = Vec::new();
        let mut stack = vec![root.join("bit-core/src"), root.join("bit-cli/src"), root.join("bit-pnpm/src")];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && p.file_name().is_some_and(|n| n != "node_env.rs") {
                    let text = std::fs::read_to_string(&p).unwrap_or_default();
                    for bad in [".env_clear()", "env_remove(\"NODE_OPTIONS\")", ".env(\"NODE_OPTIONS\"", "remove_var(\"NODE_OPTIONS\")", "set_var(\"NODE_OPTIONS\""] {
                        if text.contains(bad) {
                            offenders.push(format!("{}: {bad}", p.display()));
                        }
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "NODE_OPTIONS must reach every Node process bitx starts (see node_env.rs): {offenders:?}");
    }

    #[test]
    fn the_punycode_preload_goes_after_the_callers_options_once() {
        let preload = || Some("--require /h/.bitx/node/no-punycode-warning.cjs".to_string());
        assert_eq!(without_punycode_warning(None, &preload).as_deref(), Some("--require /h/.bitx/node/no-punycode-warning.cjs"));
        assert_eq!(without_punycode_warning(Some("--max-old-space-size=4096"), &preload).as_deref(), Some("--max-old-space-size=4096 --require /h/.bitx/node/no-punycode-warning.cjs"));
        // once (a nested bitx), and not when deprecations are asked for
        assert_eq!(without_punycode_warning(Some("--require /h/.bitx/node/no-punycode-warning.cjs"), &preload), None);
        assert_eq!(without_punycode_warning(Some("--trace-deprecation"), &preload), None);
        assert_eq!(without_punycode_warning(None, &|| None), None);
    }

    #[test]
    fn a_preload_path_with_a_space_or_a_quote_is_quoted_and_escaped() {
        assert_eq!(require_option("/home/dev/.bitx/node/p.cjs"), "--require /home/dev/.bitx/node/p.cjs");
        // a Windows path needs no quoting without a space: NODE_OPTIONS reads its backslashes as they are
        assert_eq!(require_option(r"C:\Users\dev\.bitx\node\p.cjs"), r"--require C:\Users\dev\.bitx\node\p.cjs");
        assert_eq!(require_option(r"C:\Users\John Doe\.bitx\node\p.cjs"), r#"--require "C:\\Users\\John Doe\\.bitx\\node\\p.cjs""#);
        assert_eq!(require_option(r#"/home/a"b c/p.cjs"#), r#"--require "/home/a\"b c/p.cjs""#);
    }

    /// Node reads the quoted, escaped option back as the path it was (Windows-style separators and a space).
    #[test]
    fn node_reads_the_escaped_option_back() {
        let Some(node) = crate::platform::which("node") else { return };
        let dir = std::env::temp_dir().join(format!("bitx punycode {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let preload = dir.join("p\"q.cjs");
        if std::fs::write(&preload, "process.stdout.write('loaded');").is_err() {
            return;
        }
        let out = std::process::Command::new(node).env("NODE_OPTIONS", require_option(&preload.to_string_lossy())).args(["-e", ""]).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "loaded", "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Node runs the preload: DEP0040 is gone, any other deprecation still shows.
    #[test]
    fn the_preload_drops_only_dep0040() {
        let Some(node) = crate::platform::which("node") else { return };
        let dir = std::env::temp_dir().join(format!("bitx-punycode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let preload = dir.join(PUNYCODE_PRELOAD_FILE);
        std::fs::write(&preload, PUNYCODE_PRELOAD).unwrap();
        let out = std::process::Command::new(node)
            .args(["--require", preload.to_str().unwrap(), "-e", "process.emitWarning('gone', 'DeprecationWarning', 'DEP0040'); process.emitWarning('also gone', { type: 'DeprecationWarning', code: 'DEP0040' }); process.emitWarning('kept', 'DeprecationWarning', 'DEP9999')"])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!err.contains("gone") && err.contains("kept") && err.contains("DEP9999"), "{err}");
    }

    /// A repository's own test run with coverage (node:test, what nanoid's `bnt --coverage 100` runs) doesn't count
    /// the preload: its path is in a `node_modules`, which coverage leaves out. (At `~/.bitx/node/` its lines counted:
    /// nanoid's 100% threshold failed with every test passing.)
    #[test]
    fn a_repos_test_coverage_leaves_the_preload_out() {
        let Some(node) = crate::platform::which("node") else { return };
        let root = std::env::temp_dir().join(format!("bitx-punycode-coverage-{}", std::process::id()));
        let (bitx_dir, repo) = (root.join(".bitx"), root.join("repo"));
        let preload = punycode_preload_path(&bitx_dir);
        std::fs::create_dir_all(preload.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(&preload, PUNYCODE_PRELOAD).unwrap();
        std::fs::write(repo.join("index.js"), "exports.one = () => 1;\n").unwrap();
        std::fs::write(repo.join("index.test.js"), "const { test } = require('node:test');\nconst assert = require('node:assert');\ntest('one', () => assert.equal(require('./index.js').one(), 1));\n").unwrap();
        let out = std::process::Command::new(node)
            .current_dir(&repo)
            .env("NODE_OPTIONS", require_option(&preload.to_string_lossy()))
            .args(["--test", "--experimental-test-coverage", "index.test.js"])
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let report = String::from_utf8_lossy(&out.stdout);
        // (a Node without test coverage prints no report: nothing to check)
        if !report.contains("all files") {
            return;
        }
        assert!(out.status.success() && report.contains("index.js") && !report.contains(PUNYCODE_PRELOAD_FILE), "{report}");
    }

    #[test]
    fn the_command_is_the_first_word() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(command_of(&args(&["bitx", "run", "my-app"])).as_deref(), Some("run"));
        assert_eq!(command_of(&args(&["bitx", "--token", "t0k", "build"])).as_deref(), Some("build"));
        assert_eq!(command_of(&args(&["bitx", "--version"])), None);
    }
}
