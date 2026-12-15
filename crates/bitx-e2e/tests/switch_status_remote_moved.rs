//! `switch main` from a local lane while main moved on the remote: the offline-first switch checks the remote in the
//! background, which records main's new heads. Their Versions and history must come with them: a remote head of
//! unknown ancestry had status list each component's whole exported history as ready to export (beside "behind"), and
//! export and reset take the same list.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::fs;

fn sha1(s: &str) -> String {
    sha1_smol::Sha1::from(s.as_bytes()).digest().to_string()
}

fn obj_path(scope_dir: &std::path::Path, hash: &str) -> std::path::PathBuf {
    scope_dir.join("objects").join(&hash[..2]).join(&hash[2..])
}

/// main moved on the remote by another workspace (comp1 and comp2 tagged once more there); returns their heads
fn moved_by_other(h: &Helper) -> (String, String) {
    let b = fresh(h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    (
        head(&b, &format!("{R}/comp1")),
        head(&b, &format!("{R}/comp2")),
    )
}

/// main's remote ref at `c1` / `c2` (heads whose Versions the local scope may not have: a heads-only fetch)
fn point_remote_main_at(h: &Helper, c1: &str, c2: &str) {
    let refs = json!([
        { "id": { "scope": R, "name": "comp1" }, "head": c1 },
        { "id": { "scope": R, "name": "comp2" }, "head": c2 },
    ]);
    h.write(&format!(".bit/refs/remotes/{R}/main"), &refs.to_string());
}

fn staged_versions(status: &Value, name: &str) -> Vec<String> {
    status["stagedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| {
            s["id"]
                .as_str()
                .unwrap_or_default()
                .ends_with(&format!("/{name}"))
        })
        .map(|s| {
            s["versions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// comp1 and comp2 tagged and exported twice on main; a local lane with a new component snapped; main tagged ahead and
/// exported from another workspace; back to main
#[test]
fn status_after_switch_to_main_that_moved_lists_nothing_to_export() {
    let h = exported_main(2);
    h.bit("tag --unmodified");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp-on-lane/index.js", "module.exports = 'on lane';");
    h.bit("add comp-on-lane");
    h.bit("snap -m on-lane");

    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");

    let out = sw(&h, "switch main -x");
    // (the offline-first switch: main's heads are refreshed in the background)
    assert!(out.contains("in the background"), "{out}");
    h.settle();

    let status = h.status();
    assert_eq!(
        len(&status["stagedComponents"]),
        0,
        "nothing was made on main here: {status}"
    );
    assert_eq!(len(&status["outdatedComponents"]), 2, "{status}");
    let out = h.bit("export");
    assert!(out.contains("nothing to export"), "{out}");

    h.bit("checkout head -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.3", "{}", h.bitmap());
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 0, "{status}");
    assert_eq!(len(&status["outdatedComponents"]), 0, "{status}");
}

/// main's remote ref at a head whose Version and history the local scope doesn't have (a heads-only fetch that
/// couldn't bring them): only what was made here is unexported - a local tag on comp1 - never the exported history
#[test]
fn a_remote_head_of_unknown_ancestry_leaves_only_local_versions_staged() {
    let h = exported_main(2);
    h.bit("tag --unmodified");
    h.bit("export");
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    let ahead = |name: &str| head(&b, &format!("{R}/{name}"));
    h.bit("tag comp1 --unmodified");
    let refs = json!([
        { "id": { "scope": R, "name": "comp1" }, "head": ahead("comp1") },
        { "id": { "scope": R, "name": "comp2" }, "head": ahead("comp2") },
    ]);
    h.write(&format!(".bit/refs/remotes/{R}/main"), &refs.to_string());

    let status = h.status();
    let staged = status["stagedComponents"].as_array().unwrap();
    assert!(
        !staged
            .iter()
            .any(|s| s["id"].as_str().unwrap_or_default().contains("comp2")),
        "comp2 has nothing made here: {status}"
    );
    for s in staged {
        assert_eq!(
            s["versions"],
            json!(["0.0.3"]),
            "only comp1's local tag: {status}"
        );
    }
    // comp1's local tag is beside a remote head it can't trace: export refuses it, and never offers comp2's history
    let out = h.run("export --dry-run").out;
    assert!(
        !out.contains("comp2") && !out.contains("0.0.1") && !out.contains("0.0.2"),
        "{out}"
    );
}

/// An interrupted head refresh: the remote's Component merged in (its head a version the local scope doesn't have)
/// while the ref still points at the old, known head. Nothing was made here: nothing is staged or merge-pending, lane
/// create isn't refused, and reset takes nothing - the remote's version stays in the Component.
#[test]
fn component_merged_before_ref_written_lists_nothing() {
    let h = exported_main(2);
    moved_by_other(&h);
    for name in ["comp1", "comp2"] {
        let hash = sha1(&format!("{R}/{name}"));
        fs::copy(
            obj_path(&h.root.join(R), &hash),
            obj_path(&h.ws.join(".bit"), &hash),
        )
        .unwrap();
    }
    let st = h.status();
    assert_eq!(
        len(&st["stagedComponents"]),
        0,
        "nothing was made here: {st}"
    );
    assert_eq!(len(&st["mergePendingComponents"]), 0, "{st}");
    let out = h.run("export --dry-run");
    assert!(out.out.contains("nothing to export"), "{}", out.out);
    let _ = h.run("reset --all");
    let c = cat(&h, &format!("{R}/comp1"));
    assert!(
        c["versions"].get("0.0.2").is_some(),
        "the remote's 0.0.2 stays: {c}"
    );
    let lc = h.run("lane create dev");
    assert!(lc.ok, "{}", lc.out);
}

/// tag, reset, tag again: the re-tag is local, and stays staged with a remote ref of unknown ancestry; reset takes it
/// back, and only it
#[test]
fn reset_then_retag_stays_staged_with_unknown_ref() {
    let h = exported_main(2);
    h.bit("tag comp1 --unmodified");
    h.bit("reset --all");
    h.bit("tag comp1 --unmodified");
    let (c1, c2) = moved_by_other(&h);
    point_remote_main_at(&h, &c1, &c2);
    assert!(!has_object(&h, &c1));
    let st = h.status();
    assert_eq!(
        staged_versions(&st, "comp1"),
        vec!["0.0.2".to_string()],
        "{st}"
    );
    assert!(staged_versions(&st, "comp2").is_empty(), "{st}");
    h.bit("reset --all");
    let st = h.status();
    assert_eq!(len(&st["stagedComponents"]), 0, "{st}");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1", "{}", h.bitmap());
}

/// two snaps on main (marked by hash): both stay staged with a remote ref of unknown ancestry, and lane create takes
/// them along
#[test]
fn two_local_snaps_stay_staged_with_unknown_ref() {
    let h = exported_main(2);
    h.bit("snap comp1 --unmodified -m one");
    h.bit("snap comp1 --unmodified -m two");
    let (c1, c2) = moved_by_other(&h);
    point_remote_main_at(&h, &c1, &c2);
    let st = h.status();
    assert_eq!(staged_versions(&st, "comp1").len(), 2, "{st}");
    assert!(staged_versions(&st, "comp2").is_empty(), "{st}");
    let lc = h.run("lane create dev2");
    assert!(lc.ok, "{}", lc.out);
}

/// a local tag, then `import --objects` merging the remote's Component, then a ref of unknown ancestry: only the
/// local tag is staged, never the exported 0.0.1
#[test]
fn local_tag_survives_import_objects_then_unknown_ref() {
    let h = exported_main(2);
    h.bit("tag comp1 --unmodified");
    let (c1, c2) = moved_by_other(&h);
    let _ = h.run(&format!("import {R}/comp1 {R}/comp2 --objects"));
    h.settle();
    point_remote_main_at(&h, &c1, &c2);
    let st = h.status();
    assert_eq!(
        staged_versions(&st, "comp1"),
        vec!["0.0.2".to_string()],
        "{st}"
    );
}

/// the remote gone (offline) during the switch and its background refresh: the refs stay, nothing is staged
#[test]
fn switch_back_while_remote_unreachable() {
    let h = exported_main(2);
    h.bit("tag --unmodified");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp-on-lane/index.js", "module.exports = 'on lane';");
    h.bit("add comp-on-lane");
    h.bit("snap -m on-lane");
    moved_by_other(&h);
    let remote = h.root.join(R);
    let away = h.root.join("remote-away");
    fs::rename(&remote, &away).unwrap();
    let out = h.run("switch main -x");
    settle();
    h.settle();
    let st = h.status();
    fs::rename(&away, &remote).unwrap();
    assert!(out.ok, "{}", out.out);
    assert_eq!(len(&st["stagedComponents"]), 0, "{st}");
}

/// `lane merge --no-squash` into main fast-forwards it to the lane's snaps. Legacy lists every one of them as staged
/// (by divergence from the remote ref; it marks only the head local) and throws TargetHeadNotFound when the ref's
/// version is unknown. bitx marks every version the merge brought, so with a ref of unknown ancestry (its leniency)
/// it lists the same snaps as with a known one.
#[test]
fn lane_merged_no_squash_with_unknown_ref() {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified -m a");
    h.bit("snap comp1 --unmodified -m b");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, "lane merge dev -x --no-squash");
    let before = staged_versions(&h.status(), "comp1");
    assert_eq!(before.len(), 2, "both lane snaps: {before:?}");
    point_remote_main_at(&h, &sha1("not-a-version-1"), &sha1("not-a-version-2"));
    let after = staged_versions(&h.status(), "comp1");
    assert_eq!(after, before);
}

/// main here behind the remote (0.0.1, the remote at 0.0.2); a lane forked from the remote's 0.0.2 merged into main
/// here: only the lane's snap is marked local, never the exported 0.0.2. (Status still lists 0.0.2 as staged, as
/// legacy does: main's remote ref here is the stale 0.0.1 - lane merge fetches main only with --fetch-current.)
#[test]
fn x_lane_merge_from_behind_main_marks_only_unexported() {
    let h = exported_main(2);
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    b.bit("lane create dev");
    b.bit("snap comp1 --unmodified -m on-dev");
    b.bit("export");
    let lane_snap = head_of_lane(&b, "dev", "comp1");
    sw(&h, &format!("lane merge {R}/dev -x --no-squash"));
    let c = cat(&h, &format!("{R}/comp1"));
    assert!(
        c["state"]["versions"]["0.0.2"]["local"] != true,
        "0.0.2 was exported by ws2, yet marked local: {}",
        c["state"]
    );
    assert_eq!(
        c["state"]["versions"][lane_snap.as_str()]["local"],
        true,
        "{}",
        c["state"]
    );
}

/// a remote scope without a VersionHistory object (an older scope) whose main moved two tags: the switch's background
/// refresh asks for the heads as components, which builds it (as legacy's scope does), so they're traced - behind 2,
/// nothing staged
#[test]
fn x_remote_without_version_history_moved_two() {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.write("comp-on-lane/index.js", "module.exports = 'on lane';");
    h.bit("add comp-on-lane");
    h.bit("snap -m on-lane");
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("tag --unmodified");
    b.bit("export");
    for n in ["comp1", "comp2"] {
        let _ = fs::remove_file(obj_path(
            &h.root.join(R),
            &sha1(&format!("{R}/{n}:VersionHistory")),
        ));
    }
    sw(&h, "switch main -x");
    h.settle();
    let st = h.status();
    assert_eq!(len(&st["stagedComponents"]), 0, "{st}");
    assert_eq!(len(&st["outdatedComponents"]), 2, "behind 2: {st}");
    h.bit("checkout head -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.3", "{}", h.bitmap());
}

/// a refresh stopped after the refs, before the Components: the head Versions, history and refs are here, the local
/// Components still at the old head. Behind, nothing staged or merge-pending; lane create is fine
#[test]
fn x_crash_after_refs_before_components() {
    let h = exported_main(2);
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    let remote = h.root.join(R);
    let local = h.ws.join(".bit");
    let mut refs = vec![];
    for n in ["comp1", "comp2"] {
        let hd = head(&b, &format!("{R}/{n}"));
        for hash in [hd.clone(), sha1(&format!("{R}/{n}:VersionHistory"))] {
            let d = obj_path(&local, &hash);
            fs::create_dir_all(d.parent().unwrap()).unwrap();
            fs::copy(obj_path(&remote, &hash), d).unwrap();
        }
        refs.push(json!({ "id": { "scope": R, "name": n }, "head": hd }));
    }
    h.write(
        &format!(".bit/refs/remotes/{R}/main"),
        &Value::Array(refs).to_string(),
    );
    let st = h.status();
    assert_eq!(len(&st["stagedComponents"]), 0, "{st}");
    assert_eq!(len(&st["mergePendingComponents"]), 0, "{st}");
    assert_eq!(len(&st["outdatedComponents"]), 2, "{st}");
    let lc = h.run("lane create dev3");
    assert!(lc.ok, "{}", lc.out);
}
