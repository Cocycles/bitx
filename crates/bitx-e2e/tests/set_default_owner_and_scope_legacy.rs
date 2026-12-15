//! Default owner and scope (e2e/harmony/set-default-owner-and-scope.e2e.ts): a workspace whose defaultScope has an
//! owner (`ci.<scope>`): the package name and node_modules link carry the owner as prefix (`@ci/<scope>.<name>`), the
//! models store the full scope and `@ci` as bindingPrefix, an import links the same package, and `pack` writes it.
//! Assertions are on node_modules, `cat-component`, the remote's index, the packed package.json.
//!
//! Translation notes:
//! - `Helper({ scopesOptions: { remoteScopeWithDot: true } })` + `setWorkspaceWithRemoteScope({
//!   addRemoteScopeAsDefaultScope: false })` + defaultScope set to the remote: `Helper::with_remote("ci.remote-scope")`
//!   (DEFAULT_OWNER is `ci`).
//! - `link -j` `legacyLinkResults[0].bound[0].to` (`node_modules/@ci/<scope>.utils.is-type/is-type.js`): the
//!   linked file at that path in the workspace.
//! - "exported components (1)" + the scope name (console): the component in the remote's index.
//! - `importComponent(id)`: `import <remote>/<id>`; `reInitWorkspace` + `addRemoteScope`: `another_workspace`.
//! - `packComponent(id, { d }, true)`: `bit pack <id> -d <dir>`, extracted to `<dir>/package`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::path::Path;

const R: &str = "ci.remote-scope";
const PKG: &str = "@ci/remote-scope.utils.is-type";
const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";

/// `author components`: utils/is-type.js added as utils/is-type, linked and tagged.
fn authored() -> Helper {
    let h = Helper::with_remote(R);
    h.write("utils/is-type.js", IS_TYPE);
    h.bit("add utils -i utils/is-type");
    h.bit("link -j");
    h.bit("tag");
    h
}

fn remote_has(dir: &Path, name: &str) -> bool {
    let idx: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).unwrap_or_default())
            .unwrap_or(Value::Null);
    idx["components"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["id"]["name"] == name && c["id"]["scope"] == R)
}

/// author components › should create link with default owner as prefix
#[test]
fn links_with_the_default_owner_as_prefix() {
    let h = authored();
    assert!(h.path("node_modules").is_dir());
    assert!(h.path(&format!("node_modules/{PKG}")).is_dir());
    assert!(h.path(&format!("node_modules/{PKG}/is-type.js")).is_file());
}

/// author components › after export › should export the component to correct scope
#[test]
fn exports_to_the_owner_scope() {
    let h = authored();
    h.bit("export");
    assert!(remote_has(&h.remote(R), "utils/is-type"));
}

/// author components › after export › validate models data › should store scope name with the format owner.scope
/// in the models
#[test]
fn the_model_stores_owner_dot_scope() {
    let h = authored();
    h.bit("export");
    let comp = h.json("cat-component utils/is-type");
    assert_eq!(comp["scope"], R, "{comp}");
}

/// author components › after export › validate models data › should store the default owner as the bindingPrefix
/// in the models
#[test]
fn the_models_store_the_owner_as_binding_prefix() {
    let h = authored();
    h.bit("export");
    let comp = h.json("cat-component utils/is-type");
    let version = h.json("cat-component utils/is-type@latest");
    assert_eq!(comp["bindingPrefix"], "@ci", "{comp}");
    assert_eq!(version["bindingPrefix"], "@ci", "{version}");
}

/// `post import`: exported, then imported into a fresh workspace.
fn imported() -> (Helper, Helper) {
    let h = authored();
    h.bit("export");
    let w = h.another_workspace("ws2", "my-scope");
    w.bit(&format!("import {R}/utils/is-type"));
    (h, w)
}

/// author components › after export › post import › should create links for the imported components
#[test]
fn import_links_the_owner_prefixed_package() {
    let (_h, w) = imported();
    assert!(w.path("node_modules").is_dir());
    assert!(w.path(&format!("node_modules/{PKG}")).is_dir());
}

/// `pack component`: `pack <id>@0.0.1 -d pack --json`, the tarball extracted (legacy's helper extracts
/// `metadata.tarPath` into its directory), its package.json.
fn packed() -> Value {
    let (_h, w) = imported();
    let dir = w.path("pack");
    let res = w.json(&format!(
        "pack {R}/utils/is-type@0.0.1 -d {}",
        dir.display()
    ));
    let tar = res["metadata"]["tarPath"]
        .as_str()
        .unwrap_or_else(|| panic!("tarPath: {res}"))
        .to_string();
    let out = std::process::Command::new("tar")
        .args(["-xzf", &tar, "-C"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tar: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(&std::fs::read_to_string(dir.join("package/package.json")).unwrap())
        .unwrap()
}

/// author components › after export › post import › pack component › should create package.json with correct name
#[test]
fn pack_writes_the_owner_prefixed_name() {
    let pj = packed();
    assert_eq!(pj["name"], PKG, "{pj}");
}

/// author components › after export › post import › pack component › should have the component id in package.json
#[test]
fn pack_writes_the_component_id() {
    let pj = packed();
    assert_eq!(pj["componentId"]["scope"], R, "{pj}");
    assert_eq!(pj["componentId"]["name"], "utils/is-type", "{pj}");
    assert_eq!(pj["componentId"]["version"], "0.0.1", "{pj}");
}
