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
    let names = |n: &[&str]| n.iter().map(|n| (n.to_string(), Kind::Read)).collect::<Vec<_>>();
    assert_eq!(kinds, names(&["api.diff", "api.show", "graph.dependents", "graph.units", "impact.check"]));
}

/// A workspace with two new components, `acme.web/app` using `acme.web/lib`.
fn workspace_with_two_components() -> (tempfile::TempDir, harmony::App) {
    let (dir, app) = workspace();
    for (name, body) in [("lib", "export const one = () => 1;\n"), ("app", "import { one } from '@acme/web.lib';\nexport const two = () => one() + 1;\n")] {
        let comp = dir.path().join(name);
        std::fs::create_dir_all(&comp).unwrap();
        std::fs::write(comp.join("index.ts"), body).unwrap();
    }
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    let opts = bit_core::add::AddOptions { paths: vec!["lib".into(), "app".into()], cwd: dir.path().to_path_buf(), id: None, main: None, namespace: None, scope: None, env: None, root: false };
    bit_core::add::add(&ws, &opts).unwrap();
    (dir, app)
}

#[test]
fn units_graph_lists_the_workspace_units() {
    let (_dir, app) = workspace_with_two_components();
    let g = app.call("graph.units", json!({}), &Progress::silent()).unwrap();
    assert_eq!(g["nodes"], json!(["acme.web/app", "acme.web/lib"]), "{g}");
    let edges = g["edges"].as_array().unwrap();
    assert!(edges.iter().all(|e| e["source"].is_string() && e["target"].is_string() && e["kind"].is_string()), "{g}");
    // the workspace's own units only, unless include_dependencies
    assert!(edges.iter().all(|e| e["target"].as_str().unwrap().starts_with("acme.web/")), "{g}");
}

#[test]
fn api_diff_compares_with_each_units_version() {
    let (dir, app) = workspace_with_two_components();
    let p = Progress::silent();
    // never versioned: nothing to compare, each unit is new (syntax only: no TypeScript in a test)
    let r = app.call("api.diff", json!({ "syntax": true }), &p).unwrap();
    assert_eq!(r["since"], json!(null), "{r}");
    let units = r["units"].as_array().unwrap();
    assert_eq!(units.len(), 2, "{r}");
    assert!(units.iter().all(|u| u["new"] == true && u["changes"].is_null()), "{r}");
    assert_eq!(r["types"]["skipped"], "--syntax");
    assert!(r.get("changes").is_none() && r.get("compared").is_none(), "the CLI's fields stay in-process");

    // an export added since the snap: a feature, a minor bump
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    std::fs::write(dir.path().join("lib/index.ts"), "export const one = () => 1;\nexport const three = 3;\n").unwrap();
    let r = app.call("api.diff", json!({ "syntax": true }), &p).unwrap();
    let units = r["units"].as_array().unwrap();
    assert_eq!(units.len(), 1, "{r}");
    assert_eq!(units[0]["id"], "acme.web/lib");
    assert_eq!(units[0]["new"], false);
    assert_eq!(units[0]["bump"], "minor", "{r}");
    assert!(units[0]["changes"].as_array().unwrap().iter().any(|c| c["name"] == "three" && c["change"] == "added"), "{r}");

    // nothing selected: nothing compared
    let none = app.call("api.diff", json!({ "pattern": "acme.web/nothing-here", "syntax": true }), &p);
    if let Ok(none) = none {
        assert_eq!(none["units"], json!([]), "{none}");
    }
    // a base that isn't a commit: bit-core's error, in its words
    let err = app.call("api.diff", json!({ "base": "no-such-rev" }), &p).unwrap_err();
    assert!(err.message.contains("no-such-rev"), "{}", err.message);
    assert_eq!(app.call("api.diff", json!({ "syntax": "yes" }), &p).unwrap_err().code, harmony::Code::InvalidInput);
}

#[test]
fn api_show_reads_each_units_exports() {
    let (_dir, app) = workspace_with_two_components();
    let p = Progress::silent();
    let r = app.call("api.show", json!({ "pattern": "acme.web/lib" }), &p).unwrap();
    let units = r.as_array().unwrap();
    assert_eq!(units.len(), 1, "{r}");
    assert_eq!(units[0]["id"], "acme.web/lib");
    assert!(units[0]["items"].as_array().unwrap().iter().any(|i| i["name"] == "one"), "{r}");
    // the selection stays in-process
    assert!(r.get("ids").is_none());
    let err = app.call("api.show", json!({ "pattern": 3 }), &p).unwrap_err();
    assert_eq!(err.code, harmony::Code::InvalidInput);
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

// (no in-process graph.dependents test: bit-core's dependents opens a `Remote`, whose file remotes are read from the
// process's working directory - the repository's own workspace under `cargo test` - not the workspace given)

#[test]
fn default_base_is_only_for_unversioned_manifest_workspaces() {
    let (dir, _app) = workspace();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    assert_eq!(bitx_capabilities::impact::default_base(&ws), None);
}
