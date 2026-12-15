//! Recovery after component/scope deletion: a component or a version missing from its original scope, ported from
//! Bit's `e2e/harmony/recovery-after-deletion.e2e.ts`. Three components: `remote/comp1 -> remote/comp2 ->
//! remote2/comp3`; for comp1, comp2 is a direct dependency and comp3 an indirect one.
//!
//! Translation notes:
//! - Legacy's `NpmCiRegistry` (the components' packages installed from a local registry on import) is stood in for by
//!   a component package written into `node_modules` (`package.json` with its `componentId`), and imports run with
//!   `-x`.
//! - Legacy's remote-side action `bit run-action FetchMissingDeps <remote>` (the remote fetching its components'
//!   flattened dependencies from their scopes) is, in the shared setup, emulated by copying comp3's objects from
//!   remote2's directory into remote's (and its index entry); later uses of the action, whose outcome is what a case
//!   asserts, are run as the real command (bitx has none).
//! - `getHashPathOfComponent` + deleting the object and index.json = [`delete_component`]: the Component object
//!   removed and its index.json entry dropped (legacy rebuilds a missing index.json from the objects; same result).
//! - Legacy's `bit import` with no ids (fetch the workspace's components) = importing the workspace's ids
//!   ([`import_workspace`]); bitx's `import` requires ids.
//! - `remoteScopeWithDot` is not reproduced: scope directories named `remote`/`remote2`.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote";
const R2: &str = "remote2";

// ---------------------------------------------------------------------------------------------------------------
// helpers

/// The installed package of `scope/name@version` (what legacy's NpmCiRegistry install puts in `node_modules`).
fn component_package(h: &Helper, scope: &str, name: &str, version: &str) {
    let p = format!("@{scope}/{name}");
    h.write(
        &format!("node_modules/{p}/package.json"),
        &format!(r#"{{"name": "{p}", "version": "{version}", "main": "index.js", "componentId": {{"scope": "{scope}", "name": "{name}", "version": "{version}"}}}}"#),
    );
    h.write(
        &format!("node_modules/{p}/index.js"),
        "module.exports = {};",
    );
}

fn read_index(scope_dir: &Path) -> Value {
    fs::read_to_string(scope_dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({ "components": [], "lanes": [] }))
}

fn write_index(scope_dir: &Path, v: &Value) {
    fs::write(
        scope_dir.join("index.json"),
        serde_json::to_string_pretty(v).unwrap(),
    )
    .unwrap();
}

fn object_path(scope_dir: &Path, hash: &str) -> PathBuf {
    scope_dir.join("objects").join(&hash[..2]).join(&hash[2..])
}

/// The index hash of the component `name` in a scope directory (a workspace's is `ws/.bit`).
fn component_hash(scope_dir: &Path, name: &str) -> Option<String> {
    read_index(scope_dir)["components"]
        .as_array()?
        .iter()
        .find(|c| c["id"]["name"] == name)
        .and_then(|c| c["hash"].as_str().map(String::from))
}

/// `catScope().find(name)`: the scope lists the component and has its object.
fn scope_has(scope_dir: &Path, name: &str) -> bool {
    component_hash(scope_dir, name).is_some_and(|h| object_path(scope_dir, &h).is_file())
}

/// `getHashPathOfComponent` + removing that object and index.json: the component's object deleted, its index entry
/// dropped. A component the scope doesn't have is left alone (bitx's import never fetched it: see the notes).
fn delete_component(scope_dir: &Path, name: &str) {
    let Some(hash) = component_hash(scope_dir, name) else {
        return;
    };
    let _ = fs::remove_file(object_path(scope_dir, &hash));
    let mut idx = read_index(scope_dir);
    idx["components"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c["id"]["name"] != name);
    write_index(scope_dir, &idx);
}

/// The FetchMissingDeps emulation of the setup: every object of `from` copied into `to`, with `from`'s index entries.
fn copy_scope_into(from: &Path, to: &Path) {
    for p in fs::read_dir(from.join("objects")).unwrap().flatten() {
        fs::create_dir_all(to.join("objects").join(p.file_name())).unwrap();
        for o in fs::read_dir(p.path()).unwrap().flatten() {
            let t = to.join("objects").join(p.file_name()).join(o.file_name());
            if !t.exists() {
                fs::copy(o.path(), t).unwrap();
            }
        }
    }
    let mut idx = read_index(to);
    for c in read_index(from)["components"].as_array().unwrap() {
        let comps = idx["components"].as_array_mut().unwrap();
        if !comps.iter().any(|x| x["id"] == c["id"]) {
            comps.push(c.clone());
        }
    }
    write_index(to, &idx);
}

/// `reInitRemoteScope(path)`: the scope directory emptied and initialized again as a bare scope.
fn reinit_remote(h: &Helper, name: &str) {
    fs::remove_dir_all(h.root.join(name)).unwrap();
    h.remote(name);
}

/// `fs.emptyDirSync(remote2Path)`: the scope directory emptied (no scope at all).
fn empty_dir(dir: &Path) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }
}

fn local_scope(h: &Helper) -> PathBuf {
    h.path(".bit")
}

/// `bit cat-component <id>` of a scope directory (None: the workspace's local scope).
fn cat_component(h: &Helper, id: &str, scope: Option<&Path>) -> Value {
    let line = match scope {
        Some(s) => format!("cat-component {id} --scope {}", s.display()),
        None => format!("cat-component {id}"),
    };
    let out = h.bit(&line);
    serde_json::from_str(&out[out.find('{').unwrap()..])
        .unwrap_or_else(|e| panic!("{line}: {e}\n{out}"))
}

/// Legacy's `bit import` with no ids: the workspace's components imported again (objects only, nothing written).
fn import_workspace(h: &Helper) {
    let bm = h.bitmap();
    let ids: Vec<String> = bm
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !k.starts_with('_') && !k.starts_with('$'))
        .map(|(k, v)| {
            format!(
                "{}/{k}",
                v["scope"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or(v["defaultScope"].as_str())
                    .unwrap_or(R)
            )
        })
        .collect();
    h.bit(&format!("import {} -x", ids.join(" ")));
}

/// `bit <args>` with arguments as given (no shell splitting: e.g. a JSON argument).
fn run_args(h: &Helper, args: &[&str]) -> Run {
    let o = std::process::Command::new(bin())
        .current_dir(&h.ws)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env_remove("BITX_DEBUG")
        .output()
        .unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        ok: o.status.success(),
    }
}

/// `runFetchMissingDepsAction(remote, ids)`.
fn fetch_missing_deps(h: &Helper, remote: &str, ids: &[&str]) {
    let options = json!({ "ids": ids }).to_string();
    let r = run_args(h, &["run-action", "FetchMissingDeps", remote, &options]);
    assert!(
        r.ok,
        "bit run-action FetchMissingDeps {remote} {options} failed:\n{}",
        r.out
    );
}

/// The shared `before`: comp1 -> comp2 -> remote2/comp3 tagged and exported, remote fetched its missing deps (comp3
/// cached in remote), then remote2 initiated again (comp3 gone from its origin).
fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.remote(R2);
    h.write("comp1/index.js", &format!("require('@{R}/comp2');"));
    h.write("comp2/index.js", &format!("require('@{R2}/comp3');"));
    h.write("comp3/index.js", "");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit(&format!("add comp3 --scope {R2}"));
    h.bit("link");
    h.bit("tag");
    h.bit("export");
    // runFetchMissingDepsAction(remote, [comp1@0.0.1, comp2@0.0.1]): remote caches comp3
    copy_scope_into(&h.root.join(R2), &h.root.join(R));
    reinit_remote(&h, R2);
    h
}

/// `indirect dependency is missing` / `indirect dependency scope is down` before: a fresh workspace imports comp1
/// (with its dependencies' objects), comp3 then deleted from the local scope.
fn import_comp1_with_comp3_missing(h: &Helper, name: &str) -> Helper {
    let b = h.another_workspace(name, R);
    // `import comp1 --fetch-deps`: comp1, and its flattened dependencies' objects (comp3's can't come: remote2 is
    // empty, and bitx fetches a component from its own scope only)
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit(&format!("import {R}/comp2 --objects -x"));
    component_package(&b, R, "comp2", "0.0.1");
    delete_component(&local_scope(&b), "comp3");
    b
}

/// `direct dependency is missing` before: a fresh workspace imports comp2, comp3 then deleted from the local scope.
fn import_comp2_with_comp3_missing(h: &Helper, name: &str) -> Helper {
    let b = h.another_workspace(name, R);
    b.bit(&format!("import {R}/comp2 -x"));
    component_package(&b, R2, "comp3", "0.0.1");
    delete_component(&local_scope(&b), "comp3");
    b
}

/// `the indirect/direct dependency is missing in the dependent scope as well` before: comp3 deleted from remote.
fn delete_comp3_from_remote(h: &Helper) {
    delete_component(&h.root.join(R), "comp3");
}

/// The tag succeeded (legacy: "1 component(s) tagged"): comp moved from `from` to the next version.
fn assert_tagged(b: &Helper, id: &str, from: &str) {
    let v = b.listed(id)["localVersion"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_ne!(v, from, "{id} was not tagged: {}", b.listed(id));
}

// ---------------------------------------------------------------------------------------------------------------
// indirect dependency is missing (import comp1 while comp3 is missing)

/// indirect dependency is missing › an intermediate check. the scope should not have the comp3 object
#[test]
fn indirect_missing_the_local_scope_has_no_comp3() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency is missing › the indirect dependency exists as cache inside the dependent scope › bit tag
/// without --rebuild-deps-graph › should succeed / should not bring the missing dep from the dependent
#[test]
fn indirect_missing_tag_succeeds_without_bringing_comp3() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    b.bit("tag comp1 --unmodified");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.1");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency is missing › the indirect dependency exists as cache inside the dependent scope › bit tag
/// with --rebuild-deps-graph › should succeed / should bring the missing dep from the dependent
#[test]
fn indirect_missing_tag_rebuild_deps_graph_brings_comp3_from_the_dependent() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    b.bit("tag comp1 --unmodified");
    b.bit("tag comp1 --unmodified --rebuild-deps-graph");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.2");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency is missing › the indirect dependency exists as cache inside the dependent scope › bit import
/// › should bring the missing dep from the dependent
#[test]
fn indirect_missing_import_fetch_deps_brings_comp3_from_the_dependent() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    b.bit("import --fetch-deps");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency is missing › the indirect dependency exists as cache inside the dependent scope › bit export
/// to another remote › this new remote should bring the flattened dependency (comp3) from the dependent scope
#[test]
fn indirect_missing_export_to_another_remote_brings_comp3_into_it() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    fetch_missing_deps(
        &b,
        R,
        &[&format!("{R}/comp1@0.0.1"), &format!("{R}/comp2@0.0.1")],
    );
    let r3 = "remote3";
    let r3_dir = b.remote(r3);
    b.write("comp-new/index.js", &format!("require('@{R}/comp1');"));
    b.bit(&format!("add comp-new --scope {r3}"));
    b.bit("tag");
    b.bit("export");
    fetch_missing_deps(&b, r3, &[&format!("{r3}/comp-new@0.0.1")]);
    assert!(scope_has(&r3_dir, "comp3"));
}

/// indirect dependency is missing › the indirect dependency is missing in the dependent scope as well › an
/// intermediate check. the scope should not have the comp3 object / bit import › should not throw an error and not
/// bring the missing dep
#[test]
fn indirect_missing_everywhere_import_does_not_throw_or_bring_comp3() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    assert!(!scope_has(&h.root.join(R), "comp3"));
    import_workspace(&b);
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency is missing › the indirect dependency is missing in the dependent scope as well › bit tag
/// --rebuild-deps-graph › should throw an error about missing dependencies
#[test]
fn indirect_missing_everywhere_tag_rebuild_deps_graph_fails() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    import_workspace(&b);
    b.fails("tag comp1 --unmodified --rebuild-deps-graph");
}

/// indirect dependency is missing › the indirect dependency is missing in the dependent scope as well › bit tag
/// without --rebuild-deps-graph › should succeed
#[test]
fn indirect_missing_everywhere_tag_succeeds() {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    import_workspace(&b);
    b.bit("tag comp1 --unmodified");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.1");
}

// ---------------------------------------------------------------------------------------------------------------
// indirect dependency scope is down (import comp1 while remote2 is down)

/// comp1 imported with comp3 missing, then remote2's directory emptied entirely.
fn remote2_down(name: &str) -> (Helper, Helper) {
    let h = setup();
    let b = import_comp1_with_comp3_missing(&h, name);
    empty_dir(&h.root.join(R2));
    (h, b)
}

/// indirect dependency scope is down › an intermediate check. the scope should not have the comp3 object
#[test]
fn scope_down_the_local_scope_has_no_comp3() {
    let (_h, b) = remote2_down("ws2");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency scope is down › the indirect dependency exists as cache inside the dependent scope › bit tag
/// without --rebuild-deps-graph › should succeed / should not bring the missing dep from the dependent
#[test]
fn scope_down_tag_succeeds_without_bringing_comp3() {
    let (_h, b) = remote2_down("ws2");
    b.bit("tag comp1 --unmodified");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.1");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency scope is down › the indirect dependency exists as cache inside the dependent scope › bit tag
/// with --rebuild-deps-graph › should succeed / should bring the missing dep from the dependent
#[test]
fn scope_down_tag_rebuild_deps_graph_brings_comp3_from_the_dependent() {
    let (_h, b) = remote2_down("ws2");
    b.bit("tag comp1 --unmodified");
    b.bit("tag comp1 --unmodified --rebuild-deps-graph");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.2");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency scope is down › the indirect dependency exists as cache inside the dependent scope › bit
/// import › should bring the missing dep from the dependent
#[test]
fn scope_down_import_fetch_deps_brings_comp3_from_the_dependent() {
    let (_h, b) = remote2_down("ws2");
    b.bit("import --fetch-deps");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency scope is down › the indirect dependency is missing in the dependent scope as well › an
/// intermediate check. the scope should not have the comp3 object / bit import › should not throw an error and not
/// bring the missing dep
#[test]
fn scope_down_missing_everywhere_import_does_not_throw_or_bring_comp3() {
    let (h, b) = remote2_down("ws2");
    delete_comp3_from_remote(&h);
    assert!(!scope_has(&h.root.join(R), "comp3"));
    import_workspace(&b);
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// indirect dependency scope is down › the indirect dependency is missing in the dependent scope as well › bit tag
/// --rebuild-deps-graph › should throw an error about missing dependencies
#[test]
fn scope_down_missing_everywhere_tag_rebuild_deps_graph_fails() {
    let (h, b) = remote2_down("ws2");
    delete_comp3_from_remote(&h);
    import_workspace(&b);
    b.fails("tag comp1 --unmodified --rebuild-deps-graph");
}

/// indirect dependency scope is down › the indirect dependency is missing in the dependent scope as well › bit tag
/// without --rebuild-deps-graph › should succeed
#[test]
fn scope_down_missing_everywhere_tag_succeeds() {
    let (h, b) = remote2_down("ws2");
    delete_comp3_from_remote(&h);
    import_workspace(&b);
    b.bit("tag comp1 --unmodified");
    assert_tagged(&b, &format!("{R}/comp1"), "0.0.1");
}

// ---------------------------------------------------------------------------------------------------------------
// direct dependency is missing (import comp2 while comp3 is missing)

/// direct dependency is missing › an intermediate check. the scope should not have the comp3 object
#[test]
fn direct_missing_the_local_scope_has_no_comp3() {
    let h = setup();
    let b = import_comp2_with_comp3_missing(&h, "ws2");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// direct dependency is missing › the direct dependency exists as cache inside the dependent scope › bit import ›
/// should bring the missing dep from the dependent
#[test]
fn direct_missing_import_fetch_deps_brings_comp3_from_the_dependent() {
    let h = setup();
    let b = import_comp2_with_comp3_missing(&h, "ws2");
    b.bit("import --fetch-deps");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// direct dependency is missing › the direct dependency exists as cache inside the dependent scope › bit tag ›
/// should succeed / should bring the missing dep from the dependent (after the `bit import --fetch-deps` above)
#[test]
fn direct_missing_tag_succeeds_with_comp3_from_the_dependent() {
    let h = setup();
    let b = import_comp2_with_comp3_missing(&h, "ws2");
    b.bit("import --fetch-deps");
    import_workspace(&b);
    b.bit("tag comp2 --unmodified");
    assert_tagged(&b, &format!("{R}/comp2"), "0.0.1");
    assert!(scope_has(&local_scope(&b), "comp3"));
}

/// direct dependency is missing › the direct dependency is missing in the dependent scope as well › an intermediate
/// check. the scope should not have the comp3 object
#[test]
fn direct_missing_everywhere_the_remote_has_no_comp3() {
    let h = setup();
    let _b = import_comp2_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    assert!(!scope_has(&h.root.join(R), "comp3"));
}

/// direct dependency is missing › the direct dependency is missing in the dependent scope as well › bit import ›
/// should not throw an error and not bring the missing dep
#[test]
fn direct_missing_everywhere_import_fetch_deps_does_not_throw_or_bring_comp3() {
    let h = setup();
    let b = import_comp2_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    b.bit("import --fetch-deps");
    assert!(!scope_has(&local_scope(&b), "comp3"));
}

/// direct dependency is missing › the direct dependency is missing in the dependent scope as well › bit tag
/// --rebuild-deps-graph › should throw ComponentNotFound error because it is a direct dependency
#[test]
fn direct_missing_everywhere_tag_rebuild_deps_graph_fails_with_comp3_not_found() {
    let h = setup();
    let b = import_comp2_with_comp3_missing(&h, "ws2");
    delete_comp3_from_remote(&h);
    import_workspace(&b);
    let out = b.fails("tag comp2 --rebuild-deps-graph --unmodified");
    assert!(
        out.contains(&format!("{R2}/comp3")),
        "the error names the missing comp3:\n{out}"
    );
    assert_eq!(
        b.listed(&format!("{R}/comp2"))["localVersion"],
        "0.0.1",
        "nothing tagged"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// indirect dependency (comp3) has re-created with a different version

/// The before: comp3 created again in remote2 (a new component, tagged 0.0.2, exported); returns the case and a
/// fresh workspace to import into (`beforeImportScope`).
fn recreated() -> Helper {
    let h = setup();
    let c = h.another_workspace("creator", R);
    c.write("comp3/index.js", "");
    c.bit(&format!("add comp3 --scope {R2}"));
    c.bit("tag --ver 0.0.2");
    c.bit("export");
    h
}

/// `catComponent(remote2/comp3)` versions: (versions, orphanedVersions, head).
fn comp3_model(b: &Helper, scope: Option<&Path>) -> Value {
    cat_component(b, &format!("{R2}/comp3"), scope)
}

/// `expectToImportProperly`: comp3 with 0.0.1 in orphanedVersions, only 0.0.2 in versions, its head 0.0.2, and the
/// remote ref of remote2 at 0.0.2.
fn expect_to_import_properly(b: &Helper) {
    let comp3 = comp3_model(b, None);
    assert!(
        comp3["orphanedVersions"]["0.0.1"].is_string(),
        "comp3: should save 0.0.1 in the orphanedVersions prop: {comp3}"
    );
    assert!(
        comp3["versions"]["0.0.1"].is_null(),
        "comp3: should not have 0.0.1 in the versions object: {comp3}"
    );
    let hash = comp3["versions"]["0.0.2"].clone();
    assert!(hash.is_string(), "comp3: versions has 0.0.2: {comp3}");
    assert_eq!(
        comp3["head"], hash,
        "comp3: the head should be the same as 0.0.2"
    );
    let refs: Value = serde_json::from_str(&b.read(&format!(".bit/refs/remotes/{R2}/main")))
        .expect("remote2's remote ref file");
    let entry = refs
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"]["name"] == "comp3")
        .cloned()
        .unwrap_or_else(|| panic!("no comp3 in {refs}"));
    assert_eq!(entry["id"]["scope"], R2);
    assert_eq!(
        entry["head"], hash,
        "comp3: the remote ref hash should be the same as 0.0.2"
    );
}

/// indirect dependency (comp3) has re-created with a different version › should import comp1 successfully and bring
/// comp3@0.0.1 from the cache of comp1
#[test]
fn recreated_import_comp1_brings_cached_comp3() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 --fetch-deps -x"));
    let comp3 = comp3_model(&b, None);
    assert!(
        comp3["versions"]["0.0.1"].is_string() && comp3["versions"]["0.0.2"].is_null(),
        "{comp3}"
    );
}

/// indirect dependency (comp3) has re-created with a different version › should import comp2 successfully and bring
/// comp3@0.0.1 from the cache of comp2
#[test]
fn recreated_import_comp2_brings_cached_comp3() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 --fetch-deps -x"));
    let comp3 = comp3_model(&b, None);
    assert!(
        comp3["versions"]["0.0.1"].is_string() && comp3["versions"]["0.0.2"].is_null(),
        "{comp3}"
    );
}

/// importing both: comp1 and flatten-dep comp3 to the same workspace › importing comp1 (comp3 as cached) first then
/// comp3 (comp3 as direct) › expectToImportProperly (orphanedVersions / versions / head / remote ref)
#[test]
fn recreated_import_comp1_then_comp3() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 --fetch-deps -x"));
    b.bit(&format!("import {R2}/comp3 -x"));
    expect_to_import_properly(&b);
}

/// importing both: comp1 and flatten-dep comp3 to the same workspace › importing comp3 (comp3 as direct) first then
/// comp1 (comp3 as cached) › expectToImportProperly
#[test]
fn recreated_import_comp3_then_comp1() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R2}/comp3 -x"));
    b.bit(&format!("import {R}/comp1 --fetch-deps -x"));
    expect_to_import_properly(&b);
}

/// importing both: comp1 and flatten-dep comp3 to the same workspace › importing comp3 (comp3 as direct) and comp1
/// (comp3 as cached) at the same time › expectToImportProperly
#[test]
fn recreated_import_comp1_and_comp3_together() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 {R2}/comp3 --fetch-deps -x"));
    expect_to_import_properly(&b);
}

/// importing both: comp2 and direct-dep comp3 to the same workspace › importing comp2 (comp3 as cached) and then
/// comp3 › expectToImportProperly
#[test]
fn recreated_import_comp2_then_comp3() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 --fetch-deps -x"));
    b.bit(&format!("import {R2}/comp3 -x"));
    expect_to_import_properly(&b);
}

/// importing both: comp2 and direct-dep comp3 to the same workspace › importing comp3 and then comp2 ›
/// expectToImportProperly
#[test]
fn recreated_import_comp3_then_comp2() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R2}/comp3 -x"));
    b.bit(&format!("import {R}/comp2 --fetch-deps -x"));
    expect_to_import_properly(&b);
}

/// importing both: comp2 and direct-dep comp3 to the same workspace › importing comp3 and comp2 at the same time ›
/// expectToImportProperly / should be able to tag
#[test]
fn recreated_import_comp2_and_comp3_together_then_tag() {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 {R2}/comp3 --fetch-deps -x"));
    expect_to_import_properly(&b);
    b.bit("tag --unmodified");
}

/// `the remote of comp1 imports the new version of comp3` before, up to the export: comp2 and comp3 imported, comp2
/// tagged 0.0.7 (with comp3@0.0.2) and exported.
fn remote_imports_new_comp3() -> (Helper, Helper) {
    let h = recreated();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 {R2}/comp3 -x"));
    b.bit("tag --ver 0.0.7");
    b.bit("export --origin-directly");
    (h, b)
}

/// the remote of comp1 imports the new version of comp3 (via importMany of exporting comp1) › comp3: should save
/// 0.0.1 of in the orphanedVersions prop on the remote / should not have 0.0.1 in the versions object, only 0.0.2 on
/// the remote / the head should be the same as 0.0.2 not as 0.0.1 on the remote
#[test]
fn remote_imports_new_comp3_keeps_0_0_1_as_orphaned() {
    let (h, b) = remote_imports_new_comp3();
    fetch_missing_deps(&b, R, &[&format!("{R}/comp2@0.0.7")]);
    b.bit(&format!("import {R}/* {R2}/* --objects -x"));
    let comp3 = comp3_model(&b, Some(&h.root.join(R)));
    assert!(comp3["orphanedVersions"]["0.0.1"].is_string(), "{comp3}");
    assert!(comp3["versions"]["0.0.1"].is_null(), "{comp3}");
    assert!(comp3["versions"]["0.0.2"].is_string(), "{comp3}");
    assert_eq!(comp3["head"], comp3["versions"]["0.0.2"], "{comp3}");
}

/// the remote of comp1 imports the new version of comp3 (via importMany of exporting comp1) › should not change the
/// remote of comp3 (the FetchMissingDeps step, run on remote only, is left out: bitx has no run-action)
#[test]
fn remote_imports_new_comp3_does_not_change_comp3_origin() {
    let (h, b) = remote_imports_new_comp3();
    assert_eq!(
        b.listed(&format!("{R}/comp2"))["localVersion"],
        "0.0.7",
        "comp2 tagged 0.0.7"
    );
    b.bit(&format!("import {R}/* {R2}/* --objects -x"));
    let comp3 = comp3_model(&b, Some(&h.root.join(R2)));
    assert!(
        comp3
            .get("orphanedVersions")
            .is_none_or(|o| o.as_object().is_some_and(|m| m.is_empty())),
        "{comp3}"
    );
    assert!(comp3["versions"]["0.0.1"].is_null(), "{comp3}");
    assert!(comp3["versions"]["0.0.2"].is_string(), "{comp3}");
}

/// the remote of comp1 imports the new version of comp3 › importing comp3 and then comp1 which brings comp3 with
/// orphaned › should save the orphaned version of comp3 locally / should not throw an error on bit-tag of comp1
/// (`should not indicate that dependencies are missing` is output wording: not ported)
#[test]
fn remote_imports_new_comp3_then_import_comp3_and_comp1() {
    let (h, b) = remote_imports_new_comp3();
    fetch_missing_deps(&b, R, &[&format!("{R}/comp2@0.0.7")]);
    b.bit(&format!("import {R}/* {R2}/* --objects -x"));
    let c = h.another_workspace("ws3", R);
    c.bit(&format!("import {R2}/comp3 -x"));
    c.bit(&format!("import {R}/comp1 --fetch-deps -x"));
    let comp3 = comp3_model(&c, None);
    assert!(comp3["orphanedVersions"]["0.0.1"].is_string(), "{comp3}");
    component_package(&c, R, "comp2", "0.0.1");
    c.bit(&format!("tag {R}/comp1 --unmodified"));
}
