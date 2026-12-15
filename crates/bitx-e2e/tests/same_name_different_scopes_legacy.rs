//! Two components with the same name in different scopes (e2e/flows/same-name-different-scopes.e2e.ts).
//!
//! Already covered by status_deps.rs (section "e2e/flows/same-name-different-scopes.e2e.ts"): importing and using both
//! in the same workspace (bitmap keys, status, both imported is clean) and creating two new components with the same
//! name (list both, tag both, export). This file ports the rest: importing objects from another scope.
//!
//! Translation notes: `bit scope set <other> bar/foo` is a first workspace whose default scope is the other scope.

use crate::common;

use common::*;

/// importing objects from another scope › bit status should show the component as new
#[test]
fn importing_objects_of_a_same_name_component_keeps_the_local_one_new() {
    let a = Helper::with_remote("other-scope");
    a.bar_foo();
    a.bit("tag");
    a.bit("tag --unmodified --ver 0.0.2");
    a.bit("export bar/foo");

    a.remote("remote-scope");
    let b = a.another_workspace("ws2", "remote-scope");
    b.bar_foo();
    b.bit("import other-scope/bar/foo --objects");
    let status = b.status();
    assert_eq!(
        status["newComponents"].as_array().map_or(0, Vec::len),
        1,
        "{status}"
    );
}
