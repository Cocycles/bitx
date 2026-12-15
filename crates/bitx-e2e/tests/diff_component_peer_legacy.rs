//! `bit diff` with a component-level peer dependency (e2e/harmony/diff-component-peer.e2e.ts): comp1 depends on
//! comp2, comp2 is set as an always-peer (`set-peer comp2 0`), both tagged. Neither `status` nor `diff` may report
//! comp1 as changed (legacy used to print a phantom "peer added" line from the legacy peer arrays).
//!
//! Translation notes:
//! - `statusComponentIsModified('<remote>/comp1')`: `modifiedComponents` of `status --json`.
//! - `diff('comp1')` must not include "peerDependencies": checked on the console output (as legacy does) and on
//!   `diff --json` (`hasDiff: false`).
//! - Note: with the frozen bitx these pass, but only because bitx doesn't record comp2 as a peer of comp1 at all
//!   (the dependency stays `lifecycle: runtime`; see peer_dependency_component_legacy.rs). Legacy's test asserts no
//!   precondition, so none is added here.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn tagged_with_peer() -> Helper {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 2);
    h.bit("set-peer comp2 0");
    h.bit("install");
    h.bit("tag");
    h
}

/// bit diff with a component-level peer dependency › bit status should not show the component as modified.
#[test]
fn status_not_modified() {
    let h = tagged_with_peer();
    let s = h.status();
    assert!(
        !s["modifiedComponents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == &json!(format!("{R}/comp1"))),
        "{s}"
    );
}

/// … › bit diff should not show a phantom peer-dependency change.
#[test]
fn diff_has_no_phantom_peer_change() {
    let h = tagged_with_peer();
    let out = h.bit("diff comp1");
    assert!(!out.contains("peerDependencies"), "{out}");
    let json = h.json("diff comp1");
    let entry = json
        .as_array()
        .and_then(|a| a.iter().find(|e| e["id"] == format!("{R}/comp1")))
        .cloned()
        .unwrap_or(json.clone());
    assert_eq!(entry["hasDiff"], false, "{json}");
}
