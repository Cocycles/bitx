//! Component files are missing (e2e/harmony/no-files.e2e.ts): a tracked component whose directory was deleted, whose
//! only file was deleted, or whose directory is git-ignored. `bit list` must not throw and `bit status --json` must
//! list it under `invalidComponents` with the error's class name (`ComponentNotFoundInPath` / `IgnoredDirectory`).
//!
//! Translation notes:
//! - `listLocalScope()` (`bit list --local-scope`, which bitx doesn't have): `bit list` succeeding (the point of
//!   the case is that listing doesn't throw).
//! - `helper.command.status()` (cache warm-up) is run as `bit status`.
//! - `invalidComponents[0].error.name`: kept as written (legacy serializes the error object, its `name` being the
//!   error class).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote";

fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("status");
    h
}

fn assert_invalid(h: &Helper, error_name: &str) {
    let status = h.status();
    let invalid = status["invalidComponents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(invalid.len(), 1, "{status}");
    assert_eq!(invalid[0]["error"]["name"], error_name, "{status}");
}

#[test]
fn dir_deleted_list_does_not_throw() {
    let h = setup();
    h.remove("comp1");
    h.bit("list");
}

#[test]
fn dir_deleted_status_shows_the_issue_without_throwing() {
    let h = setup();
    h.remove("comp1");
    assert_invalid(&h, "ComponentNotFoundInPath");
    // again, so the cache doesn't change the error
    assert_invalid(&h, "ComponentNotFoundInPath");
}

#[test]
fn files_deleted_list_does_not_throw() {
    let h = setup();
    h.remove("comp1/index.js");
    h.bit("list");
}

#[test]
fn files_deleted_status_shows_the_issue_without_throwing() {
    let h = setup();
    h.remove("comp1/index.js");
    assert_invalid(&h, "ComponentNotFoundInPath");
}

#[test]
fn gitignored_dir_list_does_not_throw() {
    let h = setup();
    h.write(".gitignore", "comp1");
    h.bit("list");
}

#[test]
fn gitignored_dir_status_shows_the_issue_without_throwing() {
    let h = setup();
    h.write(".gitignore", "comp1");
    assert_invalid(&h, "IgnoredDirectory");
    assert_invalid(&h, "IgnoredDirectory");
}
