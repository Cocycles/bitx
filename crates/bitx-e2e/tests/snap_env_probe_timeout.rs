//! A snap asks the envs it has no recorded answer for what they record (env_aspects.rs prewarm: Bit's runtime
//! loading each env in a probe workspace). Offline, Bit's runtime asked for an env version the machine doesn't have
//! waits on its remote for ever, without a word, at 0% CPU - and the snap waited with it. The probe now has a
//! watchdog: one that answers nothing for BITX_ENV_PROBE_TIMEOUT is stopped (its process group), its envs aren't
//! asked again by a new probe - never a hang. An env that couldn't be asked at all (its probe stopped, or offline: Bit
//! would install its capsule from the registry) records nothing a snap can trust: the snap goes on only for
//! components whose parent recorded exactly that env (its data reused), and is refused otherwise - never another
//! env's build tasks in a new Version. A probe that crashes (a signal other than SIGTERM/SIGKILL) isn't stopped: the
//! envs it didn't answer are asked again in a new process.

use crate::common;

use common::*;
use std::io::Read;
use std::time::{Duration, Instant};

const ENV: &str = "acme.envs/custom@0.0.1";

/// A workspace whose Bit (node_modules/@teambit/bit) never finishes loading - a stand-in for Bit's runtime stuck on
/// a fetch it can't make - and `button` on [`ENV`], an env nothing has answered for yet.
fn with_a_stuck_runtime() -> Helper {
    let h = Helper::new();
    with_runtime(&h, STUCK);
    on_the_env(&h, "button");
    h
}

/// Bit's runtime never finishing loading (a timer keeps Node's event loop alive: the probe waits, as on a network
/// fetch that never ends)
const STUCK: &str =
    "exports.loadBit = () => new Promise(() => { setInterval(() => {}, 1 << 30); });\n";

/// Bit's runtime that loads, and whose env doesn't (an answer: the env's error) - offline (BITX_PROBE_OFFLINE, as bitx
/// sets it) because the env's scope capsule install was refused, as deps_cache_guard.js refuses it
const ENV_FAILS: &str = r#"
const refuse = () => {
  if (process.env.BITX_PROBE_OFFLINE === '1') {
    (global.__bitxOfflineRefusals = global.__bitxOfflineRefusals || []).push('offline: acme.envs/custom@0.0.1 would be loaded from a scope capsule not installed yet, which installs its packages from the registry');
  }
  throw new Error("the env didn't load");
};
exports.loadBit = async () => ({
  get: (name) => (name === 'teambit.workspace/workspace' ? { resolveComponentId: async (id) => id, get: async () => refuse() } : {}),
});
"#;

/// Bit's runtime crashing as it loads (SIGABRT: V8 out of memory)
const CRASHES: &str = "exports.loadBit = () => { process.kill(process.pid, 'SIGABRT'); return new Promise(() => { setInterval(() => {}, 1 << 30); }); };\n";

/// The workspace's Bit (node_modules/@teambit/bit) loading as `load_bit` says.
fn with_runtime(h: &Helper, load_bit: &str) {
    h.write(
        "node_modules/@teambit/bit/package.json",
        r#"{ "name": "@teambit/bit", "version": "1.0.0", "main": "dist/index.js" }"#,
    );
    h.write(
        "node_modules/@teambit/bit/dist/index.js",
        "module.exports = {};\n",
    );
    h.write("node_modules/@teambit/bit/dist/load-bit.js", load_bit);
}

/// A new component `name` on `env` (default [`ENV`]'s id).
fn on_env(h: &Helper, name: &str, env: &str) {
    h.write(
        &format!("{name}/index.ts"),
        &format!("export const {name} = () => 1;\n"),
    );
    h.bit(&format!("add {name}"));
    let text = h.read(".bitmap");
    let at = text.find("{\n").unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    let bare = env.split('@').next().unwrap();
    bitmap[name]["config"] = json!({ env: {}, "teambit.envs/envs": { "env": bare } });
    h.write(
        ".bitmap",
        &format!(
            "{}{}",
            &text[..at],
            serde_json::to_string_pretty(&bitmap).unwrap()
        ),
    );
}

fn on_the_env(h: &Helper, name: &str) {
    on_env(h, name, ENV);
}

/// The registries unreachable: the case's ~/.npmrc pointing at a closed local port (bitx's offline check fails at
/// once)
fn offline(h: &Helper) {
    let npmrc = h.root.join("home").join(".npmrc");
    std::fs::write(
        npmrc,
        "registry=http://127.0.0.1:9/\n@teambit:registry=http://127.0.0.1:9/\n",
    )
    .unwrap();
}

/// `bit <line>` with `env`, killed (and the case failed) if it's still running after `limit`.
fn run_within(h: &Helper, line: &str, env: &[(&str, &str)], limit: Duration) -> (bool, String) {
    let mut child = h.spawn_with(line, env);
    let started = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            let mut out = String::new();
            let _ = child.stdout.take().unwrap().read_to_string(&mut out);
            let _ = child.stderr.take().unwrap().read_to_string(&mut out);
            panic!(
                "`bit {line}` still running after {limit:?}: it hangs\n{}",
                strip_ansi(&out)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut out = String::new();
    let _ = child.stdout.take().unwrap().read_to_string(&mut out);
    let _ = child.stderr.take().unwrap().read_to_string(&mut out);
    (status.success(), strip_ansi(&out))
}

/// The probe never answers: the snap still ends, said, after the watchdog's wait - not forever.
#[test]
fn snap_with_an_env_probe_that_never_answers_does_not_hang() {
    let h = with_a_stuck_runtime();
    // (a generous limit: a HOME without Bit's runtime installs it first, minutes on a busy machine; the probe itself
    // is stopped 3s after it goes quiet)
    let (_, out) = run_within(
        &h,
        "snap -m x --ignore-issues *",
        &[("BITX_ENV_PROBE_TIMEOUT", "3s")],
        Duration::from_secs(600),
    );
    assert!(!out.contains("still running"), "{out}");
    // (asked, and stopped: said, not silent - a new component on an env nothing answered for is refused)
    assert!(
        out.contains("couldn't be asked")
            || out.contains("snapped")
            || out.contains("couldn't be loaded"),
        "{out}"
    );
}

/// The stopped probe's env is new to the component (no parent recorded it): the snap is refused, said - not
/// recorded with the previous version's (here: no) build data.
#[test]
fn a_new_component_on_a_stopped_env_is_refused() {
    let h = with_a_stuck_runtime();
    let (ok, out) = run_within(
        &h,
        "snap -m x --ignore-issues *",
        &[("BITX_ENV_PROBE_TIMEOUT", "3s")],
        Duration::from_secs(600),
    );
    assert!(!ok, "{out}");
    assert!(
        out.contains(&format!(
            "env {ENV} couldn't be loaded (its probe was stopped"
        )),
        "{out}"
    );
    assert!(out.contains("connect and retry"), "{out}");
    assert_eq!(h.status()["stagedComponents"], json!([]));
}

/// Offline, an env Bit would install a capsule for can't be asked. A component whose parent recorded exactly that env
/// is snapped with that data (said); a new one on it is refused, as legacy fails to load the env.
#[test]
fn offline_snap_reuses_the_parents_env_and_refuses_a_new_one() {
    let h = Helper::new();
    with_runtime(&h, ENV_FAILS);
    on_the_env(&h, "button");
    // (online: the env answers with its error - the snap goes on, as before)
    let (ok, out) = run_within(
        &h,
        "snap -m first --ignore-issues *",
        &[],
        Duration::from_secs(600),
    );
    assert!(ok, "{out}");
    offline(&h);
    // the same env as the parent recorded: allowed, said
    h.write("button/index.ts", "export const button = () => 2;\n");
    let (ok, out) = run_within(
        &h,
        "snap -m second --ignore-issues *",
        &[],
        Duration::from_secs(600),
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("keep their previous versions' build plan"),
        "{out}"
    );
    // a new component on it: refused, nothing snapped
    on_the_env(&h, "card");
    let (ok, out) = run_within(
        &h,
        "snap -m third --ignore-issues *",
        &[],
        Duration::from_secs(600),
    );
    assert!(!ok, "{out}");
    assert!(
        out.contains(&format!("env {ENV} couldn't be loaded offline")),
        "{out}"
    );
    assert!(
        h.bitmap()["card"]["version"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{}",
        h.bitmap()
    );
}

/// A probe that crashes isn't a stopped one: the envs it hadn't answered are asked again in a new process (one env
/// blamed per crash), and the snap goes on as with any env failure.
#[test]
fn a_crashed_probe_is_started_again_for_the_rest() {
    let h = Helper::new();
    with_runtime(&h, CRASHES);
    on_env(&h, "button", "acme.envs/one@0.0.1");
    on_env(&h, "card", "acme.envs/two@0.0.1");
    let (_, out) = run_within(
        &h,
        "snap -m x --ignore-issues * --log",
        &[("BITX_ENV_PROBES", "1")],
        Duration::from_secs(600),
    );
    let runs = out
        .lines()
        .filter(|l| l.contains("env data: ") && l.contains("envs asked in"))
        .count();
    assert!(
        runs >= 2,
        "the probe wasn't started again after crashing ({runs} runs)\n{out}"
    );
    assert!(!out.contains("the probe was stopped"), "{out}");
}

/// Ctrl-C while a probe runs: the probe is its own process group (so the watchdog can stop all of it), out of the
/// terminal's - bitx's handler stops the whole group, nothing it started is left running.
#[cfg(unix)]
#[test]
fn ctrl_c_stops_the_probe_and_what_it_started() {
    let h = Helper::new();
    let pid_file = h.root.join("grandchild.pid");
    let at = serde_json::to_string(&pid_file.display().to_string()).unwrap();
    with_runtime(&h, &format!("const cp = require('child_process');\nexports.loadBit = () => {{ const c = cp.spawn('sleep', ['600'], {{ stdio: 'ignore' }}); require('fs').writeFileSync({at}, String(c.pid)); return new Promise(() => {{ setInterval(() => {{}}, 1 << 30); }}); }};\n"));
    on_the_env(&h, "button");
    let mut child = h.spawn_with("snap -m x --ignore-issues *", &[]);
    let started = Instant::now();
    let pid = loop {
        if let Some(p) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
        {
            break p;
        }
        if started.elapsed() > Duration::from_secs(600) || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let mut out = String::new();
            let _ = child.stdout.take().unwrap().read_to_string(&mut out);
            let _ = child.stderr.take().unwrap().read_to_string(&mut out);
            panic!("the probe never started its child\n{out}");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let alive = |p: u32| {
        std::process::Command::new("kill")
            .args(["-0", &p.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(pid));
    assert!(std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let waited = Instant::now();
    while child.try_wait().unwrap().is_none() && waited.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let waited = Instant::now();
    while alive(pid) && waited.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left = alive(pid);
    if left {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
    assert!(!left, "the probe's child {pid} outlived Ctrl-C");
}
