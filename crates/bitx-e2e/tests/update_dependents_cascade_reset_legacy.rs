//! updateDependents cascade: reset, history and checkout (e2e/harmony/lanes/update-dependents-cascade-reset.e2e.ts).
//! A lane's `updateDependents` are the hidden entries Ripple CI cascades onto it (dependents of the lane's components,
//! re-snapped against the lane heads, kept out of `.bitmap`). When a workspace snaps a lane component, its hidden
//! dependents cascade along (new snaps sharing the batch); `bit reset` / `reset --head` revert the cascade with the
//! snap, a `fetch --lanes` before export must not clobber a pending local cascade, `lane history` records the hidden
//! entries separately from `components`, and `lane checkout <history-id>` never mutates the lane object.
//! Assertions are on state: the lane object (`cat-lane`, local and `--scope <remote dir>`), `cat-component`,
//! `lane history --json`, `status --json`, `.bitmap`. Cases whose scenario hits a bitx bug or a missing feature are
//! kept with `#[ignore = "bitx …: …"]`.
//!
//! Translation notes:
//! - The common state: main has comp1 -> comp2 -> comp3 (0.0.1); the remote lane `dev` has `components: [comp3]` and
//!   `updateDependents: [comp2]`.
//!   - Legacy snaps comp3 on the lane with `--skip-auto-snap --unmodified` in the first workspace. bitx's `snap` has no
//!     `--skip-auto-snap` (it always auto-snaps workspace dependents), so the lane snap of comp3 is made in a second
//!     workspace that has only comp3 imported, which produces the same remote lane (the missing flag is pinned in
//!     merge_lane_to_main_stale_dep_ref_legacy.rs `snap_accepts_skip_auto_snap`).
//!   - Legacy seeds the hidden entry with `helper.snapping.snapFromScope(bareScope, [comp2], {lane, updateDependents:
//!     true, push: true})`, an in-process call of `SnappingMain.snapFromScope` (what Ripple CI / bit.cloud runs; there
//!     is no CLI for it in legacy either, so bitx can't be expected to have one). Here the same objects are produced
//!     with bitx: a third workspace imports the lane and comp2 (main's 0.0.1) and snaps comp2 on the lane (a Version
//!     with parent comp2@0.0.1 and dependency comp3@<lane head>, exactly what the cascade-snap makes), exports, then
//!     the remote's Lane object is rewritten to move comp2 from `components` to `updateDependents` (and likewise in
//!     the remote's LaneHistory entries), as `snapFromScope({updateDependents: true})` would have stored it
//!     (`seed_update_dependent`, via `python3` for zlib).
//! - The seed's LaneHistory entries come from that rewrite, so scenario 14's "before the snap" cases check bitx's
//!   `lane history --json` reading (and importing) hidden entries, not how they were cascaded.
//! - `reInitWorkspace` + `addRemoteScope` is a fresh workspace of the case connected to the remote; `importLane('dev',
//!   '-x')` is `lane import <remote>/dev -x`; `importComponent('comp3')` is `import <remote>/comp3 -x`.
//! - `fetchAllLanes()` (`bit fetch --lanes`) is `lane fetch --all` (bitx has no top-level `fetch`).
//! - `resetAll()` is `reset --silent`; `resetAll('--head')` is `reset --head --silent`.
//! - `catLane('dev', remotePath)` is `cat-lane dev --scope <remote dir>`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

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

/// `catLane(lane)`: the local lane object.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    h.json(&format!("cat-lane {lane}"))
}

/// `catLane(lane, remotePath)`: the lane object in the remote scope.
fn cat_remote_lane(h: &Helper, lane: &str) -> Value {
    h.json(&format!(
        "cat-lane {lane} --scope {}",
        h.root.join(R).display()
    ))
}

/// `getHeadOfLane(lane, comp)`.
fn head_of(lane: &Value, comp: &str) -> String {
    lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == comp)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{comp} not on the lane: {lane}"))
        .to_string()
}

/// `lane.updateDependents` (strings `scope/name@hash`); a missing field is empty.
fn upd_deps(lane: &Value) -> Vec<String> {
    lane["updateDependents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            s.as_str()
                .unwrap_or_else(|| panic!("updateDependents entry not a string: {s}"))
                .to_string()
        })
        .collect()
}

/// `lane.updateDependents[0].split('@')[1]`.
fn first_upd_hash(lane: &Value) -> String {
    let u = upd_deps(lane);
    let first = u
        .first()
        .unwrap_or_else(|| panic!("no updateDependents on the lane: {lane}"));
    first
        .split('@')
        .nth(1)
        .unwrap_or_else(|| panic!("no version in {first}"))
        .to_string()
}

/// `laneHistoryParsed()`: `bit lane history --json`.
fn lane_history(h: &Helper) -> Vec<Value> {
    h.json("lane history")
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("lane history --json is not an array"))
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

/// Rewrite the remote's Lane object `lane` (and its LaneHistory) so that `comp` moves from `components` to
/// `updateDependents`: the state `snapFromScope({updateDependents: true, push: true})` leaves on the remote.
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
    let out = python()
        .arg("-I")
        .arg("-c")
        .arg(SEED_PY)
        .arg(h.root.join(R))
        .arg(lane)
        .arg(comp)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "seeding updateDependents failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The common starting state (`buildBaseRemoteState`). `h` owns the case; the consumer is a fresh workspace with the
/// lane imported and comp3 imported (`reInitWorkspace` + `importLane('dev', '-x')` + `importComponent('comp3')`).
struct Base {
    h: Helper,
    c: Helper,
    comp3_head_initial: String,
    comp2_initial: String,
}

fn base() -> Base {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    sw(&h, "export");

    // lane dev with comp3 only (legacy: snap comp3 --skip-auto-snap --unmodified on a new lane)
    let l = h.another_workspace("ws-lane", R);
    l.bit(&format!("import {R}/comp3 -x"));
    sw(&l, "lane create dev");
    l.bit("snap comp3 --unmodified");
    sw(&l, "export");
    let comp3_head_initial = head_of(&cat_lane(&l, "dev"), "comp3");

    // snapFromScope([comp2], {lane: dev, updateDependents: true, push: true})
    let s = h.another_workspace("ws-seed", R);
    sw(&s, &format!("lane import {R}/dev -x"));
    s.bit(&format!("import {R}/comp2 -x"));
    s.bit("snap comp2 --unmodified -m initial-update-dependent");
    sw(&s, "export");
    seed_update_dependent(&h, "dev", "comp2");

    let lane = cat_remote_lane(&h, "dev");
    assert_eq!(upd_deps(&lane).len(), 1, "seeded lane: {lane}");
    assert!(
        lane["components"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"]["name"] != "comp2"),
        "seeded lane: {lane}"
    );
    let comp2_initial = first_upd_hash(&lane);

    let c = h.another_workspace("ws-consumer", R);
    sw(&c, &format!("lane import {R}/dev -x"));
    c.bit(&format!("import {R}/comp3 -x"));
    Base {
        h,
        c,
        comp3_head_initial,
        comp2_initial,
    }
}

/// `.bitmap` has no comp2 entry (keyed by name, with or without its scope).
fn no_comp2_in_bitmap(h: &Helper) -> bool {
    h.bitmap()
        .as_object()
        .unwrap()
        .keys()
        .all(|k| k.rsplit('/').next() != Some("comp2"))
}

/// Modify comp3 (`comp3-<v>`) and snap everything (`snapAllComponentsWithoutBuild`).
fn modify_and_snap(c: &Helper, v: &str) {
    c.write(
        &format!("{R}/comp3/index.js"),
        &format!("module.exports = () => 'comp3-{v}';"),
    );
    c.bit("snap");
}

// ---------------------------------------------------------------- the seed itself (sanity)

/// (setup sanity) the seeded remote lane: comp3 under components, comp2 only under updateDependents, and `lane
/// updates` / `lane import` keep comp2 out of the workspace.
#[test]
fn seed_produces_hidden_update_dependent() {
    let b = base();
    let lane = cat_remote_lane(&b.h, "dev");
    assert_eq!(head_of(&lane, "comp3"), b.comp3_head_initial);
    let comp2 = b.h.json(&format!(
        "cat-component {R}/comp2@{} --scope {}",
        b.comp2_initial,
        b.h.root.join(R).display()
    ));
    let dep = comp2["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"]["name"] == "comp3")
        .cloned()
        .unwrap_or_else(|| panic!("{comp2}"));
    assert_eq!(dep["id"]["version"], b.comp3_head_initial.as_str());
    assert!(no_comp2_in_bitmap(&b.c), "comp2 in the consumer's .bitmap");
    let local = cat_lane(&b.c, "dev");
    assert_eq!(
        upd_deps(&local),
        vec![format!("{R}/comp2@{}", b.comp2_initial)],
        "local lane: {local}"
    );
}

// ---------------------------------------------------------------- scenario 7

struct S7 {
    b: Base,
    comp2_after_local_snap: String,
    comp3_head_after_local_snap: String,
}

fn scenario7() -> S7 {
    let b = base();
    modify_and_snap(&b.c, "v2");
    let lane = cat_lane(&b.c, "dev");
    let comp2_after_local_snap = first_upd_hash(&lane);
    let comp3_head_after_local_snap = head_of(&lane, "comp3");
    assert_ne!(
        comp2_after_local_snap, b.comp2_initial,
        "the snap didn't cascade comp2: {lane}"
    );
    sw(&b.c, "lane fetch --all");
    S7 {
        b,
        comp2_after_local_snap,
        comp3_head_after_local_snap,
    }
}

/// updateDependents cascade › scenario 7: local cascade survives a `bit fetch --lanes` before export › local
/// lane.updateDependents still points at the cascaded comp2 hash (not reverted to the remote version)
#[test]
fn s7_local_update_dependents_survive_fetch() {
    let s = scenario7();
    let local = cat_lane(&s.b.c, "dev");
    assert_eq!(upd_deps(&local).len(), 1);
    let comp2 = first_upd_hash(&local);
    assert_eq!(comp2, s.comp2_after_local_snap);
    assert_ne!(comp2, s.b.comp2_initial);
}

/// updateDependents cascade › scenario 7 › bit export still publishes the cascade to the remote afterward;
/// cascaded comp2 on the remote points at the new comp3 head
#[test]
fn s7_export_publishes_cascade() {
    let s = scenario7();
    sw(&s.b.c, "export");
    let remote = cat_remote_lane(&s.b.h, "dev");
    let comp2 = first_upd_hash(&remote);
    assert_eq!(comp2, s.comp2_after_local_snap);
    assert_ne!(comp2, s.b.comp2_initial);
    let ud = upd_deps(&remote)[0].clone();
    let v = s.b.h.json(&format!(
        "cat-component {ud} --scope {}",
        s.b.h.root.join(R).display()
    ));
    let dep = v["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"]["name"] == "comp3")
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(dep["id"]["version"], s.comp3_head_after_local_snap.as_str());
}

// ---------------------------------------------------------------- scenario 8

fn scenario8() -> (Base, Value) {
    let b = base();
    modify_and_snap(&b.c, "v2");
    let lane = cat_lane(&b.c, "dev");
    assert_ne!(
        first_upd_hash(&lane),
        b.comp2_initial,
        "the snap didn't cascade comp2: {lane}"
    );
    b.c.bit("reset --silent");
    let after = cat_lane(&b.c, "dev");
    (b, after)
}

/// updateDependents cascade › scenario 8: bit reset reverts the cascade, not just the direct snap › comp3 on the lane
/// should rewind to its pre-snap head; lane.updateDependents should revert to the pre-cascade comp2 hash
#[test]
fn s8_reset_reverts_snap_and_cascade() {
    let (b, after) = scenario8();
    assert_eq!(head_of(&after, "comp3"), b.comp3_head_initial);
    assert_eq!(upd_deps(&after).len(), 1);
    assert_eq!(first_upd_hash(&after), b.comp2_initial);
}

/// updateDependents cascade › scenario 8 › a subsequent export should leave the remote lane unchanged from its
/// pre-snap state
#[test]
fn s8_export_after_reset_leaves_remote_unchanged() {
    let (b, _) = scenario8();
    // legacy's export here has nothing to export and doesn't fail
    let _ = b.c.run("export");
    settle();
    let remote = cat_remote_lane(&b.h, "dev");
    assert_eq!(head_of(&remote, "comp3"), b.comp3_head_initial);
    assert_eq!(upd_deps(&remote).len(), 1);
    assert_eq!(first_upd_hash(&remote), b.comp2_initial);
}

// ---------------------------------------------------------------- scenario 9

struct S9 {
    b: Base,
    comp2_after_first: String,
    lane_after_reset_head: Value,
}

fn scenario9() -> S9 {
    let b = base();
    modify_and_snap(&b.c, "v2");
    let comp2_after_first = first_upd_hash(&cat_lane(&b.c, "dev"));
    assert_ne!(
        comp2_after_first, b.comp2_initial,
        "the first snap didn't cascade comp2"
    );
    modify_and_snap(&b.c, "v3");
    assert_ne!(
        first_upd_hash(&cat_lane(&b.c, "dev")),
        comp2_after_first,
        "the second snap didn't cascade comp2"
    );
    b.c.bit("reset --head --silent");
    let lane_after_reset_head = cat_lane(&b.c, "dev");
    S9 {
        b,
        comp2_after_first,
        lane_after_reset_head,
    }
}

/// updateDependents cascade › scenario 9: bit reset --head rewinds only the last snap › lane.updateDependents should
/// point at the FIRST-snap cascade comp2 hash (not reverted to pre-cascade)
#[test]
fn s9_reset_head_keeps_first_cascade() {
    let s = scenario9();
    assert_eq!(upd_deps(&s.lane_after_reset_head).len(), 1);
    let comp2 = first_upd_hash(&s.lane_after_reset_head);
    assert_eq!(comp2, s.comp2_after_first);
    assert_ne!(comp2, s.b.comp2_initial);
}

/// updateDependents cascade › scenario 9 › bit status should not throw ComponentsPendingImport for the visible
/// component; should not list hidden updateDependents under stagedComponents; should surface the locally-cascaded
/// comp2 under pendingUpdateDependents
#[test]
fn s9_status_after_reset_head() {
    let s = scenario9();
    let st = s.b.c.status();
    assert_eq!(
        st["importPendingComponents"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "{st}"
    );
    let staged: Vec<String> = st["stagedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let id = c
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| c["id"].as_str().unwrap().to_string());
            id.rsplit('/')
                .next()
                .unwrap()
                .split('@')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(!staged.contains(&"comp1".to_string()), "{st}");
    assert!(!staged.contains(&"comp2".to_string()), "{st}");
    let pending = strs(&st["pendingUpdateDependents"]);
    assert!(
        pending
            .iter()
            .any(|id| id.rsplit('/').next() == Some("comp2")),
        "comp2 must appear in pendingUpdateDependents: {st}"
    );
}

// ---------------------------------------------------------------- scenario 14

struct S14 {
    b: Base,
    before: Vec<Value>,
    after: Vec<Value>,
    comp3_head_after: String,
    comp2_head_after_cascade: String,
}

fn scenario14() -> S14 {
    let b = base();
    let before = lane_history(&b.c);
    modify_and_snap(&b.c, "v2");
    sw(&b.c, "export");
    let comp3_head_after = head_of(&cat_lane(&b.c, "dev"), "comp3");
    let comp2_head_after_cascade = first_upd_hash(&cat_remote_lane(&b.h, "dev"));
    let after = lane_history(&b.c);
    S14 {
        b,
        before,
        after,
        comp3_head_after,
        comp2_head_after_cascade,
    }
}

fn new_entries(s: &S14) -> Vec<Value> {
    s.after
        .iter()
        .filter(|e| !s.before.iter().any(|b| b["id"] == e["id"]))
        .cloned()
        .collect()
}

/// updateDependents cascade › scenario 14: bit lane history on a lane with hidden updateDependents › runs cleanly;
/// history entries created BEFORE the workspace snap include the seeded comp2 hash under updateDependents
#[test]
fn s14_history_before_snap_records_seed() {
    let s = scenario14();
    assert!(!s.before.is_empty());
    for e in &s.before {
        assert!(e.get("id").is_some(), "{e}");
        assert!(e["components"].is_array(), "{e}");
    }
    let seed: Vec<&Value> = s
        .before
        .iter()
        .filter(|e| {
            strs(&e["updateDependents"])
                .iter()
                .any(|u| u.ends_with(&format!("@{}", s.b.comp2_initial)))
        })
        .collect();
    assert!(
        !seed.is_empty(),
        "expected at least one history entry with the seed comp2 hash: {:?}",
        s.before
    );
}

/// updateDependents cascade › scenario 14 › a workspace cascade snap appends a new history entry; the new history
/// entry records the advanced comp3 head among its components
#[test]
fn s14_snap_appends_entry_with_comp3_head() {
    let s = scenario14();
    assert!(
        s.after.len() > s.before.len(),
        "before {:?}\nafter {:?}",
        s.before,
        s.after
    );
    let news = new_entries(&s);
    assert!(!news.is_empty());
    let comp3: Vec<String> = news
        .iter()
        .flat_map(|e| strs(&e["components"]))
        .filter(|c| c.contains("/comp3@"))
        .collect();
    assert!(
        comp3
            .iter()
            .any(|r| r.ends_with(&format!("@{}", s.comp3_head_after))),
        "{news:?}"
    );
}

/// updateDependents cascade › scenario 14 › the new history entry records the cascaded comp2 hash under
/// updateDependents (separate from components)
#[test]
fn s14_new_entry_records_cascaded_comp2() {
    let s = scenario14();
    let news = new_entries(&s);
    let ud: Vec<String> = news
        .iter()
        .flat_map(|e| strs(&e["updateDependents"]))
        .filter(|c| c.contains("/comp2@"))
        .collect();
    assert!(
        ud.iter()
            .any(|r| r.ends_with(&format!("@{}", s.comp2_head_after_cascade))),
        "{news:?}"
    );
    let in_components: Vec<String> = news
        .iter()
        .flat_map(|e| strs(&e["components"]))
        .filter(|c| c.contains("/comp2@"))
        .collect();
    assert!(in_components.is_empty(), "{news:?}");
}

// ---------------------------------------------------------------- scenario 15

fn scenario15() -> (Base, String) {
    let b = base();
    let history = lane_history(&b.c);
    let entry = history
        .iter()
        .find(|e| {
            strs(&e["updateDependents"])
                .iter()
                .any(|u| u.ends_with(&format!("@{}", b.comp2_initial)))
        })
        .unwrap_or_else(|| {
            panic!("expected a history entry pointing at the pre-cascade comp2 hash: {history:?}")
        });
    let pre_cascade_id = entry["id"].as_str().unwrap().to_string();
    modify_and_snap(&b.c, "v2");
    let lane = cat_lane(&b.c, "dev");
    let comp3_after = head_of(&lane, "comp3");
    let comp2_after = first_upd_hash(&lane);
    assert_ne!(comp3_after, b.comp3_head_initial);
    assert_ne!(
        comp2_after, b.comp2_initial,
        "the snap didn't cascade comp2: {lane}"
    );
    sw(&b.c, &format!("lane checkout {pre_cascade_id} -x"));
    (b, comp2_after)
}

/// updateDependents cascade › scenario 15: bit lane checkout leaves hidden updateDependents untouched on the lane ›
/// lane.updateDependents should stay at the post-cascade hash; comp2 must stay hidden (not promoted to
/// lane.components); comp2 must NOT appear in the workspace bitmap after the checkout
#[test]
fn s15_lane_checkout_leaves_update_dependents() {
    let (b, comp2_after) = scenario15();
    let local = cat_lane(&b.c, "dev");
    assert_eq!(upd_deps(&local).len(), 1);
    assert_eq!(first_upd_hash(&local), comp2_after);
    assert!(
        local["components"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"]["name"] != "comp2"),
        "comp2 leaked into lane.components: {local}"
    );
    assert!(no_comp2_in_bitmap(&b.c), "comp2 in .bitmap");
}
