//! The app-runtime capability against a real workspace, through `App::call`.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;

#[test]
fn apps_list_in_an_empty_workspace() {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let list = app.call("apps.list", json!(null), &Progress::silent()).unwrap();
    assert_eq!(list["apps"], json!([]));
    assert!(!list["app_types"].as_array().unwrap().is_empty(), "{list}");
}

#[test]
fn apps_outside_a_workspace_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let err = app.call("apps.list", json!(null), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::NotFound);
}

#[test]
fn only_apps_list_is_exposed() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let apps: Vec<_> = app.methods().into_iter().filter(|m| m.name.starts_with("apps.")).map(|m| (m.name, m.kind)).collect();
    assert_eq!(apps, [("apps.list".to_string(), Kind::Read)]);
}
