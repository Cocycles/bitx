//! The impact capabilities against a real (empty) workspace, through `App::call`. Offline: no bit.cloud.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Kind, Progress};
use serde_json::json;

fn workspace() -> (tempfile::TempDir, harmony::App) {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    (dir, app)
}

#[test]
fn methods_are_reads() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| m.capability.starts_with("cocycles.impact/")).map(|m| (m.name, m.kind)).collect();
    assert_eq!(kinds, [("graph.dependents".to_string(), Kind::Read), ("impact.check".to_string(), Kind::Read)]);
}

#[test]
fn impact_of_no_changes() {
    let (_dir, app) = workspace();
    let r = app.call("impact.check", json!({ "offline": true }), &Progress::silent()).unwrap();
    // `bitx impact --json`'s shape, unwrapped
    assert_eq!(r["seeds"], json!([]));
    assert_eq!(r["total"], 0);
    assert_eq!(r["laneScope"].is_string(), true);
}

#[test]
fn dependents_of_an_unknown_component_fail_with_bit_cores_message() {
    let (_dir, app) = workspace();
    let err = app.call("graph.dependents", json!({ "id": "acme.web/nope" }), &Progress::silent()).unwrap_err();
    assert!(!err.message.is_empty());
}

#[test]
fn default_base_is_only_for_unversioned_manifest_workspaces() {
    let (dir, _app) = workspace();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    assert_eq!(bitx_capabilities::impact::default_base(&ws), None);
}
