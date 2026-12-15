//! `bit artifacts` (e2e/harmony/artifacts.e2e.ts): on a staged component that was never exported (by name and by
//! full id) and on a snap. Assertions: the command's exit code (legacy's "should not throw").
//!
//! Translation notes:
//! - `reInitWorkspace()`: a workspace whose default scope is the remote's name (`remote-scope`), no remote needed.
//! - `getHead('comp1')`: the `head` of `cat-component comp1`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn ws() -> Helper {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 1);
    h
}

/// staged component that was never exported › should not throw an error about missing scope
#[test]
fn artifacts_of_a_never_exported_staged_component() {
    let h = ws();
    h.bit("tag");
    h.bit("artifacts comp1");
}

/// staged component that was never exported › should be able to work when using the full component-id
#[test]
fn artifacts_by_full_id_of_a_never_exported_staged_component() {
    let h = ws();
    h.bit("tag");
    h.bit(&format!("artifacts {R}/comp1"));
}

/// running the command on a snap › should not throw an error about non exist component
#[test]
fn artifacts_of_a_snap() {
    let h = ws();
    h.bit("snap");
    let head = h.json("cat-component comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit(&format!("artifacts comp1@{head}"));
}
