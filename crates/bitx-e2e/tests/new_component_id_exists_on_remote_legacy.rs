//! Creating a new component whose id already exists on the remote (e2e/harmony/new-component-id-exists-on-remote.e2e.ts):
//! `bit add` in a fresh workspace of a component with the id of an unrelated, exported component warns (suggesting
//! `bit import` / `bit rename`) but still tracks it; no warning for an already-exported component or a brand new id.
//!
//! Translation notes: the warning is the behavior under test, so its text is asserted as legacy does (`bit import`
//! / `bit rename` matched as `bit(x) import` / `bit(x) rename`, the binary's name).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote";
const WARNING: &str = "already exist on the remote scope";

/// Exported `remote/comp1`, then a fresh workspace on the same remote adding an unrelated `comp1`: (that
/// workspace, the add's output).
fn collision() -> (Helper, Helper, String) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let fresh = h.another_workspace("ws2", R);
    fresh.write("comp1/index.js", "module.exports = () => 'unrelated';");
    let out = fresh.bit("add comp1");
    (h, fresh, out)
}

fn mentions(out: &str, cmd: &str) -> bool {
    out.contains(&format!("bit {cmd}")) || out.contains(&format!("bitx {cmd}"))
}

#[test]
fn collision_warns_that_the_component_exists_on_the_remote() {
    let (_h, _fresh, out) = collision();
    assert!(out.contains(WARNING), "{out}");
}

#[test]
fn collision_suggests_bit_import() {
    let (_h, _fresh, out) = collision();
    assert!(out.contains(WARNING) && mentions(&out, "import"), "{out}");
}

#[test]
fn collision_suggests_bit_rename() {
    let (_h, _fresh, out) = collision();
    assert!(out.contains(WARNING) && mentions(&out, "rename"), "{out}");
}

#[test]
fn collision_still_tracks_the_component() {
    let (_h, fresh, _out) = collision();
    let bitmap = fresh.bitmap();
    let comps: Vec<_> = bitmap
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('$'))
        .collect();
    assert_eq!(comps.len(), 1, "{bitmap}");
}

/// Exported `remote/comp1`, re-added after a change, then a brand new `comp-new` added: (re-add output, new output).
fn no_collision() -> (Helper, String, String) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    let re_add = h.bit("add comp1");
    h.write("comp-new/index.js", "module.exports = () => 'new';");
    let new_comp = h.bit("add comp-new");
    (h, re_add, new_comp)
}

#[test]
fn no_warning_for_an_already_exported_component() {
    let (_h, re_add, _) = no_collision();
    assert!(!re_add.contains(WARNING), "{re_add}");
}

#[test]
fn no_warning_for_a_brand_new_id() {
    let (_h, _, new_comp) = no_collision();
    assert!(!new_comp.contains(WARNING), "{new_comp}");
}
