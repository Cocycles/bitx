//! Capabilities serve the workspace they're built for (`bitx_capabilities::app(root)`), whatever directory the process
//! runs in: `bitx start`'s `/api/v1` (and later servers) can serve a workspace that isn't the process's current
//! directory, or several. Two workspaces in one process, the process elsewhere: every read and write lands in the
//! workspace the app was built for, the remotes are that workspace's, and nothing is created in the current directory.
//!
//! One test in this binary: it changes the process's current directory.

use bit_core::workspace::init::{init, init_bare, InitOptions};
use harmony::Progress;
use serde_json::json;
use std::path::Path;

/// bit.cloud off, the user's globals in a temp directory (no token, no global remotes).
fn offline() {
    let globals = tempfile::tempdir().unwrap().keep();
    std::env::set_var("BIT_GLOBALS_DIR", globals);
    std::env::set_var("BITX_BIT_CLOUD", "off");
    for k in ["BIT_CLOUD_TOKEN", "BIT_CONFIG_USER_TOKEN", "BITX_KEYCHAIN"] {
        std::env::remove_var(k);
    }
}

fn workspace(scope: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some(scope.into()), ..Default::default() }).unwrap();
    dir
}

fn app(dir: &Path) -> harmony::App {
    bitx_capabilities::app(dir.to_path_buf()).unwrap()
}

/// The remotes in a workspace's local scope.json.
fn local_remotes(ws: &Path) -> serde_json::Value {
    let scope = bit_core::workspace::scope_path_for(ws);
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(scope.join("scope.json")).unwrap()).unwrap();
    v["remotes"].clone()
}

fn names(list: &serde_json::Value) -> Vec<String> {
    list["remotes"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn two_workspaces_served_from_elsewhere() {
    offline();
    let p = Progress::silent();
    // the process runs in a directory that is no workspace
    let elsewhere = tempfile::tempdir().unwrap();
    std::env::set_current_dir(elsewhere.path()).unwrap();

    let a = workspace("shared");
    let b = workspace("other");
    let shared = tempfile::tempdir().unwrap();
    init_bare(shared.path(), Some("shared"), None).unwrap();
    let (app_a, app_b) = (app(a.path()), app(b.path()));

    // each app is its own workspace
    let info_a = app_a.call("workspace.info", json!(null), &p).unwrap();
    let info_b = app_b.call("workspace.info", json!(null), &p).unwrap();
    assert_eq!(Path::new(info_a["root"].as_str().unwrap()), a.path());
    assert_eq!(Path::new(info_b["root"].as_str().unwrap()), b.path());
    assert_eq!(info_a["default_scope"], "shared", "{info_a}");
    assert_eq!(info_b["default_scope"], "other", "{info_b}");

    // a remote added through A is A's alone
    app_a.call("remote.add", json!({ "url": shared.path().to_str().unwrap() }), &p).unwrap();
    assert!(local_remotes(a.path())["shared"].as_str().is_some_and(|u| u.starts_with("file://")), "{}", local_remotes(a.path()));
    assert_eq!(local_remotes(b.path())["shared"], json!(null));
    assert_eq!(names(&app_a.call("remote.list", json!({}), &p).unwrap()), ["shared"]);
    assert_eq!(names(&app_b.call("remote.list", json!({}), &p).unwrap()), Vec::<String>::new());

    // a component snapped and exported through A: A's objects, sent to A's file remote (the process's directory has
    // no remotes - an export reading them there would go to bit.cloud, which is off)
    std::fs::create_dir_all(a.path().join("comp1")).unwrap();
    std::fs::write(a.path().join("comp1/index.js"), "module.exports = () => 1;\n").unwrap();
    let ws_a = bit_core::workspace::Workspace::find(a.path()).unwrap();
    let opts = bit_core::add::AddOptions { paths: vec!["comp1".into()], cwd: a.path().to_path_buf(), id: None, main: None, namespace: None, scope: None, env: None, root: false };
    bit_core::add::add(&ws_a, &opts).unwrap();
    let snapped = app_a.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    assert_eq!(snapped["versions"][0]["id"], "shared/comp1", "{snapped}");
    assert_eq!(app_b.call("workspace.status", json!({}), &p).unwrap()["components"], json!([]));
    let exported = app_a.call("units.export", json!({}), &p).unwrap();
    assert!(exported.to_string().contains("shared/comp1"), "{exported}");
    assert!(std::fs::read_to_string(shared.path().join("index.json")).unwrap().contains("comp1"));

    // B reads it from the same scope through its own remote
    app_b.call("remote.add", json!({ "url": shared.path().to_str().unwrap() }), &p).unwrap();
    app_b.call("units.import", json!({ "ids": ["shared/comp1"], "objects_only": true }), &p).unwrap();
    let log = app_b.call("units.log", json!({ "id": "shared/comp1" }), &p).unwrap();
    assert_eq!(log.as_array().map(Vec::len), Some(1), "{log}");
    let shown = app_b.call("units.show", json!({ "id": "shared/comp1", "remote": true }), &p).unwrap();
    assert!(shown.to_string().contains("comp1"), "{shown}");

    // nothing was written where the process runs
    let left: Vec<_> = std::fs::read_dir(elsewhere.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the current directory got {left:?}");
}
