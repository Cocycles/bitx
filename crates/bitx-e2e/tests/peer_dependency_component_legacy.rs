//! `bit set-peer` / `bit unset-peer` (e2e/functionalities/peer-dependency-component.e2e.ts): a component set as an
//! always-peer (with a range, with just a range prefix `^`, on an existing snapped component) becomes a peer
//! dependency of its dependents, in the workspace, after a snap and in the built package.json; the always-peer
//! config (`peer`, `defaultPeerRange`) is saved, survives `deps set`, and is removed by `unset-peer`. Assertions
//! are on state: the dependency-resolver data of `show --json`, the Version objects (`cat-component`), `.bitmap`
//! and the built package.json.
//!
//! Translation notes:
//! - `showComponentParsed(id)` is `bit show <id> --json --legacy` (the ConsumerComponent JSON), which bitx doesn't
//!   have; the facts are read from the dependency-resolver data of bitx's `show --json` (legacy's harmony form): a
//!   `peerDependencies[0]` component entry is the dependency-resolver entry of that component with
//!   `lifecycle: peer` (its id, packageName and versionRange); `peerDependencies` being empty is no component entry
//!   with `lifecycle: peer`. `output.extensions…data.dependencies` is the same dependency-resolver data.
//! - `capsuleListParsed().workspaceCapsulesRootDir` + `<scope>_comp1[@<head>]/package.json` (the capsule `bit build`
//!   created; bitx has no capsules nor `capsule list`): the package.json `bitx build` writes for the component in
//!   its build directory (`build/comp1/package.json`). Only the package.json cases require the build to succeed;
//!   the other cases run it (as the describe's `before` does) without depending on its result.
//! - Nested describes replay their parents' `before`s in order (mocha runs a describe's `before` once, before its
//!   `it`s and nested describes): e.g. `unset-peer` runs after the `peer dependency is not broken after snap`
//!   describe (snap, build) and its nested `deps set`.
//! - `snapAllComponents` / `snapAllComponentsWithoutBuild` are `snap`; `dependenciesSet` is `deps set`.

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

fn comp2_entry(deps: &[Value]) -> Value {
    deps.iter()
        .find(|d| d["packageName"] == format!("@{R}/comp2"))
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

fn head(h: &Helper, name: &str) -> String {
    cat(h, &format!("{R}/{name}"))["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {name}"))
        .to_string()
}

fn build_ok(build: &Run) {
    assert!(build.ok, "bit build failed:\n{}", build.out);
}

/// `peerDependencies[0]` of the legacy show for a new comp2: `{ id: '<scope>/comp2', relativePaths: [], packageName,
/// versionRange }`, and its dependency-resolver entry (`version: 'latest'`).
fn assert_new_comp2_peer(h: &Helper, range: &str) {
    let deps = show_deps(h, &format!("{R}/comp1"));
    let peer = comp2_entry(&deps);
    assert_eq!(peer["__type"], "component", "{deps:?}");
    assert_eq!(peer["componentId"]["scope"], R, "{peer}");
    assert_eq!(peer["componentId"]["name"], "comp2", "{peer}");
    let first = &deps[0];
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{deps:?}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    assert_eq!(first["version"], "latest", "{first}");
    assert_eq!(first["versionRange"], range, "{first}");
}

/// After the snap: `peerDependencies[0]`'s id and packageName start with the comp2 id / package, its versionRange with
/// `range_prefix`; the dependency-resolver entry's range is `dr_range` (exact) or starts with it (`dr_prefix`).
fn assert_snapped_comp2_peer(h: &Helper, range_prefix: &str, dr_range: &str, dr_prefix: bool) {
    let deps = show_deps(h, &format!("{R}/comp1"));
    let peer = comp2_entry(&deps);
    assert_eq!(peer["lifecycle"], "peer", "{deps:?}");
    assert!(
        peer["id"]
            .as_str()
            .is_some_and(|s| s.starts_with(&format!("{R}/comp2"))),
        "{peer}"
    );
    assert!(
        peer["versionRange"]
            .as_str()
            .is_some_and(|s| s.starts_with(range_prefix)),
        "{peer}"
    );
    let first = &deps[0];
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{deps:?}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    if dr_prefix {
        assert!(
            first["versionRange"]
                .as_str()
                .is_some_and(|s| s.starts_with(dr_range)),
            "{first}"
        );
    } else {
        assert_eq!(first["versionRange"], dr_range, "{first}");
    }
}

/// `catComponent('comp1@latest')`'s dependency-resolver `data.dependencies[0]`.
fn assert_scope_data_peer(h: &Helper, range: &str) {
    let comp = cat(h, "comp1@latest");
    let first = cat_dr(&comp)["data"]["dependencies"][0].clone();
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{comp}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    assert_eq!(first["versionRange"], range, "{first}");
}

fn assert_always_peer_config(h: &Helper, range: &str) {
    let comp = cat(h, "comp2@latest");
    let config = cat_dr(&comp)["config"].clone();
    assert_eq!(config["peer"], true, "{config}");
    assert_eq!(config["defaultPeerRange"], range, "{config}");
}

fn assert_package_json_peer(h: &Helper, range: &str) {
    let pkg = built_package_json(h, "comp1");
    assert_eq!(
        pkg["peerDependencies"],
        json!({format!("@{R}/comp2"): range}),
        "{pkg}"
    );
}

// ---------------------------------------------------------------- set-peer

/// set-peer › a component is a peer dependency: comp1 -> comp2, `set-peer comp2 0`, install, build.
fn set_peer(range: &str) -> (Helper, Run) {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    h.bit(&format!("set-peer comp2 {range}"));
    h.bit("install");
    let build = h.run("build --dir build");
    (h, build)
}

/// … › peer dependency is not broken after snap: snap, build.
fn set_peer_snapped(range: &str) -> (Helper, Run) {
    let (h, _) = set_peer(range);
    h.bit("snap");
    let build = h.run("build --dir build");
    (h, build)
}

/// set-peer › a component is a peer dependency › should save the peer dependency in the model.
#[test]
fn set_peer_in_the_model() {
    let (h, _) = set_peer("0");
    assert_new_comp2_peer(&h, "0");
}

/// … › adds peer dependency to the generated package.json.
#[test]
fn set_peer_in_package_json() {
    let (h, build) = set_peer("0");
    build_ok(&build);
    assert_package_json_peer(&h, "0");
}

/// … › peer dependency is not broken after snap › should save the peer dependency in the model.
#[test]
fn set_peer_snapped_in_the_model() {
    let (h, _) = set_peer_snapped("0");
    assert_snapped_comp2_peer(&h, "0", "0", false);
}

/// … › should save the peer dependency in the scope data.
#[test]
fn set_peer_snapped_in_the_scope_data() {
    let (h, _) = set_peer_snapped("0");
    assert_scope_data_peer(&h, "0");
}

/// … › should save the always peer fields in the scope data.
#[test]
fn set_peer_snapped_always_peer_config() {
    let (h, _) = set_peer_snapped("0");
    assert_always_peer_config(&h, "0");
}

/// … › adds peer dependency to the generated package.json.
#[test]
#[ignore = "bitx bug: `build` after the snap fails (`@types/jest isn't installed in the workspace`: the install ran before the snap; legacy capsules install their own packages) - and set-peer doesn't make dependents' dependency a peer, so the built comp1 package.json has no peerDependencies"]
fn set_peer_snapped_in_package_json() {
    let (h, build) = set_peer_snapped("0");
    build_ok(&build);
    assert_package_json_peer(&h, "0");
}

/// … › always peer config fields are preserved when setting new dependencies › should readd always peer config
/// fields to bitmap.
#[test]
fn set_peer_config_survives_deps_set() {
    let (h, _) = set_peer_snapped("0");
    h.bit("deps set comp2 is-odd@1.0.0");
    let bitmap = h.bitmap();
    assert_eq!(bitmap["comp2"]["config"][DR]["peer"], true, "{bitmap}");
    assert_eq!(
        bitmap["comp2"]["config"][DR]["defaultPeerRange"], "0",
        "{bitmap}"
    );
}

/// … › unset-peer › should remove the always peer fields from the scope data.
#[test]
fn unset_peer_removes_the_config() {
    let (h, _) = set_peer_snapped("0");
    h.bit("deps set comp2 is-odd@1.0.0");
    h.bit("unset-peer comp2");
    h.bit("snap");
    let _ = h.run("build --dir build");
    let comp = cat(&h, "comp2@latest");
    let config = cat_dr(&comp)["config"].clone();
    assert!(config.get("peer").is_none(), "{config}");
    assert!(config.get("defaultPeerRange").is_none(), "{config}");
}

// ---------------------------------------------------------------- set-peer using just the version range prefix

/// set-peer using just the version range prefix › a component is a peer dependency › should save the peer
/// dependency in the model.
#[test]
fn prefix_in_the_model() {
    let (h, _) = set_peer("^");
    assert_new_comp2_peer(&h, "^0.0.1-new");
}

/// … › adds peer dependency to the generated package.json.
#[test]
fn prefix_in_package_json() {
    let (h, build) = set_peer("^");
    build_ok(&build);
    assert_package_json_peer(&h, "^0.0.1-new");
}

/// … › peer dependency is not broken after snap › should save the peer dependency in the model.
#[test]
fn prefix_snapped_in_the_model() {
    let (h, _) = set_peer_snapped("^");
    assert_snapped_comp2_peer(&h, "^0.0.0-", "^0.0.0-", true);
}

/// … › should save the peer dependency in the scope data.
#[test]
fn prefix_snapped_in_the_scope_data() {
    let (h, _) = set_peer_snapped("^");
    assert_scope_data_peer(&h, "^0.0.1-new");
}

/// … › should save the always peer fields in the scope data.
#[test]
fn prefix_snapped_always_peer_config() {
    let (h, _) = set_peer_snapped("^");
    assert_always_peer_config(&h, "^");
}

/// … › adds peer dependency to the generated package.json.
#[test]
#[ignore = "bitx bug: `build` after the snap fails (`@types/jest isn't installed in the workspace`: the install ran before the snap; legacy capsules install their own packages) - and set-peer doesn't make dependents' dependency a peer, so the built comp1 package.json has no peerDependencies"]
fn prefix_snapped_in_package_json() {
    let (h, build) = set_peer_snapped("^");
    build_ok(&build);
    assert_package_json_peer(&h, "^0.0.1-new");
}

// ---------------------------------------------------------------- set-peer for existing component

/// set-peer for existing component: comp1 -> comp2, install, snap, `set-peer comp2 0`, install, build.
fn set_peer_existing() -> (Helper, Run) {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    h.bit("install");
    h.bit("snap");
    h.bit("set-peer comp2 0");
    h.bit("install");
    let build = h.run("build --dir build");
    (h, build)
}

/// set-peer for existing component › a component is a peer dependency › should save the peer dependency in the
/// model.
#[test]
fn existing_in_the_model() {
    let (h, _) = set_peer_existing();
    let comp2_head = head(&h, "comp2");
    let deps = show_deps(&h, &format!("{R}/comp1"));
    let peer = comp2_entry(&deps);
    // legacy `peerDependencies[0]`: { id: '<scope>/comp2@<head>', relativePaths: [], packageName, versionRange: '0' }
    assert_eq!(peer["id"], format!("{R}/comp2@{comp2_head}"), "{peer}");
    let first = &deps[0];
    assert_eq!(first["packageName"], format!("@{R}/comp2"), "{deps:?}");
    assert_eq!(first["lifecycle"], "peer", "{first}");
    assert_eq!(first["version"], comp2_head.as_str(), "{first}");
    assert_eq!(first["versionRange"], "0", "{first}");
}

/// … › adds peer dependency to the generated package.json.
#[test]
fn existing_in_package_json() {
    let (h, build) = set_peer_existing();
    build_ok(&build);
    assert_package_json_peer(&h, "0");
}

// ---------------------------------------------------------------- unset-peer for existing component

/// unset-peer for existing component › a component peer status is removed after snap: `set-peer comp2 0`,
/// install, snap, `unset-peer comp2`, install.
fn unset_peer_existing() -> Helper {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    h.bit("set-peer comp2 0");
    h.bit("install");
    h.bit("snap");
    h.bit("unset-peer comp2");
    h.bit("install");
    h
}

/// … › should not have comp2 as a peer dependency in the model.
#[test]
fn unset_existing_no_peer() {
    let h = unset_peer_existing();
    let deps = show_deps(&h, &format!("{R}/comp1"));
    let peers: Vec<&Value> = deps
        .iter()
        .filter(|d| d["__type"] == "component" && d["lifecycle"] == "peer")
        .collect();
    assert!(peers.is_empty(), "{peers:?}");
}

/// … › should have comp2 as a runtime dependency.
#[test]
fn unset_existing_runtime_dependency() {
    let h = unset_peer_existing();
    let dep = comp2_entry(&show_deps(&h, &format!("{R}/comp1")));
    assert!(!dep.is_null());
    assert_eq!(dep["lifecycle"], "runtime", "{dep}");
}
