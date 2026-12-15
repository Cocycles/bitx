//! A .bitmap workspace's root package.json is part of the workspace policy, as legacy's (the workspace aspect's root
//! policy, `getWorkspacePolicyFromPackageJson`): its packages are installed at the root whether a component imports
//! them or not (an app's native modules, fonts), and a package both it and workspace.jsonc's policy name gets the
//! package.json's range (legacy's `mergeWorkspacePolices`: the later policy wins) - installed, and recorded as the
//! components' dependency version (legacy's applyWorkspacePolicy). Its peerDependencies are peer policy. A root added
//! that the graph already has (a transitive dependency) is linked by the install that adds it.

use crate::common;

use common::*;
use std::fs;

/// The local registry, serving `@ci/*`: @ci/a 1.0.0 and 1.1.0, @ci/root-only, @ci/root-dev, and @ci/c depending on
/// @ci/b.
fn registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(h, &Package::new("@ci/b", "1.0.0"));
    reg.publish(
        h,
        &Package::new("@ci/c", "1.0.0").manifest(json!({ "dependencies": { "@ci/b": "1.0.0" } })),
    );
    for v in ["1.0.0", "1.1.0"] {
        reg.publish(h, &Package::new("@ci/a", v));
    }
    reg.publish(h, &Package::new("@ci/root-only", "1.0.0"));
    reg.publish(h, &Package::new("@ci/root-dev", "2.0.0"));
    reg
}

fn version_at(h: &Helper, rel: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("{rel}/package.json")))
        .unwrap_or_else(|e| panic!("{rel}: {e}"));
    pj["version"].as_str().unwrap().to_string()
}

/// The root package.json with `deps` as its dependencies and `dev` as its devDependencies (whatever else it has kept).
fn root_package_json(h: &Helper, deps: Value, dev: Value) {
    let mut pj: Value = fs::read_to_string(h.path("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({ "name": "ws" }));
    pj["dependencies"] = deps;
    pj["devDependencies"] = dev;
    h.write("package.json", &serde_json::to_string_pretty(&pj).unwrap());
}

#[test]
fn a_root_package_json_dependency_no_component_imports_is_installed_at_the_root() {
    let h = Helper::new();
    let _reg = registry(&h);
    h.write("comp1/index.js", "module.exports = require('@ci/a');\n");
    h.bit("add comp1");
    h.bit("install @ci/a@1.0.0");
    assert!(!h.path("node_modules/@ci/root-only").exists());

    root_package_json(
        &h,
        json!({ "@ci/root-only": "^1.0.0" }),
        json!({ "@ci/root-dev": "2.0.0" }),
    );
    let out = h.bit("install");
    assert!(
        !out.contains("already up to date"),
        "a root package.json change installs again: {out}"
    );
    assert_eq!(version_at(&h, "node_modules/@ci/root-only"), "1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/root-dev"), "2.0.0");
    // the component's own package stays as it was, once
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.0.0");
    let lock = h.read("bit.lock");
    assert!(
        lock.contains("@ci/root-only@1.0.0") && lock.contains("@ci/root-dev@2.0.0"),
        "{lock}"
    );

    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
}

/// A package both the root package.json and workspace.jsonc's policy name: the package.json's range, as legacy's.
#[test]
fn the_root_package_json_range_wins_over_the_workspace_policy() {
    let h = Helper::new();
    let _reg = registry(&h);
    h.write("comp1/index.js", "module.exports = require('@ci/a');\n");
    h.bit("add comp1");
    h.bit("install @ci/a@1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.0.0");
    root_package_json(&h, json!({ "@ci/a": "1.1.0" }), json!({}));
    h.bit("install");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.1.0");
    // ...and it's the component's dependency version, as legacy's applyWorkspacePolicy records it
    h.bit("tag");
    let comp = h.json("cat-component comp1@latest");
    assert_eq!(comp["packageDependencies"]["@ci/a"], "1.1.0", "{comp}");
}

/// The root package.json's peerDependencies are peer policy: a component importing one records it as a peer, at the
/// package.json's range.
#[test]
fn a_root_package_json_peer_is_peer_policy() {
    let h = Helper::new();
    let _reg = registry(&h);
    h.write("comp1/index.js", "module.exports = require('@ci/a');\n");
    h.bit("add comp1");
    root_package_json(&h, json!({}), json!({}));
    let mut pj: Value = serde_json::from_str(&h.read("package.json")).unwrap();
    pj["peerDependencies"] = json!({ "@ci/a": "^1.0.0" });
    h.write("package.json", &serde_json::to_string_pretty(&pj).unwrap());
    h.bit("install @ci/a@1.0.0");
    h.bit("tag");
    let comp = h.json("cat-component comp1@latest");
    assert_eq!(comp["peerPackageDependencies"]["@ci/a"], "^1.0.0", "{comp}");
    assert!(comp["packageDependencies"].get("@ci/a").is_none(), "{comp}");
}

/// comp1, requiring @ci/c (which depends on @ci/b), installed: @ci/b is in the graph, not at the root.
fn transitive_b(h: &Helper) {
    h.write("comp1/index.js", "module.exports = require('@ci/c');\n");
    h.bit("add comp1");
    h.bit("install @ci/c@1.0.0");
    assert!(
        !h.path("node_modules/@ci/b").exists(),
        "@ci/b is only @ci/c's dependency"
    );
}

/// A root package.json dependency the graph already has (another package's dependency): the install that adds it links
/// it at the root - the packages are the same, the root links aren't.
#[test]
fn a_root_package_json_dependency_already_in_the_graph_is_linked_at_once() {
    let h = Helper::new();
    let _reg = registry(&h);
    transitive_b(&h);
    root_package_json(&h, json!({ "@ci/b": "^1.0.0" }), json!({}));
    let out = h.bit("install");
    assert!(!out.contains("already up to date"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/b"), "1.0.0");
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
}

/// The same for workspace.jsonc's policy edited by hand.
#[test]
fn a_policy_dependency_already_in_the_graph_is_linked_at_once() {
    let h = Helper::new();
    let _reg = registry(&h);
    transitive_b(&h);
    let config = h.read("workspace.jsonc");
    assert!(config.contains("\"@ci/c\": \"1.0.0\""), "{config}");
    h.write(
        "workspace.jsonc",
        &config.replace(
            "\"@ci/c\": \"1.0.0\"",
            "\"@ci/c\": \"1.0.0\",\n        \"@ci/b\": \"1.0.0\"",
        ),
    );
    let out = h.bit("install");
    assert!(!out.contains("already up to date"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/b"), "1.0.0");
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
}
