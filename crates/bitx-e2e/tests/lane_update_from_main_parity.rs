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
