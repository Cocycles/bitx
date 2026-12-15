//! A lane diverged from its remote lane (e2e/harmony/lanes/diverged-from-remote-lane.e2e.ts): a local snap and a
//! remote snap on the same lane, brought in by `bit import` (no ids), in both orders, make the component
//! merge-pending; the local snap's parent stays the previous local snap; reset works; and a lane that locally merged
//! the lane it was forked from (whose snap the remote has on that other lane) is still diverged from its remote.
//! Assertions are on state: `status --json`, `cat-component`, exit codes.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! lanes.rs (`local_lane_diverged_from_the_remote_snap_then_fetch`, `…_fetch_then_snap`) covers the first two
//! scenarios with `lane fetch` in place of legacy's `bit import`; this file ports them as legacy runs them.
//!
//! Translation notes: `populateComponents(1, false)` is comp1 alone; `snapAllComponentsWithoutBuild('--unmodified')`
//! is `snap -u`; `resetAll()` is `reset --all`; `fetchAllLanes()` is `bit fetch --lanes`;
//! `general.getRemoteHead('comp1', 'dev')` is the lane head recorded right after the remote snap was exported;
//! `catComponent('comp1@latest')` reads the lane head's Version.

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

struct Remote {
    h: Helper,
    before_diverge: PathBuf,
    remote_snap: String,
}

/// dev (comp1) snapped and exported (`beforeDiverge`), then another snap exported.
fn remote_ahead() -> Remote {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap");
    h.bit("export");
    let before_diverge = snapshot(&h, "before-diverge");
    h.bit("snap -u");
    h.bit("export");
    let remote_snap = head_of_lane(&h, "dev", "comp1");
    Remote {
        h,
        before_diverge,
        remote_snap,
    }
}

/// snap first then import
fn snap_then_import() -> Helper {
    let r = remote_ahead();
    restore(&r.h, &r.before_diverge);
    r.h.bit("snap -u");
    sw(&r.h, "import");
    r.h
}

/// local is diverged from the remote › snap first then import › bit status should show it as merge-pending
#[test]
fn snap_then_import_is_merge_pending() {
    let h = snap_then_import();
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
}

/// local is diverged from the remote › snap first then import › bit reset should not throw
#[test]
fn snap_then_import_reset_works() {
    let h = snap_then_import();
    h.bit("reset --all");
}

/// import first then snap
fn import_then_snap() -> (Remote, String) {
    let r = remote_ahead();
    restore(&r.h, &r.before_diverge);
    let current_snap = head_of_lane(&r.h, "dev", "comp1");
    sw(&r.h, "import");
    r.h.bit("snap -u");
    (r, current_snap)
}

/// local is diverged from the remote › import first then snap › parent of the snap should be the previous local snap,
/// not the remote snap
#[test]
fn import_then_snap_parent_is_the_local_snap() {
    let (r, current_snap) = import_then_snap();
    let head = head_of_lane(&r.h, "dev", "comp1");
    let c = cat(&r.h, &format!("{R}/comp1@{head}"));
    assert_eq!(c["parents"][0], current_snap.as_str(), "{c}");
    assert_ne!(c["parents"][0], r.remote_snap.as_str(), "{c}");
}

/// local is diverged from the remote › import first then snap › bit status should show it as merge-pending
#[test]
fn import_then_snap_is_merge_pending() {
    let (r, _) = import_then_snap();
    let s = r.h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
}

/// local is diverged from the remote and another lane has a more recent snap › bit status should show it as
/// merge-pending (locally lane-b has snapA + snapB + snapX1 + snapX2; remotely snapA + snapB + snapY; lane-a on the
/// remote has snapA + snapX1)
#[test]
fn diverged_while_another_lane_has_the_local_snap_is_merge_pending() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap"); // snapA
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("snap -u"); // snapB
    h.bit("export");
    let lane_a_first_snap = snapshot(&h, "lane-a-first-snap");
    h.bit("snap -u"); // snapY
    h.bit("export");
    sw(&h, "switch lane-a -x");
    h.bit("snap -u"); // snapX1
    h.bit("export");

    restore(&h, &lane_a_first_snap);
    sw(&h, &format!("lane merge {R}/lane-a -x")); // snapX1 + the merge snap snapX2
    sw(&h, "import");
    sw(&h, "fetch --lanes");
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
}
