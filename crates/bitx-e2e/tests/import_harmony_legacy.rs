//! Import on Harmony (e2e/harmony/import-harmony.e2e.ts): the `it`s import_legacy.rs (the port of this suite) doesn't
//! have — an unsupported defaultDirectory placeholder, `import --path`, and installing a pre-release component
//! package. Everything else of the suite is in import_legacy.rs.
//!
//! Translation notes:
//! - `controlling where the component is written`: comp1 exported (the harness's dotless remote), then a fresh
//!   workspace connected to it; `importComponent('comp1')` = `import <remote>/comp1 -x` (as import_legacy.rs: nothing
//!   asserted needs the dependencies installed).
//! - `workspaceJsonc.setComponentsDir(dir)`: `teambit.workspace/workspace.defaultDirectory`.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";

fn exported_then_fresh() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    populate_compiled(&h, R, 1);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    (h, b)
}

fn set_components_dir(h: &Helper, dir: &str) {
    let mut v = workspace_jsonc(h);
    v["teambit.workspace/workspace"]["defaultDirectory"] = json!(dir);
    write_workspace_jsonc(h, &v);
}

/// import functionality on Harmony › controlling where the component is written (defaultDirectory placeholders and
/// --path) › should throw an error when the placeholder is not supported.
#[test]
fn an_unsupported_placeholder_fails_the_import() {
    let (_h, b) = exported_then_fresh();
    set_components_dir(&b, "{hello}/{name}");
    b.fails(&format!("import {R}/comp1 -x"));
}

/// … › should write to the given path when --path is used.
#[test]
fn import_path_writes_to_the_given_path() {
    let (_h, b) = exported_then_fresh();
    b.bit(&format!("import {R}/comp1 -x --path src"));
    assert!(b.path("src").is_dir());
    assert_eq!(b.bitmap()["comp1"]["rootDir"], "src", "{}", b.bitmap());
}

/// … › import and install components with pre-release versions › install as packages › should be able to install the
/// package with no errors.
#[test]
fn a_pre_release_component_package_installs() {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    populate_compiled(&h, R, 3);
    h.bit("tag --increment prerelease --prerelease-id beta");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("install @{R}/comp1@0.0.1-beta.0"));
}
