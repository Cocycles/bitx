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
//!   caller set. Without it bitx's processes see `NODE_OPTIONS` as given (but for the flag below).
//! - `BITX_COMMAND`: the bitx command running (`run`, `start`, `build`, …) - what a preload checked in legacy's
//!   `process.argv[2]` (`bit run`), which a Node process under native bitx doesn't have.
//! - `--disable-warning=DEP0040` in `NODE_OPTIONS`, when the Node on PATH takes it (20.11+, 21.3+): the `punycode`
//!   deprecation Bit's runtime and the envs' tools trigger (through their dependencies, never the user's code) printed
//!   by every Node process - ~140 lines of a CI run's log. Every other warning still shows; a `NODE_OPTIONS` that asks
//!   for deprecations (`--trace-deprecation`, `--throw-deprecation`, `--pending-deprecation`) keeps this one too.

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
    if let Some(options) = without_punycode_warning(current.as_deref(), &node_takes_disable_warning) {
        std::env::set_var("NODE_OPTIONS", options);
    }
}

/// The flag that silences the `punycode` deprecation (DEP0040).
const PUNYCODE_WARNING_OFF: &str = "--disable-warning=DEP0040";

/// `NODE_OPTIONS` with the punycode deprecation silenced (appended), when Node takes the flag and nothing in it asks
/// for deprecations; None: left as it is.
fn without_punycode_warning(current: Option<&str>, node_takes_it: &dyn Fn() -> bool) -> Option<String> {
    let current = current.unwrap_or_default().trim();
    let wants_deprecations = ["--trace-deprecation", "--throw-deprecation", "--pending-deprecation", "DEP0040"].iter().any(|f| current.contains(f));
    if wants_deprecations || !node_takes_it() {
        return None;
    }
    Some(if current.is_empty() { PUNYCODE_WARNING_OFF.to_string() } else { format!("{current} {PUNYCODE_WARNING_OFF}") })
}

/// Whether the Node on PATH takes `--disable-warning` (20.11+, 21.3+; an older one refuses to start with it in
/// `NODE_OPTIONS`). Its version is asked once per Node binary (its path, size and time), then read from
/// `~/.bitx/cache/node-versions`.
fn node_takes_disable_warning() -> bool {
    let Some(node) = crate::platform::which("node") else { return false };
    let Ok(meta) = std::fs::metadata(&node) else { return false };
    let stamp = format!("{}\t{}\t{}", node.display(), meta.len(), meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0));
    let cache = crate::platform::bitx_dir().join("cache").join("node-versions");
    let known = std::fs::read_to_string(&cache).unwrap_or_default();
    let version = match known.lines().find_map(|l| l.strip_prefix(&format!("{stamp}\t"))) {
        Some(v) => v.to_string(),
        None => {
            let Ok(out) = std::process::Command::new(&node).arg("--version").stderr(std::process::Stdio::null()).output() else { return false };
            let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() || v.is_empty() {
                return false;
            }
            let kept: Vec<&str> = known.lines().filter(|l| !l.starts_with(&format!("{}\t", node.display()))).collect();
            let _ = std::fs::create_dir_all(cache.parent().unwrap_or(std::path::Path::new(".")));
            let _ = std::fs::write(&cache, format!("{}{stamp}\t{v}\n", kept.iter().map(|l| format!("{l}\n")).collect::<String>()));
            v
        }
    };
    takes_disable_warning(&version)
}

/// `v20.11.0`, `v21.3.0` and later take `--disable-warning`.
fn takes_disable_warning(version: &str) -> bool {
    let mut parts = version.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    major >= 22 || (major == 21 && minor >= 3) || (major == 20 && minor >= 11)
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
    fn the_punycode_deprecation_is_silenced_unless_deprecations_are_asked_for() {
        let yes = || true;
        let no = || false;
        assert_eq!(without_punycode_warning(None, &yes).as_deref(), Some("--disable-warning=DEP0040"));
        assert_eq!(without_punycode_warning(Some("--max-old-space-size=4096"), &yes).as_deref(), Some("--max-old-space-size=4096 --disable-warning=DEP0040"));
        // once (a nested bitx), never with an older Node, nor when deprecations are asked for
        assert_eq!(without_punycode_warning(Some("--disable-warning=DEP0040"), &yes), None);
        assert_eq!(without_punycode_warning(None, &no), None);
        assert_eq!(without_punycode_warning(Some("--trace-deprecation"), &yes), None);
        assert!(takes_disable_warning("v20.11.0") && takes_disable_warning("v21.3.0") && takes_disable_warning("v24.15.0"));
        assert!(!takes_disable_warning("v20.10.0") && !takes_disable_warning("v21.2.0") && !takes_disable_warning("v18.19.1") && !takes_disable_warning(""));
    }

    #[test]
    fn the_command_is_the_first_word() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(command_of(&args(&["bitx", "run", "my-app"])).as_deref(), Some("run"));
        assert_eq!(command_of(&args(&["bitx", "--token", "t0k", "build"])).as_deref(), Some("build"));
        assert_eq!(command_of(&args(&["bitx", "--version"])), None);
    }
}
