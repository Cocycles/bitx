//! `loadBit()` (e2e/harmony/load-bit.e2e.ts): loading a workspace and scopes, and failing to load a workspace whose
//! `defaultScope` is invalid.
//!
//! Translation notes:
//! - Legacy calls the programmatic `loadBit(path)` API (bitx has no JS API) and reads `ScopeMain.name` /
//!   `Workspace.path`. Here a scope "loads" as the scope directory's `scope.json` name (a bare scope created with
//!   `init --bare`, the remote, and the workspace's local scope `.bit/scope.json`, whose name starts with the
//!   workspace directory's name as legacy's local scope name does), and the workspace loads as `bit status`
//!   succeeding in it.
//! - `loadBit` throwing `InvalidScopeName`: a workspace command (`bit status`) failing.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote";

fn scope_name(scope_json: &Path) -> String {
    let v: Value = serde_json::from_str(&fs::read_to_string(scope_json).unwrap()).unwrap();
    v["name"].as_str().unwrap_or_default().to_string()
}

/// `workspaceJsonc.read()` + set `defaultScope` + `write()`.
fn set_default_scope(h: &Helper, scope: &str) {
    let s = h.read("workspace.jsonc");
    let start = s
        .find("\"defaultScope\"")
        .expect("defaultScope in workspace.jsonc");
    let value_start = start + s[start..].find(':').unwrap() + 1;
    let q1 = value_start + s[value_start..].find('"').unwrap();
    let q2 = q1 + 1 + s[q1 + 1..].find('"').unwrap();
    h.write(
        "workspace.jsonc",
        &format!("{}\"{scope}\"{}", &s[..q1], &s[q2 + 1..]),
    );
}

#[test]
fn loads_a_valid_workspace_and_three_different_scopes() {
    let h = Helper::with_remote(R);
    let bare = h.remote("bare-scope");
    h.bit("status");
    assert!(h.path(".bit").is_dir());
    assert!(scope_name(&bare.join("scope.json")).starts_with("bare-scope"));
    assert!(scope_name(&h.root.join(R).join("scope.json")).starts_with(R));
    let ws_dir = h.ws.file_name().unwrap().to_string_lossy().to_string();
    let local = scope_name(&h.path(".bit/scope.json"));
    assert!(
        local.starts_with(&ws_dir),
        "local scope name {local} should start with {ws_dir}"
    );
}

#[test]
fn throws_when_default_scope_is_invalid() {
    let h = Helper::with_remote(R);
    set_default_scope(&h, "hi/");
    assert!(h
        .read("workspace.jsonc")
        .contains("\"defaultScope\": \"hi/\""));
    h.fails("status");
}
