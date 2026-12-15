//! `bit refactor` and the `--refactor` flag of rename/fork (e2e/harmony/refactor.e2e.ts): a dependent's source
//! code follows a renamed or forked dependency's new package name.
//!
//! Translation notes: `setWorkspaceWithRemoteScope` + `populateComponents(2)` = [`Helper::with_remote`] +
//! `populate_in(R, 2)` (comp1 requires `@remote-scope/comp2`). The thrown error of `refactor dependency-name` for
//! an unknown id is checked as a failing exit with the id in the output (the legacy message names it). The remote
//! fork without `--target-id` is checked as a failing exit (legacy throws "you can't use the --refactor flag").

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn ws() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h
}

fn exported_ws() -> Helper {
    let h = ws();
    h.bit("tag");
    h.bit("export");
    h
}

/// 'refactoring with refactor command' > 'should throw when specifying the non-exist component-id'
#[test]
fn refactor_command_throws_for_a_non_exist_component_id() {
    let h = ws();
    h.bit("rename comp2 new-comp2");
    let out = h.fails("refactor dependency-name comp2 new-comp2");
    assert!(
        out.contains("neither a valid scoped-package-name nor an existing component-id"),
        "{out}"
    );
    assert!(!h.read("comp1/index.js").contains("new-comp2"));
}

/// 'refactoring with refactor command' > 'should change the dependency in the source code to the new package-name'
#[test]
fn refactor_command_changes_the_dependency_in_the_source_code() {
    let h = ws();
    h.bit("rename comp2 new-comp2");
    h.bit(&format!("refactor dependency-name @{R}/comp2 new-comp2"));
    assert!(h.read("comp1/index.js").contains("new-comp2"));
}

/// 'rename a new component with --refactor flag' > 'should change the dependency in the source code to the new package-name'
#[test]
fn rename_new_component_with_refactor_changes_the_dependency() {
    let h = ws();
    h.bit("rename comp2 new-comp2 --refactor");
    assert!(h.read("comp1/index.js").contains("new-comp2"));
}

/// 'rename an exported component with --refactor flag' > 'should change the dependency in the source code to the new package-name'
#[test]
fn rename_exported_component_with_refactor_changes_the_dependency() {
    let h = exported_ws();
    h.bit("rename comp2 new-comp2 --refactor");
    assert!(h.read("comp1/index.js").contains("new-comp2"));
}

/// 'fork command with --refactor flag' > 'fork a local component' > 'should change the dependency in the source code to the new package-name'
#[test]
fn fork_local_component_with_refactor_changes_the_dependency() {
    let h = exported_ws();
    h.bit("fork comp2 forked-comp2 --refactor");
    assert!(h.read("comp1/index.js").contains("forked-comp2"));
}

/// 'fork command with --refactor flag' > 'fork a remote component with no --target-id flag' > 'should throw'
#[test]
fn fork_remote_component_with_refactor_and_no_target_throws() {
    let h = exported_ws();
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp2"));
    let out = h2.fails(&format!("fork {R}/comp1 --refactor"));
    assert!(out.contains("--refactor"), "{out}");
}
