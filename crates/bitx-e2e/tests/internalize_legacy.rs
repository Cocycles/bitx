//! `bit internalize` (e2e/harmony/internalize.e2e.ts): marking a component internal (its config, the `internal`
//! show fragment, status, `--list`, the `$internal` pattern), tagging it, exporting and importing it, `--revert`,
//! and `checkout reset` undoing it.
//!
//! Translation notes:
//! - `internalizeComponents(ids)` = `bit internalize <ids>`; `uninternalizeComponents` = `bit internalize <ids>
//!   --revert`; `internalizeListParsed()` = `bit internalize --list --json`.
//! - `showAspectConfig(id, internalize)`: the aspect's entry in `show --json`'s configuration fragment;
//!   `showComponentParsedHarmonyByTitle(id, 'internal')`: the `internal` fragment's json.
//! - `bit pattern '$internal'` (legacy prints the matching ids): `pattern '$internal' --json`.
//! - `populateComponents(n)`: comp1 -> … -> compN by package name, added, linked and compiled.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const INTERNALIZE: &str = "teambit.component/internalize";

fn populate(h: &Helper, n: usize) {
    h.populate_in(R, n);
    h.bit("compile");
}

fn fragment(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

/// `showAspectConfig(id, aspect)` (Null when the component doesn't have it).
fn aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    fragment(h, id, "configuration")
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == aspect)
        .cloned()
        .unwrap_or(Value::Null)
}

fn is_internal(h: &Helper, id: &str) -> Value {
    fragment(h, id, "internal")["isInternal"].clone()
}

fn internal_list(h: &Helper) -> Vec<String> {
    h.json("internalize --list")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().or(v["id"].as_str()).map(str::to_string))
        .collect()
}

/// internalize a tagged component: comp1..comp3 tagged, comp2 internalized.
fn internalized() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 3);
    h.bit("tag");
    h.bit("internalize comp2");
    h
}

/// bit internalize command › internalize a tagged component › bit show should show the component as internal.
#[test]
fn show_has_the_internal_config() {
    let h = internalized();
    assert_eq!(
        aspect_config(&h, "comp2", INTERNALIZE)["config"]["internal"],
        true
    );
}

/// … › the "internal" show-fragment should report isInternal true.
#[test]
fn the_internal_fragment_is_true() {
    let h = internalized();
    assert_eq!(is_internal(&h, "comp2"), true);
}

/// … › bit status should show the component as modified.
#[test]
fn internalizing_modifies_the_component() {
    let h = internalized();
    let modified = h.status()["modifiedComponents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(modified.len(), 1, "{modified:?}");
    assert!(
        modified[0].as_str().unwrap_or("").contains("comp2"),
        "{modified:?}"
    );
}

/// … › bit internalize --list should include only the internal component.
#[test]
fn list_has_only_the_internal_component() {
    let h = internalized();
    let list = internal_list(&h);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(list[0].contains("comp2"), "{list:?}");
}

/// … › the "$internal" pattern should match the internal component.
#[test]
fn the_internal_pattern_matches_it() {
    let h = internalized();
    let out = h.bit("pattern $internal --json");
    assert!(out.contains("comp2"), "{out}");
    assert!(!out.contains("comp1"), "{out}");
}

fn internalized_and_tagged() -> Helper {
    let h = internalized();
    h.bit("tag");
    h
}

/// … › tagging the component › the component should not be modified.
#[test]
fn after_tag_it_is_not_modified() {
    let h = internalized_and_tagged();
    assert_eq!(
        h.status()["modifiedComponents"].as_array().map(Vec::len),
        Some(0)
    );
}

/// … › tagging the component › .bitmap should not contain the config.
#[test]
fn after_tag_the_bitmap_has_no_config() {
    let h = internalized_and_tagged();
    assert!(
        h.bitmap()["comp2"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

/// … › tagging the component › bit show should still show the component as internal.
#[test]
fn after_tag_it_is_still_internal() {
    let h = internalized_and_tagged();
    assert_eq!(is_internal(&h, "comp2"), true);
}

/// … › tagging the component › exporting and importing into a new workspace › the imported (remote) component should
/// be marked as internal.
#[test]
fn the_imported_component_is_internal() {
    let h = internalized_and_tagged();
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(is_internal(&b, "comp2"), true);
}

fn uninternalized() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 2);
    h.bit("tag");
    h.bit("internalize comp1");
    h.bit("internalize comp1 --revert");
    h
}

/// … › uninternalize a component (--revert) › bit show should show the component as not internal.
#[test]
fn revert_makes_it_not_internal() {
    let h = uninternalized();
    assert_eq!(is_internal(&h, "comp1"), false);
}

/// … › uninternalize a component (--revert) › bit internalize --list should be empty.
#[test]
fn revert_empties_the_list() {
    let h = uninternalized();
    assert!(internal_list(&h).is_empty());
}

/// … › reverting the internalize by "bit checkout reset" › should remove the internalize config.
#[test]
fn checkout_reset_removes_the_internalize_config() {
    let h = Helper::with_remote(R);
    populate(&h, 1);
    h.bit("tag");
    h.bit("internalize comp1");
    assert_eq!(
        aspect_config(&h, "comp1", INTERNALIZE)["config"]["internal"],
        true,
        "intermediate"
    );
    h.bit("checkout reset comp1");
    assert!(aspect_config(&h, "comp1", INTERNALIZE).is_null());
}
