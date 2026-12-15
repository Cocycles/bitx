//! Merging a lane to main when a component pins a non-head (squashed-out) snap of its dependency
//! (e2e/harmony/lanes/merge-lane-to-main-stale-dep-ref.e2e.ts). The squash drops intermediate snaps; when comp1's head
//! still pins comp2@snapA while comp2 advanced to snapB, snapA lives only on the lane scope (a lean lane hosted in its
//! own scope). The merge must import it from the lane scope so the export to the home scope ships it (the remote's
//! dependency-integrity check would otherwise fail); a cross-scope pin is skipped by that check, stays only on the
//! lane scope, and consumers tolerate it missing. Assertions are on state: objects present or absent
//! (`cat-object [--scope <dir>]`), `status --json`, exit codes. Cases whose scenario hits a bitx bug or a missing flag
//! are kept with `#[ignore = "bitx …: …"]`.
//!
//! Translation notes:
//! - Every scope is a bare scope directory (`bitx init --bare`); legacy's `addRemoteScope(a, b)` (scope b knows scope
//!   a) is written into b's scope.json `remotes` as `file://` (`wire`); `addRemoteScope(a)` connects the workspace.
//! - `snapComponentWithoutBuild('comp2', '--skip-auto-snap')`: bitx's `snap` has no `--skip-auto-snap` (it always
//!   auto-snaps workspace dependents). The same lane state (comp2 advances, comp1 keeps pinning comp2@snapA) is made
//!   by taking comp1's entry out of `.bitmap` for that one snap (comp1 stays on the lane; the workspace just doesn't
//!   see it as a dependent) and putting it back right after (`snap_skip_auto_snap`); the flag is pinned by `snap_accepts_skip_auto_snap`.
//! - `setScope(anotherRemote, 'comp2')` + `linkAndRewire()`: bitx has no `scope set`; comp2 is added with
//!   `add comp2 --scope <another>` and comp1 requires `@<another>/comp2` directly (what the rewire writes).
//! - `populateComponents(2)` is `populate_in(<remote>, 2)`; `mergeLaneWithoutBuild('<lane-scope>/dev', …)` is
//!   `lane merge <lane-scope>/dev …` (squashed into main by default, as in legacy).
//! - "should not throw" / "should throw" are exit codes; "output has 'successfully'" is a successful exit; "soft-fail
//!   as missing" (an exit-0 import reporting missing components) is a successful exit with the object still absent.
//! - `import … --dependencies`: bitx's `import` has no `--dependencies`; the case is kept, ignored. The case after it
//!   (explicit import of the pinned version) runs without that step.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const ANOTHER: &str = "another-remote";
const LANE_SCOPE: &str = "lane-scope";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`), matched by sub-command only.
fn settle() {
    settle_all();
}

/// `bit <line>`, then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope `b` knows the scope `a` (its scope.json `remotes`).
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `getHeadOfLane(lane, comp)`: the head of `comp` in the local lane object.
fn head_of_lane(h: &Helper, lane: &str, comp: &str) -> String {
    let l = h.json(&format!("cat-lane {lane}"));
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == comp)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{comp} not on lane {lane}: {l}"))
        .to_string()
}

/// The `.bitmap` key of the component named `name`.
fn bitmap_key(h: &Helper, name: &str) -> String {
    let bm = h.bitmap();
    bm.as_object()
        .unwrap()
        .keys()
        .find(|k| k.rsplit('/').next() == Some(name))
        .cloned()
        .unwrap_or_else(|| panic!("{name} not in .bitmap: {bm}"))
}

fn write_bitmap(h: &Helper, bm: &Value) {
    h.write(".bitmap", &serde_json::to_string_pretty(bm).unwrap());
}

/// `snap <comp> --skip-auto-snap`: `skipped` is out of `.bitmap` for the snap (so it isn't auto-snapped as a
/// dependent), then its entry is put back.
fn snap_skip_auto_snap(h: &Helper, comp: &str, skipped: &str) {
    let key = bitmap_key(h, skipped);
    let mut bm = h.bitmap();
    let entry = bm.as_object_mut().unwrap().remove(&key).unwrap();
    write_bitmap(h, &bm);
    h.bit(&format!("snap {comp}"));
    let mut bm = h.bitmap();
    bm.as_object_mut().unwrap().insert(key, entry);
    write_bitmap(h, &bm);
}

/// (setup sanity) the lane's comp1 still pins comp2@`snap_a` while comp2's head moved on.
fn assert_stale_pin(h: &Helper, snap_a: &str) {
    assert_ne!(
        head_of_lane(h, "dev", "comp2"),
        snap_a,
        "comp2 didn't advance"
    );
    let c1 = head_of_lane(h, "dev", "comp1");
    let v = h.json(&format!("cat-component {}@{c1}", bitmap_id(h, "comp1")));
    let dep = v["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"]["name"] == "comp2")
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(
        dep["id"]["version"], snap_a,
        "comp1 doesn't pin comp2@snapA"
    );
}

/// `scope/name` of the workspace component named `name`.
fn bitmap_id(h: &Helper, name: &str) -> String {
    let e = h.bitmap()[bitmap_key(h, name)].clone();
    format!(
        "{}/{}",
        e["scope"].as_str().unwrap(),
        e["name"].as_str().unwrap()
    )
}

/// `setupLaneWithStaleRef()`: a lean lane (in its own scope) where comp1 pins comp2@snapA while comp2 advanced to
/// snapB. comp2 gets real file changes on each snap. Returns comp2@snapA.
fn setup_lane_with_stale_ref(h: &Helper) -> String {
    h.populate_in(R, 2); // comp1 depends on comp2
    h.bit("tag");
    sw(h, "export");

    h.remote(LANE_SCOPE);
    sw(h, "lane create dev");
    h.bit(&format!("lane change-scope {LANE_SCOPE}"));

    h.write("comp2/index.js", "module.exports = () => 'comp2 snapA';");
    h.bit("snap --unmodified"); // comp1 pins comp2@snapA
    let comp2_snap_a = head_of_lane(h, "dev", "comp2");
    sw(h, "export");

    // comp2 advances to snapB without auto-snapping comp1, so comp1 keeps pinning comp2@snapA
    h.write("comp2/index.js", "module.exports = () => 'comp2 snapB';");
    snap_skip_auto_snap(h, "comp2", "comp1");
    sw(h, "export");
    assert_stale_pin(h, &comp2_snap_a);
    comp2_snap_a
}

// ---------------------------------------------------------------- cross-scope pin

struct CrossScope {
    h: Helper,
    comp2_snap_a: String,
}

/// merge lane to main … › the stale pinned dependency lives in another scope (cross-scope pin) (the `before`).
fn cross_scope() -> CrossScope {
    let h = Helper::with_remote(R);
    h.remote(ANOTHER);
    wire(&h, ANOTHER, R);
    wire(&h, R, ANOTHER);
    // populateComponents(2, false, '', false) + setScope(another, 'comp2') + linkAndRewire(): comp1 (remote) -> comp2 (another)
    h.write("comp1/index.js", &format!("const comp2 = require('@{ANOTHER}/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();"));
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit(&format!("add comp2 --scope {ANOTHER}"));
    h.bit("link");
    h.bit("tag");
    sw(&h, "export");

    h.remote(LANE_SCOPE);
    wire(&h, LANE_SCOPE, R);
    wire(&h, LANE_SCOPE, ANOTHER);
    sw(&h, "lane create dev");
    h.bit(&format!("lane change-scope {LANE_SCOPE}"));

    h.write("comp2/index.js", "module.exports = () => 'comp2 snapA';");
    h.bit("snap --unmodified"); // comp1 pins comp2@snapA
    let comp2_snap_a = head_of_lane(&h, "dev", "comp2");
    sw(&h, "export");

    h.write("comp2/index.js", "module.exports = () => 'comp2 snapB';");
    snap_skip_auto_snap(&h, "comp2", "comp1");
    sw(&h, "export");
    assert_stale_pin(&h, &comp2_snap_a);

    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {LANE_SCOPE}/dev -x"));
    CrossScope { h, comp2_snap_a }
}

/// merge lane to main … › cross-scope pin › the export should succeed — the remote integrity check skips cross-scope
/// deps; the stale snap should not exist on the dependency home scope, only on the lane scope
#[test]
fn cross_scope_pin_export_succeeds_and_snap_stays_on_lane_scope() {
    let s = cross_scope();
    sw(&s.h, "export");
    let another = s.h.root.join(ANOTHER);
    s.h.fails(&format!(
        "cat-object {} --scope {}",
        s.comp2_snap_a,
        another.display()
    ));
    // (setup sanity, not in legacy) it's on the lane scope
    s.h.bit(&format!(
        "cat-object {} --scope {}",
        s.comp2_snap_a,
        s.h.root.join(LANE_SCOPE).display()
    ));
}

/// A fresh workspace connected to the remote and the other remote, not the lane scope (consumers of the component
/// after the merge don't know the lane it was developed on).
fn fresh_consumer(s: &CrossScope) -> Helper {
    sw(&s.h, "export");
    let w = s.h.another_workspace("ws-consumer", R);
    let p = w.ws.join(".bit").join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"].as_object_mut().unwrap().remove(LANE_SCOPE);
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    w
}

/// merge lane to main … › cross-scope pin › importing the dependent component later from a fresh workspace › bit
/// import of the dependent should work — the missing pinned dep version is tolerated; bit status should not report
/// invalid components
#[test]
fn cross_scope_pin_fresh_import_and_status() {
    let s = cross_scope();
    let w = fresh_consumer(&s);
    sw(&w, &format!("import {R}/comp1 -x"));
    let st = w.status();
    assert_eq!(
        st["invalidComponents"].as_array().map(|a| a.len()),
        Some(0),
        "{st}"
    );
}

/// merge lane to main … › cross-scope pin › importing the dependent component later from a fresh workspace › bit
/// import --dependencies should work — the missing pinned dep version is skipped silently
#[test]
fn cross_scope_pin_import_with_dependencies() {
    let s = cross_scope();
    let w = fresh_consumer(&s);
    sw(&w, &format!("import {R}/comp1 -x"));
    w.status();
    sw(
        &w,
        &format!("import {R}/comp1 --dependencies --override -x"),
    );
}

/// merge lane to main … › cross-scope pin › importing the dependent component later from a fresh workspace ›
/// importing the pinned dep version explicitly should soft-fail as missing and not fetch it (run without the
/// preceding `import --dependencies` step, which bitx lacks)
#[test]
fn cross_scope_pin_explicit_import_of_pinned_version_soft_fails() {
    let s = cross_scope();
    let w = fresh_consumer(&s);
    sw(&w, &format!("import {R}/comp1 -x"));
    let r = w.run(&format!("import {ANOTHER}/comp2@{} -x", s.comp2_snap_a));
    settle();
    assert!(
        r.ok,
        "legacy's import reports the missing component without failing:\n{}",
        r.out
    );
    w.fails(&format!("cat-object {}", s.comp2_snap_a));
}

// ---------------------------------------------------------------- the snap is only on the lane scope

fn lane_scope_only() -> (Helper, Helper, String) {
    let h = Helper::with_remote(R);
    let comp2_snap_a = setup_lane_with_stale_ref(&h);
    // a fresh workspace that imports the lane leanly -> comp2@snapA is not present locally
    let w = h.another_workspace("ws-fresh", R);
    sw(&w, &format!("lane import {LANE_SCOPE}/dev -x"));
    (h, w, comp2_snap_a)
}

/// merge lane to main … › the referenced snap is only on the lane scope (fresh import; not local before the merge) ›
/// the referenced snap should not be present locally before the merge
#[test]
fn lane_scope_only_snap_not_local_before_merge() {
    let (_h, w, snap_a) = lane_scope_only();
    w.fails(&format!("cat-object {snap_a}"));
}

/// merge lane to main … › the referenced snap is only on the lane scope › the merge should import it from the lane
/// scope and the export should succeed. Legacy's export failing is the remote's dependency-integrity check; bitx's
/// file remote has none, so "the export succeeds" is checked as what that check guarantees: the home scope has
/// comp2@snapA, which main's comp1 pins, after the export (and the merge brought it in locally).
#[test]
fn lane_scope_only_merge_imports_snap_and_export_succeeds() {
    let (h, w, snap_a) = lane_scope_only();
    sw(&w, "switch main -x");
    sw(
        &w,
        &format!("lane merge {LANE_SCOPE}/dev --ignore-config-changes -x"),
    );
    w.bit(&format!("cat-object {snap_a}"));
    sw(&w, "export");
    h.bit(&format!(
        "cat-object {snap_a} --scope {}",
        h.root.join(R).display()
    ));
}

// ---------------------------------------------------------------- pinned: the flag the setup works around

/// (pin) legacy's `snap <id> --skip-auto-snap`, used by `setupLaneWithStaleRef` (worked around above): comp2 snaps
/// alone, comp1 (its dependent) keeps its version.
#[test]
fn snap_accepts_skip_auto_snap() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    let c1 = h.bitmap()[bitmap_key(&h, "comp1")]["version"].clone();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';");
    h.bit("snap comp2 --skip-auto-snap");
    assert_eq!(h.bitmap()[bitmap_key(&h, "comp1")]["version"], c1);
}
