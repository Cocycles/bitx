//! The env capability against a real workspace, through `App::call` as HTTP and MCP will. No network: only core envs.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Kind, Progress};
use serde_json::{json, Value};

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

fn env_of(list: &Value, id: &str) -> Option<String> {
    list.as_array()?.iter().find(|e| e["components"].as_array().is_some_and(|c| c.contains(&json!(id)))).map(|e| e["env"].as_str().unwrap().to_string())
}

#[test]
fn list_set_unset() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();
    let before = env_of(&app.call("env.list", json!(null), &p).unwrap(), "acme.web/utils/a").expect("listed");

    let set = app.call("env.set", json!({ "pattern": "utils/a", "env": "teambit.harmony/empty-env" }), &p).unwrap();
    assert_eq!(set["changed"], json!(["acme.web/utils/a"]), "{set}");
    assert_eq!(env_of(&app.call("env.list", json!(null), &p).unwrap(), "acme.web/utils/a").as_deref(), Some("teambit.harmony/empty-env"));

    let again = app.call("env.set", json!({ "pattern": "utils/a", "env": "teambit.harmony/empty-env" }), &p).unwrap();
    assert_eq!(again["changed"], json!([]));
    assert_eq!(again["unchanged"], json!(["acme.web/utils/a"]));

    let unset = app.call("env.unset", json!({ "pattern": "utils/a" }), &p).unwrap();
    assert_eq!(unset["changed"], json!(["acme.web/utils/a"]), "{unset}");
    assert_eq!(env_of(&app.call("env.list", json!(null), &p).unwrap(), "acme.web/utils/a"), Some(before));
}

#[test]
fn env_methods_are_classified() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| m.name.starts_with("env.")).map(|m| (m.name, m.kind)).collect();
    let expected = [
        ("env.get", Kind::Read),
        ("env.list", Kind::Read),
        ("env.replace", Kind::Write),
        ("env.set", Kind::Write),
        ("env.unset", Kind::Write),
        ("env.update", Kind::Write),
    ];
    assert_eq!(kinds, expected.map(|(n, k)| (n.to_string(), k)));
}
