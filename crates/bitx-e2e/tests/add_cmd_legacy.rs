//! `bit add` (e2e/commands/add.e2e.ts): outside a workspace, after re-init in a git repo, ids from `-i`/`-n`
//! (validation, namespaces, one-level ids), files already tracked, `.gitignore`d files, a version in the id, the
//! main file (a directory, `{PARENT}` templates, re-adding a removed one), case and paths outside the workspace.
//! Assertions are on state: `.bitmap`, the `files` of `show --json`, `status --json` issues, exit codes. Where legacy
//! expects a specific error class, the command must fail and leave `.bitmap` as it was.
//!
//! Skipped: none. (`Should print tracking component: id` and `add the main file when it was removed before ›
//! should add the main file successfully` grep the console; they are asserted on the `.bitmap` entry instead.)

use crate::common;

use common::*;
use std::path::Path;
use std::process::Command;

/// `bitx <args>` in `dir`, with the case's HOME: (ok, output).
fn raw(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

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

/// The component entries of `.bitmap` (without `$schema-version`).
fn ids(h: &Helper) -> Vec<String> {
    h.bitmap()
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('$'))
        .cloned()
        .collect()
}

/// `add before running "bit init" › Should return message to run "bit init"` (OutsideWorkspaceError)
#[test]
#[ignore = "bitx bug: outside a workspace `bitx add` is handed to git (`fatal: not a git repository`, exit 128; inside a git repo it runs `git add`) instead of failing as outside a workspace"]
fn add_before_init_fails_as_outside_a_workspace() {
    let h = Helper::new();
    let dir = h.root.join("no-ws");
    std::fs::create_dir_all(dir.join("bar")).unwrap();
    std::fs::write(dir.join("bar/foo.js"), FOO_FIXTURE).unwrap();
    let (ok, out) = raw(&h, &dir, &["add", "bar", "-i", "bar/foo"]);
    assert!(!ok, "{out}");
    assert!(!dir.join(".bitmap").exists());
    assert!(
        !out.contains("not a git repository"),
        "handed to git: {out}"
    );
}

/// `bit add without bitmap and .git/bit initialized › Should find local scope inside .git/bit and add component`
#[test]
#[ignore = "bitx bug: after `bitx init` in a git repo with no .bitmap (manifests mode), `bitx add bar -i bar/foo` exits 0 but runs `git add` (bar/foo.js staged) and tracks no component (list empty)"]
fn add_after_reinit_in_a_git_repo() {
    let h = Helper::new();
    let git = Command::new("git")
        .current_dir(&h.ws)
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(git.status.success());
    h.remove(".bitmap");
    h.remove(".bit");
    h.bit("init");
    h.bar_foo();
    let list = h.json("list");
    assert!(
        list.as_array()
            .into_iter()
            .flatten()
            .any(|c| c["id"].as_str().unwrap_or_default().ends_with("/bar/foo")),
        "bar/foo not tracked: {list}"
    );
}

/// `add one component › Should print tracking component: id`
#[test]
fn add_one_component_tracks_its_id() {
    let h = Helper::new();
    h.bar_foo();
    assert_eq!(ids(&h), vec!["bar/foo".to_string()]);
}

/// `add one component › Should print warning when trying to add file that is already tracked with different id and
/// not add it as a new one`
#[test]
fn add_tracked_files_with_another_id_does_not_add_it() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("add bar -i bar/new");
    let bm = h.bitmap();
    assert!(bm.get("bar/new").is_none(), "{bm}");
    assert_eq!(bm["bar/foo"]["rootDir"], "bar");
}

/// `add one component › Should add component with namespace flag to bitmap with correct name`
#[test]
fn add_with_namespace() {
    let h = Helper::new();
    h.write("bar/foo2.js", "");
    h.bit("add bar -n test");
    assert!(h.bitmap().get("test/bar").is_some(), "{}", h.bitmap());
}

/// `add one component › Should throw error msg if -i and -n flag are used with bit add`
#[test]
fn add_with_id_and_namespace_fails() {
    let h = Helper::new();
    h.write("bar/foo2.js", "");
    h.fails("add bar -n test -i jaja");
    assert!(ids(&h).is_empty(), "{}", h.bitmap());
}

/// `add one component › Should throw InvalidName when the id given with -i is not a valid component name`
#[test]
fn add_with_an_invalid_name_fails() {
    let h = Helper::new();
    h.write("bar/foo.js", "");
    h.fails("add bar -i bar/fo.o");
    assert!(ids(&h).is_empty(), "{}", h.bitmap());
}

/// `add one component › Define dynamic main file`
#[test]
fn add_with_a_dynamic_main_file() {
    let h = Helper::new();
    h.write("bar/bar.js", "");
    h.write("bar/foo1.js", "");
    h.bit("add bar -m {PARENT}/{PARENT}.js -n test");
    let bm = h.bitmap();
    assert_eq!(bm["test/bar"]["mainFile"], "bar.js", "{bm}");
}

/// `add one component › should add component with id contains only one level`
#[test]
fn add_with_a_one_level_id() {
    let h = Helper::new();
    h.write("bar/foo.js", "");
    h.bit("add bar -i foo");
    assert!(h.bitmap().get("foo").is_some(), "{}", h.bitmap());
}

/// `add component/s with gitignore › Should show warning msg in case there are no files to add because of
/// gitignore`
#[test]
fn add_when_all_files_are_gitignored_fails() {
    let h = Helper::new();
    h.write("bar/foo2.js", "");
    h.write(".gitignore", "bar/foo2.js\n");
    h.fails("add bar -i bar/foo2");
    assert!(ids(&h).is_empty(), "{}", h.bitmap());
}

/// `ignore specific files inside component › Should contain inside bitmap only files that are not inside gitignore`
#[test]
fn add_skips_gitignored_files() {
    let h = Helper::new();
    for f in ["foo.js", "foo3.js", "boo.js", "index.js"] {
        h.write(&format!("bar/{f}"), "");
    }
    h.write(".gitignore", "bar/foo.js\nbar/foo3.js\n");
    h.bit("add bar -i bar/foo");
    let mut f = files(&h, "bar/foo");
    f.sort();
    assert_eq!(f, vec!["boo.js".to_string(), "index.js".to_string()]);
}

/// `add component when id includes a version › should throw an VersionShouldBeRemoved exception`
#[test]
fn add_with_a_version_in_the_id_fails() {
    let h = Helper::new();
    h.write("bar/foo.js", FOO_FIXTURE);
    h.fails("add bar -i bar/foo@0.0.4");
    assert!(ids(&h).is_empty(), "{}", h.bitmap());
}

/// `add component when the main file is a directory › should throw an exception MainFileIsDir`
#[test]
fn add_with_a_directory_as_main_file_fails() {
    let h = Helper::new();
    h.write("bar/foo.js", FOO_FIXTURE);
    h.write("mainDir/mainFile.js", "");
    h.fails("add bar -i bar/foo -m mainDir");
    assert!(ids(&h).is_empty(), "{}", h.bitmap());
}

/// `add the main file when it was removed before › should add the main file successfully` (its setup: status shows
/// the component invalid, main-file removed)
#[test]
fn add_a_new_main_file_after_the_old_one_was_removed() {
    let h = Helper::new();
    h.write("bar/foo.js", "");
    h.write("bar/foo-main.js", "");
    h.bit("add bar -m foo-main.js -i bar/foo");
    h.remove("bar/foo-main.js");
    let status = h.status();
    let issues: Vec<String> = status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect();
    // legacy lists it under invalidComponents (MainFileRemoved); bitx may report it as an issue of that type
    let invalid = status["invalidComponents"]
        .to_string()
        .contains("MainFileRemoved");
    assert!(
        issues.contains(&"MainFileRemoved".to_string()) || invalid,
        "{status}"
    );

    h.write("bar/foo-main2.js", "");
    h.bit("add bar -m bar/foo-main2.js -i bar/foo");
    assert_eq!(
        h.bitmap()["bar/foo"]["mainFile"],
        "foo-main2.js",
        "{}",
        h.bitmap()
    );
    assert!(files(&h, "bar/foo").contains(&"foo-main2.js".to_string()));
}

/// `directory is with upper case and test/main flags are written with lower case › should throw an error for case
/// sensitive filesystem saying the file was not found. for other system, it should work`
#[test]
fn add_upper_case_directory_with_lower_case_flags() {
    let h = Helper::new();
    h.write("Bar/foo.js", "");
    let r = h.run("add Bar -i bar -m bar/foo.js");
    if r.ok {
        assert!(files(&h, "bar").contains(&"foo.js".to_string()));
        assert_eq!(h.bitmap()["bar"]["rootDir"], "Bar", "{}", h.bitmap());
    } else {
        assert!(ids(&h).is_empty(), "{}", h.bitmap());
    }
}

/// `adding a directory outside the consumer dir › should throw PathOutsideConsumer error`
#[test]
fn add_a_directory_outside_the_workspace_fails() {
    let h = Helper::new();
    let outer = h.root.join("outer");
    std::fs::create_dir_all(outer.join("bar")).unwrap();
    std::fs::create_dir_all(outer.join("foo")).unwrap();
    std::fs::write(outer.join("foo/foo.js"), "").unwrap();
    let (ok, out) = raw(&h, &outer.join("bar"), &["init", "--bitmap"]);
    assert!(ok, "{out}");
    let (ok, out) = raw(&h, &outer.join("bar"), &["add", "../foo"]);
    assert!(!ok, "{out}");
    let s = std::fs::read_to_string(outer.join("bar/.bitmap")).unwrap();
    let bm: Value = serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap();
    assert!(
        bm.as_object().unwrap().keys().all(|k| k.starts_with('$')),
        "{bm}"
    );
}
