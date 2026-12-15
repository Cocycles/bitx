//! `bit snap` (e2e/harmony/snap.e2e.ts): snaps before tags, snapped dependencies, reset of a snap, a local head
//! behind / diverged from the remote's (import --objects, merge ours/theirs/manual, --no-snap, --resolve, --abort),
//! checkout/diff between snaps, auto-snap of dependents, merging diverged tags, snap --unmodified after delete.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Skipped (not applicable): `snap before tag › should snap successfully` / `then tag › should tag successfully`
//! (output wording only; the state they imply is asserted instead), `merge with merge=* › should succeed and
//! indicate …` / `should indicate that a component was snapped` / `should not show a message about merge-snapped`
//! / `should resolve successfully` / `should abort the merge successfully` (console wording; the resulting state is
//! asserted in the sibling cases).

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; }";
const FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; }";
const COMP3_V2: &str = "module.exports = () => 'comp3 v2';";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a snapshot doesn't race it.
fn settle() {
    settle_all();
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", h.ws.display());
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", snap.display());
}

/// `bit <line>` whose output is JSON (no `--json` appended).
fn raw_json(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    let start = out.find(['[', '{']).unwrap_or(0);
    serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
}

/// `catComponent(id)`: the ModelComponent object.
fn model(h: &Helper, id: &str) -> Value {
    raw_json(h, &format!("cat-component {id}"))
}

/// `getHead(id)`.
fn head(h: &Helper, id: &str) -> String {
    let m = model(h, id);
    m["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {m}"))
        .to_string()
}

/// `catComponent(id@version)`: the Version object (`latest` = the head).
fn version_obj(h: &Helper, id: &str, version: &str) -> Value {
    let m = model(h, id);
    let hash = if version == "latest" {
        m["head"]
            .as_str()
            .unwrap_or_else(|| panic!("no head: {m}"))
            .to_string()
    } else {
        m["versions"][version]
            .as_str()
            .unwrap_or_else(|| panic!("{id}@{version} not in {m}"))
            .to_string()
    };
    raw_json(h, &format!("cat-object {hash}"))
}

fn parents(v: &Value) -> Vec<String> {
    v["parents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(String::from))
        .collect()
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// The `.bitmap` version of `key`, and its scope.
fn bm(h: &Helper, key: &str) -> (String, String) {
    let b = h.bitmap();
    (
        b[key]["version"].as_str().unwrap_or_default().to_string(),
        b[key]["scope"].as_str().unwrap_or_default().to_string(),
    )
}

/// `bitMap.expectToHaveId(key, version, scope)`.
fn expect_bitmap_id(h: &Helper, key: &str, version: &str, scope: &str) {
    let (v, s) = bm(h, key);
    assert_eq!(v, version, ".bitmap {key}: {}", h.bitmap());
    assert_eq!(s, scope, ".bitmap {key}: {}", h.bitmap());
}

/// `.bit/refs/remotes/<remote>/main`: the remote head recorded for `name`.
fn remote_ref_head(h: &Helper, remote: &str, name: &str) -> Option<String> {
    let p = h.path(&format!(".bit/refs/remotes/{remote}/main"));
    let refs: Value = serde_json::from_str(
        &fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap();
    refs.as_array()
        .into_iter()
        .flatten()
        .find(|r| r["id"]["name"] == name && r["id"]["scope"] == remote)
        .and_then(|r| r["head"].as_str().map(String::from))
}

/// `expectStatusToBeClean(exclude)`: every list in `status --json` empty except `exclude` (and the issues).
fn assert_status_clean(h: &Helper, exclude: &[&str]) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        // (changedComponents / modifiedDetails: bitx's breakdown of modifiedComponents, not legacy fields)
        let derived = matches!(k.as_str(), "changedComponents" | "modifiedDetails")
            && exclude.contains(&"modifiedComponents");
        if derived
            || exclude.contains(&k.as_str())
            || k == "componentsWithIssues"
            || k == "currentLaneId"
            || k == "forkedLaneId"
        {
            continue;
        }
        if v.is_array() {
            assert_eq!(len(v), 0, "status.{k} should be empty: {s}");
        }
    }
}

/// `getStagedIdsFromStatus()`: staged ids without the remote scope.
fn staged_ids(h: &Helper, scope: &str) -> Vec<String> {
    h.status()["stagedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            s["id"]
                .as_str()
                .map(|id| id.trim_start_matches(&format!("{scope}/")).to_string())
        })
        .collect()
}

/// `populateComponents(1, _, suffix)` on an existing comp1.
fn rewrite_comp1(h: &Helper, suffix: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
}

fn is_hash(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

// ---------------------------------------------------------------- snap before tag

fn snapped_bar_foo() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("snap bar/foo");
    h
}

/// bit snap command › snap before tag › should save the snap head in the component object; should save the snap
/// hash as a version in .bitmap file; bit status should show the snap as staged
#[test]
fn snap_before_tag() {
    let h = snapped_bar_foo();
    let head = head(&h, "bar/foo");
    assert!(is_hash(&head), "{head}");
    let local = h.listed("my-scope/bar/foo")["localVersion"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(local, head);
    assert_eq!(bm(&h, "bar/foo").0, head, "{}", h.bitmap());
    let staged = h.status()["stagedComponents"].clone();
    assert_eq!(len(&staged), 1, "{staged}");
}

/// bit snap command › snap before tag › then tag › should change the snap head to the newly created version
#[test]
fn snap_before_tag_then_tag() {
    let h = snapped_bar_foo();
    h.write("bar/foo.js", FOO_V2);
    h.bit("tag");
    let m = model(&h, "bar/foo");
    assert!(m["versions"]["0.0.1"].is_string(), "{m}");
    assert_eq!(m["head"], m["versions"]["0.0.1"], "{m}");
}

/// bit snap command › snap before tag › then tag › then snap and tag again › should tag the next version; should
/// change the snap head to the newly created version
#[test]
fn snap_before_tag_then_snap_and_tag_again() {
    let h = snapped_bar_foo();
    h.write("bar/foo.js", FOO_V2);
    h.bit("tag");
    h.bit("snap bar/foo --unmodified");
    h.bit("tag bar/foo --unmodified");
    let m = model(&h, "bar/foo");
    assert!(m["versions"]["0.0.2"].is_string(), "{m}");
    assert_eq!(m["head"], m["versions"]["0.0.2"], "{m}");
    assert_eq!(h.listed("my-scope/bar/foo")["localVersion"], "0.0.2");
}

// ---------------------------------------------------------------- components with dependencies

fn snapped_with_deps() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("snap");
    h
}

/// bit snap command › components with dependencies › should save the dependencies successfully with their snaps
/// as versions; bit status should show them in the "snapped" section
#[test]
fn snapped_dependencies_are_saved_with_snaps() {
    let h = snapped_with_deps();
    let v = version_obj(&h, "comp1", "latest");
    let deps = v["dependencies"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(deps.len(), 1, "{v}");
    assert!(
        is_hash(deps[0]["id"]["version"].as_str().unwrap_or_default()),
        "{v}"
    );
    assert_eq!(len(&h.status()["snappedComponents"]), 3);
}

/// bit snap command › components with dependencies › tagging the components › --all flag should include the
/// snapped components
#[test]
fn tag_all_includes_snapped() {
    let h = snapped_with_deps();
    h.bit("tag");
    for i in 1..=3 {
        assert_eq!(h.listed(&format!("{R}/comp{i}"))["localVersion"], "0.0.1");
    }
}

/// bit snap command › components with dependencies › tagging the components › --snapped flag should include the
/// snapped components
#[test]
fn tag_snapped_includes_snapped() {
    let h = snapped_with_deps();
    h.bit("tag --snapped");
    for i in 1..=3 {
        assert_eq!(h.listed(&format!("{R}/comp{i}"))["localVersion"], "0.0.1");
    }
}

// ---------------------------------------------------------------- untag a snap

/// bit snap command › untag a snap › untag the head snap › should change the head to the first snap; should remove
/// the snap from the state.versions array
#[test]
fn reset_head_of_a_snap() {
    let h = Helper::new();
    h.bar_foo();
    // legacy snaps `--unmodified` twice (see `snap_before_tag_then_snap_and_tag_again` for the flag)
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap bar/foo");
    let first = head(&h, "bar/foo");
    h.write("bar/foo.js", FOO_V3);
    h.bit("snap bar/foo");
    h.bit("reset bar/foo --head");
    let m = model(&h, "bar/foo");
    assert_eq!(m["head"], first.as_str(), "{m}");
    assert_eq!(
        m["state"]["versions"].as_object().map(|o| o.len()),
        Some(1),
        "{m}"
    );
}

// ---------------------------------------------------------------- local and remote do not have the same head

struct Diverge {
    h: Helper,
    after_first: PathBuf,
    first: String,
    second: String,
}

/// snapA exported, then snapB (v2) exported; `after_first` is the workspace right after snapA's export.
fn two_exported_snaps() -> Diverge {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap bar/foo");
    let first = head(&h, "bar/foo");
    h.bit("export");
    let after_first = snapshot(&h, "after-first");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap bar/foo");
    let second = head(&h, "bar/foo");
    h.bit("export");
    Diverge {
        h,
        after_first,
        first,
        second,
    }
}

/// bit snap command › local and remote do not have the same head › when the local is behind the remote › import
/// only objects › should write the head of the remote component; should not change the version/snap in .bitmap;
/// bit status should show pending updates
#[test]
fn behind_import_objects() {
    let d = two_exported_snaps();
    let h = &d.h;
    restore(h, &d.after_first);
    h.bit(&format!("import {R}/bar/foo --objects"));
    assert_eq!(
        remote_ref_head(h, R, "bar/foo").as_deref(),
        Some(d.second.as_str())
    );
    expect_bitmap_id(h, "bar/foo", &d.first, R);
    let s = h.status();
    assert_eq!(len(&s["outdatedComponents"]), 1, "{s}");
    let text = s["outdatedComponents"].to_string();
    assert!(
        text.contains(&d.first) || text.contains(&d.second),
        "the outdated entry names the versions: {s}"
    );
}

/// bit snap command › local and remote do not have the same head › when the local is behind the remote › import
/// (and merge) › should write the head of the remote component; should change the version/snap in .bitmap; bit
/// status should be clean
#[test]
fn behind_import_and_merge() {
    let d = two_exported_snaps();
    let h = &d.h;
    restore(h, &d.after_first);
    h.bit(&format!("import {R}/bar/foo"));
    assert_eq!(
        remote_ref_head(h, R, "bar/foo").as_deref(),
        Some(d.second.as_str())
    );
    expect_bitmap_id(h, "bar/foo", &d.second, R);
    assert_status_clean(h, &["snappedComponents"]);
}

/// local snapA => snapB(v3) while the remote has snapA => snapC(v2). `local` is the workspace at that point.
struct Diverged {
    d: Diverge,
    local_head: String,
    local: PathBuf,
}

fn diverged() -> Diverged {
    let d = two_exported_snaps();
    restore(&d.h, &d.after_first);
    d.h.write("bar/foo.js", FOO_V3);
    d.h.bit("snap");
    let local_head = head(&d.h, "bar/foo");
    let local = snapshot(&d.h, "local");
    Diverged {
        d,
        local_head,
        local,
    }
}

/// `diverged` + `import --objects`.
fn diverged_with_objects() -> Diverged {
    let x = diverged();
    x.d.h.bit(&format!("import {R}/bar/foo --objects"));
    x
}

/// bit snap command › local and remote do not have the same head › when the local is diverged from the remote ›
/// should prevent exporting the component
#[test]
fn diverged_export_is_refused() {
    let x = diverged();
    let h = &x.d.h;
    h.fails("export");
    // the remote keeps its head
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo --objects"));
    assert_eq!(
        remote_ref_head(&b, R, "bar/foo").as_deref(),
        Some(x.d.second.as_str())
    );
}

/// bit snap command › local and remote do not have the same head › when the local is diverged from the remote ›
/// importing with --object flag › should not change the head in the Component object; should write the head of the
/// remote component; bit status should show the component as pending merge
#[test]
fn diverged_import_objects() {
    let x = diverged_with_objects();
    let h = &x.d.h;
    assert_eq!(head(h, "bar/foo"), x.local_head);
    assert_eq!(
        remote_ref_head(h, R, "bar/foo").as_deref(),
        Some(x.d.second.as_str())
    );
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
    for key in [
        "outdatedComponents",
        "newComponents",
        "modifiedComponents",
        "invalidComponents",
    ] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
}

/// bit snap command › local and remote do not have the same head › when the local is diverged from the remote ›
/// import without any flag › should stop the process and throw a descriptive error suggesting to use --merge flag
#[test]
fn diverged_import_without_flag_is_refused() {
    let x = diverged();
    let h = &x.d.h;
    restore(h, &x.local);
    h.fails(&format!("import {R}/bar/foo"));
    assert_eq!(head(h, "bar/foo"), x.local_head);
    assert_eq!(h.read("bar/foo.js"), FOO_V3);
    expect_bitmap_id(h, "bar/foo", &x.local_head, R);
}

/// bit snap command › … diverged › merge with merge=ours flag › without --no-snap flag › should not change the
/// files on the filesystem; should generate a snap-merge snap with two parents, the local and the remote; should
/// add a descriptive message about the merge; should update bitmap snap
#[test]
fn merge_ours_snaps() {
    let x = diverged_with_objects();
    let h = &x.d.h;
    h.bit("merge bar/foo --auto-merge-resolve ours");
    assert_eq!(h.read("bar/foo.js"), FOO_V3);
    let last = version_obj(h, &format!("{R}/bar/foo"), "latest");
    let p = parents(&last);
    assert_eq!(p.len(), 2, "{last}");
    assert!(
        p.contains(&x.d.second) && p.contains(&x.local_head),
        "{last}"
    );
    let msg = last["log"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains(&format!("merge {R}/main")), "{msg}");
    let head = head(h, "bar/foo");
    expect_bitmap_id(h, "bar/foo", &head, R);
}

/// bit snap command › … diverged › merge with merge=ours flag › with --no-snap flag › should not change the files
/// on the filesystem; should not generate a snap-merge snap with two parents; should leave the components in a
/// state of resolved but not snapped; should not update bitmap
#[test]
fn merge_ours_no_snap() {
    let x = diverged_with_objects();
    let h = &x.d.h;
    let before = head(h, "bar/foo");
    h.bit("merge bar/foo --auto-merge-resolve ours --no-snap");
    assert_eq!(h.read("bar/foo.js"), FOO_V3);
    let last = version_obj(h, &format!("{R}/bar/foo"), "latest");
    assert_eq!(parents(&last).len(), 1, "{last}");
    let s = h.status();
    assert_eq!(len(&s["componentsDuringMergeState"]), 1, "{s}");
    assert_eq!(len(&s["mergePendingComponents"]), 0, "{s}");
    expect_bitmap_id(h, "bar/foo", &before, R);
}

/// bit snap command › … diverged › merge with merge=ours flag › with --no-snap flag › generating merge-snap by merge
/// --resolve flag › bit status should not show the component as during merge state; should generate a snap-merge
/// snap with two parents, the local and the remote; should update bitmap snap
#[test]
fn merge_ours_no_snap_then_resolve() {
    let x = diverged_with_objects();
    let h = &x.d.h;
    h.bit("merge bar/foo --auto-merge-resolve ours --no-snap");
    h.bit("merge bar/foo --resolve");
    let s = h.status();
    for key in [
        "componentsDuringMergeState",
        "modifiedComponents",
        "outdatedComponents",
        "mergePendingComponents",
    ] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
    let last = version_obj(h, &format!("{R}/bar/foo"), "latest");
    assert_eq!(parents(&last).len(), 2, "{last}");
    let head = head(h, "bar/foo");
    expect_bitmap_id(h, "bar/foo", &head, R);
}

/// bit snap command › … diverged › merge with merge=theirs flag › should change the files on the filesystem
/// according to the remote version; should generate a snap-merge snap with two parents; should add a descriptive
/// message about the merge; should update bitmap snap
#[test]
fn merge_theirs() {
    let x = diverged_with_objects();
    let h = &x.d.h;
    h.bit("merge bar/foo --auto-merge-resolve theirs");
    assert_eq!(h.read("bar/foo.js"), FOO_V2);
    let last = version_obj(h, &format!("{R}/bar/foo"), "latest");
    let p = parents(&last);
    assert_eq!(p.len(), 2, "{last}");
    assert!(
        p.contains(&x.d.second) && p.contains(&x.local_head),
        "{last}"
    );
    let msg = last["log"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains(&format!("merge {R}/main")), "{msg}");
    let head = head(h, "bar/foo");
    expect_bitmap_id(h, "bar/foo", &head, R);
}

/// `diverged_with_objects` + `merge --manual`; also the snapshot of that conflicted workspace.
fn manual_conflict() -> (Diverged, PathBuf) {
    let x = diverged_with_objects();
    x.d.h.bit("merge bar/foo --manual");
    let s = snapshot(&x.d.h, "conflicts");
    (x, s)
}

/// bit snap command › … diverged › merge with merge=manual flag › should change the files on the filesystem and
/// mark the conflicts properly; should not change bitmap version; should not generate a new merge-snap; bit status
/// should show it as component with conflict and modified but not as pending update; should block checking out the
/// component
#[test]
fn merge_manual_leaves_conflicts() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    let content = h.read("bar/foo.js");
    assert!(
        content.contains(&format!("<<<<<<< {} (current)", x.local_head)),
        "{content}"
    );
    assert!(content.contains(FOO_V3), "{content}");
    assert!(content.contains("======="), "{content}");
    assert!(content.contains(FOO_V2), "{content}");
    assert!(
        content.contains(&format!(">>>>>>> {} (incoming)", x.d.second)),
        "{content}"
    );
    expect_bitmap_id(h, "bar/foo", &x.local_head, R);
    assert_eq!(head(h, "bar/foo"), x.local_head);
    let s = h.status();
    assert_eq!(len(&s["componentsDuringMergeState"]), 1, "{s}");
    assert_eq!(len(&s["modifiedComponents"]), 1, "{s}");
    assert_eq!(len(&s["outdatedComponents"]), 0, "{s}");
    assert_eq!(len(&s["mergePendingComponents"]), 0, "{s}");
    h.fails(&format!("checkout {} bar/foo --manual", x.d.first));
    expect_bitmap_id(h, "bar/foo", &x.local_head, R);
}

fn assert_two_parents(x: &Diverged) {
    let last = version_obj(&x.d.h, &format!("{R}/bar/foo"), "latest");
    let p = parents(&last);
    assert_eq!(p.len(), 2, "{last}");
    assert!(
        p.contains(&x.d.second) && p.contains(&x.local_head),
        "{last}"
    );
}

/// bit snap command › … merge=manual › tagging or snapping the component › should allow tagging the component
/// successfully and add two parents to the Version object
#[test]
fn merge_manual_then_tag() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.write("bar/foo.js", "");
    h.bit("tag bar/foo");
    assert_eq!(h.listed(&format!("{R}/bar/foo"))["localVersion"], "0.0.1");
    assert_two_parents(&x);
}

/// bit snap command › … merge=manual › tagging or snapping the component › should include the component when
/// running bit tag --all
#[test]
fn merge_manual_then_tag_all() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.write("bar/foo.js", "");
    h.bit("tag");
    assert_eq!(h.listed(&format!("{R}/bar/foo"))["localVersion"], "0.0.1");
    assert_two_parents(&x);
}

/// bit snap command › … merge=manual › tagging or snapping the component › should allow snapping the component
/// successfully and add two parents to the Version object
#[test]
fn merge_manual_then_snap() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.write("bar/foo.js", "");
    h.bit("snap bar/foo");
    assert_two_parents(&x);
}

/// bit snap command › … merge=manual › removing the component › bit status should not show the component
#[test]
fn merge_manual_then_remove() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.bit("remove bar/foo -f --silent");
    let s = h.status();
    assert!(!s.to_string().contains("bar/foo"), "{s}");
}

/// bit snap command › … merge=manual › un-tagging the component › bit status should not show the component as a
/// component with conflicts but as modified
#[test]
fn merge_manual_then_reset() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.write("bar/foo.js", "");
    h.bit("reset bar/foo");
    let s = h.status();
    assert_eq!(len(&s["componentsDuringMergeState"]), 0, "{s}");
    assert_eq!(len(&s["modifiedComponents"]), 1, "{s}");
    assert_eq!(len(&s["mergePendingComponents"]), 0, "{s}");
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
}

/// bit snap command › … merge=manual › resolving the merge › bit status should not show the component as if it has
/// conflicts; should generate a snap-merge snap with two parents, the local and the remote; should update bitmap snap
#[test]
fn merge_manual_then_resolve() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.write("bar/foo.js", FOO_V3);
    h.bit("merge bar/foo --resolve");
    let s = h.status();
    for key in [
        "componentsDuringMergeState",
        "modifiedComponents",
        "outdatedComponents",
        "mergePendingComponents",
    ] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
    assert_two_parents(&x);
    let head = head(h, "bar/foo");
    expect_bitmap_id(h, "bar/foo", &head, R);
}

/// bit snap command › … merge=manual › aborting the merge › bit status should show the same state as before the
/// merge; should not change the version in .bitmap; should reset the changes the merge done on the filesystem
#[test]
fn merge_manual_then_abort() {
    let (x, _) = manual_conflict();
    let h = &x.d.h;
    h.bit("merge bar/foo --abort");
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
    for key in [
        "componentsDuringMergeState",
        "modifiedComponents",
        "outdatedComponents",
    ] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
    expect_bitmap_id(h, "bar/foo", &x.local_head, R);
    assert_eq!(h.read("bar/foo.js"), FOO_V3);
}

// ---------------------------------------------------------------- checkout and diff for snaps

fn two_snaps() -> (Helper, String, String) {
    let h = Helper::new();
    h.bar_foo();
    h.bit("snap");
    let first = head(&h, "bar/foo");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap");
    let second = head(&h, "bar/foo");
    (h, first, second)
}

/// bit snap command › bit checkout and bit diff for snaps › snap, change and then snap › bit diff should show the
/// differences
#[test]
fn diff_between_snaps() {
    let (h, first, second) = two_snaps();
    let diff = h.bit(&format!("diff bar/foo {first}"));
    // one version given: that snap against the workspace, which is the second snap's content
    let _ = second;
    assert!(diff.contains(&format!("-{FOO_FIXTURE}")), "{diff}");
    assert!(diff.contains(&format!("+{FOO_V2}")), "{diff}");
}

/// bit snap command › bit checkout and bit diff for snaps › snap, change and then snap › bit checkout › should
/// checkout to the first snap; bit checkout head › should checkout to the latest (second) snap
#[test]
fn checkout_between_snaps() {
    let (h, first, second) = two_snaps();
    h.bit(&format!("checkout {first} bar/foo"));
    assert_eq!(h.read("bar/foo.js"), FOO_FIXTURE);
    assert_eq!(bm(&h, "bar/foo").0, first);
    h.bit("checkout head bar/foo");
    assert_eq!(h.read("bar/foo.js"), FOO_V2);
    assert_eq!(bm(&h, "bar/foo").0, second);
}

// ---------------------------------------------------------------- auto snap

fn auto_snapped() -> (Helper, String) {
    let h = snapped_with_deps();
    h.write("comp3/index.js", COMP3_V2);
    let s = h.status();
    assert_eq!(
        len(&s["autoTagPendingComponents"]),
        2,
        "components pending auto-tag: {s}"
    );
    h.bit("snap comp3");
    let comp3 = head(&h, "comp3");
    (h, comp3)
}

fn flattened_has(v: &Value, name: &str, scope: &str, version: &str) -> bool {
    v["flattenedDependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["name"] == name && d["scope"] == scope && d["version"] == version)
}

/// bit snap command › auto snap › should auto snap the dependencies and the nested dependencies; should update the
/// dependencies and the flattenedDependencies of the dependent (and of the dependent of the dependent) with the new
/// versions; bit-status should show them all as staged and not modified
#[test]
fn auto_snap_updates_dependents() {
    let (h, comp3) = auto_snapped();
    let comp2 = version_obj(&h, "comp2", "latest");
    assert_eq!(comp2["dependencies"][0]["id"]["name"], "comp3", "{comp2}");
    assert_eq!(
        comp2["dependencies"][0]["id"]["version"],
        comp3.as_str(),
        "{comp2}"
    );
    assert!(flattened_has(&comp2, "comp3", R, &comp3), "{comp2}");

    let comp1 = version_obj(&h, "comp1", "latest");
    let comp2_head = head(&h, "comp2");
    assert_eq!(comp1["dependencies"][0]["id"]["name"], "comp2", "{comp1}");
    assert_eq!(
        comp1["dependencies"][0]["id"]["version"],
        comp2_head.as_str(),
        "{comp1}"
    );
    assert!(flattened_has(&comp1, "comp3", R, &comp3), "{comp1}");
    assert!(flattened_has(&comp1, "comp2", R, &comp2_head), "{comp1}");

    assert_eq!(len(&h.status()["modifiedComponents"]), 0);
    let staged = staged_ids(&h, R);
    for c in ["comp1", "comp2", "comp3"] {
        assert!(staged.contains(&c.to_string()), "{c} staged: {staged:?}");
    }
}

/// bit snap command › auto snap › importing the component to another scope › should use the updated dependencies
/// and print the results from the latest versions
#[test]
fn auto_snap_imported_elsewhere_uses_the_new_versions() {
    let (h, _) = auto_snapped();
    h.bit("export");
    let b = h.another_workspace("ws2", "my-scope");
    b.bit(&format!("import {R}/*"));
    let dir = b.bitmap()["comp1"]["rootDir"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| panic!("{}", b.bitmap()));
    // legacy's e2e workspaces are `bit init --no-package-json`: no `"type": "module"` package.json at the root
    let _ = fs::remove_file(b.path("package.json"));
    b.write(
        "app.cjs",
        &format!("const comp1 = require('./{dir}');\nconsole.log(comp1())"),
    );
    let out = Command::new("node")
        .arg("app.cjs")
        .current_dir(&b.ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node app.js: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "comp1 and comp2 and comp3 v2"
    );
}

// ---------------------------------------------------------------- tag after tag

/// bit snap command › tag after tag › should not fetch previous version files for performance reasons, only the
/// latest
#[test]
fn import_fetches_only_the_latest_version() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    rewrite_comp1(&h, " v2");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "my-scope");
    b.bit(&format!("import {R}/comp1"));
    let m = model(&b, &format!("{R}/comp1"));
    let first = m["versions"]["0.0.1"]
        .as_str()
        .unwrap_or_else(|| panic!("{m}"))
        .to_string();
    b.fails(&format!("cat-object {first}"));
    let latest = m["versions"]["0.0.2"]
        .as_str()
        .unwrap_or_else(|| panic!("{m}"))
        .to_string();
    b.bit(&format!("cat-object {latest}"));
}

// ---------------------------------------------------------------- merge tags

struct MergeTags {
    h: Helper,
    head_before_diverge: String,
}

/// comp1@0.0.1 exported; 0.0.2 (v2) exported from a later state; the earlier state tags 0.0.3 (v3) and fetches.
fn merge_tags() -> MergeTags {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let head_before_diverge = head(&h, "comp1");
    let first = snapshot(&h, "first-tag");
    rewrite_comp1(&h, " v2");
    h.bit("tag");
    h.bit("export");
    restore(&h, &first);
    rewrite_comp1(&h, " v3");
    h.bit("tag --ver 0.0.3");
    // legacy's `bit import` (no ids: fetch the objects of the workspace's components); see
    // `import_without_ids_fetches_objects` for the plain form
    h.bit(&format!("import {R}/comp1 --objects"));
    MergeTags {
        h,
        head_before_diverge,
    }
}

/// bit snap command › merge tags › should prevent exporting the component (and not delete versions); bit status
/// should suggest running either "bit reset" or "bit merge" (asserted as: the component is pending merge)
#[test]
fn merge_tags_export_is_refused() {
    let m = merge_tags();
    let h = &m.h;
    h.fails("export");
    let first = model(h, "comp1")["versions"]["0.0.1"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit(&format!("cat-object {first}"));
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
}

/// bit snap command › merge tags › bit reset a diverge component › reset all local versions › should change the
/// head to point to the parent of the untagged version not to the remote head; bit status after untag should show
/// the component not only as modified but also as outdated
#[test]
fn merge_tags_reset_all() {
    let m = merge_tags();
    let h = &m.h;
    h.bit("tag --ver 0.0.4 --unmodified");
    // legacy `bit reset --silent` (no ids: all); bitx has no --silent, its non-interactive form is --all
    h.bit("reset --all");
    let head = head(h, "comp1");
    let remote = remote_ref_head(h, R, "comp1").unwrap();
    assert_ne!(head, remote);
    assert_eq!(head, m.head_before_diverge);
    let s = h.status();
    assert_eq!(len(&s["modifiedComponents"]), 1, "{s}");
    assert_eq!(len(&s["outdatedComponents"]), 1, "{s}");
    assert_status_clean(h, &["modifiedComponents", "outdatedComponents"]);
}

/// bit snap command › merge tags › bit reset a diverge component › reset only head › should change the head to
/// point to the parent of the head and not to the remote head
#[test]
fn merge_tags_reset_head() {
    let m = merge_tags();
    let h = &m.h;
    let v3 = head(h, "comp1");
    h.bit("tag --ver 0.0.4 --unmodified");
    h.bit("reset --all --head");
    let head = head(h, "comp1");
    let remote = remote_ref_head(h, R, "comp1").unwrap();
    assert_ne!(head, remote);
    assert_eq!(head, v3);
}

// ---------------------------------------------------------------- snap --unmodified after soft-remove

/// bit snap command › snap with --unmodified after soft-remove › should indicate that the component was removed
/// successfully; should not show the component as changed (asserted as: the new snap records the removal and the
/// component stays deleted)
#[test]
fn snap_unmodified_after_delete() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    let before = head(&h, "comp1");
    h.bit("delete comp1 --silent");
    h.bit("snap --unmodified");
    let after = head(&h, &format!("{R}/comp1"));
    assert_ne!(before, after, "the removal is snapped");
    let v = raw_json(&h, &format!("cat-object {after}"));
    let removed = v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == "teambit.component/remove")
        .map(|e| e["config"]["removed"] == true)
        .unwrap_or(false);
    assert!(removed, "the snap records the removal: {v}");
    assert!(
        !h.bitmap().as_object().unwrap().contains_key("comp1"),
        "{}",
        h.bitmap()
    );
}

/// bit snap command › merge tags (setup step `importAllComponents()`: `bit import` with no ids fetches the objects of
/// every workspace component)
#[test]
fn import_without_ids_fetches_objects() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let first = snapshot(&h, "first-tag");
    rewrite_comp1(&h, " v2");
    h.bit("tag");
    h.bit("export");
    let latest = head(&h, "comp1");
    restore(&h, &first);
    h.bit("import");
    assert_eq!(
        remote_ref_head(&h, R, "comp1").as_deref(),
        Some(latest.as_str())
    );
    assert_eq!(
        h.read("comp1/index.js"),
        "module.exports = () => 'comp1';",
        "objects only: the files are kept"
    );
}
