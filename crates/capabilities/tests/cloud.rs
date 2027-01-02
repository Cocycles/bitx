//! The cloud capabilities and `scope/remote` through `App::call`, as HTTP and MCP will call them. Never on the
//! network: bit.cloud is off (`BITX_BIT_CLOUD=off`), the global config is a temp directory (no token, no OS store).

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;
use std::path::Path;

/// bit.cloud off, the user's globals (config, global remotes, token) in a temp directory, no token in the
/// environment. Once per test binary, before any capability runs.
fn offline() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let globals = tempfile::tempdir().unwrap().keep();
        std::env::set_var("BIT_GLOBALS_DIR", globals);
        std::env::set_var("BITX_BIT_CLOUD", "off");
        for k in ["BIT_CLOUD_TOKEN", "BIT_CONFIG_USER_TOKEN", "BITX_KEYCHAIN"] {
            std::env::remove_var(k);
        }
    });
}

fn workspace() -> tempfile::TempDir {
    offline();
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    dir
}

fn app(dir: &Path) -> harmony::App {
    bitx_capabilities::app(dir.to_path_buf()).unwrap()
}

/// A bare scope directory named `name`, to add as a file remote.
fn scope_dir(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("scope.json"), json!({ "name": name }).to_string()).unwrap();
    dir
}

#[test]
fn remote_add_list_remove() {
    let ws = workspace();
    let app = app(ws.path());
    let p = Progress::silent();
    let scope = scope_dir("acme.remote");

    let added = app.call("remote.add", json!({ "url": scope.path().to_str().unwrap() }), &p).unwrap();
    assert_eq!(added["name"], "acme.remote");
    assert!(added["url"].as_str().unwrap().starts_with("file://"), "{added}");

    let list = app.call("remote.list", json!({}), &p).unwrap();
    let names: Vec<_> = list["remotes"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["acme.remote"]);

    app.call("remote.remove", json!({ "name": "acme.remote" }), &p).unwrap();
    assert_eq!(app.call("remote.list", json!({}), &p).unwrap()["remotes"], json!([]));

    // removing one that isn't there: not_found, bit-core's message as the CLI prints it
    let err = app.call("remote.remove", json!({ "name": "acme.remote" }), &p).unwrap_err();
    assert_eq!(err.code, Code::NotFound);
    assert_eq!(err.message, "remote \"acme.remote\" not found");
}

#[test]
fn remote_urls_never_show_credentials() {
    let ws = workspace();
    let app = app(ws.path());
    let info = app.call("workspace.info", json!(null), &Progress::silent()).unwrap();
    let scope_json = Path::new(info["scope_path"].as_str().unwrap()).join("scope.json");
    bit_core::file_remote::edit_scope_remotes(&scope_json, |m| {
        m.insert("acme.private".into(), json!("https://ci:s3cret@scopes.acme.dev/acme.private"));
    })
    .unwrap();

    let list = app.call("remote.list", json!({}), &Progress::silent()).unwrap();
    let url = list["remotes"][0]["url"].as_str().unwrap();
    assert_eq!(url, "https://***@scopes.acme.dev/acme.private");

    // the typed method (the CLI's) prints what's stored
    let remote = app.get::<bitx_capabilities::scope::Remote>().unwrap();
    let typed = remote.list(Default::default(), &Progress::silent()).unwrap();
    assert!(typed.remotes[0].url.contains("s3cret"));
}

#[test]
fn remote_outside_a_workspace_is_bit_cores_error() {
    offline();
    let dir = tempfile::tempdir().unwrap();
    let err = app(dir.path()).call("remote.list", json!({}), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::Internal);
    assert!(!err.message.is_empty());
}

#[test]
fn config_set_get_list_masks_secrets() {
    let ws = workspace();
    let app = app(ws.path());
    let p = Progress::silent();

    app.call("config.set", json!({ "key": "acme.color", "value": "teal", "local": true }), &p).unwrap();
    app.call("config.set", json!({ "key": "acme.api_token", "value": "tok-1234567890abcdef", "local": true }), &p).unwrap();

    assert_eq!(app.call("config.get", json!({ "key": "acme.color" }), &p).unwrap()["value"], "teal");
    let secret = app.call("config.get", json!({ "key": "acme.api_token" }), &p).unwrap();
    assert!(!secret["value"].as_str().unwrap().contains("1234567890abcdef"), "{secret}");
    assert_eq!(app.call("config.get", json!({ "key": "acme.missing" }), &p).unwrap()["value"], json!(null));

    let list = app.call("config.list", json!({ "origin": "scope" }), &p).unwrap();
    let entries = list["entries"].as_array().unwrap();
    let get = |k: &str| entries.iter().find(|e| e["key"] == k).map(|e| e["value"].as_str().unwrap().to_string());
    assert_eq!(get("acme.color").as_deref(), Some("teal"));
    assert!(!get("acme.api_token").unwrap().contains("1234567890abcdef"));

    // the CLI's typed get returns the value itself (`bitx config get` prints it)
    let remote = app.get::<bitx_capabilities::scope::Remote>().unwrap();
    let typed = remote.config_get(bitx_capabilities::scope::ConfigGetInput { key: "acme.api_token".into() }, &p).unwrap();
    assert_eq!(typed.as_deref(), Some("tok-1234567890abcdef"));

    app.call("config.del", json!({ "key": "acme.color", "origin": "scope" }), &p).unwrap();
    assert_eq!(app.call("config.get", json!({ "key": "acme.color" }), &p).unwrap()["value"], json!(null));

    let bad = app.call("config.list", json!({ "origin": "nowhere" }), &p).unwrap_err();
    assert!(bad.message.contains("unknown config origin"), "{}", bad.message);
}

#[test]
fn whoami_without_a_token() {
    offline();
    let dir = tempfile::tempdir().unwrap();
    let who = app(dir.path()).call("account.whoami", json!(null), &Progress::silent()).unwrap();
    assert_eq!(who, json!({ "username": null, "logged_in": false }));
}

/// Ripple and change requests (their own crate, bitx-cap-ripple; its tests cover their behavior) are in the app with
/// the dependencies they always had: the host and the account.
#[test]
fn ripple_and_change_requests_keep_their_dependencies() {
    offline();
    let described = bitx_capabilities::app(std::env::temp_dir()).unwrap().describe();
    let deps = |id: &str| {
        let cap = described["capabilities"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap_or_else(|| panic!("{id} missing"));
        cap["deps"].clone()
    };
    assert_eq!(deps("cocycles.cloud/ripple"), json!([{ "id": "cocycles.scope/host", "required": true }, { "id": "cocycles.cloud/account", "required": true }]));
    assert_eq!(deps("cocycles.cloud/change-requests"), json!([{ "id": "cocycles.cloud/account", "required": true }]));
}

#[test]
fn cloud_writes_with_bit_cloud_off_are_unavailable() {
    let ws = workspace();
    let app = app(ws.path());
    let p = Progress::silent();
    let calls = [
        ("ripple.retry", json!({ "job": "job-1" })),
        ("ripple.stop", json!({ "job": "job-1" })),
        ("ripple.simulate", json!({ "lane": "acme.web/fix-cart" })),
        ("cr.create", json!({ "lane": "acme.web/fix-cart", "title": "Cart fix" })),
        ("cr.edit", json!({ "lane": "acme.web/fix-cart", "number": 7, "title": "t", "description": "d" })),
        ("cr.close", json!({ "lane": "acme.web/fix-cart", "number": 7 })),
        ("cr.reopen", json!({ "lane": "acme.web/fix-cart", "number": 7 })),
    ];
    for (method, input) in calls {
        let err = app.call(method, input, &p).unwrap_err();
        assert_eq!(err.code, Code::Unavailable, "{method}: {}", err.message);
        assert!(err.message.contains("bit.cloud is off"), "{method}: {}", err.message);
    }
    // bit-core's message, as `bitx scope create|update` prints it
    let err = app.call("scope.create", json!({ "scope": "acme.new" }), &p).unwrap_err();
    assert_eq!((err.code, err.message.as_str()), (Code::Unavailable, "bit.cloud is off (BITX_BIT_CLOUD=off): not creating scope acme.new"));
    let err = app.call("scope.update", json!({ "scope": "acme.new", "public": true }), &p).unwrap_err();
    assert_eq!((err.code, err.message.as_str()), (Code::Unavailable, "bit.cloud is off (BITX_BIT_CLOUD=off): not updating scope acme.new"));
}

#[test]
fn remote_lanes_are_named_by_full_id() {
    let ws = workspace();
    let app = app(ws.path());
    // checked before anything is sent, with the message `bitx lane remove --remote` prints
    let err = app.call("lanes.remove-remote", json!({ "lanes": ["fix-cart"] }), &Progress::silent()).unwrap_err();
    assert_eq!((err.code, err.message.as_str()), (Code::Internal, "\"fix-cart\": a remote lane is named by its full id, scope/name"));
}

#[test]
fn search_locally() {
    let ws = workspace();
    let app = app(ws.path());
    let p = Progress::silent();
    let found = app.call("units.search", json!({ "queries": ["button", "button"], "local_only": true }), &p).unwrap();
    assert_eq!(found["has_workspace"], true);
    assert_eq!(found["remote_available"], false);
    assert_eq!(found["local"], json!([]));
    // a query given twice is searched once
    assert_eq!(found["per_query"].as_array().unwrap().len(), 1);
    assert_eq!(found["owners_used"], json!(["acme"]));

    let err = app.call("units.search", json!({ "queries": ["x"], "local_only": true, "remote_only": true }), &p).unwrap_err();
    assert_eq!(err.message, "--local-only and --remote-only cannot be used together");
    let err = app.call("units.search", json!({ "queries": [] }), &p).unwrap_err();
    assert_eq!(err.message, "search requires at least one query");

    // bit.cloud off: the remote side says it's unavailable instead of failing
    let found = app.call("units.search", json!({ "queries": ["button"] }), &p).unwrap();
    assert_eq!(found["remote_available"], false);
}

#[test]
fn scope_set_default() {
    let ws = workspace();
    let app = app(ws.path());
    let p = Progress::silent();
    let set = app.call("scope.set", json!({ "scope": "acme.mobile" }), &p).unwrap();
    assert_eq!(set["previous_default_scope"], "acme.web");
    assert_eq!(app.call("workspace.info", json!(null), &p).unwrap()["default_scope"], "acme.mobile");
}

#[test]
fn remote_log_outside_a_workspace() {
    offline();
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let p = Progress::silent();
    // no workspace to find a bare name in: the scope is needed, said as `log --remote` says it
    let err = app.call("units.remote-log", json!({ "id": "button" }), &p).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.message, "button: log --remote needs the component's scope (scope/name)");
    // the typed method (the CLI's): the same text
    let scopes = app.get::<bitx_capabilities::cloud::RemoteScopes>().unwrap();
    let typed = scopes.log(bitx_capabilities::cloud::RemoteLogInput { id: "button".into(), limit: None }, &p).err().unwrap();
    assert_eq!(format!("{typed:#}"), "button: log --remote needs the component's scope (scope/name)");
    // bit.cloud off: the scope can't be asked - bit-core's error, in its words
    let err = app.call("units.remote-log", json!({ "id": "acme.web/button" }), &p).unwrap_err();
    assert!(err.message.contains("acme.web"), "{}", err.message);
    assert_eq!(app.call("units.remote-log", json!({ "id": "acme.web/button", "x": 1 }), &p).unwrap_err().code, Code::InvalidInput);
}

#[test]
fn cloud_methods_are_classified() {
    offline();
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let ours = ["account.", "config.", "cr.", "lanes.remove-remote", "remote.", "ripple.", "scope.", "units.remote-log", "units.search"];
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| ours.iter().any(|p| m.name.starts_with(p))).map(|m| (m.name, m.kind)).collect();
    let expected = [
        ("account.whoami", Kind::Read),
        ("config.del", Kind::SensitiveWrite),
        ("config.get", Kind::Read),
        ("config.list", Kind::Read),
        ("config.set", Kind::SensitiveWrite),
        ("cr.close", Kind::SensitiveWrite),
        ("cr.create", Kind::SensitiveWrite),
        ("cr.edit", Kind::SensitiveWrite),
        ("cr.reopen", Kind::SensitiveWrite),
        ("cr.status", Kind::Read),
        ("lanes.remove-remote", Kind::SensitiveWrite),
        ("remote.add", Kind::Write),
        ("remote.list", Kind::Read),
        ("remote.remove", Kind::Write),
        ("ripple.errors", Kind::Read),
        ("ripple.list", Kind::Read),
        ("ripple.retry", Kind::SensitiveWrite),
        ("ripple.simulate", Kind::SensitiveWrite),
        ("ripple.status", Kind::Read),
        ("ripple.stop", Kind::SensitiveWrite),
        ("scope.create", Kind::SensitiveWrite),
        ("scope.fork", Kind::Write),
        ("scope.rename", Kind::Write),
        ("scope.rename-owner", Kind::Write),
        ("scope.set", Kind::Write),
        ("scope.update", Kind::SensitiveWrite),
        ("units.remote-log", Kind::Read),
        ("units.search", Kind::Read),
    ];
    assert_eq!(kinds, expected.map(|(n, k)| (n.to_string(), k)));
}
