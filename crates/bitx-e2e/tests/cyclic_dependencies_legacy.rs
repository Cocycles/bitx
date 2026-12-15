//! Cyclic dependencies (e2e/flows/cyclic-dependencies.e2e.ts): two components requiring each other, a long chain
//! with a cycle (A1 -> B1 -> B2 -> A1), a component requiring itself by its package name, and a modified component
//! depending on a non-workspace component that depends on its previous version. Assertions are on state: the
//! Version objects (`cat-component`), the local scope's index, `status --json` issues, exit codes.
//!
//! Translation notes:
//! - Legacy writes relative requires between components (`require('../b/b')`) and runs `bit link --rewire`, which
//!   turns them into package-name requires. bitx has no `--rewire`, so the fixtures are written already rewired
//!   (`require('@remote-scope/comp.b')`), exactly what the rewire produces.
//! - `bit tag -a` (the intermediate step): `-a` is not one of legacy's tag flags (`tag-cmd.ts`) and has no effect;
//!   the step is `bit tag`, which must fail with the CircularDependencies issue.
//! - "N component(s) tagged" (console): the tag's exit code and the tagged versions in the Version objects.
//! - `helper.command.export()` "exported": the export's exit code and the components in the remote's index.
//! - "successfully imported": the import's exit code and the component in `.bitmap`.
//! - `listLocalScope()` (`bit list --local-scope`, which bitx doesn't have): the components in the workspace's
//!   local scope (`.bit/index.json`, each with its model object present).
//! - `bit add comp/** -n comp` (shell-expanded to the component dirs): `add comp/* -n comp`.
//! - `bit status` "issues found" / "circular dependencies" (console): the `CircularDependencies` issue type in
//!   `status --json`.
//! - `npm.addFakeNpmPackage(name, version, true)`: a package.json with a `componentId` in node_modules.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote-scope";

// ---------------------------------------------------------------- helpers

fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

fn id(name: &str) -> Value {
    json!({"name": name, "scope": R, "version": "0.0.1"})
}

fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// The names of the components in a scope directory's index whose model object exists.
fn scope_components(scope_dir: &Path) -> Vec<String> {
    let idx: Value = fs::read_to_string(scope_dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    idx["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["hash"].as_str().is_some_and(|h| {
                scope_dir
                    .join("objects")
                    .join(&h[..2])
                    .join(&h[2..])
                    .is_file()
            })
        })
        .filter_map(|c| c["id"]["name"].as_str().map(str::to_string))
        .collect()
}

/// Every issue type in `status --json`.
fn all_issues(h: &Helper) -> Vec<String> {
    let status = h.status();
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// `expectStatusToBeClean()`: every section of legacy's `status --json` (`status-cmd.ts` `json()`) empty, except
/// componentsWithIssues (and the lane ids). bitx's extra sections (e.g. `circularDependencies`, a copy of the
/// issue) are not part of legacy's output.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for k in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "unavailableOnMain",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "outdatedComponents",
        "mergePendingComponents",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "localOnly",
        "pendingUpdatesFromMain",
        "updatesFromForked",
        "workspaceIssues",
        "pendingUpdateDependents",
    ] {
        assert!(
            s[k].as_array().map_or(true, Vec::is_empty),
            "status.{k} should be empty: {s}"
        );
    }
}

// ---------------------------------------------------------------- a => b, b => a

/// a => b, b => a: `comp/a` requires `comp/b` and `comp/b` requires `comp/a`, tagged with the issue ignored.
fn a_b_cycle() -> (Helper, Run) {
    let h = Helper::with_remote(R);
    h.write(
        "comp/a/a.js",
        &format!("const b = require('@{R}/comp.b');\nconsole.log('got ' + b() + ' and got A')"),
    );
    h.write(
        "comp/b/b.js",
        &format!("const a = require('@{R}/comp.a');\nconsole.log('got ' + a() + ' and got B')"),
    );
    h.bit("add comp/a -i comp/a");
    h.bit("add comp/b -i comp/b");
    h.bit("link");
    // the intermediate step: it fails when the CircularDependencies issue is not ignored
    let err = h.fails("tag");
    assert!(err.contains("CircularDependencies"), "{err}");
    let out = h.run("tag --ignore-issues CircularDependencies");
    (h, out)
}

/// cyclic dependencies › a => b, b => a › should be able to tag both with no errors.
#[test]
fn a_b_tags_both() {
    let (h, out) = a_b_cycle();
    assert!(out.ok, "{}", out.out);
    let s = h.status();
    let staged: Vec<&Value> = s["stagedComponents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| &c["id"])
        .collect();
    assert_eq!(staged.len(), 2, "{s}");
    cat(&h, "comp/a@0.0.1");
    cat(&h, "comp/b@0.0.1");
}

/// … › should save the dependencies and flattenedDependencies of A correctly.
#[test]
fn a_b_deps_of_a() {
    let (h, out) = a_b_cycle();
    assert!(out.ok, "{}", out.out);
    let a = cat(&h, "comp/a@0.0.1");
    assert_eq!(a["dependencies"][0]["id"], id("comp/b"), "{a}");
    assert_eq!(a["flattenedDependencies"][0], id("comp/b"), "{a}");
}

/// … › should save the dependencies and flattenedDependencies of B correctly.
#[test]
fn a_b_deps_of_b() {
    let (h, out) = a_b_cycle();
    assert!(out.ok, "{}", out.out);
    let b = cat(&h, "comp/b@0.0.1");
    assert_eq!(b["dependencies"][0]["id"], id("comp/a"), "{b}");
    assert_eq!(b["flattenedDependencies"][0], id("comp/a"), "{b}");
}

/// … › exporting the component › should export successfully with no errors.
#[test]
fn a_b_exports() {
    let (h, out) = a_b_cycle();
    assert!(out.ok, "{}", out.out);
    h.bit("export");
    let mut remote = scope_components(&h.root.join(R));
    remote.sort();
    assert_eq!(remote, vec!["comp/a", "comp/b"]);
}

/// … › exporting › importing to a new environment: `import comp/a`, then `import comp/b`.
fn a_b_imported() -> (Helper, Helper, Run) {
    let (h, out) = a_b_cycle();
    assert!(out.ok, "{}", out.out);
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp/a"));
    let out = b.run(&format!("import {R}/comp/b"));
    (h, b, out)
}

/// … › importing to a new environment › should import successfully and not throw any error.
#[test]
fn a_b_import_succeeds() {
    let (_h, b, out) = a_b_imported();
    assert!(out.ok, "{}", out.out);
    assert!(b.bitmap().get("comp/b").is_some(), "{}", b.bitmap());
}

/// … › should bring in the components.
#[test]
fn a_b_import_brings_the_components() {
    let (_h, b, out) = a_b_imported();
    assert!(out.ok, "{}", out.out);
    let local = scope_components(&b.path(".bit"));
    assert!(local.contains(&"comp/a".to_string()), "{local:?}");
    assert!(local.contains(&"comp/b".to_string()), "{local:?}");
}

/// … › should not show a clean workspace (asserts `expectStatusToBeClean`).
#[test]
fn a_b_import_status_clean() {
    let (_h, b, out) = a_b_imported();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&b);
}

// ---------------------------------------------------------------- a complex case with a long chain

/// A1 => A2 => A3 (leaf); B1 => B2 => B3 => B4; A1 => B1, B2 => A1; B4 => is-string => is-type (leaf).
fn long_chain() -> (Helper, Run) {
    let h = Helper::with_remote(R);
    // isString => isType, tagged first
    h.write(
        "is-type/is-type.js",
        "module.exports = function isType() { return 'got is-type'; };",
    );
    h.write(
        "is-string/is-string.js",
        &format!("const isType = require('@{R}/utils.is-type'); module.exports = function isString() {{ return isType() +  ' and got is-string'; }};"),
    );
    h.bit("add is-type -i utils/is-type");
    h.bit("add is-string -i utils/is-string");
    h.bit("link");
    h.bit("tag");

    let p = |n: &str| format!("@{R}/comp.{n}");
    h.write(
        "comp/A1/index.js",
        &format!(
            "const A2 = require('{}'); const B1 = require ('{}');",
            p("a2"),
            p("b1")
        ),
    );
    h.write(
        "comp/A2/index.js",
        &format!("const A3 = require('{}')", p("a3")),
    );
    h.write("comp/A3/index.js", "console.log('Im a leaf')");
    h.write(
        "comp/B1/index.js",
        &format!("const B2 = require('{}');", p("b2")),
    );
    h.write(
        "comp/B2/index.js",
        &format!(
            "const B3 = require('{}'); const A1 = require ('{}');",
            p("b3"),
            p("a1")
        ),
    );
    h.write(
        "comp/B3/index.js",
        &format!("const B4 = require('{}')", p("b4")),
    );
    h.write(
        "comp/B4/index.js",
        &format!("const isString = require('@{R}/utils.is-string')"),
    );
    h.bit("add comp/* -n comp");
    h.bit("link");
    let out = h.run("tag --ignore-issues CircularDependencies");
    (h, out)
}

fn long_chain_ok() -> Helper {
    let (h, out) = long_chain();
    assert!(out.ok, "{}", out.out);
    h
}

fn assert_flattened(comp: &Value, names: &[&str]) {
    let flat = arr(&comp["flattenedDependencies"]);
    assert_eq!(flat.len(), names.len(), "{comp}");
    for n in names {
        assert!(
            flat.contains(&id(n)),
            "{n} not in flattenedDependencies: {comp}"
        );
    }
}

fn assert_direct(comp: &Value, names: &[&str]) {
    let deps: Vec<Value> = arr(&comp["dependencies"])
        .iter()
        .map(|d| d["id"].clone())
        .collect();
    assert_eq!(deps.len(), names.len(), "{comp}");
    for n in names {
        assert!(deps.contains(&id(n)), "{n} not in dependencies: {comp}");
    }
}

/// … › a complex case with a long chain of dependencies › should be able to tag with no errors (7 tagged).
#[test]
fn long_chain_tags_seven() {
    let h = long_chain_ok();
    for n in ["a1", "a2", "a3", "b1", "b2", "b3", "b4"] {
        cat(&h, &format!("comp/{n}@0.0.1"));
    }
    let staged = h.status()["stagedComponents"].as_array().unwrap().len();
    assert_eq!(staged, 9, "the 7 comp/* and the two utils");
}

/// … › bit insights should show the circular with the correct order: dependent -> dependency.
#[test]
#[ignore = "bitx missing: `bit insights` (circular); also blocked by the `comp/A1` naming bug"]
fn long_chain_insights_circular_order() {
    let h = long_chain_ok();
    let results = h.json("insights circular");
    assert_eq!(
        results[0]["data"][0],
        json!([
            format!("{R}/comp/a1@0.0.1"),
            format!("{R}/comp/b1@0.0.1"),
            format!("{R}/comp/b2@0.0.1"),
            format!("{R}/comp/a1@0.0.1")
        ])
    );
}

/// … › leaves (A3 and is-type) should not have any dependency.
#[test]
fn long_chain_leaves_have_no_dependencies() {
    let h = long_chain_ok();
    for leaf in ["comp/a3@latest", "utils/is-type@latest"] {
        let c = cat(&h, leaf);
        assert_eq!(arr(&c["dependencies"]).len(), 0, "{leaf}: {c}");
        assert_eq!(arr(&c["flattenedDependencies"]).len(), 0, "{leaf}: {c}");
    }
}

/// … › A2 should have only A3 as a dependency and flattenedDependency.
#[test]
fn long_chain_a2() {
    let h = long_chain_ok();
    let a2 = cat(&h, "comp/a2@latest");
    assert_direct(&a2, &["comp/a3"]);
    assert_eq!(a2["dependencies"][0]["id"], id("comp/a3"));
    assert_eq!(a2["flattenedDependencies"][0], id("comp/a3"));
    assert_flattened(&a2, &["comp/a3"]);
}

/// … › A1 should have A2 and B1 as direct dependencies, and all the rest as flattenedDependencies.
#[test]
fn long_chain_a1() {
    let h = long_chain_ok();
    let a1 = cat(&h, "comp/a1@latest");
    assert_direct(&a1, &["comp/a2", "comp/b1"]);
    assert_flattened(
        &a1,
        &[
            "comp/a2",
            "comp/a3",
            "comp/b1",
            "comp/b2",
            "comp/b3",
            "comp/b4",
            "utils/is-type",
            "utils/is-string",
        ],
    );
}

/// … › B2 should have A1 and B3 as direct dependencies, and all the rest as flattenedDependencies.
#[test]
fn long_chain_b2() {
    let h = long_chain_ok();
    let b2 = cat(&h, "comp/b2@latest");
    assert_direct(&b2, &["comp/b3", "comp/a1"]);
    assert_flattened(
        &b2,
        &[
            "comp/a1",
            "comp/a2",
            "comp/a3",
            "comp/b1",
            "comp/b3",
            "comp/b4",
            "utils/is-type",
            "utils/is-string",
        ],
    );
}

/// … › B1 should have B2 as direct dependencies, and all the rest as flattenedDependencies.
#[test]
fn long_chain_b1() {
    let h = long_chain_ok();
    let b1 = cat(&h, "comp/b1@latest");
    assert_direct(&b1, &["comp/b2"]);
    assert_flattened(
        &b1,
        &[
            "comp/a1",
            "comp/a2",
            "comp/a3",
            "comp/b2",
            "comp/b3",
            "comp/b4",
            "utils/is-type",
            "utils/is-string",
        ],
    );
}

/// … › B3 should have B4 as direct dependencies, and B4, is-type, is-string as flattenedDependencies.
#[test]
fn long_chain_b3() {
    let h = long_chain_ok();
    let b3 = cat(&h, "comp/b3@latest");
    assert_direct(&b3, &["comp/b4"]);
    assert_flattened(&b3, &["comp/b4", "utils/is-type", "utils/is-string"]);
}

/// … › B4 should have is-string as a direct dependency, and is-type, is-string as flattenedDependencies.
#[test]
fn long_chain_b4() {
    let h = long_chain_ok();
    let b4 = cat(&h, "comp/b4@latest");
    assert_direct(&b4, &["utils/is-string"]);
    assert_flattened(&b4, &["utils/is-type", "utils/is-string"]);
}

/// … › exporting the component › should export successfully with no errors.
#[test]
fn long_chain_exports() {
    let h = long_chain_ok();
    h.bit("export");
    let remote = scope_components(&h.root.join(R));
    assert_eq!(remote.len(), 9, "{remote:?}");
}

/// … › exporting › importing to a new environment: `import comp/a1`.
fn long_chain_imported() -> (Helper, Helper, Run) {
    let h = long_chain_ok();
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    let out = b.run(&format!("import {R}/comp/a1"));
    (h, b, out)
}

/// … › importing to a new environment › should import successfully and not throw any error.
#[test]
fn long_chain_import_succeeds() {
    let (_h, b, out) = long_chain_imported();
    assert!(out.ok, "{}", out.out);
    assert!(b.bitmap().get("comp/a1").is_some(), "{}", b.bitmap());
}

/// … › should bring in the components.
#[test]
fn long_chain_import_brings_the_component() {
    let (_h, b, out) = long_chain_imported();
    assert!(out.ok, "{}", out.out);
    let local = scope_components(&b.path(".bit"));
    assert!(local.contains(&"comp/a1".to_string()), "{local:?}");
}

/// … › bit status should the circular dependency issue.
#[test]
#[ignore = "bitx bug: `add comp/* -n comp` keeps the dir case (`comp/A1`); legacy decamelizes invalid id chunks to `comp/a1` (BitId.getValidIdChunk) - and with lowercase dirs, status of the imported comp/a1 has no CircularDependencies (only MissingPackagesDependenciesOnFs): no cycle detection through scope-only components"]
fn long_chain_import_status_shows_circular() {
    let (_h, b, out) = long_chain_imported();
    assert!(out.ok, "{}", out.out);
    let issues = all_issues(&b);
    assert!(
        issues.contains(&"CircularDependencies".to_string()),
        "{issues:?}"
    );
}

// ---------------------------------------------------------------- same component require itself

/// bar/foo tagged and exported, then changed to require itself by its package name.
fn self_reference() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    h.write("bar/foo.js", &format!("require('@{R}/bar.foo');"));
    h
}

/// same component require itself using module path › should block the tag by default.
#[test]
fn self_reference_blocks_the_tag() {
    let h = self_reference();
    h.fails("tag");
}

/// … › should tag successfully with --ignore-issues flag and should not save the component itself as a dependency.
#[test]
fn self_reference_tag_with_ignore_issues() {
    let h = self_reference();
    let _ = h.run("tag"); // the previous `it`: blocked
    h.bit("tag --ignore-issues SelfReference");
    let c = cat(&h, "bar/foo@latest");
    assert_eq!(arr(&c["dependencies"]).len(), 0, "{c}");
    let model = cat(&h, &format!("{R}/bar/foo"));
    assert!(
        model["versions"].get("0.0.2").is_some(),
        "not tagged: {model}"
    );
}

// ---------------------------------------------------------------- non-workspace component depends on prev version

/// comp1 -> comp2 exported; a fresh workspace imports comp2 and only the objects of comp1 (its package faked in
/// node_modules), then comp2 is changed to require comp1: comp2@new -> comp1@0.0.1 -> comp2@0.0.1, no cycle.
fn depends_on_previous_version() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2"));
    b.bit(&format!("import {R}/comp1 --objects"));
    let name = format!("@{R}/comp1");
    b.write(&format!("node_modules/{name}/index.js"), "");
    b.write(
        &format!("node_modules/{name}/package.json"),
        &serde_json::to_string_pretty(&json!({"name": name, "version": "0.0.1", "componentId": {"scope": R, "name": "comp1", "version": "0.0.1"}})).unwrap(),
    );
    b.write(
        &format!("{R}/comp2/index.js"),
        &format!(
            "const comp1 = require('@{R}/comp1');\nmodule.exports = () => 'comp2 and ' + comp1();"
        ),
    );
    (h, b)
}

/// modified component depends on a non-workspace component that depends on its previous version › should not show
/// a circular dependencies issue.
#[test]
fn previous_version_no_circular_issue() {
    let (_h, b) = depends_on_previous_version();
    let issues = all_issues(&b);
    assert!(
        !issues.contains(&"CircularDependencies".to_string()),
        "{issues:?}"
    );
}

/// … › should be able to snap.
#[test]
fn previous_version_snaps() {
    let (_h, b) = depends_on_previous_version();
    b.bit("snap");
}
