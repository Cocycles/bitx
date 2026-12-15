//! `bit lane import --branch` (e2e/harmony/lanes/lane-import-git-branch.e2e.ts): importing an exported lane into a
//! git repo creates and checks out a git branch named after the lane id; when the branch exists it warns and still
//! imports; after a lane import with `--branch`, `git checkout <main branch>` brings the workspace back to main with a
//! clean status.
//! Assertions are on state: `lane list --json` currentLane, `git branch --show-current`, `status --json`.
//! Cases whose scenario hits a bitx gap are kept with `#[ignore = "bitx missing: …"]`.
//!
//! Translation notes: `helper.git.initNewGitRepo(true)` is `git init` (user name/email passed with `-c`);
//! `getNewBareScope()`'s git twin is a `git init --bare` directory of the case. `importLane(name, '--branch')` is
//! `lane import <remote>/<name> --branch` (bitx has `--branch` on `switch` only, not on `lane import`).
//! The warning "Failed to create git branch" + git's "fatal: a branch named … already exists" is legacy's output,
//! asserted as is.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::path::Path;
use std::process::Command;

const LANE: &str = "my-test-lane";

fn git(dir: &Path, args: &str) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=tester",
            "-c",
            "user.email=tester@example.com",
            "-c",
            "init.defaultBranch=master",
        ])
        .args(args.split_whitespace())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// importing an exported lane into a git repo: the lane (comp1) created and exported once
fn exported_lane() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit(&format!("lane create {LANE}"));
    h.bit("snap -m s1");
    h.bit("export");
    h
}

/// … › when no git branch with the lane name exists › should import the lane successfully
#[test]
fn import_with_branch_imports_the_lane() {
    let h = exported_lane();
    let b = fresh(&h, "ws2");
    git(&b.ws, "init");
    sw(&b, &format!("lane import {R}/{LANE} --branch"));
    assert_eq!(current_lane(&b), LANE);
}

/// … › when no git branch with the lane name exists › should checkout to the branch with the same name as the lane id
#[test]
fn import_with_branch_checks_out_a_git_branch_named_after_the_lane() {
    let h = exported_lane();
    let b = fresh(&h, "ws2");
    git(&b.ws, "init");
    sw(&b, &format!("lane import {R}/{LANE} --branch"));
    assert_eq!(
        git(&b.ws, "branch --show-current").trim(),
        format!("{R}/{LANE}")
    );
}

fn with_existing_branch(h: &Helper) -> (Helper, String) {
    let b = fresh(h, "ws2");
    git(&b.ws, "init");
    b.write(".gitignore", "node_modules/\n.bit/\n");
    git(&b.ws, "add .");
    git(&b.ws, "commit -m initial");
    let full = format!("{R}/{LANE}");
    git(&b.ws, &format!("branch {full}"));
    let out = sw(&b, &format!("lane import {R}/{LANE} --branch"));
    (b, out)
}

/// … › when the git branch already exists › should warn that the git branch could not be created
#[test]
fn import_with_existing_branch_warns() {
    let h = exported_lane();
    let (_b, out) = with_existing_branch(&h);
    assert!(out.contains("Failed to create git branch"), "{out}");
    assert!(
        out.contains(&format!(
            "fatal: a branch named '{R}/{LANE}' already exists"
        )),
        "{out}"
    );
}

/// … › when the git branch already exists › should still import the lane successfully
#[test]
fn import_with_existing_branch_still_imports() {
    let h = exported_lane();
    let (b, _) = with_existing_branch(&h);
    assert_eq!(current_lane(&b), LANE);
}

/// import lane after remote lane changes › switching git back to main should switch the lane as well to main and keep
/// status clean
#[test]
fn git_checkout_main_after_lane_import_switches_to_main() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    let bare = h.root.join("bare-git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, "init --bare");
    git(&h.ws, "init");
    git(&h.ws, &format!("remote add origin {}", bare.display()));
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h.ws, "add .");
    git(&h.ws, "commit -m initial");
    let main_branch = git(&h.ws, "branch --show-current").trim().to_string();
    git(&h.ws, &format!("push -u origin {main_branch}"));
    let backup = snapshot(&h, "backup");

    h.bit(&format!("lane create {LANE}"));
    h.write(
        "comp1/index.js",
        &format!("{}\n console.log(1)", h.read("comp1/index.js")),
    );
    h.bit("snap -m s1");
    h.bit("export");

    restore(&h, &backup);
    sw(&h, &format!("lane import {R}/{LANE} --branch"));
    assert_eq!(current_lane(&h), LANE);
    git(&h.ws, "add .");
    git(&h.ws, "commit -m pr");
    git(&h.ws, &format!("push origin {main_branch}"));

    git(&h.ws, &format!("checkout {main_branch}"));
    assert_eq!(current_lane(&h), "main");
    assert_clean(&h);
}
