//! Writing the imported components' dependencies into the workspace (e2e/harmony/deps-write.e2e.ts): `bit deps
//! write` (to workspace.jsonc, and `--target=package.json`) and `bit import --write-deps=package.json`. Assertions are
//! on the workspace policy (workspace.jsonc) and the root package.json.
//!
//! Translation notes:
//! - `populateComponents(1)` then comp1/index.js requiring react and is-odd, `rootComponents: true`, the policy
//!   `is-odd: 1.0.0`, `install --add-missing-deps` (public npm), tag, export, as legacy's.
//! - `import <remote>/comp1@latest` (which installs in legacy) runs with `-x`: what's asserted is the policy written,
//!   not node_modules.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";

fn exported() -> Helper {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    populate_compiled(&h, R, 1);
    set_dependency_resolver(&h, "rootComponents", json!(true));
    h.write(
        "comp1/index.js",
        "const React = require(\"react\"); require(\"is-odd\"); // eslint-disable-line",
    );
    set_dependency_resolver(&h, "policy", json!({"dependencies": {"is-odd": "1.0.0"}}));
    h.bit("install --add-missing-deps");
    h.bit("tag");
    h.bit("export");
    h
}

fn deps_written() -> (Helper, Helper) {
    let h = exported();
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("import {R}/comp1@latest -x"));
    b.bit("deps write");
    b.bit("deps write --target=package.json");
    (h, b)
}

/// dependencies write › using deps write command › should add dependencies to workspace.jsonc.
#[test]
fn deps_write_adds_to_workspace_jsonc() {
    let (_h, b) = deps_written();
    assert_eq!(
        workspace_jsonc(&b)["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]
            ["is-odd"],
        "1.0.0"
    );
}

/// … › using deps write command › should add dependencies to package.json.
#[test]
fn deps_write_adds_to_package_json() {
    let (_h, b) = deps_written();
    let pj: Value = serde_json::from_str(&b.read("package.json")).unwrap();
    assert_eq!(pj["dependencies"]["is-odd"], "1.0.0", "{pj}");
}

/// … › using import command › should add dependencies to package.json.
#[test]
fn import_write_deps_adds_to_package_json() {
    let h = exported();
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!(
        "import {R}/comp1@latest --write-deps=package.json -x"
    ));
    let pj: Value = serde_json::from_str(&b.read("package.json")).unwrap();
    assert_eq!(pj["dependencies"]["is-odd"], "1.0.0", "{pj}");
}
