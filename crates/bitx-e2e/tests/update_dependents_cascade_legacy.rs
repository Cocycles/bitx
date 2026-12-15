//! Local snap cascades updateDependents on the lane (e2e/harmony/lanes/update-dependents-cascade.e2e.ts): a lane
//! whose remote object carries hidden `updateDependents` entries (the dependents Ripple CI's "snap updates" cascaded
//! onto it, not in `.bitmap`). Covered: a local snap of a lane component folds the hidden entries that depend on it
//! (transitively) into the same snap pass (scenario 5), importing a hidden entry and snapping it promotes it to
//! `lane.components` (scenario 6), and two users snapping the same lane diverge (scenario 3). Assertions are on state:
//! the lane object in the remote scope directory (index.json → `cat-object`), `cat-component`/`cat-object` of the
//! Version objects, the local lane (`cat-lane`), `.bitmap`, exit codes.
//!
//! Translation notes:
//! - Legacy seeds the hidden entries with `helper.snapping.snapFromScope(bareScope, [comp], { lane, updateDependents:
//!   true, push: true })`, an in-process `SnappingMain.snapFromScope` against a bare scope. bitx has no counterpart (no
//!   `_snap`, no snap-from-scope), so the seed is emulated in two steps that produce the same remote state: a
//!   "producer" workspace on the lane imports the component at main's head, snaps it (`--unmodified`; its lane
//!   dependencies resolve to the lane's heads, its parent is main's head, as `snapFromScope` aligns them) and exports;
//!   then the remote lane object is rewritten so the entry moves from `components` to `updateDependents` (`hide`; a
//!   Lane object is addressed by a random hash, so it's rewritten in place, zlib-wrapped). This is the "helper that
//!   writes them into the Lane object" route.
//! - `snapComponentWithoutBuild('comp3', '--skip-auto-snap --unmodified')`: bitx's `snap` has no `--skip-auto-snap`
//!   (pinned by `snap_accepts_skip_auto_snap`), so the lane's comp3 snap is made from a workspace that holds only comp3
//!   (the same lane: `components: [comp3]`).
//! - `importLane('dev', '-x')` is `lane import remote-scope/dev -x`; `catLane('dev', remotePath)` reads the remote
//!   scope directory; `catLane('dev')` and `getHeadOfLane` read the workspace's local lane (`cat-lane dev`).
//!
//! Skipped:
//! - scenario 4 (first snap-updates click re-snaps lane.components that depend on the new updateDependent): needs
//!   legacy's npm CI registry (Verdaccio), and what it checks is the bare-scope `snapFromScope` itself, which bitx
//!   doesn't have (3 its).

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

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

/// `cloneWorkspace`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle(h);
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// `getClonedWorkspace`.
fn restore(h: &Helper, snap: &Path) {
    settle(h);
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

/// The hash of the lane `dev` in the remote scope directory (index.json).
fn remote_lane_hash(h: &Helper) -> String {
    let idx: Value =
        serde_json::from_str(&fs::read_to_string(h.root.join(R).join("index.json")).unwrap())
            .unwrap();
    idx["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["id"]["name"] == "dev")
        .unwrap_or_else(|| panic!("no lane dev on the remote: {idx}"))["hash"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catLane('dev', remotePath)`: the lane object as stored in the remote scope.
fn remote_lane(h: &Helper) -> Value {
    let hash = remote_lane_hash(h);
    serde_json::from_str(&h.bit(&format!(
        "cat-object {hash} --scope {} --raw",
        h.root.join(R).display()
    )))
    .unwrap()
}

/// `catLane('dev')`: the workspace's local lane object.
fn local_lane(h: &Helper) -> Value {
    serde_json::from_str(&h.bit("cat-lane dev")).unwrap()
}

/// zlib (RFC 1950) around stored deflate blocks: what bitx inflates when it reads an object.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = if data.is_empty() {
        vec![&[][..]]
    } else {
        data.chunks(65535).collect()
    };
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
    fs::write(
        h.root
            .join(R)
            .join("objects")
            .join(&hash[..2])
            .join(&hash[2..]),
        zlib_stored(&plain),
    )
    .unwrap();
}

/// The `updateDependents` strings (`scope/name@hash`) of a lane object.
fn uds(lane: &Value) -> Vec<String> {
    lane["updateDependents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

/// The `updateDependents` entry of `name` (`scope/name@hash`).
fn ud(lane: &Value, name: &str) -> Option<String> {
    uds(lane).into_iter().find(|s| {
        s.split('@')
            .next()
            .is_some_and(|id| id.ends_with(&format!("/{name}")))
    })
}

fn ud_hash(lane: &Value, name: &str) -> String {
    ud(lane, name)
        .unwrap_or_else(|| panic!("{name} not in updateDependents: {lane}"))
        .split('@')
        .nth(1)
        .unwrap()
        .to_string()
}

/// The head of `name` in `lane.components`.
fn comp_head(lane: &Value, name: &str) -> Option<String> {
    lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .and_then(|c| c["head"].as_str())
        .map(String::from)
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
        assert!(
            ud(&json!({ "updateDependents": ud_list }), n).is_some(),
            "{n} was not on the remote lane's components: {lane}"
        );
    }
    lane["components"] = Value::Array(keep);
    lane["updateDependents"] = json!(ud_list);
    write_remote_lane(h, &lane);
}

/// `getHead(id)` (the workspace's local scope).
fn head(h: &Helper, name: &str) -> String {
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-component {R}/{name}"))).unwrap();
    v["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {name}: {v}"))
        .to_string()
}

/// `catComponent('<id>@<hash>', remotePath)`: a Version object in the remote scope.
fn remote_version(h: &Helper, hash: &str) -> Value {
    serde_json::from_str(&h.bit(&format!(
        "cat-object {hash} --scope {}",
        h.root.join(R).display()
    )))
    .unwrap()
}

/// The version of the dependency `name` in a Version object.
fn dep_version(version: &Value, name: &str) -> String {
    version["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"]["name"] == name)
        .and_then(|d| d["id"]["version"].as_str())
        .unwrap_or_else(|| panic!("no {name} dependency: {version}"))
        .to_string()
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
        let mut hidden: Vec<String> = uds(&remote_lane(h))
            .iter()
            .map(|s| {
                s.split('@')
                    .next()
                    .unwrap()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect();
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

/// `buildBaseRemoteState`: `main_and_lane` + comp2 seeded into `updateDependents`. The initial comp2 hash there.
fn base() -> (Helper, String) {
    let h = main_and_lane();
    let p = producer(&h, "producer");
    snap_updates(&h, &p, &["comp2"]);
    let comp2 = ud_hash(&remote_lane(&h), "comp2");
    (h, comp2)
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

// ---------------------------------------------------------------- the seed emulation itself

/// Sanity of the seed emulation: comp2 sits in `updateDependents` only, its snap descends from main's head and
/// depends on the lane's comp3.
#[test]
fn seed_emulation_produces_a_hidden_update_dependent() {
    let (h, comp2) = base();
    let lane = remote_lane(&h);
    assert_eq!(uds(&lane).len(), 1, "{lane}");
    assert!(comp_head(&lane, "comp2").is_none(), "{lane}");
    let v = remote_version(&h, &comp2);
    assert_eq!(v["parents"], json!([head(&h, "comp2")]));
    assert_eq!(dep_version(&v, "comp3"), comp_head(&lane, "comp3").unwrap());
}

/// (translation pin) `snapComponentWithoutBuild('comp3', '--skip-auto-snap --unmodified')`: legacy snaps comp3 alone,
/// its workspace dependents not auto-snapped.
#[test]
fn snap_accepts_skip_auto_snap() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    b(&h, "tag -m tag");
    b(&h, "export");
    b(&h, "lane create dev");
    b(&h, "snap comp3 --skip-auto-snap --unmodified");
    let lane = local_lane(&h);
    assert_eq!(lane["components"].as_array().unwrap().len(), 1, "{lane}");
    assert!(comp_head(&lane, "comp3").is_some(), "{lane}");
}

// ---------------------------------------------------------------- scenario 5

/// comp2 then comp1 seeded into `updateDependents` (comp1's comp2 dependency at comp2's cascade snap); a fresh
/// workspace imports the lane and comp3, changes comp3, snaps all and exports. Returns (case, workspace, comp2
/// initial, comp1 initial, comp3 head after the local snap).
fn scenario5() -> (Helper, Helper, String, String, String) {
    let h = main_and_lane();
    let p = producer(&h, "producer");
    snap_updates(&h, &p, &["comp2"]);
    let comp2 = ud_hash(&remote_lane(&h), "comp2");
    snap_updates(&h, &p, &["comp1"]);
    let lane = remote_lane(&h);
    let comp1 = ud_hash(&lane, "comp1");
    // the seed's own precondition: comp1 depends on the cascaded comp2, both hidden
    assert_eq!(dep_version(&remote_version(&h, &comp1), "comp2"), comp2);
    assert_eq!(ud_hash(&lane, "comp2"), comp2, "{lane}");

    let w = lane_workspace(&h, "ws2", &["comp3"]);
    w.write(
        &format!("{R}/comp3/index.js"),
        "module.exports = () => 'comp3-v2';",
    );
    b(&w, "snap");
    b(&w, "export");
    let comp3 = comp_head(&local_lane(&w), "comp3").unwrap();
    (h, w, comp2, comp1, comp3)
}

/// local snap cascades updateDependents on the lane › scenario 5: transitive cascade inside updateDependents ›
/// both comp1 and comp2 are cascaded to new hashes in updateDependents; cascaded comp2 depends on the new comp3 head;
/// cascaded comp1 depends on the cascaded comp2 (not the old updDep comp2)
#[test]
fn scenario5_transitive_cascade_inside_update_dependents() {
    let (h, _w, comp2_initial, comp1_initial, comp3) = scenario5();
    let lane = remote_lane(&h);
    assert_eq!(uds(&lane).len(), 2, "{lane}");
    let comp2 = ud_hash(&lane, "comp2");
    let comp1 = ud_hash(&lane, "comp1");
    assert_ne!(comp2, comp2_initial);
    assert_ne!(comp1, comp1_initial);
    assert_eq!(dep_version(&remote_version(&h, &comp2), "comp3"), comp3);
    assert_eq!(dep_version(&remote_version(&h, &comp1), "comp2"), comp2);
}

/// local snap cascades updateDependents on the lane › scenario 5: transitive cascade inside updateDependents ›
/// the cascaded components should NOT appear in the workspace bitmap (still hidden updateDependents)
#[test]
fn scenario5_cascaded_components_stay_out_of_the_bitmap() {
    let (_h, w, ..) = scenario5();
    let bm = w.bitmap();
    assert!(bm.get("comp1").is_none(), "{bm}");
    assert!(bm.get("comp2").is_none(), "{bm}");
}

// ---------------------------------------------------------------- scenario 6

/// local snap cascades updateDependents on the lane › scenario 6: promote-on-import — importing an updateDependent
/// then snapping it moves it to lane.components › comp2 should be in lane.components with a fresh snap; comp2 should
/// NOT appear in lane.updateDependents (the stale entry must be cleared)
#[test]
fn scenario6_promote_on_import() {
    let (h, comp2_initial) = base();
    let w = lane_workspace(&h, "ws2", &["comp3", "comp2"]);
    w.write(
        &format!("{R}/comp2/index.js"),
        "module.exports = () => 'comp2-v2';",
    );
    b(&w, "snap");
    b(&w, "export");
    let lane = remote_lane(&h);
    let comp2 = comp_head(&lane, "comp2")
        .unwrap_or_else(|| panic!("comp2 must be in lane.components: {lane}"));
    assert_ne!(comp2, comp2_initial);
    assert!(
        ud(&lane, "comp2").is_none(),
        "comp2 must not be in updateDependents once promoted: {lane}"
    );
}

// ---------------------------------------------------------------- scenario 3

/// base; user A (a fresh lane workspace with comp3) is cloned as user B; A changes comp3, snaps and exports; B
/// changes comp3 differently and snaps. Returns (case, B, comp2 initial, comp2 after A's export).
fn scenario3() -> (Helper, Helper, String, String) {
    let (h, comp2_initial) = base();
    let w = lane_workspace(&h, "ws2", &["comp3"]);
    let user_b = snapshot(&w, "user-b");
    w.write(
        &format!("{R}/comp3/index.js"),
        "module.exports = () => 'comp3-v2-userA';",
    );
    b(&w, "snap");
    b(&w, "export");
    let after_a = ud_hash(&remote_lane(&h), "comp2");
    restore(&w, &user_b);
    w.write(
        &format!("{R}/comp3/index.js"),
        "module.exports = () => 'comp3-v2-userB';",
    );
    b(&w, "snap");
    (h, w, comp2_initial, after_a)
}

/// local snap cascades updateDependents on the lane › scenario 3: divergence — two users snap the same lane
/// concurrently › user A`s export should advance the comp2 entry in updateDependents past the initial state
#[test]
fn scenario3_user_a_export_advances_comp2_in_update_dependents() {
    let (_h, _b, comp2_initial, after_a) = scenario3();
    assert_ne!(after_a, comp2_initial);
}

/// local snap cascades updateDependents on the lane › scenario 3: divergence — two users snap the same lane
/// concurrently › user B`s export should be rejected because the lane is diverged
#[test]
fn scenario3_user_b_export_is_rejected_as_diverged() {
    let (_h, user_b, ..) = scenario3();
    user_b.fails("export");
}
