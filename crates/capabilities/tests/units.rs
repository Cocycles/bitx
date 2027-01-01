//! The units capability against a real workspace: everything goes through `App::call`, as HTTP and MCP will.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;

/// A workspace with one new component, `acme.web/comp1` (its env's packages aren't installed: snaps pass `ignore_issues`).
fn workspace_with_component() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let comp = dir.path().join("comp1");
    std::fs::create_dir_all(&comp).unwrap();
    std::fs::write(comp.join("index.js"), "module.exports = () => 1;\n").unwrap();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    let opts = bit_core::add::AddOptions { paths: vec!["comp1".into()], cwd: dir.path().to_path_buf(), id: None, main: None, namespace: None, scope: None, env: None, root: false };
    bit_core::add::add(&ws, &opts).unwrap();
    dir
}

fn app(dir: &tempfile::TempDir) -> harmony::App {
    bitx_capabilities::app(dir.path().to_path_buf()).unwrap()
}

#[test]
fn status_shows_a_new_component() {
    let dir = workspace_with_component();
    let status = app(&dir).call("workspace.status", json!({}), &Progress::silent()).unwrap();
    let comps = status["components"].as_array().unwrap();
    assert_eq!(comps.len(), 1, "{status}");
    assert_eq!(comps[0]["id"], "acme.web/comp1");
    assert_eq!(comps[0]["new"], true);
    assert_eq!(status["lane"], json!(null));
    // bit-core's report stays in-process
    assert!(status.get("report").is_none());
}

#[test]
fn snap_then_reset() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();

    let snapped = app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    let versions = snapped["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1, "{snapped}");
    assert_eq!(versions[0]["id"], "acme.web/comp1");
    assert_eq!(versions[0]["previous"], "");
    let staged = app.call("workspace.status", json!({}), &p).unwrap();
    assert_eq!(staged["staged"][0]["id"], "acme.web/comp1", "{staged}");

    // nothing changed since: nothing to snap
    let again = app.call("units.snap", json!({ "message": "again", "ignore_issues": "*" }), &p).unwrap();
    assert_eq!(again["versions"], json!([]));

    let reset = app.call("units.reset", json!({ "ids": ["comp1"] }), &p).unwrap();
    assert_eq!(reset["reset"][0]["id"], "acme.web/comp1", "{reset}");
    assert_eq!(reset["reset"][0]["to"], json!(null));
    let after = app.call("workspace.status", json!({}), &p).unwrap();
    assert_eq!(after["components"][0]["new"], true);
}

#[test]
fn snap_on_a_lane_then_switch_back_to_main() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    app.call("lanes.create", json!({ "name": "feat" }), &p).unwrap();
    let snapped = app.call("units.snap", json!({ "message": "on the lane", "ignore_issues": "*" }), &p).unwrap();
    assert_eq!(snapped["lane"], "acme.web/feat", "{snapped}");

    let renamed = app.call("lanes.rename", json!({ "new_name": "feat2" }), &p).unwrap();
    assert_eq!(renamed["new"], "feat2");

    let switched = app.call("lanes.switch", json!({ "lane": "main", "skip_fetch": true }), &p).unwrap();
    assert_eq!(switched["lane"], json!(null), "{switched}");
    assert!(switched.get("report").is_none());
}

#[test]
fn remove_stops_tracking() {
    let dir = workspace_with_component();
    let removed = app(&dir).call("units.remove", json!({ "patterns": ["comp1"], "keep_files": true }), &Progress::silent()).unwrap();
    assert_eq!(removed["removed"], json!(["acme.web/comp1"]));
    assert!(dir.path().join("comp1/index.js").is_file(), "keep_files");
}

#[test]
fn bit_cores_errors_come_through_their_text_unchanged() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    // a new component isn't deleted: bit-core says so, in its own words
    let err = app.call("units.delete", json!({ "patterns": ["comp1"] }), &p).unwrap_err();
    assert!(err.message.contains("new components aren't deleted"), "{}", err.message);
    assert_eq!(app.call("units.delete", json!({ "patterns": [] }), &p).unwrap_err().code, Code::InvalidInput);
    // in-process-only fields aren't input
    assert_eq!(app.call("units.remove", json!({ "patterns": ["comp1"], "plan": {} }), &p).unwrap_err().code, Code::InvalidInput);
    // bit-core's coded errors keep their code
    assert_eq!(app.call("units.checkout", json!({ "to": "head~x" }), &p).unwrap_err().code, Code::InvalidInput);
}

#[test]
fn units_methods_are_classified() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    let kinds: std::collections::BTreeMap<_, _> = app.methods().into_iter().map(|m| (m.name, m.kind)).collect();
    let expect = [
        ("workspace.status", Kind::Read),
        ("workspace.status-quick", Kind::Read),
        ("units.blame", Kind::Read),
        ("units.snap", Kind::Write),
        ("units.tag", Kind::SensitiveWrite),
        ("units.export", Kind::SensitiveWrite),
        ("units.import", Kind::Write),
        ("units.checkout", Kind::Write),
        ("units.reset", Kind::SensitiveWrite),
        ("units.remove", Kind::SensitiveWrite),
        ("units.delete", Kind::SensitiveWrite),
        ("units.eject", Kind::Write),
        ("units.fork", Kind::Write),
        ("units.rename", Kind::Write),
        ("units.merge", Kind::Write),
        ("units.show", Kind::Read),
        ("units.log", Kind::Read),
        ("units.diff", Kind::Read),
        ("lanes.switch", Kind::Write),
        ("lanes.merge", Kind::Write),
        ("lanes.rename", Kind::Write),
        ("lanes.remove", Kind::SensitiveWrite),
    ];
    for (name, kind) in expect {
        assert_eq!(kinds.get(name), Some(&kind), "{name}");
    }
    // a CLI-only action isn't exposed
    assert!(!kinds.contains_key("lanes.alias"));
}

#[test]
fn show_log_and_diff_read_a_unit() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();

    // legacy's `show --json`: its fragments, the id first; bit-core's report stays in-process
    let shown = app.call("units.show", json!({ "id": "comp1" }), &p).unwrap();
    assert_eq!(shown[0]["title"], "id", "{shown}");
    assert_eq!(shown[0]["json"], "acme.web/comp1");

    // a new unit has no history
    assert_eq!(app.call("units.log", json!({ "id": "comp1" }), &p).unwrap(), json!([]));
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    let log = app.call("units.log", json!({ "id": "comp1" }), &p).unwrap();
    assert_eq!(log.as_array().unwrap().len(), 1, "{log}");
    assert_eq!(log[0]["message"], "first");
    assert_eq!(log[0]["onLane"], false);

    // nothing changed since the snap: no diff; then one line changed
    let none = app.call("units.diff", json!({}), &p).unwrap();
    assert!(none["components"].as_array().unwrap().iter().all(|c| c["has_diff"] == false), "{none}");
    std::fs::write(dir.path().join("comp1/index.js"), "module.exports = () => 2;\n").unwrap();
    let diff = app.call("units.diff", json!({ "patterns": ["comp1"] }), &p).unwrap();
    let c = &diff["components"][0];
    assert_eq!(c["id"], "acme.web/comp1", "{diff}");
    assert_eq!(c["has_diff"], true);
    assert_eq!(c["files"][0]["path"], "index.js");
    assert_eq!(c["files"][0]["status"], "modified");
    let patch: Vec<&str> = c["files"][0]["patch"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
    assert!(patch.contains(&"+module.exports = () => 2;") && patch.contains(&"-module.exports = () => 1;"), "{patch:?}");
    assert!(diff.get("core").is_none());

    assert_eq!(app.call("units.log", json!({}), &p).unwrap_err().code, Code::InvalidInput);
}

#[test]
fn quick_status_is_files_only() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    // legacy's `{ modified, newComponents }`
    assert_eq!(app.call("workspace.status-quick", json!({}), &p).unwrap(), json!({ "modified": [], "newComponents": ["acme.web/comp1"] }));
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    assert_eq!(app.call("workspace.status-quick", json!({}), &p).unwrap(), json!({ "modified": [], "newComponents": [] }));
    std::fs::write(dir.path().join("comp1/index.js"), "module.exports = () => 2;\n").unwrap();
    assert_eq!(app.call("workspace.status-quick", json!({}), &p).unwrap(), json!({ "modified": ["acme.web/comp1"], "newComponents": [] }));
    assert_eq!(app.call("workspace.status-quick", json!({ "x": 1 }), &p).unwrap_err().code, Code::InvalidInput);
}

#[test]
fn blame_gives_each_line_its_version() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    // a new unit's file: no version has it
    assert_eq!(app.call("units.blame", json!({ "file": "comp1/index.js" }), &p).unwrap(), json!([]));
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    std::fs::write(dir.path().join("comp1/index.js"), "module.exports = () => 1;\nmodule.exports.two = 2;\n").unwrap();
    app.call("units.snap", json!({ "message": "second", "ignore_issues": "*" }), &p).unwrap();

    // relative to the workspace's root; absolute paths too
    let blame = app.call("units.blame", json!({ "file": "comp1/index.js" }), &p).unwrap();
    let lines = blame.as_array().unwrap();
    assert_eq!(lines.len(), 3, "{blame}");
    assert_eq!((lines[0]["lineNumber"].clone(), lines[0]["lineContent"].clone(), lines[0]["message"].clone()), (json!(1), json!("module.exports = () => 1;"), json!("first")));
    assert_eq!((lines[1]["lineContent"].clone(), lines[1]["message"].clone()), (json!("module.exports.two = 2;"), json!("second")));
    assert!(lines.iter().all(|l| l["hash"].is_string() && l["date"].is_string()), "{blame}");
    let abs = app.call("units.blame", json!({ "file": dir.path().join("comp1/index.js").to_string_lossy() }), &p).unwrap();
    assert_eq!(abs, blame);
    // a file of no unit
    assert_eq!(app.call("units.blame", json!({ "file": "workspace.jsonc" }), &p).unwrap(), json!([]));
    assert_eq!(app.call("units.blame", json!({}), &p).unwrap_err().code, Code::InvalidInput);
}

#[test]
fn snap_leaving_out_is_in_process_and_alone() {
    use bitx_capabilities::units::{LeaveOut, SnapInput, Units};
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    // not an input field
    assert_eq!(app.call("units.snap", json!({ "message": "m", "leave_out": [] }), &p).unwrap_err().code, Code::InvalidInput);

    let units = app.get::<Units>().unwrap();
    let leave_out = || Some(LeaveOut { ids: [bit_core::models::ComponentId::new("acme.web", "comp1")].into(), keep_dependency_updates: false });
    // with other options: refused
    let err = units.snap(SnapInput { message: "m".into(), ignore_issues: Some("*".into()), leave_out: leave_out(), ..Default::default() }, &p).err().unwrap();
    assert_eq!(err.downcast_ref::<harmony::Error>().map(|e| e.code), Some(Code::InvalidInput), "{err:#}");

    // after a snap nothing changed: nothing snapped, nothing to leave out
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    let none = units.snap(SnapInput { message: "again".into(), leave_out: leave_out(), ..Default::default() }, &p).unwrap();
    assert!(none.versions.is_empty() && none.left_out.is_empty() && none.left_out_ids.is_empty());
}

#[test]
fn export_and_checkout_take_ci_options() {
    let dir = workspace_with_component();
    let app = app(&dir);
    let p = Progress::silent();
    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    // a CI export's busy-wait is input; its git context is in-process only (`check`: nothing sent or written)
    let checked = app.call("units.export", json!({ "check": true, "busy_wait_secs": 5 }), &p).unwrap();
    assert_eq!(checked["checked"], 1, "{checked}");
    assert_eq!(app.call("units.export", json!({ "check": true, "git": {} }), &p).unwrap_err().code, Code::InvalidInput);

    // ci merge's checkout to head keeps the local config as it is
    let out = app.call("units.checkout", json!({ "to": "head", "all": true, "keep_local_config": true }), &p).unwrap();
    assert_eq!(out["up_to_date"], 1, "{out}");
}
