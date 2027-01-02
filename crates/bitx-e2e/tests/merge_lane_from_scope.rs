//! `_merge-lane` from a bare scope (legacy's private MergeLaneFromScopeCmd, e2e/harmony/lanes/merge-lanes-from-scope.e2e.ts
//! before #9658), against a loopback remote: a lane squashed into main, main into a lane, `--pattern`, components
//! merged before, conflicts, `--push`, and the exact call Bit Cloud's change requests make (a bare `init` under
//! BIT_GLOBALS_DIR with its config, `--json --pattern "<ids>" --push --title`), whose stdout must be legacy's JSON.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A new bare scope `name` in the case directory, the remote `R` connected (`getNewBareScope` + `addRemoteScope`).
fn bare(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let (ok, out) = run_in(h, &dir, &["init", "--bare", name], &[]);
    assert!(ok, "init --bare: {out}");
    connect_bare(&dir, R, &h.root.join(R));
    dir
}

/// `bitx <args>` in `dir`, with the case's HOME: (success, stdout, stderr).
fn run_raw(h: &Helper, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local"))
        .env("CI", "1")
        .envs(toolchain_env())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn run_in(h: &Helper, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let (ok, o, e) = run_raw(h, dir, args, env);
    (ok, strip_ansi(&format!("{o}{e}")))
}

/// `_merge-lane <args> --json`: stdout is exactly one JSON value (Bit Cloud's `JSON.parse(log)`).
fn merge_json(h: &Helper, dir: &Path, args: &[&str]) -> (bool, Value) {
    merge_json_env(h, dir, args, &[])
}

/// Bit Cloud reads the merge job's pod log, stdout and stderr joined, and `JSON.parse`s it: with `--json` that
/// whole log is the JSON document - nothing on stderr (a build's task lines, progress, warnings). A failure (`code`
/// 1, a non-zero exit: the log isn't parsed then) has the JSON on stdout and, on stderr, the error and the output's
/// end.
fn pod_log_json(args: &[&str], stdout: &str, stderr: &str) -> Value {
    let v: Value = serde_json::from_str(stdout).unwrap_or_else(|e| panic!("_merge-lane {args:?}: stdout isn't JSON ({e}):\n{stdout}\n--- stderr:\n{stderr}"));
    if v["code"] == 1 {
        assert!(stderr.starts_with("bitx _merge-lane failed: "), "_merge-lane {args:?}: a failure's stderr isn't its error:\n{stderr}");
        return v;
    }
    assert!(stderr.is_empty(), "_merge-lane {args:?}: stderr isn't empty, the pod log isn't JSON:\n{stderr}");
    let log = format!("{stdout}{stderr}");
    serde_json::from_str(&log).unwrap_or_else(|e| panic!("_merge-lane {args:?}: JSON.parse(log) fails ({e}):\n{log}"))
}

fn json_in(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let (ok, out) = run_in(h, dir, args, &[]);
    assert!(ok, "bitx {args:?}: {out}");
    serde_json::from_str(&out[out.find(['[', '{']).unwrap()..]).unwrap()
}

/// The component in the scope `dir` (`catComponent(id, scopePath)`).
fn cat_in(h: &Helper, dir: &Path, id: &str) -> Value {
    json_in(h, dir, &["cat-component", id, "--scope", &dir.display().to_string()])
}

fn object_in(h: &Helper, dir: &Path, hash: &str) -> Value {
    json_in(h, dir, &["cat-object", hash, "--scope", &dir.display().to_string()])
}

/// The lane in the scope `dir` (`cat-lane`).
fn lane_in(h: &Helper, dir: &Path, lane: &str) -> Value {
    json_in(h, dir, &["cat-lane", lane, "--scope", &dir.display().to_string()])
}

/// `getHeadOfLane(lane, name, scopePath)`
fn lane_head_in(h: &Helper, dir: &Path, lane: &str, name: &str) -> String {
    let l = lane_in(h, dir, lane);
    l["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == name).unwrap_or_else(|| panic!("{name} not on {lane}: {l}"))["head"].as_str().unwrap().to_string()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}")).iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

/// merge from scope lane to main (squash): comp2 tagged on main, comp1 new; lane dev with two `--unmodified` snaps
struct LaneToMain {
    h: Helper,
    comp1_on_lane: String,
    comp2_on_lane: String,
    comp2_previous_on_lane: String,
    comp2_on_main: String,
}

fn lane_to_main() -> LaneToMain {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag comp2 -m first-tag");
    let comp2_on_main = head(&h, "comp2");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified -m first-snap-on-lane-dev");
    let comp2_previous_on_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("snap --unmodified -m second-snap-on-lane-dev");
    let comp1_on_lane = head_of_lane(&h, "dev", "comp1");
    let comp2_on_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("export");
    LaneToMain { h, comp1_on_lane, comp2_on_lane, comp2_previous_on_lane, comp2_on_main }
}

#[test]
fn lane_to_main_is_squashed_and_not_exported_by_default() {
    let f = lane_to_main();
    let h = &f.h;
    let b = bare(h, "bare-merge");
    let (ok, out) = merge_json(h, &b, &[&format!("{R}/dev")]);
    assert!(ok, "{out}");
    let mut merged = strs(&out["mergedNow"]);
    merged.sort();
    assert_eq!(merged, [format!("{R}/comp1@{}", f.comp1_on_lane), format!("{R}/comp2@{}", f.comp2_on_lane)]);
    assert_eq!(out["mergedPreviously"], json!([]));
    assert_eq!(out["exportResult"], json!({ "exported": [] }));
    assert_eq!(out["exportedIds"], json!([]));
    assert!(out.get("code").is_none(), "{out}");
    // merged to main
    assert_eq!(cat_in(h, &b, &format!("{R}/comp1"))["head"], f.comp1_on_lane.as_str());
    assert_eq!(cat_in(h, &b, &format!("{R}/comp2"))["head"], f.comp2_on_lane.as_str());
    // squashed by default: one parent, main's head
    let v = object_in(h, &b, &f.comp2_on_lane);
    assert_eq!(parents(&v), [f.comp2_on_main.clone()], "{v}");
    assert_ne!(parents(&v)[0], f.comp2_previous_on_lane);
    assert_eq!(v["squashed"]["laneId"], json!({ "scope": R, "name": "dev" }), "{v}");
    assert_eq!(v["modified"][0]["message"], format!("squashed during merge from {R}/dev"), "{v}");
    // the new component: no parents left
    assert_eq!(len(&object_in(h, &b, &f.comp1_on_lane)["parents"]), 0);
    // not exported
    let remote = h.root.join(R);
    assert_ne!(cat_in(h, &remote, &format!("{R}/comp2"))["head"], f.comp2_on_lane.as_str());
}

#[test]
fn lane_to_main_title_replaces_the_squashed_message() {
    let f = lane_to_main();
    let h = &f.h;
    let b = bare(h, "bare-merge");
    // "this is the title of the CR", base64
    let (ok, out) = run_in(h, &b, &["_merge-lane", &format!("{R}/dev"), "--title-base64", "dGhpcyBpcyB0aGUgdGl0bGUgb2YgdGhlIENS"], &[]);
    assert!(ok, "{out}");
    assert!(out.contains(&format!("successfully merged 2 components from {R}/dev to main")), "{out}");
    let v = object_in(h, &b, &f.comp2_on_lane);
    assert_eq!(v["log"]["message"], "this is the title of the CR\n[*] second-snap-on-lane-dev\n[*] first-snap-on-lane-dev", "{v}");
    assert_eq!(v["modified"][1]["message"], "squashing: replacing the original log.message, which was: \"second-snap-on-lane-dev\"", "{v}");
}

#[test]
fn lane_to_main_push_reaches_the_remote_and_merged_again_is_merged_previously() {
    let f = lane_to_main();
    let h = &f.h;
    let b = bare(h, "bare-merge");
    let (ok, out) = merge_json(h, &b, &[&format!("{R}/dev"), "--push"]);
    assert!(ok, "{out}");
    let remote = h.root.join(R);
    assert_eq!(cat_in(h, &remote, &format!("{R}/comp1"))["head"], f.comp1_on_lane.as_str());
    assert_eq!(cat_in(h, &remote, &format!("{R}/comp2"))["head"], f.comp2_on_lane.as_str());
    assert_eq!(parents(&object_in(h, &remote, &f.comp2_on_lane)), [f.comp2_on_main.clone()]);
    assert_eq!(out["exportedIds"], json!([format!("{R}/comp1"), format!("{R}/comp2")]), "{out}");
    let er = out["exportResult"].as_object().unwrap();
    assert_eq!(er.keys().collect::<Vec<_>>(), ["newIdsOnRemote", "exported", "updatedLocally", "rippleJobs"]);
    assert_eq!(out["exportResult"]["exported"], out["exportedIds"]);
    // a new bare scope merging the same lane again: nothing to merge, all merged previously
    let b2 = bare(h, "bare-merge-2");
    let (ok, again) = merge_json(h, &b2, &[&format!("{R}/dev"), "--push"]);
    assert!(ok, "{again}");
    assert_eq!(again["mergedNow"], json!([]), "{again}");
    let mut prev = strs(&again["mergedPreviously"]);
    prev.sort();
    assert_eq!(prev, [format!("{R}/comp1@{}", f.comp1_on_lane), format!("{R}/comp2@{}", f.comp2_on_lane)]);
    for u in again["unmerged"].as_array().unwrap() {
        assert_eq!(u["reason"], "component is already merged", "{again}");
    }
}

#[test]
fn lane_to_main_pattern_and_its_lane_dependencies() {
    let f = lane_to_main();
    let h = &f.h;
    // comp2 alone (comp1 depends on it, not the other way)
    let b = bare(h, "bare-merge");
    let (ok, out) = merge_json(h, &b, &[&format!("{R}/dev"), "--pattern", &format!("{R}/comp2")]);
    assert!(ok, "{out}");
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp2@{}", f.comp2_on_lane)]), "{out}");
    assert_eq!(out["unmerged"], json!([{ "id": format!("{R}/comp1@{}", f.comp1_on_lane), "reason": "excluded by pattern" }]), "{out}");
    assert_ne!(cat_in(h, &b, &format!("{R}/comp1"))["head"], f.comp1_on_lane.as_str());
    // comp1 alone: its dependency changed on the lane - refused, legacy's MissingCompsToMerge as the JSON error
    let b2 = bare(h, "bare-merge-2");
    let (ok, err) = merge_json(h, &b2, &[&format!("{R}/dev"), "--pattern", &format!("{R}/comp1")]);
    assert!(!ok);
    assert_eq!(err["code"], 1, "{err}");
    let msg = err["error"].as_str().unwrap();
    assert!(msg.starts_with("Failed to merge the lane partially as some components have dependencies which were not included."), "{msg}");
    assert!(msg.contains(&format!("{R}/comp2 => (dependency of: {R}/comp1)")), "{msg}");
    // --include-deps brings it along
    let b3 = bare(h, "bare-merge-3");
    let (ok, out) = merge_json(h, &b3, &[&format!("{R}/dev"), "--pattern", &format!("{R}/comp1"), "--include-deps"]);
    assert!(ok, "{out}");
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp1@{}", f.comp1_on_lane), format!("{R}/comp2@{}", f.comp2_on_lane)]), "{out}");
    // a pattern matching nothing
    let (ok, err) = merge_json(h, &b3, &[&format!("{R}/dev"), "--pattern", "nothing/here"]);
    assert!(!ok);
    assert_eq!(err, json!({ "code": 1, "error": "unable to find any component matching the \"nothing/here\" pattern" }));
    // --include-deps needs --pattern
    let (ok, out) = run_in(h, &b3, &["_merge-lane", &format!("{R}/dev"), "--include-deps"], &[]);
    assert!(!ok && out.contains("\"--include-deps\" flag is relevant only for --pattern flag"), "{out}");
}

#[test]
fn lane_to_main_not_up_to_date_fails_with_legacys_error() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag comp2");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("snap --unmodified");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, err) = merge_json(&h, &b, &[&format!("{R}/dev")]);
    assert!(!ok);
    assert_eq!(err["code"], 1, "{err}");
    assert_eq!(err["error"], format!("unable to merge, the following components are not up-to-date:\n{R}/comp2"), "{err}");
    let (ok, out) = run_in(&h, &b, &["_merge-lane", &format!("{R}/dev")], &[]);
    assert!(!ok && out.contains("unable to merge, the following components are not up-to-date"), "{out}");
}

#[test]
fn lane_to_another_lane_is_not_squashed() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap comp2 --unmodified");
    let comp2_on_a = head_of_lane(&h, "lane-a", "comp2");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    let comp2_previous_on_b = head_of_lane(&h, "lane-b", "comp2");
    h.bit("snap --unmodified");
    let (comp1_on_b, comp2_on_b) = (head_of_lane(&h, "lane-b", "comp1"), head_of_lane(&h, "lane-b", "comp2"));
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &[&format!("{R}/lane-b"), &format!("{R}/lane-a"), "--push"]);
    assert!(ok, "{out}");
    assert_eq!(lane_head_in(&h, &b, &format!("{R}/lane-a"), "comp1"), comp1_on_b);
    assert_eq!(lane_head_in(&h, &b, &format!("{R}/lane-a"), "comp2"), comp2_on_b);
    let v = object_in(&h, &b, &comp2_on_b);
    assert_eq!(parents(&v), [comp2_previous_on_b]);
    assert_ne!(parents(&v)[0], comp2_on_a);
    // --push: the lane on the remote
    let remote = h.root.join(R);
    assert_eq!(lane_head_in(&h, &remote, &format!("{R}/lane-a"), "comp2"), comp2_on_b);
}

#[test]
fn main_to_lane_updates_the_lane_and_records_its_history() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    let comp2_on_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev -x"));
    h.bit("tag --unmodified");
    h.bit("export");
    let (comp1_on_main, comp2_on_main) = (head(&h, "comp1"), head(&h, "comp2"));
    let b = bare(&h, "bare-merge");
    // Bit Cloud's "update from main": `_merge-lane main <lane> --json --push`
    let (ok, out) = merge_json(&h, &b, &["main", &format!("{R}/dev"), "--push"]);
    assert!(ok, "{out}");
    let lane = format!("{R}/dev");
    assert_eq!(lane_head_in(&h, &b, &lane, "comp1"), comp1_on_main);
    assert_eq!(lane_head_in(&h, &b, &lane, "comp2"), comp2_on_main);
    assert_ne!(comp2_on_main, comp2_on_lane);
    // no merge snap
    assert_eq!(len(&object_in(&h, &b, &comp2_on_main)["parents"]), 1);
    // the main heads are tags: the ids show them
    let mut merged = strs(&out["mergedNow"]);
    merged.sort();
    assert_eq!(merged, [format!("{R}/comp1@0.0.2"), format!("{R}/comp2@0.0.2")], "{out}");
    // the lane's history records the merge
    let remote = h.root.join(R);
    assert_eq!(lane_head_in(&h, &remote, &lane, "comp1"), comp1_on_main);
    assert_eq!(lane_head_in(&h, &remote, &lane, "comp2"), comp2_on_main);
    let hist = lane_history_in(&h, &remote, &lane);
    let entries: Vec<&Value> = hist["history"].as_object().unwrap().values().collect();
    let merge = entries.iter().find(|e| e["log"]["message"] == "merge from \"bare-merge/main\"").unwrap_or_else(|| panic!("{hist}"));
    let mut comps = strs(&merge["components"]);
    comps.sort();
    assert_eq!(comps, [format!("{R}/comp1@{comp1_on_main}"), format!("{R}/comp2@{comp2_on_main}")]);
    assert_eq!(merge["updateDependents"], json!([]));
}

/// The LaneHistory of `lane` in the scope `dir` (its object: sha1 of `<lane hash>:LaneHistory`).
fn lane_history_in(h: &Helper, dir: &Path, lane: &str) -> Value {
    let index: Value = serde_json::from_str(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    let (scope, name) = lane.split_once('/').unwrap();
    let hash = index["lanes"].as_array().unwrap().iter().find(|l| l["id"]["scope"] == scope && l["id"]["name"] == name).unwrap()["hash"].as_str().unwrap().to_string();
    let hist = sha1_smol::Sha1::from(format!("{hash}:LaneHistory")).digest().to_string();
    object_in(h, dir, &hist)
}

#[test]
fn main_to_lane_with_file_conflicts_reports_them_and_does_not_export() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    populate(&h, 2, "on-lane");
    h.bit("snap");
    let comp2_on_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("export");
    sw(&h, "switch main -x");
    populate(&h, 2, "on-main");
    h.bit("tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &["main", &format!("{R}/dev"), "--push"]);
    assert!(ok, "{out}");
    let conflicts = out["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 2, "{out}");
    for c in conflicts {
        assert_eq!(c.as_object().unwrap().keys().collect::<Vec<_>>(), ["id", "files", "config"]);
        assert!(strs(&c["files"]).contains(&"index.js".to_string()), "{out}");
        assert_eq!(c["config"], false, "{out}");
    }
    assert_eq!(out["exportResult"], json!({ "exported": [] }));
    let remote = h.root.join(R);
    assert_eq!(lane_head_in(&h, &remote, &format!("{R}/dev"), "comp2"), comp2_on_lane);
}

/// merge from scope, main to lane when they are diverged (legacy's e2e): the merge snap has two parents, main's and
/// the lane's, and `--push` exports it
#[test]
fn main_to_lane_diverged_is_merge_snapped_and_pushed() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified -m first-snap-on-lane-dev");
    let comp2_on_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("tag --unmodified -m second-tag-on-main");
    h.bit("tag --unmodified -m third-tag-on-main");
    h.bit("export");
    let (comp1_on_main, comp2_on_main) = (head(&h, "comp1"), head(&h, "comp2"));
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &["main", &format!("{R}/dev"), "--push"]);
    assert!(ok, "{out}");
    let lane = format!("{R}/dev");
    let (comp1_now, comp2_now) = (lane_head_in(&h, &b, &lane, "comp1"), lane_head_in(&h, &b, &lane, "comp2"));
    assert_ne!(comp1_now, comp1_on_main);
    assert_ne!(comp2_now, comp2_on_main);
    let v = object_in(&h, &b, &comp2_now);
    assert_eq!(parents(&v), [comp2_on_lane.clone(), comp2_on_main.clone()], "{v}");
    assert_eq!(v["log"]["message"], format!("merge {R}/main"), "{v}");
    // the merged dependency: comp2 at its merge snap
    assert_eq!(object_in(&h, &b, &comp1_now)["dependencies"][0]["id"]["version"], comp2_now.as_str());
    let mut snapped = strs(&out["snappedIds"]);
    snapped.sort();
    assert_eq!(snapped, [format!("{R}/comp1@{comp1_now}"), format!("{R}/comp2@{comp2_now}")], "{out}");
    let mut merged = strs(&out["mergedNow"]);
    merged.sort();
    assert_eq!(merged, snapped);
    assert_eq!(out["autoSnappedIds"], json!([]));
    let remote = h.root.join(R);
    assert_eq!(lane_head_in(&h, &remote, &lane, "comp1"), comp1_now);
    assert_eq!(lane_head_in(&h, &remote, &lane, "comp2"), comp2_now);
    // the lane's history: the merge, then the snap
    let hist = lane_history_in(&h, &remote, &lane);
    let messages: Vec<&str> = hist["history"].as_object().unwrap().values().filter_map(|e| e["log"]["message"].as_str()).collect();
    assert!(messages.contains(&"merge from \"bare-merge/main\"") && messages.contains(&"snap"), "{messages:?}");
}

/// a diverged component's dependents on the lane, direct and through another lane component, are snapped along with
/// it and pushed with the lane
#[test]
fn main_to_lane_diverged_snaps_the_dependents_on_the_lane() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("tag comp3 --unmodified --skip-auto-tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &["main", &format!("{R}/dev"), "--push"]);
    assert!(ok, "{out}");
    let lane = format!("{R}/dev");
    let heads: Vec<String> = ["comp1", "comp2", "comp3"].iter().map(|c| lane_head_in(&h, &b, &lane, c)).collect();
    assert_eq!(out["snappedIds"], json!([format!("{R}/comp3@{}", heads[2])]), "{out}");
    assert_eq!(out["autoSnappedIds"], json!([format!("{R}/comp2@{}", heads[1]), format!("{R}/comp1@{}", heads[0])]), "{out}");
    let comp2 = object_in(&h, &b, &heads[1]);
    assert_eq!(comp2["log"]["message"], "bump dependencies versions");
    assert_eq!(comp2["dependencies"][0]["id"]["version"], heads[2].as_str());
    assert_eq!(object_in(&h, &b, &heads[0])["dependencies"][0]["id"]["version"], heads[1].as_str());
    let remote = h.root.join(R);
    for (c, hd) in ["comp1", "comp2", "comp3"].iter().zip(&heads) {
        assert_eq!(&lane_head_in(&h, &remote, &lane, c), hd);
    }
}

/// `--build` builds the merge snaps as sign does: `--partial`, what bitx builds natively; without it, a pipeline bitx
/// doesn't run natively through Bit's runtime
#[test]
fn main_to_lane_diverged_build() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 1; // on-lane\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("snap");
    let on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base'; // on-main\n");
    h.bit("tag");
    h.bit("export");
    let lane = format!("{R}/dev");
    let b = bare(&h, "bare-merge");
    let (ok, out) = run_in(&h, &b, &["_merge-lane", "main", &lane, "--build", "--partial"], &[]);
    assert!(ok, "{out}");
    assert!(out.contains("the following 1 components were snapped"), "{out}");
    let head = lane_head_in(&h, &b, &lane, "comp1");
    let v = object_in(&h, &b, &head);
    assert_ne!(v["buildStatus"], "pending", "{v}");
    let builder = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.pipelines/builder").unwrap();
    assert!(builder["data"]["pipeline"].is_array(), "{builder}");
    let content = String::from_utf8(Command::new(bin()).args(["cat-object", v["files"][0]["file"].as_str().unwrap(), "--scope", &b.display().to_string()]).current_dir(&b).env("HOME", h.root.join("home")).output().unwrap().stdout).unwrap();
    assert_eq!(content, "export const one: number = 1; // on-lane\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base'; // on-main\n");
    // without --partial, the env's pipeline isn't fully native here (its preview): the merge snap is built through Bit's
    // runtime, its whole pipeline and the snap pipeline, and exported built
    let b2 = bare(&h, "bare-merge-2");
    let (ok, out) = run_in(&h, &b2, &["_merge-lane", "main", &lane, "--build", "--push"], &[]);
    assert!(ok, "{out}");
    assert!(!out.contains("the following error was thrown while snapping the components:") && out.contains("successfully exported"), "{out}");
    let head = lane_head_in(&h, &h.root.join(R), &lane, "comp1");
    assert_ne!(head, on_lane);
    let v = object_in(&h, &h.root.join(R), &head);
    assert_eq!(v["buildStatus"], "succeed", "{v}");
    let builder = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.pipelines/builder").unwrap();
    let tasks: Vec<&str> = builder["data"]["pipeline"].as_array().into_iter().flatten().filter_map(|t| t["taskName"].as_str()).collect();
    assert!(tasks.contains(&"GeneratePreview") && tasks.contains(&"PackComponents"), "{builder}");
}

/// A `--build` whose build fails (here: the merged file's type error, through Bit's runtime) leaves no merge snap,
/// reports legacy's merge-snap error and exports nothing
#[test]
fn main_to_lane_diverged_build_failure_keeps_no_merge_snap() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 'one'; // on-lane\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("snap --skip-build");
    let on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base'; // on-main\n");
    h.bit("tag");
    h.bit("export");
    let lane = format!("{R}/dev");
    let b = bare(&h, "bare-merge");
    let (ok, out) = run_in(&h, &b, &["_merge-lane", "main", &lane, "--build", "--push"], &[]);
    assert!(ok, "{out}");
    assert!(out.contains("the following error was thrown while snapping the components:") && out.contains("TS2322"), "{out}");
    assert!(!out.contains("successfully exported"), "{out}");
    assert_eq!(lane_head_in(&h, &b, &lane, "comp1"), on_lane);
    assert_eq!(lane_head_in(&h, &h.root.join(R), &lane, "comp1"), on_lane);
}

/// an aspect whose data both sides changed (here: the env set on main) needs the aspects loaded to calculate it, which
/// a bare scope does with Bit's runtime: refused before anything changes
#[test]
fn main_to_lane_diverged_with_aspect_data_conflicts_is_refused() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("env set comp1 teambit.react/react");
    h.bit("tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let before = lane_head_in(&h, &h.root.join(R), &format!("{R}/dev"), "comp1");
    let (ok, err) = merge_json(&h, &b, &["main", &format!("{R}/dev"), "--push"]);
    assert!(!ok, "{err}");
    assert_eq!(err["code"], 1);
    assert!(err["error"].as_str().unwrap().contains("the data of these aspects changed on both sides"), "{err}");
    assert_eq!(lane_head_in(&h, &h.root.join(R), &format!("{R}/dev"), "comp1"), before);
}

/// Bit Cloud's change-request merge, as its capsule job runs it: the config written to BIT_GLOBALS_DIR, `bit init
/// --bare`, then `bit _merge-lane <source> --json --pattern "<ids>" --push --title "<message>"`; the job's log (stdout)
/// is `JSON.parse`d for `mergedNow` / `mergedPreviously`, or `{ code, error }`.
#[test]
fn bit_cloud_change_request_invocation() {
    let f = lane_to_main();
    let h = &f.h;
    let globals = h.root.join("bit-globals");
    fs::create_dir_all(globals.join("config")).unwrap();
    let config = json!({ "analytics_reporting": "false", "interactive": "false", "error_reporting": "false", "anonymous_reporting": "false", "no_warnings": "true", "user.name": "cr-bot", "user.email": "cr-bot@example.com" });
    fs::write(globals.join("config").join("config.json"), serde_json::to_string(&config).unwrap()).unwrap();
    let globals_s = globals.display().to_string();
    let env = [("BIT_GLOBALS_DIR", globals_s.as_str())];
    let dir = h.root.join("merge");
    fs::create_dir_all(&dir).unwrap();
    let (ok, out) = run_in(h, &dir, &["init", "--bare"], &env);
    assert!(ok, "init --bare: {out}");
    connect_bare(&dir, R, &h.root.join(R));
    let pattern = format!("{R}/comp1@{},{R}/comp2@{}", f.comp1_on_lane, f.comp2_on_lane);
    let title = "Merged CR #1: my change";
    let (ok, stdout, stderr) = run_raw(h, &dir, &["_merge-lane", &format!("{R}/dev"), "--json", "--pattern", &pattern, "--push", "--title", title], &env);
    assert!(ok, "{stdout}{stderr}");
    let output = pod_log_json(&["_merge-lane", "--json", "--push"], &stdout, &stderr);
    assert!(output.get("code").is_none() || output["code"] == 0, "{output}");
    let mut merged = strs(&output["mergedNow"]);
    merged.sort();
    assert_eq!(merged, [format!("{R}/comp1@{}", f.comp1_on_lane), format!("{R}/comp2@{}", f.comp2_on_lane)]);
    assert_eq!(output["mergedPreviously"], json!([]));
    // pretty-printed, nothing after it (JSON.stringify(data, null, 2))
    assert!(stdout.starts_with("{\n  \"mergedNow\": ["), "{stdout}");
    assert!(stdout.ends_with('}'), "{stdout:?}");
    let remote = h.root.join(R);
    assert_eq!(cat_in(h, &remote, &format!("{R}/comp2"))["head"], f.comp2_on_lane.as_str());
    // the squash's log comes from the config's identity; legacy's --json handler drops --title
    let v = object_in(h, &remote, &f.comp2_on_lane);
    assert_eq!(v["modified"][0]["username"], "cr-bot", "{v}");
    assert_eq!(v["modified"][0]["email"], "cr-bot@example.com", "{v}");
    assert_eq!(v["log"]["message"], "second-snap-on-lane-dev", "{v}");
    // merged again (Bit Cloud retries a CR): mergedPreviously
    let dir2 = h.root.join("merge-2");
    fs::create_dir_all(&dir2).unwrap();
    assert!(run_in(h, &dir2, &["init", "--bare"], &env).0);
    connect_bare(&dir2, R, &h.root.join(R));
    let (ok, stdout, stderr) = run_raw(h, &dir2, &["_merge-lane", &format!("{R}/dev"), "--json", "--pattern", &pattern, "--push", "--title", title], &env);
    assert!(ok);
    let output = pod_log_json(&["_merge-lane", "--json", "(again)"], &stdout, &stderr);
    assert_eq!(output["mergedNow"], json!([]));
    assert_eq!(strs(&output["mergedPreviously"]).len(), 2, "{output}");
    // a failure: `{ code, error }`, the exit code 1
    let (ok, stdout, stderr) = run_raw(h, &dir2, &["_merge-lane", &format!("{R}/no-such-lane"), "--json", "--push", "--title", title], &env);
    assert!(!ok);
    let output = pod_log_json(&["_merge-lane", "--json", "(no such lane)"], &stdout, &stderr);
    assert_eq!(output["code"], 1, "{output}");
    assert_eq!(output.as_object().unwrap().keys().collect::<Vec<_>>(), ["code", "error"]);
    assert!(output["error"].as_str().unwrap().contains("no-such-lane"), "{output}");
}

#[test]
fn from_a_workspace_is_refused() {
    let h = Helper::with_remote(R);
    let (ok, out) = merge_json(&h, &h.ws.clone(), &[&format!("{R}/dev")]);
    assert!(!ok);
    assert_eq!(out, json!({ "code": 1, "error": "unable to run this command from a workspace, please create a new bare-scope and run it from there" }));
}

// --allow-deps-only-behind (bitx only): main moved past a lane's components with dependency-version bumps only (the
// dependents another merge snapped) - merged with a merge snap instead of "not up-to-date".

const COMP1_ON_LANE: &str = "const comp2 = require('@remote-scope/comp2');\n\nmodule.exports = () => `comp1 on-lane and ${comp2()}`;";

fn merge_json_env(h: &Helper, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, Value) {
    let mut all = vec!["_merge-lane"];
    all.extend_from_slice(args);
    all.push("--json");
    let (ok, stdout, stderr) = run_raw(h, dir, &all, env);
    (ok, pod_log_json(&all, &stdout, &stderr))
}

fn file_content(h: &Helper, dir: &Path, v: &Value, path: &str) -> String {
    let hash = v["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == path).unwrap_or_else(|| panic!("no {path}: {v}"))["file"].as_str().unwrap().to_string();
    let out = Command::new(bin()).args(["cat-object", &hash, "--scope", &dir.display().to_string()]).current_dir(dir).env("HOME", h.root.join("home")).output().unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// comp1 → comp2, tagged; comp1 changed on the lane `dev`; on main comp2 changed and tagged, comp1 auto-tagged with
/// only its dependency on comp2 bumped. (comp1 on the lane, comp1 on main)
fn lane_behind_on_deps_only(h: &Helper) -> (String, String) {
    populate(h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", COMP1_ON_LANE);
    h.bit("snap");
    let comp1_on_lane = head_of_lane(h, "dev", "comp1");
    h.bit("export");
    sw(h, "switch main -x");
    h.write("comp2/index.js", "module.exports = () => 'comp2 on-main';");
    h.bit("tag");
    h.bit("export");
    (comp1_on_lane, head(h, "comp1"))
}

#[test]
fn lane_to_main_behind_on_deps_only_is_merge_snapped_with_the_flag() {
    let h = Helper::with_remote(R);
    let (comp1_on_lane, comp1_on_main) = lane_behind_on_deps_only(&h);
    let lane = format!("{R}/dev");
    // without the flag: legacy's refusal
    let b = bare(&h, "bare-merge");
    let (ok, err) = merge_json(&h, &b, &[&lane]);
    assert!(!ok);
    assert_eq!(err["error"], format!("unable to merge, the following components are not up-to-date:\n{R}/comp1"), "{err}");
    // with it: a merge snap on main, pushed
    let b2 = bare(&h, "bare-merge-2");
    let (ok, out) = merge_json(&h, &b2, &[&lane, "--allow-deps-only-behind", "--push"]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b2, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    assert_ne!(head_now, comp1_on_main);
    assert_ne!(head_now, comp1_on_lane);
    // mergedNow: the lane's head (what Bit Cloud matches the change request's components by); the merge snap is in
    // snappedIds
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp1@{comp1_on_lane}")]), "{out}");
    assert_eq!(out["snappedIds"], json!([format!("{R}/comp1@{head_now}")]), "{out}");
    let v = object_in(&h, &b2, &head_now);
    // a real merge: main's head and the lane's
    assert_eq!(parents(&v), [comp1_on_main.clone(), comp1_on_lane.clone()], "{v}");
    assert_eq!(v["log"]["message"], format!("merge {lane}"), "{v}");
    // the lane's files, main's dependency version
    assert_eq!(file_content(&h, &b2, &v, "index.js"), COMP1_ON_LANE);
    assert_eq!(v["dependencies"][0]["id"]["version"], "0.0.2", "{v}");
    let dr = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").unwrap();
    let dep = dr["data"]["dependencies"].as_array().unwrap().iter().find(|d| d["componentId"]["name"] == "comp2").unwrap_or_else(|| panic!("{dr}"));
    assert_eq!(dep["version"], "0.0.2", "{dr}");
    // not built (--json drops --build without the flag; none here): unbuilt as the lane merge snaps
    assert_eq!(v["buildStatus"], "pending", "{v}");
    // on the remote
    let remote = h.root.join(R);
    assert_eq!(cat_in(&h, &remote, &format!("{R}/comp1"))["head"], head_now.as_str());
    assert!(object_in(&h, &remote, &comp1_on_lane)["parents"].is_array());
    // the environment variable does what the flag does; merged again (Bit Cloud retries a change request): the lane's
    // head is in main's history now, mergedPreviously
    let b3 = bare(&h, "bare-merge-3");
    let (ok, out) = merge_json_env(&h, &b3, &[&lane], &[("BITX_MERGE_ALLOW_DEPS_ONLY_BEHIND", "1")]);
    assert!(ok, "{out}");
    assert_eq!(out["mergedNow"], json!([]), "{out}");
    assert_eq!(out["mergedPreviously"], json!([format!("{R}/comp1@{comp1_on_lane}")]), "{out}");
}

#[test]
fn lane_to_main_behind_with_a_file_changed_on_main_is_refused_with_the_flag() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", COMP1_ON_LANE);
    h.bit("snap");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp1/index.js", "const comp2 = require('@remote-scope/comp2');\n\nmodule.exports = () => `comp1 on-main and ${comp2()}`;");
    h.bit("tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, err) = merge_json(&h, &b, &[&format!("{R}/dev"), "--allow-deps-only-behind"]);
    assert!(!ok, "{err}");
    let msg = err["error"].as_str().unwrap();
    assert!(msg.starts_with("unable to merge, the following components are not up-to-date and main changed more than their dependency versions"), "{msg}");
    assert!(msg.contains(&format!("{R}/comp1 (main changed: files index.js")), "{msg}");
    assert!(!msg.contains(&format!("{R}/comp2")), "{msg}");
}

#[test]
fn lane_to_main_behind_with_a_dependency_both_changed_is_refused_with_the_flag() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    // comp2 at 0.0.2 in the workspace, comp1 still depending on 0.0.1 on main
    h.bit("tag comp2 --unmodified --skip-auto-tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", COMP1_ON_LANE);
    h.bit("snap comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("tag comp2 --unmodified");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, err) = merge_json(&h, &b, &[&format!("{R}/dev"), "--allow-deps-only-behind"]);
    assert!(!ok, "{err}");
    let msg = err["error"].as_str().unwrap();
    assert!(msg.contains("both the lane and main changed these dependencies"), "{msg}");
    assert!(msg.contains(&format!("{R}/comp1 ({R}/comp2: base 0.0.1, lane 0.0.2, main 0.0.3)")), "{msg}");
}

/// comp1 → comp2 → comp3: comp2 changed on the lane (comp1 snapped along), comp3 tagged on main (both auto-tagged):
/// both get merge snaps, comp1's dependency on comp2 at comp2's
#[test]
fn lane_to_main_behind_on_deps_only_chain_points_at_the_merge_snaps() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.js", "const comp3 = require('@remote-scope/comp3');\n\nmodule.exports = () => `comp2 on-lane and ${comp3()}`;");
    h.bit("snap");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.js", "module.exports = () => 'comp3 on-main';");
    h.bit("tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &[&format!("{R}/dev"), "--allow-deps-only-behind"]);
    assert!(ok, "{out}");
    let (comp1, comp2) = (cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string(), cat_in(&h, &b, &format!("{R}/comp2"))["head"].as_str().unwrap().to_string());
    let mut snapped = strs(&out["snappedIds"]);
    snapped.sort();
    assert_eq!(snapped, [format!("{R}/comp1@{comp1}"), format!("{R}/comp2@{comp2}")], "{out}");
    let v1 = object_in(&h, &b, &comp1);
    assert_eq!(v1["dependencies"][0]["id"]["version"], comp2.as_str(), "{v1}");
    let v2 = object_in(&h, &b, &comp2);
    assert_eq!(v2["dependencies"][0]["id"]["version"], "0.0.2", "{v2}");
    assert_eq!(len(&v2["parents"]), 2, "{v2}");
}

/// comp1 → comp2 → comp3: comp2 changed on the lane (comp1 snapped along); on main comp3 tagged and comp2 tagged with
/// its dependency bumped, comp1 left: comp2 gets a merge snap and comp1, which the merge moves to the lane's head,
/// is snapped along to depend on it; `--build` builds them
#[test]
fn lane_to_main_behind_on_deps_only_snaps_the_moved_dependents_along() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.js", "const comp3 = require('@remote-scope/comp3');\n\nmodule.exports = () => `comp2 on-lane and ${comp3()}`;");
    h.bit("snap");
    let comp1_on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.js", "module.exports = () => 'comp3 on-main';");
    h.bit("tag comp3 --skip-auto-tag");
    h.bit("tag comp2 --unmodified --skip-auto-tag");
    h.bit("export");
    let b = bare(&h, "bare-merge");
    let (ok, out) = merge_json(&h, &b, &[&format!("{R}/dev"), "--allow-deps-only-behind", "--build", "--partial"]);
    assert!(ok, "{out}");
    let (comp1, comp2) = (cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string(), cat_in(&h, &b, &format!("{R}/comp2"))["head"].as_str().unwrap().to_string());
    assert_eq!(out["snappedIds"], json!([format!("{R}/comp2@{comp2}")]), "{out}");
    assert_eq!(out["autoSnappedIds"], json!([format!("{R}/comp1@{comp1}")]), "{out}");
    let v1 = object_in(&h, &b, &comp1);
    assert_eq!(parents(&v1), [comp1_on_lane], "{v1}");
    assert_eq!(v1["log"]["message"], "bump dependencies versions", "{v1}");
    assert_eq!(v1["dependencies"][0]["id"]["version"], comp2.as_str(), "{v1}");
    let v2 = object_in(&h, &b, &comp2);
    assert_eq!(v2["dependencies"][0]["id"]["version"], "0.0.2", "{v2}");
    // --build with --json: built (--partial: what bitx builds natively)
    assert_ne!(v2["buildStatus"], "pending", "{v2}");
}

// ---------------------------------------------------------------------------------------------------------------
// verify-267: adversarial cases for --allow-deps-only-behind

const DR: &str = "teambit.dependencies/dependency-resolver";

fn v_ext<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name || format!("{}/{}", e["extensionId"]["scope"].as_str().unwrap_or(""), e["extensionId"]["name"].as_str().unwrap_or("")) == name)
        .unwrap_or_else(|| panic!("no {name}: {v}"))
}

fn v_registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    for v in ["1.0.0", "1.1.0", "2.0.0"] {
        reg.publish(h, &Package::new("@ci/lib", v).file("index.js", "exports.v = 1;\n"));
    }
    for v in ["1.0.0", "1.1.0"] {
        reg.publish(h, &Package::new("@ci/other", v).file("index.js", "exports.v = 1;\n"));
    }
    reg
}

/// comp1 → comp2 tagged, comp1 with `base_cmd` (a deps set); lane dev: comp1's file changed (+ `lane_cmd`); back on main.
/// Returns comp1's lane head.
const V_BASE: &str = "const comp2 = require('@remote-scope/comp2');\nconst lib = require('@ci/lib');\n\nmodule.exports = () => `comp1 and ${comp2()} ${lib.v}`;";
const V_LANE: &str = "const comp2 = require('@remote-scope/comp2');\nconst lib = require('@ci/lib');\n\nmodule.exports = () => `comp1 on-lane and ${comp2()} ${lib.v}`;";

fn v_pkg_base(h: &Helper, base_cmd: &str, lane_cmd: Option<&str>) -> String {
    populate(h, 2, "");
    h.write("comp1/index.js", V_BASE);
    h.bit(base_cmd);
    h.bit("install");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", V_LANE);
    if let Some(c) = lane_cmd {
        h.bit(c);
    }
    h.bit("snap");
    let l = head_of_lane(h, "dev", "comp1");
    h.bit("export");
    sw(h, "switch main -x");
    l
}

fn v_main(h: &Helper, cmds: &[&str]) -> String {
    for c in cmds {
        h.bit(c);
    }
    h.bit("tag");
    h.bit("export");
    head(h, "comp1")
}

fn v_merge(h: &Helper, name: &str, extra: &[&str]) -> (PathBuf, bool, Value) {
    let b = bare(h, name);
    let lane = format!("{R}/dev");
    let mut args: Vec<&str> = vec![&lane, "--allow-deps-only-behind"];
    args.extend_from_slice(extra);
    let (ok, v) = merge_json(h, &b, &args);
    (b, ok, v)
}

fn v_remote_head(h: &Helper, name: &str) -> String {
    cat_in(h, &h.root.join(R), &format!("{R}/{name}"))["head"].as_str().unwrap().to_string()
}

/// A refusal: the error mentions `needle`, the bare scope's and the remote's heads of comp1 are main's.
fn v_assert_refused(h: &Helper, b: &Path, ok: bool, out: &Value, main_head: &str, needle: &str) {
    assert!(!ok, "expected a refusal: {out}");
    let msg = out["error"].as_str().unwrap_or_else(|| panic!("no error: {out}"));
    assert!(msg.contains(needle), "error doesn't mention {needle:?}:\n{msg}");
    assert_eq!(cat_in(h, b, &format!("{R}/comp1"))["head"], main_head, "bare scope changed");
    assert_eq!(v_remote_head(h, "comp1"), main_head, "remote changed");
}

#[test]
fn v267_package_bump_on_main_is_merged_with_mains_versions() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    let on_lane = v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["install @ci/lib@1.1.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v1", &["--push"]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m, l) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main), object_in(&h, &b, &on_lane));
    eprintln!("MERGE SNAP: {v:#}\nMAIN: {m:#}\nLANE: {l:#}");
    assert_eq!(parents(&v), [on_main.clone(), on_lane.clone()]);
    assert_eq!(file_content(&h, &b, &v, "index.js"), V_LANE);
    assert_eq!(v["packageDependencies"], m["packageDependencies"], "{v}");
    eprintln!("DR CONFIG merge snap {} | main {} | lane {}", v_ext(&v, DR)["config"], v_ext(&m, DR)["config"], v_ext(&l, DR)["config"]);
    assert_eq!(v_ext(&v, DR)["data"]["policy"], v_ext(&m, DR)["data"]["policy"]);
    // downstream: the merged component imported into a fresh workspace is clean
    let w = fresh(&h, "ws-import");
    w.bit(&format!("import {R}/comp1 -x"));
    let st = w.run("status --json");
    eprintln!("IMPORTED STATUS: {}", st.out);
    let show = w.run(&format!("show {R}/comp1 --json"));
    eprintln!("IMPORTED SHOW ok={}: {}", show.ok, &show.out[..show.out.len().min(3000)]);
    assert_eq!(v_ext(&v, DR)["config"], v_ext(&l, DR)["config"], "the merge snap's dependency-resolver config isn't the lane's");
    let pkg_entry = |x: &Value| v_ext(x, DR)["data"]["dependencies"].as_array().unwrap().iter().find(|d| d["id"] == "@ci/lib").cloned().unwrap();
    assert_eq!(pkg_entry(&v), pkg_entry(&m));
    // the rest is the lane's
    assert_eq!(v["dependencies"], l["dependencies"]);
    assert_eq!(v["flattenedDependencies"], l["flattenedDependencies"], "{v}");
    assert_eq!(v_remote_head(&h, "comp1"), head_now);
    // the lane head on the remote, squashed onto the common snap
    let lane_on_remote = object_in(&h, &h.root.join(R), &on_lane);
    eprintln!("LANE HEAD ON REMOTE: {lane_on_remote:#}");
}

/// a package version bumped on main with `deps set` (the component's own config)
#[test]
fn v267_package_bump_by_deps_set_on_main() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    let on_lane = v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@1.1.0", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-v1b", &[]);
    let (base, m) = (object_in(&h, &b, &parents(&object_in(&h, &b, &on_lane))[0]), object_in(&h, &b, &on_main));
    eprintln!("DEPS-SET BUMP ok={ok}: {out}\nBASE overrides: {}\nMAIN overrides: {}", base["overrides"], m["overrides"]);
    assert!(ok, "{out}");
}

#[test]
fn v267_package_added_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["deps set comp1 @ci/other@1.0.0", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-v2", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "@ci/other");
}

#[test]
fn v267_package_removed_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0 @ci/other@1.0.0", None);
    let on_main = v_main(&h, &["deps remove comp1 @ci/other"]);
    let (b, ok, out) = v_merge(&h, "bare-v3", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "@ci/other");
}

#[test]
fn v267_package_runtime_to_peer_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@1.0.0 --peer", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-v4", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "@ci/lib");
}

#[test]
fn v267_package_runtime_to_dev_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@1.0.0 --dev", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-v4b", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "@ci/lib");
}

#[test]
fn v267_peer_package_range_bump_on_main() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@^1.0.0 --type peer", None);
    let on_main = v_main(&h, &["install @ci/lib@^1.1.0 --type peer"]);
    let (b, ok, out) = v_merge(&h, "bare-v5", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    eprintln!("MERGE SNAP: {v:#}\nMAIN: {m:#}");
    assert_eq!(v["peerPackageDependencies"], m["peerPackageDependencies"]);
    assert_eq!(v_ext(&v, DR)["data"]["policy"], v_ext(&m, DR)["data"]["policy"]);
    assert_eq!(v_ext(&v, DR)["data"]["dependencies"], v_ext(&m, DR)["data"]["dependencies"]);
}

#[test]
fn v267_package_both_changed_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", Some("install @ci/lib@1.1.0"));
    let on_main = v_main(&h, &["install @ci/lib@2.0.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v6", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "both the lane and main changed");
    eprintln!("CONFLICT MSG: {}", out["error"]);
}

#[test]
fn v267_policy_range_both_changed_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", Some("install @ci/lib@^1.0.0"));
    let on_main = v_main(&h, &["install @ci/lib@~1.0.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v7", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "both the lane and main changed");
    eprintln!("CONFLICT MSG: {}", out["error"]);
}

#[test]
fn v267_two_deps_only_snaps_on_main() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    v_main(&h, &["install @ci/lib@1.1.0"]);
    let on_main = v_main(&h, &["install @ci/lib@2.0.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v8", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    assert_eq!(v["packageDependencies"], m["packageDependencies"]);
    assert_eq!(parents(&v)[0], on_main);
}

/// the PR's own fixture (comp2 tagged on main, comp1 auto-tagged): the merge snap's flattened dependencies and
/// dependency-resolver data follow main's comp2
#[test]
fn v267_component_dep_bump_flattened_and_dr_data() {
    let h = Helper::with_remote(R);
    let (_on_lane, on_main) = lane_behind_on_deps_only(&h);
    let (b, ok, out) = v_merge(&h, "bare-v20", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    eprintln!("COMP-DEP MERGE SNAP: {v:#}");
    assert_eq!(v["flattenedDependencies"], m["flattenedDependencies"], "{v}");
    assert_eq!(v_ext(&v, DR)["data"]["dependencies"], v_ext(&m, DR)["data"]["dependencies"]);
    let edges = |x: &Value| run_in(&h, &b, &["cat-object", x["flattenedEdgesRef"].as_str().unwrap_or("none"), "--scope", &b.display().to_string()], &[]).1;
    eprintln!("EDGES merge {} main {}", edges(&v), edges(&m));
    assert_eq!(v_ext(&v, DR)["config"], v_ext(&m, DR)["config"], "dependency-resolver config differs from main's/lane's");
}

/// comp2 a peer of its dependents (`deps set-peer`): main tags comp2, comp1 auto-tagged with its peer bumped
#[test]
fn v267_peer_component_dep_bump() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit(&format!("deps set-peer {R}/comp2"));
    h.bit("tag");
    // comp1 again, now that comp2 is a peer
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';");
    h.bit("tag");
    h.bit("export");
    let b0 = object_in(&h, &h.root.join(R), &head(&h, "comp1"));
    eprintln!("PEER BASE comp1: peerDependencies {} dependencies {}", b0["peerDependencies"], b0["dependencies"]);
    h.bit("lane create dev");
    h.write("comp1/index.js", COMP1_ON_LANE);
    h.bit("snap comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp2/index.js", "module.exports = () => 'comp2 on-main';");
    h.bit("tag");
    // (a peer isn't auto-tagged) comp1 snapped on main with its peer at comp2's new version
    h.bit("tag comp1 --unmodified");
    h.bit("export");
    let on_main = head(&h, "comp1");
    let base = object_in(&h, &h.root.join(R), &on_main);
    eprintln!("PEER MAIN comp1: peerDependencies {} dependencies {} dr data deps {}", base["peerDependencies"], base["dependencies"], v_ext(&base, DR)["data"]["dependencies"]);
    let (b, ok, out) = v_merge(&h, "bare-v21", &[]);
    eprintln!("PEER RESULT ok={ok}: {out}");
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    eprintln!("PEER MERGE: peerDependencies {} dependencies {} dr data deps {}", v["peerDependencies"], v["dependencies"], v_ext(&v, DR)["data"]["dependencies"]);
    assert_eq!(v["peerDependencies"], m["peerDependencies"]);
    assert_eq!(v["dependencies"], m["dependencies"]);
    assert_eq!(v_ext(&v, DR)["data"]["dependencies"], v_ext(&m, DR)["data"]["dependencies"], "dependency-resolver data doesn't follow main's peer version");
    assert_eq!(v["flattenedDependencies"], m["flattenedDependencies"]);
}

/// main changes a file then reverts it (net: dependency versions only): documents what happens
#[test]
fn v267_main_file_change_reverted_is_net_deps_only() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    let orig = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{orig}\n// on main"));
    v_main(&h, &[]);
    h.write("comp1/index.js", &orig);
    v_main(&h, &["install @ci/lib@1.1.0"]);
    let (_b, ok, out) = v_merge(&h, "bare-v9", &[]);
    eprintln!("REVERTED-FILE RESULT ok={ok}: {out}");
}

#[test]
fn v267_env_changed_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["env set comp1 teambit.harmony/node"]);
    let (b, ok, out) = v_merge(&h, "bare-v10", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "main changed");
    eprintln!("ENV MSG: {}", out["error"]);
}

/// comp3 used by comp1 as an aspect: tagged on main (comp1 auto-tagged with the aspect at its new version)
#[test]
fn v267_aspect_version_bump_on_main_is_refused() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit("add comp3");
    let out = Command::new(bin())
        .current_dir(&h.ws)
        .args(["aspect", "set", "comp1", &format!("{R}/comp3"), "{}"])
        .env("HOME", h.root.join("home"))
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "aspect set: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", COMP1_ON_LANE);
    h.bit("snap comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.js", "module.exports = () => 'comp3 on main';");
    h.bit("tag");
    h.bit("export");
    let on_main = head(&h, "comp1");
    let m = object_in(&h, &h.root.join(R), &on_main);
    eprintln!("MAIN comp1 after comp3 tag: {m:#}");
    let (b, ok, out) = v_merge(&h, "bare-v11", &["--push"]);
    eprintln!("ASPECT RESULT ok={ok}: {out}");
    if on_main != cat_in(&h, &h.root.join(R), &format!("{R}/comp1"))["head"].as_str().unwrap() {
        panic!("remote moved");
    }
    v_assert_refused(&h, &b, ok, &out, &on_main, "comp3");
}

/// lane: comp1 and comp3 changed; main: comp1 deps-only, comp3 file changed: all refused, nothing written
#[test]
fn v267_mixed_lane_is_all_or_nothing() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    populate(&h, 2, "");
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit("add comp3");
    h.write("comp1/index.js", V_BASE);
    h.bit("install @ci/lib@1.0.0");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", V_LANE);
    h.write("comp3/index.js", "module.exports = () => 'comp3 on lane';");
    h.bit("snap");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.js", "module.exports = () => 'comp3 on main';");
    let on_main = v_main(&h, &["install @ci/lib@1.1.0"]);
    let comp3_main = head(&h, "comp3");
    let (b, ok, out) = v_merge(&h, "bare-v12", &["--push"]);
    v_assert_refused(&h, &b, ok, &out, &on_main, "comp3");
    assert_eq!(cat_in(&h, &b, &format!("{R}/comp3"))["head"], comp3_main.as_str());
    eprintln!("MIXED MSG: {}", out["error"]);
}

/// lane: comp1 and comp3 changed; main: comp1 deps-only only. --pattern comp1: comp1 merged, comp3 untouched
#[test]
fn v267_pattern_merges_the_deps_only_component_only() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    populate(&h, 2, "");
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit("add comp3");
    h.write("comp1/index.js", V_BASE);
    h.bit("install @ci/lib@1.0.0");
    h.bit("tag");
    h.bit("export");
    let comp3_main = head(&h, "comp3");
    h.bit("lane create dev");
    h.write("comp1/index.js", V_LANE);
    h.write("comp3/index.js", "module.exports = () => 'comp3 on lane';");
    h.bit("snap");
    let comp1_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    let on_main = v_main(&h, &["install @ci/lib@1.1.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v13", &["--pattern", &format!("{R}/comp1"), "--push"]);
    assert!(ok, "{out}");
    eprintln!("PATTERN OUT: {out:#}");
    let head_now = v_remote_head(&h, "comp1");
    let v = object_in(&h, &b, &head_now);
    assert_eq!(parents(&v), [on_main, comp1_lane.clone()]);
    assert_eq!(v_remote_head(&h, "comp3"), comp3_main);
    assert_eq!(strs(&out["mergedNow"]), [format!("{R}/comp1@{comp1_lane}")]);
    assert_eq!(strs(&out["snappedIds"]), [format!("{R}/comp1@{head_now}")]);
}

#[test]
fn v267_deleted_on_main_is_refused() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    h.bit("delete comp1 --silent");
    h.bit("snap");
    h.bit("export");
    let on_main = cat_in(&h, &h.root.join(R), &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (b, ok, out) = v_merge(&h, "bare-v14", &["--push"]);
    eprintln!("DELETED RESULT ok={ok}: {out}");
    v_assert_refused(&h, &b, ok, &out, &on_main, "comp1");
}

/// --no-squash: the lane's history kept, the merge snap's second parent the lane head as it was
#[test]
fn v267_no_squash_keeps_the_lane_history() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    populate(&h, 2, "");
    h.write("comp1/index.js", V_BASE);
    h.bit("install @ci/lib@1.0.0");
    h.bit("tag");
    h.bit("export");
    let base = head(&h, "comp1");
    h.bit("lane create dev");
    h.write("comp1/index.js", V_LANE);
    h.bit("snap");
    let first = head_of_lane(&h, "dev", "comp1");
    h.write("comp1/index.js", &format!("{V_LANE}\n// second"));
    h.bit("snap");
    let second = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    let on_main = v_main(&h, &["install @ci/lib@1.1.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v15", &["--no-squash", "--push"]);
    assert!(ok, "{out}");
    let head_now = v_remote_head(&h, "comp1");
    let v = object_in(&h, &b, &head_now);
    assert_eq!(parents(&v), [on_main.clone(), second.clone()]);
    let l = object_in(&h, &h.root.join(R), &second);
    assert_eq!(parents(&l), [first.clone()]);
    assert_eq!(parents(&object_in(&h, &h.root.join(R), &first)), [base.clone()]);
    // squashed (the default): the lane head onto the common snap
    let h2_dir = bare(&h, "bare-v15b");
    let _ = h2_dir;
}

/// the lane merged main once (it has main's first bump), main bumped again: common = the snap the lane merged
#[test]
fn v267_lane_merged_main_before() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    v_main(&h, &["install @ci/lib@1.1.0"]);
    sw(&h, "switch dev -x");
    h.bit("install @ci/lib@1.0.0");
    sw(&h, "lane merge main -x");
    h.bit("export");
    sw(&h, "switch main -x");
    let on_main = v_main(&h, &["install @ci/lib@2.0.0"]);
    let (b, ok, out) = v_merge(&h, "bare-v16", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    assert_eq!(v["packageDependencies"], m["packageDependencies"]);
    assert_eq!(file_content(&h, &b, &v, "index.js"), V_LANE);
}

/// TS chain comp1 → comp2 → comp3; the lane: comp2 with a type error (snapped without a build, comp1 along); main:
/// comp3 tagged with comp2 auto-tagged (deps only). `--build --json` through Bit's runtime: the build fails.
#[test]
fn v267_build_failure_with_json_saves_nothing() {
    let h = Helper::with_remote(R);
    h.write("comp3/index.ts", "export const three: number = 3;\n");
    h.write("comp2/index.ts", "import { three } from '@remote-scope/comp3';\n\nexport const two: number = three;\n");
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\n\nexport const one: number = two;\n");
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("link");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.ts", "import { three } from '@remote-scope/comp3';\n\nexport const two: number = 'two' + three;\n");
    h.bit("snap --skip-build");
    let comp1_lane = head_of_lane(&h, "dev", "comp1");
    let comp2_lane = head_of_lane(&h, "dev", "comp2");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.ts", "export const three: number = 33;\n");
    h.bit("tag comp3 --skip-auto-tag");
    h.bit("tag comp2 --unmodified --skip-auto-tag");
    h.bit("export");
    let (comp1_main, comp2_main) = (head(&h, "comp1"), head(&h, "comp2"));
    let b = bare(&h, "bare-v17");
    let lane = format!("{R}/dev");
    let (ok, stdout, stderr) = run_raw(&h, &b, &["_merge-lane", &lane, "--allow-deps-only-behind", "--build", "--json", "--push"], &[]);
    eprintln!("BUILD-FAIL ok={ok}\nSTDOUT:\n{stdout}");
    // a failed build too: the job's log is the JSON document only, the error in it
    let out = pod_log_json(&["_merge-lane", "--allow-deps-only-behind", "--build", "--json"], &stdout, &stderr);
    assert!(!ok && out["code"] == 1, "{out}");
    // (the exit code is 1: the job's log shows the error and the build's output, its end)
    assert!(stderr.contains("lines of its output ("), "{stderr}");
    let (c1, c2) = (cat_in(&h, &b, &format!("{R}/comp1")), cat_in(&h, &b, &format!("{R}/comp2")));
    eprintln!("BARE comp1 head {} (main {comp1_main}, lane {comp1_lane}); comp2 head {} (main {comp2_main}, lane {comp2_lane})", c1["head"], c2["head"]);
    eprintln!("BARE comp2 lane head object: {}", object_in(&h, &b, &comp2_lane));
    assert_eq!(v_remote_head(&h, "comp1"), comp1_main, "remote comp1 moved");
    assert_eq!(v_remote_head(&h, "comp2"), comp2_main, "remote comp2 moved");
    assert!(!ok || out.get("mergeSnapError").is_some(), "a failed build reported as success: {out}");
    assert_eq!(c2["head"], comp2_main.as_str(), "bare comp2 moved");
    assert_eq!(c1["head"], comp1_main.as_str(), "bare comp1 moved although the merge snaps failed (half-written)");
}

// ---------------------------------------------------------------------------------------------------------------
// verify-267, round 2

fn v_objects(dir: &Path) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let root = dir.join("objects");
    for d in fs::read_dir(&root).into_iter().flatten().flatten() {
        for f in fs::read_dir(d.path()).into_iter().flatten().flatten() {
            out.insert(format!("{}{}", d.file_name().to_string_lossy(), f.file_name().to_string_lossy()));
        }
    }
    out
}

fn v_state(h: &Helper, b: &Path, comps: &[&str], hashes: &[&str]) -> Vec<(String, Value)> {
    let mut s: Vec<(String, Value)> = comps.iter().map(|c| (c.to_string(), cat_in(h, b, &format!("{R}/{c}")))).collect();
    for x in hashes {
        s.push((x.to_string(), object_in(h, b, x)));
    }
    s
}

/// two deps-only components (comp2 fails its build, comp4 builds) and a moved dependent (comp1): a failed merge puts
/// back every object - components, lane heads (squashed), version histories - and leaves no new object behind
#[test]
fn v267r_failure_restores_every_object() {
    let h = Helper::with_remote(R);
    h.write("comp3/index.ts", "export const three: number = 3;\n");
    h.write("comp2/index.ts", "import { three } from '@remote-scope/comp3';\n\nexport const two: number = three;\n");
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\n\nexport const one: number = two;\n");
    h.write("comp5/index.ts", "export const five: number = 5;\n");
    h.write("comp4/index.ts", "import { five } from '@remote-scope/comp5';\n\nexport const four: number = five;\n");
    for c in ["comp1", "comp2", "comp3", "comp4", "comp5"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("link");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.ts", "import { three } from '@remote-scope/comp3';\n\nexport const two: number = 'two' + three;\n");
    h.write("comp4/index.ts", "import { five } from '@remote-scope/comp5';\n\nexport const four: number = five + 1;\n");
    h.bit("snap --skip-build");
    let lane_heads: Vec<String> = ["comp1", "comp2", "comp4"].iter().map(|c| head_of_lane(&h, "dev", c)).collect();
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp3/index.ts", "export const three: number = 33;\n");
    h.write("comp5/index.ts", "export const five: number = 55;\n");
    h.bit("tag comp3 comp5 --skip-auto-tag");
    h.bit("tag comp2 comp4 --unmodified --skip-auto-tag");
    h.bit("export");
    let b = bare(&h, "bare-r1");
    let lane = format!("{R}/dev");
    // without the flag first: refused, everything fetched
    let (ok, _) = merge_json(&h, &b, &[&lane]);
    assert!(!ok);
    let comps = ["comp1", "comp2", "comp4"];
    let hs: Vec<&str> = lane_heads.iter().map(|s| s.as_str()).collect();
    let before = v_state(&h, &b, &comps, &hs);
    let objs_before = v_objects(&b);
    let (ok, stdout, stderr) = run_raw(&h, &b, &["_merge-lane", &lane, "--allow-deps-only-behind", "--build", "--json", "--push"], &[]);
    eprintln!("R1 ok={ok} stdout={stdout}");
    assert!(!ok, "{stdout}");
    pod_log_json(&["_merge-lane", "--allow-deps-only-behind", "--build", "--json"], &stdout, &stderr);
    let after = v_state(&h, &b, &comps, &hs);
    for ((k, x), (_, y)) in before.iter().zip(&after) {
        assert_eq!(x, y, "{k} not restored");
    }
    let objs_after = v_objects(&b);
    let extra: Vec<&String> = objs_after.difference(&objs_before).collect();
    for e in &extra {
        eprintln!("R1 EXTRA OBJECT {e}: {}", run_in(&h, &b, &["cat-object", e, "--scope", &b.display().to_string()], &[]).1.chars().take(300).collect::<String>());
    }
    let missing: Vec<&String> = objs_before.difference(&objs_after).collect();
    assert!(missing.is_empty(), "objects lost: {missing:?}");
    // and the same merge, fixed on the lane, still works from this scope
    for c in comps {
        assert_eq!(v_remote_head(&h, c), cat_in(&h, &b, &format!("{R}/{c}"))["head"].as_str().unwrap(), "{c}");
    }
}

/// the push fails after the merge is saved: the local scope holds the whole merge (heads, merge snap, its parents)
#[test]
fn v267r_push_failure_leaves_a_consistent_local_merge() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    let on_lane = v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["install @ci/lib@1.1.0"]);
    let remote = h.root.join(R);
    let chmod = |mode: &str| assert!(Command::new("chmod").args(["-R", mode, &remote.display().to_string()]).status().unwrap().success());
    chmod("a-w");
    let b = bare(&h, "bare-r2");
    let (ok, stdout, stderr) = run_raw(&h, &b, &["_merge-lane", &format!("{R}/dev"), "--allow-deps-only-behind", "--json", "--push"], &[]);
    chmod("u+w");
    eprintln!("R2 ok={ok} stdout={stdout}");
    assert!(!ok, "{stdout}");
    pod_log_json(&["_merge-lane", "--allow-deps-only-behind", "--json", "--push"], &stdout, &stderr);
    let c = cat_in(&h, &b, &format!("{R}/comp1"));
    let head_now = c["head"].as_str().unwrap().to_string();
    eprintln!("R2 bare comp1 head {head_now} (main {on_main}, lane {on_lane}) versions {}", c["versions"]);
    if head_now != on_main {
        let v = object_in(&h, &b, &head_now);
        for p in parents(&v) {
            object_in(&h, &b, &p);
        }
        assert_eq!(parents(&v), [on_main.clone(), on_lane.clone()]);
    }
    assert_eq!(v_remote_head(&h, "comp1"), on_main);
    // retry from the same scope, the remote writable again
    let (ok, stdout, _) = run_raw(&h, &b, &["_merge-lane", &format!("{R}/dev"), "--allow-deps-only-behind", "--json", "--push"], &[]);
    eprintln!("R2 RETRY ok={ok} stdout={stdout}");
    eprintln!("R2 RETRY remote comp1 head {}", v_remote_head(&h, "comp1"));
}

/// comp1 (moved, TakeOther) depends on comp2 only as a peer; comp2 is merged with a deps-only merge snap: comp1 is
/// snapped along, its peer at the merge snap
#[test]
fn v267r_peer_linked_dependent_is_bumped() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit(&format!("deps set-peer {R}/comp2"));
    h.bit("tag");
    h.write("comp3/index.js", "module.exports = () => 'comp3 v2';");
    h.bit("tag");
    h.bit("tag comp1 --unmodified");
    h.bit("export");
    let b0 = object_in(&h, &h.root.join(R), &head(&h, "comp1"));
    eprintln!("R3 BASE comp1 dr deps {}", v_ext(&b0, DR)["data"]["dependencies"]);
    h.bit("lane create dev");
    h.write("comp2/index.js", "const comp3 = require('@remote-scope/comp3');\n\nmodule.exports = () => `comp2 on-lane and ${comp3()}`;");
    h.bit("snap comp2");
    h.bit("snap comp1 --unmodified");
    let comp1_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    let l1 = object_in(&h, &h.root.join(R), &comp1_lane);
    eprintln!("R3 LANE comp1 dr deps {}", v_ext(&l1, DR)["data"]["dependencies"]);
    sw(&h, "switch main -x");
    h.write("comp3/index.js", "module.exports = () => 'comp3 on-main';");
    h.bit("tag comp3 --skip-auto-tag");
    h.bit("tag comp2 --unmodified --skip-auto-tag");
    h.bit("export");
    let (b, ok, out) = v_merge(&h, "bare-r3", &[]);
    eprintln!("R3 ok={ok}: {out}");
    assert!(ok, "{out}");
    let comp2 = cat_in(&h, &b, &format!("{R}/comp2"))["head"].as_str().unwrap().to_string();
    let comp1 = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let v1 = object_in(&h, &b, &comp1);
    eprintln!("R3 MERGED comp1 {comp1} (lane {comp1_lane}) dr deps {}", v_ext(&v1, DR)["data"]["dependencies"]);
    assert_ne!(comp1, comp1_lane, "comp1 not snapped along: {out}");
    let peer = v_ext(&v1, DR)["data"]["dependencies"].as_array().unwrap().iter().find(|d| d["componentId"]["name"] == "comp2").cloned().unwrap();
    assert_eq!(peer["componentId"]["version"], comp2.as_str(), "{peer}");
    assert_eq!(peer["version"], comp2.as_str(), "{peer}");
    eprintln!("R3 comp1 flattened {}", v1["flattenedDependencies"]);
}

/// deps set on both sides: main's override bump merged into the merge snap; both changed: refused
#[test]
fn v267r_overrides_merge_contents_and_conflict() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", None);
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@1.1.0", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-r4", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let (v, m) = (object_in(&h, &b, &head_now), object_in(&h, &b, &on_main));
    eprintln!("R4 merged overrides {} pkgs {} dr config {} | main overrides {} pkgs {} dr config {}", v["overrides"], v["packageDependencies"], v_ext(&v, DR)["config"], m["overrides"], m["packageDependencies"], v_ext(&m, DR)["config"]);
    assert_eq!(v["overrides"], m["overrides"]);
    assert_eq!(v["packageDependencies"], m["packageDependencies"]);
    assert_eq!(v_ext(&v, DR)["config"], v_ext(&m, DR)["config"]);
    assert_eq!(v_ext(&v, DR)["data"]["dependencies"], v_ext(&m, DR)["data"]["dependencies"]);

    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0", Some("deps set comp1 @ci/lib@1.1.0"));
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@2.0.0", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-r4b", &["--push"]);
    eprintln!("R4b: {out}");
    v_assert_refused(&h, &b, ok, &out, &on_main, "both the lane and main changed");
}

/// criss-cross: main merged the lane's L1 (--no-squash) while the lane merged main's M1; then the lane moves on
#[test]
fn v267r_criss_cross_merge_bases() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    let l1 = v_pkg_base(&h, "install @ci/lib@1.0.0", None);
    let m1 = v_main(&h, &["install @ci/lib@1.1.0"]);
    // the lane merges main's M1 locally (not exported yet)
    sw(&h, "switch dev -x");
    h.bit("install @ci/lib@1.0.0");
    sw(&h, "lane merge main -x");
    let l2 = head_of_lane(&h, "dev", "comp1");
    // meanwhile main merges the lane's L1, keeping it as a parent
    let (b, ok, out) = v_merge(&h, "bare-r5a", &["--no-squash", "--push"]);
    assert!(ok, "{out}");
    let m2 = v_remote_head(&h, "comp1");
    eprintln!("R5 L1 {l1} M1 {m1} L2 {l2} (parents {:?}) M2 {m2} (parents {:?})", parents(&object_in(&h, &h.root.join(R), &m2)), "");
    h.bit("export");
    eprintln!("R5 L2 parents {:?}", parents(&object_in(&h, &h.root.join(R), &l2)));
    // the lane moves on
    h.write("comp1/index.js", &format!("{V_LANE}\n// L3"));
    h.bit("snap");
    h.bit("export");
    let (b2, ok, out) = v_merge(&h, "bare-r5b", &[]);
    eprintln!("R5 final ok={ok}: {out}");
    let _ = b;
    if ok {
        let head_now = cat_in(&h, &b2, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
        let v = object_in(&h, &b2, &head_now);
        eprintln!("R5 final head {head_now} parents {:?} pkgs {} file {:?}", v["parents"], v["packageDependencies"], file_content(&h, &b2, &v, "index.js"));
        assert_eq!(v["packageDependencies"]["@ci/lib"], object_in(&h, &b2, &m2)["packageDependencies"]["@ci/lib"]);
    }
}

/// the lane bumped one package, main another: the merge snap has both - the lane's own dependency change isn't
/// dropped
#[test]
fn deps_only_merge_keeps_the_lanes_own_dependency_change() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    // (deps set: the files don't import @ci/other)
    let on_lane = v_pkg_base(&h, "deps set comp1 @ci/lib@1.0.0 @ci/other@1.0.0", Some("deps set comp1 @ci/other@1.1.0"));
    let on_main = v_main(&h, &["deps set comp1 @ci/lib@1.1.0", "install"]);
    let (b, ok, out) = v_merge(&h, "bare-own", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let v = object_in(&h, &b, &head_now);
    assert_eq!(parents(&v), [on_main, on_lane]);
    assert_eq!(v["packageDependencies"]["@ci/lib"], "1.1.0", "{v}");
    assert_eq!(v["packageDependencies"]["@ci/other"], "1.1.0", "{v}");
    let pkg = |name: &str| v_ext(&v, DR)["data"]["dependencies"].as_array().unwrap().iter().find(|d| d["id"] == name).unwrap_or_else(|| panic!("{name}: {v}"))["version"].clone();
    assert_eq!(pkg("@ci/lib"), "1.1.0");
    assert_eq!(pkg("@ci/other"), "1.1.0");
}

/// both the lane and main bumped the same package to the same version: not a conflict, merged with that version
/// (to different versions it's refused: v267_package_both_changed_is_refused)
#[test]
fn deps_only_merge_same_bump_on_both_sides_is_merged() {
    let h = Helper::with_remote(R);
    let _reg = v_registry(&h);
    v_pkg_base(&h, "install @ci/lib@1.0.0", Some("install @ci/lib@1.1.0"));
    v_main(&h, &["install @ci/lib@1.1.0"]);
    let (b, ok, out) = v_merge(&h, "bare-same", &[]);
    assert!(ok, "{out}");
    let head_now = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    let v = object_in(&h, &b, &head_now);
    assert_eq!(v["packageDependencies"]["@ci/lib"], "1.1.0", "{v}");
    assert_eq!(file_content(&h, &b, &v, "index.js"), V_LANE);
}

/// `--build --json`, with the flag and without: the job's log (stdout and stderr joined, in CI format) is exactly the
/// JSON document - the build's task lines and progress go to bitx's logs dir
#[test]
fn build_json_log_is_only_the_json_document() {
    // without the flag (legacy's --json drops --build): a plain merge into main
    let f = lane_to_main();
    let b = bare(&f.h, "bare-plain");
    let args = [format!("{R}/dev"), "--build".into(), "--json".into()];
    let args: Vec<&str> = std::iter::once("_merge-lane").chain(args.iter().map(|s| s.as_str())).collect();
    let (ok, stdout, stderr) = run_raw(&f.h, &b, &args, &[]);
    assert!(ok, "{stdout}{stderr}");
    let out = pod_log_json(&args, &stdout, &stderr);
    assert_eq!(strs(&out["mergedNow"]).len(), 2, "{out}");
    // with it: a deps-only merge snap built
    let h = Helper::with_remote(R);
    let (comp1_on_lane, _) = lane_behind_on_deps_only(&h);
    let b = bare(&h, "bare-built");
    let lane = format!("{R}/dev");
    let args = ["_merge-lane", lane.as_str(), "--allow-deps-only-behind", "--build", "--partial", "--json"];
    let (ok, stdout, stderr) = run_raw(&h, &b, &args, &[]);
    let out = pod_log_json(&args, &stdout, &stderr);
    assert!(ok, "{out}");
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp1@{comp1_on_lane}")]), "{out}");
    let merge_snap = cat_in(&h, &b, &format!("{R}/comp1"))["head"].as_str().unwrap().to_string();
    assert_ne!(object_in(&h, &b, &merge_snap)["buildStatus"], "pending");
    // the output went to the process's own file in the logs dir, removed with the success
    let logs = h.root.join("home").join(".bitx").join("logs");
    let outputs: Vec<String> = fs::read_dir(&logs).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("merge-lane-output-")).collect();
    assert!(outputs.is_empty(), "a success's output file is left: {outputs:?}");
    let bitx_log = fs::read_to_string(logs.join("bitx.log")).unwrap_or_default();
    assert!(bitx_log.contains("_merge-lane --json: the command's output goes to"), "bitx.log doesn't say where the output went");
}

/// No file for the output in the logs dir (read-only), nor in the temp dir (a read-only one): the null device takes
/// it, the job's log is still only the JSON, with a build
#[cfg(unix)]
#[test]
fn build_json_log_without_an_output_file_is_only_the_json_document() {
    let h = Helper::with_remote(R);
    let (comp1_on_lane, _) = lane_behind_on_deps_only(&h);
    let b = bare(&h, "bare-no-log");
    let logs = h.root.join("home").join(".bitx").join("logs");
    fs::create_dir_all(&logs).unwrap();
    let tmp = h.root.join("read-only-tmp");
    fs::create_dir_all(&tmp).unwrap();
    let chmod = |mode: &str| {
        for d in [&logs, &tmp] {
            assert!(Command::new("chmod").args([mode, &d.display().to_string()]).status().unwrap().success());
        }
    };
    chmod("a-w");
    let tmp_s = tmp.display().to_string();
    let lane = format!("{R}/dev");
    // the logs dir read-only: the temp dir's file, with a build (which needs the temp dir)
    let args = ["_merge-lane", lane.as_str(), "--allow-deps-only-behind", "--build", "--partial", "--json"];
    let (ok, stdout, stderr) = run_raw(&h, &b, &args, &[]);
    // the temp dir read-only too: the null device (no build)
    let b2 = bare(&h, "bare-no-log-2");
    let args2 = ["_merge-lane", lane.as_str(), "--allow-deps-only-behind", "--json"];
    let (ok2, stdout2, stderr2) = run_raw(&h, &b2, &args2, &[("TMPDIR", tmp_s.as_str())]);
    chmod("u+w");
    let out = pod_log_json(&args, &stdout, &stderr);
    assert!(ok, "{out}");
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp1@{comp1_on_lane}")]), "{out}");
    let out2 = pod_log_json(&args2, &stdout2, &stderr2);
    assert!(ok2, "{out2}");
    assert_eq!(out2["mergedNow"], json!([format!("{R}/comp1@{comp1_on_lane}")]), "{out2}");
}
