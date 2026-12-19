//! `bitx ci merge` when the committed `.bitmap` is behind the scope's heads: a component's `.bitmap` version is an
//! ancestor of its head on main (the head was tagged elsewhere and its `.bitmap` never committed back), so the files
//! in git are the older version's (plus whatever the merged pull request changed). The merge's checkout to main head
//! (forceOurs, legacy's) moved the `.bitmap` entry to the head and kept those files: the tag then released the older
//! files on top of the head, silently dropping what the head had changed. Now a component behind its head is brought
//! forward: its head's files written (or merged with the pull request's changes), and a conflict between the two
//! stops the run before anything is tagged. Never a version with the older files.

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "stale-scope";
const OLD: &str = "module.exports = () => 'comp1';";
const HEAD: &str = "module.exports = () => 'comp1 head change';";

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("GITHUB_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// comp1 (index.js + extra.js) and comp2 (comp1 requires it) tagged 0.0.1, exported, committed and pushed. Then comp1
/// tagged 0.0.2 changing index.js, exported, and the workspace put back to the commit: `.bitmap` and the files say
/// 0.0.1, the scope's head is 0.0.2.
fn behind_head() -> Helper {
    let h = Helper::with_remote(R);
    let bare = h.root.join("origin.git");
    git(&h, &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["remote", "add", "origin", bare.to_str().unwrap()]);
    h.write("comp1/extra.js", "module.exports = 'extra v1';");
    h.populate_in(R, 2);
    h.write("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\n{OLD}\n"));
    h.bit("tag -m first");
    h.bit("export");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "initial commit"]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);

    h.write("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\n{HEAD}\n"));
    h.bit("tag comp1 -m head-change");
    h.bit("export");
    git(&h, &["checkout", "--", "."]);
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1", "{}", h.bitmap());
    assert!(h.read("comp1/index.js").contains(OLD));
    h
}

/// A pull request's branch, committed and merged into main (git only).
fn merge_pr(h: &Helper, files: &[(&str, &str)]) {
    git(h, &["checkout", "-q", "-b", "feature/pr"]);
    for (f, c) in files {
        h.write(f, c);
    }
    git(h, &["add", "."]);
    git(h, &["commit", "-q", "-m", "fix: the pull request's change"]);
    git(h, &["checkout", "-q", "main"]);
    git(h, &["merge", "-q", "feature/pr"]);
}

/// The files of `<R>/comp1` at the remote's newest version, as a fresh workspace imports them: (version, index.js,
/// extra.js).
fn released(h: &Helper, name: &str) -> (String, String, String) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let other = h.another_workspace(&format!("probe-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)), R);
    other.bit(&format!("import {R}/{name} -x"));
    let entry = &other.bitmap()[name];
    let dir = entry["rootDir"].as_str().unwrap().to_string();
    let read = |f: &str| std::fs::read_to_string(other.path(&format!("{dir}/{f}"))).unwrap_or_default();
    (entry["version"].as_str().unwrap_or_default().to_string(), read("index.js"), read("extra.js"))
}

/// The merged pull request changed nothing of comp1: its head is already released, so nothing of it is tagged - and
/// what's left in the workspace is the head's files, not 0.0.1's.
#[test]
fn ci_merge_writes_the_head_files_of_an_unchanged_component() {
    let h = behind_head();
    merge_pr(&h, &[("README.md", "# docs only\n")]);
    let out = h.run("ci merge --message stale-bitmap");
    assert!(out.ok, "{}", out.out);
    let (version, index, _) = released(&h, "comp1");
    assert!(!index.contains(OLD), "a version released 0.0.1's files on top of the head ({version}):\n{index}\n{}", out.out);
    assert_eq!(version, "0.0.2", "the head is already released, nothing to tag for comp1:\n{}", out.out);
    assert!(h.read("comp1/index.js").contains(HEAD), "{}", h.read("comp1/index.js"));
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

/// The pull request changed another file of comp1: the version tagged has both the head's change and the pull
/// request's.
#[test]
fn ci_merge_tags_the_head_merged_with_the_pull_requests_change() {
    let h = behind_head();
    merge_pr(&h, &[("comp1/extra.js", "module.exports = 'extra from the pull request';")]);
    let out = h.run("ci merge --message stale-bitmap");
    if !out.ok {
        // refusing is safe too: nothing released
        assert_eq!(released(&h, "comp1").0, "0.0.2", "{}", out.out);
        panic!("a clean merge with the head is expected:\n{}", out.out);
    }
    let (version, index, extra) = released(&h, "comp1");
    assert!(!index.contains(OLD), "{version} released 0.0.1's index.js, dropping the head's change:\n{index}\n{}", out.out);
    assert!(index.contains(HEAD), "{version}: {index}");
    assert!(extra.contains("from the pull request"), "{version}: {extra}");
    assert_eq!(version, "0.0.3", "{}", out.out);
}

/// The pull request changed the same lines the head changed: there's no telling which is right, so the run stops
/// before tagging - nothing released, the head still the newest version.
#[test]
fn ci_merge_refuses_when_the_pull_request_conflicts_with_the_head() {
    let h = behind_head();
    merge_pr(&h, &[("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\nmodule.exports = () => 'comp1 pr change';\n"))]);
    let out = h.run("ci merge --message stale-bitmap");
    assert!(!out.ok, "a conflict with the head must stop the run:\n{}", out.out);
    assert!(out.out.contains("comp1"), "{}", out.out);
    let (version, index, _) = released(&h, "comp1");
    assert_eq!(version, "0.0.2", "{}", out.out);
    assert!(index.contains(HEAD), "{index}");
}

/// The committed `.bitmap` is a lane's (the merge switches to main first), forked from main at 0.0.1: `snap comp2`
/// auto-snapped its dependent comp1 on the lane from 0.0.1's files, diverged from comp1's head 0.0.2 on main. The
/// switch to main merges the head in from the version both share - the lane's comp2 is released, and comp1 with the
/// head's change, never 0.0.1's files.
#[test]
fn ci_merge_from_a_lane_bitmap_keeps_the_head_change_of_an_auto_snapped_dependent() {
    let h = behind_head();
    lane_pr(&h, "comp2/index.js", "module.exports = () => 'comp2 on the lane';", "comp2");
    let out = h.run("ci merge --message stale-bitmap");
    assert!(out.ok, "{}", out.out);
    let (version, index, _) = released(&h, "comp1");
    assert!(!index.contains(OLD), "{version} released 0.0.1's index.js, dropping the head's change:\n{index}\n{}", out.out);
    assert!(index.contains(HEAD), "{version}: {index}");
    assert!(h.read("comp1/index.js").contains(HEAD), "{}", h.read("comp1/index.js"));
}

/// A lane's `.bitmap` again, the lane changing comp1's extra.js from 0.0.1 while main's head 0.0.2 changed its
/// index.js: the version released has both.
#[test]
fn ci_merge_from_a_lane_bitmap_merges_the_lanes_change_with_the_head() {
    let h = behind_head();
    lane_pr(&h, "comp1/extra.js", "module.exports = 'extra from the lane';", "comp1");
    let out = h.run("ci merge --message stale-bitmap");
    assert!(out.ok, "{}", out.out);
    let (version, index, extra) = released(&h, "comp1");
    assert!(!index.contains(OLD), "{version} released 0.0.1's index.js, dropping the head's change:\n{index}\n{}", out.out);
    assert!(index.contains(HEAD), "{version}: {index}");
    assert!(extra.contains("from the lane"), "{version}: {extra}");
}

/// A pull request made on a lane (`file` changed, `comp` snapped and exported there), its lane `.bitmap` committed and
/// merged into main.
fn lane_pr(h: &Helper, file: &str, content: &str, comp: &str) {
    git(h, &["checkout", "-q", "-b", "feature/pr"]);
    h.bit("lane create dev");
    h.write(file, content);
    h.bit(&format!("snap {comp} -m lane-snap"));
    h.bit("export");
    git(h, &["add", "."]);
    git(h, &["commit", "-q", "-m", &format!("fix: {comp} on the lane")]);
    git(h, &["checkout", "-q", "main"]);
    git(h, &["merge", "-q", "feature/pr"]);
}
