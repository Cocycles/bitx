//! Merging diverged lanes (e2e/harmony/lanes/merge-lanes-diverge.e2e.ts): a lane that diverged from main gets main's
//! updates by `lane merge main` (one merge snap staged, nothing pending), then the lane is merged into main with and
//! without squash; a merge with `--no-auto-snap` leaves the components modified; and file changes of one lane
//! (including a file added only there) are merged into another lane.
//! Assertions are on state: `status --json`, `cat-component`, `lane show --json`, files and the merged code's output.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `bit status --lanes` printing "comp1 ... main is ahead by 1 snaps" is asserted through
//! `status --lanes --json` (`pendingUpdatesFromMain`); `bit diff`'s output is asserted on the diffed lines (code, not
//! wording). Lane merges pass `-x` (no dependency installation; legacy's helper merges without a build).
//! `populateComponents` is written as legacy's fixture after `link` rewired it: `require('@<scope>/compN')` and a
//! template literal, so the diffed lines match legacy's. legacy's `app.js` is written as `app.cjs`: bitx's workspace
//! package.json declares `"type": "module"`.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so a snapshot doesn't race it.
fn settle() {
    settle_all();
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

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &Path) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// `populateComponents(count, _, suffix)` (rewired): comp1 requires comp2 … requires compN; returns the app output
/// (`comp1<suffix> and comp2<suffix> …`). Components already tracked are only rewritten.
fn populate(h: &Helper, count: usize, suffix: &str) -> String {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
    (1..=count)
        .map(|i| format!("comp{i}{suffix}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// `getHead(id)`: the component's head in the local scope (`cat-component`).
fn head(h: &Helper, id: &str) -> String {
    let c: Value = serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap();
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the local lane's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let show = h.json(&format!("lane show {lane}"));
    show["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {show}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id@version)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

fn parents(v: &Value) -> Vec<String> {
    v["parents"]
        .as_array()
        .unwrap_or_else(|| panic!("no parents: {v}"))
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

// ------------------------------------------------------------------------------------------------------------------
// getting updates from main when lane is diverge

struct Diverged {
    h: Helper,
    comp2_head_on_main: String,
    before_merge: PathBuf,
}

/// 2 components tagged and exported on main; lane dev rewrites them (version2), snaps, exports; main rewrites them
/// (version3), snaps, exports; back on the lane workspace, `bit import`.
fn diverged() -> Diverged {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    populate(&h, 2, "version2");
    h.bit("snap");
    h.bit("export");
    let on_lane = snapshot(&h, "on-lane");
    h.bit("switch main -x");
    settle();
    populate(&h, 2, "version3");
    h.bit("snap");
    let comp2_head_on_main = head(&h, &format!("{R}/comp2"));
    h.bit("export");
    restore(&h, &on_lane);
    h.bit("import -x");
    let before_merge = snapshot(&h, "before-merge");
    Diverged {
        h,
        comp2_head_on_main,
        before_merge,
    }
}

/// getting updates from main when lane is diverge › bit import should not bring the latest main objects
#[test]
fn import_on_a_diverged_lane_does_not_bring_main_objects() {
    let d = diverged();
    assert_ne!(head(&d.h, &format!("{R}/comp2")), d.comp2_head_on_main);
}

/// getting updates from main when lane is diverge › bit status should indicate that the main is ahead
/// (`comp1 ... main is ahead by 1 snaps`: `pendingUpdatesFromMain` of `status --lanes`)
#[test]
fn status_lanes_shows_main_is_ahead() {
    let d = diverged();
    let s = d.h.json("status --lanes");
    let pending = s["pendingUpdatesFromMain"]
        .as_array()
        .unwrap_or_else(|| panic!("no pendingUpdatesFromMain: {s}"));
    let comp1 = pending
        .iter()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.starts_with(&format!("{R}/comp1")))
        })
        .unwrap_or_else(|| panic!("comp1 is not pending updates from main: {s}"));
    let ahead = &comp1["divergeData"]["snapsOnTargetOnly"];
    let ahead = ahead
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or_else(|| len(ahead));
    assert_eq!(ahead, 1, "main should be ahead by 1 snap: {comp1}");
}

/// `diverged`, then `lane merge main --auto-merge-resolve theirs` (snapshot `afterMergeToMain`).
fn merged_main_into_lane() -> (Diverged, PathBuf) {
    let d = diverged();
    d.h.bit(&format!(
        "lane merge {R}/main --auto-merge-resolve theirs -x"
    ));
    let after = snapshot(&d.h, "after-merge-to-main");
    (d, after)
}

/// getting updates from main when lane is diverge › merging the lane › bit status should show one staging version
/// (the merge-snap); bit status should not show the components in pending-merge
#[test]
fn merging_main_into_the_diverged_lane_stages_one_merge_snap() {
    let (d, _) = merged_main_into_lane();
    let s = d.h.status();
    let staged = s["stagedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next() == Some(&format!("{R}/comp2")))
        })
        .unwrap_or_else(|| panic!("comp2 is not staged: {s}"))
        .clone();
    let versions: Vec<String> = staged["versions"]
        .as_array()
        .unwrap_or_else(|| panic!("no versions: {staged}"))
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(versions.len(), 1, "{staged}");
    assert!(
        versions.contains(&head_of_lane(&d.h, "dev", "comp2")),
        "{versions:?}"
    );
    assert_eq!(len(&s["mergePendingComponents"]), 0, "{s}");
}

/// getting updates from main when lane is diverge › merging the lane › switching to main and merging the lane to main
/// without squash › head should have two parents; bit reset should not throw
#[test]
fn merging_the_lane_into_main_without_squash() {
    let (d, _) = merged_main_into_lane();
    d.h.bit("switch main -x");
    settle();
    d.h.bit("lane merge dev --no-squash -x");
    assert_eq!(parents(&cat(&d.h, "comp1@latest")).len(), 2);
    d.h.bit("reset --all");
}

/// getting updates from main when lane is diverge › merging the lane › switching to main and merging the lane to main
/// (with squash) › head should have one parents, which is the previous main head
#[test]
fn merging_the_lane_into_main_with_squash() {
    let (d, after) = merged_main_into_lane();
    restore(&d.h, &after);
    d.h.bit("switch main -x");
    settle();
    let before_merge_head = head(&d.h, "comp1");
    d.h.bit("lane merge dev -x");
    assert_eq!(parents(&cat(&d.h, "comp1@latest")), vec![before_merge_head]);
}

/// getting updates from main when lane is diverge › merge the lane without snapping › should show the during-merge as
/// modified; bit diff should show the diff between the .bitmap version and the currently merged version
#[test]
fn merge_without_snapping_leaves_the_components_modified() {
    let d = diverged();
    restore(&d.h, &d.before_merge);
    d.h.bit(&format!(
        "lane merge {R}/main --auto-merge-resolve theirs --no-auto-snap -x"
    ));
    let s = d.h.status();
    assert_eq!(len(&s["modifiedComponents"]), 2, "{s}");
    let diff = d.h.bit("diff");
    assert!(
        diff.contains("-module.exports = () => `comp1version2 and ${comp2()}`;"),
        "{diff}"
    );
    assert!(
        diff.contains("+module.exports = () => `comp1version3 and ${comp2()}`;"),
        "{diff}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// merge file changes from one lane to another

/// 3 components snapped and exported on lane dev; lane dev2 rewrites them (` v2`), adds comp1/new-file.ts, snaps and
/// exports; the dev workspace merges `<remote>/dev2` and compiles. Returns the expected app output.
fn merged_file_changes() -> (Helper, String) {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let author = snapshot(&h, "author");
    h.bit("lane create dev2");
    let app_output_v2 = populate(&h, 3, " v2");
    h.write("comp1/new-file.ts", "");
    h.bit("snap");
    h.bit("export");
    restore(&h, &author);
    h.bit(&format!("lane merge {R}/dev2 -x"));
    h.bit("compile");
    (h, app_output_v2)
}

/// merge file changes from one lane to another › should save the latest versions from that lane into the local lane;
/// should write a file that was added only on the merged remote lane
#[test]
fn merge_file_changes_from_one_lane_to_another() {
    let (h, expected) = merged_file_changes();
    h.write(
        "app.cjs",
        &format!("const comp1 = require('@{R}/comp1');\nconsole.log(comp1())"),
    );
    let out = Command::new("node")
        .arg("app.cjs")
        .current_dir(&h.ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node app.js: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
    assert!(h.path("comp1/new-file.ts").is_file());
}
