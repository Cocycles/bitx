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
//!   caller set. Without it bitx's processes see `NODE_OPTIONS` exactly as given.
//! - `BITX_COMMAND`: the bitx command running (`run`, `start`, `build`, …) - what a preload checked in legacy's
//!   `process.argv[2]` (`bit run`), which a Node process under native bitx doesn't have.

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
    fn the_command_is_the_first_word() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(command_of(&args(&["bitx", "run", "my-app"])).as_deref(), Some("run"));
        assert_eq!(command_of(&args(&["bitx", "--token", "t0k", "build"])).as_deref(), Some("build"));
        assert_eq!(command_of(&args(&["bitx", "--version"])), None);
    }
}
