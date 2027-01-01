//! The capabilities against a real workspace: everything goes through `App::call`, as HTTP and MCP will.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    dir
}

#[test]
fn workspace_info() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let info = app.call("workspace.info", json!(null), &Progress::silent()).unwrap();
    assert_eq!(info["default_scope"], "acme.web");
    assert_eq!(info["lane"], json!(null));
    assert_eq!(std::fs::canonicalize(info["root"].as_str().unwrap()).unwrap(), std::fs::canonicalize(dir.path()).unwrap());
}

#[test]
fn lanes_create_list_show_remove() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();

    let created = app.call("lanes.create", json!({ "name": "feat" }), &p).unwrap();
    assert_eq!(created["id"], "acme.web/feat");

    let list = app.call("lanes.list", json!({}), &p).unwrap();
    assert_eq!(list["current"], "acme.web/feat");
    let names: Vec<_> = list["lanes"].as_array().unwrap().iter().map(|l| l["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["main", "acme.web/feat"]);

    assert_eq!(app.call("lanes.show", json!({}), &p).unwrap()["name"], "acme.web/feat");
    assert_eq!(app.call("lanes.show", json!({ "name": "main" }), &p).unwrap()["name"], "main");
    let missing = app.call("lanes.show", json!({ "name": "nope" }), &p).unwrap_err();
    assert_eq!(missing.code, Code::NotFound);

    // the checked-out lane can't be removed: bit-core's message comes through
    let err = app.call("lanes.remove", json!({ "names": ["feat"] }), &p).unwrap_err();
    assert!(err.message.contains("is checked out"), "{}", err.message);
}

/// bit-core's failures get a code at the exposed API, with bit-core's message as it is (what the CLI prints).
#[test]
fn bit_core_failures_have_codes() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();
    let call = |method: &str, input: serde_json::Value| app.call(method, input, &p).unwrap_err();
    app.call("lanes.create", json!({ "name": "feat" }), &p).unwrap();

    let e = call("lanes.create", json!({ "name": "feat" }));
    assert_eq!((e.code, e.message.as_str()), (Code::Conflict, "lane acme.web/feat already exists"));
    let e = call("lanes.create", json!({ "name": "Bad Name" }));
    assert_eq!(e.code, Code::InvalidInput, "{}", e.message);
    assert!(e.message.starts_with("lane \"Bad Name\" has invalid characters."), "{}", e.message);

    let e = call("lanes.remove", json!({ "names": ["feat"] }));
    assert_eq!(e.code, Code::PreconditionFailed, "{}", e.message);
    assert!(e.message.starts_with("lane acme.web/feat is checked out: switch to another lane first"), "{}", e.message);
    let e = call("lanes.remove", json!({ "names": ["nope"] }));
    assert_eq!((e.code, e.message.as_str()), (Code::NotFound, "lane \"nope\" isn't in the local scope: use its full id (scope/nope)"));
    let e = call("lanes.remove", json!({ "names": ["main"] }));
    assert_eq!((e.code, e.message.as_str()), (Code::InvalidInput, "main can't be removed"));

    let e = call("lanes.rename", json!({ "new_name": "feat" }));
    assert_eq!((e.code, e.message.as_str()), (Code::Conflict, "unable to rename to feat. this name is already used to track: feat/acme.web"));
    let e = call("lanes.rename", json!({ "new_name": "other", "lane": "nope" }));
    assert_eq!((e.code, e.message.as_str()), (Code::NotFound, "unable to find a local lane \"nope\""));

    let e = call("lanes.switch", json!({ "lane": "feat", "skip_fetch": true }));
    assert_eq!(e.code, Code::PreconditionFailed, "{}", e.message);
    assert!(e.message.starts_with("already checked out to \"acme.web/feat\"."), "{}", e.message);
    let e = call("lanes.switch", json!({ "lane": "nope", "skip_fetch": true }));
    assert_eq!(e.code, Code::NotFound, "{}", e.message);
    let e = call("lanes.switch", json!({ "lane": "acme.web/nope", "skip_fetch": true }));
    assert_eq!((e.code, e.message.as_str()), (Code::NotFound, "lane acme.web/nope isn't in the local scope; run without --skip-fetch to fetch it"));

    let e = call("lanes.merge", json!({ "lane": "feat", "skip_fetch": true }));
    assert_eq!(e.code, Code::PreconditionFailed, "{}", e.message);
    assert!(e.message.starts_with("unable to merge lane \"feat\", you're already at this lane."), "{}", e.message);

    let e = call("units.show", json!({ "id": "acme.web/nope" }));
    assert_eq!(e.code, Code::NotFound, "{}", e.message);
    assert!(e.message.starts_with("component \"acme.web/nope\" isn't in the workspace or the local scope"), "{}", e.message);
    let e = call("units.import", json!({ "ids": ["acme.web*"] }));
    assert_eq!(e.code, Code::InvalidInput, "{}", e.message);
    assert!(e.message.starts_with("a pattern needs the scope before the wildcards"), "{}", e.message);
    let e = call("units.checkout", json!({ "to": "head~x", "patterns": ["x"] }));
    assert_eq!((e.code, e.message.as_str()), (Code::InvalidInput, "\"head~x\": expected head~<number>"));
    let e = call("units.checkout", json!({ "to": "1.0.0" }));
    assert_eq!(e.code, Code::InvalidInput, "{}", e.message);
}

#[test]
fn bad_input_is_invalid_input() {
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let err = app.call("lanes.create", json!({ "name": "x", "colour": "red" }), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
}

#[test]
fn outside_a_workspace_is_not_found_with_a_hint() {
    let dir = tempfile::tempdir().unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let err = app.call("lanes.list", json!({}), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::NotFound);
    assert!(err.hint.unwrap().contains("bitx init"));
}

#[test]
fn methods_are_classified() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    // (this file's capabilities: each one's tests classify its own methods; workspace.status is units',
    // lanes.remove-remote remote-scopes')
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| (m.name.starts_with("lanes.") && m.capability == "cocycles.units/lanes") || m.name == "workspace.info").map(|m| (m.name, m.kind)).collect();
    assert_eq!(
        kinds,
        [
            ("lanes.create".to_string(), Kind::Write),
            ("lanes.list".to_string(), Kind::Read),
            ("lanes.merge".to_string(), Kind::Write),
            ("lanes.remove".to_string(), Kind::SensitiveWrite),
            ("lanes.rename".to_string(), Kind::Write),
            ("lanes.show".to_string(), Kind::Read),
            ("lanes.switch".to_string(), Kind::Write),
            ("workspace.info".to_string(), Kind::Read),
        ]
    );
}

#[test]
fn writes_wait_for_the_workspace_lock_reads_dont() {
    use std::time::{Duration, Instant};
    let dir = workspace();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();
    let info = app.call("workspace.info", json!(null), &p).unwrap();
    let lock = std::path::Path::new(info["scope_path"].as_str().unwrap()).join("bitx-write.lock");

    // another writer (as another process would) holds the lock for 400 ms
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    file.lock().unwrap();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(file);
    });

    let started = Instant::now();
    app.call("lanes.list", json!({}), &p).unwrap();
    assert!(started.elapsed() < Duration::from_millis(300), "a read doesn't wait: {:?}", started.elapsed());

    app.call("lanes.create", json!({ "name": "after" }), &p).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(350), "a write waits: {:?}", started.elapsed());
    holder.join().unwrap();
}
