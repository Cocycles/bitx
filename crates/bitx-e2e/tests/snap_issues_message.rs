//! Snap and tag stop on components with blocking issues, as legacy's ComponentsHaveIssues (builder
//! throwForComponentIssues): "issues found with the following components", each component with its issues under it.
//! Legacy prints every item of every issue (a workspace without node_modules gets hundreds of package names per
//! component); bitx prints each issue's description with a count and the first few items, then the fix from legacy's
//! issue solutions (@teambit/component-issues), once, and points to `status` for the full list.

use crate::common;

use common::*;

/// comp1 importing five packages that aren't installed (no node_modules), and comp2 a file that doesn't exist.
fn with_issues() -> Helper {
    let h = Helper::new();
    h.write(
        "comp1/index.js",
        "require('pkg-a'); require('pkg-b'); require('pkg-c'); require('pkg-d'); require('pkg-e');",
    );
    h.bit("add comp1");
    h
}

#[test]
fn snap_groups_the_issues_per_component_with_counts() {
    let h = with_issues();
    let out = h.fails("snap");
    assert!(
        out.contains("error: issues found with the following components\n\nmy-scope/comp1\n"),
        "{out}"
    );
    assert!(out.contains("       missing packages or links from node_modules to the source (5 packages):\n          pkg-a, pkg-b, pkg-c and 2 more\n"), "{out}");
    assert!(!out.contains("pkg-e"), "only the first few names: {out}");
    assert!(
        out.contains("to fix: run \"bitx install --add-missing-deps\" to fix both issues\n"),
        "{out}"
    );
    assert!(out.contains("to see every issue in full, run \"bitx status\" (to go on despite them: --ignore-issues \"MissingPackagesDependenciesOnFs\")"), "{out}");
    // one line per issue, not one line per component with every item on it
    assert!(out.lines().all(|l| l.len() < 200), "{out}");
}

#[test]
fn tag_prints_the_same_message() {
    let h = with_issues();
    let out = h.fails("tag");
    assert!(
        out.contains("error: issues found with the following components"),
        "{out}"
    );
    assert!(out.contains("(5 packages)"), "{out}");
}

/// An issue `bitx install` doesn't fix: its own solution (legacy's), each component under its own heading.
#[test]
fn other_issues_get_their_own_solution() {
    let h = with_issues();
    h.write("comp2/index.js", "require('./not-there');");
    h.bit("add comp2");
    let out = h.fails("snap");
    assert!(
        out.contains("\nmy-scope/comp2\n       non-existing dependency files:\n"),
        "{out}"
    );
    assert!(
        out.contains("to fix: make sure all files exists on your workspace\n"),
        "{out}"
    );
    assert!(
        out.contains("to fix: run \"bitx install --add-missing-deps\" to fix both issues\n"),
        "{out}"
    );
}

/// `--ignore-issues` still lets the snap through.
#[test]
fn ignored_issues_dont_block() {
    let h = with_issues();
    h.bit("snap --ignore-issues MissingPackagesDependenciesOnFs");
}
