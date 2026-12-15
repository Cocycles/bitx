//! `bit remote` (e2e/commands/remote.e2e.ts): a remote added with `--global` is listed by `bit remote` in every
//! workspace and is deleted only with `--global`; a local remote is listed only in its workspace and deleted only
//! without `--global`; adding a scope path that doesn't exist fails with ScopeNotFound.
//!
//! The remote is a bare scope created under `<case>/scopes/` (not the case root, so `another_workspace` doesn't
//! connect it). Each case has its own HOME, so the global remotes are private to it.
//! Translation notes: legacy's `bit remote` (no `--global`) lists the scope's remotes merged with the global ones
//! (`getScopeRemotes`); error messages are asserted as failures (the remote is still listed / still absent), the
//! ScopeNotFound error by its path in the output.

use crate::common;

use common::*;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

/// A bare scope `<case>/scopes/remote-scope`, not connected anywhere.
fn bare_scope(h: &Helper) -> PathBuf {
    let dir = h.root.join("scopes").join(R);
    if !dir.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let out = Command::new(bin())
            .current_dir(&dir)
            .args(["init", "--bare", R])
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
    }
    dir
}

fn global_remote() -> Helper {
    let h = Helper::new();
    let dir = bare_scope(&h);
    h.bit(&format!("remote add file://{} --global", dir.display()));
    h
}

fn local_remote() -> Helper {
    let h = Helper::new();
    let dir = bare_scope(&h);
    h.bit(&format!("remote add file://{}", dir.display()));
    h
}

/// adding a global remote › should be shown when running "bit remote"
#[test]
fn a_global_remote_is_listed() {
    let h = global_remote();
    let out = h.bit("remote");
    assert!(out.contains(R), "{out}");
}

/// adding a global remote › should be shown from any other workspace as well
#[test]
fn a_global_remote_is_listed_in_another_workspace() {
    let h = global_remote();
    let other = h.another_workspace("ws2", "my-scope");
    let out = other.bit("remote");
    assert!(out.contains(R), "{out}");
}

/// adding a global remote › deleting remote › deleting a non-exist remote should throw an error
#[test]
fn deleting_a_missing_remote_fails() {
    let h = global_remote();
    let other = h.another_workspace("ws2", "my-scope");
    let out = other.fails("remote del non-exist-remote");
    assert!(out.contains("non-exist-remote"), "{out}");
}

/// adding a global remote › deleting remote › deleting the global remote without "--global" flag should throw an error
#[test]
fn deleting_a_global_remote_without_global_fails() {
    let h = global_remote();
    let other = h.another_workspace("ws2", "my-scope");
    other.fails(&format!("remote del {R}"));
    assert!(
        other.bit("remote --global").contains(R),
        "the global remote is kept"
    );
}

/// adding a global remote › deleting remote › should successfully delete the global remote when "--global" flag was
/// used
#[test]
fn deleting_a_global_remote_with_global() {
    let h = global_remote();
    let other = h.another_workspace("ws2", "my-scope");
    other.bit(&format!("remote del {R} --global"));
    assert!(!other.bit("remote").contains(R));
    assert!(!other.bit("remote --global").contains(R));
}

/// adding a local remote › should be shown when running "bit remote"
#[test]
fn a_local_remote_is_listed() {
    let h = local_remote();
    let out = h.bit("remote");
    assert!(out.contains(R), "{out}");
}

/// adding a local remote › should not be shown from other workspace
#[test]
fn a_local_remote_is_not_listed_in_another_workspace() {
    let h = local_remote();
    let other = h.another_workspace("ws2", "my-scope");
    let out = other.bit("remote");
    assert!(!out.contains(R), "{out}");
}

/// adding a local remote › deleting remote › deleting the remote with "--global" flag should throw an error
#[test]
fn deleting_a_local_remote_with_global_fails() {
    let h = local_remote();
    h.fails(&format!("remote del {R} --global"));
    assert!(h.bit("remote").contains(R), "the local remote is kept");
}

/// adding a local remote › deleting remote › should successfully delete the remote when "--global" flag was not used
#[test]
fn deleting_a_local_remote() {
    let h = local_remote();
    h.bit(&format!("remote del {R}"));
    assert!(!h.bit("remote").contains(R));
}

/// adding a non exist local remote with relative path › should throw ScopeNotFound error
#[test]
fn adding_a_missing_scope_path_fails() {
    let h = Helper::new();
    let out = h.fails("remote add file://non-exist-dir");
    // ScopeNotFound(<workspace>/non-exist-dir)
    assert!(out.contains("non-exist-dir"), "{out}");
    assert!(!h.bit("remote").contains("non-exist-dir"));
}
