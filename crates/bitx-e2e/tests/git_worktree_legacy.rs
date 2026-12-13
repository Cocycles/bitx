//! bit commands inside a git worktree (e2e/harmony/git-worktree.e2e.ts): a worktree (whose `.git` is a file) gets
//! its own scope on the first command - in the worktree's git directory (`git rev-parse --git-dir`), as a clone's is
//! in `.git` (legacy makes a standalone `.bit`, an untracked directory a clone doesn't have), imports, snaps and lanes stay in it, the main workspace is
//! untouched, and a worktree nested in the main workspace never resolves (and wipes) the main scope. Assertions are
//! on state: files and directories, `list --json`, `lane list --json`, the component's head (`cat-component`),
//! `status --json`, exit codes.
//!
//! Translation notes:
//! - `helper.git.initNewGitRepo(true)` runs after the workspace's `bit init` (so the main scope is a standalone
//!   `.bit`), with a committer identity; `git.addWorktree(path, branch)` is `git worktree add -b <branch> <path>`;
//!   `git.removeWorktree(path)` is `git worktree remove --force <path>`.
//! - `scopeHelper.addRemoteScope(remotePath, dir)` is `bit remote add file://<remote>` run in `dir` (legacy's e2e
//!   does the same), the worktree's first bit command.
//! - `command.getHead(id, cwd)`: the `head` of `cat-component <id>` in that workspace.
//! - "should not throw ENOTDIR" (output text) is the command's exit code plus the output not mentioning ENOTDIR.
//! - Legacy's describe shares one worktree across its `it`s (import → snap → lane → remove); each test here replays
//!   the steps it depends on.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(dir).args(args).env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
    assert!(out.status.success(), "git {args:?} in {}: {}{}", dir.display(), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// `bit <args>` run in `dir` (`runCmd(cmd, cwd)`), with the case's HOME: (ok, output).
fn bit_in(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(bin()).current_dir(dir).args(args).env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local")).env("CI", "1").env_remove("BITX_DEBUG").output().unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

fn must(h: &Helper, dir: &Path, args: &[&str]) -> String {
    let (ok, out) = bit_in(h, dir, args);
    assert!(ok, "bit {args:?} in {} failed:\n{out}", dir.display());
    out
}

fn json_in(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let out = must(h, dir, args);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap()..]).unwrap_or_else(|e| panic!("{args:?}: {e}\n{out}"))
}

/// `command.getHead(id, cwd)`.
fn head(h: &Helper, dir: &Path, id: &str) -> String {
    json_in(h, dir, &["cat-component", id])["head"].as_str().unwrap_or_default().to_string()
}

/// `initGitWorkspaceWithExportedComponents(n, gitIgnore)`.
fn git_workspace(n: usize, ignore: &[&str]) -> Helper {
    let h = Helper::with_remote(R);
    git(&h.ws, &["init", "-q"]);
    git(&h.ws, &["config", "user.email", "e2e@bit.dev"]);
    git(&h.ws, &["config", "user.name", "e2e"]);
    h.populate_in(R, n);
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    h.write(".gitignore", &format!("{}\n", ignore.join("\n")));
    git(&h.ws, &["add", "."]);
    git(&h.ws, &["commit", "-q", "-m", "initial commit"]);
    h
}

fn remote_url(h: &Helper) -> String {
    format!("file://{}", h.root.join(R).display())
}

/// The worktree `<ws>-worktree` on `feature-branch`, and the output of its first bit command (remote add).
fn with_worktree() -> (Helper, PathBuf, String) {
    let h = git_workspace(2, &["node_modules/", ".bit/"]);
    let wt = PathBuf::from(format!("{}-worktree", h.ws.display()));
    git(&h.ws, &["worktree", "add", "-q", "-b", "feature-branch", wt.to_str().unwrap()]);
    let first = must(&h, &wt, &["remote", "add", &remote_url(&h)]);
    (h, wt, first)
}

/// … plus `bit import` and `bit status` in the worktree: the status output.
fn imported_worktree() -> (Helper, PathBuf, String) {
    let (h, wt, _) = with_worktree();
    must(&h, &wt, &["import"]);
    let status = must(&h, &wt, &["status"]);
    (h, wt, status)
}

/// … plus comp1 modified and snapped in the worktree: main's head of comp1 before the snap.
fn snapped_in_worktree() -> (Helper, PathBuf, String) {
    let (h, wt, _) = imported_worktree();
    let main_head = head(&h, &h.ws, "comp1");
    must(&h, &wt, &["link"]);
    fs::write(wt.join("comp1").join("worktree-change.js"), "console.log(\"from worktree\");").unwrap();
    must(&h, &wt, &["snap", "comp1", "--message", "snap from worktree"]);
    (h, wt, main_head)
}

// ---------------------------------------------------------------- running bit commands from a git worktree

/// git worktree support › running bit commands from a git worktree › the worktree should have .git as a file, not a
/// directory (sanity).
#[test]
fn the_worktree_dot_git_is_a_file() {
    let (_h, wt, _) = with_worktree();
    assert!(wt.join(".git").is_file());
}

/// … › the first bit command should not throw ENOTDIR.
#[test]
fn the_first_command_does_not_throw_enotdir() {
    let (_h, _wt, first) = with_worktree();
    assert!(!first.contains("ENOTDIR"), "{first}");
}

/// The worktree's scope: `bit` in its own git directory (`.git/worktrees/<name>`), never the main checkout's.
fn worktree_scope(wt: &Path) -> PathBuf {
    PathBuf::from(git(wt, &["rev-parse", "--absolute-git-dir"]).trim()).join("bit")
}

/// … › should auto-init a scope of its own for the worktree (never compose .git/bit). bitx: in the worktree's git
/// directory, as a clone's is in `.git` - no untracked `.bit/` in the worktree (legacy: a standalone `.bit`).
#[test]
fn the_worktree_gets_a_standalone_scope() {
    let (_h, wt, _) = with_worktree();
    let scope = worktree_scope(&wt);
    assert!(scope.join("objects").is_dir(), "{}", scope.display());
    assert!(scope.join("scope.json").is_file());
    assert!(!wt.join(".bit").exists());
    assert!(git(&wt, &["status", "--porcelain", "--untracked-files=all"]).lines().all(|l| !l.contains(".bit/")));
}

/// … › bit import and bit status in the worktree › bit status should run successfully (no ENOTDIR crash).
#[test]
fn status_in_the_worktree_succeeds() {
    let (_h, _wt, status) = imported_worktree();
    assert!(!status.contains("ENOTDIR"), "{status}");
}

/// … › bit import and bit status in the worktree › bit list should show the components with their exported version.
#[test]
fn list_in_the_worktree_has_the_exported_versions() {
    let (h, wt, _) = imported_worktree();
    let list = json_in(&h, &wt, &["list", "--json"]);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    let comp1 = list.iter().find(|c| c["id"].as_str().unwrap_or("").contains("comp1")).unwrap();
    assert_eq!(comp1["currentVersion"], "0.0.1", "{comp1}");
}

/// … › snapping in the worktree › the snap should land in the worktree scope.
#[test]
fn the_snap_lands_in_the_worktree_scope() {
    let (h, wt, main_head) = snapped_in_worktree();
    assert_ne!(head(&h, &wt, "comp1"), main_head);
}

/// … › snapping in the worktree › the main workspace scope should be unaffected.
#[test]
fn the_main_scope_is_unaffected_by_the_worktree_snap() {
    let (h, _wt, main_head) = snapped_in_worktree();
    assert_eq!(head(&h, &h.ws, "comp1"), main_head);
}

/// … › snapping in the worktree › the main workspace status should remain clean.
#[test]
fn the_main_status_stays_clean() {
    let (h, _wt, _) = snapped_in_worktree();
    let status = h.status();
    for (k, v) in status.as_object().unwrap() {
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "{k}: {status}");
        }
    }
}

/// … › lanes are independent per worktree › the worktree should be on the new lane.
#[test]
fn the_worktree_is_on_its_new_lane() {
    let (h, wt, _) = snapped_in_worktree();
    must(&h, &wt, &["lane", "create", "worktree-lane"]);
    let lanes = json_in(&h, &wt, &["lane", "list", "--json"]);
    assert_eq!(lanes["currentLane"], "worktree-lane", "{lanes}");
}

/// … › lanes are independent per worktree › the main workspace should stay on main and not know the lane.
#[test]
fn the_main_workspace_does_not_know_the_worktree_lane() {
    let (h, wt, _) = snapped_in_worktree();
    must(&h, &wt, &["lane", "create", "worktree-lane"]);
    let lanes = h.json("lane list");
    assert_eq!(lanes["currentLane"], "main", "{lanes}");
    let names: Vec<String> = lanes["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().or(l["id"]["name"].as_str()).map(str::to_string))
        .collect();
    assert!(!names.contains(&"worktree-lane".to_string()), "{lanes}");
}

/// … › git worktree remove cleans up the scope › the worktree directory (and its scope) should be gone.
#[test]
fn removing_the_worktree_removes_its_scope() {
    let (h, wt, _) = snapped_in_worktree();
    must(&h, &wt, &["lane", "create", "worktree-lane"]);
    let scope = worktree_scope(&wt);
    git(&h.ws, &["worktree", "remove", "--force", wt.to_str().unwrap()]);
    git(&h.ws, &["worktree", "prune"]);
    assert!(!wt.exists());
    assert!(!scope.exists(), "{}", scope.display());
}

// ---------------------------------------------------------------- a worktree nested inside the main workspace

fn nested() -> (Helper, PathBuf) {
    let h = git_workspace(1, &["node_modules/", ".bit/", "nested-wt/"]);
    let wt = h.ws.join("nested-wt");
    git(&h.ws, &["worktree", "add", "-q", "-b", "nested-branch", wt.to_str().unwrap()]);
    (h, wt)
}

fn main_objects_non_empty(h: &Helper) -> bool {
    fs::read_dir(h.ws.join(".bit").join("objects")).map(|mut d| d.next().is_some()).unwrap_or(false)
}

/// … › a worktree nested inside the main workspace directory › bit init --reset-scope as the first command in the
/// fresh worktree should not wipe the main scope. (bitx's flag for a fresh scope is `--reset-hard`; legacy's
/// `--reset-scope` is tried first, as legacy's `runWithTryCatch` tolerates its failure either way.)
#[test]
fn reset_scope_in_a_nested_worktree_keeps_the_main_scope() {
    let (h, wt) = nested();
    let _ = bit_in(&h, &wt, &["init", "--reset-scope"]);
    assert!(main_objects_non_empty(&h));
    let _ = bit_in(&h, &wt, &["init", "--reset-hard"]);
    assert!(main_objects_non_empty(&h));
}

/// … › bit commands in the nested worktree should use its own scope, not the main one.
#[test]
fn a_nested_worktree_uses_its_own_scope() {
    let (h, wt) = nested();
    let _ = bit_in(&h, &wt, &["init", "--reset-scope"]);
    must(&h, &wt, &["remote", "add", &remote_url(&h)]);
    must(&h, &wt, &["import"]);
    must(&h, &wt, &["status"]);
    assert!(worktree_scope(&wt).join("objects").is_dir());
    assert!(!wt.join(".bit").exists());
    assert!(main_objects_non_empty(&h));
}
