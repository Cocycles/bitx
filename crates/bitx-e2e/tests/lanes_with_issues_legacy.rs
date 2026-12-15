//! Lanes with various issues (e2e/harmony/lanes/lanes-with-issues.e2e.ts): the object of main's head of comp2 is
//! missing from both the local scope and the remote; `bit lane diff` reports the failed component instead of throwing,
//! and `bit lane diff main` doesn't throw.
//! Assertions: exit codes, and (as legacy has nothing else to read) `lane diff`'s report of the failed component:
//! legacy prints "Diff failed on the following component(s)" … "was not found on the filesystem", bitx "diff failed
//! on:" + the component and the remote's answer; asserted as a failed-diff section naming comp2.
//!
//! Translation notes: `getHashPathOfObject(hash)` + `deleteObject`/`deleteRemoteObject` remove
//! `objects/<hash[..2]>/<hash[2..]>` from `.bit` and from the remote scope directory (bitx's loose-object layout is
//! legacy's).

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// issue - object of head of main is missing from the filesystem and remote
fn missing_main_head() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    let comp2_head = head(&h, "comp2");
    h.bit("export");
    h.bit("lane create dev");
    populate(&h, 3, "v3");
    h.bit("snap -m s1");
    h.bit("export");
    let rel = format!("{}/{}", &comp2_head[..2], &comp2_head[2..]);
    let local = h.path(&format!(".bit/objects/{rel}"));
    let remote = h.root.join(R).join("objects").join(&rel);
    assert!(local.is_file(), "{} should exist", local.display());
    assert!(remote.is_file(), "{} should exist", remote.display());
    std::fs::remove_file(local).unwrap();
    std::fs::remove_file(remote).unwrap();
    h
}

/// … › bit diff diff should not throw (it reports the component whose diff failed)
#[test]
fn lane_diff_reports_the_failed_component() {
    let h = missing_main_head();
    let out = h.bit("lane diff");
    let tail = &out[out
        .to_lowercase()
        .find("diff failed on")
        .unwrap_or_else(|| panic!("no failed-diff section: {out}"))..];
    assert!(
        tail.contains(&format!("{R}/comp2")),
        "comp2's diff is the one that failed: {out}"
    );
}

/// … › bit diff main should not throw
#[test]
fn lane_diff_main_does_not_throw() {
    let h = missing_main_head();
    h.bit("lane diff main");
}
