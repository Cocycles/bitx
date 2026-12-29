//! `bit dependents <id>` (legacy scopes/dependencies/dependencies/dependents-cmd.ts and dependents.ts). Legacy has no
//! e2e spec for the command, so these cases assert the behaviour its source defines:
//! - a new component (no scope in .bitmap, i.e. never exported): legacy throws "<id> is a new component, there is no
//!   data about it in the scope"; bitx answers from the workspace graph (a local-first agent's new components);
//! - the dependents come from two graphs: the scope's (every tag's recorded dependencies) and the workspace's (a
//!   workspace component's current dependencies), each `{ id, depth, parent, dependencyType }`, by depth;
//! - nothing depends on it: "no dependents found for <id>." and the cat-component hint.
//!
//! Translation notes:
//! - `populateComponents(3)`: comp1 -> comp2 -> comp3 by package name (`Helper::populate_in`), tagged and exported to
//!   the harness's file:// remote.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn exported_chain() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    h
}

fn rows(v: &Value) -> Vec<(String, u64, String, String)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|d| (d["id"].as_str().unwrap().to_string(), d["depth"].as_u64().unwrap(), d["parent"].as_str().unwrap().to_string(), d["dependencyType"].as_str().unwrap_or_default().to_string()))
        .collect()
}

fn chain_rows() -> Vec<(String, u64, String, String)> {
    vec![
        (format!("{R}/comp2@0.0.1"), 1, format!("{R}/comp3@0.0.1"), "prod".into()),
        (format!("{R}/comp1@0.0.1"), 2, format!("{R}/comp2@0.0.1"), "prod".into()),
    ]
}

/// dependents of a new component (legacy throwForNewComponent refused it): the workspace components that use it,
/// from the workspace graph - nothing in the scope's.
#[test]
fn a_new_component_s_dependents_come_from_the_workspace() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    let v = h.json("dependents comp2");
    assert_eq!(v["id"], format!("{R}/comp2"), "{v}");
    assert_eq!(rows(&v["workspaceDependents"]), vec![(format!("{R}/comp1"), 1, format!("{R}/comp2"), "prod".to_string())], "{v}");
    assert_eq!(v["scopeDependents"], json!([]), "{v}");
    let out = h.bit("dependents comp2");
    assert!(out.contains("Dependents originated from workspace") && out.contains(&format!("{R}/comp1")), "{out}");
    // nothing uses comp1
    let out = h.bit("dependents comp1");
    assert!(out.contains(&format!("no dependents found for {R}/comp1: no workspace component uses it")), "{out}");
}

/// dependents of an exported component: the direct and the indirect dependents, from both graphs, by depth.
#[test]
fn direct_and_indirect_dependents_from_the_workspace_and_the_scope() {
    let h = exported_chain();
    let v = h.json("dependents comp3");
    assert_eq!(v["id"], format!("{R}/comp3@0.0.1"));
    assert_eq!(rows(&v["workspaceDependents"]), chain_rows());
    assert_eq!(rows(&v["scopeDependents"]), chain_rows());
}

/// the text report: both sections, the tables' titles, `<self>` for the component itself as the immediate dependency.
#[test]
fn the_report_has_a_section_per_origin() {
    let h = exported_chain();
    let out = h.bit("dependents comp3");
    assert!(out.contains("Dependents originated from workspace"), "{out}");
    assert!(out.contains("Dependents originated from scope"), "{out}");
    assert!(out.contains("Dependent ID") && out.contains("Immediate Dependency") && out.contains("Dependent type"), "{out}");
    assert!(out.contains("<self>"), "{out}");
    assert!(out.contains(&format!("{R}/comp1@0.0.1")), "{out}");
}

/// nothing depends on the head of the chain: the "no dependents found" message.
#[test]
fn no_dependents() {
    let h = exported_chain();
    let out = h.bit("dependents comp1");
    assert!(out.contains(&format!("no dependents found for {R}/comp1@0.0.1.")), "{out}");
    assert!(out.contains(&format!("bit cat-component {R}/comp1")), "{out}");
    let v = h.json("dependents comp1");
    assert_eq!(v["scopeDependents"], json!([]));
    assert_eq!(v["workspaceDependents"], json!([]));
}

/// a workspace component that stopped importing its dependency: the workspace graph follows its files, the scope
/// graph what was tagged.
#[test]
fn the_workspace_graph_has_the_current_dependencies() {
    let h = exported_chain();
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    let v = h.json("dependents comp3");
    assert_eq!(v["workspaceDependents"], json!([]), "{v}");
    assert_eq!(rows(&v["scopeDependents"]), chain_rows());
}

/// a component that isn't in the workspace (its objects only in the local scope): found in both graphs by the
/// highest version of its id. (Legacy's import of comp1 brings comp2 and comp3's objects along; bitx's import
/// fetches a dependency's objects when something reads them, so they're imported with --objects here.)
#[test]
fn a_component_only_in_the_scope() {
    let h = exported_chain();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit(&format!("import {R}/comp2 {R}/comp3 --objects"));
    let v = b.json(&format!("dependents {R}/comp3"));
    assert_eq!(v["id"], format!("{R}/comp3@0.0.1"));
    assert_eq!(rows(&v["scopeDependents"]), chain_rows());
    assert_eq!(rows(&v["workspaceDependents"]), chain_rows());
}
