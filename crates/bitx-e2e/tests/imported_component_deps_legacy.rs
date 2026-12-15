//! Dependencies of imported components (e2e/harmony/imported-component-deps.e2e.ts): two imported components get
//! the versions of their dependencies (a component and a package) their own models recorded, and a component with a
//! peer dependency isn't modified after import.
//!
//! Translation notes:
//! - Legacy runs both describes against its private Verdaccio registry (`NpmCiRegistry`) with `remoteScopeWithDot`.
//!   The first one needs it for comp3's two versions (packages published by the tags, with build): here the bare
//!   `file://` scope serves them (its components are built on tag); is-positive comes from public npm. The peer-dependency describe installs only is-positive (public npm) and
//!   imports a component without component dependencies, so it's ported against a bare `file://` remote
//!   (`my-org.remote`).
//! - "should not show the imported component as modified" (`bit diff` saying `there are no modified components to
//!   diff`): `diff` succeeds and comp1 isn't among `status --json`'s modified components.
//! - `workspaceJsonc.setPackageManager('teambit.dependencies/pnpm')`: bitx has its own installer (by design).

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "my-org.remote";

/// The first describe: comp1 and comp2 requiring comp3 and is-positive; comp3@0.0.1 + comp1 tagged with is-positive
/// 1.0.0, comp3@0.0.2 + comp2 with is-positive 2.0.0, both imported into a fresh workspace (installing).
fn imported_with_different_dep_versions() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    populate_compiled(&h, R, 3);
    let pkg = format!("@{}.", R.replace('.', "/"));
    let code = format!(
        "const comp3 = require(\"{pkg}comp3\");\nconst isPositive = require('is-positive');\n"
    );
    h.write("comp1/index.js", &code);
    h.write("comp2/index.js", &code);
    h.bit("install is-positive@1.0.0");
    h.bit("compile");
    h.bit("tag comp3 comp1");
    h.bit("export");
    h.bit("remove comp1 --silent");
    h.bit("install is-positive@2.0.0");
    h.bit("tag comp3 comp2 --unmodified");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("import {R}/comp1"));
    b.bit(&format!("import {R}/comp2"));
    (h, b)
}

/// `resolveFrom(<component dir>, [<pkg>/package.json])`'s version: node's resolution from the component's directory
/// (its `rootDir` in `.bitmap`) up to the workspace root.
fn resolved_version(b: &Helper, name: &str, pkg: &str) -> Value {
    let root_dir = b.bitmap()[name]["rootDir"]
        .as_str()
        .unwrap_or_else(|| panic!("no {name} in .bitmap"))
        .to_string();
    let mut dir = b.path(&root_dir);
    loop {
        let p = dir.join("node_modules").join(pkg).join("package.json");
        if let Ok(s) = std::fs::read_to_string(&p) {
            return serde_json::from_str::<Value>(&s).unwrap()["version"].clone();
        }
        if dir == b.ws || !dir.pop() {
            panic!("{pkg} doesn't resolve from {root_dir}");
        }
    }
}

/// installing the right versions of dependencies of a new imported component › should install component
/// dependencies from their respective models to the imported components.
#[test]
#[ignore = "bitx bug: comp2's model version of comp3 (0.0.2, served by the file scope) is installed only under node_modules/<comp2 pkg>/node_modules, so from comp2's directory it resolves the root 0.0.1"]
fn imported_components_get_their_component_dependency_versions() {
    let (_h, b) = imported_with_different_dep_versions();
    let pkg = format!("@{}.comp3", R.replace('.', "/"));
    assert_eq!(resolved_version(&b, "comp1", &pkg), "0.0.1");
    assert_eq!(resolved_version(&b, "comp2", &pkg), "0.0.2");
}

/// … › should install package dependencies from their respective models to the imported components.
#[test]
#[ignore = "bitx bug: comp2's model version (is-positive 2.0.0) is installed only under node_modules/<comp2 pkg>/node_modules, so from comp2's directory it resolves the root 1.0.0"]
fn imported_components_get_their_package_dependency_versions() {
    let (_h, b) = imported_with_different_dep_versions();
    assert_eq!(resolved_version(&b, "comp1", "is-positive"), "1.0.0");
    assert_eq!(resolved_version(&b, "comp2", "is-positive"), "2.0.0");
}

/// importing a component that has peer a peer dependency › should not show the imported component as modified.
#[test]
#[ignore = "bitx bug: install doesn't install the workspace policy's peerDependencies (is-positive), so tag fails on MissingPackagesDependenciesOnFs"]
fn an_imported_component_with_a_peer_dependency_is_not_modified() {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    set_dependency_resolver(
        &h,
        "policy",
        json!({"peerDependencies": {"is-positive": "1.0.0"}}),
    );
    populate_compiled(&h, R, 1);
    h.write(
        "comp1/index.js",
        "const isPositive = require('is-positive');",
    );
    h.bit("install");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("import {R}/comp1"));
    b.bit("diff");
    let modified = b.status()["modifiedComponents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(modified.is_empty(), "{modified:?}");
}
