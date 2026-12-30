//! The deps capabilities against a real workspace, through `App::call` as HTTP and MCP will. No network: packages
//! are given with their versions, and nothing installs from a registry.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;

/// A workspace with one component, `acme.web/utils/a`.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    std::fs::create_dir_all(dir.path().join("utils/a")).unwrap();
    std::fs::write(dir.path().join("utils/a/index.ts"), "export const a = 1;\n").unwrap();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    let opts = bit_core::add::AddOptions { paths: vec!["utils/a".into()], cwd: dir.path().to_path_buf(), id: Some("utils/a".into()), ..Default::default() };
    bit_core::add::add(&ws, &opts).unwrap();
    dir
}

#[test]
fn set_usage_unset() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();

    let set = app.call("deps.set", json!({ "pattern": "utils/a", "packages": ["lodash@4.17.21"] }), &p).unwrap();
    assert_eq!(set["components"], json!(["acme.web/utils/a"]));
    assert_eq!(set["packages"], json!([{ "name": "lodash", "version": "4.17.21" }]));

    let usage = app.call("deps.usage", json!({ "dependency": "lodash" }), &p).unwrap();
    assert_eq!(usage[0]["component"], "acme.web/utils/a", "{usage}");
    assert_eq!(usage[0]["version"], "4.17.21", "{usage}");

    let unset = app.call("deps.unset", json!({ "pattern": "utils/a", "packages": ["lodash"] }), &p).unwrap();
    assert_eq!(unset[0]["component"], "acme.web/utils/a", "{unset}");
    assert_eq!(app.call("deps.usage", json!({ "dependency": "lodash" }), &p).unwrap(), json!([]));
}

#[test]
fn reads_report_bit_cores_errors() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();
    let why = app.call("deps.why", json!({ "package": "lodash" }), &p).unwrap_err();
    assert!(why.message.contains("no installed graph yet"), "{}", why.message);
    let get = app.call("deps.get", json!({ "component": "nope" }), &p).unwrap_err();
    assert!(get.message.contains("no workspace component matches"), "{}", get.message);
}

#[test]
fn bad_lifecycle_is_invalid_input() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let err = app.call("deps.set", json!({ "pattern": "utils/a", "packages": ["x@1"], "lifecycle": "optional" }), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
}

#[test]
fn deps_methods_are_classified() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| m.name.starts_with("deps.")).map(|m| (m.name, m.kind)).collect();
    let expected = [
        ("deps.blame", Kind::Read),
        ("deps.eject", Kind::Write),
        ("deps.fix", Kind::Write),
        ("deps.get", Kind::Read),
        ("deps.install", Kind::Write),
        ("deps.link", Kind::Write),
        ("deps.outdated", Kind::Read),
        ("deps.peer.set", Kind::Write),
        ("deps.peer.unset", Kind::Write),
        ("deps.remove", Kind::Write),
        ("deps.reset", Kind::Write),
        ("deps.set", Kind::Write),
        ("deps.uninstall", Kind::Write),
        ("deps.unset", Kind::Write),
        ("deps.update", Kind::Write),
        ("deps.usage", Kind::Read),
        ("deps.why", Kind::Read),
        ("deps.write", Kind::Write),
    ];
    assert_eq!(kinds, expected.map(|(n, k)| (n.to_string(), k)));
}

#[test]
fn config_under_the_legacy_id_reaches_deps() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let caps = app.describe();
    let deps = caps["capabilities"].as_array().unwrap().iter().find(|c| c["id"] == "cocycles.deps/deps").unwrap();
    assert!(deps["aliases"].as_array().unwrap().contains(&json!("teambit.dependencies/dependency-resolver")));
}

#[test]
fn a_write_waits_for_the_workspace_lock() {
    use std::time::{Duration, Instant};
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();
    let info = app.call("workspace.info", json!(null), &p).unwrap();
    let lock = std::path::Path::new(info["scope_path"].as_str().unwrap()).join("bitx-write.lock");
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    file.lock().unwrap();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(file);
    });
    let started = Instant::now();
    app.call("deps.usage", json!({ "dependency": "lodash" }), &p).unwrap();
    assert!(started.elapsed() < Duration::from_millis(300), "a read doesn't wait: {:?}", started.elapsed());
    app.call("deps.set", json!({ "pattern": "utils/a", "packages": ["lodash@4.17.21"] }), &p).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(350), "a write waits: {:?}", started.elapsed());
    holder.join().unwrap();
}
