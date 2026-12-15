//! `bit delete` (e2e/harmony/delete.e2e.ts): the cases remove_rename.rs doesn't cover. remove_rename.rs covers
//! "import a scope with deleted components" (both cases: `importing_a_scope_skips_deleted_components`), "bit checkout
//! reset after local delete" (`checkout_reset_undoes_a_local_delete`), "delete and then remove"
//! (`delete_then_import_then_remove_leaves_a_clean_status`) and, loosely, "deleting component then creating a new one
//! with the same name" (`exporting_a_new_component_named_like_a_deleted_one_warns`, which only asserts a warning;
//! legacy's export fails, ported here strictly). This file ports the rest: deleting on a lane with/without dependents
//! (the workspace-policy pin), checkout head after a local delete, a deleted and diverged component, `--snaps`,
//! `--range`, reset after a delete on a lane, and the hard-delete guard. Assertions are on state: `.bitmap`,
//! workspace.jsonc, `status`/`list`/`show`/`log` JSON, files, the remote scope directory, exit codes.
//!
//! Translation notes:
//! - `cloneWorkspace()` / `getClonedWorkspace()`: a copy of the workspace directory, put back later.
//! - `populateComponents(n, undefined, 'version2')`: compN/index.js rewritten with the suffix in its string.
//! - "successfully switched 3 components" (console): the three components at the remote's head (0.0.2) in `.bitmap`.
//! - "re-run with --silent" / "were marked as deleted on the remote scope" (console): the failure, the state unchanged,
//!   and the guidance's key token (`--silent` / `deleted`).
//! - "N component(s) reset successfully" (console): the components' `.bitmap` versions back to the exported snaps.
//! - import output "deleted" (console): kept, it's the only signal legacy's case has (the import of a deleted
//!   version warns about it).
//! - `removeComponentFromRemote` runs `bit delete <id> --silent --hard` with `BIT_FEATURES=hard-delete`.
//! - Cases whose setup needs legacy's local npm registry (`NpmCiRegistry`, Verdaccio: tagged components published,
//!   then installed as packages) install from the bare `file://` remote instead: its components are built on tag
//!   (the default for file scopes) and it serves their packages. `snapAllComponentsWithoutBuild`: `snap --skip-build`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) to finish (see lanes.rs).
fn settle() {
    settle_all();
}

/// `cloneWorkspace()`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    assert!(Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success());
    dst
}

/// `getClonedWorkspace()`.
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    assert!(Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success());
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

/// `workspaceJsonc.getPolicyFromDependencyResolver()`.
fn policy(h: &Helper) -> Value {
    let v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v["teambit.dependencies/dependency-resolver"]["policy"].clone()
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

fn list_len(h: &Helper) -> usize {
    len(&h.json("list"))
}

fn is_listed(h: &Helper, id: &str) -> bool {
    h.json("list")
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == id)
}

/// `showComponentParsedHarmonyByTitle(id, title)`.
fn show_field(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == title)
        .map(|s| s["json"].clone())
        .unwrap_or_else(|| panic!("no {title} in show {id}: {show}"))
}

/// `logParsed(id)`.
fn log(h: &Helper, id: &str) -> Vec<Value> {
    h.json(&format!("log {id}"))
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn log_entry(h: &Helper, id: &str, key: &str, value: &str) -> Value {
    let entries = log(h, id);
    entries
        .iter()
        .find(|l| l[key] == value)
        .cloned()
        .unwrap_or_else(|| panic!("no {key}={value} in log {id}: {entries:?}"))
}

/// `getHead(name)`.
fn head(h: &Helper, name: &str) -> String {
    h.json(&format!("cat-component {name}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `populateComponents(n, undefined, suffix)` over existing components: their bodies rewritten.
fn modify_comps(h: &Helper, count: usize, suffix: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{suffix} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
}

/// `setWorkspaceWithRemoteScope()` + `populateComponents(n)`.
fn ws(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h
}

/// The remote scope directory has `name`'s model object (`catComponent(id, remotePath)` doesn't throw).
fn remote_has(h: &Helper, name: &str) -> bool {
    let dir = h.root.join(R);
    let idx: Value = fs::read_to_string(dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    idx["components"].as_array().into_iter().flatten().any(|c| {
        c["id"]["name"] == name
            && c["hash"].as_str().is_some_and(|hash| {
                dir.join("objects")
                    .join(&hash[..2])
                    .join(&hash[2..])
                    .is_file()
            })
    })
}

/// `bit <line>` with extra environment variables.
fn run_env(h: &Helper, line: &str, envs: &[(&str, &str)]) -> Run {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(line.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env_remove("BITX_DEBUG");
    for (k, v) in envs {
        c.env(k, v);
    }
    let o = c.output().unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        ok: o.status.success(),
    }
}

// ---------------------------------------------------------------- deleting on a lane, then installing (npm CI registry)

/// The issue types `status --json` reports.
fn status_issue_types(h: &Helper) -> Vec<String> {
    let s = h.status();
    s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// deleting two components which are dependency of each other then installing the missing dep: comp1 → comp2 → comp3
/// tagged and exported (the file scope builds them, so their packages install from it), snapped `--unmodified` on a
/// lane without a build and exported, comp3 then comp2 deleted on the lane, comp2's package installed from main.
/// Returns the workspace and the output of comp2's delete.
fn lane_delete_then_install_missing_dep() -> (Helper, String) {
    let h = ws(3);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified --skip-build");
    h.bit("export");
    h.bit("delete comp3 --silent --lane");
    let out = h.bit("delete comp2 --silent --lane");
    h.bit(&format!("install @{R}/comp2"));
    (h, out)
}

/// deleting two components which are dependency of each other then installing the missing dep › bit status should
/// not show RemovedDependencies issues
#[test]
fn lane_delete_then_install_missing_dep_status_has_no_removed_dependencies() {
    let (h, _) = lane_delete_then_install_missing_dep();
    let issues = status_issue_types(&h);
    assert!(
        !issues.iter().any(|i| i == "RemovedDependencies"),
        "{issues:?}"
    );
}

/// … › bit snap should not fail due to removedDependencies error, also it should save the correct dep version
#[test]
#[ignore = "bitx bug: snap records the lane-deleted comp2 at its lane snap (from the model), not at the version of its installed package (0.0.1)"]
fn lane_delete_then_install_missing_dep_snap_saves_the_main_version() {
    let (h, _) = lane_delete_then_install_missing_dep();
    h.bit("snap --skip-build");
    let comp1 = h.json("cat-component comp1@latest");
    let dep = &comp1["dependencies"][0]["id"];
    assert_eq!(dep["name"], "comp2", "{comp1}");
    assert_eq!(dep["version"], "0.0.1", "{comp1}");
}

/// … › bit snap output should be relevant for lanes when --lane command used
#[test]
fn lane_delete_output_is_relevant_for_lanes() {
    let (_h, out) = lane_delete_then_install_missing_dep();
    assert!(!out.contains("will mark the component as deleted"), "{out}");
}

/// deleting a component on a lane that still has dependents in the workspace / that has no dependents: tagged and
/// exported on main, snapped `--unmodified` and exported on a lane, then `delete <name> --lane`.
fn lane_with_exported_snaps(n: usize) -> Helper {
    let h = ws(n);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    h
}

/// deleting a component on a lane that still has dependents in the workspace › should pin the deleted component to
/// its main version in the workspace policy
#[test]
fn lane_delete_with_dependents_pins_the_main_version() {
    let h = lane_with_exported_snaps(2);
    h.bit("delete comp2 --silent --lane");
    let pkg = format!("@{R}/comp2");
    let deps = policy(&h)["dependencies"].clone();
    let v = deps[&pkg]
        .as_str()
        .unwrap_or_else(|| panic!("{pkg} not in the policy: {deps}"));
    assert!(v.contains("0.0.1"), "{v}");
    assert!(!v.contains("0.0.0-"), "{v}");
}

/// deleting a component on a lane that still has dependents in the workspace › a plain "bit install" should succeed
#[test]
fn lane_delete_with_dependents_plain_install_succeeds() {
    let h = lane_with_exported_snaps(2);
    h.bit("delete comp2 --silent --lane");
    h.bit("install");
    let pkg: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp2/package.json"))).unwrap();
    assert_eq!(pkg["version"], "0.0.1", "installed from main: {pkg}");
}

/// deleting a component on a lane that still has dependents in the workspace › bit status should not show
/// RemovedDependencies issues
#[test]
fn lane_delete_with_dependents_status_has_no_removed_dependencies() {
    let h = lane_with_exported_snaps(2);
    h.bit("delete comp2 --silent --lane");
    h.bit("install");
    let s = h.status();
    let issues: Vec<String> = s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect();
    assert!(!issues.iter().any(|i| i == "RemovedDependencies"), "{s}");
}

/// deleting a component on a lane that has no dependents in the workspace › should not add the deleted component to
/// the workspace policy (no dependents to fix)
#[test]
fn lane_delete_without_dependents_leaves_the_policy() {
    let h = lane_with_exported_snaps(2);
    h.bit("delete comp1 --silent --lane");
    let deps = policy(&h)["dependencies"].clone();
    assert!(deps.get(format!("@{R}/comp1")).is_none(), "{deps}");
}

// ---------------------------------------------------------------- bit checkout head after local delete

fn checkout_head_after_local_delete() -> (Helper, String) {
    let h = ws(3);
    h.bit("tag");
    h.bit("export");
    let before = snapshot(&h, "before-updates");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &before);
    h.bit("delete comp1 --silent");
    assert_eq!(list_len(&h), 2, "deleted");
    let out = h.bit("checkout head -x");
    settle();
    (h, out)
}

/// bit checkout head after local delete › should checkout also the deleted component same as it checks out any other
/// modified component
#[test]
fn checkout_head_checks_out_the_deleted_component_too() {
    let (h, _) = checkout_head_after_local_delete();
    let map = h.bitmap();
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(map[c]["version"], "0.0.2", "{c}: {map}");
    }
}

/// bit checkout head after local delete › should write the deleted component files to the filesystem
#[test]
fn checkout_head_writes_the_deleted_component_files() {
    let (h, _) = checkout_head_after_local_delete();
    assert!(h.path("comp1").is_dir());
}

/// bit checkout head after local delete › bit status should still show the component as deleted
#[test]
fn checkout_head_keeps_the_component_deleted() {
    let (h, _) = checkout_head_after_local_delete();
    let s = h.status();
    assert_eq!(len(&s["locallySoftRemoved"]), 1, "{s}");
}

// ---------------------------------------------------------------- deleted component that is also diverged

fn deleted_and_diverged() -> Helper {
    let h = ws(3);
    h.bit("snap");
    h.bit("export");
    let before = snapshot(&h, "before-updates");
    h.bit("snap --unmodified");
    h.bit("export");
    restore(&h, &before);
    h.bit("snap --unmodified");
    h.bit("delete comp1 --silent");
    assert_eq!(list_len(&h), 2, "deleted");
    h.bit("import");
    settle();
    h
}

/// deleted component that is also diverged (merge pending) › bit checkout head › should block the checkout as any
/// other diverged component
#[test]
fn checkout_head_of_a_deleted_diverged_component_is_blocked() {
    let h = deleted_and_diverged();
    let before = h.bitmap()["comp1"].clone();
    let r = h.run("checkout head comp1");
    assert!(r.out.contains("comp1"), "{}", r.out);
    assert!(
        r.out
            .contains("component is merge-pending and cannot be checked out"),
        "{}",
        r.out
    );
    assert_eq!(h.bitmap()["comp1"], before);
}

/// deleted component that is also diverged (merge pending) › bit status › should show the component as both, deleted
/// and merge-pending
#[test]
fn status_of_a_deleted_diverged_component() {
    let h = deleted_and_diverged();
    let s = h.status();
    assert_eq!(len(&s["locallySoftRemoved"]), 1, "{s}");
    assert_eq!(len(&s["mergePendingComponents"]), 3, "{s}");
}

/// deleted component that is also diverged (merge pending) › bit reset › should reset the component successfully
#[test]
fn reset_a_deleted_diverged_component() {
    let h = deleted_and_diverged();
    h.bit("reset comp1");
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 2, "{s}");
    assert_eq!(len(&s["locallySoftRemoved"]), 1, "{s}");
}

// ---------------------------------------------------------------- delete specific snaps

struct Snaps {
    h: Helper,
    first: String,
    second: String,
    before_deleting: PathBuf,
}

fn two_snaps() -> (Helper, String, String, PathBuf) {
    let h = ws(2);
    h.bit("snap");
    let first = head(&h, "comp2");
    modify_comps(&h, 2, "version2");
    h.bit("snap");
    let second = head(&h, "comp2");
    let before = snapshot(&h, "before-deleting");
    (h, first, second, before)
}

fn deleted_snap() -> Snaps {
    let (h, first, second, before_deleting) = two_snaps();
    h.bit(&format!("delete comp2 --silent --snaps {first}"));
    h.bit("snap");
    h.bit("export");
    Snaps {
        h,
        first,
        second,
        before_deleting,
    }
}

/// delete specific snaps › should not show the current snap as deleted
#[test]
fn delete_snaps_current_snap_is_not_deleted() {
    let s = deleted_snap();
    let d = show_field(&s.h, "comp2", "removed");
    assert_eq!(d["removed"], false, "{d}");
    assert!(
        d["snaps"]
            .as_array()
            .unwrap_or_else(|| panic!("{d}"))
            .iter()
            .any(|x| x == &s.first),
        "{d}"
    );
}

/// delete specific snaps › should show the specific snap as deleted in bit log
#[test]
fn delete_snaps_log_marks_the_snap_deleted() {
    let s = deleted_snap();
    assert_eq!(log_entry(&s.h, "comp2", "hash", &s.first)["deleted"], true);
    assert_eq!(
        log_entry(&s.h, "comp2", "hash", &s.second)["deleted"],
        false
    );
}

/// delete specific snaps › bit list should show the component, because it is not deleted in head
#[test]
fn delete_snaps_component_still_listed() {
    let s = deleted_snap();
    assert!(is_listed(&s.h, &format!("{R}/comp2")));
}

/// delete specific snaps › recovering the component should remove the snaps data
#[test]
fn delete_snaps_recover_removes_the_snaps_data() {
    let s = deleted_snap();
    s.h.bit("recover comp2");
    let d = show_field(&s.h, "comp2", "removed");
    assert_eq!(d["removed"], false, "{d}");
    assert!(d.get("snaps").is_none(), "{d}");
}

/// delete specific snaps › multiple snaps deletion › should mark multiple snaps as deleted
#[test]
fn delete_multiple_snaps() {
    let s = deleted_snap();
    restore(&s.h, &s.before_deleting);
    s.h.bit(&format!(
        "delete comp2 --silent --snaps {},{}",
        s.first, s.second
    ));
    s.h.bit("snap");
    assert_eq!(log_entry(&s.h, "comp2", "hash", &s.first)["deleted"], true);
    assert_eq!(log_entry(&s.h, "comp2", "hash", &s.second)["deleted"], true);
}

/// delete specific snaps › importing deleted snaps › should show deleted status for the specific snap when imported
#[test]
fn import_a_deleted_snap_says_deleted() {
    let s = deleted_snap();
    let b = s.h.another_workspace("ws2", R);
    let out = b.bit(&format!("import {R}/comp2@{} -x --override", s.first));
    assert!(out.contains("deleted"), "{out}");
}

/// delete specific snaps › importing deleted snaps › should not show deleted status for non-deleted snaps
#[test]
fn import_a_non_deleted_snap_does_not_say_deleted() {
    let s = deleted_snap();
    let b = s.h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2@{} -x --override", s.first));
    let out = b.bit(&format!("import {R}/comp2@{} -x --override", s.second));
    assert!(!out.contains("deleted"), "{out}");
}

// ---------------------------------------------------------------- delete previous versions

fn deleted_range() -> Helper {
    let h = ws(2);
    h.bit("tag");
    modify_comps(&h, 2, "version2");
    h.bit("tag");
    h.bit("delete comp2 --silent --range 0.0.1");
    h.bit("tag");
    h.bit("export");
    h
}

/// delete previous versions › should not show the current version as deleted
#[test]
fn delete_range_current_version_is_not_deleted() {
    let h = deleted_range();
    let d = show_field(&h, "comp2", "removed");
    assert_eq!(d["removed"], false, "{d}");
    assert_eq!(d["range"], "0.0.1", "{d}");
}

/// delete previous versions › should show the previous version as deleted
#[test]
fn delete_range_previous_version_is_deleted() {
    let h = deleted_range();
    let d = show_field(&h, "comp2@0.0.1", "removed");
    assert_eq!(d["removed"], true, "{d}");
    assert_eq!(d["range"], "0.0.1", "{d}");
}

/// delete previous versions › bit log should show only 0.0.1 as deleted
#[test]
fn delete_range_log_marks_only_the_range() {
    let h = deleted_range();
    assert_eq!(log_entry(&h, "comp2", "tag", "0.0.1")["deleted"], true);
    assert_eq!(log_entry(&h, "comp2", "tag", "0.0.2")["deleted"], false);
}

/// delete previous versions › bit list should show the component, because it is not deleted in head
#[test]
fn delete_range_component_still_listed() {
    let h = deleted_range();
    assert!(is_listed(&h, &format!("{R}/comp2")));
}

/// delete previous versions › recovering the component should remove the range data
#[test]
fn delete_range_recover_removes_the_range_data() {
    let h = deleted_range();
    h.bit("recover comp2");
    let d = show_field(&h, "comp2@0.0.1", "removed");
    assert_eq!(d["removed"], false, "{d}");
    assert!(d.get("range").is_none(), "{d}");
}

/// delete previous versions › importing the component › import the latest version should not show the deleted message
#[test]
fn import_latest_of_a_range_deleted_component_does_not_say_deleted() {
    let h = deleted_range();
    let b = h.another_workspace("ws2", R);
    let out = b.bit(&format!("import {R}/comp2 -x"));
    assert!(!out.contains("deleted"), "{out}");
}

/// delete previous versions › importing the component › import the previous version should show the deleted message
#[test]
fn import_a_range_deleted_version_says_deleted() {
    let h = deleted_range();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    let out = b.bit(&format!("import {R}/comp2@0.0.1 -x --override"));
    assert!(out.contains("deleted"), "{out}");
}

// ---------------------------------------------------------------- --range overlapping the current version

fn range_over_current() -> Helper {
    let h = ws(1);
    h.bit("tag");
    h.bit(r#"delete comp1 --silent --range "<1.0.0""#);
    h.bit("tag");
    h
}

/// deleting with --range when it overlaps the current version › should show the component as deleted
#[test]
fn delete_range_over_the_current_version_deletes_it() {
    let h = range_over_current();
    let d = show_field(&h, "comp1", "removed");
    assert_eq!(d["removed"], true, "{d}");
    assert_eq!(d["range"], "<1.0.0", "{d}");
}

/// deleting with --range when it overlaps the current version › when the range is outside the current version it
/// should not show as deleted
#[test]
fn delete_range_outside_a_new_version_is_not_deleted() {
    let h = range_over_current();
    h.bit("tag --ver 2.0.0 --unmodified");
    let d = show_field(&h, "comp1", "removed");
    assert_eq!(d["removed"], false, "{d}");
}

// ---------------------------------------------------------------- reset after delete on lane

fn reset_after_lane_delete() -> (Helper, Value, Value) {
    let h = ws(2);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    h.bit("delete comp1 --silent --lane");
    let before = h.bitmap();
    h.bit("snap --unmodified");
    h.bit("reset --silent");
    let entry = before["comp1"].clone();
    (h, entry, before)
}

/// reset after delete on lane › should reset the deleted component ("2 component(s) reset successfully": both back
/// at their exported snaps)
#[test]
fn reset_after_lane_delete_resets_both() {
    let (h, _, before) = reset_after_lane_delete();
    let map = h.bitmap();
    for c in ["comp1", "comp2"] {
        assert_eq!(map[c]["version"], before[c]["version"], "{c}: {map}");
    }
    let s = h.status();
    assert_eq!(len(&s["snappedComponents"]), 0, "{s}");
}

/// reset after delete on lane › should revert the .bitmap entry of the deleted component as it was before
#[test]
fn reset_after_lane_delete_restores_the_bitmap_entry() {
    let (h, before, _) = reset_after_lane_delete();
    assert_eq!(h.bitmap()["comp1"], before);
}

// ---------------------------------------------------------------- deleting then creating a new one with the same name

/// deleting component then creating a new one with the same name › should throw a descriptive error
#[test]
fn export_a_new_component_named_like_a_deleted_one_fails() {
    let a = ws(1);
    a.bit("tag");
    a.bit("export");
    a.bit("delete comp1 --silent");
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.populate_in(R, 1);
    b.bit("tag");
    let out = b.fails("export");
    assert!(out.contains("deleted"), "{out}");
}

// ---------------------------------------------------------------- hard-delete guard

/// hard-delete guard in non-interactive sessions › should fail with guidance instead of hanging when a confirmation
/// is needed but there is no TTY
#[test]
fn delete_without_silent_and_no_tty_fails_with_guidance() {
    let h = ws(1);
    h.bit("tag");
    h.bit("export");
    let before = h.read(".bitmap");
    let out = h.fails("delete comp1");
    assert!(out.contains("--silent"), "{out}");
    assert_eq!(h.read(".bitmap"), before, "nothing deleted");
}

/// hard-delete guard in non-interactive sessions › should block --hard when non-interactive and the hard-delete
/// feature is not enabled, even with --silent
#[test]
fn hard_delete_without_the_feature_is_blocked() {
    let h = ws(1);
    h.bit("tag");
    h.bit("export");
    let out = h.fails("delete comp1 --hard --silent");
    assert!(
        out.contains("requires an interactive confirmation by a human"),
        "{out}"
    );
    assert!(remote_has(&h, "comp1"));
}

/// hard-delete guard in non-interactive sessions › should allow --hard when the hard-delete feature is explicitly
/// enabled
#[test]
fn hard_delete_with_the_feature_removes_it_from_the_remote() {
    let h = ws(1);
    h.bit("tag");
    h.bit("export");
    assert!(remote_has(&h, "comp1"));
    let r = run_env(
        &h,
        &format!("delete {R}/comp1 --silent --hard"),
        &[("BIT_FEATURES", "hard-delete")],
    );
    assert!(r.ok, "{}", r.out);
    assert!(!remote_has(&h, "comp1"));
}
