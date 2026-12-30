//! Updating a lane with main ("merge main into the lane"), in a workspace (`lane merge main`) and from a bare scope
//! (`_merge-lane main <lane> --json --push`, what Bit Cloud's "update lane" runs), where bitx differed from classic Bit
//! (2.3.34, same fixtures). Each case states legacy's result and what bitx did before.
//! Assertions are on state: `cat-object`/`cat-lane` (local and `--scope <dir>`), `status --json`, exit codes.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// comp3's file: six lines, the first and the last ones given (two edits that don't overlap, or the same line twice).
fn c3(top: &str, bottom: &str) -> String {
    format!("// top: {top}\nconst a = 1;\nconst b = 2;\nconst c = 3;\nconst d = 4;\nmodule.exports = () => 'comp3-{bottom}' + a + b + c + d;\n")
}

/// comp3 and comp4 snapped and exported on main; lane dev (exported) rewrites comp3 as `lane`; then a second
/// workspace on main (comp3 and comp4 imported, at `remote-scope/<name>`) runs `main`, snaps and exports. Returns
/// (the lane's workspace, main's workspace).
fn lane_then_main(lane: impl Fn(&Helper), main: impl Fn(&Helper)) -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("comp3/index.js", &c3("base", "base"));
    h.write("comp4/index.js", "module.exports = () => 'comp4';\n");
    h.bit("add comp3");
    h.bit("add comp4");
    h.bit("snap -m main-1");
    h.bit("export");
    sw(&h, "lane create dev");
    lane(&h);
    h.bit("snap -m lane-1");
    h.bit("export");
    let m = h.another_workspace("ws-main", R);
    m.bit(&format!("import {R}/comp3 {R}/comp4 -x"));
    main(&m);
    m.bit("snap -m main-2");
    m.bit("export");
    (h, m)
}

fn object(h: &Helper, hash: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap()
}

/// A new bare scope `name` in the case directory with the remote `R` connected.
fn bare(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let (ok, out, err) = run_in(h, &dir, &["init", "--bare", name]);
    assert!(ok, "init --bare: {out}{err}");
    connect_bare(&dir, R, &h.root.join(R));
    dir
}

/// `bitx <args>` in `dir` with the case's HOME: (success, stdout, stderr).
fn run_in(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local"))
        .env("CI", "1")
        .envs(toolchain_env())
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
}

fn json_in(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let (ok, out, err) = run_in(h, dir, args);
    assert!(ok, "bitx {args:?}: {out}{err}");
    serde_json::from_str(&out[out.find(['[', '{']).unwrap()..]).unwrap()
}

/// comp3's head on lane dev in the scope `dir`, and its lane entry.
fn remote_lane_entry(h: &Helper, dir: &Path, name: &str) -> Value {
    let l = json_in(h, dir, &["cat-lane", "dev", "--scope", &dir.display().to_string()]);
    l["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == name).cloned().unwrap_or_else(|| panic!("{name} not on dev: {l}"))
}

// ------------------------------------------------------------------------------------------------------------------
// workspace: `lane merge main`

/// Main deleted comp3, which the lane changed. Legacy: the merge snap (soft-removed: `teambit.component/remove`
/// removed) has both heads as parents, its message is "merge <remote>/main", and the lane entry is `isDeleted`.
/// bitx: the snap has the lane's head only (main's deletion isn't in the lane's history, so the lane stays behind
/// main for legacy's up-to-date check) and an empty message.
#[test]
fn main_deleting_a_component_the_lane_changed_is_merge_snapped_with_both_parents() {
    let (h, m) = lane_then_main(
        |h| h.write("comp3/index.js", &c3("lane", "base")),
        |m| {
            m.bit(&format!("delete {R}/comp3 --silent"));
        },
    );
    let lane_head = head_of_lane(&h, "dev", "comp3");
    let main_head = head(&m, &format!("{R}/comp3"));
    h.bit(&format!("lane merge {R}/main -x"));
    let merged = head_of_lane(&h, "dev", "comp3");
    assert_ne!(merged, lane_head);
    let v = object(&h, &merged);
    assert_eq!(parents(&v), [lane_head, main_head], "{v}");
    assert_eq!(v["log"]["message"], format!("merge {R}/main"), "{v}");
    let lane: Value = h.json("cat-lane dev");
    let entry = lane["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == "comp3").cloned().unwrap();
    assert_eq!(entry["isDeleted"], true, "{lane}");
}

/// Main deleted comp4, a main component in the lane's workspace (not on the lane). Legacy skips it ("merge skipped -
/// soft-removed"): `.bitmap` and the files stay. bitx removes its files and leaves `.bitmap` marking it locally
/// soft-removed at main's previous head: status keeps reporting a deletion "the next snap records", which `snap`
/// never records ("nothing to snap").
#[test]
fn main_deleting_a_non_lane_component_leaves_no_pending_soft_removal() {
    let (h, _m) = lane_then_main(
        |h| h.write("comp3/index.js", &c3("lane", "base")),
        |m| {
            m.bit(&format!("delete {R}/comp4 --silent"));
        },
    );
    h.bit(&format!("lane merge {R}/main -x"));
    let out = h.bit("snap -m after");
    let s = h.status();
    assert_eq!(len(&s["locallySoftRemoved"]), 0, "after the merge and `snap` ({out}): {s}");
}

// ------------------------------------------------------------------------------------------------------------------
// bare scope: `_merge-lane main <lane> --json --push` (Bit Cloud's "update lane")

/// Main deleted comp3, which the lane changed. Legacy's mergeFromScope merges it (the remove aspect's data is
/// calculated again with the aspect loaded) and merge-snaps it removed. bitx refuses the whole update: "the data of
/// these aspects changed on both sides … teambit.component/remove: missing in current" - though only main changed it.
#[test]
fn scope_update_lane_when_main_deleted_a_component_the_lane_changed() {
    let (h, _m) = lane_then_main(
        |h| h.write("comp3/index.js", &c3("lane", "base")),
        |m| {
            m.bit(&format!("delete {R}/comp3 --silent"));
        },
    );
    let lane_head = head_of_lane(&h, "dev", "comp3");
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let entry = remote_lane_entry(&h, &h.root.join(R), "comp3");
    assert_ne!(entry["head"], lane_head.as_str(), "comp3 not merged: {out}");
}

/// Main set a component-level dependency (`deps set comp3 lodash@4.17.21`) on comp3, which the lane changed in other
/// lines. The merge snap a workspace makes (legacy and bitx alike) has `overrides.dependencies.lodash`; the one
/// bitx's `_merge-lane` makes from a bare scope doesn't, so every workspace importing the updated lane sees comp3
/// modified (legacy: "Overrides Dependencies + lodash@4.17.21"; bitx: "dependency updates · policy/overrides").
#[test]
fn scope_update_lane_keeps_the_overrides_of_a_policy_main_set() {
    let (h, _m) = lane_then_main(
        |h| h.write("comp3/index.js", &c3("lane", "base")),
        |m| {
            m.bit(&format!("deps set {R}/comp3 lodash@4.17.21"));
        },
    );
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let remote = h.root.join(R);
    let merged = remote_lane_entry(&h, &remote, "comp3")["head"].as_str().unwrap().to_string();
    let v = json_in(&h, &remote, &["cat-object", &merged, "--scope", &remote.display().to_string()]);
    assert_eq!(len(&v["parents"]), 2, "a merge snap: {v}");
    assert_eq!(v["overrides"]["dependencies"]["lodash"], "4.17.21", "{v}");
    // a fresh workspace importing the updated lane sees comp3 clean
    let f = fresh(&h, "fresh");
    sw(&f, &format!("lane import {R}/dev -x"));
    let s = f.status();
    assert_eq!(len(&s["modifiedComponents"]) + len(&s["dependencyUpdateComponents"]), 0, "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// a lane with hidden updateDependents (Ripple's "snap updates" cascade) when main moves

/// legacy e2e's `snapFromScope({updateDependents: true})` result, as update_dependents_cascade_reset_legacy.rs seeds
/// it: the remote Lane's `comp` entry moved from `components` to `updateDependents` (and in its LaneHistory).
const SEED_PY: &str = r#"
import sys, os, zlib, json
scope, lane_name, comp = sys.argv[1], sys.argv[2], sys.argv[3]
objs = os.path.join(scope, 'objects')
def read(p):
    b = zlib.decompress(open(p, 'rb').read())
    i = b.index(b'\0')
    return b[:i].decode().split(' '), json.loads(b[i+1:].decode())
def write(p, kind, h, body):
    s = json.dumps(body, separators=(',', ':'))
    open(p, 'wb').write(zlib.compress(('%s %s %d\0' % (kind, h, len(s)) + s).encode()))
done = 0
for d in os.listdir(objs):
    for f in os.listdir(os.path.join(objs, d)):
        p = os.path.join(objs, d, f)
        try:
            head, body = read(p)
        except Exception:
            continue
        if head[0] == 'Lane' and body.get('name') == lane_name:
            moved = [c for c in body['components'] if c['id']['name'] == comp]
            assert len(moved) == 1, body
            body['components'] = [c for c in body['components'] if c['id']['name'] != comp]
            c = moved[0]
            body['updateDependents'] = body.get('updateDependents', []) + ['%s/%s@%s' % (c['id']['scope'], c['id']['name'], c['head'])]
            write(p, head[0], head[1], body)
            done += 1
        elif head[0] == 'LaneHistory' and body.get('name') == lane_name:
            for e in body['history'].values():
                ud = [s for s in e.get('components', []) if s.split('@')[0].split('/')[-1] == comp]
                e['components'] = [s for s in e.get('components', []) if s not in ud]
                e['updateDependents'] = e.get('updateDependents', []) + ud
            write(p, head[0], head[1], body)
assert done == 1, 'lane %s not found in %s' % (lane_name, scope)
"#;

fn seed_update_dependent(h: &Helper, lane: &str, comp: &str) {
    let out = python().arg("-I").arg("-c").arg(SEED_PY).arg(h.root.join(R)).arg(lane).arg(comp).output().unwrap();
    assert!(out.status.success(), "seeding updateDependents failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn hidden_head(lane: &Value, name: &str) -> String {
    lane["updateDependents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .find(|u| u.split('@').next().is_some_and(|id| id.ends_with(&format!("/{name}"))))
        .and_then(|u| u.split('@').nth(1))
        .unwrap_or_else(|| panic!("{name} not in updateDependents: {lane}"))
        .to_string()
}

/// main: comp1 -> comp2 (snapped, exported). Lane dev: `components: [comp2]` (changed), `updateDependents: [comp1]`
/// (re-snapped against the lane's comp2, as the cascade does). Then main changes comp1's file. Returns (the main
/// workspace, a workspace that imported the lane, comp1's hidden head, comp1's head on main).
fn hidden_dependent_and_main_moved() -> (Helper, Helper, String, String) {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("snap -m main-1");
    h.bit("export");
    let l = h.another_workspace("ws-lane", R);
    l.bit(&format!("import {R}/comp2 -x"));
    sw(&l, "lane create dev");
    l.write(&format!("{R}/comp2/index.js"), "module.exports = () => 'comp2-lane';\n");
    l.bit("snap -m lane-1");
    sw(&l, "export");
    let s = h.another_workspace("ws-seed", R);
    sw(&s, &format!("lane import {R}/dev -x"));
    s.bit(&format!("import {R}/comp1 -x"));
    s.bit("link");
    s.bit("snap comp1 --unmodified -m initial-update-dependent");
    sw(&s, "export");
    seed_update_dependent(&h, "dev", "comp1");
    let hidden = hidden_head(&h.json(&format!("cat-lane dev --scope {}", h.root.join(R).display())), "comp1");
    // main moves the hidden dependent
    h.write("comp1/index.js", "const comp2 = require('@remote-scope/comp2');\n\nmodule.exports = () => `comp1-main and ${comp2()}`;\n");
    h.bit("snap -m main-2");
    h.bit("export");
    let main_head = head(&h, &format!("{R}/comp1"));
    let c = h.another_workspace("ws-consumer", R);
    sw(&c, &format!("lane import {R}/dev -x"));
    (h, c, hidden, main_head)
}

/// Legacy (2.3.x `mergeLaneByCLI`: "hidden lane updateDependents must participate in every merge"): `lane merge
/// main` merge-snaps the hidden comp1 (parents: its hidden head and main's head; comp2 stays the lane's), keeps it
/// hidden, and `export` pushes it. bitx leaves comp1 on its old main base, so the lane can't be merged into main
/// afterwards ("the following components diverged: comp1").
#[test]
fn merging_main_updates_the_lanes_hidden_dependents() {
    let (h, c, hidden, main_head) = hidden_dependent_and_main_moved();
    sw(&c, &format!("lane merge {R}/main -x"));
    let lane = c.json("cat-lane dev");
    let merged = hidden_head(&lane, "comp1");
    assert_ne!(merged, hidden, "comp1's hidden entry wasn't merged: {lane}");
    assert_eq!(parents(&object(&c, &merged)), [hidden, main_head]);
    sw(&c, "export");
    let b = bare(&h, "bare-merge-back");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", &format!("{R}/dev"), "--json"]);
    assert!(ok, "the lane merges into main after the update: {out}{err}");
}

/// The same from a bare scope: `_merge-lane main <lane> --push` (legacy's bare-scope counterpart sets
/// `shouldIncludeUpdateDependents`, per legacy's own comment in mergeLaneByCLI). bitx includes updateDependents only
/// when merging into main, so the update leaves comp1 behind and the change request can't be merged.
#[test]
fn scope_update_lane_updates_the_lanes_hidden_dependents() {
    let (h, _c, hidden, main_head) = hidden_dependent_and_main_moved();
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let remote = h.root.join(R);
    let lane = json_in(&h, &remote, &["cat-lane", "dev", "--scope", &remote.display().to_string()]);
    let merged = hidden_head(&lane, "comp1");
    assert_ne!(merged, hidden, "comp1's hidden entry wasn't merged: {out}");
    let v = json_in(&h, &remote, &["cat-object", &merged, "--scope", &remote.display().to_string()]);
    assert_eq!(parents(&v), [hidden, main_head]);
    let b2 = bare(&h, "bare-merge-back");
    let (ok, out, err) = run_in(&h, &b2, &["_merge-lane", &format!("{R}/dev"), "--json"]);
    assert!(ok, "the lane merges into main after the update: {out}{err}");
}

// ------------------------------------------------------------------------------------------------------------------
// after the update: other workspaces of the lane, a second update, merging back, reset

fn bitmap_has(h: &Helper, name: &str) -> bool {
    bitmap_components(h).iter().any(|k| k.ends_with(&format!("/{name}")) || k == name)
}

/// P1: a second workspace on lane dev (comp3 at the lane's head) after the deletion merge snap is exported: `checkout
/// head` should bring the deletion (comp3 leaves the workspace / its lane head moves to the merge snap).
#[test]
fn another_workspace_checkout_head_takes_the_deletion_merge() {
    let (h, m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    let _ = m;
    let c = fresh(&h, "consumer");
    sw(&c, &format!("lane import {R}/dev -x"));
    assert!(bitmap_has(&c, "comp3"));
    h.bit(&format!("lane merge {R}/main -x"));
    let merged = head_of_lane(&h, "dev", "comp3");
    sw(&h, "export");
    let r = c.run("checkout head -x");
    eprintln!("P1 checkout head: ok={} {}", r.ok, r.out);
    let lane: Value = c.json("cat-lane dev");
    eprintln!("P1 consumer lane: {lane}");
    eprintln!("P1 consumer status: {}", c.status());
    let entry = lane["components"].as_array().unwrap().iter().find(|e| e["id"]["name"] == "comp3").cloned();
    assert!(!bitmap_has(&c, "comp3") || entry.as_ref().is_some_and(|e| e["head"] == merged.as_str()), "P1: consumer kept comp3 at its old lane head after checkout head: {lane}");
}

/// P1b: a fresh `lane import` after the export: comp3's deletion snap must be local (it's the lane's head).
#[test]
fn lane_import_after_the_deletion_merge_and_updating_again() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    h.bit(&format!("lane merge {R}/main -x"));
    let merged = head_of_lane(&h, "dev", "comp3");
    sw(&h, "export");
    let f = fresh(&h, "fresh");
    sw(&f, &format!("lane import {R}/dev -x"));
    eprintln!("P1b fresh status: {}", f.status());
    eprintln!("P1b has merged obj: {}", has_object(&f, &merged));
    // updating again from main: nothing to do, must succeed
    let r = f.run(&format!("lane merge {R}/main -x"));
    eprintln!("P1b lane merge main again: ok={} {}", r.ok, r.out);
    assert!(r.ok, "P1b: {}", r.out);
}

/// P2: lane dev2 forked from dev (comp3 on it). dev takes main's deletion (merge snap, isDeleted) and exports. dev2
/// merging dev should take the deletion (legacy: comp3 is on the current lane, the other side's head is removed).
#[test]
fn a_forked_lane_merging_the_lane_takes_the_deletion() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    let c = fresh(&h, "consumer");
    sw(&c, &format!("lane import {R}/dev -x"));
    sw(&c, "lane create dev2");
    c.write(&format!("{R}/comp4/index.js"), "module.exports = () => 'comp4-dev2';\n");
    let _ = c.run("snap -m dev2 --unmodified");
    sw(&c, "export");
    h.bit(&format!("lane merge {R}/main -x"));
    sw(&h, "export");
    let r = c.run(&format!("lane merge {R}/dev -x"));
    eprintln!("P2 lane merge dev into dev2: ok={} {}", r.ok, r.out);
    let lane: Value = c.json("cat-lane dev2");
    eprintln!("P2 dev2: {lane}");
    assert!(!bitmap_has(&c, "comp3"), "P2: dev's deletion of comp3 didn't come into dev2: {lane}\n{}", r.out);
}

/// P3: the scope update made the deletion merge snap; the lane's own workspace then runs `checkout head`.
#[test]
fn scope_update_then_the_lanes_workspace_checkout_head() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let entry = remote_lane_entry(&h, &h.root.join(R), "comp3");
    eprintln!("P3 remote entry: {entry}");
    let r = h.run("checkout head -x");
    eprintln!("P3 checkout head: ok={} {}", r.ok, r.out);
    let lane: Value = h.json("cat-lane dev");
    eprintln!("P3 ws lane: {lane}");
    eprintln!("P3 status: {}", h.status());
    let local = lane["components"].as_array().unwrap().iter().find(|e| e["id"]["name"] == "comp3").cloned();
    assert!(!bitmap_has(&h, "comp3") || local.is_some_and(|l| l["head"] == entry["head"]), "P3: the workspace kept comp3 at the lane's old head");
}

/// P4: after the scope update made the deletion merge snap, the lane merges into main from another bare scope, and a
/// second update from main succeeds.
#[test]
fn scope_update_twice_then_merge_back() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let b2 = bare(&h, "bare-update2");
    let (ok2, out2, err2) = run_in(&h, &b2, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    eprintln!("P4 second update: ok={ok2} {out2}{err2}");
    let b3 = bare(&h, "bare-back");
    let (ok3, out3, err3) = run_in(&h, &b3, &["_merge-lane", &format!("{R}/dev"), "--json"]);
    eprintln!("P4 merge back: ok={ok3} {out3}{err3}");
    assert!(ok2 && ok3, "P4");
}

/// P5: `reset` after `lane merge main` merged a hidden updateDependent: the hidden merge snap (never exported) should
/// be undone with the workspace's merge snaps, or at least the lane must still export.
#[test]
fn reset_undoes_the_hidden_merge_snap() {
    let (_h, c, hidden, _main_head) = hidden_dependent_and_main_moved();
    sw(&c, &format!("lane merge {R}/main -x"));
    let after = hidden_head(&c.json("cat-lane dev"), "comp1");
    eprintln!("P5 hidden {hidden} -> {after}");
    let r = c.run("reset --all");
    eprintln!("P5 reset: ok={} {}", r.ok, r.out);
    let lane = c.json("cat-lane dev");
    let now = hidden_head(&lane, "comp1");
    eprintln!("P5 after reset hidden: {now}; lane {lane}");
    assert_eq!(now, hidden, "P5: reset left the hidden merge snap on the lane");
}

/// P3b: after the scope update (comp3 merge-snapped deleted, isDeleted), the lane's workspace, not updated, edits
/// comp3 and snaps: export is refused (the remote moved), and `import` + `merge` (as for any remote snap) lets it export.
#[test]
fn edit_after_scope_update_then_merge_and_export() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |m| {
        m.bit(&format!("delete {R}/comp3 --silent"));
    });
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    assert!(ok, "{out}{err}");
    let r0 = h.run("export");
    eprintln!("P3b export (staged comp3 shown): ok={} {}", r0.ok, r0.out);
    eprintln!("P3b remote entry after that export: {}", remote_lane_entry(&h, &h.root.join(R), "comp3"));
    h.write("comp3/index.js", &c3("lane2", "base"));
    let r1 = h.run("snap -m lane-2");
    eprintln!("P3b snap: ok={} {}", r1.ok, r1.out);
    let r2 = h.run("export");
    eprintln!("P3b export: ok={} {}", r2.ok, r2.out);
    let r3 = h.run("import");
    eprintln!("P3b import: ok={} {}", r3.ok, r3.out);
    let r4 = h.run(&format!("merge {R}/comp3"));
    eprintln!("P3b merge: ok={} {}", r4.ok, r4.out);
    eprintln!("P3b status: {}", h.status());
    let r5 = h.run("export");
    eprintln!("P3b export 2: ok={} {}", r5.ok, r5.out);
    eprintln!("P3b remote entry: {}", remote_lane_entry(&h, &h.root.join(R), "comp3"));
    assert!(r2.ok || r5.ok, "P3b: the lane's workspace can't export comp3 any more");
}

/// P6: the hidden updateDependent comp1 imported into the workspace (as the conflict message advises), then `lane
/// merge main`: is comp1 merged once (by the workspace) or by both the hidden merge and the workspace? The hidden
/// merge leaves it to the workspace. The workspace's merge snap has main's head as its only parent (the import put
/// comp1 at main's head, not its hidden head): the same with beta.7, before the hidden merge existed.
#[test]
#[ignore = "pre-existing (beta.7 too): importing a hidden updateDependent puts it at main's head, so its merge snap drops the hidden head"]
fn hidden_dependent_imported_then_merge_main() {
    let (_h, c, hidden, main_head) = hidden_dependent_and_main_moved();
    let r = c.run(&format!("import {R}/comp1 -x"));
    eprintln!("P6 import comp1: ok={} {}", r.ok, r.out);
    eprintln!("P6 lane before: {}", c.json("cat-lane dev"));
    eprintln!("P6 bitmap: {:?}", bitmap_components(&c));
    let r = c.run(&format!("lane merge {R}/main -x --ignore-config-changes"));
    eprintln!("P6 merge: ok={} {}", r.ok, r.out);
    let lane = c.json("cat-lane dev");
    eprintln!("P6 lane after: {lane}");
    let head1 = lane["components"].as_array().unwrap().iter().find(|e| e["id"]["name"] == "comp1").and_then(|e| e["head"].as_str().map(String::from)).unwrap_or_else(|| hidden_head(&lane, "comp1"));
    let v = object(&c, &head1);
    eprintln!("P6 head obj msg={} parents={:?}", v["log"]["message"], v["parents"]);
    eprintln!("P6 log: {}", c.run(&format!("log {R}/comp1")).out);
    eprintln!("P6 comp1 head {head1} parents {:?} (hidden {hidden}, main {main_head})", parents(&v));
    for p in parents(&v) {
        if p != hidden && p != main_head {
            eprintln!("P6 parent {p} parents {:?} msg {}", parents(&object(&c, &p)), object(&c, &p)["log"]["message"]);
        }
    }
    assert_eq!(parents(&v), [hidden, main_head], "P6: comp1 merged twice");
}

/// The lane and main set the same component-level dependency to different versions (`deps set`): updating the lane
/// from a bare scope reports the configuration conflict (legacy's ConfigMerger: the dependency-resolver policy) and
/// doesn't snap - never the lane's override kept silently.
#[test]
fn scope_update_lane_reports_an_override_both_sides_changed() {
    let (h, _m) = lane_then_main(
        |h| {
            h.write("comp3/index.js", &c3("lane", "base"));
            h.bit("deps set comp3 lodash@4.17.20");
        },
        |m| {
            m.bit(&format!("deps set {R}/comp3 lodash@4.17.21"));
        },
    );
    let lane_head = head_of_lane(&h, "dev", "comp3");
    let b = bare(&h, "bare-update");
    let (ok, out, err) = run_in(&h, &b, &["_merge-lane", "main", &format!("{R}/dev"), "--json", "--push"]);
    let v: Value = serde_json::from_str(&out[out.find('{').unwrap_or(0)..]).unwrap_or(Value::Null);
    let conflicts = v["conflicts"].as_array().cloned().unwrap_or_default();
    assert!(!ok || !conflicts.is_empty(), "the conflicting override isn't reported: {out}{err}");
    if ok {
        assert!(conflicts.iter().any(|c| c["config"] == true || c["id"].as_str().is_some_and(|i| i.contains("comp3"))), "{out}");
    }
    assert_eq!(remote_lane_entry(&h, &h.root.join(R), "comp3")["head"], lane_head.as_str(), "not snapped: {out}");
}

/// `lane merge main --no-snap` doesn't merge the hidden updateDependents (only a snap can): it lists comp1 as skipped,
/// saying the lane can't be merged into main until it's merged, and leaves its hidden head.
#[test]
fn merging_main_without_snapping_lists_the_hidden_dependents_left_behind() {
    let (_h, c, hidden, _main_head) = hidden_dependent_and_main_moved();
    let out = c.bit(&format!("lane merge {R}/main -x --no-snap"));
    assert!(out.contains("comp1") && out.contains("can't be merged into main until it is"), "{out}");
    assert_eq!(hidden_head(&c.json("cat-lane dev"), "comp1"), hidden);
}

/// A deletion snapped on a lane (`delete --lane`, then `snap`): its lane entry is `isDeleted`, as Bit marks every
/// removed head (Lane.addComponent), and the exported lane has it too.
#[test]
fn a_deletion_snapped_on_the_lane_is_marked_is_deleted() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |_m| {});
    assert_eq!(remote_lane_entry(&h, &h.root.join(R), "comp3").get("isDeleted").and_then(|d| d.as_bool()), None);
    h.bit("delete comp3 --silent --lane");
    h.bit("snap -m deleted");
    let entry = |l: &Value| l["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == "comp3").cloned().unwrap_or_else(|| panic!("comp3 not on dev: {l}"));
    assert_eq!(entry(&h.json("cat-lane dev"))["isDeleted"], true);
    h.bit("export");
    assert_eq!(remote_lane_entry(&h, &h.root.join(R), "comp3")["isDeleted"], true);
}

/// `lane merge main` (hidden comp1 merge-snapped to M), then comp2 changed and snapped (cascading comp1 to C on M),
/// then `reset --head --all`: only the last snap is undone - comp1 goes back to M, not to its pre-merge head. A second
/// `reset --head --all` undoes the merge snap (comp1's last snap now).
#[test]
fn reset_head_after_merge_and_another_snap_keeps_the_merge() {
    let (_h, c, hidden, _main_head) = hidden_dependent_and_main_moved();
    sw(&c, &format!("lane merge {R}/main -x"));
    let m = hidden_head(&c.json("cat-lane dev"), "comp1");
    c.write(&format!("{R}/comp2/index.js"), "module.exports = () => 'comp2-lane-2';\n");
    c.bit("snap -m lane-2");
    let after_snap = hidden_head(&c.json("cat-lane dev"), "comp1");
    eprintln!("R1 hidden {hidden} merged {m} after snap {after_snap}");
    let r = c.run("reset --head --all");
    eprintln!("R1 reset --head: ok={} {}", r.ok, r.out);
    let now = hidden_head(&c.json("cat-lane dev"), "comp1");
    eprintln!("R1 now {now}");
    assert_eq!(now, m, "R1: reset --head took comp1 back past the merge (pre-merge head {hidden})");
    let r = c.run("reset --head --all");
    assert!(r.ok, "{}", r.out);
    assert_eq!(hidden_head(&c.json("cat-lane dev"), "comp1"), hidden);
}

/// `lane merge main` then `reset <comp2>` (a pattern that doesn't match the hidden comp1): comp1's merge snap stays.
#[test]
fn reset_of_another_component_keeps_the_hidden_merge() {
    let (_h, c, hidden, _main_head) = hidden_dependent_and_main_moved();
    let comp2_before = head_of_lane(&c, "dev", "comp2");
    sw(&c, &format!("lane merge {R}/main -x"));
    let m = hidden_head(&c.json("cat-lane dev"), "comp1");
    let comp2_after = head_of_lane(&c, "dev", "comp2");
    let r = c.run(&format!("reset {R}/comp2"));
    eprintln!("R2 comp2 {comp2_before} -> {comp2_after}; reset: ok={} {}", r.ok, r.out);
    let now = hidden_head(&c.json("cat-lane dev"), "comp1");
    eprintln!("R2 comp1 hidden {hidden} merged {m} now {now}; comp2 now {}", head_of_lane(&c, "dev", "comp2"));
    assert_eq!(now, m);
}

/// The hidden merge snap is recorded for its lane: another lane exported meanwhile doesn't forget it, so back on the
/// lane `reset --all` still undoes it.
#[test]
fn another_lanes_export_keeps_the_hidden_merge_snap_local() {
    let (_h, c, hidden, _main_head) = hidden_dependent_and_main_moved();
    sw(&c, &format!("lane merge {R}/main -x"));
    let m = hidden_head(&c.json("cat-lane dev"), "comp1");
    assert_ne!(m, hidden);
    let staged = c.read(".bit/staged-cascades.json");
    assert!(staged.contains(&format!("\"{R}/dev\"")), "{staged}");
    sw(&c, "switch main");
    sw(&c, "lane create other");
    c.write(&format!("{R}/comp2/index.js"), "module.exports = () => 'comp2-other';\n");
    c.bit("snap -m other");
    sw(&c, "export");
    let staged = c.read(".bit/staged-cascades.json");
    assert!(staged.contains(&m), "dev's hidden merge snap forgotten by other's export: {staged}");
    sw(&c, &format!("switch {R}/dev"));
    let r = c.run("reset --all");
    assert!(r.ok, "{}", r.out);
    assert_eq!(hidden_head(&c.json("cat-lane dev"), "comp1"), hidden);
}

/// A deletion snapped on the lane, exported (isDeleted), then recovered and snapped: the flag is cleared, and a fresh
/// `lane import` brings the component.
#[test]
fn recover_clears_is_deleted() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("lane", "base")), |_m| {});
    h.bit("delete comp3 --silent --lane");
    h.bit("snap -m deleted");
    h.bit("export");
    let r = h.run(&format!("recover {R}/comp3"));
    eprintln!("R4 recover: ok={} {}", r.ok, r.out);
    let r = h.run("snap -m recovered --unmodified");
    eprintln!("R4 snap: ok={} {}", r.ok, r.out);
    h.bit("export");
    let e = remote_lane_entry(&h, &h.root.join(R), "comp3");
    eprintln!("R4 remote entry {e}");
    assert!(e.get("isDeleted").is_none(), "R4: {e}");
    let f = fresh(&h, "fresh");
    sw(&f, &format!("lane import {R}/dev -x"));
    assert!(bitmap_has(&f, "comp3"), "R4: recovered comp3 not imported");
}
