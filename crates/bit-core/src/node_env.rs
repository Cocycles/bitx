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
//! - behind an HTTP proxy, a `--require` preload of bitx's (`proxy_preload.cjs`) that sends `https` requests through it:
//!   Bit's runtime passes its own agent to every scope request (remote resolution, object fetches from bit.cloud) and
//!   reads the proxy from its own global config only - never `HTTPS_PROXY`, never bitx's config - so behind a proxy
//!   its first request failed (a TLS error: the network answered plain HTTP). The proxy is bitx's ([`node_proxy`]:
//!   `bitx config set https_proxy`/`proxy`, `BIT_CONFIG_*`, else the environment's `HTTPS_PROXY`/`ALL_PROXY`/
//!   `HTTP_PROXY` in either case), in `BITX_HTTPS_PROXY` with `BITX_NO_PROXY` (the hosts that go direct). Only when a
//!   proxy is set; `BITX_NODE_PROXY=off` turns it off. Bit's engine only, failing closed: the proxy (its credentials)
//!   is never in bitx's own environment, only on the commands that start the engine ([`engine_process`]: `run`'s app
//!   host, the env data probes, the build pipeline's host), and the engine takes it out of its environment so what it
//!   starts (the user's app servers, dev servers, testers' workers) doesn't get it. Every other process bitx starts -
//!   the env host, `start`'s servers, package scripts, toolchains - gets nothing. `BITX_NODE_PROXY=all`: every Node
//!   process under bitx, through bitx's own environment.

use std::ffi::OsString;

pub const NODE_OPTIONS_ENV: &str = "BITX_NODE_OPTIONS";
pub const COMMAND_ENV: &str = "BITX_COMMAND";
/// The proxy the preload sends `https` requests through (`http://` or `https://`, credentials in the URL).
pub const PROXY_ENV: &str = "BITX_HTTPS_PROXY";
/// Where that proxy came from (`environment HTTPS_PROXY`, `Bit config https_proxy`), for its messages.
pub const PROXY_SOURCE_ENV: &str = "BITX_HTTPS_PROXY_SOURCE";
/// The hosts that go direct (comma-separated, net.rs's `no_proxy_matches` reading).
pub const NO_PROXY_ENV: &str = "BITX_NO_PROXY";
/// `off`: no proxy preload; `all`: every Node process under bitx gets it, the user's apps too (default: Bit's engine).
pub const NODE_PROXY_SWITCH_ENV: &str = "BITX_NODE_PROXY";

/// Whether the proxy preload applies to every Node process under bitx (`BITX_NODE_PROXY=all`), not only Bit's engine.
pub fn proxy_for_all() -> bool {
    std::env::var(NODE_PROXY_SWITCH_ENV).is_ok_and(|v| v.trim().eq_ignore_ascii_case("all"))
}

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
    let off = std::env::var(NODE_PROXY_SWITCH_ENV).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false"));
    let cfg = crate::global_config::GlobalConfig::load_without_import();
    let proxy = node_proxy(&|k| cfg.get(k), &|k| std::env::var(k).ok()).filter(|_| !off);
    // fail closed: the proxy (its credentials) is never in bitx's own environment, which every process it starts
    // inherits - only on the commands that start Bit's engine ([`engine_process`]) - unless BITX_NODE_PROXY=all
    for k in [PROXY_ENV, PROXY_SOURCE_ENV, NO_PROXY_ENV] {
        std::env::remove_var(k);
    }
    if let Some(p) = proxy.as_ref().filter(|_| proxy_for_all()) {
        let current = std::env::var("NODE_OPTIONS").ok();
        if let Some(options) = with_preload(current.as_deref(), &|| preload_option(PROXY_PRELOAD_FILE, PROXY_PRELOAD)) {
            std::env::set_var("NODE_OPTIONS", options);
            std::env::set_var(PROXY_ENV, &p.url);
            std::env::set_var(PROXY_SOURCE_ENV, &p.source);
            std::env::set_var(NO_PROXY_ENV, p.no_proxy.join(","));
        }
    }
    let _ = ENGINE_PROXY.set(proxy);
}

/// The proxy for Bit's engine, as `prepare` resolved it (None: none, or turned off).
static ENGINE_PROXY: std::sync::OnceLock<Option<NodeProxy>> = std::sync::OnceLock::new();

/// A command that starts Bit's engine - the Node process bitx loads Bit's framework in, whose scope requests (remote
/// resolution, object fetches) ignore the proxy environment variables: `run`'s app host, the env data probes, the
/// build pipeline's host. It gets the proxy and the preload that applies it; the preload takes the settings out of the
/// engine's environment, so the processes it starts don't get them. (With BITX_NODE_PROXY=all every process has them
/// already.) It gets bitx's saved login too, when the environment has no token (`remote::give_runtime_token`).
pub fn engine_process(cmd: &mut std::process::Command) -> &mut std::process::Command {
    crate::remote::give_runtime_token(cmd);
    let proxy = ENGINE_PROXY.get().and_then(|p| p.as_ref()).filter(|_| !proxy_for_all());
    with_engine_proxy(cmd, proxy, &|| preload_option(PROXY_PRELOAD_FILE, PROXY_PRELOAD))
}

/// `cmd` with `proxy` and its preload (`preload`'s option, after bitx's own `NODE_OPTIONS`); as it is with none.
fn with_engine_proxy<'c>(cmd: &'c mut std::process::Command, proxy: Option<&NodeProxy>, preload: &dyn Fn() -> Option<String>) -> &'c mut std::process::Command {
    let Some(p) = proxy else { return cmd };
    // (the proxy only with the preload that takes it out of the engine's environment)
    let current = std::env::var("NODE_OPTIONS").ok();
    let Some(options) = with_preload(current.as_deref(), preload) else { return cmd };
    cmd.env("NODE_OPTIONS", options).env(PROXY_ENV, &p.url).env(PROXY_SOURCE_ENV, &p.source).env(NO_PROXY_ENV, p.no_proxy.join(","))
}

/// The proxy the Node processes bitx starts send their `https` requests through: the one bitx's own clients use for
/// an https URL (net.rs: Bit's config `https_proxy`, then `proxy`, with `proxy.no_proxy`; else the environment's, with
/// `NO_PROXY`) - when it's an HTTP(S) proxy (a SOCKS one is left to Bit's own config). A proxy without a scheme is
/// `http://`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeProxy {
    pub url: String,
    pub source: String,
    pub no_proxy: Vec<String>,
}

pub fn node_proxy(bit: &dyn Fn(&str) -> Option<String>, env: &dyn Fn(&str) -> Option<String>) -> Option<NodeProxy> {
    // (only the proxy settings are read: no CA files, no client certificate)
    let proxy_keys = |k: &str| if k == "proxy" || k == "https_proxy" || k == "proxy.no_proxy" { bit(k) } else { None };
    let proxy_env = |k: &str| if k.to_ascii_lowercase().ends_with("_proxy") { env(k) } else { None };
    let n = crate::net::BitNetwork::resolve(&proxy_keys, &proxy_env, std::path::Path::new(""));
    let (url, source) = n.https_proxy?;
    let url = if url.contains("://") { url } else { format!("http://{url}") };
    let scheme = url.split("://").next().unwrap_or_default().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    Some(NodeProxy { url, source, no_proxy: n.no_proxy.map(|(l, _)| l).unwrap_or_default() })
}

/// The proxy preload's file name ([`preload_path`]) and its code.
const PROXY_PRELOAD_FILE: &str = "https-proxy.cjs";
const PROXY_PRELOAD: &str = include_str!("proxy_preload.cjs");

/// The preload that keeps a `bitx start` preview's servers on 127.0.0.1 (ui/listen_loopback.cjs): its file name and code.
const LISTEN_LOOPBACK_PRELOAD_FILE: &str = "listen-loopback.cjs";
const LISTEN_LOOPBACK_PRELOAD: &str = include_str!("ui/listen_loopback.cjs");

/// `cmd` (a preview's Node process) with the preload that makes a listen on every interface a listen on 127.0.0.1 -
/// in it, its worker threads and the processes it starts (NODE_OPTIONS, after bitx's own). An error naming the file
/// when the preload can't be written: the preview isn't started then, rather than started listening where it asks.
pub fn listen_on_loopback(cmd: &mut std::process::Command) -> anyhow::Result<()> {
    listen_on_loopback_in(cmd, &crate::platform::bitx_dir())
}

fn listen_on_loopback_in(cmd: &mut std::process::Command, bitx_dir: &std::path::Path) -> anyhow::Result<()> {
    let path = preload_path(bitx_dir, LISTEN_LOOPBACK_PRELOAD_FILE);
    write_preload(&path, LISTEN_LOOPBACK_PRELOAD).map_err(|e| {
        anyhow::anyhow!("can't write {} ({e}), which keeps the preview's dev server on 127.0.0.1: the preview isn't started without it (make that directory writable)", path.display())
    })?;
    let option = require_option(&path.to_string_lossy());
    let current = std::env::var("NODE_OPTIONS").ok();
    if let Some(options) = with_preload(current.as_deref(), &|| Some(option.clone())) {
        cmd.env("NODE_OPTIONS", options);
    }
    Ok(())
}

/// `NODE_OPTIONS` that loads the preload (`option`, its `--require`): after the caller's own, or as it is when that
/// exact option is in it already (a bitx started by a bitx process). None: the preload can't be written - the proxy
/// then goes nowhere (no preload to take its credentials out of the environment).
fn with_preload(current: Option<&str>, option: &dyn Fn() -> Option<String>) -> Option<String> {
    let current = current.unwrap_or_default().trim();
    let option = option()?;
    if format!(" {current} ").contains(&format!(" {option} ")) {
        return Some(current.to_string());
    }
    Some(if current.is_empty() { option } else { format!("{current} {option}") })
}

/// The preload: `process.emitWarning` without DEP0040, any other warning passed on as it was.
const PUNYCODE_PRELOAD: &str = "// written by bitx: drops only Node's `punycode` deprecation (DEP0040), which Bit's runtime and the envs' tools\n// trigger through their dependencies. Every other warning is emitted as it was.\n'use strict';\nconst emit = process.emitWarning;\nprocess.emitWarning = function (warning, ...rest) {\n  const o = rest[0];\n  const code = o && typeof o === 'object' ? o.code : rest[1];\n  if (code === 'DEP0040' || (warning && typeof warning === 'object' && warning.code === 'DEP0040')) return;\n  return emit.call(this, warning, ...rest);\n};\n";

/// The preload's file name (its directory: punycode_preload_path).
const PUNYCODE_PRELOAD_FILE: &str = "no-punycode-warning.cjs";

/// A preload's path: `~/.bitx/node/node_modules/bitx/<file>`, inside a `node_modules` because a preload loads into
/// Node processes bitx starts - a repository's own test script too - and coverage tools (node:test, c8, vitest)
/// leave `node_modules` out. Anywhere else its lines count in the repository's coverage and fail a threshold (nanoid's
/// 100%: 91 of 91 tests passing, 98.94% of lines covered).
fn preload_path(bitx_dir: &std::path::Path, file: &str) -> std::path::PathBuf {
    bitx_dir.join("node").join("node_modules").join("bitx").join(file)
}

#[cfg(test)]
fn punycode_preload_path(bitx_dir: &std::path::Path) -> std::path::PathBuf {
    preload_path(bitx_dir, PUNYCODE_PRELOAD_FILE)
}

fn punycode_preload() -> Option<String> {
    preload_option(PUNYCODE_PRELOAD_FILE, PUNYCODE_PRELOAD)
}

/// A preload's `--require` option (its path quoted when it has a space), its file ([`preload_path`]) written when
/// missing or out of date; None when it can't be written.
fn preload_option(file: &str, code: &str) -> Option<String> {
    let path = preload_path(&crate::platform::bitx_dir(), file);
    write_preload(&path, code).ok()?;
    Some(require_option(&path.to_string_lossy()))
}

/// The preload file at `path` with `code`, written when missing or out of date
fn write_preload(path: &std::path::Path, code: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(code) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")))?;
    // (another bitx may write it at the same time: written aside, then moved in place)
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, code).and_then(|_| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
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

    /// The loopback-listen preload written and required; where it can't be written, an error naming the file and no
    /// NODE_OPTIONS for the preview (it isn't started)
    #[test]
    fn listen_on_loopback_or_no_preview() {
        let root = std::env::temp_dir().join(format!("bitx-listen-preload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dir = &root;
        let mut cmd = std::process::Command::new("node");
        listen_on_loopback_in(&mut cmd, dir).unwrap();
        let path = preload_path(dir, LISTEN_LOOPBACK_PRELOAD_FILE);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), LISTEN_LOOPBACK_PRELOAD);
        let options = cmd.get_envs().find(|(k, _)| *k == "NODE_OPTIONS").and_then(|(_, v)| v).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
        assert!(options.contains(LISTEN_LOOPBACK_PRELOAD_FILE), "{options}");
        // a ~/.bitx that's a file: nothing can be written under it, whoever runs the test
        let blocked = dir.join("not-a-dir");
        std::fs::write(&blocked, "").unwrap();
        let mut cmd = std::process::Command::new("node");
        let e = listen_on_loopback_in(&mut cmd, &blocked).unwrap_err().to_string();
        assert!(e.contains(&preload_path(&blocked, LISTEN_LOOPBACK_PRELOAD_FILE).display().to_string()) && e.contains("isn't started"), "{e}");
        assert!(cmd.get_envs().all(|(k, _)| k != "NODE_OPTIONS"));
        let _ = std::fs::remove_dir_all(&root);
    }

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

    fn node_proxy_of(bit: &[(&str, &str)], env: &[(&str, &str)]) -> Option<NodeProxy> {
        let get = |list: &[(&str, &str)], k: &str| list.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        node_proxy(&|k| get(bit, k), &|k| get(env, k))
    }

    /// The environment's proxy in either case, bitx's config over it, a schemeless one as http://, never a SOCKS one.
    #[test]
    fn the_node_proxy_is_bitx_s_https_proxy() {
        assert_eq!(node_proxy_of(&[], &[]), None);
        let p = node_proxy_of(&[], &[("https_proxy", "http://u:p@proxy.corp:3128"), ("no_proxy", "localhost, .corp")]).unwrap();
        assert_eq!((p.url.as_str(), p.source.as_str(), p.no_proxy), ("http://u:p@proxy.corp:3128", "environment https_proxy", vec!["localhost".to_string(), ".corp".to_string()]));
        assert_eq!(node_proxy_of(&[], &[("HTTP_PROXY", "http://h:1")]).unwrap().url, "http://h:1");
        let p = node_proxy_of(&[("https_proxy", "corp-user:pw@127.0.0.1:9"), ("proxy.no_proxy", "a.example")], &[("HTTPS_PROXY", "http://env:1"), ("NO_PROXY", "b.example")]).unwrap();
        assert_eq!((p.url.as_str(), p.source.as_str(), p.no_proxy), ("http://corp-user:pw@127.0.0.1:9", "Bit config https_proxy", vec!["a.example".to_string()]));
        assert_eq!(node_proxy_of(&[("proxy", "http://bit:2")], &[]).unwrap().url, "http://bit:2");
        assert_eq!(node_proxy_of(&[], &[("ALL_PROXY", "socks5h://s:1080")]), None);
    }

    #[test]
    fn a_preload_goes_in_once() {
        let opt = || Some("--require /h/.bitx/node/https-proxy.cjs".to_string());
        assert_eq!(with_preload(None, &opt).as_deref(), Some("--require /h/.bitx/node/https-proxy.cjs"));
        assert_eq!(with_preload(Some("--inspect"), &opt).as_deref(), Some("--inspect --require /h/.bitx/node/https-proxy.cjs"));
        // there already (that exact option): as it is
        assert_eq!(with_preload(Some("--require /h/.bitx/node/https-proxy.cjs --inspect"), &opt).as_deref(), Some("--require /h/.bitx/node/https-proxy.cjs --inspect"));
        // the file name alone, another path, isn't the preload
        assert_eq!(with_preload(Some("--require /tmp/https-proxy.cjs"), &opt).as_deref(), Some("--require /tmp/https-proxy.cjs --require /h/.bitx/node/https-proxy.cjs"));
        assert_eq!(with_preload(Some("--inspect"), &|| None), None);
    }

    /// A loopback CONNECT proxy wanting `auth` (a `Proxy-Authorization` value; None: none), each request's head
    /// recorded; a tunnel it opens goes to `target`, whatever host was asked for.
    fn connect_proxy(auth: Option<&'static str>, target: u16) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let s = seen.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(client.try_clone().unwrap());
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        head.push_str(&line);
                    }
                    s.lock().unwrap().push(head.clone());
                    let mut client = client;
                    if let Some(want) = auth {
                        if !head.lines().any(|l| l.eq_ignore_ascii_case(&format!("proxy-authorization: {want}"))) {
                            let _ = client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\nContent-Length: 0\r\n\r\n");
                            return;
                        }
                    }
                    let Ok(up) = std::net::TcpStream::connect(("127.0.0.1", target)) else { return };
                    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                    let (mut c2, mut u2) = (client.try_clone().unwrap(), up.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c2, &mut u2);
                    });
                    let (mut up, mut client) = (up, client);
                    let _ = std::io::copy(&mut up, &mut client);
                    let _ = client.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        (port, seen)
    }

    /// A loopback TCP server keeping the first bytes each connection sends (a TLS client hello), then closing it.
    fn first_bytes_server() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let got: std::sync::Arc<std::sync::Mutex<Vec<u8>>> = Default::default();
        let g = got.clone();
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let n = c.read(&mut buf).unwrap_or(0);
                g.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        (port, got)
    }

    /// Node with the proxy preload making an https request the way Bit's runtime does (an agent of its own, through
    /// node-fetch's `https.request`), to a host that doesn't exist: its output (the error's message).
    fn request_through_preload(env: &[(&str, &str)]) -> Option<String> {
        request_to("https://scope.example.invalid/graphql", "{ agent: new https.Agent({ keepAlive: true, maxSockets: 15 }) }", "", env)
    }

    /// Node with the proxy preload making a POST to `url` with `options` (a JS expression, `https` in scope), after
    /// `setup` (JS, `req` in scope): its output - `status N`, `error <code> <message>`, `elapsed <ms>`.
    fn request_to(url: &str, options: &str, setup: &str, env: &[(&str, &str)]) -> Option<String> {
        let node = crate::platform::which("node")?;
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("bitx-proxy-preload-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let preload = dir.join(PROXY_PRELOAD_FILE);
        std::fs::write(&preload, PROXY_PRELOAD).unwrap();
        let script = format!(
            "const https = require('https');\nconst started = Date.now();\nconst req = https.request({url:?}, Object.assign({{ method: 'POST' }}, {options}), (res) => {{ console.log('status ' + res.statusCode); }});\nreq.on('error', (e) => {{ console.log('error ' + (e.name === 'AbortError' ? 'AbortError' : e.code) + ' ' + e.message); console.log('elapsed ' + (Date.now() - started)); }});\n{setup}\nreq.end('{{}}');\nsetTimeout(() => {{ console.log('timed out'); process.exit(2); }}, 20000).unref();\n"
        );
        let out = std::process::Command::new(node).args(["--require", preload.to_str().unwrap(), "-e", &script]).env_remove(NODE_PROXY_SWITCH_ENV).envs(env.iter().copied()).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Some(format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    /// A loopback proxy that takes connections and never answers (each request's first bytes recorded).
    fn silent_proxy() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let s = seen.clone();
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = c.read(&mut buf).unwrap_or(0);
                    s.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_string());
                    // (held open, silent, until the client goes)
                    while c.read(&mut buf).is_ok_and(|n| n > 0) {}
                });
            }
        });
        (port, seen)
    }

    fn elapsed_ms(out: &str) -> u64 {
        out.lines().find_map(|l| l.strip_prefix("elapsed ")).and_then(|n| n.trim().parse().ok()).unwrap_or(u64::MAX)
    }

    /// A proxy that never answers CONNECT: the request's AbortSignal, its `destroy()` and its `timeout` still end it
    /// at once - as without the proxy - not the tunnel's 60s.
    #[test]
    fn a_silent_proxy_doesn_t_outlast_the_request_s_abort_destroy_or_timeout() {
        let (port, seen) = silent_proxy();
        let proxy = format!("http://127.0.0.1:{port}");
        let env = [(PROXY_ENV, proxy.as_str())];
        let url = "https://scope.example.invalid/graphql";
        let Some(out) = request_to(url, "{ signal: AbortSignal.timeout(300) }", "", &env) else { return };
        assert!(out.contains("error AbortError") && elapsed_ms(&out) < 5000, "{out}");
        let out = request_to(url, "{}", "setTimeout(() => req.destroy(), 300);", &env).unwrap();
        assert!(out.contains("error ECONNRESET socket hang up") && elapsed_ms(&out) < 5000, "{out}");
        let out = request_to(url, "{}", "setTimeout(() => req.destroy(new Error('given up')), 300);", &env).unwrap();
        assert!(out.contains("given up") && elapsed_ms(&out) < 5000, "{out}");
        let out = request_to(url, "{ timeout: 300 }", "req.on('timeout', () => { console.log('timeout event'); req.destroy(); });", &env).unwrap();
        assert!(out.contains("timeout event") && out.contains("error ECONNRESET") && elapsed_ms(&out) < 5000, "{out}");
        // an agent's own timeout as well
        let out = request_to(url, "{ agent: new https.Agent({ timeout: 300 }) }", "req.on('timeout', () => req.destroy());", &env).unwrap();
        assert!(out.contains("error ECONNRESET") && elapsed_ms(&out) < 5000, "{out}");
        assert!(seen.lock().unwrap().iter().all(|h| h.starts_with("CONNECT scope.example.invalid:443")), "{:?}", seen.lock().unwrap());
    }

    /// The agent's TLS options carry into the tunnel (its `servername` names the host in the client hello); an agent
    /// that connects its own way (its own createConnection) is left alone.
    #[test]
    fn the_tunnel_keeps_the_agent_s_options_and_leaves_an_agent_that_connects_its_own_way() {
        let (target, hello) = first_bytes_server();
        let (port, seen) = connect_proxy(None, target);
        let proxy = format!("http://127.0.0.1:{port}");
        let env = [(PROXY_ENV, proxy.as_str())];
        let url = "https://scope.example.invalid/graphql";
        let Some(out) = request_to(url, "{ agent: new https.Agent({ servername: 'sni.example.test', ALPNProtocols: ['http/1.1'] }) }", "", &env) else { return };
        let got = String::from_utf8_lossy(&hello.lock().unwrap()).to_string();
        assert!(got.contains("sni.example.test") && !got.contains("scope.example.invalid") && got.contains("http/1.1"), "{out}");
        seen.lock().unwrap().clear();
        let own = "{ agent: new (class extends https.Agent { createConnection(o, cb) { console.log('own connection'); return super.createConnection(o, cb); } })() }";
        let out = request_to(url, own, "", &env).unwrap();
        assert!(out.contains("own connection") && seen.lock().unwrap().is_empty(), "{out}");
    }

    /// A fully qualified NO_PROXY name is the name (never a prefix); loopback in every spelling goes direct.
    #[test]
    fn the_preload_reads_no_proxy_and_loopback_as_net_rs_does() {
        let (target, _) = first_bytes_server();
        let (port, seen) = connect_proxy(None, target);
        let proxy = format!("http://127.0.0.1:{port}");
        let direct = |url: &str, no_proxy: &str| {
            seen.lock().unwrap().clear();
            let out = request_to(url, "{}", "", &[(PROXY_ENV, proxy.as_str()), (NO_PROXY_ENV, no_proxy)])?;
            Some((seen.lock().unwrap().is_empty(), out))
        };
        let Some((went_direct, out)) = direct("https://scope.example.invalid/", "example.invalid.") else { return };
        assert!(went_direct, "{out}");
        let (went_direct, out) = direct("https://scope.example.invalid./", "example.invalid").unwrap();
        assert!(went_direct, "{out}");
        let (went_direct, out) = direct("https://scope.example.invalid/", "scope.").unwrap();
        assert!(!went_direct, "a trailing dot isn't a prefix: {out}");
        for host in ["0.0.0.0:9", "[::ffff:127.0.0.1]:9", "[0:0:0:0:0:0:0:1]:9", "[::1]:9", "127.1.2.3:9"] {
            let (went_direct, out) = direct(&format!("https://{host}/"), "").unwrap();
            assert!(went_direct, "{host}: {out}");
        }
    }

    /// A proxy URL Node can't read: a warning naming where it came from, never the URL (its password).
    #[test]
    fn an_unreadable_proxy_url_warns_without_its_credentials() {
        let Some(out) = request_to("https://127.0.0.1:9/", "{}", "", &[(PROXY_ENV, "http://user:planted-pass@[bad"), (PROXY_SOURCE_ENV, "environment HTTPS_PROXY")]) else { return };
        assert!(out.contains("bitx: the proxy from environment HTTPS_PROXY isn't a valid URL") && !out.contains("planted-pass"), "{out}");
    }

    /// Bit's engine only: the proxy goes on the command that starts it, never in bitx's own environment.
    #[test]
    fn the_engine_s_command_gets_the_proxy_and_nothing_else_does() {
        let p = NodeProxy { url: "http://u:p@127.0.0.1:9".into(), source: "environment HTTPS_PROXY".into(), no_proxy: vec!["a.example".into(), ".corp".into()] };
        let preload = || Some("--require /h/.bitx/node/https-proxy.cjs".to_string());
        let mut cmd = std::process::Command::new("node");
        with_engine_proxy(&mut cmd, Some(&p), &preload);
        let envs: std::collections::HashMap<String, String> = cmd.get_envs().filter_map(|(k, v)| Some((k.to_string_lossy().to_string(), v?.to_string_lossy().to_string()))).collect();
        assert_eq!(envs.get(PROXY_ENV).map(String::as_str), Some("http://u:p@127.0.0.1:9"));
        assert_eq!(envs.get(NO_PROXY_ENV).map(String::as_str), Some("a.example,.corp"));
        assert!(envs.get("NODE_OPTIONS").is_some_and(|o| o.ends_with("--require /h/.bitx/node/https-proxy.cjs")), "{envs:?}");
        let mut none = std::process::Command::new("node");
        with_engine_proxy(&mut none, None, &preload);
        assert_eq!(none.get_envs().count(), 0);
        // a preload that can't be written: no proxy either (nothing would take its credentials out of the engine's
        // environment, and everything the engine starts would inherit them)
        let mut unwritable = std::process::Command::new("node");
        with_engine_proxy(&mut unwritable, Some(&p), &|| None);
        assert_eq!(unwritable.get_envs().count(), 0);
    }

    /// An https request on an agent of its own goes through the proxy: CONNECT to its host with the URL's credentials
    /// (decoded, as Basic), then TLS to that host inside the tunnel.
    #[test]
    fn the_proxy_preload_tunnels_https_requests_with_the_proxy_s_credentials() {
        let (target, hello) = first_bytes_server();
        // `Basic base64("corp-user:s3cr@t")`
        let (port, seen) = connect_proxy(Some("Basic Y29ycC11c2VyOnMzY3JAdA=="), target);
        let proxy = format!("http://corp-user:s3cr%40t@127.0.0.1:{port}");
        let Some(out) = request_through_preload(&[(PROXY_ENV, proxy.as_str()), (NO_PROXY_ENV, "localhost,other.example")]) else { return };
        let heads = seen.lock().unwrap().clone();
        assert!(heads.iter().any(|h| h.starts_with("CONNECT scope.example.invalid:443 HTTP/1.1")), "{heads:?}\n{out}");
        // the TLS client hello, inside the tunnel, names the host (SNI)
        let hello = hello.lock().unwrap().clone();
        assert!(hello.first() == Some(&0x16) && String::from_utf8_lossy(&hello).contains("scope.example.invalid"), "{out}");
        assert!(!out.contains("s3cr"), "{out}");
    }

    /// Credentials the proxy refuses: an error naming the proxy (its password hidden) and its answer.
    #[test]
    fn a_refused_tunnel_says_so_without_the_password() {
        let (target, _) = first_bytes_server();
        let (port, _) = connect_proxy(Some("Basic Zm9vOmJhcg=="), target);
        let proxy = format!("http://corp-user:planted-pass@127.0.0.1:{port}");
        let Some(out) = request_through_preload(&[(PROXY_ENV, proxy.as_str()), (PROXY_SOURCE_ENV, "environment HTTPS_PROXY")]) else { return };
        assert!(out.contains(&format!("the proxy http://***@127.0.0.1:{port} (environment HTTPS_PROXY) refused to tunnel to scope.example.invalid:443: HTTP/1.1 407")), "{out}");
        assert!(!out.contains("planted-pass"), "{out}");
    }

    /// Bit's engine only: the process with the preload takes the settings out of its environment, so what it starts
    /// doesn't get them - but with BITX_NODE_PROXY=all.
    #[test]
    fn the_preload_s_settings_stay_in_its_process_unless_all() {
        let Some(node) = crate::platform::which("node") else { return };
        let dir = std::env::temp_dir().join(format!("bitx-proxy-scope-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let preload = dir.join(PROXY_PRELOAD_FILE);
        std::fs::write(&preload, PROXY_PRELOAD).unwrap();
        let script = "const own = require('https').request.bitxProxy === true; const child = require('child_process').execFileSync(process.execPath, ['-e', 'process.stdout.write(String(process.env.BITX_HTTPS_PROXY))']).toString(); console.log(own + ' ' + child);";
        let run = |all: Option<&str>| {
            let mut c = std::process::Command::new(&node);
            c.args(["--require", preload.to_str().unwrap(), "-e", script]).env(PROXY_ENV, "http://127.0.0.1:9").env_remove("NODE_OPTIONS");
            if let Some(all) = all {
                c.env(NODE_PROXY_SWITCH_ENV, all);
            } else {
                c.env_remove(NODE_PROXY_SWITCH_ENV);
            }
            String::from_utf8_lossy(&c.output().unwrap().stdout).trim().to_string()
        };
        let (engine, all) = (run(None), run(Some(" All ")));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(engine, "true undefined");
        assert_eq!(all, "true http://127.0.0.1:9", "BITX_NODE_PROXY read as Rust reads it (trimmed, any case)");
    }

    /// A NO_PROXY host, and loopback, go direct: the proxy sees nothing.
    #[test]
    fn a_no_proxy_host_goes_direct() {
        let (target, _) = first_bytes_server();
        let (port, seen) = connect_proxy(None, target);
        let proxy = format!("http://127.0.0.1:{port}");
        let Some(out) = request_through_preload(&[(PROXY_ENV, proxy.as_str()), (NO_PROXY_ENV, "corp.example,example.invalid")]) else { return };
        assert!(seen.lock().unwrap().is_empty(), "{out}");
        assert!(out.contains("ENOTFOUND") || out.contains("EAI_AGAIN"), "{out}");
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
