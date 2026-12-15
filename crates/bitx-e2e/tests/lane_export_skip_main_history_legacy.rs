//! Lean lane scopes (e2e/harmony/lanes/lane-export-skip-main-history.e2e.ts): a lane exported to its own scope
//! (scope-L) while its components live in another (scope-C) carries only the lane snaps plus the home-scope head
//! Version at each export point, not main's whole history, yet the lane scope's VersionHistory stays a closed graph.
//! Covered: merging main into such a lane (once and repeatedly), fresh consumers importing it (status, log, lane
//! diff, checkout), forking it into a third scope (and chains of forks, local and cross-scope), a forked-from lane
//! deleted upstream, status/reset on a lane that merged main in, and main's unexported snaps moved to a new lane.
//! Also: a lane imported with its heads only, forked to another scope and then deleted - the fork export pushes the
//! original lane's snaps.
//! Assertions are on state: objects present or absent in the scope directories (`cat-object --scope`), VersionHistory
//! objects (read by their hash, sha1 of `<id>:VersionHistory`, since bitx has no `cat-version-history`), `log --json`,
//! `status --json`, `cat-component`, `cat-lane`, exit codes. Cases whose scenario hits a bitx bug are kept with
//! `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes:
//! - Every scope is a bare scope directory (`bitx init --bare`); legacy's `addRemoteScope(a, b)` (scope b knows scope
//!   a) is written into b's scope.json `remotes` as `file://` (`wire`). `reInitWorkspace` + `addRemoteScope(...)` is a
//!   second workspace of the case connected to the case's scopes.
//! - `mergeLaneWithoutBuild('main')` runs `bit lane merge <remote>/main`; here `lane merge main` (the same lane;
//!   bitx's handling of `<remote>/main` is pinned in merge_config_legacy.rs).
//! - `lane create <name> --scope <s> --fork-lane-new-scope`: bitx's `lane create` has no `--fork-lane-new-scope` (it
//!   doesn't refuse a fork into another scope, which is all the flag permits in legacy), so the cases run without it;
//!   the missing flag is pinned by `lane_create_accepts_fork_lane_new_scope`.
//! - "bit checkout HEAD~N … should not crash" asserts legacy's crash signatures are absent from the output; here: the
//!   command either succeeds, or fails without a panic.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) to finish (see lanes.rs; matched by
/// sub-command only, so a binary not named `bit…` is waited for too).
fn settle() {
    settle_all();
}

/// `bit <line>`, then `settle`.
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

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope `b` knows the scope `a` (its scope.json `remotes`).
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `getNewBareScope` + `addRemoteScope(s)` + `addRemoteScope(s, C)` + `addRemoteScope(C, s)` for each of `scopes`.
fn lane_scopes(h: &Helper, scopes: &[&str]) {
    for s in scopes {
        h.remote(s);
        wire(h, s, R);
        wire(h, R, s);
    }
}

/// `getHead(id)` (in the workspace's local scope).
fn head(h: &Helper, name: &str) -> String {
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-component {R}/{name}"))).unwrap();
    v["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {name}: {v}"))
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the head of `name` in the local lane object.
fn lane_head(h: &Helper, lane: &str, name: &str) -> String {
    let l: Value = serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap();
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))
        .to_string()
}

/// `catObject(hash, false, <dir of scope>)` doesn't throw: the object is in the scope directory.
fn has_object(h: &Helper, hash: &str, scope: &str) -> bool {
    h.run(&format!(
        "cat-object {hash} --scope {}",
        h.root.join(scope).display()
    ))
    .ok
}

/// `catObject(hash, true, <dir of scope>)`.
fn object_in(h: &Helper, hash: &str, scope: &str) -> Value {
    serde_json::from_str(&h.bit(&format!(
        "cat-object {hash} --scope {}",
        h.root.join(scope).display()
    )))
    .unwrap()
}

fn sha1(s: &str) -> String {
    use std::io::Write;
    let mut c = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    let out = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// `catVersionHistory(id, <dir>)`: the VersionHistory object of `id` (`scope/name`) in the scope directory `scope`
/// (None: the workspace's local scope); an empty one when the object is missing (as legacy's command returns).
fn vh(h: &Helper, id: &str, scope: Option<&str>) -> Value {
    let hash = sha1(&format!("{id}:VersionHistory"));
    let line = match scope {
        Some(s) => format!("cat-object {hash} --scope {}", h.root.join(s).display()),
        None => format!("cat-object {hash}"),
    };
    let r = h.run(&line);
    if !r.ok {
        return json!({ "versions": [] });
    }
    serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap()
}

fn vh_hashes(h: &Helper, id: &str, scope: Option<&str>) -> Vec<String> {
    vh(h, id, scope)["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v["hash"].as_str().unwrap().to_string())
        .collect()
}

/// `danglingParentsIn(vh)`: parents that have no entry of their own.
fn dangling(vh: &Value) -> Vec<String> {
    let versions = vh["versions"].as_array().cloned().unwrap_or_default();
    let hashes: Vec<&str> = versions.iter().filter_map(|v| v["hash"].as_str()).collect();
    let mut out = Vec::new();
    for v in &versions {
        for p in v["parents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str())
        {
            if !hashes.contains(&p) {
                out.push(format!(
                    "{} -> {}",
                    &v["hash"].as_str().unwrap()[..8],
                    &p[..8.min(p.len())]
                ));
            }
        }
    }
    out
}

/// `logParsed(name)`: the hashes `log --json` lists.
fn log_hashes(h: &Helper, name: &str) -> Vec<String> {
    let v = h.json(&format!("log {name}"));
    v.as_array()
        .unwrap_or_else(|| panic!("log {name} --json is not an array: {v}"))
        .iter()
        .map(|e| e["hash"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// `status --json` stagedComponents.
fn staged(h: &Helper) -> Vec<Value> {
    h.status()["stagedComponents"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The `versions` of the staged entry whose id ends with `/name`.
fn staged_versions(h: &Helper, name: &str) -> Vec<String> {
    let s = staged(h);
    let e = s
        .iter()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
        })
        .unwrap_or_else(|| panic!("{name} should be in stagedComponents; got: {s:?}"));
    e["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn assert_has(hashes: &[String], hash: &str, what: &str) {
    assert!(
        hashes.iter().any(|x| x == hash),
        "{what}: {hash} missing from {hashes:?}"
    );
}

/// A fresh workspace of the case connected to all its scopes (`reInitWorkspace` + `addRemoteScope(...)`).
fn fresh(h: &Helper, name: &str) -> Helper {
    h.another_workspace(name, R)
}

// ------------------------------------------------------------------------------------------------------------------
// lane in scope-L with components in scope-C, main advances, merge main into lane

const L: &str = "lane-scope";

struct MergeMain {
    h: Helper,
    main1: String,
    main2: String,
    main3: String,
    main4: String,
    lane_snap: String,
    merge_snap: String,
}

fn merge_main_into_lean_lane() -> MergeMain {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[L]);
    h.populate_in(R, 1);
    h.bit("tag");
    let main1 = head(&h, "comp1");
    h.bit("tag --unmodified");
    let main2 = head(&h, "comp1");
    h.bit("tag --unmodified");
    let main3 = head(&h, "comp1");
    sw(&h, "export");

    h.bit(&format!("lane create dev --scope {L}"));
    h.bit("snap --unmodified");
    let lane_snap = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    let lane_ws = snapshot(&h, "lane");

    sw(&h, "switch main");
    h.bit("tag --unmodified");
    let main4 = head(&h, "comp1");
    sw(&h, "export");

    restore(&h, &lane_ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let merge_snap = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    MergeMain {
        h,
        main1,
        main2,
        main3,
        main4,
        lane_snap,
        merge_snap,
    }
}

/// lane export skips main history objects › lane in scope-L … › what was pushed to lane scope (scope-L) › should
/// contain the merge snap; should contain the lane-only snap; should NOT contain pre-lane main Version objects (the
/// lean part stays lean)
#[test]
fn lane_scope_holds_the_lane_snaps_but_not_older_main_snaps() {
    let s = merge_main_into_lean_lane();
    let h = &s.h;
    assert!(
        has_object(h, &s.merge_snap, L),
        "the merge snap is on scope-L"
    );
    assert!(
        has_object(h, &s.lane_snap, L),
        "the lane-only snap is on scope-L"
    );
    assert!(
        !has_object(h, &s.main1, L),
        "pre-lane main snap 1 isn't on scope-L"
    );
    assert!(
        !has_object(h, &s.main2, L),
        "pre-lane main snap 2 isn't on scope-L"
    );
}

/// lane export skips main history objects › lane in scope-L … › what was pushed to lane scope (scope-L) › SHOULD
/// contain the home-scope head Versions at each export point (one per export)
#[test]
fn lane_scope_holds_the_home_scope_head_of_each_export() {
    let s = merge_main_into_lean_lane();
    assert!(
        has_object(&s.h, &s.main3, L),
        "the home-scope head at the first lane export is on scope-L"
    );
    assert!(
        has_object(&s.h, &s.main4, L),
        "the home-scope head at the second lane export is on scope-L"
    );
}

/// lane export skips main history objects › lane in scope-L … › what stayed on component home scope (scope-C) ›
/// should still contain all main snaps
#[test]
fn home_scope_keeps_all_main_snaps() {
    let s = merge_main_into_lean_lane();
    for m in [&s.main1, &s.main2, &s.main3, &s.main4] {
        assert!(has_object(&s.h, m, R), "main snap {m} is on scope-C");
    }
}

/// `reInitWorkspace` + `addRemoteScope()` + `addRemoteScope(scope-L)` + `bit lane import <L>/dev -x`.
fn lean_lane_consumer(s: &MergeMain) -> Helper {
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {L}/dev -x"));
    b
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › bit status should not
/// throw; checkout HEAD should not throw
#[test]
fn fresh_consumer_of_the_lean_lane_status_and_checkout_head() {
    let s = merge_main_into_lean_lane();
    let b = lean_lane_consumer(&s);
    b.status();
    sw(&b, "checkout head");
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › bit log should not
/// throw and should show the full history including main snaps
#[test]
fn fresh_consumer_of_the_lean_lane_log_reaches_main_history() {
    let s = merge_main_into_lean_lane();
    let b = lean_lane_consumer(&s);
    b.status();
    sw(&b, "checkout head");
    let log = log_hashes(&b, "comp1");
    for (hash, what) in [
        (&s.merge_snap, "merge snap"),
        (&s.lane_snap, "lane snap"),
        (&s.main4, "main snap 4"),
        (&s.main3, "main snap 3"),
        (&s.main2, "main snap 2"),
        (&s.main1, "main snap 1"),
    ] {
        assert_has(&log, hash, &format!("log comp1 reaches the {what}"));
    }
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › bit lane diff
/// <lean-lane> main should not throw on a fresh consumer
#[test]
fn fresh_consumer_of_the_lean_lane_lane_diff() {
    let s = merge_main_into_lean_lane();
    let b = lean_lane_consumer(&s);
    b.bit(&format!("lane diff {L}/dev main"));
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › bit checkout HEAD~N
/// to a main-only ancestor should not crash on a lean lane consumer
#[test]
fn fresh_consumer_of_the_lean_lane_checkout_head_n_does_not_crash() {
    let s = merge_main_into_lean_lane();
    let b = lean_lane_consumer(&s);
    let r = b.run("checkout head~3 comp1");
    assert!(
        r.ok || !r.out.contains("panicked"),
        "checkout head~3 crashed:\n{}",
        r.out
    );
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › VersionHistory on the
/// component home scope should contain the full main chain
#[test]
fn home_scope_version_history_has_the_full_main_chain() {
    let s = merge_main_into_lean_lane();
    let on_c = vh_hashes(&s.h, &format!("{R}/comp1"), Some(R));
    for m in [&s.main1, &s.main2, &s.main3, &s.main4] {
        assert_has(&on_c, m, "scope-C's VersionHistory");
    }
}

/// lane export skips main history objects › lane in scope-L … › fresh consumer imports the lane › VersionHistory on the
/// lane scope is a closed graph (covers main + lane snaps)
#[test]
fn lane_scope_version_history_is_closed() {
    let s = merge_main_into_lean_lane();
    let on_l = vh_hashes(&s.h, &format!("{R}/comp1"), Some(L));
    for m in [
        &s.merge_snap,
        &s.lane_snap,
        &s.main1,
        &s.main2,
        &s.main3,
        &s.main4,
    ] {
        assert_has(&on_l, m, "scope-L's VersionHistory");
    }
}

// ------------------------------------------------------------------------------------------------------------------
// fork a lean lane to a third scope, then re-import in a fresh workspace

const FL: &str = "remote-scope-lane";
const FF: &str = "remote-scope-fork";

struct Fork {
    h: Helper,
    pre1: String,
    pre2: String,
    post: String,
    snap_on_fork: String,
}

fn fork_lean_lane() -> Fork {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[FL, FF]);
    wire(&h, FL, FF);
    wire(&h, FF, FL);
    h.populate_in(R, 2);
    h.bit("tag");
    let pre1 = head(&h, "comp1");
    h.bit("tag --unmodified");
    let pre2 = head(&h, "comp1");
    sw(&h, "export");

    h.bit(&format!("lane create original --scope {FL}"));
    h.bit("snap --unmodified");
    sw(&h, "export");

    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    let post = head(&h, "comp1");
    sw(&h, "export");
    restore(&h, &lane_ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    sw(&h, "export");

    // fork the lane to scope-F and snap further
    h.bit(&format!("lane create forked --scope {FF}"));
    h.bit("snap --unmodified");
    let snap_on_fork = lane_head(&h, "forked", "comp1");
    sw(&h, "export --fork-lane-new-scope");
    Fork {
        h,
        pre1,
        pre2,
        post,
        snap_on_fork,
    }
}

/// lane export skips main history objects › fork a lean lane to a third scope … › fork the lane to scope-F and snap
/// further › scope-F should hold the forked lane head (snapOnFork)
#[test]
fn fork_scope_holds_the_forked_lane_head() {
    let s = fork_lean_lane();
    assert!(
        has_object(&s.h, &s.snap_on_fork, FF),
        "scope-F holds the forked lane head"
    );
}

/// lane export skips main history objects › fork a lean lane to a third scope … › fork the lane to scope-F and snap
/// further › scope-F's VersionHistory should be a closed graph
#[test]
fn fork_scope_version_history_has_the_main_chain() {
    let s = fork_lean_lane();
    let on_f = vh_hashes(&s.h, &format!("{R}/comp1"), Some(FF));
    for m in [&s.pre1, &s.pre2, &s.post] {
        assert_has(&on_f, m, "scope-F's VersionHistory");
    }
}

/// lane export skips main history objects › fork a lean lane to a third scope … › fork the lane to scope-F and snap
/// further › a fresh consumer can import the forked lane without errors; bit status and bit log should work in the
/// fresh consumer of the forked lane
#[test]
fn fresh_consumer_of_the_forked_lane_imports_status_and_log() {
    let s = fork_lean_lane();
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {FF}/forked -x"));
    b.status();
    let log = log_hashes(&b, "comp1");
    assert_has(&log, &s.snap_on_fork, "log comp1 of the forked lane");
}

/// lane export skips main history objects › fork a lean lane to a third scope … › traversal-dependent commands on a
/// fresh consumer of the forked lane › bit lane merge main should succeed (traversal finds the common ancestor)
#[test]
fn fresh_consumer_of_the_forked_lane_merges_main() {
    let s = fork_lean_lane();
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {FF}/forked -x"));
    sw(
        &b,
        "lane merge main --auto-merge-resolve theirs --ignore-config-changes -x",
    );
}

/// lane export skips main history objects › fork a lean lane to a third scope … › traversal-dependent commands on a
/// fresh consumer of the forked lane › consumer VersionHistory should be a closed graph (no dangling parent refs)
/// (legacy checks it after the merge above; the VersionHistory is the one `lane import` brought)
#[test]
fn fresh_consumer_of_the_forked_lane_has_a_closed_history() {
    let s = fork_lean_lane();
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {FF}/forked -x"));
    let d = dangling(&vh(&b, &format!("{R}/comp1"), None));
    assert!(
        d.is_empty(),
        "dangling parent refs in consumer VH:\n{}",
        d.join("\n")
    );
}

/// The legacy cases fork with `lane create <name> --scope <s> --fork-lane-new-scope` (fork a lane into a scope other
/// than its parent lane's); bitx's `lane create` rejects the flag.
#[test]
fn lane_create_accepts_fork_lane_new_scope() {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[FL, FF]);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create original --scope {FL}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    h.bit(&format!(
        "lane create forked --scope {FF} --fork-lane-new-scope"
    ));
    let l: Value = serde_json::from_str(&h.bit("cat-lane forked")).unwrap();
    assert_eq!(l["scope"], FF, "the forked lane is in scope-F: {l}");
}

// ------------------------------------------------------------------------------------------------------------------
// fresh consumer of a lean lane: create new lane + change-scope

const CL: &str = "remote-scope-lean-lane";
const CF: &str = "remote-scope-fork-target";

fn change_scope_after_lean_import() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[CL, CF]);
    wire(&h, CL, CF);
    wire(&h, CF, CL);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create lane-a --scope {CL}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "switch main -x");
    h.bit("tag --unmodified");
    sw(&h, "export");

    let b = fresh(&h, "consumer");
    sw(&b, &format!("lane import {CL}/lane-a -x"));
    b.bit("lane create forked-lane");
    b.bit(&format!("lane change-scope {CF}"));
    (h, b)
}

/// lane export skips main history objects › fresh consumer of a lean lane: create new lane + change-scope › bit status
/// should not throw; bit status should NOT report the entire history as staged — only true local snaps
#[test]
fn change_scope_of_a_lane_forked_from_a_lean_lane_stages_nothing() {
    let (_h, b) = change_scope_after_lean_import();
    assert!(staged(&b).is_empty(), "nothing is staged: {:?}", staged(&b));
}

// ------------------------------------------------------------------------------------------------------------------
// lane with multiple components and deep main history merged repeatedly

struct Deep {
    h: Helper,
    first_merge: String,
    second_merge: String,
    main_before_first: String,
    main_before_second: String,
}

fn deep_history_merged_repeatedly() -> Deep {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[L]);
    h.populate_in(R, 3);
    h.bit("tag");
    for _ in 0..4 {
        h.bit("tag --unmodified");
    }
    sw(&h, "export");

    h.bit(&format!("lane create dev --scope {L}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    let lane_ws = snapshot(&h, "lane");

    sw(&h, "switch main");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    let main_before_first = head(&h, "comp1");
    sw(&h, "export");
    restore(&h, &lane_ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let first_merge = lane_head(&h, "dev", "comp1");
    sw(&h, "export");

    let lane_ws2 = snapshot(&h, "lane2");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    let main_before_second = head(&h, "comp1");
    sw(&h, "export");
    restore(&h, &lane_ws2);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let second_merge = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    Deep {
        h,
        first_merge,
        second_merge,
        main_before_first,
        main_before_second,
    }
}

/// lane export skips main history objects › lane with multiple components and deep main history merged repeatedly ›
/// lane scope holds both merge snaps plus the home-scope head at each export point
#[test]
fn repeated_merges_lane_scope_holds_merge_snaps_and_main_heads() {
    let s = deep_history_merged_repeatedly();
    for (hash, what) in [
        (&s.first_merge, "first merge snap"),
        (&s.second_merge, "second merge snap"),
        (&s.main_before_first, "main head at the first merge export"),
        (
            &s.main_before_second,
            "main head at the second merge export",
        ),
    ] {
        assert!(has_object(&s.h, hash, L), "scope-L holds the {what}");
    }
}

/// lane export skips main history objects › lane with multiple components and deep main history merged repeatedly ›
/// the component home scope retains all main snaps for all components
#[test]
fn repeated_merges_home_scope_keeps_all_main_snaps() {
    let s = deep_history_merged_repeatedly();
    for c in ["comp1", "comp2", "comp3"] {
        let n = vh_hashes(&s.h, &format!("{R}/{c}"), Some(R)).len();
        assert!(
            n >= 9,
            "scope-C's VersionHistory of {c} has all 9 main snaps, got {n}"
        );
    }
}

fn multi_merge_consumer(s: &Deep) -> Helper {
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {L}/dev -x"));
    b
}

/// lane export skips main history objects › lane with multiple components and deep main history merged repeatedly ›
/// fresh consumer imports the multi-merge lane › bit status should not throw for any component
#[test]
fn repeated_merges_fresh_consumer_status() {
    let s = deep_history_merged_repeatedly();
    multi_merge_consumer(&s).status();
}

/// lane export skips main history objects › lane with multiple components and deep main history merged repeatedly ›
/// fresh consumer imports the multi-merge lane › bit log should reach both merge snaps and their main history for
/// every component
#[test]
fn repeated_merges_fresh_consumer_log_reaches_main_history() {
    let s = deep_history_merged_repeatedly();
    let b = multi_merge_consumer(&s);
    for c in ["comp1", "comp2", "comp3"] {
        let n = log_hashes(&b, c).len();
        assert!(n >= 8, "log {c} reaches at least 8 snaps, got {n}");
    }
}

/// lane export skips main history objects › lane with multiple components and deep main history merged repeatedly ›
/// fresh consumer imports the multi-merge lane › comp1 log should contain both merge snaps explicitly
#[test]
fn repeated_merges_fresh_consumer_log_has_both_merge_snaps() {
    let s = deep_history_merged_repeatedly();
    let b = multi_merge_consumer(&s);
    let log = log_hashes(&b, "comp1");
    assert_has(&log, &s.first_merge, "log comp1");
    assert_has(&log, &s.second_merge, "log comp1");
}

// ------------------------------------------------------------------------------------------------------------------
// sanity: regular (non-merge) lane export still includes lane-only history fully

/// lane export skips main history objects › sanity: regular (non-merge) lane export still includes lane-only history
/// fully › lane scope should contain all lane-origin snaps
#[test]
fn lane_only_history_is_exported_fully() {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[L]);
    h.bit(&format!("lane create dev --scope {L}"));
    h.populate_in(R, 1);
    h.bit("snap");
    let snap1 = lane_head(&h, "dev", "comp1");
    h.bit("snap --unmodified");
    let snap2 = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    assert!(has_object(&h, &snap1, L), "first lane snap on scope-L");
    assert!(has_object(&h, &snap2, L), "second lane snap on scope-L");
}

// ------------------------------------------------------------------------------------------------------------------
// sanity: existing main-merge with no scope split still works

/// lane export skips main history objects › sanity: existing main-merge with no scope split still works (lane and
/// components share scope) › the shared remote scope should contain both the merge snap and the old main snap
/// (same-scope case); bit log should work without errors
#[test]
fn same_scope_lane_merge_keeps_everything() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    let main_snap = head(&h, "comp1");
    sw(&h, "export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    sw(&h, "export");
    restore(&h, &lane_ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let merge_snap = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    assert!(
        has_object(&h, &merge_snap, R),
        "the merge snap is on the shared scope"
    );
    assert!(
        has_object(&h, &main_snap, R),
        "the old main snap is on the shared scope"
    );
    log_hashes(&h, "comp1");
}

// ------------------------------------------------------------------------------------------------------------------
// chained local forks: lane-a (exported) → lane-b (local) → lane-c (exported)

const SA: &str = "remote-scope-lane-a";
const SC: &str = "remote-scope-lane-c";

/// Up to lane-c snapped (not exported); returns lane-c's head.
fn chained_local_forks() -> (Helper, String) {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[SA, SC]);
    wire(&h, SA, SC);
    wire(&h, SC, SA);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create lane-a --scope {SA}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    h.bit(&format!("lane create lane-c --scope {SC}"));
    h.bit("snap --unmodified");
    let snap_on_c = lane_head(&h, "lane-c", "comp1");
    (h, snap_on_c)
}

/// lane export skips main history objects › chained local forks: lane-a (exported) → lane-b (local) → lane-c
/// (exported) › exporting lane-c should succeed because forkedFrom is resolved to the nearest exported ancestor;
/// scope-C should contain the lane-c head Version
#[test]
fn chained_local_forks_export_lane_c() {
    let (h, snap_on_c) = chained_local_forks();
    sw(&h, "export --fork-lane-new-scope");
    assert!(
        has_object(&h, &snap_on_c, SC),
        "scope-C (lane-c's) holds the lane-c head"
    );
}

/// lane export skips main history objects › chained local forks: lane-a (exported) → lane-b (local) → lane-c
/// (exported) › scope-C VersionHistory should be a closed graph despite the local-fork chain
#[test]
fn chained_local_forks_lane_c_scope_version_history_is_closed() {
    let (h, _) = chained_local_forks();
    sw(&h, "export --fork-lane-new-scope");
    let d = dangling(&vh(&h, &format!("{R}/comp1"), Some(SC)));
    assert!(
        d.is_empty(),
        "dangling parent refs in scope-C VH:\n{}",
        d.join("\n")
    );
}

// ------------------------------------------------------------------------------------------------------------------
// a lane far behind main, after merging main in

const LS: &str = "remote-scope-lane-staged";

fn far_behind_after_merging_main() -> (Helper, String) {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[LS]);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create dev --scope {LS}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    sw(&h, "export");
    restore(&h, &lane_ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let merge_snap = lane_head(&h, "dev", "comp1");
    (h, merge_snap)
}

/// lane export skips main history objects › a lane far behind main, after merging main in › bit status staged versions
/// should match what bit export will push (lane-origin only)
#[test]
fn staged_after_merging_main_is_the_merge_snap_only() {
    let (h, merge_snap) = far_behind_after_merging_main();
    assert_eq!(staged_versions(&h, "comp1"), vec![merge_snap]);
}

/// lane export skips main history objects › a lane far behind main, after merging main in › running bit reset › should
/// leave the merged-in main tag (0.0.2) intact in the component versions
#[test]
fn reset_after_merging_main_keeps_the_main_tags() {
    let (h, _) = far_behind_after_merging_main();
    h.bit("reset --silent");
    let comp: Value = serde_json::from_str(&h.bit(&format!("cat-component {R}/comp1"))).unwrap();
    let tags: Vec<String> = comp["versions"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    assert!(
        tags.iter().any(|t| t == "0.0.2"),
        "comp1.versions after reset: {tags:?}"
    );
    assert!(
        tags.iter().any(|t| t == "0.0.1"),
        "comp1.versions after reset: {tags:?}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// cross-scope chained lane forks: lane-A on scope-L → lane-B on scope-M → lane-C on scope-N

const XL: &str = "remote-scope-lane-l";
const XM: &str = "remote-scope-lane-m";
const XN: &str = "remote-scope-lane-n";

struct Chain {
    h: Helper,
    a: String,
    b: String,
    c: String,
}

fn cross_scope_chain() -> Chain {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[XL, XM, XN]);
    for (a, b) in [(XL, XM), (XL, XN), (XM, XL), (XM, XN), (XN, XL), (XN, XM)] {
        wire(&h, a, b);
    }
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create lane-a --scope {XL}"));
    h.bit("snap --unmodified");
    let a = lane_head(&h, "lane-a", "comp1");
    sw(&h, "export");
    h.bit(&format!("lane create lane-b --scope {XM}"));
    h.bit("snap --unmodified");
    let b = lane_head(&h, "lane-b", "comp1");
    sw(&h, "export --fork-lane-new-scope");
    h.bit(&format!("lane create lane-c --scope {XN}"));
    h.bit("snap --unmodified");
    let c = lane_head(&h, "lane-c", "comp1");
    sw(&h, "export --fork-lane-new-scope");
    Chain { h, a, b, c }
}

/// lane export skips main history objects › cross-scope chained lane forks … › scope-N should hold the lane-C head
/// Version
#[test]
fn cross_scope_chain_last_scope_holds_the_head() {
    let s = cross_scope_chain();
    assert!(has_object(&s.h, &s.c, XN), "scope-N holds the lane-C head");
}

/// lane export skips main history objects › cross-scope chained lane forks … › scope-N VersionHistory should be a
/// closed graph across the cross-scope chain
#[test]
fn cross_scope_chain_last_scope_version_history_is_closed() {
    let s = cross_scope_chain();
    let d = dangling(&vh(&s.h, &format!("{R}/comp1"), Some(XN)));
    assert!(
        d.is_empty(),
        "dangling parent refs in scope-N VH:\n{}",
        d.join("\n")
    );
}

/// lane export skips main history objects › cross-scope chained lane forks … › scope-N's VH should include lane-A's
/// snap (the deepest ancestor in the fork chain)
#[test]
fn cross_scope_chain_last_scope_version_history_has_every_lane_snap() {
    let s = cross_scope_chain();
    let hashes = vh_hashes(&s.h, &format!("{R}/comp1"), Some(XN));
    for x in [&s.c, &s.b, &s.a] {
        assert_has(&hashes, x, "scope-N's VersionHistory");
    }
}

fn lane_c_consumer(s: &Chain) -> Helper {
    let b = fresh(&s.h, "consumer");
    sw(&b, &format!("lane import {XN}/lane-c -x"));
    b
}

/// lane export skips main history objects › cross-scope chained lane forks … › fresh consumer of lane-C › bit status
/// should not throw
#[test]
fn cross_scope_chain_fresh_consumer_status() {
    let s = cross_scope_chain();
    lane_c_consumer(&s).status();
}

/// lane export skips main history objects › cross-scope chained lane forks … › fresh consumer of lane-C › bit lane
/// merge main should find the common ancestor across the three-fork chain
#[test]
fn cross_scope_chain_fresh_consumer_merges_main() {
    let s = cross_scope_chain();
    let b = lane_c_consumer(&s);
    sw(
        &b,
        "lane merge main --auto-merge-resolve theirs --ignore-config-changes -x",
    );
}

// ------------------------------------------------------------------------------------------------------------------
// fork a lane imported with its heads only to another scope, then delete the original lane
//
// the export-validate fetch from the forked-from lane brings only its heads (and the VersionHistory), so the non-head
// snaps of the original lane reach the new scope only if the fork export pushes them. here they are not even local,
// because the forking workspace imported the original lane with its heads only.

struct HeadsOnlyFork {
    h: Helper,
    lane_a_first_snap: String,
    first_snap_local_after_import: bool,
}

fn fork_heads_only_lane_then_delete_it() -> HeadsOnlyFork {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[XL, XM]);
    wire(&h, XL, XM);
    wire(&h, XM, XL);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create lane-a --scope {XL}"));
    h.bit("snap --unmodified");
    let lane_a_first_snap = lane_head(&h, "lane-a", "comp1");
    h.bit("snap --unmodified");
    sw(&h, "export");

    let b = fresh(&h, "forker");
    sw(&b, &format!("lane import {XL}/lane-a -x"));
    let first_snap_local_after_import = b.run(&format!("cat-object {lane_a_first_snap}")).ok;
    b.bit(&format!("lane create lane-b --scope {XM}"));
    b.bit("snap --unmodified");
    sw(&b, "export --fork-lane-new-scope");
    sw(
        &b,
        &format!("lane remove {XL}/lane-a --remote --silent --force"),
    );
    HeadsOnlyFork {
        h,
        lane_a_first_snap,
        first_snap_local_after_import,
    }
}

/// lane export skips main history objects › fork a lane imported with its heads only to another scope, then delete
/// the original lane › the non-head lane-A snap should not be local after importing lane-A
#[test]
fn heads_only_fork_first_snap_is_not_local_after_lane_import() {
    let s = fork_heads_only_lane_then_delete_it();
    assert!(
        !s.first_snap_local_after_import,
        "{} is local after lane import",
        s.lane_a_first_snap
    );
}

/// lane export skips main history objects › fork a lane imported with its heads only to another scope, then delete
/// the original lane › scope-M should hold the non-head lane-A snap, so lane-B history survives the deletion of lane-A
#[test]
fn heads_only_fork_new_scope_holds_the_original_lane_snaps() {
    let s = fork_heads_only_lane_then_delete_it();
    assert!(
        has_object(&s.h, &s.lane_a_first_snap, XM),
        "scope-M holds lane-A's non-head snap"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// forked-from lane deleted upstream — export degrades to home-scope fetch

/// Up to lane-B's snap of comp2 (not exported) after lane-A was deleted from scope-L.
fn forked_from_lane_deleted_upstream() -> Helper {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[XL, XM]);
    wire(&h, XL, XM);
    wire(&h, XM, XL);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit(&format!("lane create lane-a --scope {XL}"));
    h.bit("snap --unmodified");
    sw(&h, "export");
    h.bit(&format!("lane create lane-b --scope {XM}"));
    h.bit("snap --unmodified");
    sw(&h, "export --fork-lane-new-scope");
    sw(
        &h,
        &format!("lane remove {XL}/lane-a --remote --silent --force"),
    );
    sw(&h, "switch main");
    h.write("comp2/index.js", "console.log(\"comp2\");");
    h.bit("add comp2");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch lane-b");
    h.bit("snap --unmodified");
    h
}

/// lane export skips main history objects › forked-from lane deleted upstream — export degrades to home-scope fetch ›
/// exporting lane-B should not fail even though the forked-from lane was deleted upstream
#[test]
fn export_after_the_forked_from_lane_is_deleted_upstream() {
    let h = forked_from_lane_deleted_upstream();
    sw(&h, "export");
}

/// lane export skips main history objects › forked-from lane deleted upstream — export degrades to home-scope fetch ›
/// scope-M's VersionHistory for comp2 should be closed (home-scope fetch satisfied closure)
#[test]
fn forked_from_lane_deleted_upstream_lane_scope_version_history_is_closed() {
    let h = forked_from_lane_deleted_upstream();
    sw(&h, "export");
    let d = dangling(&vh(&h, &format!("{R}/comp2"), Some(XM)));
    assert!(
        d.is_empty(),
        "dangling parent refs in scope-M VH for comp2:\n{}",
        d.join("\n")
    );
}

// ------------------------------------------------------------------------------------------------------------------
// lane in scope-L created from main that has unexported snaps, then snapped and exported

fn lane_from_unexported_main_snaps() -> (Helper, String) {
    let h = Helper::with_remote(R);
    lane_scopes(&h, &[L]);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bar_foo();
    h.bit("snap --unmodified");
    let unexported = head(&h, "comp1");
    h.bit(&format!("lane create dev --scope {L}"));
    (h, unexported)
}

/// lane export skips main history objects › lane in scope-L created from main that has unexported snaps … › main
/// should have nothing staged, because the snaps were moved to the lane; should be able to switch back to the lane;
/// bit export should not throw after snapping on the lane; (the lane scope should contain the moved snap, as a lane
/// snap - the first half of the last case)
#[test]
fn unexported_main_snaps_move_to_the_new_lane() {
    let (h, unexported) = lane_from_unexported_main_snaps();
    sw(&h, "switch main -x");
    assert!(
        staged(&h).is_empty(),
        "main has nothing staged: {:?}",
        staged(&h)
    );
    sw(&h, "switch dev -x");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let version = object_in(&h, &unexported, L);
    assert_eq!(
        version["origin"]["lane"]["name"], "dev",
        "the moved snap is a lane snap: {version}"
    );
}

/// lane export skips main history objects › lane in scope-L created from main that has unexported snaps … › the lane
/// scope should contain the moved snap, as a lane snap, and have a closed VersionHistory
#[test]
fn unexported_main_snaps_lane_scope_version_history_is_closed() {
    let (h, unexported) = lane_from_unexported_main_snaps();
    sw(&h, "switch main -x");
    sw(&h, "switch dev -x");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let version = object_in(&h, &unexported, L);
    assert_eq!(
        version["origin"]["lane"]["name"], "dev",
        "the moved snap is a lane snap: {version}"
    );
    let d = dangling(&vh(&h, &format!("{R}/comp1"), Some(L)));
    assert!(
        d.is_empty(),
        "dangling parent refs in scope-L VH:\n{}",
        d.join("\n")
    );
}
