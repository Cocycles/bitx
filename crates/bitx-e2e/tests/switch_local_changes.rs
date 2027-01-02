//! bitx-only: `switch` and `checkout` with unsnapped changes. A lane component far ahead of main, with unsnapped
//! edits, switched to main by mistake: the edits that conflict stop the switch before anything changes (and the plan
//! says the component would go back to an older version); ones that carry over cleanly are stashed first; a strategy
//! keeps what it always did; `--dry-run` changes nothing; `switch -` goes back with the edits exactly as they were;
//! `--json` and the API refuse with `error.reason` `local-changes-conflict` / `local-changes-removed`.

use crate::common;

use common::*;
use std::collections::BTreeMap;
use std::fs;

const R: &str = "remote-scope";
const MAIN_INDEX: &str = "module.exports = () => 'comp1';\n";
const LANE_INDEX: &str = "module.exports = () => 'comp1 on the lane';\n";
const UNSNAPPED_INDEX: &str = "module.exports = () => 'comp1 with unsnapped edits';\n";

/// Every file of the component directory (the workspace state a refused switch must leave alone).
fn files(h: &Helper, dir: &str) -> BTreeMap<String, String> {
    fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"), fs::read_to_string(&p).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&h.path(dir), &h.path(dir), &mut out);
    out
}

fn stash_count(h: &Helper) -> usize {
    fs::read_dir(h.path(".bit/stash")).map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("stash-")).count()).unwrap_or(0)
}

fn lane_name(h: &Helper) -> String {
    h.json("lane current")["name"].as_str().unwrap_or_default().to_string()
}

/// main: comp1@0.0.1 (index.js, util.js). Lane `dev`, exported, two snaps ahead: index.js changed and a lane-only
/// file added. The workspace on the lane, nothing unsnapped yet.
fn lane_far_ahead() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/index.js", MAIN_INDEX);
    h.write("comp1/util.js", "exports.util = 1;\n");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", LANE_INDEX);
    h.write("comp1/lane-only.js", "exports.laneOnly = 1;\n");
    h.bit("snap -m s1");
    h.write("comp1/lane-only.js", "exports.laneOnly = 2;\n");
    h.bit("snap -m s2");
    h.bit("export");
    settle_all();
    h
}

/// `lane_far_ahead`, with unsnapped edits that conflict with main (index.js), a new file, and an edited lane-only file.
fn incident() -> Helper {
    let h = lane_far_ahead();
    h.write("comp1/index.js", UNSNAPPED_INDEX);
    h.write("comp1/new-file.js", "exports.isNew = true;\n");
    h.write("comp1/lane-only.js", "exports.laneOnly = 3;\n");
    h
}

/// `lane_far_ahead`, with unsnapped edits that carry over to main cleanly (util.js is the same there) and a new file.
fn clean_changes() -> Helper {
    let h = lane_far_ahead();
    h.write("comp1/util.js", "exports.util = 2; // unsnapped\n");
    h.write("comp1/new-file.js", "exports.isNew = true;\n");
    h
}

#[test]
fn switch_to_an_older_main_with_conflicting_unsnapped_changes_refuses_and_touches_nothing() {
    let h = incident();
    let before = files(&h, "comp1");
    let bitmap = h.bitmap();
    let out = h.fails("switch main -x");
    assert!(out.contains("automatic merge failed") && out.contains("don't carry over to main cleanly"), "{out}");
    assert!(out.contains(&format!("{R}/comp1")) && out.contains("→ 0.0.1") && out.contains("⚠ older"), "the plan says it goes back: {out}");
    assert!(out.contains("conflicts: index.js"), "{out}");
    for way in ["snap", "stash save", "--auto-merge-resolve manual", "--force-ours", "--force-theirs"] {
        assert!(out.contains(way), "suggests {way}: {out}");
    }
    assert_eq!(files(&h, "comp1"), before, "no file touched");
    assert_eq!(h.bitmap(), bitmap, ".bitmap untouched");
    assert_eq!(lane_name(&h), "dev");
    assert_eq!(stash_count(&h), 0, "nothing stashed when nothing is touched");
}

#[test]
fn switch_json_refusal_is_a_reasoned_error() {
    let h = incident();
    let before = files(&h, "comp1");
    let r = h.run("switch main -x --json");
    assert!(!r.ok, "a refusal exits non-zero: {}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap_or_else(|e| panic!("{e}: {}", r.out));
    let e = &v["error"];
    assert_eq!(e["code"], "conflict", "{v}");
    assert_eq!(e["reason"], "local-changes-conflict", "{v}");
    let d = &e["details"];
    assert_eq!(d["reason"], "local-changes-conflict", "{v}");
    assert_eq!(d["target"], "main", "{v}");
    let c = &d["components"][0];
    assert_eq!(c["id"], format!("{R}/comp1"), "{v}");
    assert_eq!(c["to"], "0.0.1", "{v}");
    assert_eq!(c["older"], true, "{v}");
    assert_eq!(c["conflicts"], json!(["index.js"]), "{v}");
    let unsnapped: Vec<&str> = c["unsnapped"].as_array().unwrap().iter().filter_map(|f| f.as_str()).collect();
    assert_eq!(unsnapped, vec!["index.js", "lane-only.js", "new-file.js"], "{v}");
    assert_eq!(files(&h, "comp1"), before);

    // the API (`bitx start`, MCP): the same error, its reason and details
    let out = h.command("cap lanes.switch").arg(r#"{"lane":"main"}"#).output().unwrap();
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(v["error"]["code"], "conflict", "{v}");
    assert_eq!(v["error"]["reason"], "local-changes-conflict", "{v}");
    assert_eq!(v["error"]["details"]["components"][0]["conflicts"], json!(["index.js"]), "{v}");
    assert_eq!(files(&h, "comp1"), before);
}

#[test]
fn switch_dry_run_changes_nothing() {
    let h = incident();
    let before = files(&h, "comp1");
    let bitmap = h.bitmap();
    let out = h.bit("switch main -x --dry-run");
    assert!(out.contains("dry run") && out.contains("⚠ older") && out.contains("3 unsnapped files carried") && out.contains("1 conflict"), "{out}");
    assert!(out.contains("would stop: automatic merge failed"), "{out}");
    let v = h.json("switch main -x --dry-run");
    assert_eq!(v["dryRun"], true, "{v}");
    assert_eq!(v["target"], "main", "{v}");
    assert_eq!(v["plan"][0]["older"], true, "{v}");
    assert_eq!(v["plan"][0]["removed"], json!([]), "the edited lane-only file is kept: {v}");
    assert_eq!(v["refusal"]["reason"], "local-changes-conflict", "{v}");
    assert_eq!(files(&h, "comp1"), before);
    assert_eq!(h.bitmap(), bitmap);
    assert_eq!(lane_name(&h), "dev");
    assert_eq!(stash_count(&h), 0);
}

#[test]
fn clean_carry_over_switches_and_stashes_first() {
    let h = clean_changes();
    let out = h.bit("switch main -x");
    assert!(out.contains("switched to main"), "{out}");
    assert!(out.contains("saved your 2 changed files as stash-1"), "{out}");
    assert!(out.contains("stash load stash-1"), "{out}");
    assert!(out.contains("⚠ older") && out.contains("2 unsnapped files carried") && out.contains("1 file removed"), "the plan, after the switch too: {out}");
    assert_eq!(lane_name(&h), "main");
    assert_eq!(h.read("comp1/index.js"), MAIN_INDEX);
    assert_eq!(h.read("comp1/util.js"), "exports.util = 2; // unsnapped\n", "carried");
    assert!(h.path("comp1/new-file.js").exists(), "a new file stays");
    assert!(!h.path("comp1/lane-only.js").exists(), "the lane-only file (not edited) goes");
    let list = h.bit("stash list");
    assert!(list.contains("stash-1"), "{list}");

    // nothing modified: no stash
    let b = lane_far_ahead();
    let out = b.bit("switch main -x");
    assert!(!out.contains("saved your"), "{out}");
    assert_eq!(stash_count(&b), 0);
}

#[test]
fn the_safety_stash_has_a_kill_switch() {
    let h = clean_changes();
    let r = h.run_with("switch main -x", &[("BITX_NO_SAFETY_STASH", "1")]);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("saved your"), "{}", r.out);
    assert_eq!(stash_count(&h), 0);
}

#[test]
fn switch_dash_goes_back_with_the_changes_exactly() {
    let h = clean_changes();
    let before = files(&h, "comp1");
    let entry = h.bitmap()["comp1"].clone();
    h.bit("switch main -x");
    // an edit on main, to a file the stash has: it's saved too, and the lane's state comes back as it was
    h.write("comp1/util.js", "exports.util = 3; // edited on main\n");
    let out = h.bit("switch - -x");
    assert!(out.contains("switched to lane") && out.contains("restored the unsnapped changes"), "{out}");
    assert_eq!(lane_name(&h), "dev");
    assert_eq!(files(&h, "comp1"), before, "the files exactly as before the switch");
    assert_eq!(h.bitmap()["comp1"]["version"], entry["version"], "{}", h.bitmap());
    // (util.js edited on main, and the new file carried there)
    assert!(out.contains("saved your 2 changed files as stash-2"), "the state on main is stashed: {out}");
    // and back again
    h.bit("switch - -x");
    assert_eq!(lane_name(&h), "main");
    assert_eq!(h.read("comp1/util.js"), "exports.util = 3; // edited on main\n", "{}", h.read("comp1/util.js"));

    let c = Helper::with_remote(R);
    let out = c.fails("switch - -x");
    assert!(out.contains("no previous lane"), "{out}");
}

#[test]
fn auto_merge_resolve_manual_writes_labeled_markers_as_before() {
    let h = incident();
    let out = h.bit("switch main -x --auto-merge-resolve manual");
    assert!(out.contains("saved your 3 changed files as stash-1"), "{out}");
    assert!(out.contains("conflict markers written"), "{out}");
    let index = h.read("comp1/index.js");
    assert!(index.contains("<<<<<<< ") && index.contains(" modified (yours, unsnapped)") && index.contains(">>>>>>> 0.0.1 (incoming)"), "{index}");
    assert!(index.contains("comp1 with unsnapped edits") && index.contains(MAIN_INDEX.trim()), "{index}");
    assert_eq!(lane_name(&h), "main");
    // the labeled markers are found as any: a later switch stops on them
    let out = h.fails("switch dev -x");
    assert!(out.contains("unresolved conflicts") && out.contains("index.js"), "{out}");
}

#[test]
fn force_theirs_and_force_ours_keep_their_behaviour() {
    let h = incident();
    let out = h.bit("switch main -x --force-theirs");
    assert!(out.contains("saved your 3 changed files as stash-1") && out.contains("3 unsnapped files dropped"), "{out}");
    assert_eq!(h.read("comp1/index.js"), MAIN_INDEX);
    assert!(!h.path("comp1/new-file.js").exists(), "--force-theirs takes main's files exactly");
    // what it dropped is in the stash
    h.bit("switch dev -x --force-theirs");
    h.bit("stash load stash-1 --force-theirs");
    assert_eq!(h.read("comp1/index.js"), UNSNAPPED_INDEX);

    let b = incident();
    let before = files(&b, "comp1");
    let out = b.bit("switch main -x --force-ours");
    assert!(!out.contains("saved your"), "--force-ours touches no file: {out}");
    assert_eq!(files(&b, "comp1"), before);
    assert_eq!(b.bitmap()["comp1"]["version"], "0.0.1", "{}", b.bitmap());
}

#[test]
fn guard_escape_env_falls_back_to_the_plain_refusal() {
    let h = incident();
    let r = h.run_with("switch main -x", &[("BITX_NO_LOCAL_CHANGES_GUARD", "1")]);
    assert!(!r.ok && r.out.contains("automatic merge failed") && !r.out.contains("don't carry over"), "{}", r.out);
}

/// main: comp1 0.0.1 → 0.0.2 (index.js changed), the workspace at 0.0.2 with an unsnapped edit to the same line.
fn checkout_conflict() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/index.js", MAIN_INDEX);
    h.bit("tag");
    h.write("comp1/index.js", "module.exports = () => 'comp1 0.0.2';\n");
    h.bit("tag");
    h.bit("export");
    h.write("comp1/index.js", UNSNAPPED_INDEX);
    h
}

#[test]
fn checkout_is_guarded_the_same_way() {
    let h = checkout_conflict();
    let before = files(&h, "comp1");
    let out = h.fails("checkout 0.0.1 comp1 -x");
    assert!(out.contains("automatic merge failed") && out.contains("0.0.2 → 0.0.1  ⚠ older") && out.contains("conflicts: index.js"), "{out}");
    assert_eq!(files(&h, "comp1"), before);

    let r = h.run("checkout 0.0.1 comp1 -x --json");
    assert!(!r.ok);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap_or_else(|e| panic!("{e}: {}", r.out));
    assert_eq!(v["error"]["reason"], "local-changes-conflict", "{v}");
    assert_eq!(v["error"]["details"]["target"], "version 0.0.1", "{v}");

    let out = h.bit("checkout 0.0.1 comp1 -x --dry-run");
    assert!(out.contains("dry run") && out.contains("⚠ older") && out.contains("would stop"), "{out}");
    let v = h.json("checkout 0.0.1 comp1 -x --dry-run");
    assert_eq!(v["dry_run"], true, "{v}");
    assert_eq!(v["plan"][0]["older"], true, "{v}");
    assert_eq!(v["refusal"]["reason"], "local-changes-conflict", "{v}");
    assert_eq!(files(&h, "comp1"), before);
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");

    let out = h.bit("checkout 0.0.1 comp1 -x --auto-merge-resolve manual");
    assert!(out.contains("saved your 1 changed file as stash-1"), "{out}");
    assert!(h.read("comp1/index.js").contains(">>>>>>> 0.0.1 (incoming)"), "{}", h.read("comp1/index.js"));
}

#[test]
fn checkout_head_refuses_to_remove_a_deleted_component_with_unsnapped_changes() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let other = h.another_workspace("ws2", R);
    other.bit(&format!("import {R}/comp1 -x"));
    other.bit("delete comp1 --silent");
    other.bit("tag");
    other.bit("export");
    h.write("comp1/index.js", UNSNAPPED_INDEX);
    let out = h.fails("checkout head -x");
    assert!(out.contains("would be removed") && out.contains("index.js"), "{out}");
    let r = h.run("checkout head -x --json");
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap_or_else(|e| panic!("{e}: {}", r.out));
    assert_eq!(v["error"]["reason"], "local-changes-removed", "{v}");
    assert_eq!(v["error"]["details"]["components"][0]["componentRemoved"], true, "{v}");
    assert_eq!(h.read("comp1/index.js"), UNSNAPPED_INDEX, "kept");
    // with a strategy (as before): removed, and stashed first
    let out = h.bit("checkout head -x --force-theirs");
    assert!(out.contains("saved your 1 changed file as stash-1"), "{out}");
    assert!(!h.path("comp1").exists());
}
