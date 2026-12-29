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
    let mut all = vec!["_merge-lane"];
    all.extend_from_slice(args);
    all.push("--json");
    let (ok, stdout, stderr) = run_raw(h, dir, &all, &[]);
    let v: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("_merge-lane {args:?} --json: stdout isn't JSON ({e}):\n{stdout}\n{stderr}"));
    (ok, v)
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
    let output: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("JSON.parse(log) fails ({e}):\n{stdout}"));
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
    let (ok, stdout, _) = run_raw(h, &dir2, &["_merge-lane", &format!("{R}/dev"), "--json", "--pattern", &pattern, "--push", "--title", title], &env);
    assert!(ok);
    let output: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(output["mergedNow"], json!([]));
    assert_eq!(strs(&output["mergedPreviously"]).len(), 2, "{output}");
    // a failure: `{ code, error }`, the exit code 1
    let (ok, stdout, _) = run_raw(h, &dir2, &["_merge-lane", &format!("{R}/no-such-lane"), "--json", "--push", "--title", title], &env);
    assert!(!ok);
    let output: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("JSON.parse(log) fails ({e}):\n{stdout}"));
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
    let v: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("_merge-lane {args:?} --json: stdout isn't JSON ({e}):\n{stdout}\n{stderr}"));
    (ok, v)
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
    assert_eq!(out["mergedNow"], json!([format!("{R}/comp1@{head_now}")]), "{out}");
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
    // the environment variable does what the flag does
    let b3 = bare(&h, "bare-merge-3");
    let (ok, out) = merge_json_env(&h, &b3, &[&lane], &[("BITX_MERGE_ALLOW_DEPS_ONLY_BEHIND", "1")]);
    assert!(ok, "{out}");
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
