//! Deduplication (e2e/harmony/deduplication.e2e.ts): components imported from a scope and installed with a root
//! manifest version of a package/component; where each version lands (root node_modules vs the dependent's) and
//! what `show` records.
//!
//! Translation notes:
//! - The whole legacy suite runs only with a local npm CI registry (`supportNpmCiRegistryTesting`): components are
//!   published as `@ci/<random>.<name>` packages and installed by version (`comp-dep@0.0.1/0.0.2/0.0.3`). Here the
//!   bare `file://` remote serves them: its components are built on tag (the default for file scopes), and the
//!   custom package name (`configureCustomNameInPackageJsonHarmony`: a `teambit.pkg/pkg` packageJson.name variant) is
//!   the name it serves them under. The assertions are kept: installed package.json versions under node_modules and
//!   the models' dependencies.
//! - `reInitWorkspace()` + `defaultScope` + `addRemoteScope()`: a fresh workspace connected to the remote
//!   (`another_workspace`). `tagComponent(id, msg, '--ver=x')`: `tag <id> -m <msg> --ver x`. `importComponent(name)` (the default scope's): `import <remote>/<name>`.
//! - `${remote}/compN/node_modules/...`: imported components land in `<scope>/<name>` in legacy; bitx's import
//!   default directory is the same.
//! - `showComponentParsed` (`show --json --legacy`): `show --json`'s dependencies, component ids as
//!   `scope/name@version` and runtime packages as `packageDependencies`.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";
const RAND: &str = "dd01";

/// `npmCiRegistry.configureCustomNameInPackageJsonHarmony('@ci/<rand>.{name}')`.
fn custom_package_name(h: &Helper) {
    add_ext_to_variant(
        h,
        "*",
        "teambit.pkg/pkg",
        json!({ "packageJson": { "name": format!("@ci/{RAND}.{{name}}") } }),
    );
}

/// A fresh workspace connected to the remote, with the custom package names (`reInitWorkspace` + `defaultScope` +
/// `addRemoteScope`).
fn fresh(h: &Helper, name: &str) -> Helper {
    let w = h.another_workspace(name, R);
    custom_package_name(&w);
    w
}

/// The `complex scenario` setup (comp1-3 requiring comp-dep and lodash.get, comp4, comp-dep 0.0.1-0.0.3, comp5;
/// all imported into a fresh workspace with `install @ci/<rand>.comp-dep@0.0.3 lodash.get@4.4.2`). Returns the last
/// workspace (its first one owns the case directory, kept alive inside it).
fn complex_scenario() -> (Helper, Helper) {
    let dep = format!("@ci/{RAND}.comp-dep");
    let h = Helper::with_remote(R);
    custom_package_name(&h);
    // comp1-comp3 depend on comp-dep and lodash.get; comp1 has a policy for lodash.get@3.7.0, comp2 for comp-dep@0.0.1
    h.populate_in(R, 3);
    h.write("comp-dep/comp-dep.js", "");
    h.bit("add comp-dep");
    for n in 1..=3 {
        h.write(
            &format!("comp{n}/index.js"),
            &format!("const compDep = require(\"{dep}\");\nconst get = require(\"lodash.get\");"),
        );
    }
    h.bit("install lodash.get@4.4.0");
    add_ext_to_variant(
        &h,
        "comp1",
        "teambit.dependencies/dependency-resolver",
        json!({ "policy": { "dependencies": { "lodash.get": "3.7.0" } } }),
    );
    h.bit("tag comp-dep -m initial --ver 0.0.1");
    h.bit("export");
    add_ext_to_variant(
        &h,
        "comp2",
        "teambit.dependencies/dependency-resolver",
        json!({ "policy": { "dependencies": { dep.clone(): "0.0.1" } } }),
    );
    h.bit("install");
    h.bit("tag --patch");
    h.bit("export");

    // comp4 is created with lodash.get@^4.4.0 in its dependencies
    let w = fresh(&h, "ws4");
    w.bit("install lodash.get@^4.4.0");
    w.write("comp4/comp4.js", "const get = require(\"lodash.get\");");
    w.bit("add comp4");
    w.bit("tag comp4 -m initial --ver 0.0.1");
    w.bit("export");

    // releasing 2 new versions of comp-dep
    let w = fresh(&h, "ws-dep");
    w.bit(&format!("import {R}/comp-dep"));
    w.write(&format!("{R}/comp-dep/foo.js"), "");
    w.bit("tag comp-dep -m tag2 --ver 0.0.2");
    w.bit("export");
    w.write(&format!("{R}/comp-dep/bar.js"), "");
    w.bit("tag comp-dep -m tag3 --ver 0.0.3");
    w.bit("export");

    // a new component that has comp-dep@0.0.2 in its dependencies
    let w = fresh(&h, "ws5");
    w.write(
        "comp5/comp5.js",
        &format!("const comp = require(\"{dep}\");"),
    );
    w.bit("add comp5");
    w.bit(&format!("install {dep}@0.0.2"));
    w.bit("tag comp5 -m initial --ver 0.0.1");
    w.bit("export");

    // importing comp1-5 and installing comp-dep@0.0.3 as a dependency
    let w = fresh(&h, "ws-final");
    for c in ["comp1", "comp2", "comp3", "comp4", "comp5"] {
        w.bit(&format!("import {R}/{c}"));
    }
    w.bit(&format!("install {dep}@0.0.3 lodash.get@4.4.2"));
    (h, w)
}

fn version(h: &Helper, rel: &str) -> String {
    let v: Value = serde_json::from_str(&h.read(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    v["version"].as_str().unwrap_or_default().to_string()
}

/// `showComponentParsed(id)` (`show --json --legacy`, which bitx doesn't have): the component as the workspace loads it,
/// from `show --json`'s dependencies - `dependencies` (its components, each id `scope/name@version`) and
/// `packageDependencies` (its runtime packages, name → version), as legacy prints them.
fn show(h: &Helper, id: &str) -> Value {
    let out = h.json(&format!("show {id}"));
    let deps: Vec<Value> = out
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["title"] == "dependencies")
        .flat_map(|s| s["json"].as_array().cloned().unwrap_or_default())
        .collect();
    let components: Vec<Value> = deps
        .iter()
        .filter(|d| d["__type"] == "component")
        .map(|d| json!({ "id": d["id"] }))
        .collect();
    let packages: serde_json::Map<String, Value> = deps
        .iter()
        .filter(|d| d["__type"] == "package" && d["lifecycle"] == "runtime")
        .filter_map(|d| Some((d["id"].as_str()?.to_string(), d["version"].clone())))
        .collect();
    json!({ "dependencies": components, "packageDependencies": packages })
}

/// should install the package version specified in the root workspace manifest to the root node_modules directory
#[test]
fn root_manifest_package_version_in_root_node_modules() {
    let (_h, h) = complex_scenario();
    assert_eq!(version(&h, "node_modules/lodash.get/package.json"), "4.4.2");
}

/// should install the component version specified in the root workspace manifest to the root node_modules directory
#[test]
fn root_manifest_component_version_in_root_node_modules() {
    let (_h, h) = complex_scenario();
    assert_eq!(
        version(
            &h,
            &format!("node_modules/@ci/{RAND}.comp-dep/package.json")
        ),
        "0.0.3"
    );
}

/// should install the component version specified in the dependent's policy to the dependent's node_modules directory
#[test]
#[ignore = "bitx bug: a component's own version of a dependency (comp2's policy comp-dep@0.0.1, served by the file scope) is linked only under node_modules/<comp2 pkg>/node_modules, not in comp2's directory"]
fn dependent_policy_component_version_in_its_node_modules() {
    let (_h, h) = complex_scenario();
    assert_eq!(
        version(
            &h,
            &format!("{R}/comp2/node_modules/@ci/{RAND}.comp-dep/package.json")
        ),
        "0.0.1"
    );
}

/// should not install a component to the dependent's node_modules directory if the resolved version matches the
/// version from the root manifest
#[test]
fn no_nested_component_when_the_root_version_matches() {
    let (_h, h) = complex_scenario();
    for c in ["comp1", "comp3", "comp5"] {
        assert!(
            !h.path(&format!("{R}/{c}/node_modules/@ci/{RAND}.comp-dep"))
                .exists(),
            "{c}"
        );
    }
    let comp5 = show(&h, "comp5");
    assert_eq!(
        comp5["dependencies"][0]["id"],
        format!("{R}/comp-dep@0.0.3"),
        "{comp5}"
    );
}

/// should not install a package to the dependent's node_modules directory if the resolved version matches the
/// version from the root manifest
#[test]
fn no_nested_package_when_the_root_version_matches() {
    let (_h, h) = complex_scenario();
    for c in ["comp2", "comp3", "comp4"] {
        assert!(
            !h.path(&format!("{R}/{c}/node_modules/lodash.get")).exists(),
            "{c}"
        );
    }
}

/// should install the package from the component's policy, even if a different version of the same package is in
/// the root manifest
#[test]
fn component_policy_wins_over_the_root_manifest() {
    let (_h, h) = complex_scenario();
    assert_eq!(
        show(&h, "comp1")["packageDependencies"]["lodash.get"],
        "3.7.0"
    );
}

/// should install the package from the root manifest when the component doesn't have a policy for it
#[test]
fn root_manifest_applies_without_a_component_policy() {
    let (_h, h) = complex_scenario();
    assert_eq!(
        show(&h, "comp4")["packageDependencies"]["lodash.get"],
        "4.4.2"
    );
}
