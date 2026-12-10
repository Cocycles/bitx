//! `bitx run`: the app it starts stops with it. Offline: Bit's framework is a stand-in in the workspace's
//! node_modules whose `loadBit` starts the app the way a node app type does - it forks a server process it stops
//! on 'exit' - and never returns, as a running app doesn't.

use crate::common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

/// The stand-in framework (`@teambit/bit`): `loadBit` forks a "server" and records both pids in `pids.txt`.
fn stand_in_bit(h: &Helper) {
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const { fork } = require('child_process');
const path = require('path');
exports.loadBit = async (ws) => {
  const server = fork(path.join(__dirname, 'server.js'));
  process.on('exit', () => server.kill('SIGKILL'));
  require('fs').writeFileSync(path.join(ws, 'pids.txt'), `${process.pid} ${server.pid}`);
  return new Promise(() => {});
};
"#,
    );
    h.write("node_modules/@teambit/bit/dist/server.js", "setInterval(() => {}, 1000);\n");
}

/// `kill -<sig> <pid>` succeeded (`-0`: the process exists)
fn kill(sig: &str, pid: u32) -> bool {
    Command::new("kill").args([sig, &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

#[cfg(unix)]
#[test]
fn a_killed_bitx_run_stops_its_app_and_what_the_app_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let mut bitx = Command::new(bin())
        .current_dir(&h.ws)
        .args(["run", "my-app", "--skip-compile", "--no-browser"])
        .env("HOME", h.root.join("home"))
        .env("BITX_BIT_CLOUD", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let pids: Vec<u32> = loop {
        let p: Vec<u32> = std::fs::read_to_string(h.ws.join("pids.txt")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect();
        if p.len() == 2 {
            break p;
        }
        assert!(Instant::now() < deadline, "the app didn't start");
        std::thread::sleep(Duration::from_millis(200));
    };
    // a plain kill reaches bitx alone (not the terminal's process group)
    kill("-TERM", bitx.id());
    let _ = bitx.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|&p| kill("-0", p)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| kill("-0", p)).collect();
    for &p in &left {
        kill("-KILL", p);
    }
    assert!(left.is_empty(), "still running after bitx was killed: {left:?} (app, server: {pids:?})");
}

/// Bit's dependencies cache (`.bit/cache/components/deps`) is shared by every Bit that loads the workspace. A newer Bit
/// (bvm's, run in the workspace by an IDE) no longer has teambit.dependencies/yarn among its core aspects, so it
/// recorded an aspect's `@teambit/yarn` import as a component dependency. Bit trusted the entry until node_modules
/// changed, so `bitx run` put yarn and its dependencies (@teambit/dependency-resolver…) in the app's aspects graph and
/// failed until `bitx install`. Now an entry that doesn't match the runtime's core aspects is recomputed. The stand-in
/// runtime asks its cache for each entry the way Bit's component loader does.
#[test]
fn run_recomputes_dependency_cache_entries_another_bit_wrote_with_core_aspects_as_components() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    deps_cache_stand_in(&h);
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert_deps_cache_guarded(&h);
}

/// A stand-in framework whose app forks a server and has no 'exit' hook of its own to stop it (not every app type
/// does): `pids.txt` gets both pids.
fn stand_in_bit_without_exit_hooks(h: &Helper) {
    stand_in_bit(h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const { fork } = require('child_process');
const path = require('path');
exports.loadBit = async (ws) => {
  const server = fork(path.join(__dirname, 'server.js'));
  require('fs').writeFileSync(path.join(ws, 'pids.txt'), `${process.pid} ${server.pid}`);
  return new Promise(() => {});
};
"#,
    );
}

/// Start `bitx run my-app` on the stand-in; returns it with the app's and its server's pids.
#[cfg(unix)]
fn started_run(h: &Helper) -> (std::process::Child, Vec<u32>) {
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let bitx = Command::new(bin())
        .current_dir(&h.ws)
        .args(["run", "my-app", "--skip-compile", "--no-browser"])
        .env("HOME", h.root.join("home"))
        .env("BITX_BIT_CLOUD", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let p: Vec<u32> = std::fs::read_to_string(h.ws.join("pids.txt")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect();
        if p.len() == 2 {
            return (bitx, p);
        }
        assert!(Instant::now() < deadline, "the app didn't start");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// What of `pids` is still running after 10 s (killed then, so nothing is left behind).
#[cfg(unix)]
fn left_running(pids: &[u32]) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|&p| kill("-0", p)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| kill("-0", p)).collect();
    for &p in &left {
        kill("-KILL", p);
    }
    left
}

/// bitx killed outright (SIGKILL: no handler runs, nothing forwarded) - or its parent dying with it: the app notices
/// its parent is gone and exits, and what it forked goes with it though the app type has no 'exit' hook for it.
#[cfg(unix)]
#[test]
fn an_app_whose_bitx_run_was_sigkilled_stops_with_what_it_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit_without_exit_hooks(&h);
    let (mut bitx, pids) = started_run(&h);
    kill("-KILL", bitx.id());
    let _ = bitx.wait();
    let left = left_running(&pids);
    assert!(left.is_empty(), "still running after bitx was SIGKILLed: {left:?} (app, server: {pids:?})");
}

/// SIGINT to bitx alone (not the terminal's process group) and SIGTERM: the app and its forked server stop, the app
/// type having no 'exit' hook of its own.
#[cfg(unix)]
#[test]
fn an_interrupted_or_terminated_bitx_run_stops_what_the_app_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    for sig in ["-INT", "-TERM", "-HUP"] {
        let h = Helper::new();
        stand_in_bit_without_exit_hooks(&h);
        let (mut bitx, pids) = started_run(&h);
        kill(sig, bitx.id());
        let _ = bitx.wait();
        let left = left_running(&pids);
        assert!(left.is_empty(), "still running after kill {sig} of bitx: {left:?} (app, server: {pids:?})");
    }
}

/// The app's plugin fails to load (its compiled app file requires a file that isn't there): Bit only logs it and keeps
/// the app unregistered, and remembers the failure. `bitx run` shows the real error, with a hint to compile, rather than
/// "isn't registered".
#[test]
fn run_shows_why_the_app_did_not_register() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    // a framework whose app plugin failed: loaded, not registered, and not loaded again
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const path = require('path');
exports.loadBit = async (ws) => {
  const workspace = {
    path: ws,
    resolveComponentId: async (id) => ({ toString: () => id }),
    loadAspects: async () => [],
    get: async (id) => ({ id }),
    getComponentPackagePath: async () => path.join(ws, 'node_modules', '@my-scope', 'my-app'),
  };
  const application = { loadAllAppsAsAspects: async (ids) => ids, listApps: () => [], listAppsById: () => undefined };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/application': application };
  return { get: (id) => aspects[id] };
};
"#,
    );
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    h.write("node_modules/@my-scope/my-app/dist/my-app.bit-app.js", "require('./not-compiled-yet');\nmodule.exports = { name: 'my-app' };\n");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("Cannot find module") && r.out.contains("not-compiled-yet"), "{}", r.out);
    assert!(r.out.contains("bitx compile"), "{}", r.out);
    assert!(!r.out.contains("isn't registered"), "{}", r.out);
}

/// An app type taking its name as `appName` (Svelte's and Vue's app types: `new SvelteApp(options.appName, …)`, the
/// name Bit registers the app under): the app is listed and run by that name, not one guessed from the component.
#[test]
fn an_app_named_by_app_name_is_known_by_it() {
    let h = Helper::new();
    h.write("site/site.bit-app.js", "const { FrameworkApp } = require('./framework-app');\nmodule.exports = FrameworkApp.from({\n  appName: 'storefront',\n  entry: './site.app-root'\n});\n");
    h.write("site/index.js", "module.exports = 1;\n");
    h.bit("add site");
    let out = h.bit("app list");
    assert!(out.contains("storefront"), "{out}");
    assert!(!out.contains("site?"), "{out}");
}

/// A stopped `bitx run` leaves no script in the temp dir (its signal handler re-raises the signal, ending bitx before
/// the removal after the app exits), and a start removes the scripts runs that are gone left behind.
#[cfg(unix)]
#[test]
fn a_stopped_run_leaves_no_script_behind() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let tmp = h.root.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    // a run that's gone (its pid: a process that exited), and one of a live process (this test's)
    let mut gone = Command::new("true").spawn().unwrap();
    let gone_pid = gone.id();
    gone.wait().unwrap();
    std::fs::write(tmp.join(format!("bitx-run-{gone_pid}.cjs")), "").unwrap();
    std::fs::write(tmp.join(format!("bitx-run-{}.cjs", std::process::id())), "").unwrap();
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    for sig in ["-TERM", "-INT"] {
        let _ = std::fs::remove_file(h.ws.join("pids.txt"));
        let mut bitx = Command::new(bin())
            .current_dir(&h.ws)
            .args(["run", "my-app", "--skip-compile", "--no-browser"])
            .env("HOME", h.root.join("home"))
            .env("TMPDIR", &tmp)
            .env("BITX_BIT_CLOUD", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !h.ws.join("pids.txt").exists() {
            assert!(Instant::now() < deadline, "the app didn't start");
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(tmp.join(format!("bitx-run-{}.cjs", bitx.id())).exists());
        assert!(!tmp.join(format!("bitx-run-{gone_pid}.cjs")).exists(), "a gone run's script was kept");
        kill(sig, bitx.id());
        let _ = bitx.wait();
        assert!(!tmp.join(format!("bitx-run-{}.cjs", bitx.id())).exists(), "kill {sig} left the run's script");
    }
    assert!(tmp.join(format!("bitx-run-{}.cjs", std::process::id())).exists(), "a live process's script was removed");
}

/// `app list --json` ids as legacy's (listAppsIdsAndNames: the component id's toString): no version - and no trailing
/// `@` - for a new component, `id@version` once tagged
#[test]
fn app_list_json_ids_are_legacys() {
    let h = Helper::new();
    h.write("site/site.bit-app.js", "const { FrameworkApp } = require('./framework-app');\nmodule.exports = FrameworkApp.from({\n  appName: 'storefront',\n  entry: './site.app-root'\n});\n");
    h.write("site/framework-app.js", "module.exports = { FrameworkApp: { from: (o) => o } };\n");
    h.write("site/site.app-root.js", "module.exports = 1;\n");
    h.write("site/index.js", "module.exports = 1;\n");
    h.bit("add site");
    let ids = |h: &Helper| -> Vec<String> { h.json("app list").as_array().unwrap().iter().filter_map(|a| a["id"].as_str().map(String::from)).collect() };
    assert_eq!(ids(&h), vec!["my-scope/site"]);
    h.bit("tag -m first");
    assert_eq!(ids(&h), vec!["my-scope/site@0.0.1"]);
}

/// An app type registered by an installed aspect (a package in node_modules, not a workspace component, nothing in
/// workspace.jsonc): the app file `<name>.<type>.ts` imports the aspect, whose compiled dist registers the type.
#[test]
fn an_app_type_registered_by_an_installed_aspect_is_known() {
    let h = Helper::new();
    installed_app_type_fixture(&h);
    let apps = h.json("app list");
    let apps = apps.as_array().unwrap();
    assert_eq!(apps.len(), 1, "{apps:?}");
    assert_eq!(apps[0]["name"], "portal", "{apps:?}");
    assert_eq!(apps[0]["type"], "edge-host", "{apps:?}");
    assert_eq!(apps[0]["file"], "portal.edge-host.ts", "{apps:?}");
}

/// `run` of such an app has Bit's runtime load the installed aspect first, at its installed version (a bare id outside
/// the workspace would make Bit load the scope's latest, importing it from the remote): only then does Bit know the
/// type and register the app.
#[test]
fn run_loads_the_installed_aspect_registering_the_apps_type_first() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    installed_app_type_fixture(&h);
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    // a framework that knows the edge-host type only once its aspect is loaded
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  const loaded = [];
  const log = (line) => fs.appendFileSync(path.join(ws, 'run-log.txt'), `${line}\n`);
  const workspace = {
    path: ws,
    resolveComponentId: async (id) => ({ toString: () => id }),
    loadAspects: async (ids) => { loaded.push(...ids); log(`loadAspects ${ids.join(',')}`); return ids; },
    setComponentPathsRegExps: async () => {},
    get: async (id) => ({ id }),
    getComponentPackagePath: async () => path.join(ws, 'portal'),
    componentDir: () => path.join(ws, 'portal'),
  };
  const known = () => loaded.includes('acme.edge/edge-host@1.0.0');
  const app = { name: 'portal', run: async () => { log('ran portal'); } };
  const application = {
    appService: {},
    loadAllAppsAsAspects: async (ids) => (known() ? ids : []),
    listApps: () => (known() ? [app] : []),
  };
  const envs = { createEnvironment: async () => ({ run: async () => ({ results: [{ data: {} }] }) }) };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/application': application, 'teambit.envs/envs': envs };
  return { get: (id) => aspects[id] };
};
"#,
    );
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/package.json", &json!({ "name": "@teambit/application", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/index.js", "module.exports = {};\n");
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/app-context.js", "exports.AppContext = class AppContext {};\n");
    let r = h.run_with("run portal --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    let log = std::fs::read_to_string(h.ws.join("run-log.txt")).unwrap_or_default();
    assert!(r.ok, "{}\n{log}", r.out);
    assert_eq!(log, "loadAspects acme.edge/edge-host@1.0.0\nran portal\n", "{}", r.out);
}
