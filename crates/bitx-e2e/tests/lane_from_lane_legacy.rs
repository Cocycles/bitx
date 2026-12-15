//! Lanes created from lanes (e2e/harmony/lanes/lane-from-lane.e2e.ts): lane-b created from lane-a carries lane-a's
//! components but not main's, and switching between them and main shows only what belongs where; a lane created from
//! main after merging a lane into main locally takes the merged snaps (keeping lane-a as their origin) and leaves main
//! with nothing staged; a lane can't be created from main with local tags, a snap the workspace isn't on, or an
//! unexported detached head; snapping on lane-b a component whose dependency is checked out to a lane-a snap is
//! refused; a lane created from an out-of-date lane, from a lane with staged snaps, or from a lane diverged from its
//! remote takes the workspace's versions; a fork keeps the original lane's scope over the workspace's defaultScope.
//! Assertions are on state: `lane show --json`, `cat-lane`, `cat-object`, `list --json`, `status --json`,
//! `cat-component`, `lane list --json`, exit codes (and the refusal's per-component reasons).
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! lanes.rs's `main_to_lane_a_to_lane_b_branching_and_switching` covers branching lane-b from lane-a with a main
//! component modified on both; this file ports legacy's own scenarios.
//! Skipped: main => lane-a => lane-b › checking out to lane-a › should indicate that it switched to the new lane
//! (legacy's console wording only; the current lane after the switch is asserted by lanes.rs).
//!
//! Translation notes: `linkAndRewire()` is legacy rewriting is-string's relative require to the package name; here
//! is-string is written with `require('@remote-scope/utils.is-type')` and `bit link` runs. `listLocalScopeParsed()`
//! (`bit list --local-scope`, which bitx doesn't have) is read through `cat-component` of each component.
//! `getStagedIdsFromStatus()` is `status --json`'s `stagedComponents`; "bit status should not have the string
//! bar/foo" is checked on the whole `status --json`. `mergeLane('lane-a', '-x')` (with `--build`) is
//! `lane merge remote-scope/lane-a -x`. `catObject(hash, true)` is `cat-object <hash>` parsed.
//! `checkoutVersion(v, id, '-x')` is `checkout <v> <id> -x`; `workspaceJsonc.addDefaultScope(s)` sets
//! `teambit.workspace/workspace.defaultScope`. `import()` is `bit import`. The expected throws are failing exit codes
//! with legacy's message parts.

#![allow(dead_code, unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so the next step doesn't race it.
fn settle() {
    settle_all();
}

/// `bit <line>` (a switch, merge or import), then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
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

/// `catLane(lane)`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap()
}

/// `getHeadOfLane(lane, name)`: the local lane object's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

/// `getHead(id)`: the component's head in the local scope.
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `populateComponents(count, _, suffix)`: comp1 requires comp2 … requires compN (by package name, as legacy's
/// fixture after link-and-rewire), each returning `comp<i><suffix>`; components already tracked are only rewritten.
/// Returns the app output (`comp1<suffix> and comp2<suffix> …`).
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

const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";

fn list_len(h: &Helper) -> usize {
    len(&h.json("list"))
}

fn staged_len(h: &Helper) -> usize {
    len(&h.status()["stagedComponents"])
}

fn lane_components(h: &Helper, lane: &str) -> usize {
    len(&h.json(&format!("lane show {lane}"))["components"])
}

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let s = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_jsonc(&s))
        .unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"));
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

// ------------------------------------------------------------------------------------------------------------------
// main => lane-a => lane-b, so laneB branched from laneA

/// utils/is-type snapped and exported on main; lane-a adds utils/is-string (requiring is-type), snaps, exports; lane-b
/// adds bar/foo and snaps (`beforeSwitchingBack`).
fn main_lane_a_lane_b() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.write("utils/is-type/is-type.js", IS_TYPE);
    h.bit("add utils/is-type -i utils/is-type");
    h.bit("snap");
    h.bit("export");

    h.bit("lane create lane-a");
    h.write(
        "utils/is-string/is-string.js",
        &format!("const isType = require('@{R}/utils.is-type'); module.exports = function isString() {{ return isType() +  ' and got is-string'; }};"),
    );
    h.bit("add utils/is-string -i utils/is-string");
    h.bit("link");
    h.bit("compile");
    h.bit("snap");
    h.bit("export");

    h.bit("lane create lane-b");
    h.bar_foo();
    h.bit("snap");
    let before_switching_back = snapshot(&h, "before-switching-back");
    (h, before_switching_back)
}

/// bit lane command › main => lane-a => lane-b, so laneB branched from laneA › lane-a should not contain components
/// from main
#[test]
fn lane_a_has_no_main_components() {
    let (h, _) = main_lane_a_lane_b();
    assert_eq!(
        lane_components(&h, "lane-a"),
        1,
        "{}",
        h.json("lane show lane-a")
    );
}

/// bit lane command › main => lane-a => lane-b, so laneB branched from laneA › laneB object should include components
/// from laneA, but not from main
#[test]
fn lane_b_has_lane_a_components_but_not_main_ones() {
    let (h, _) = main_lane_a_lane_b();
    assert_eq!(
        lane_components(&h, "lane-b"),
        2,
        "{}",
        h.json("lane show lane-b")
    );
}

/// bit lane command › main => lane-a => lane-b, so laneB branched from laneA › bit list should show all components
/// available to lane-b
#[test]
fn local_scope_has_all_components_available_to_lane_b() {
    let (h, _) = main_lane_a_lane_b();
    for name in ["utils/is-type", "utils/is-string", "bar/foo"] {
        let c = cat(&h, &format!("{R}/{name}"));
        assert_eq!(c["name"], name, "{c}");
    }
}

/// bit lane command › main => lane-a => lane-b … › checking out to lane-a › bit status should not show neither lane-b
/// nor main components as staged
#[test]
fn on_lane_a_nothing_is_staged() {
    let (h, _) = main_lane_a_lane_b();
    sw(&h, "switch lane-a -x");
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
    assert!(!s.to_string().contains("bar/foo"), "{s}");
}

/// bit lane command › main => lane-a => lane-b … › checking out to lane-a › bit list should not show lane-b components
#[test]
fn on_lane_a_lane_b_components_are_not_listed() {
    let (h, _) = main_lane_a_lane_b();
    sw(&h, "switch lane-a -x");
    assert_eq!(list_len(&h), 2, "{}", h.json("list"));
}

/// bit lane command › main => lane-a => lane-b … › checking out from lane-b to main › bit list should only show main
/// components
#[test]
fn lane_b_to_main_lists_only_main_components() {
    let (h, snap) = main_lane_a_lane_b();
    restore(&h, &snap);
    sw(&h, "switch main -x");
    assert_eq!(list_len(&h), 1, "{}", h.json("list"));
}

/// bit lane command › main => lane-a => lane-b … › checking out from lane-b to main › bit status should show only main
/// components as staged
#[test]
fn lane_b_to_main_status_has_no_lane_components() {
    let (h, snap) = main_lane_a_lane_b();
    restore(&h, &snap);
    sw(&h, "switch main -x");
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
    assert!(
        !s.to_string().contains("bar/foo") && !s.to_string().contains("utils/is-string"),
        "{s}"
    );
}

/// bit lane command › main => lane-a => lane-b … › switching to lane-a then to main › bit list should only show main
/// components
#[test]
fn lane_a_then_main_lists_only_main_components() {
    let (h, snap) = main_lane_a_lane_b();
    restore(&h, &snap);
    sw(&h, "switch lane-a -x");
    sw(&h, "switch main -x");
    assert_eq!(list_len(&h), 1, "{}", h.json("list"));
}

/// bit lane command › main => lane-a => lane-b … › switching to lane-a then to main › bit status should show only main
/// components as staged
#[test]
fn lane_a_then_main_status_has_no_lane_components() {
    let (h, snap) = main_lane_a_lane_b();
    restore(&h, &snap);
    sw(&h, "switch lane-a -x");
    sw(&h, "switch main -x");
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
    assert!(
        !s.to_string().contains("bar/foo") && !s.to_string().contains("utils/is-string"),
        "{s}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// creating a lane from main after merging another lane into main locally

/// comp1, comp2 tagged and exported; lane-a snaps -v2 and is exported; main merges lane-a locally, then lane-b is
/// created. Returns the workspace and lane-a's heads of comp1, comp2.
fn lane_from_main_after_local_merge() -> (Helper, String, String) {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    populate(&h, 2, "-v2");
    h.bit("snap");
    h.bit("export");
    let comp1 = head_of_lane(&h, "lane-a", "comp1");
    let comp2 = head_of_lane(&h, "lane-a", "comp2");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    h.bit("lane create lane-b");
    (h, comp1, comp2)
}

/// bit lane command › creating a lane from main after merging another lane into main locally › the new lane should
/// include the merged snaps
#[test]
fn lane_from_main_after_local_merge_has_the_merged_snaps() {
    let (h, comp1, comp2) = lane_from_main_after_local_merge();
    assert_eq!(head_of_lane(&h, "lane-b", "comp1"), comp1);
    assert_eq!(head_of_lane(&h, "lane-b", "comp2"), comp2);
}

/// bit lane command › creating a lane from main after merging another lane into main locally › the merged snaps should
/// keep lane-a as their origin, because they were exported already
#[test]
fn merged_snaps_keep_lane_a_as_origin() {
    let (h, comp1, _) = lane_from_main_after_local_merge();
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-object {comp1}"))).unwrap();
    assert_eq!(v["origin"]["lane"]["name"], "lane-a", "{v}");
}

/// bit lane command › creating a lane from main after merging another lane into main locally › main should have nothing
/// staged, because the merged snaps were moved to the new lane
#[test]
fn main_has_nothing_staged_after_the_merged_snaps_moved_to_the_new_lane() {
    let (h, _, _) = lane_from_main_after_local_merge();
    sw(&h, "switch main -x");
    assert_eq!(staged_len(&h), 0, "{}", h.status());
}

// ------------------------------------------------------------------------------------------------------------------
// creating a lane from main when main has a local tag, a snap the workspace is not on and a detached head

/// comp1, bar/foo, utils/is-type tagged (is-type twice) and exported; then comp1 tagged locally, bar/foo snapped and
/// checked out back to 0.0.1, utils/is-type checked out to 0.0.1 and snapped with --detach-head; `lane create dev` must
/// refuse. Returns the workspace and the refusal.
fn lane_create_refused() -> (Helper, String) {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bar_foo();
    h.write("is-type/is-type.js", IS_TYPE);
    h.bit("add is-type -i utils/is-type");
    h.bit("tag");
    h.bit("tag utils/is-type --unmodified");
    h.bit("export");
    h.bit("tag comp1 --unmodified");
    h.bit("snap bar/foo --unmodified");
    h.bit("checkout 0.0.1 bar/foo -x");
    h.bit("checkout 0.0.1 utils/is-type -x");
    h.bit("snap utils/is-type --unmodified --detach-head");
    let err = h.fails("lane create dev");
    (h, err)
}

/// bit lane command › creating a lane from main when main has a local tag, … › should throw for the local tag
#[test]
fn lane_create_refuses_a_local_tag() {
    let (_, err) = lane_create_refused();
    assert!(
        err.contains("comp1 - has tags that were not exported (0.0.2)"),
        "{err}"
    );
}

/// bit lane command › creating a lane from main when main has a local tag, … › should throw for the snap the workspace
/// is not on
#[test]
fn lane_create_refuses_a_snap_the_workspace_is_not_on() {
    let (_, err) = lane_create_refused();
    assert!(
        err.contains("bar/foo - the workspace is on 0.0.1, not on the main head"),
        "{err}"
    );
}

/// bit lane command › creating a lane from main when main has a local tag, … › should throw for the detached head
#[test]
fn lane_create_refuses_an_unexported_detached_head() {
    let (_, err) = lane_create_refused();
    assert!(err.contains("utils/is-type - the workspace is on"), "{err}");
    assert!(
        err.contains("a detached head that was not exported"),
        "{err}"
    );
}

/// bit lane command › creating a lane from main when main has a local tag, … › should not create the lane
#[test]
fn lane_create_refused_creates_no_lane() {
    let (h, _) = lane_create_refused();
    let lanes = h.json("lane list");
    let names: Vec<&str> = lanes["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str())
        .collect();
    assert!(!names.contains(&"dev"), "{lanes}");
    assert_ne!(lanes["currentLane"], "dev", "{lanes}");
}

// ------------------------------------------------------------------------------------------------------------------
// snapping on lane-b when the components are checked out to lane-a snaps

/// bit lane command › snapping on lane-b when the components are checked out to lane-a snaps › bit snap should throw
/// because comp1 depends on comp2 snap from lane-a
#[test]
fn snap_on_lane_b_with_a_dependency_on_a_lane_a_snap_is_refused() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    populate(&h, 2, "-v2");
    h.bit("snap");
    h.bit("export");
    let comp1 = head_of_lane(&h, "lane-a", "comp1");
    let comp2 = head_of_lane(&h, "lane-a", "comp2");
    sw(&h, "switch main -x");
    h.bit("lane create lane-b");
    h.bit(&format!("checkout {comp1} comp1 -x"));
    h.bit(&format!("checkout {comp2} comp2 -x"));
    fs::OpenOptions::new()
        .append(true)
        .open(h.path("comp1/index.js"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"\n// modified on lane-b"))
        .unwrap();
    let err = h.fails("snap comp1");
    assert!(
        err.contains("which is not part of current lane \"lane-b\" history"),
        "{err}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// creating lane-b from lane-a when lane-a is out-of-date

/// bit lane command › creating lane-b from lane-a when lane-a is out-of-date › should add the component from the
/// current/first snap (from .bitmap) and not from the head (lane-a object)
#[test]
fn lane_from_an_out_of_date_lane_takes_the_workspace_version() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap");
    let first_snap = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");
    let out_of_date = snapshot(&h, "out-of-date");
    populate(&h, 1, "v2");
    h.bit("snap");
    let second_snap = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");

    restore(&h, &out_of_date);
    sw(&h, "import");
    let s = h.status();
    assert_eq!(
        len(&s["outdatedComponents"]),
        1,
        "intermediate step: the lane is out-of-date: {s}"
    );
    h.bit("lane create lane-b");
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    assert_eq!(head_on_lane_b, first_snap);
    assert_ne!(head_on_lane_b, second_snap);
}

// ------------------------------------------------------------------------------------------------------------------
// creating a lane from a lane when it has staged components

/// bit lane command › creating a lane from a lane when it has staged components › bit lane create should succeed and
/// the new lane should include the local snap
#[test]
fn lane_from_a_lane_with_staged_snaps_takes_the_local_snap() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap");
    h.bit("export");
    populate(&h, 1, "v2");
    h.bit("snap");
    let local_snap = head_of_lane(&h, "lane-a", "comp1");
    h.bit("lane create lane-b");
    assert_eq!(head_of_lane(&h, "lane-b", "comp1"), local_snap);
}

// ------------------------------------------------------------------------------------------------------------------
// creating a lane when the current lane has diverged from the remote

/// workspace1 creates dev, snaps, exports; workspace2 switches to it, snaps v2, exports; workspace1 snaps its own v2
/// (diverged, not merged). Returns workspace1 and its local snap.
fn diverged_lane() -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    b.write(
        &format!(
            "{}/index.js",
            b.bitmap()["comp1"]["rootDir"].as_str().unwrap()
        ),
        "module.exports = () => 'comp1v2-from-workspace2';",
    );
    b.bit("snap");
    b.bit("export");
    populate(&h, 1, "v2-from-workspace1");
    h.bit("snap");
    let local_snap = head_of_lane(&h, "dev", "comp1");
    (h, local_snap)
}

/// bit lane command › creating a lane when the current lane has diverged from the remote › should allow creating a new
/// lane and include the local diverged snap
#[test]
fn lane_from_a_diverged_lane_takes_the_local_snap() {
    let (h, local_snap) = diverged_lane();
    h.bit("lane create dev-v2");
    assert_eq!(head_of_lane(&h, "dev-v2", "comp1"), local_snap);
}

/// bit lane command › creating a lane when the current lane has diverged from the remote › after creating the new lane,
/// check the old lane state › should show the old lane still has the local snap as head
#[test]
fn old_diverged_lane_keeps_the_local_snap() {
    let (h, local_snap) = diverged_lane();
    h.bit("lane create dev-v2");
    sw(&h, "switch dev -x");
    assert_eq!(head_of_lane(&h, "dev", "comp1"), local_snap);
}

/// bit lane command › creating a lane when the current lane has diverged from the remote › after creating the new lane,
/// check the old lane state › without importing, bit status shows the component as staged (does not know about remote
/// divergence)
#[test]
fn old_diverged_lane_is_staged_without_import() {
    let (h, _) = diverged_lane();
    h.bit("lane create dev-v2");
    sw(&h, "switch dev -x");
    assert_eq!(staged_len(&h), 1, "{}", h.status());
}

/// bit lane command › creating a lane when the current lane has diverged from the remote › after creating the new lane,
/// check the old lane state › after importing, bit status still shows as staged (not ideal but acceptable - user can
/// reset or delete the lane)
#[test]
fn old_diverged_lane_is_staged_after_import() {
    let (h, _) = diverged_lane();
    h.bit("lane create dev-v2");
    sw(&h, "switch dev -x");
    sw(&h, "import");
    assert_eq!(staged_len(&h), 1, "{}", h.status());
}

// ------------------------------------------------------------------------------------------------------------------
// fork a lane when the default-scope is different than the original lane's scope

/// bit lane command › fork a lane when the default-scope is different than the original lane's scope › should set the
/// scope-name to be the same as the original lane
#[test]
fn fork_keeps_the_original_lane_scope() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap");
    h.bit("export");
    edit_workspace_jsonc(&h, |v| {
        v["teambit.workspace/workspace"]["defaultScope"] = json!("some-scope")
    });
    h.bit("lane create lane-b");
    let show = h.json("lane show lane-b");
    assert_eq!(show["id"]["scope"], R, "{show}");
}
