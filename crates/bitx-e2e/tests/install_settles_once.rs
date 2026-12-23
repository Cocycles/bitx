//! An install settles in one go: the next install with nothing changed is "already up to date".
//! - imported components whose dependents' stored graphs record other versions of them (a workspace of a whole scope's
//!   components, tagged at different times): those versions have no integrity - injected workspace components, never
//!   laid out from the store - and once planned twice on every install, waiting to read whether they're aspects;
//! - a dependency the registry has no such package as (404): everything planned again on every install to ask for it,
//!   the workspace never up to date. Only it is asked for again: up to date while it's still not there (said again),
//!   installed once it's published;
//! - a bit.lock entry recorded without a dependency its package declares, on a fresh machine (nothing in the store yet):
//!   judged once its package is fetched, resolved again - not laid out without it.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn linking_passes(out: &str) -> usize {
    out.lines().filter(|l| l.starts_with("linking ")).count()
}

/// comp-a, and comp-b and comp-c depending on it, exported: comp-b tagged with comp-a at 0.0.1 (its stored graph records
/// comp-a@0.0.1), comp-c with comp-a at 0.0.2. A second workspace imports comp-a, comp-b@0.0.1 and comp-c: comp-a is a
/// workspace component there, and the graphs name two other versions of its package.
fn imported_with_other_versions_recorded() -> (Helper, Helper, NpmRegistry) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(&h, &Package::new("@ci/a-dep", "1.0.0"));
    h.write("comp-a/index.js", "module.exports = require('@ci/a-dep');\n");
    h.write("comp-b/index.js", &format!("module.exports = require('@{R}/comp-a');\n"));
    h.bit("add comp-a");
    h.bit("add comp-b");
    h.bit("install @ci/a-dep@1.0.0");
    h.bit("tag comp-a comp-b -m first");
    h.write("comp-a/index.js", "module.exports = require('@ci/a-dep') + '!';\n");
    h.write("comp-c/index.js", &format!("module.exports = require('@{R}/comp-a');\n"));
    h.bit("add comp-c");
    h.bit("install");
    h.bit("tag comp-a comp-c -m second");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp-a {R}/comp-b@0.0.1 {R}/comp-c --skip-dependency-installation"));
    (h, h2, reg)
}

#[test]
fn imported_components_other_versions_in_stored_graphs_plan_once() {
    let (_h, h2, _reg) = imported_with_other_versions_recorded();
    let r = h2.run("install --log=info");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("planning again"), "{}", r.out);
    assert_eq!(linking_passes(&r.out), 1, "one install lays out node_modules, once:\n{}", r.out);
    let again = h2.run("install --log=info");
    assert!(again.ok && again.out.contains("already up to date"), "{}", again.out);
    assert_eq!(linking_passes(&again.out), 0, "{}", again.out);
}

#[test]
fn a_dependency_the_registry_doesnt_have_leaves_the_next_install_up_to_date() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(&h, &Package::new("@ci/here", "1.0.0"));
    h.write("comp1/index.js", "module.exports = [require('@ci/here'), require('@ci/not-yet')];\n");
    h.bit("add comp1");
    let r = h.run("install @ci/here@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("couldn't resolve") && r.out.contains("@ci/not-yet") && r.out.contains("404"), "{}", r.out);
    // nothing changed, the registry still without it: up to date, the missing package said again
    let again = h.run("install --log=info");
    assert!(again.ok && again.out.contains("already up to date"), "{}", again.out);
    assert_eq!(linking_passes(&again.out), 0, "{}", again.out);
    assert!(again.out.contains("the registry still doesn't have") && again.out.contains("@ci/not-yet"), "{}", again.out);
    // published since: the next install gets it
    reg.publish(&h, &Package::new("@ci/not-yet", "1.0.0"));
    let r = h.run("install");
    assert!(r.ok && !r.out.contains("already up to date") && !r.out.contains("couldn't resolve"), "{}", r.out);
    assert!(h.path("node_modules/@ci/not-yet/package.json").exists(), "{}", r.out);
    let again = h.run("install");
    assert!(again.ok && again.out.contains("already up to date") && !again.out.contains("doesn't have"), "{}", again.out);
}

/// A bit.lock entry an earlier bitx recorded without its package's dependencies (`card`'s lists neither `tip@0.0.3` nor
/// `classnames`, and nothing else describes `tip@0.0.3`), installed on a fresh machine - an empty package store, no
/// node_modules: resolved again, laid out with each dependency it declares (the e2e suite fails a plan that leaves one
/// out: BITX_STRICT_PLAN), and the next install is up to date.
#[test]
fn an_incomplete_bit_lock_entry_is_resolved_again_on_a_fresh_machine() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let pkg = |name: &str, version: &str, manifest: Value| Package::new(name, version).manifest(manifest);
    for p in [
        pkg("tip", "0.0.3", json!({})).file("index.js", "module.exports = 'tip 3';\n"),
        pkg("tip", "0.0.5", json!({})).file("index.js", "module.exports = 'tip 5';\n"),
        pkg("classnames", "2.3.1", json!({})).file("index.js", "module.exports = () => 'cn';\n"),
        pkg("card", "0.0.67", json!({ "dependencies": { "tip": "0.0.3", "classnames": "2.3.1" } })).file("index.js", "module.exports = require('tip') + ',' + require('classnames')();\n"),
        pkg("other", "1.0.0", json!({ "dependencies": { "tip": "0.0.5" } })).file("index.js", "module.exports = require('tip');\n"),
    ] {
        reg.publish(&h, &p);
    }
    reg.publish_default_env_types(&h);
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.js", "module.exports = [require('card'), require('other')];\n");
    h.bit("add comp1");
    h.bit("install card@0.0.67 other@1.0.0");
    let text = h.read("bit.lock");
    let at = text.find('{').unwrap();
    let mut lock: Value = serde_json::from_str(&text[at..]).unwrap();
    lock["packages"]["resolved"]["card@0.0.67"]["deps"] = json!([]);
    lock["packages"]["resolved"].as_object_mut().unwrap().shift_remove("tip@0.0.3");
    lock["packages"]["resolved"].as_object_mut().unwrap().shift_remove("classnames@2.3.1");
    h.write("bit.lock", &format!("{}{}\n", &text[..at], serde_json::to_string_pretty(&lock).unwrap()));
    h.remove("node_modules");
    let store = h.root.join("fresh-store").display().to_string();
    let r = h.run_with("install", &[("BITX_STORE", &store)]);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("planned without"), "{}", r.out);
    let out = std::process::Command::new("node").arg("-e").arg("console.log(require('card'))").current_dir(h.path("")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "tip 3,cn", "{out:?}");
    let text = h.read("bit.lock");
    let lock: Value = serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    let deps = lock["packages"]["resolved"]["card@0.0.67"]["deps"].clone();
    assert!(deps.as_array().is_some_and(|d| d.contains(&json!("tip@0.0.3")) && d.contains(&json!("classnames@2.3.1"))), "{deps}");
    let again = h.run_with("install", &[("BITX_STORE", &store)]);
    assert!(again.ok && again.out.contains("already up to date"), "{}", again.out);
}
