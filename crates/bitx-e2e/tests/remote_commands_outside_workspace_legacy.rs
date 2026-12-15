//! Remote commands outside a workspace (e2e/flows/remote-commands-outside-workspace.e2e.ts): bar/foo exported to a
//! global remote (`bit remote add file://… --global`), then run from a directory that is not a workspace.
//! export_import.rs covers `bit status` and `bit list` (no remote) failing outside a workspace
//! (status_outside_a_workspace_fails, list_outside_a_workspace_fails).
//!
//! Translation notes: `listRemoteScope(false)` / `listRemoteScopeParsed` are `bit list <remote> [--json]`;
//! `removeComponentFromRemote` is `bit delete <id> --silent --hard` with `BIT_FEATURES=hard-delete` (as its helper runs it). Output assertions ("found 1 components",
//! "bar/foo") are on `list --json` / `show --json`.

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

/// bar/foo tagged and exported to the global remote `R`; the workspace then removed (`cleanWorkspace`). Returns the
/// case and the empty directory to run in. bitx's export doesn't read global remotes (see
/// export_to_a_global_remote_only), so the export goes through the workspace's scope.json entry, which is then
/// dropped: what the cases run outside the workspace sees only the global remote, as in legacy's scenario.
fn exported_to_a_global_remote() -> (Helper, PathBuf) {
    let h = Helper::new_with_scope(R);
    let dir = h.remote(R);
    h.bit(&format!("remote add file://{} --global", dir.display()));
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    drop_local_remote(&h);
    let outside = h.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    (h, outside)
}

fn drop_local_remote(h: &Helper) {
    let p = h.path(".bit/scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"].as_object_mut().unwrap().remove(R);
    fs::write(&p, v.to_string()).unwrap();
}

/// legacy's setup step: the export reaches a remote known only globally.
#[test]
fn export_to_a_global_remote_only() {
    let h = Helper::new_with_scope(R);
    let dir = h.remote(R);
    drop_local_remote(&h);
    h.bit(&format!("remote add file://{} --global", dir.display()));
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    assert_eq!(h.json(&format!("list {R}")).as_array().unwrap().len(), 1);
}

fn run_in(h: &Helper, dir: &PathBuf, args: &[&str]) -> (bool, String) {
    run_in_env(h, dir, args, &[])
}

fn run_in_env(h: &Helper, dir: &PathBuf, args: &[&str], envs: &[(&str, &str)]) -> (bool, String) {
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
        .envs(envs.iter().copied())
        .output()
        .unwrap();
    (
        out.status.success(),
        strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
    )
}

fn remote_ids(h: &Helper, dir: &PathBuf) -> Vec<String> {
    let (ok, out) = run_in(h, dir, &["list", R, "--json"]);
    assert!(ok, "list {R} --json: {out}");
    let v: Value = serde_json::from_str(&out[out.find('[').unwrap()..]).unwrap();
    v.as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn list_of_the_global_remote_outside_a_workspace() {
    let (h, dir) = exported_to_a_global_remote();
    assert_eq!(remote_ids(&h, &dir), vec![format!("{R}/bar/foo")]);
}

#[test]
#[ignore = "bitx missing: show --legacy (show --remote needs a workspace)"]
fn show_legacy_remote_outside_a_workspace() {
    let (h, dir) = exported_to_a_global_remote();
    let (ok, out) = run_in(
        &h,
        &dir,
        &["show", &format!("{R}/bar/foo"), "--legacy", "--remote"],
    );
    assert!(ok, "{out}");
    assert!(out.contains("bar/foo"), "{out}");
}

#[test]
fn show_remote_outside_a_workspace_fails() {
    let (h, dir) = exported_to_a_global_remote();
    let (ok, out) = run_in(&h, &dir, &["show", &format!("{R}/bar/foo"), "--remote"]);
    assert!(!ok, "{out}");
}

#[test]
fn remove_remote_outside_a_workspace_succeeds() {
    let (h, dir) = exported_to_a_global_remote();
    let (ok, out) = run_in_env(
        &h,
        &dir,
        &["delete", &format!("{R}/bar/foo"), "--silent", "--hard"],
        &[("BIT_FEATURES", "hard-delete")],
    );
    assert!(ok, "{out}");
}

#[test]
fn remove_remote_outside_a_workspace_removes_it() {
    let (h, dir) = exported_to_a_global_remote();
    let (ok, out) = run_in_env(
        &h,
        &dir,
        &["delete", &format!("{R}/bar/foo"), "--silent", "--hard"],
        &[("BIT_FEATURES", "hard-delete")],
    );
    assert!(ok, "{out}");
    assert!(remote_ids(&h, &dir).is_empty());
}
