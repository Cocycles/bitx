//! Dynamic namespaces (e2e/functionalities/dynamic-namespaces.e2e.ts): a multi-level namespace
//! (`this/is/a/very/large/name/for/a/component`) and importing an id a local component already has.
//!
//! Already covered by `status_deps.rs::a_multi_level_namespace` ("bit status should show the component as staged",
//! "bit list should list the component", "bit show should show the component with the correct name", "after import ›
//! should create the directories according to the multiple namespaces", and the name half of "should save the
//! component correctly on the model") and `status_deps.rs::importing_an_id_a_local_component_has_is_refused` (both
//! "should throw an error and not allow the import" cases). This file ports the rest of "should save the component
//! correctly on the model": no legacy `box` field on the model.
//!
//! Translation notes: `catComponent(id)` is `cat-component <id>` (JSON output).

use crate::common;

use common::*;

const VERY_LONG_NAME: &str = "this/is/a/very/large/name/for/a/component";

/// multi-level namespace › should save the component correctly on the model
#[test]
fn the_model_has_the_full_name_and_no_box() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit(&format!("add bar -i {VERY_LONG_NAME}"));
    h.bit("tag");
    let out = h.bit(&format!("cat-component {VERY_LONG_NAME}"));
    let cat: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    assert_eq!(cat["name"], VERY_LONG_NAME, "{cat}");
    assert!(cat.get("box").is_none(), "{cat}");
}
