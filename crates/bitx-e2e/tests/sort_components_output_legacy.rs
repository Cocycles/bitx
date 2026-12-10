//! Sorted components output (e2e/flows/sort-components-output.e2e.ts).
//!
//! Already covered by status_deps.rs (section "e2e/flows/sort-components-output.e2e.ts"): new, staged and deleted
//! components in status sorted, and bit list sorted after tagging. This file ports the rest: before tagging, the local
//! scope has no component.
//!
//! Translation notes: `bit list --local-scope` ("found 0 components") is checked on the local scope directly: none of
//! the components has a model object there (`cat-component` fails); bitx's list has no --local-scope.

use crate::common;

use common::*;

/// after adding components › bit list --local-scope should not show any component
#[test]
fn the_local_scope_has_no_component_before_tagging() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 3);
    for i in 1..=3 {
        h.fails(&format!("cat-component remote-scope/comp{i}"));
    }
    // (the check itself works: after a tag they're there)
    h.bit("tag");
    for i in 1..=3 {
        h.bit(&format!("cat-component remote-scope/comp{i}"));
    }
}
