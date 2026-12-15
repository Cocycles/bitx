//! A lane with two components of the same name in different scopes
//! (e2e/harmony/lanes/multiple-comps-same-name-on-lane.e2e.ts): lane-a has remote-scope/comp1 and comp2; another
//! workspace imports only comp2 of the lane, imports scope-b/comp1 from main and snaps it onto the lane; the remote
//! lane keeps all three. Importing the lane into a new workspace works (status has no invalid components), also when
//! excluding scope-b/comp1 by pattern.
//! Assertions are on state: the remote's lane object (`cat-lane`), `status --json`, exit codes.
//!
//! Translation notes: `getNewBareScope()` is a second bare scope of the case, `scope-b`; `addRemoteScope(a, b)`
//! between the two bare scopes is `connect_bare`. `catLane('lane-a', remotePath)` is
//! `bit cat-lane lane-a --scope <remote scope dir>` (bitx's cat-lane doesn't run inside a bare scope). The last
//! describe's workspace has only the remote-scope remote (scope-b is disconnected from it).

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::fs;

const SCOPE_B: &str = "scope-b";

fn fixture() -> Helper {
    let h = Helper::with_remote(R);
    let b_dir = h.remote(SCOPE_B);
    let r_dir = h.root.join(R);
    connect_bare(&b_dir, R, &r_dir);
    connect_bare(&r_dir, SCOPE_B, &b_dir);
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap -m s1");
    h.bit("export");

    let w2 = h.another_workspace("ws2", SCOPE_B);
    set_default_scope(&w2, SCOPE_B);
    populate_with(&w2, SCOPE_B, 1, "", true);
    w2.bit("snap -m s1");
    w2.bit("export");

    let w3 = h.another_workspace("ws3", R);
    sw(
        &w3,
        &format!("lane import {R}/lane-a --pattern {R}/comp2 -x"),
    );
    w3.bit(&format!("import {SCOPE_B}/comp1 -x"));
    w3.bit("snap --unmodified -m s2");
    w3.bit("export");
    h
}

/// should not replace the component in the remote-lane, but keep both of them
#[test]
fn the_remote_lane_keeps_both_components_of_the_same_name() {
    let h = fixture();
    let text = h.bit(&format!(
        "cat-lane lane-a --scope {}",
        h.root.join(R).display()
    ));
    let lane: Value = serde_json::from_str(&text[text.find('{').unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("{e}: {text}"));
    assert_eq!(len(&lane["components"]), 3, "{lane}");
}

/// importing the lane into a new workspace without excluding any component › should not fail due to duplication of
/// the same name in the same workspace
#[test]
fn importing_the_lane_with_both_same_name_components() {
    let h = fixture();
    let w = h.another_workspace("ws4", R);
    sw(&w, &format!("lane import {R}/lane-a"));
}

/// importing the lane into a new workspace without excluding any component › bit status should not show the
/// components as invalid
#[test]
fn importing_the_lane_with_both_same_name_components_status_has_no_invalid() {
    let h = fixture();
    let w = h.another_workspace("ws4", R);
    sw(&w, &format!("lane import {R}/lane-a"));
    let s = w.status();
    assert_eq!(len(&s["invalidComponents"]), 0, "{s}");
}

/// importing the lane into a new workspace by excluding one of the duplicate names › should import successfully
#[test]
fn importing_the_lane_excluding_one_of_the_duplicates() {
    let h = fixture();
    let w = h.another_workspace("ws5", R);
    let p = w.ws.join(".bit/scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"].as_object_mut().unwrap().remove(SCOPE_B);
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    sw(
        &w,
        &format!("lane import {R}/lane-a --pattern \"!{SCOPE_B}/comp1\" -x"),
    );
}
