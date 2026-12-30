//! updateDependents cascade - import, fetch and promotion (e2e/harmony/lanes/update-dependents-cascade-import.e2e.ts):
//! how a lane's hidden `updateDependents` entries (the dependents Ripple CI's "snap updates" cascaded onto it, not in
//! `.bitmap`) flow between scopes and workspaces. Covered: workspace `lane merge main` refreshing them (scenario 13),
//! `lane fetch` picking up a producer's cascade (16) and an origin-side removal (17), export not resurrecting a removed
//! entry (18), `import` of a hidden entry landing main's version and a later snap promoting it (19), and a lane whose
//! hidden entry comes from another scope (20). Assertions are on state: the lane object in the remote scope directory
//! (index.json → `cat-object`), the workspace's local lane (`cat-lane`), Version objects (`cat-object`), `.bitmap`,
//! `status --json`, `list --json`, exit codes.
//!
//! Translation notes:
//! - Legacy seeds (and re-runs) the hidden entries with `helper.snapping.snapFromScope(bareScope, [comp], { lane,
//!   updateDependents: true, push: true })`, an in-process `SnappingMain.snapFromScope` against a bare scope; bitx has
//!   no counterpart (no `_snap`, no snap-from-scope). It's emulated with the same resulting remote state: a "producer"
//!   workspace on the lane snaps the component (`--unmodified`; imported at main's head the first time, so the snap's
//!   parent is main's head, then on top of its previous cascade snap, as a re-run is; its lane dependencies resolve
//!   to the lane's heads, as `snapFromScope` aligns them) and exports, then the remote lane object is rewritten so the
//!   entry moves from `components` to `updateDependents` (`hide`; a Lane object is addressed by a random hash, so it's
//!   rewritten in place, zlib-wrapped).
//! - `helper.snapping.removeUpdateDependents(remotePath, lane)` (the Cloud UI's GraphQL mutation, run against the
//!   origin scope) is the same kind of rewrite: the remote lane object without `updateDependents`. (`bitx lane updates
//!   --undo`, legacy's CLI counterpart, has its own case: `lane_updates_undo_removes_the_cascade_remotely_and_locally`.)
//! - `snapComponentWithoutBuild('comp3', '--skip-auto-snap --unmodified')`: bitx's `snap` has no `--skip-auto-snap`
//!   (pinned in update_dependents_cascade_legacy.rs), so the lane's comp3 snap is made from a workspace that holds only
//!   comp3 (the same lane: `components: [comp3]`).
//! - `importLane('dev', '-x')` is `lane import remote-scope/dev -x --full` (`--full`: no background fetch, as legacy);
//!   `fetchAllLanes()` (`bit fetch --lanes`) is `lane fetch --all`; `mergeLaneWithoutBuild('main', '--no-squash')` is
//!   `lane merge main --no-squash`; `mergeLane('remote/dev', '-x')` is `lane merge remote-scope/dev` (bitx's `lane
//!   merge` has no `-x`; it doesn't install); `getHead` is `cat-component`'s head; `listLocalScopeParsed` is `list
//!   --json`.
//! - Scenario 20's `populateComponents(3, false)` + `setScope(anotherRemote, 'comp2')` + `linkAndRewire()`: comp2 is
//!   added with `--scope another-remote` and comp1 requires it as `@another-remote/comp2`.
//!
//! Skipped:
//! - scenario 21 (install errors clearly when a workspace component depends on an unpublished updateDependent): needs
//!   legacy's npm CI registry (Verdaccio) for the unpublished package to 404 (2 its).

use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const ANOTHER: &str = "another-remote";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work of this case (`__complete-fetch <case dir>/…`; `lane import` runs with
/// `--full`, so there should be none) to finish.
fn settle(h: &Helper) {
    h.settle();
}

/// `bit <line>`, then `settle`.
fn b(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle(h);
    out
}

/// The hash of the lane `dev` in the remote scope directory (index.json).
fn remote_lane_hash(h: &Helper) -> String {
    let idx: Value = serde_json::from_str(&fs::read_to_string(h.root.join(R).join("index.json")).unwrap()).unwrap();
    idx["lanes"].as_array().into_iter().flatten().find(|l| l["id"]["name"] == "dev").unwrap_or_else(|| panic!("no lane dev on the remote: {idx}"))["hash"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catLane('dev', remotePath)`: the lane object as stored in the remote scope.
fn remote_lane(h: &Helper) -> Value {
    let hash = remote_lane_hash(h);
    serde_json::from_str(&h.bit(&format!("cat-object {hash} --scope {} --raw", h.root.join(R).display()))).unwrap()
}

/// `catLane('dev')`: the workspace's local lane object.
fn local_lane(h: &Helper) -> Value {
    serde_json::from_str(&h.bit("cat-lane dev")).unwrap()
}

/// zlib (RFC 1950) around stored deflate blocks: what bitx inflates when it reads an object.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(65535).collect() };
    for (i, c) in chunks.iter().enumerate() {
        out.push(u8::from(i + 1 == chunks.len()));
        let len = c.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for x in data {
        a = (a + u32::from(*x)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// Write `lane` back as the remote's lane object (same hash: a Lane is addressed by a random hash).
fn write_remote_lane(h: &Helper, lane: &Value) {
    let hash = remote_lane_hash(h);
    let body = serde_json::to_string(lane).unwrap();
    let len = body.encode_utf16().count();
    let mut plain = format!("Lane {hash} {len}\0").into_bytes();
    plain.extend_from_slice(body.as_bytes());
    fs::write(h.root.join(R).join("objects").join(&hash[..2]).join(&hash[2..]), zlib_stored(&plain)).unwrap();
}

/// The `updateDependents` strings (`scope/name@hash`) of a lane object.
fn uds(lane: &Value) -> Vec<String> {
    lane["updateDependents"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect()
}

/// The `updateDependents` entry of `name` (`scope/name@hash`).
fn ud(lane: &Value, name: &str) -> Option<String> {
    uds(lane).into_iter().find(|s| s.split('@').next().is_some_and(|id| id.ends_with(&format!("/{name}"))))
}

fn ud_hash(lane: &Value, name: &str) -> String {
    ud(lane, name).unwrap_or_else(|| panic!("{name} not in updateDependents: {lane}")).split('@').nth(1).unwrap().to_string()
}

/// The head of `name` in `lane.components`.
fn comp_head(lane: &Value, name: &str) -> Option<String> {
    lane["components"].as_array().into_iter().flatten().find(|c| c["id"]["name"] == name).and_then(|c| c["head"].as_str()).map(String::from)
}

/// The tail of the seed emulation: move `names` from the remote lane's `components` to its `updateDependents`
/// (replacing an older entry of the same component).
fn hide(h: &Helper, names: &[&str]) {
    let mut lane = remote_lane(h);
    let mut ud_list = uds(&lane);
    let comps = lane["components"].as_array().cloned().unwrap_or_default();
    let mut keep = Vec::new();
    for c in comps {
        let name = c["id"]["name"].as_str().unwrap().to_string();
        if names.contains(&name.as_str()) {
            let id = format!("{}/{}", c["id"]["scope"].as_str().unwrap(), name);
            ud_list.retain(|s| s.split('@').next() != Some(id.as_str()));
            ud_list.push(format!("{id}@{}", c["head"].as_str().unwrap()));
        } else {
            keep.push(c);
        }
    }
    for n in names {
        assert!(ud(&json!({ "updateDependents": ud_list }), n).is_some(), "{n} was not on the remote lane's components: {lane}");
    }
    lane["components"] = Value::Array(keep);
    lane["updateDependents"] = json!(ud_list);
    write_remote_lane(h, &lane);
}

/// `getHead(id)` (the workspace's local scope).
fn head(h: &Helper, name: &str) -> String {
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-component {R}/{name}"))).unwrap();
    v["head"].as_str().unwrap_or_else(|| panic!("no head for {name}: {v}")).to_string()
}

/// `catComponent('<id>@<hash>', remotePath)`: a Version object in the remote scope.
fn remote_version(h: &Helper, hash: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-object {hash} --scope {}", h.root.join(R).display()))).unwrap()
}

/// The emulated `snapFromScope(..., [comp], { lane: remote/dev, updateDependents: true, push: true })` for each of
/// `names` in order, from the producer workspace `p` (on the lane): import at main's head (or keep the copy the
/// producer already has), snap, export, `hide`.
fn snap_updates(h: &Helper, p: &Helper, names: &[&str]) {
    for n in names {
        if !p.bitmap().as_object().unwrap().contains_key(*n) {
            b(p, &format!("import {R}/{n} -x"));
        }
        // the producer's own lane still lists what it seeded before as components: the export brings them back to
        // the remote's components, so they're hidden again together with `n`
        let mut hidden: Vec<String> = uds(&remote_lane(h)).iter().map(|s| s.split('@').next().unwrap().rsplit('/').next().unwrap().to_string()).collect();
        hidden.push(n.to_string());
        b(p, &format!("snap {n} --unmodified -m snap-updates"));
        b(p, "export");
        hide(h, &hidden.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

/// A producer workspace (`name`) on the remote lane `dev`, standing in for a Ripple job's bare scope.
fn producer(h: &Helper, name: &str) -> Helper {
    let p = h.another_workspace(name, R);
    b(&p, &format!("lane import {R}/dev -x --full"));
    p
}

/// main: comp1@0.0.1 -> comp2@0.0.1 -> comp3@0.0.1; lane `dev` on the remote with `components: [comp3]`. The
/// workspace `h` is left on main with comp1..3.
fn main_and_lane() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    b(&h, "tag -m tag");
    b(&h, "export");
    let lw = h.another_workspace("lane-ws", R);
    b(&lw, "lane create dev");
    b(&lw, &format!("import {R}/comp3 -x"));
    b(&lw, "snap comp3 --unmodified");
    b(&lw, "export");
    h
}

/// `reInitWorkspace` + `addRemoteScope` + `importLane('dev', '-x')` + `importComponent(...)`.
fn lane_workspace(h: &Helper, name: &str, imports: &[&str]) -> Helper {
    let w = h.another_workspace(name, R);
    b(&w, &format!("lane import {R}/dev -x --full"));
    for i in imports {
        b(&w, &format!("import {R}/{i} -x"));
    }
    w
}


/// `removeUpdateDependents(remotePath, remote/dev)`: the origin lane object without `updateDependents`.
fn remove_update_dependents(h: &Helper) {
    let mut lane = remote_lane(h);
    lane.as_object_mut().unwrap().remove("updateDependents");
    write_remote_lane(h, &lane);
}

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope `b` knows the scope `a`.
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `buildBaseRemoteState`: (case, producer, comp3 head on the lane, comp2 hash in updateDependents).
fn base_state() -> (Helper, Helper, String, String) {
    let h = main_and_lane();
    let comp3 = comp_head(&remote_lane(&h), "comp3").unwrap();
    let p = producer(&h, "producer");
    snap_updates(&h, &p, &["comp2"]);
    let comp2 = ud_hash(&remote_lane(&h), "comp2");
    (h, p, comp3, comp2)
}

// ---------------------------------------------------------------- scenario 13

/// base; main advances comp2 with a real file change (tag, export); a fresh workspace imports the lane, merges main
/// in (`--no-squash`) and exports. Returns (case, workspace, comp2 initial in updateDependents, comp2 head on main).
fn scenario13() -> (Helper, Helper, String, String) {
    let (h, _p, _, comp2_initial) = base_state();
    let m = h.another_workspace("main-ws", R);
    b(&m, &format!("import {R}/* -x"));
    m.write(&format!("{R}/comp2/index.js"), "module.exports = () => 'comp2-main-v2';");
    b(&m, "tag -m advance-main");
    b(&m, "export");
    let comp2_main = head(&m, "comp2");
    let w = lane_workspace(&h, "ws2", &[]);
    b(&w, "lane merge main --no-squash");
    b(&w, "export");
    (h, w, comp2_initial, comp2_main)
}

/// updateDependents cascade - import, fetch and promotion › scenario 13: workspace `bit lane merge main` refreshes
/// updateDependents when main advances › lane.updateDependents[comp2] should point at a NEW hash after the workspace
/// merge; should descend from main`s advanced head (proper 3-way merge); cascaded comp2 must absorb main-side content
/// (file ref equals main`s); comp2 must stay in lane.updateDependents, NOT be promoted to lane.components
#[test]
#[ignore = "bitx missing: workspace `lane merge main` doesn't merge main's advance into the lane's hidden updateDependents (after the merge and export comp2's entry keeps the seeded hash; legacy: a new merge snap with parents [lane cascade, main head] and main's file content)"]
fn scenario13_lane_merge_main_refreshes_update_dependents() {
    let (h, _w, comp2_initial, comp2_main) = scenario13();
    let lane = remote_lane(&h);
    assert_eq!(uds(&lane).len(), 1, "{lane}");
    let comp2 = ud_hash(&lane, "comp2");
    assert_ne!(comp2, comp2_initial, "{lane}");
    let cascaded = remote_version(&h, &comp2);
    let parents: Vec<String> = cascaded["parents"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect();
    assert!(parents.contains(&comp2_main), "{parents:?}");
    assert_eq!(parents.len(), 2, "{parents:?}");
    let main_v = remote_version(&h, &comp2_main);
    assert_eq!(cascaded["files"][0]["file"], main_v["files"][0]["file"]);
    assert!(comp_head(&lane, "comp2").is_none(), "comp2 must not leak into lane.components: {lane}");
}

// ---------------------------------------------------------------- scenario 16

/// updateDependents cascade - import, fetch and promotion › scenario 16: workspace fetch picks up a producer hidden
/// cascade › the workspace`s local lane reflects the producer`s cascade after fetch
#[test]
fn scenario16_fetch_picks_up_a_producer_cascade() {
    let (h, p, _, comp2_initial) = base_state();
    let w = lane_workspace(&h, "ws2", &["comp3"]);
    assert_eq!(ud_hash(&local_lane(&w), "comp2"), comp2_initial);
    // the producer re-runs the cascade: a new comp2 snap on top of the seeded one
    snap_updates(&h, &p, &["comp2"]);
    let after_producer = ud_hash(&remote_lane(&h), "comp2");
    assert_ne!(after_producer, comp2_initial);
    b(&w, "lane fetch --all");
    assert_eq!(ud_hash(&local_lane(&w), "comp2"), after_producer);
}

// ---------------------------------------------------------------- scenario 17

/// updateDependents cascade - import, fetch and promotion › scenario 17: fetch reflects origin-side
/// removeUpdateDependents (Cloud UI mutation) › local lane.updateDependents should be cleared after fetch
#[test]
fn scenario17_fetch_reflects_origin_side_removal() {
    let (h, _p, _, comp2_initial) = base_state();
    let w = lane_workspace(&h, "ws2", &[]);
    let before = local_lane(&w);
    assert_eq!(uds(&before).len(), 1, "{before}");
    assert_eq!(ud_hash(&before, "comp2"), comp2_initial);
    remove_update_dependents(&h);
    assert!(uds(&remote_lane(&h)).is_empty());
    b(&w, "lane fetch --all");
    let after = local_lane(&w);
    assert!(uds(&after).is_empty(), "{after}");
}

/// `bit lane updates --undo` (legacy LaneUpdatesCmd.reportUndo / undoLaneUpdateDependents): the cascaded entries
/// leave the remote lane and the local one; a second run has nothing to remove.
#[test]
fn lane_updates_undo_removes_the_cascade_remotely_and_locally() {
    let (h, _p, _, comp2) = base_state();
    let w = lane_workspace(&h, "ws2", &[]);
    assert_eq!(uds(&local_lane(&w)).len(), 1);
    let out = w.json("lane updates --undo");
    assert_eq!(out["removed"], json!([format!("{R}/comp2@{comp2}")]), "{out}");
    assert_eq!((out["remoteChanged"].as_bool(), out["localChanged"].as_bool(), out["remoteSkipped"].as_bool()), (Some(true), Some(true), Some(false)), "{out}");
    let remote = remote_lane(&h);
    assert!(uds(&remote).is_empty() && remote.get("updateDependents").is_none(), "{remote}");
    assert!(uds(&local_lane(&w)).is_empty());
    let again = w.json("lane updates --undo");
    assert_eq!(again["removed"], json!([]), "{again}");
    assert_eq!(again["remoteChanged"], false);
}

// ---------------------------------------------------------------- scenario 18

/// base; a lane workspace with comp3; the origin drops the hidden entry; the workspace (still holding the stale
/// entry) changes comp3, snaps (the cascade re-snaps the stale comp2) and exports. Returns (case, comp3 head).
fn scenario18() -> (Helper, String) {
    let (h, _p, _, comp2_initial) = base_state();
    let w = lane_workspace(&h, "ws2", &["comp3"]);
    remove_update_dependents(&h);
    assert!(uds(&remote_lane(&h)).is_empty());
    w.write(&format!("{R}/comp3/index.js"), "module.exports = () => 'comp3-v2';");
    b(&w, "snap");
    let comp3 = comp_head(&local_lane(&w), "comp3").unwrap();
    let local = local_lane(&w);
    assert_eq!(uds(&local).len(), 1, "{local}");
    assert_ne!(ud_hash(&local, "comp2"), comp2_initial, "the local snap should have cascaded comp2: {local}");
    b(&w, "export");
    (h, comp3)
}

/// updateDependents cascade - import, fetch and promotion › scenario 18: export does not resurrect entries the
/// origin dropped via UI › origin lane.updateDependents stays empty (stale workspace entry not resurrected)
#[test]
fn scenario18_export_does_not_resurrect_a_dropped_entry() {
    let (h, _) = scenario18();
    let lane = remote_lane(&h);
    assert!(uds(&lane).is_empty(), "{lane}");
}

/// updateDependents cascade - import, fetch and promotion › scenario 18: export does not resurrect entries the
/// origin dropped via UI › origin lane.components still receives the cascaded comp3 head (visible export unaffected)
#[test]
fn scenario18_origin_still_receives_the_comp3_head() {
    let (h, comp3) = scenario18();
    assert_eq!(comp_head(&remote_lane(&h), "comp3"), Some(comp3));
}

// ---------------------------------------------------------------- scenario 19

/// base; a fresh workspace imports the lane, then `import remote-scope/comp2` (the hidden entry). Returns (case,
/// workspace, comp3 head on the lane, comp2 initial in updateDependents, comp2 head on main).
fn scenario19() -> (Helper, Helper, String, String, String) {
    let (h, _p, comp3, comp2_initial) = base_state();
    let w = lane_workspace(&h, "ws2", &["comp2"]);
    let comp2_main = head(&w, "comp2");
    assert_ne!(comp2_initial, comp2_main);
    (h, w, comp3, comp2_initial, comp2_main)
}

/// updateDependents cascade - import, fetch and promotion › scenario 19: bit import of hidden updateDependent lands
/// main version; snap promotes cleanly › bitmap.comp2 should land at main's tag (0.0.1), not the lane's cascade snap
#[test]
fn scenario19_import_lands_main_tag_in_the_bitmap() {
    let (_h, w, _, comp2_initial, _) = scenario19();
    let bm = w.bitmap();
    assert_eq!(bm["comp2"]["version"], "0.0.1", "{bm}");
    assert_ne!(bm["comp2"]["version"], comp2_initial.as_str());
}

/// … scenario 19 › comp2 stays hidden on the remote (import alone does not promote)
#[test]
fn scenario19_comp2_stays_hidden_on_the_remote() {
    let (h, _w, _, comp2_initial, _) = scenario19();
    let lane = remote_lane(&h);
    assert_eq!(uds(&lane).len(), 1, "{lane}");
    assert_eq!(ud_hash(&lane, "comp2"), comp2_initial);
}

/// … scenario 19 › bit status runs cleanly (no thrown errors, no invalid components)
#[test]
fn scenario19_status_runs_cleanly() {
    let (_h, w, ..) = scenario19();
    let s = w.status();
    assert!(s.is_object(), "{s}");
    assert!(s["invalidComponents"].as_array().map_or(true, |a| a.is_empty()), "{s}");
}

/// … scenario 19 › bit list reports comp2 with a resolvable version
#[test]
fn scenario19_list_reports_comp2() {
    let (_h, w, ..) = scenario19();
    let list = w.json("list");
    assert!(list.as_array().into_iter().flatten().any(|c| c["id"].as_str().is_some_and(|id| id.contains("/comp2"))), "{list}");
}

/// … scenario 19 › the lane`s visible components list still has comp3 only (no leak from the import)
#[test]
fn scenario19_lane_components_still_comp3_only() {
    let (h, _w, comp3, ..) = scenario19();
    let lane = remote_lane(&h);
    assert_eq!(lane["components"].as_array().unwrap().len(), 1, "{lane}");
    assert_eq!(comp_head(&lane, "comp3"), Some(comp3));
}

/// … scenario 19 › a no-op export after the import leaves the remote lane untouched
#[test]
fn scenario19_noop_export_leaves_the_remote_lane_untouched() {
    let (h, w, comp3, comp2_initial, _) = scenario19();
    let r = w.run("export");
    assert!(r.ok || r.out.to_lowercase().contains("nothing to export"), "{}", r.out);
    settle(&w);
    let lane = remote_lane(&h);
    assert_eq!(uds(&lane).len(), 1, "{lane}");
    assert_eq!(ud_hash(&lane, "comp2"), comp2_initial);
    assert_eq!(lane["components"].as_array().unwrap().len(), 1, "{lane}");
    assert_eq!(comp_head(&lane, "comp3"), Some(comp3));
}

/// scenario 19, then the imported comp2 edited, snapped and exported. Returns (case, comp2 initial, comp2 on main).
fn scenario19_promoted() -> (Helper, String, String) {
    let (h, w, _, comp2_initial, comp2_main) = scenario19();
    w.write(&format!("{R}/comp2/index.js"), "module.exports = () => 'comp2-v2';");
    b(&w, "snap");
    b(&w, "export");
    (h, comp2_initial, comp2_main)
}

/// … scenario 19 › after editing and snapping the imported comp2 › comp2 lands in lane.components on the remote
/// (promoted from hidden); comp2 is removed from lane.updateDependents (no duplicate across both buckets); the
/// promoted snap descends from main's head, not the prior cascade snap
#[test]
fn scenario19_snap_promotes_comp2_cleanly() {
    let (h, comp2_initial, comp2_main) = scenario19_promoted();
    let lane = remote_lane(&h);
    let comp2 = comp_head(&lane, "comp2").unwrap_or_else(|| panic!("comp2 should be in lane.components: {lane}"));
    assert!(ud(&lane, "comp2").is_none(), "{lane}");
    let v = remote_version(&h, &comp2);
    assert_eq!(v["parents"], json!([comp2_main]));
    assert!(!v["parents"].as_array().unwrap().iter().any(|p| p == comp2_initial.as_str()));
}

/// … scenario 19 › after editing and snapping the imported comp2 › a fresh workspace then imports the exported lane ›
/// the imported lane object lists comp2 under components (visible, not hidden); does NOT carry comp2 in
/// updateDependents; comp2 lands in the fresh workspace bitmap at the promoted lane head
#[test]
fn scenario19_fresh_workspace_sees_comp2_as_a_lane_component() {
    let (h, ..) = scenario19_promoted();
    let promoted = comp_head(&remote_lane(&h), "comp2").unwrap();
    let w = lane_workspace(&h, "ws3", &[]);
    let lane = local_lane(&w);
    assert_eq!(comp_head(&lane, "comp2"), Some(promoted.clone()), "{lane}");
    assert!(ud(&lane, "comp2").is_none(), "{lane}");
    assert_eq!(w.bitmap()["comp2"]["version"], promoted.as_str());
}

// ---------------------------------------------------------------- scenario 20

/// comp1 -> comp2 -> comp3; comp2 in another scope (`another-remote`), comp1/comp3 in the lane's scope; tagged and
/// exported; lane `dev` with comp3 on it; comp2 seeded into `updateDependents` (pushed to the lane's scope); a fresh
/// workspace (knowing both scopes) imports the lane. Returns (case, producer, fresh workspace, the comp2 entry).
fn scenario20() -> (Helper, Helper, Helper, String) {
    let h = Helper::with_remote(R);
    h.remote(ANOTHER);
    wire(&h, ANOTHER, R);
    wire(&h, R, ANOTHER);
    h.write("comp1/index.js", &format!("const comp2 = require('@{ANOTHER}/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();"));
    h.write("comp2/index.js", &format!("const comp3 = require('@{R}/comp3');\nmodule.exports = () => 'comp2 and ' + comp3();"));
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    b(&h, "add comp1");
    b(&h, &format!("add comp2 --scope {ANOTHER}"));
    b(&h, "add comp3");
    b(&h, "link");
    b(&h, "tag -m tag");
    b(&h, "export");
    let lw = h.another_workspace("lane-ws", R);
    b(&lw, "lane create dev");
    b(&lw, &format!("import {R}/comp3 -x"));
    b(&lw, "snap comp3 --unmodified");
    b(&lw, "export");
    let p = producer(&h, "producer");
    b(&p, &format!("import {ANOTHER}/comp2 -x"));
    snap_updates(&h, &p, &["comp2"]);
    let entry = ud(&remote_lane(&h), "comp2").unwrap_or_default();
    let w = lane_workspace(&h, "ws2", &[]);
    (h, p, w, entry)
}

/// updateDependents cascade - import, fetch and promotion › scenario 20: import a lane with a cross-scope
/// updateDependent › seeds comp2 from the other scope as a hidden updateDependent (precondition); the updateDependent
/// stays hidden — only comp3 is in the workspace bitmap
#[test]
fn scenario20_cross_scope_update_dependent_stays_hidden() {
    let (_h, _p, w, entry) = scenario20();
    assert!(entry.contains(&format!("{ANOTHER}/comp2")), "{entry}");
    let bm = w.bitmap();
    assert!(bm.get("comp3").is_some(), "{bm}");
    assert!(bm.get("comp2").is_none(), "{bm}");
}

/// … scenario 20 › the cross-scope updateDependent`s lane-only cascade snap is fetched into the local scope
#[test]
fn scenario20_cascade_snap_is_fetched_into_the_local_scope() {
    let (_h, _p, w, entry) = scenario20();
    let hash = entry.split('@').nth(1).unwrap();
    assert!(w.run(&format!("cat-object {hash}")).ok, "{hash} not in the local scope");
}

/// scenario 20, then the cascade re-run (a new comp2 snap pushed to the lane's scope). Returns (case, fresh
/// workspace, the comp2 entry before, the comp2 entry after).
fn scenario20_rerun() -> (Helper, Helper, String, String) {
    let (h, p, w, entry) = scenario20();
    snap_updates(&h, &p, &["comp2"]);
    let after = ud(&remote_lane(&h), "comp2").unwrap();
    (h, w, entry, after)
}

/// … scenario 20 › re-running the cascade from a fresh bare scope › should replace the cascade snap with a new one;
/// the new cascade snap should descend from the previous one
#[test]
fn scenario20_rerun_replaces_the_cascade_snap() {
    let (h, _w, before, after) = scenario20_rerun();
    assert!(after.contains(&format!("{ANOTHER}/comp2")), "{after}");
    assert_ne!(after, before);
    let v = remote_version(&h, after.split('@').nth(1).unwrap());
    assert!(v["parents"].as_array().unwrap().iter().any(|p| p == before.split('@').nth(1).unwrap()), "{}", v["parents"]);
}

/// … scenario 20 › re-running the cascade from a fresh bare scope › then running `bit import` without ids in the
/// workspace › should fetch the new cascade snap into the local scope
#[test]
fn scenario20_import_without_ids_fetches_the_new_cascade_snap() {
    let (_h, w, _, after) = scenario20_rerun();
    b(&w, "import");
    let hash = after.split('@').nth(1).unwrap();
    assert!(w.run(&format!("cat-object {hash}")).ok, "{hash} not in the local scope");
}

/// … scenario 20 › re-running the cascade from a fresh bare scope › then merging the lane into main from a fresh
/// workspace › should merge the hidden updateDependent into main
#[test]
#[ignore = "bitx bug: `lane merge remote-scope/dev` into main merges only lane.components (comp3); the hidden another-remote/comp2 isn't merged (`cat-component another-remote/comp2`: not found; legacy: main's comp2 head is the re-run cascade snap)"]
fn scenario20_merging_the_lane_into_main_merges_the_hidden_entry() {
    let (h, _w, _, after) = scenario20_rerun();
    let m = h.another_workspace("main-ws", R);
    b(&m, &format!("lane merge {R}/dev"));
    let v: Value = serde_json::from_str(&m.bit(&format!("cat-component {ANOTHER}/comp2"))).unwrap();
    assert_eq!(v["head"].as_str(), after.split('@').nth(1));
}


// ---------------------------------------------------------------- the hidden entries' files

/// The files (Source hashes) of the Version `hash`, from the workspace's local scope.
fn version_files(w: &Helper, hash: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(&w.bit(&format!("cat-object {hash}"))).unwrap();
    v["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect()
}

fn object(dir: &std::path::Path, hash: &str) -> std::path::PathBuf {
    dir.join("objects").join(&hash[..2]).join(&hash[2..])
}

/// A lane's hidden updateDependents come with their files: they're never checked out, and Bit's runtime loads them
/// from the scope with their files (fetching nothing for a Version that's here). A Version of theirs already here
/// without its files gets them at the next fetch of the lane.
#[test]
fn a_lanes_update_dependents_come_with_their_files() {
    let (h, _p, _, comp2) = base_state();
    let w = lane_workspace(&h, "ws2", &[]);
    let files = version_files(&w, &comp2);
    assert!(!files.is_empty());
    let local = w.ws.join(".bit");
    for f in &files {
        assert!(object(&local, f).is_file(), "comp2@{comp2}'s file {f} didn't come with the lane");
        fs::remove_file(object(&local, f)).unwrap();
    }
    b(&w, "lane fetch --all");
    for f in &files {
        assert!(object(&local, f).is_file(), "comp2@{comp2}'s file {f} didn't come with the lane's fetch");
    }
}

/// Their files are best effort: a scope that lost them doesn't fail the lane's fetch. It's logged (bitx.log), never on
/// stderr: what parses a command's output (Bit Cloud's) takes any stderr for a failure.
#[test]
fn a_lanes_update_dependents_files_the_scope_lost_dont_fail_its_fetch() {
    let (h, _p, _, comp2) = base_state();
    let w = lane_workspace(&h, "ws2", &[]);
    let files = version_files(&w, &comp2);
    let local = w.ws.join(".bit");
    for f in &files {
        fs::remove_file(object(&local, f)).unwrap();
        let _ = fs::remove_file(object(&h.root.join(R), f));
    }
    let r = w.run("lane fetch --all");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("updateDependents"), "said on the command's output: {}", r.out);
}
