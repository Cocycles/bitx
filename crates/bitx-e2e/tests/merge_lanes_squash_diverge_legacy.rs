//! `lane merge --squash` on diverged histories (e2e/harmony/lanes/merge-lanes-squash-diverge.e2e.ts): lane-to-lane in
//! one scope and across scopes (lane-b forked into a second scope), lane into main in one scope and across scopes, a
//! re-merge after the other lane advanced, and a fast-forward (non-diverged) squash. The merge snap has one parent
//! (the current head), records the other side's head in `squashed.previousParents`, and the other lane's snaps are
//! neither in the history nor shipped to the current lane's scope.
//! Assertions are on state: `cat-component`, `cat-object` (local and against a remote scope directory), `log --json`,
//! `lane show --json`, exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: legacy's `getNewBareScope()` is a second bare scope of the case (`scope-b`), and the two bare
//! scopes are each other's remote (`addRemoteScope(a, b)`: `connect_bare`). `reInitWorkspace()` is a new
//! workspace of the case. `lane create lane-b --scope <scope-b> --fork-lane-new-scope` runs without
//! `--fork-lane-new-scope` (bitx lacks it on `lane create`; forking from main it changes nothing), pinned by
//! `lane_create_accepts_fork_lane_new_scope`. Lane merges pass `-x` (no dependency installation).

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const SCOPE_B: &str = "scope-b";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so a snapshot doesn't race it.
fn settle() {
    settle_all();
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

/// `bit switch …`, then `settle`.
fn sw(h: &Helper, lane: &str) {
    h.bit(&format!("switch {lane} -x"));
    settle();
}

/// `getHead(id)`: the component's head in the local scope (`cat-component`).
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the local lane's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let show = h.json(&format!("lane show {lane}"));
    show["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {show}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)` / `catComponent(id@version)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

fn parents(v: &Value) -> Vec<String> {
    v["parents"]
        .as_array()
        .unwrap_or_else(|| panic!("no parents: {v}"))
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

/// `snap.squashed.previousParents || snap.squashed.previousParentsRefs || []`, asserting `squashed` is there.
fn squashed_previous_parents(v: &Value) -> Vec<String> {
    let sq = v
        .get("squashed")
        .filter(|s| !s.is_null())
        .unwrap_or_else(|| panic!("no squashed property: {v}"));
    let list = sq
        .get("previousParents")
        .filter(|p| !p.is_null())
        .or_else(|| sq.get("previousParentsRefs").filter(|p| !p.is_null()));
    list.and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(String::from))
        .collect()
}

/// `logParsed(id).map(hash)`.
fn log_hashes(h: &Helper, id: &str) -> Vec<String> {
    h.json(&format!("log {id}"))
        .as_array()
        .unwrap_or_else(|| panic!("log {id}"))
        .iter()
        .map(|e| e["hash"].as_str().unwrap().to_string())
        .collect()
}

/// `catObject(hash, false, scopePath)`: whether the object is in the scope directory `dir`.
fn has_object_in(h: &Helper, hash: &str, dir: &Path) -> bool {
    h.run(&format!("cat-object {hash} --scope {}", dir.display()))
        .ok
}

/// Add `name` → `dir` to the remotes of the bare scope `scope_dir` (`addRemoteScope(dir, scopePath)`).
fn connect_bare(scope_dir: &Path, name: &str, dir: &Path) {
    let p = scope_dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `getNewBareScope()` as scope-b + `addRemoteScope` both ways between it and the remote.
fn with_scope_b(h: &Helper) {
    let b = h.remote(SCOPE_B);
    let a = h.root.join(R);
    connect_bare(&b, R, &a);
    connect_bare(&a, SCOPE_B, &b);
}

/// `populateComponents(1)` (comp1 alone).
fn comp1(h: &Helper) {
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
}

fn snap3(h: &Helper) {
    for _ in 0..3 {
        h.bit("snap --unmodified");
    }
}

/// `lane create <lane> --scope <scope> --fork-lane-new-scope` (setup of the multi-scope scenarios).
#[test]
fn lane_create_accepts_fork_lane_new_scope() {
    let h = Helper::with_remote(R);
    with_scope_b(&h);
    comp1(&h);
    h.bit("tag");
    h.bit("export");
    h.bit(&format!(
        "lane create lane-b --scope {SCOPE_B} --fork-lane-new-scope"
    ));
    assert_eq!(h.json("lane show lane-b")["id"]["scope"], SCOPE_B);
}

// ------------------------------------------------------------------------------------------------------------------
// single scope: two diverged lanes, --squash on merge

struct SingleScope {
    h: Helper,
    common_ancestor: String,
    head_on_lane_a: String,
    head_on_lane_b: String,
    merge_snap: String,
}

fn single_scope() -> SingleScope {
    let h = Helper::with_remote(R);
    comp1(&h);
    h.bit("tag");
    let common_ancestor = head(&h, "comp1");
    h.bit("export");
    h.bit("lane create lane-a");
    snap3(&h);
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");
    let lane_a_ws = snapshot(&h, "lane-a");
    sw(&h, "main");
    h.bit("lane create lane-b");
    snap3(&h);
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    h.bit("export");
    restore(&h, &lane_a_ws);
    h.bit("import -x");
    h.bit(&format!(
        "lane merge {R}/lane-b --squash --auto-merge-resolve theirs -x"
    ));
    let merge_snap = head_of_lane(&h, "lane-a", "comp1");
    SingleScope {
        h,
        common_ancestor,
        head_on_lane_a,
        head_on_lane_b,
        merge_snap,
    }
}

/// single scope: two diverged lanes, --squash on merge › merge snap should have a single parent pointing to lane-a
/// head; merge snap should record squash metadata with the dropped lane-b head; bit log should show a clean history
/// without lane-b intermediate snaps
#[test]
fn single_scope_squash_of_diverged_lanes() {
    let s = single_scope();
    let snap = cat(&s.h, &format!("comp1@{}", s.merge_snap));
    assert_eq!(parents(&snap), vec![s.head_on_lane_a.clone()]);
    assert!(
        squashed_previous_parents(&snap).contains(&s.head_on_lane_b),
        "{snap}"
    );
    let hashes = log_hashes(&s.h, "comp1");
    assert!(hashes.contains(&s.common_ancestor), "{hashes:?}");
    assert!(hashes.contains(&s.head_on_lane_a), "{hashes:?}");
    assert!(hashes.contains(&s.merge_snap), "{hashes:?}");
    assert!(!hashes.contains(&s.head_on_lane_b), "{hashes:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// multi scope: lane-a on scope-a, lane-b on scope-b, diverged, --squash

struct MultiScope {
    h: Helper,
    head_on_lane_a: String,
    head_on_lane_b: String,
    merge_snap: String,
    scope_a_after_export: PathBuf,
}

fn multi_scope() -> MultiScope {
    let h = Helper::with_remote(R);
    with_scope_b(&h);
    comp1(&h);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    snap3(&h);
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");
    let lane_a_ws = snapshot(&h, "lane-a");
    sw(&h, "main");
    h.bit(&format!("lane create lane-b --scope {SCOPE_B}"));
    snap3(&h);
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    h.bit("export --fork-lane-new-scope");
    restore(&h, &lane_a_ws);
    h.bit("import -x");
    h.bit(&format!(
        "lane merge {SCOPE_B}/lane-b --squash --auto-merge-resolve theirs -x"
    ));
    let merge_snap = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");
    let scope_a_after_export = snapshot(&h, "scope-a-after-export");
    MultiScope {
        h,
        head_on_lane_a,
        head_on_lane_b,
        merge_snap,
        scope_a_after_export,
    }
}

/// multi scope … › merge snap should have a single parent pointing to lane-a head; merge snap squash metadata should
/// record the dropped lane-b head
#[test]
fn multi_scope_squash_merge_snap() {
    let m = multi_scope();
    let snap = cat(&m.h, &format!("comp1@{}", m.merge_snap));
    assert_eq!(parents(&snap), vec![m.head_on_lane_a.clone()]);
    assert!(
        squashed_previous_parents(&snap).contains(&m.head_on_lane_b),
        "{snap}"
    );
}

/// multi scope … › scope-a should NOT contain lane-b intermediate snaps after export; scope-a should contain the merge
/// snap; scope-b should still contain lane-b intermediate snaps
#[test]
fn multi_scope_squash_objects_per_scope() {
    let m = multi_scope();
    let scope_a = m.h.root.join(R);
    let scope_b = m.h.root.join(SCOPE_B);
    assert!(
        !has_object_in(&m.h, &m.head_on_lane_b, &scope_a),
        "lane-b's head must not be shipped to scope-a"
    );
    assert!(
        has_object_in(&m.h, &m.merge_snap, &scope_a),
        "the merge snap is on scope-a"
    );
    assert!(
        has_object_in(&m.h, &m.head_on_lane_b, &scope_b),
        "lane-b's head stays on scope-b"
    );
}

/// multi scope … › fresh consumer imports lane-a from scope-a › bit log should show the merge snap and lane-a chain,
/// not lane-b intermediates; bit status should not throw
#[test]
fn multi_scope_squash_fresh_consumer_imports_lane_a() {
    let m = multi_scope();
    let w = m.h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/lane-a -x"));
    settle();
    let hashes = log_hashes(&w, "comp1");
    assert!(hashes.contains(&m.merge_snap), "{hashes:?}");
    assert!(hashes.contains(&m.head_on_lane_a), "{hashes:?}");
    assert!(!hashes.contains(&m.head_on_lane_b), "{hashes:?}");
    w.bit("status");
}

/// `multi_scope`, then lane-b advances by 2 snaps from another workspace and the lane-a workspace re-merges it.
/// (case, the head of lane-b after it advanced, the second merge snap)
fn re_merged() -> (MultiScope, String, String) {
    let m = multi_scope();
    let w = m.h.another_workspace("ws3", R);
    w.bit(&format!("lane import {SCOPE_B}/lane-b -x"));
    settle();
    w.bit("snap --unmodified");
    w.bit("snap --unmodified");
    let head_on_lane_b_after = head_of_lane(&w, &format!("{SCOPE_B}/lane-b"), "comp1");
    w.bit("export");
    restore(&m.h, &m.scope_a_after_export);
    m.h.bit("import -x");
    m.h.bit(&format!(
        "lane merge {SCOPE_B}/lane-b --squash --auto-merge-resolve theirs -x"
    ));
    let second = head_of_lane(&m.h, "lane-a", "comp1");
    (m, head_on_lane_b_after, second)
}

/// multi scope … › re-merge of lane-b after it advances with new snaps › second merge snap should have a single parent
/// pointing to the previous merge snap; second merge snap should record the new dropped lane-b head (B5), not B3; bit
/// log after re-merge should show two merge snaps in the chain, no lane-b intermediates
#[test]
fn multi_scope_re_merge_after_lane_b_advanced() {
    let (m, head_on_lane_b_after, second) = re_merged();
    let snap = cat(&m.h, &format!("comp1@{second}"));
    assert_eq!(parents(&snap), vec![m.merge_snap.clone()]);
    let prev = squashed_previous_parents(&snap);
    assert!(prev.contains(&head_on_lane_b_after), "{snap}");
    assert!(!prev.contains(&m.head_on_lane_b), "{snap}");
    let hashes = log_hashes(&m.h, "comp1");
    assert!(hashes.contains(&m.merge_snap), "{hashes:?}");
    assert!(hashes.contains(&second), "{hashes:?}");
    assert!(!hashes.contains(&m.head_on_lane_b), "{hashes:?}");
    assert!(!hashes.contains(&head_on_lane_b_after), "{hashes:?}");
}

/// multi scope … › re-merge of lane-b after it advances with new snaps › re-merge should export to scope-a without
/// errors
#[test]
fn multi_scope_re_merge_exports() {
    let (m, _, _) = re_merged();
    m.h.bit("export");
}

// ------------------------------------------------------------------------------------------------------------------
// lane into main, diverged, --squash

struct IntoMain {
    h: Helper,
    common_ancestor: String,
    head_on_main: String,
    head_on_lane: String,
    merge_snap: String,
}

fn lane_into_main() -> IntoMain {
    let h = Helper::with_remote(R);
    comp1(&h);
    h.bit("tag");
    let common_ancestor = head(&h, "comp1");
    h.bit("export");
    h.bit("lane create dev");
    snap3(&h);
    let head_on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "main");
    snap3(&h);
    let head_on_main = head(&h, "comp1");
    h.bit("export");
    h.bit(&format!(
        "lane merge {R}/dev --squash --auto-merge-resolve theirs -x"
    ));
    let merge_snap = head(&h, "comp1");
    IntoMain {
        h,
        common_ancestor,
        head_on_main,
        head_on_lane,
        merge_snap,
    }
}

/// lane into main, diverged, --squash › merge snap on main should have a single parent pointing to the previous main
/// head; merge snap should record squash metadata with the dropped lane head; bit log on main should show the main
/// chain + merge snap, not the lane intermediates
#[test]
fn lane_into_main_squash_of_diverged() {
    let s = lane_into_main();
    let snap = cat(&s.h, &format!("comp1@{}", s.merge_snap));
    assert_eq!(parents(&snap), vec![s.head_on_main.clone()]);
    assert!(
        squashed_previous_parents(&snap).contains(&s.head_on_lane),
        "{snap}"
    );
    let hashes = log_hashes(&s.h, "comp1");
    assert!(hashes.contains(&s.common_ancestor), "{hashes:?}");
    assert!(hashes.contains(&s.head_on_main), "{hashes:?}");
    assert!(hashes.contains(&s.merge_snap), "{hashes:?}");
    assert!(!hashes.contains(&s.head_on_lane), "{hashes:?}");
}

/// lane into main, diverged, --squash › exporting main after the merge should succeed
#[test]
fn lane_into_main_squash_exports() {
    let s = lane_into_main();
    s.h.bit("export");
}

// ------------------------------------------------------------------------------------------------------------------
// lane into main, cross-scope, diverged, --squash with fresh consumer

struct CrossScope {
    h: Helper,
    common_ancestor: String,
    head_on_main: String,
    intermediate1: String,
    intermediate2: String,
    head_on_lane: String,
    merge_snap: String,
}

fn cross_scope_into_main() -> CrossScope {
    let h = Helper::with_remote(R);
    with_scope_b(&h);
    comp1(&h);
    h.bit("tag");
    let common_ancestor = head(&h, "comp1");
    h.bit("export");
    h.bit(&format!("lane create dev --scope {SCOPE_B}"));
    h.bit("snap --unmodified");
    let intermediate1 = head_of_lane(&h, "dev", "comp1");
    h.bit("snap --unmodified");
    let intermediate2 = head_of_lane(&h, "dev", "comp1");
    h.bit("snap --unmodified");
    let head_on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export --fork-lane-new-scope");
    sw(&h, "main");
    snap3(&h);
    let head_on_main = head(&h, "comp1");
    h.bit("export");
    h.bit(&format!(
        "lane merge {SCOPE_B}/dev --squash --auto-merge-resolve theirs -x"
    ));
    let merge_snap = head(&h, "comp1");
    h.bit("export");
    CrossScope {
        h,
        common_ancestor,
        head_on_main,
        intermediate1,
        intermediate2,
        head_on_lane,
        merge_snap,
    }
}

/// lane into main, cross-scope, diverged, --squash with fresh consumer › merge snap on main should have a single
/// parent pointing to the previous main head; merge snap should record squash metadata pointing at the dropped lane
/// head (L3)
#[test]
fn cross_scope_lane_into_main_squash_merge_snap() {
    let c = cross_scope_into_main();
    let snap = cat(&c.h, &format!("comp1@{}", c.merge_snap));
    assert_eq!(parents(&snap), vec![c.head_on_main.clone()]);
    assert!(
        squashed_previous_parents(&snap).contains(&c.head_on_lane),
        "{snap}"
    );
}

/// lane into main, cross-scope … › fresh consumer imports comp1 from scope-a (no scope-b in remotes) › bit status
/// should not throw; bit log should show common ancestor + main chain + merge snap; bit log should NOT include the dev
/// lane intermediates (they live only on scope-b)
#[test]
fn cross_scope_lane_into_main_fresh_consumer() {
    let c = cross_scope_into_main();
    let w = c.h.another_workspace("ws2", R);
    // only scope-a is a remote of the fresh consumer
    let p = w.path(".bit/scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"].as_object_mut().unwrap().remove(SCOPE_B);
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    w.bit(&format!("import {R}/comp1 -x"));
    settle();
    w.bit("status");
    let id = format!("{R}/comp1");
    let hashes = log_hashes(&w, &id);
    assert!(hashes.contains(&c.common_ancestor), "{hashes:?}");
    assert!(hashes.contains(&c.head_on_main), "{hashes:?}");
    assert!(hashes.contains(&c.merge_snap), "{hashes:?}");
    assert!(!hashes.contains(&c.intermediate1), "{hashes:?}");
    assert!(!hashes.contains(&c.intermediate2), "{hashes:?}");
    assert!(!hashes.contains(&c.head_on_lane), "{hashes:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// sanity: squash on non-diverged (fast-forward) lane-to-lane merge

/// sanity: squash on non-diverged (fast-forward) lane-to-lane merge › squashed snap on lane-a should have a single
/// parent pointing to the common head; bit log should not throw
#[test]
fn squash_on_a_fast_forward_lane_to_lane_merge() {
    let h = Helper::with_remote(R);
    comp1(&h);
    h.bit("tag");
    let common_head = head(&h, "comp1");
    h.bit("export");
    h.bit("lane create lane-a");
    h.bit("export");
    sw(&h, "main");
    h.bit("lane create lane-b");
    snap3(&h);
    h.bit("export");
    sw(&h, "lane-a");
    h.bit(&format!(
        "lane merge {R}/lane-b --squash --auto-merge-resolve theirs -x"
    ));
    let merge_snap = head_of_lane(&h, "lane-a", "comp1");
    let snap = cat(&h, &format!("comp1@{merge_snap}"));
    assert_eq!(parents(&snap), vec![common_head]);
    h.json("log comp1");
}
