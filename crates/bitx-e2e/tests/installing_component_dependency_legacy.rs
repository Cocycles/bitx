//! Installing a component dependency (e2e/harmony/installing-component-dependency.e2e.ts): importing a component
//! installs its component dependency's package at the version recorded in the model, unless the workspace policy or
//! the component's `.bitmap` config (`deps set`) asks for another version. Assertions are on node_modules and the
//! dependency-resolver data of `show --json`.
//!
//! Translation notes:
//! - The whole describe runs against legacy's private registry (`NpmCiRegistry`): the tags publish comp1@0.0.1,
//!   comp2@0.0.1 and comp2@0.0.2 there, and the import installs comp2's package from it. Here the remote is a bare
//!   `file://` scope: its components are built on tag (the default for file scopes) and the scope serves their
//!   packages to install.
//! - `remoteScopeWithDot` makes legacy's package names `@<owner>/<scope>.compN`; with the remote `remote-scope` the
//!   names are `@remote-scope/compN` (`PKG`).
//! - `removeComponent('comp1')`: `remove comp1 --silent`. `tagComponent('comp2', undefined, '--unmodified')`:
//!   `tag comp2 --unmodified`. `dependenciesSet`: `deps set`. `reInitWorkspace` + `addRemoteScope` +
//!   `setupDefault`: a second workspace connected to the remote (`another_workspace`).
//! - Each `it` replays the earlier ones (the describe's cells share one workspace).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const PKG: &str = "@remote-scope/";

/// `showAspectConfig(id, dependency-resolver).data.dependencies`.
fn dr_deps(h: &Helper, id: &str) -> Vec<Value> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["id"] == DR))
                .cloned()
        })
        .unwrap_or_else(|| panic!("no {DR} config for {id}: {show}"))["data"]["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn installed_version(h: &Helper, pkg: &str) -> String {
    let v: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{pkg}/package.json"))).unwrap();
    v["version"].as_str().unwrap_or_default().to_string()
}

/// The describe's `before`: comp1@0.0.1 → comp2@0.0.1 exported, comp1 removed, comp2@0.0.2 exported; a new workspace
/// imports comp1. Returns (the first workspace, the importing one).
fn imported_ws() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.write(
        "comp1/index.js",
        &format!("const comp2 = require(\"{PKG}comp2\");"),
    );
    h.bit("install");
    h.bit("compile");
    h.bit("tag comp2 comp1");
    h.bit("export");
    h.bit("remove comp1 --silent");
    h.bit("tag comp2 --unmodified");
    h.bit("export");

    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp1"));
    (h, h2)
}

/// 'installing a component dependency' > 'should install the version of the component dependency from the model,
/// when it is not in the workspace policies'
#[test]
fn model_version_installed() {
    let (_h, h2) = imported_ws();
    assert_eq!(installed_version(&h2, &format!("{PKG}comp2")), "0.0.1");
}

/// … > 'should not install the version of the component dependency from the model, when the component dependency is
/// in the workspace policies'
#[test]
fn workspace_policy_version_wins() {
    let (_h, h2) = imported_ws();
    h2.bit(&format!("install {PKG}comp2@0.0.2"));
    assert_eq!(installed_version(&h2, &format!("{PKG}comp2")), "0.0.2");
    assert!(!h2
        .path(&format!("{R}/comp1/node_modules/{PKG}comp2/package.json"))
        .exists());
}

/// … > 'should not install the version of the component dependency from the model, when the component dependency is
/// in the bitmap config'
#[test]
fn bitmap_config_version_wins() {
    let (_h, h2) = imported_ws();
    h2.bit(&format!("install {PKG}comp2@0.0.2"));
    h2.bit(&format!("deps set comp1 {PKG}comp2@0.0.2"));
    h2.bit("install");
    assert_eq!(installed_version(&h2, &format!("{PKG}comp2")), "0.0.2");
    let ids: Vec<String> = dr_deps(&h2, "comp1")
        .iter()
        .filter_map(|d| d["id"].as_str().map(str::to_string))
        .collect();
    let comp2 = ids
        .iter()
        .find(|id| id.contains("comp2"))
        .unwrap_or_else(|| panic!("{ids:?}"));
    assert!(comp2.ends_with("0.0.2"), "{comp2}");
}
