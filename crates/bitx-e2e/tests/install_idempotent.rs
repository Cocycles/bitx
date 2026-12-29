//! A second install with nothing changed is a no-op ("already up to date"), bit.lock and node_modules untouched, like
//! legacy's (pnpm's "Already up to date"). And not only through the fast path: the plan one install records is the plan
//! the next one makes - so an install that rewrote bit.lock leaves nothing for the next one to do.
//!
//! The cases are the dependencies that once made every install resolve again (and sometimes "find new packages"):
//! - a bit.lock root without a `resolved` entry that a component's stored graph names only as a neighbour (a leaf):
//!   re-resolved every time, reused from the graph, never recorded;
//! - a bit.lock root recorded with its peers (`react-dom@18.3.1(react@18.3.1)`): its `resolved` entry, kept by its
//!   plain id, was dropped as unreachable on every install, and the root resolved again;
//! - a policy root an older version outside the policy's range reaches through a cycle: dropped with that version, so
//!   the root's link had no node (never laid out, every install planned again);
//! - aspects pinned at other versions (the workspace's one copy, a Harmony app's own pin).
//!
//! And the hidden hoist (`node_modules/.pnpm/node_modules`) keeps no link to a node the plan no longer has.

use crate::common;

use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// bit.lock: its comment header and its JSON.
fn read_lock(h: &Helper) -> (String, Value) {
    let s = h.read("bit.lock");
    let at = s.find('{').unwrap();
    (s[..at].to_string(), serde_json::from_str(&s[at..]).unwrap())
}

fn write_lock(h: &Helper, header: &str, v: &Value) {
    h.write("bit.lock", &format!("{header}{}\n", serde_json::to_string_pretty(v).unwrap()));
}

/// node_modules' layout: every entry two levels down (scoped packages too) and in .pnpm, links by target.
fn layout(nm: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(nm.to_path_buf(), String::new(), 0)];
    while let Some((dir, rel, depth)) = stack.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            let p = e.path();
            if name.ends_with(".bitx-install.json") || name.ends_with(".bitx-graph.json") {
                continue;
            }
            match fs::read_link(&p) {
                Ok(t) => {
                    out.insert(name, t.to_string_lossy().to_string());
                }
                Err(_) if p.is_dir() && depth < 3 => {
                    out.insert(name.clone(), "dir".into());
                    stack.push((p, format!("{name}/"), depth + 1));
                }
                Err(_) => {
                    out.insert(name, "file".into());
                }
            }
        }
    }
    out
}

/// The bitx.log lines of the last command.
fn last_log(h: &Helper) -> String {
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    log[log.rfind("\n[").map_or(0, |i| i + 1)..].to_string()
}

/// The next installs change nothing: "already up to date" from the recorded state, and again when the plan is made
/// from scratch (the state's fingerprint dropped) - nothing resolved again; bit.lock and node_modules stay as they are.
fn assert_idempotent(h: &Helper) {
    let lock = h.read("bit.lock");
    let nm = layout(&h.path("node_modules"));
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "second install:\n{out}");
    // (from the state the last install recorded, also when that install wrote bit.lock: no planning at all)
    assert!(!last_log(h).contains("loading dependency graphs"), "second install planned again:\n{}", last_log(h));
    let state_path = h.path("node_modules/.bitx-install.json");
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    state["fingerprint"] = json!("planned again");
    fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();
    // everything the install logs (a background job's lines may follow its own: the last block isn't always its)
    let log_path = h.root.join("home/.bitx/logs/bitx.log");
    let before = fs::metadata(&log_path).map(|m| m.len() as usize).unwrap_or(0);
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "install planned from scratch:\n{out}");
    let all = fs::read_to_string(&log_path).unwrap_or_default();
    let log = all.get(before..).unwrap_or(&all).to_string();
    assert!(log.contains("loading dependency graphs") && !log.contains("from the registry"), "install planned from scratch resolved again:\n{log}");
    assert_eq!(h.read("bit.lock"), lock, "bit.lock changed");
    assert_eq!(layout(&h.path("node_modules")), nm, "node_modules changed");
}

#[test]
fn installing_twice_is_a_no_op() {
    let h = Helper::new();
    h.write("comp1/index.js", "const isPositive = require('is-positive');\nmodule.exports = isPositive;\n");
    h.bit("add comp1");
    h.bit("install");
    assert_idempotent(&h);
}

/// The packages an install summary counts: the installed count, and what its packages line adds up to (each part's
/// leading number), with the bit.lock line's registry count.
fn summary_counts(out: &str) -> (u64, u64, Option<u64>) {
    let num = |s: &str| s.trim().split(' ').next().unwrap_or("").replace(',', "").parse::<u64>().ok();
    let installed = out.lines().find_map(|l| l.split("installed ").nth(1)).and_then(num).unwrap_or_else(|| panic!("no installed count:\n{out}"));
    let parts: u64 = out.lines().find_map(|l| l.trim().strip_prefix("packages")).map(|l| l.split(" · ").filter_map(num).sum()).unwrap_or_else(|| panic!("no packages line:\n{out}"));
    let resolved = out.lines().find(|l| l.contains("resolved from the registry")).and_then(|l| l.trim().strip_prefix("bit.lock")).and_then(num);
    (installed, parts, resolved)
}

/// The summary's numbers mean what they say and add up: downloaded and from the store, then all from the store, and
/// the versions resolved from the registry on bit.lock's line - only when something was resolved.
#[test]
fn the_install_summary_adds_up() {
    let h = Helper::new();
    registry(&h, &[pkg("@acme/sum-a", "1.0.0", json!({ "@acme/sum-b": "^1.0.0" })), pkg("@acme/sum-b", "1.0.0", json!({}))]);
    h.write("comp1/index.js", "module.exports = require('@acme/sum-a');\n");
    h.bit("add comp1");
    let first = h.bit("install @acme/sum-a@1.0.0");
    let (installed, parts, resolved) = summary_counts(&first);
    assert_eq!(installed, parts, "{first}");
    assert!(first.contains(" downloaded (") && resolved.is_some_and(|n| n > 0), "{first}");
    assert!(!first.contains("from the cache") && !first.contains("new from the registry"), "{first}");
    let again = h.bit("install --force");
    let (installed, parts, resolved) = summary_counts(&again);
    assert_eq!(installed, parts, "{again}");
    assert!(again.contains(&format!("{installed} from the store")) && resolved.is_none(), "{again}");
}

/// A lock root with no `resolved` entry that the component's stored graph names only as a neighbour of another package
/// (is-number, a leaf, under to-regex-range): the install that resolves it records it, and the next has nothing to do.
#[test]
fn a_lock_root_without_its_resolution_is_recorded_once() {
    let h = Helper::new();
    h.write("comp1/index.js", "const toRegexRange = require('to-regex-range');\nconst isNumber = require('is-number');\nmodule.exports = { toRegexRange, isNumber };\n");
    h.write("comp1/package.json", "{ \"dependencies\": { \"to-regex-range\": \"5.0.1\", \"is-number\": \"7.0.0\" } }\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("tag -m first");
    let (header, mut lock) = read_lock(&h);
    let id = lock["packages"]["roots"]["is-number"].as_str().unwrap().to_string();
    assert!(lock["packages"]["resolved"][&id].is_object(), "{lock}");
    lock["packages"]["resolved"].as_object_mut().unwrap().remove(&id);
    write_lock(&h, &header, &lock);
    h.bit("install");
    assert!(read_lock(&h).1["packages"]["resolved"][&id].is_object(), "the root's resolution wasn't recorded");
    assert_idempotent(&h);
}

/// A lock root recorded with its peers (`react-dom@18.3.1(react@18.3.1)`) keeps its `resolved` entry when the install
/// rewrites bit.lock (here for a new dependency), and isn't resolved again.
#[test]
fn a_lock_root_recorded_with_its_peers_stays_resolved() {
    let h = Helper::new();
    h.write("comp1/index.js", "const React = require('react');\nconst ReactDOM = require('react-dom');\nmodule.exports = { React, ReactDOM };\n");
    h.write("comp1/package.json", "{ \"dependencies\": { \"react\": \"18.3.1\", \"react-dom\": \"18.3.1\" } }\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("tag -m first");
    let (header, mut lock) = read_lock(&h);
    let dom = lock["packages"]["roots"]["react-dom"].as_str().unwrap().to_string();
    let react = lock["packages"]["roots"]["react"].as_str().unwrap().to_string();
    assert!(lock["packages"]["resolved"][&dom].is_object(), "{lock}");
    lock["packages"]["roots"]["react-dom"] = json!(format!("{dom}({react})"));
    write_lock(&h, &header, &lock);
    h.write("comp1/index.js", "const React = require('react');\nconst ReactDOM = require('react-dom');\nconst isPositive = require('is-positive');\nmodule.exports = { React, ReactDOM, isPositive };\n");
    h.bit("install");
    let lock = read_lock(&h).1;
    assert!(lock["packages"]["roots"]["is-positive"].is_string(), "{lock}");
    assert!(lock["packages"]["resolved"][&dom].is_object(), "react-dom's resolution was dropped");
    assert_idempotent(&h);
}

fn registry(h: &Helper, packages: &[Package]) {
    let reg = h.npm_registry(&[]);
    for p in packages {
        reg.publish(h, p);
    }
    reg.publish_default_env_types(h);
    reg.route_all(h);
    h.keep(reg);
}

fn pkg(name: &str, version: &str, deps: Value) -> Package {
    Package::new(name, version).manifest(json!({ "dependencies": deps }))
}

/// A component snapped with cyc-a@1.0.0 (its stored graph records cyc-a@1.0.0 → cyc-b@1.0.0 → cyc-a@2.0.0), then the
/// workspace policy moves to cyc-a@2.0.0: the graph's 1.0.0, outside the policy's range, isn't installed - but the root's
/// 2.0.0, which that version reaches back through cyc-b, is laid out, and the next install is a no-op.
#[test]
fn a_policy_root_an_outside_version_cycles_back_to_is_laid_out() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("cyc-a", "1.0.0", json!({ "cyc-b": "1.0.0" })),
            pkg("cyc-a", "2.0.0", json!({ "cyc-b": "1.0.0" })),
            pkg("cyc-b", "1.0.0", json!({ "cyc-a": "2.0.0" })),
            // (the types the component's env gives it)
            pkg("@types/jest", "26.0.20", json!({})),
            pkg("@types/node", "22.10.5", json!({})),
        ],
    );
    h.write("comp1/index.js", "module.exports = require('cyc-a');\n");
    h.bit("add comp1");
    h.bit("install cyc-a@1.0.0");
    h.bit("tag -m first");
    let src = h.read("workspace.jsonc");
    assert!(src.contains("\"cyc-a\": \"1.0.0\""), "the policy pins cyc-a");
    h.write("workspace.jsonc", &src.replace("\"cyc-a\": \"1.0.0\"", "\"cyc-a\": \"2.0.0\""));
    h.bit("install");
    let pj: Value = serde_json::from_str(&h.read("node_modules/cyc-a/package.json")).expect("the root's cyc-a");
    assert_eq!(pj["version"], "2.0.0");
    assert_idempotent(&h);
}

fn aspect_pkg(name: &str, version: &str) -> Package {
    let file = name.rsplit(['/', '.']).next().unwrap();
    Package::new(name, version)
        .manifest(json!({ "componentId": { "scope": "acme.aspects", "name": file, "version": version } }))
        .file(&format!("dist/{file}.aspect.js"), "exports.x = 1;\n")
}

/// Aspects pinned at other versions - packages pinning two versions of one (the workspace gets one copy), a Harmony app
/// pinning its own - install once: the next install is a no-op.
#[test]
fn a_workspace_with_pinned_aspects_installs_once() {
    let h = Helper::new();
    registry(
        &h,
        &[
            aspect_pkg("@acme/aspect-x", "1.0.0"),
            aspect_pkg("@acme/aspect-x", "2.0.0"),
            pkg("user-1", "1.0.0", json!({ "@acme/aspect-x": "1.0.0" })),
            pkg("user-2", "1.0.0", json!({ "@acme/aspect-x": "2.0.0" })),
            pkg("user-3", "1.0.0", json!({ "@acme/aspect-x": "2.0.0" })),
        ],
    );
    h.write("my-app/my-app.bit-app.ts", "import { XAspect } from '@acme/aspect-x';\n\nexport default { name: 'my-app', aspects: [XAspect] };\n");
    h.write("my-app/index.ts", "export {};\n");
    h.bit("add my-app");
    h.bit("install user-1@1.0.0 user-2@1.0.0 user-3@1.0.0");
    h.bit("deps set my-app @acme/aspect-x@1.0.0");
    h.bit("install");
    h.bit("install");
    assert_idempotent(&h);
}

/// A Harmony app pinning an aspect another version of which the other components depend on, the app first in the
/// workspace: the app's version, the root's after the first install, stays the root's - it was dropped from bit.lock on
/// every install (the root's version checked against the other components' only) and resolved from the registry again.
#[test]
fn an_app_pinning_an_aspect_first_installs_once() {
    let h = Helper::new();
    registry(&h, &[aspect_pkg("@acme/aspect-x", "1.0.0"), aspect_pkg("@acme/aspect-x", "2.0.0")]);
    // ("a-app": before the components that depend on the other version)
    h.write("a-app/a-app.bit-app.ts", "import { XAspect } from '@acme/aspect-x';\n\nexport default { name: 'a-app', aspects: [XAspect] };\n");
    h.write("a-app/index.ts", "export {};\n");
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.ts"), "export { XAspect } from '@acme/aspect-x';\n");
    }
    h.bit("add a-app comp1 comp2");
    h.bit("deps set a-app @acme/aspect-x@2.0.0");
    h.bit("deps set comp1 @acme/aspect-x@1.0.0");
    h.bit("deps set comp2 @acme/aspect-x@1.0.0");
    h.bit("install");
    // (planned once more: the first install read the aspect's package as a component only once it was installed)
    h.bit("install --force");
    assert_idempotent(&h);
}

/// An aspect the components pin at older versions than its one copy (aspects.rs: the highest referenced - here a
/// package's dependency): the copy stays the root's. Dropped from bit.lock on every install (no pin fits it), the pins
/// were resolved from the registry again, with their packages, and replaced by the same copy.
#[test]
fn aspect_pins_below_its_one_copy_install_once() {
    let h = Helper::new();
    registry(&h, &[aspect_pkg("@acme/aspect-x", "1.0.0"), aspect_pkg("@acme/aspect-x", "2.0.0"), pkg("user-2", "1.0.0", json!({ "@acme/aspect-x": "2.0.0" }))]);
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.ts"), "export { XAspect } from '@acme/aspect-x';\n");
    }
    h.write("comp3/index.ts", "export * from 'user-2';\n");
    h.bit("add comp1 comp2 comp3");
    h.bit("deps set comp1 @acme/aspect-x@1.0.0");
    h.bit("deps set comp2 @acme/aspect-x@1.0.0");
    h.bit("deps set comp3 user-2@1.0.0");
    h.bit("install");
    assert_eq!(read_lock(&h).1["packages"]["roots"]["@acme/aspect-x"], "@acme/aspect-x@2.0.0", "the aspect's one copy");
    // (planned once more: the first install read the aspect's package as a component only once it was installed)
    h.bit("install --force");
    assert_idempotent(&h);
}

/// A dependency the plan drops (here: a package no longer installed) leaves no link in the hidden hoist.
#[test]
fn the_hidden_hoist_keeps_no_link_to_a_pruned_node() {
    let h = Helper::new();
    registry(&h, &[pkg("hoist-dep", "1.0.0", json!({})), pkg("hoist-user", "1.0.0", json!({ "hoist-dep": "1.0.0" }))]);
    // (a workspace with a component: one with none has nothing to lay out)
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.bit("install hoist-user@1.0.0");
    assert!(fs::symlink_metadata(h.path("node_modules/.pnpm/node_modules/hoist-dep")).is_ok(), "hoist-dep is hoisted");
    h.bit("uninstall hoist-user");
    h.bit("install");
    assert!(fs::symlink_metadata(h.path("node_modules/.pnpm/node_modules/hoist-dep")).is_err(), "the pruned hoist-dep's link stayed");
}

/// An install that changes nothing leaves node_modules' own mtime as it was. Bit drops its whole dependencies cache
/// (`.bit/cache/components/deps`) when node_modules is newer than the cache's oldest entry. The install's lock file,
/// created and removed in node_modules, changed it on every install, so the `bitx run` after a no-op install
/// recomputed the dependencies of every component it loaded: minutes in a workspace of hundreds.
// (setting a directory's mtime in the test: Unix)
#[cfg(unix)]
#[test]
fn a_no_op_install_leaves_node_modules_mtime_as_it_was() {
    let h = Helper::new();
    registry(&h, &[pkg("is-positive", "3.1.0", json!({})), pkg("@types/jest", "26.0.20", json!({})), pkg("@types/node", "22.10.5", json!({}))]);
    h.write("comp1/index.js", "module.exports = require('is-positive');\n");
    h.bit("add comp1");
    h.bit("install is-positive@3.1.0");
    // (an mtime in the past: one the install would change can't equal it by chance)
    let nm = h.path("node_modules");
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::open(&nm).unwrap().set_modified(past).unwrap();
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
    assert_eq!(fs::metadata(&nm).unwrap().modified().unwrap(), past, "a no-op install changed node_modules' mtime");
}
