//! Binary files on checkout (e2e/harmony/binary-files.e2e.ts): a component with a PNG, tagged twice; a workspace
//! still at the first tag checks out head with the PNG locally changed (a binary conflict) or untouched.
//!
//! Named `binary_files_checkout_legacy.rs` because binary_files_legacy.rs ports the other suite with that name
//! (e2e/functionalities/binary-files.e2e.ts).
//!
//! Translation notes:
//! - `copyFixtureFile('png/png-fixtureN.png')`: three distinct small PNG byte strings (with NUL bytes, so they read as
//!   binary, as `git merge-file` decides in legacy's merge-files.ts).
//! - `cloneWorkspace` / `getClonedWorkspace`: a copy of the workspace directory, put back in place.
//! - "binary conflict" in the checkout output (`FileStatusWithoutChalk.binaryConflict`): the state legacy leaves
//!   behind for a binary conflict (apply-version.ts: "leave the file as is"): the checkout succeeds, the component
//!   moves to head and the local PNG is left as is (no conflict markers written into a binary file).
//! - "updated" without "binary conflict": the checkout succeeds and the PNG has head's bytes.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

fn png(n: u8) -> Vec<u8> {
    let mut v = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0];
    v.extend_from_slice(&[n, n.wrapping_mul(7), 0, 0xff, 0x00, n, 0x0a, 0x00]);
    v
}

fn settle() {
    settle_all();
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    assert!(Command::new(posix_tool("cp")).arg("-a").arg(src).arg(dst).status().unwrap().success());
}

/// The setup up to the two tags, then the workspace copy taken after the first tag (`afterFirstTag`) put back.
fn setup() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    fs::write(h.path("comp1/icon.png"), png(1)).unwrap();
    h.bit("tag");
    h.bit("export");
    settle();
    let after_first_tag = h.root.join("after-first-tag");
    copy_dir(&h.ws, &after_first_tag);
    fs::write(h.path("comp1/icon.png"), png(2)).unwrap();
    h.bit("tag");
    h.bit("export");
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(&after_first_tag, &h.ws);
    (h, after_first_tag)
}

/// when there is a conflict › should checkout with no errors and leave the file as is indicating there was a conflict
#[test]
fn checkout_with_a_binary_conflict_leaves_the_file_as_is() {
    let (h, _) = setup();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    h.bit("import");
    h.bit("checkout head --all --manual");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(3), "the local binary file is left as is");
    let modified = h.status()["modifiedComponents"].to_string();
    assert!(modified.contains("comp1"), "the conflict leaves comp1 modified: {modified}");
}

/// when there is no conflict › should checkout with no errors and show the binary file as updated
#[test]
fn checkout_without_a_conflict_updates_the_binary_file() {
    let (h, _) = setup();
    h.bit("import");
    h.bit("checkout head --all");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(2), "the binary file is updated to head's");
    let modified = h.status()["modifiedComponents"].to_string();
    assert!(!modified.contains("comp1"), "{modified}");
}

/// A binary conflict stops a checkout without a strategy, like a text one (legacy: "automatic merge has failed"):
/// nothing is written and the component stays where it was.
#[test]
fn checkout_with_a_binary_conflict_and_no_strategy_is_refused() {
    let (h, _) = setup();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    h.bit("import");
    let out = h.fails("checkout head --all");
    assert!(out.contains("automatic merge failed") && out.contains("icon.png"), "{out}");
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(3), "nothing was written");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1", "{}", h.bitmap());
}

/// … with theirs: head's binary file replaces the local one.
#[test]
fn checkout_with_a_binary_conflict_and_theirs_takes_heads_file() {
    let (h, _) = setup();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    h.bit("import");
    let out = h.bit("checkout head --all --auto-merge-resolve theirs");
    assert!(out.contains("binary conflict"), "{out}");
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(2));
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

/// … with manual: reported as a binary conflict, the local file left as is (no markers in a binary file).
#[test]
fn checkout_with_a_binary_conflict_and_manual_reports_it() {
    let (h, _) = setup();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    h.bit("import");
    let out = h.bit("checkout head --all --auto-merge-resolve manual");
    assert!(out.contains("binary conflict"), "{out}");
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(3));
    // a conflict left by manual, a binary one too, skips the dependency install (legacy's leftUnresolvedConflicts)
    assert!(out.contains("dependencies not installed"), "{out}");
}

/// Switching to a lane whose binary file conflicts with a local change: refused without a strategy, nothing written.
#[test]
fn switch_with_a_binary_conflict_and_no_strategy_is_refused() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    fs::write(h.path("comp1/icon.png"), png(1)).unwrap();
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    fs::write(h.path("comp1/icon.png"), png(2)).unwrap();
    h.bit("snap");
    h.bit("export");
    settle();
    h.bit("switch main -x");
    settle();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    let out = h.fails("switch dev -x");
    assert!(out.contains("icon.png"), "{out}");
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(3), "nothing was written");
}

/// A binary file changed on both sides of a lane merge (git merge-file refuses it: legacy's binaryConflict): a
/// conflict - never a line merge spliced into the bytes. Manual leaves the lane's file as is; theirs takes main's.
fn binary_changed_on_both_sides() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    fs::write(h.path("comp1/icon.png"), png(1)).unwrap();
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    fs::write(h.path("comp1/icon.png"), png(2)).unwrap();
    h.bit("snap");
    h.bit("export");
    settle();
    h.bit("switch main -x");
    settle();
    fs::write(h.path("comp1/icon.png"), png(3)).unwrap();
    h.bit("snap");
    h.bit("export");
    settle();
    h.bit("switch dev -x");
    settle();
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(2));
    h
}

#[test]
fn a_lane_merge_of_a_binary_changed_on_both_sides_is_a_conflict() {
    let h = binary_changed_on_both_sides();
    let r = h.run(&format!("lane merge {R}/main --manual -x"));
    assert!(r.out.contains("conflict"), "{}", r.out);
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(2), "the lane's binary file is left as is");
}

#[test]
fn a_lane_merge_of_a_binary_changed_on_both_sides_takes_theirs() {
    let h = binary_changed_on_both_sides();
    h.bit(&format!("lane merge {R}/main --auto-merge-resolve theirs -x"));
    assert_eq!(fs::read(h.path("comp1/icon.png")).unwrap(), png(3));
}
