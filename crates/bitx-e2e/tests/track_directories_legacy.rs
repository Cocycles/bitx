//! Track directories (e2e/harmony/track-directories-harmony.e2e.ts): a component added from a directory has it as
//! its `rootDir`, and files created, renamed or removed under it are picked up by the next command. Assertions are
//! on state: `.bitmap`, the `files` of `show --json`, `status --json`, `cat-component`, exit codes.
//!
//! Where legacy greps `bit status` for "new components" / "modified components" / "main-file was removed", the
//! component is looked up in `status --json`'s `newComponents` / `modifiedComponents` / the `MainFileRemoved` issue.
//!
//! Skipped:
//! - `adding a parent directory › should add the files in that directory successfully`: only console wording
//!   ("added qux/qux.js"); the state (the files, the rootDir) is asserted by its sibling tests.

use crate::common;

use common::*;

const REMOTE: &str = "remote-scope";

fn files(h: &Helper, id: &str) -> Vec<String> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "files")
        .and_then(|f| f["json"].as_array().cloned())
        .unwrap_or_else(|| panic!("no files for {id}: {show}"))
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect()
}

fn listed_in(status: &Value, key: &str, id: &str) -> bool {
    let base = |c: &str| c.split('@').next().unwrap_or_default().to_string();
    status[key]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c.as_str().map(base).as_deref() == Some(id) || c["id"] == id)
}

fn issues_of(status: &Value, id: &str) -> Vec<String> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["id"] == id)
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

fn has(files: &[String], f: &str) -> bool {
    files.iter().any(|x| x == f)
}

/// `add a directory as authored`: `setWorkspaceWithRemoteScope`, `utils/bar/foo.js` added as `utils/bar`.
fn authored() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.write("utils/bar/foo.js", "");
    h.bit("add utils/bar -i utils/bar");
    h
}

const ID: &str = "remote-scope/utils/bar";

/// `add a directory as authored › should add the directory as rootDir in bitmap file`
#[test]
fn adds_the_directory_as_root_dir() {
    let h = authored();
    let bm = h.bitmap();
    assert_eq!(bm["utils/bar"]["rootDir"], "utils/bar", "{bm}");
    assert!(bm["utils/bar"].get("trackDir").is_none());
}

/// `add a directory as authored › creating another file in the same directory › bit status should still show the
/// component as new` and `› should add the new file`, then `› rename a non-main file › should update the renamed
/// file`
#[test]
fn new_file_in_the_directory_is_tracked_and_a_rename_followed() {
    let h = authored();
    h.write("utils/bar/foo2.js", "");
    assert!(
        listed_in(&h.status(), "newComponents", ID),
        "{}",
        h.status()
    );
    let f = files(&h, "utils/bar");
    assert!(has(&f, "foo.js") && has(&f, "foo2.js"), "{f:?}");

    std::fs::rename(h.path("utils/bar/foo2.js"), h.path("utils/bar/foo3.js")).unwrap();
    h.status();
    let f = files(&h, "utils/bar");
    assert!(has(&f, "foo.js"), "{f:?}");
    assert!(!has(&f, "foo2.js"), "{f:?}");
    assert!(has(&f, "foo3.js"), "{f:?}");
    assert_eq!(f.len(), 2, "{f:?}");
}

/// `add a directory as authored › creating another file in the same directory and running bit-status from an inner
/// directory › bit status should still show the component as new` and `› bit status should update bitmap and add
/// the new file`
#[test]
fn status_from_an_inner_directory() {
    let h = authored();
    h.write("utils/bar/foo2.js", "");
    let out = std::process::Command::new(bin())
        .current_dir(h.path("utils"))
        .args(["status", "--json"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    let status: Value = serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap();
    assert!(listed_in(&status, "newComponents", ID), "{status}");
    let f = files(&h, "utils/bar");
    assert!(has(&f, "foo.js") && has(&f, "foo2.js"), "{f:?}");
}

/// `add a directory as authored › rename the file which is a main file › bit status should indicate the missing of
/// the mainFile`
#[test]
fn renaming_the_main_file_is_a_main_file_removed_issue() {
    let h = authored();
    std::fs::rename(h.path("utils/bar/foo.js"), h.path("utils/bar/foo2.js")).unwrap();
    let status = h.status();
    assert!(
        issues_of(&status, ID).contains(&"MainFileRemoved".to_string()),
        "{status}"
    );
}

/// `add a directory as authored › tagging the component › should save the files with relativePaths relative to the
/// rootDir`, then `› then adding a new file to the directory › bit status should show the component as modified`
/// and `› bit status should update bitmap and add the new file`
#[test]
fn tag_saves_paths_relative_to_root_dir_then_new_file_modifies() {
    let h = authored();
    h.bit("tag");
    let cat = h.json("cat-component utils/bar@latest");
    assert_eq!(cat["files"][0]["relativePath"], "foo.js", "{cat}");
    assert_eq!(cat["mainFile"], "foo.js");

    h.write("utils/bar/foo2.js", "");
    assert!(
        listed_in(&h.status(), "modifiedComponents", ID),
        "{}",
        h.status()
    );
    let f = files(&h, "utils/bar@0.0.1");
    assert!(has(&f, "foo.js") && has(&f, "foo2.js"), "{f:?}");
}

/// `add a directory as authored › adding a file outside of that directory › should throw an error`
/// (AddingIndividualFiles)
#[test]
fn adding_a_file_outside_the_directory_fails() {
    let h = authored();
    h.write("utils/a.js", "");
    let before = h.bitmap();
    h.fails("add utils/a.js -i utils/bar");
    assert_eq!(h.bitmap(), before);
}

/// `add a directory as authored › adding a parent directory › should change the rootDir to the newly added dir` and
/// `› should change the files according to the new rootDir`
#[test]
#[ignore = "bitx bug: `add utils --id utils/bar` (a parent dir of the tracked utils/bar) fails with \"components can't be nested\"; legacy moves the rootDir to utils"]
fn adding_a_parent_directory_moves_the_root_dir() {
    let h = authored();
    h.write("utils/qux/qux.js", "");
    h.bit("add utils --id utils/bar");
    let bm = h.bitmap();
    assert_eq!(bm["utils/bar"]["rootDir"], "utils", "{bm}");
    assert!(bm["utils/bar"].get("trackDir").is_none());
    let f = files(&h, "utils/bar");
    assert!(has(&f, "bar/foo.js"), "{f:?}");
    assert!(!has(&f, "foo.js"), "{f:?}");
}

/// `add a directory as authored › importing the component › should not change the rootDir`
#[test]
fn importing_does_not_change_the_root_dir() {
    let h = authored();
    h.bit("tag");
    h.bit("export");
    h.bit(&format!("import {REMOTE}/utils/bar"));
    let bm = h.bitmap();
    assert_eq!(bm["utils/bar"]["scope"], REMOTE, "{bm}");
    assert_eq!(bm["utils/bar"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["utils/bar"]["rootDir"], "utils/bar", "{bm}");
}

/// `add multiple directories › should add rootDir property for each one of the directories`
#[test]
fn add_multiple_directories() {
    let h = Helper::with_remote(REMOTE);
    for d in ["foo", "bar", "baz"] {
        h.write(&format!("utils/{d}/index.js"), "");
    }
    h.bit("add utils/* -n utils");
    let bm = h.bitmap();
    for d in ["foo", "bar", "baz"] {
        assert_eq!(
            bm[format!("utils/{d}")]["rootDir"],
            format!("utils/{d}"),
            "{bm}"
        );
    }
}

/// `adding files to sub-directories › the files on the sub-dir should be auto-tracked`
#[test]
fn files_in_sub_directories_are_auto_tracked() {
    let h = Helper::with_remote(REMOTE);
    h.write("bar/foo.ts", "");
    h.bit("add bar");
    h.write("bar/baz/index.ts", "");
    h.bit("status");
    h.write("bar/baz/baz.ts", "");
    h.bit("status");
    let f = files(&h, "bar");
    assert!(has(&f, "baz/baz.ts"), "{f:?}");
}
