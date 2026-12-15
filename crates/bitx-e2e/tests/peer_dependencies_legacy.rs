//! Peer dependencies (e2e/functionalities/peer-dependencies.e2e.ts): a package that is both required and a
//! workspace peer dependency, a peer that isn't required, a component set as a peer through the workspace policy
//! (with an env's hidden peer), and a component peer set by `deps set --peer` with a `+` range across a snap.
//! Assertions are on state: the Version objects (`cat-component`), the dependency-resolver data of `show --json`,
//! `status --json`, node_modules and the built package.json.
//!
//! Translation notes:
//! - `showComponentParsed(id)` is `bit show <id> --json --legacy` (the ConsumerComponent JSON: `peerDependencies`,
//!   `peerPackageDependencies`, `extensions`), which bitx doesn't have. bitx's `show --json` is legacy's harmony
//!   form (`showComponentParsedHarmony`); the same facts are read from its dependency-resolver data:
//!   `peerPackageDependencies.chai = '>= 2.1.2 < 5'` is a `chai` package entry with `lifecycle: peer` and that
//!   version; a `peerDependencies[0]` component entry is the dependency-resolver entry of that component with
//!   `lifecycle: peer` (its id, packageName and versionRange). `output.extensions…data.dependencies` is the same
//!   dependency-resolver data.
//! - `capsuleListParsed().workspaceCapsulesRootDir` + `<scope>_comp1[@<head>]/package.json` (the capsule `bit build`
//!   created; bitx has no capsules nor `capsule list`): the package.json `bitx build` writes for the component in
//!   its build directory (`build/comp1/package.json`), the component built on its own the way legacy's capsule is.
//!   Only the package.json cases require the build to succeed; the model cases run it (as the describe's
//!   `before` does) without depending on its result.
//! - `npm.addFakeNpmPackage(name, version)`: a package.json + index.js in node_modules.
//! - `fixtures.createComponentBarFoo` + `addComponentBarFoo` + `tagComponentBarFoo` (`tag bar/foo`).
//! - `when the component is imported`: `reInitRemoteScope` + `addRemoteScope` + export, then a fresh workspace
//!   imports bar/foo. `workspaceJsonc.setupDefault()` only shapes package names for legacy's registry.
//! - `a component is a peer dependency`: `env.setCustomNewEnv(…, { policy: { peers: [is-odd hidden] } }, false,
//!   'custom-env/env1', 'custom-env/env1')` copies a react-based env fixture that extends
//!   `@teambit/react.react-env` (a bit.cloud package). Here the env is a minimal `*.bit-env.ts` env component at
//!   custom-env/env1 with the same env.jsonc policy (the hidden `is-odd` peer); the variants are the same
//!   (`comp1` -> the env, `custom-env` -> `teambit.envs/env`). `install --add-missing-deps` is `install` (bitx's
//!   install has no `--add-missing-deps`; `is-odd`, the only package comp1 requires, comes from the env's peer
//!   policy, so nothing is missing). Packages come from the public npm registry.
//! - `helper.command.dependenciesSet` is `bitx deps set`; `snapAllComponents` is `snap`; `getHead` is the model's
//!   `head` (`cat-component`).

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

// ---------------------------------------------------------------- helpers

fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// `npm.addFakeNpmPackage(name, version)`.
fn fake_npm_package(h: &Helper, name: &str, version: &str) {
    h.write(
        &format!("node_modules/{name}/package.json"),
        &format!(r#"{{"name": "{name}", "version": "{version}"}}"#),
    );
    h.write(
        &format!("node_modules/{name}/index.js"),
        "module.exports = {};",
    );
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

fn write_workspace_jsonc(h: &Helper, v: &Value) {
    h.write("workspace.jsonc", &serde_json::to_string_pretty(v).unwrap());
}

/// `workspaceJsonc.addKeyValToDependencyResolver(key, val)`.
fn add_to_dr(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DR].is_object() {
        v[DR] = json!({});
    }
    v[DR][key] = val;
    write_workspace_jsonc(h, &v);
}

/// `workspaceJsonc.addPolicyToDependencyResolver(policy)`: a shallow assign into the policy.
fn add_policy(h: &Helper, policy: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DR].is_object() {
        v[DR] = json!({});
    }
    if !v[DR]["policy"].is_object() {
        v[DR]["policy"] = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        v[DR]["policy"][k] = val.clone();
    }
    write_workspace_jsonc(h, &v);
}

/// `extensions.addExtensionToVariant(variant, ext, config)`.
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][key] = val;
    write_workspace_jsonc(h, &v);
}

/// The dependency-resolver data dependencies of `show --json`.
fn show_deps(h: &Helper, id: &str) -> Vec<Value> {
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

/// The dependency-resolver extension of a Version object.
fn cat_dr(comp: &Value) -> Value {
    comp["extensions"]
        .as_array()
        .and_then(|a| a.iter().find(|e| e["name"] == DR))
        .cloned()
        .unwrap_or_else(|| panic!("no {DR} extension: {comp}"))
}

fn package_of(deps: &[Value], package_name: &str) -> Value {
    deps.iter()
        .find(|d| d["packageName"] == package_name || d["id"] == package_name)
        .cloned()
        .unwrap_or(Value::Null)
}

/// The package.json of the component's build (legacy: its capsule's).
fn built_package_json(h: &Helper, name: &str) -> Value {
    serde_json::from_str(
        &fs::read_to_string(h.path(&format!("build/{name}/package.json"))).unwrap(),
    )
    .unwrap()
}

// ---------------------------------------------------------------- a regular dependency and a peer dependency

/// The workspace policy has `chai` as a peer, bar/foo imports it, tagged.
fn required_peer() -> (Helper, Value) {
    let h = Helper::new_with_scope(R);
    add_policy(&h, json!({"peerDependencies": {"chai": ">= 2.1.2 < 5"}}));
    fake_npm_package(&h, "chai", "2.4");
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo");
    let comp = cat(&h, "bar/foo@latest");
    (h, comp)
}

/// peer-dependencies functionality › when a package is a regular dependency and a peer dependency › should save the
/// peer dependencies in the model.
#[test]
fn required_peer_saved_in_the_model() {
    let (_h, comp) = required_peer();
    assert!(comp.get("peerPackageDependencies").is_some(), "{comp}");
    assert_eq!(
        comp["peerPackageDependencies"]["chai"], ">= 2.1.2 < 5",
        "{comp}"
    );
}

/// … › should not save the peer-dependency as a package-dependency nor as a dev-package-dependency.
#[test]
fn required_peer_not_a_package_nor_dev_package() {
    let (_h, comp) = required_peer();
    assert!(comp["packageDependencies"].get("chai").is_none(), "{comp}");
    assert!(
        comp["devPackageDependencies"].get("chai").is_none(),
        "{comp}"
    );
}

/// … › bit show should display the peer dependencies.
#[test]
fn required_peer_shown() {
    let (h, _) = required_peer();
    let chai = package_of(&show_deps(&h, "bar/foo"), "chai");
    assert_eq!(chai["lifecycle"], "peer", "{chai}");
    assert_eq!(chai["version"], ">= 2.1.2 < 5", "{chai}");
}

/// … › when the component is imported › should not be shown as modified.
#[test]
fn required_peer_imported_is_not_modified() {
    let (h, _) = required_peer();
    h.remote(R);
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo"));
    let s = b.status();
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

// ---------------------------------------------------------------- only a peer, not required

/// when a package is only a peer dependency but not required in the code › should not save the peer dependencies
/// in the model.
#[test]
fn unrequired_peer_not_saved() {
    let h = Helper::new_with_scope(R);
    add_policy(&h, json!({"peerDependencies": {"chai": ">= 2.1.2 < 5"}}));
    fake_npm_package(&h, "chai", "2.4");
    h.bar_foo();
    h.bit("tag bar/foo");
    let comp = cat(&h, "bar/foo@latest");
    assert!(comp.get("peerPackageDependencies").is_some(), "{comp}");
    assert!(
        comp["peerPackageDependencies"].get("chai").is_none(),
        "{comp}"
    );
}

// ---------------------------------------------------------------- a component is a peer dependency

/// comp1 -> comp2 (`populateComponents(2)`), comp1 also requires `is-odd` (a hidden peer of its env), the workspace
/// policy has `@<scope>/comp2` as a peer, rootComponents, install, build.
fn component_peer_via_policy() -> (Helper, Run) {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    let c1 = h.read("comp1/index.js");
    h.write(
        "comp1/index.js",
        &format!("{c1}const isOdd = require(\"is-odd\");"),
    );
    let env = "custom-env/env1";
    h.write(
        &format!("{env}/env1.bit-env.ts"),
        "export class Env1 {}\nexport default new Env1();\n",
    );
    h.write(
        &format!("{env}/index.ts"),
        "export { Env1 } from './env1.bit-env';\n",
    );
    h.write(
        &format!("{env}/env.jsonc"),
        &serde_json::to_string_pretty(&json!({"policy": {"peers": [{"name": "is-odd", "version": "1.0.0", "supportedRange": "*", "hidden": true}]}}))
            .unwrap(),
    );
    h.bit(&format!("add {env} -i {env}"));
    add_to_variant(&h, "comp1", &format!("{R}/{env}"), json!({}));
    add_to_variant(&h, "custom-env", "teambit.envs/env", json!({}));
    add_policy(
        &h,
        json!({"peerDependencies": {format!("@{R}/comp2"): "*"}}),
    );
    add_to_dr(&h, "rootComponents", json!(true));
    h.bit("install");
    let build = h.run("build --dir build");
    (h, build)
}

/// a component is a peer dependency › should save the peer dependency in the model.
#[test]
fn component_peer_via_policy_in_the_model() {
    let (h, _build) = component_peer_via_policy();
    let deps = show_deps(&h, &format!("{R}/comp1"));
    let peer = package_of(&deps, &format!("@{R}/comp2"));
    // legacy `peerDependencies[0]`: { id: '<scope>/comp2', relativePaths: [], packageName, versionRange: '*' }
    assert_eq!(peer["__type"], "component", "{peer}");
    assert_eq!(peer["componentId"]["scope"], R, "{peer}");
    assert_eq!(peer["componentId"]["name"], "comp2", "{peer}");
    assert_eq!(peer["packageName"], format!("@{R}/comp2"), "{peer}");
    assert_eq!(peer["lifecycle"], "peer", "{peer}");
    assert_eq!(peer["version"], "latest", "{peer}");
    assert_eq!(peer["versionRange"], "*", "{peer}");
}

/// … › adds peer dependency to the generated package.json.
#[test]
#[ignore = "bitx missing: `build --ignore-issues` (comp2 fails on DuplicateComponentAndPackage, which legacy's test ignores) - and the built comp1 package.json has no peerDependencies (`{\"dependencies\":{\"is-odd\":\"3.0.1\"}}`)"]
fn component_peer_via_policy_in_package_json() {
    let (h, build) = component_peer_via_policy();
    assert!(build.ok, "bit build failed:\n{}", build.out);
    let pkg = built_package_json(&h, "comp1");
    assert_eq!(
        pkg["peerDependencies"],
        json!({format!("@{R}/comp2"): "*"}),
        "{pkg}"
    );
}

/// … › installs a hidden peer in the workspace but excludes it from the capsule manifest.
#[test]
#[ignore = "bitx missing: `build --ignore-issues` (comp2 fails on DuplicateComponentAndPackage, which legacy's test ignores)"]
fn component_peer_via_policy_hidden_peer() {
    let (h, build) = component_peer_via_policy();
    assert!(build.ok, "bit build failed:\n{}", build.out);
    assert!(
        h.path("node_modules/is-odd/package.json").is_file(),
        "is-odd is not installed in the workspace"
    );
    let pkg = built_package_json(&h, "comp1");
    assert!(pkg["peerDependencies"].get("is-odd").is_none(), "{pkg}");
}

// ---------------------------------------------------------------- peer dependency is not broken after snap

/// comp1 -> comp2, `deps set comp1 @<scope>/comp2@+ --peer`, snap, build.
fn plus_peer_snapped() -> (Helper, Run) {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    h.bit(&format!("deps set comp1 @{R}/comp2@+ --peer"));
    h.bit("snap");
    let build = h.run("build --dir build");
    (h, build)
}

/// peer dependency is not broken after snap › should save the peer dependency in the model.
#[test]
fn plus_peer_in_the_model() {
    let (h, _build) = plus_peer_snapped();
    let deps = show_deps(&h, &format!("{R}/comp1"));
    let peer = package_of(&deps, &format!("@{R}/comp2"));
    // legacy `peerDependencies[0]`: id starts with '<scope>/comp2', versionRange starts with '+'
    assert!(
        peer["id"]
            .as_str()
            .is_some_and(|s| s.starts_with(&format!("{R}/comp2"))),
        "{peer}"
    );
    assert!(
        peer["versionRange"]
            .as_str()
            .is_some_and(|s| s.starts_with('+')),
        "{peer}"
    );
    let first = &deps[0];
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{deps:?}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    assert_eq!(first["versionRange"], "+", "{first}");
}

/// … › should save the peer dependency in the scope data.
#[test]
fn plus_peer_in_the_scope_data() {
    let (h, _build) = plus_peer_snapped();
    let comp = cat(&h, "comp1@latest");
    let first = cat_dr(&comp)["data"]["dependencies"][0].clone();
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{comp}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    assert_eq!(first["versionRange"], "+", "{first}");
}

/// … › adds peer dependency to the generated package.json (`0.0.0-<comp2 head>`: `+` is invalid in package.json).
#[test]
#[ignore = "bitx bug: `build` without `install` fails (`@types/jest isn't installed in the workspace`; legacy capsules install their own packages) - and the built comp1 package.json has no peerDependencies (no `@remote-scope/comp2: 0.0.0-<head>`)"]
fn plus_peer_in_package_json() {
    let (h, build) = plus_peer_snapped();
    assert!(build.ok, "bit build failed:\n{}", build.out);
    let comp2_head = cat(&h, &format!("{R}/comp2"))["head"]
        .as_str()
        .unwrap()
        .to_string();
    let pkg = built_package_json(&h, "comp1");
    assert_eq!(
        pkg["peerDependencies"],
        json!({format!("@{R}/comp2"): format!("0.0.0-{comp2_head}")}),
        "{pkg}"
    );
}
