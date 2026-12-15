//! A snap/tag in a workspace with outdated objects: legacy loads every workspace component for a snap or a tag,
//! and one whose .bitmap version the local scope lacks while its remote has it stops the command
//! (ComponentsPendingImport) - even when it isn't one of the components being snapped.

use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

/// comp1 and comp2 (independent) tagged and exported, comp2's Version object then dropped from the local scope,
/// and comp1 modified.
fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag");
    h.bit("export");
    let model = h.json("cat-component comp2");
    let hash = model["versions"]["0.0.1"]
        .as_str()
        .unwrap_or_else(|| panic!("{model}"))
        .to_string();
    fs::remove_file(h.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..]))).unwrap();
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h
}

#[test]
fn snap_of_another_component_fails_with_outdated_objects() {
    let h = setup();
    let out = h.fails("snap comp1");
    assert!(
        out.contains("outdated objects") && out.contains("comp2@0.0.1"),
        "{out}"
    );
}

#[test]
fn tag_of_another_component_fails_with_outdated_objects() {
    let h = setup();
    let out = h.fails("tag comp1");
    assert!(
        out.contains("outdated objects") && out.contains("comp2@0.0.1"),
        "{out}"
    );
}

#[test]
fn snap_succeeds_after_import() {
    let h = setup();
    h.bit("import");
    h.bit("snap comp1");
}
