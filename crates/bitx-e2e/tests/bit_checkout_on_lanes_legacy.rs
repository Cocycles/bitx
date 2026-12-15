//! `bit checkout head` on a lane (e2e/harmony/lanes/bit-checkout-on-lanes.e2e.ts): when a component is merge-pending
//! (diverged from the remote lane) the checkout is refused as a whole: the merge-pending component keeps its version,
//! and the other components are neither moved in `.bitmap` nor written. Assertions are on state: `.bitmap`, files,
//! exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Already covered in lanes.rs: "checkout head on main when some components are not available on main › should make
//! them available on main even without running bit-import before"
//! (`checkout_head_on_main_makes_merged_lane_components_available`).
//!
//! Translation notes: `import()` (no ids) is `bit import`; `snapAllComponentsWithoutBuild('--unmodified')` is
//! `snap -u`; `checkout head` passes `-x`; the expected throw of `checkout head` is checked as a failing exit code (its wording as legacy's
//! "merge-pending").

#![allow(dead_code, unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so the next step doesn't race it.
fn settle() {
    settle_all();
}

/// `bit <line>` (a switch, merge or import), then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", src.display());
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &Path) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// `catLane(lane)`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap()
}

/// `getHeadOfLane(lane, name)`: the local lane object's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

/// `getHead(id)`: the component's head in the local scope.
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `populateComponents(count, _, suffix)`: comp1 requires comp2 … requires compN (by package name, as legacy's
/// fixture after link-and-rewire), each returning `comp<i><suffix>`; components already tracked are only rewritten.
/// Returns the app output (`comp1<suffix> and comp2<suffix> …`).
fn populate(h: &Helper, count: usize, suffix: &str) -> String {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
    (1..=count)
        .map(|i| format!("comp{i}{suffix}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

struct MergePending {
    h: Helper,
    comp1_head: String,
    comp2_remote_head: String,
}

/// checkout head when some components are merge-pending: comp1 diverged (local snap vs. the remote's), comp2 only
/// behind; `checkout head` must refuse (legacy checkout.main.runtime.ts: `throwForFailures` on "component is merge-pending and cannot be checked out").
fn checkout_head_with_merge_pending() -> MergePending {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let original = snapshot(&h, "original");
    fs::OpenOptions::new()
        .append(true)
        .open(h.path("comp2/index.js"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"\n// remote-head-change"))
        .unwrap();
    h.bit("snap -u");
    let comp2_remote_head = head_of_lane(&h, "dev", "comp2");
    h.bit("export");

    restore(&h, &original);
    h.bit("snap comp1 -u");
    let comp1_head = head_of_lane(&h, "dev", "comp1");
    h.bit("import");
    settle();
    let out = h.fails("checkout head -x");
    assert!(out.contains("merge-pending"), "{out}");
    MergePending {
        h,
        comp1_head,
        comp2_remote_head,
    }
}

/// bit checkout command when on a lane › checkout head when some components are merge-pending › should leave the
/// merge-pending component with the current version
#[test]
fn merge_pending_component_keeps_its_version() {
    let m = checkout_head_with_merge_pending();
    assert_eq!(
        m.h.bitmap()["comp1"]["version"],
        m.comp1_head.as_str(),
        "{}",
        m.h.bitmap()
    );
}

/// bit checkout command when on a lane › checkout head when some components are merge-pending › should not update the
/// non-merge-pending component to the latest
#[test]
fn non_merge_pending_component_is_not_updated() {
    let m = checkout_head_with_merge_pending();
    assert_ne!(
        m.h.bitmap()["comp2"]["version"],
        m.comp2_remote_head.as_str(),
        "{}",
        m.h.bitmap()
    );
}

/// bit checkout command when on a lane › checkout head when some components are merge-pending › should not write the
/// files of the non-merge-pending component
#[test]
fn non_merge_pending_component_files_are_not_written() {
    let m = checkout_head_with_merge_pending();
    assert!(
        !m.h.read("comp2/index.js").contains("remote-head-change"),
        "{}",
        m.h.read("comp2/index.js")
    );
}
