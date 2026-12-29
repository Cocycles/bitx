//! `bit watch` (e2e/commands/watch.e2e.ts): a watcher running in the background recompiles what changes into the
//! components' packages (`node_modules/@<scope>/compN/dist`), picks up new files and new components, keeps the
//! .bitmap version after a tag, and ignores files inside the local scope directory (`.bit`, `.git/bit`).
//!
//! Translation notes: legacy's describe blocks share one watcher across steps; here each `it` runs its own watcher
//! through the steps leading to it. `waitForWatchToRebuildComponent` is polling the expected dist content (up to
//! 30s). `addExtensionToVariant('*', 'teambit.harmony/node')` is left out: bitx's default env for these TS
//! components is already teambit.harmony/node. `getComponentFiles` is `show --json`'s files.
//! The scope-file case asserts that a file written inside the scope directory triggers no recompilation (the
//! watcher's log gains no line and never names it) while a component change does; legacy greps its --verbose log
//! for the changed path (bitx's watch has no --verbose). The IPC-event case keeps legacy's assertion (the watcher
//! reports `<scope>/events/onPostInstall`).
//! The parcel-unavailable case sets legacy's `BIT_WATCHER_SIMULATE_PARCEL_UNAVAILABLE` (bitx's watcher has no
//! parcel backend; the case checks a rebuild still happens).

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const R: &str = "remote-scope";

/// One watcher at a time in this file: concurrent watchers (and their setups' writes) made bitx's watcher miss
/// changes.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Watcher {
    child: Child,
    log: PathBuf,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl Watcher {
    fn start(h: &Helper, envs: &[(&str, &str)]) -> Watcher {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let log = h.root.join(format!("watch-{}.log", h.ws.file_name().unwrap().to_string_lossy()));
        let f = fs::File::create(&log).unwrap();
        let mut c = Command::new(bin());
        c.current_dir(&h.ws).arg("watch").env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local")).env("CI", "1").stdout(Stdio::from(f.try_clone().unwrap())).stderr(Stdio::from(f));
        for (k, v) in envs {
            c.env(k, v);
        }
        let child = c.spawn().unwrap();
        let w = Watcher { child, log, _serial: serial };
        // up: its first line printed (the initial compile done).
        let start = Instant::now();
        while w.output().trim().is_empty() && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(100));
        }
        // settled: the startup's own late events (a "recompiled · 0 files" pass) are over, the log unchanged for 3s.
        let (mut last, mut since) = (w.output(), Instant::now());
        while since.elapsed() < Duration::from_secs(3) && start.elapsed() < Duration::from_secs(45) {
            std::thread::sleep(Duration::from_millis(200));
            let now = w.output();
            if now != last {
                last = now;
                since = Instant::now();
            }
        }
        w
    }

    fn output(&self) -> String {
        strip_ansi(&fs::read_to_string(&self.log).unwrap_or_default())
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Wait until `relative` exists and contains `needle` (30s).
fn wait_for(h: &Helper, relative: &str, needle: &str) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        if fs::read_to_string(h.path(relative)).map(|s| s.contains(needle)).unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn dist(name: &str, file: &str) -> String {
    format!("node_modules/@{R}/{name}/dist/{file}")
}

/// `populateComponentsTS(3)`: comp1 imports comp2 imports comp3, by package name; linked and compiled.
fn populate_ts(h: &Helper) {
    for i in 1..=3 {
        let body = if i == 3 { "export default () => 'comp3';".to_string() } else { format!("import comp{n} from '@{R}/comp{n}';\nexport default () => 'comp{i} and ' + comp{n}();", n = i + 1) };
        h.write(&format!("comp{i}/index.ts"), &body);
    }
    for i in (1..=3).rev() {
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    h.write("app.js", &format!("const comp1 = require('@{R}/comp1').default;\nconsole.log(comp1())"));
    h.bit("compile");
}

/// `Harmony watch` setup: populateComponentsTS + bar/foo, then `bit watch`.
fn watching() -> (Helper, Watcher) {
    let h = Helper::with_remote(R);
    populate_ts(&h);
    h.bar_foo();
    let w = Watcher::start(&h, &[]);
    (h, w)
}

fn change_a_file(h: &Helper) {
    h.write("comp1/index.ts", "console.log(\"hello\")");
    assert!(wait_for(h, &dist("comp1", "index.js"), "hello"), "comp1 not rebuilt");
}

fn add_a_file(h: &Helper) {
    change_a_file(h);
    h.write("comp1/index2.ts", "console.log(\"hello\")");
}

fn add_a_component(h: &Helper) {
    add_a_file(h);
    std::thread::sleep(Duration::from_secs(1));
    h.write("comp4/index.ts", "console.log(\"hello\")");
    h.bit("add comp4");
}

#[test]
fn changing_a_file_writes_the_dists() {
    let (h, _w) = watching();
    h.write("comp1/index.ts", "console.log(\"hello\")");
    assert!(wait_for(&h, &dist("comp1", "index.js"), "hello"));
}

#[test]
fn a_new_file_in_a_component_is_compiled() {
    let (h, _w) = watching();
    add_a_file(&h);
    assert!(wait_for(&h, &dist("comp1", "index2.js"), "hello"));
}

#[test]
fn a_new_file_in_a_component_is_one_of_its_files() {
    let (h, _w) = watching();
    add_a_file(&h);
    std::thread::sleep(Duration::from_secs(2));
    let show = h.json("show comp1");
    let files = show.as_array().unwrap().iter().find(|s| s["title"] == "files").map(|s| s["json"].clone()).unwrap();
    let files: Vec<&str> = files.as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files.contains(&"index2.ts"), "{files:?}");
}

#[test]
fn a_new_component_is_compiled() {
    let (h, _w) = watching();
    add_a_component(&h);
    assert!(wait_for(&h, &dist("comp4", "index.js"), "hello"));
}

#[test]
fn a_new_component_is_watched() {
    let (h, _w) = watching();
    add_a_component(&h);
    assert!(wait_for(&h, &dist("comp4", "index.js"), "hello"));
    h.write("comp4/index.ts", "console.log(\"hello!\")");
    h.bit("add comp4");
    assert!(wait_for(&h, &dist("comp4", "index.js"), "hello!"));
}

#[test]
fn editing_after_a_tag_keeps_the_bitmap_version() {
    let (h, _w) = watching();
    add_a_component(&h);
    assert!(wait_for(&h, &dist("comp4", "index.js"), "hello"));
    h.bit("tag --unmodified");
    let body = h.read("comp1/index.ts");
    h.write("comp1/index.ts", &format!("{body}   "));
    std::thread::sleep(Duration::from_secs(2));
    h.bit("tag comp1 --unmodified");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
    let body = h.read("comp1/index.ts");
    h.write("comp1/index.ts", &format!("{body}   \nconsole.log('again');"));
    assert!(wait_for(&h, &dist("comp1", "index.js"), "again"));
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
}

#[test]
fn without_parcel_the_watcher_still_rebuilds() {
    let h = Helper::with_remote(R);
    populate_ts(&h);
    let _w = Watcher::start(&h, &[("BIT_WATCHER_SIMULATE_PARCEL_UNAVAILABLE", "true")]);
    h.write("comp1/index.ts", "console.log(\"hello-from-chokidar\")");
    assert!(wait_for(&h, &dist("comp1", "index.js"), "hello-from-chokidar"));
}

/// (bitx) The OS's file events lost (FSEvents overflowing under disk load): the backup poll alone still rebuilds a
/// changed file and picks a new component up from the .bitmap - it skips node_modules, not the components' files.
#[test]
fn with_no_os_events_the_poll_alone_rebuilds() {
    let h = Helper::with_remote(R);
    populate_ts(&h);
    let _w = Watcher::start(&h, &[("BITX_WATCH_POLL_ONLY", "1")]);
    h.write("comp1/index.ts", "console.log(\"hello-from-the-poll\")");
    assert!(wait_for(&h, &dist("comp1", "index.js"), "hello-from-the-poll"));
    std::thread::sleep(Duration::from_secs(1));
    h.write("comp4/index.ts", "console.log(\"hello\")");
    h.bit("add comp4");
    assert!(wait_for(&h, &dist("comp4", "index.js"), "hello"));
}

/// `setWorkspaceWithRemoteScope({ initGit })`: with git, the local scope is `.git/bit`.
fn scope_watching(git: bool) -> (Helper, Watcher, &'static str) {
    let h = Helper::with_remote(R);
    let scope_dir = if git {
        for f in [".bit", ".bitmap", "workspace.jsonc"] {
            let p = h.path(f);
            if p.is_dir() {
                fs::remove_dir_all(p).unwrap();
            } else if p.exists() {
                fs::remove_file(p).unwrap();
            }
        }
        assert!(Command::new("git").arg("init").arg("-q").current_dir(&h.ws).status().unwrap().success());
        h.bit(&format!("init --bitmap --default-scope {R}"));
        assert!(h.path(".git/bit").is_dir(), "the scope is in .git/bit");
        let p = h.path(".git/bit/scope.json");
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
        fs::write(&p, v.to_string()).unwrap();
        ".git/bit"
    } else {
        ".bit"
    };
    populate_ts(&h);
    let w = Watcher::start(&h, &[]);
    (h, w, scope_dir)
}

fn scope_files_are_ignored(git: bool) {
    let (h, w, scope_dir) = scope_watching(git);
    let before = w.output();
    h.write(&format!("{scope_dir}/test-ignore-file"), "test content");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(w.output(), before, "a scope file triggered the watcher");
    h.write("comp1/index.ts", "console.log(\"scope-watch-test\")");
    assert!(wait_for(&h, &dist("comp1", "index.js"), "scope-watch-test"), "comp1 not rebuilt; watch log:\n{}", w.output());
    assert!(!w.output().contains("test-ignore-file"), "{}", w.output());
}

fn ipc_events_are_detected(git: bool) {
    let (h, w, scope_dir) = scope_watching(git);
    let ipc = format!("{scope_dir}/events/onPostInstall");
    if h.path(&ipc).exists() {
        h.remove(&ipc);
    }
    h.write(&ipc, "test");
    let start = Instant::now();
    while !w.output().contains("onPostInstall") && start.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(w.output().contains("onPostInstall"), "{}", w.output());
}

#[test]
fn files_inside_the_bit_scope_dir_are_ignored() {
    scope_files_are_ignored(false);
}

#[test]
fn ipc_events_in_the_bit_scope_dir_are_detected() {
    ipc_events_are_detected(false);
}

#[test]
fn files_inside_the_git_bit_scope_dir_are_ignored() {
    scope_files_are_ignored(true);
}

#[test]
fn ipc_events_in_the_git_bit_scope_dir_are_detected() {
    ipc_events_are_detected(true);
}
