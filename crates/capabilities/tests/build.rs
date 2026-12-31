//! The build capabilities against a real (empty) workspace, through `App::call` as HTTP and MCP call them. Nothing
//! here needs the network or an installed env: what an empty selection does, input checks and classification.

use bit_core::workspace::init::{init, InitOptions};
use harmony::{Code, Kind, Progress};
use serde_json::json;

fn workspace() -> (tempfile::TempDir, harmony::App) {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    (dir, app)
}

#[test]
fn methods_are_classified() {
    let app = bitx_capabilities::app(std::env::temp_dir()).unwrap();
    // (cocycles.build/app-runtime is the apps area's: tests/apps.rs classifies it)
    let kinds: Vec<_> = app.methods().into_iter().filter(|m| m.capability.starts_with("cocycles.build/") && m.capability != "cocycles.build/app-runtime").map(|m| (m.name, m.kind)).collect();
    let expected: Vec<(String, Kind)> = [
        ("build.run", Kind::Read),
        ("compile.run", Kind::Read),
        ("format.run", Kind::Write),
        ("lint.fix", Kind::Write),
        ("lint.run", Kind::Read),
        ("sign.run", Kind::SensitiveWrite),
        ("test.run", Kind::Read),
        ("typecheck.run", Kind::Read),
        ("validate.run", Kind::Read),
    ]
    .into_iter()
    .map(|(n, k)| (n.to_string(), k))
    .collect();
    assert_eq!(kinds, expected);
}

#[test]
fn compile_with_nothing_to_compile() {
    let (_dir, app) = workspace();
    let r = app.call("compile.run", json!({}), &Progress::silent()).unwrap();
    assert_eq!(r["compiled"], 0);
    assert_eq!(r["errors"], json!([]));
    // bit-core's own report is for the CLI only
    assert!(r.get("core").is_none());
}

#[test]
fn nothing_selected_runs_nothing_and_reports_no_step() {
    let (_dir, app) = workspace();
    let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = steps.clone();
    let p = Progress::with_sink(move |s, _| seen.lock().unwrap().push(s.to_string()));
    for (method, input) in [
        ("typecheck.run", json!({ "unmodified": true })),
        ("lint.run", json!({})),
        ("format.run", json!({ "check": true })),
        ("validate.run", json!({ "unmodified": true })),
        ("test.run", json!({ "unmodified": true })),
    ] {
        let r = app.call(method, input, &p).unwrap_or_else(|e| panic!("{method}: {e}"));
        let selected = r.get("components").or_else(|| r.get("selected")).unwrap();
        assert_eq!(selected, &json!([]), "{method}");
    }
    assert_eq!(*steps.lock().unwrap(), Vec::<String>::new());
}

#[test]
fn build_of_nothing() {
    let (_dir, app) = workspace();
    let r = app.call("build.run", json!({ "unmodified": true }), &Progress::silent()).unwrap();
    assert_eq!(r["components"], json!([]));
    assert_eq!(r["failed"], false);
}

#[test]
fn unknown_components_and_tasks_are_typed_errors() {
    let (_dir, app) = workspace();
    let p = Progress::silent();
    let err = app.call("build.run", json!({ "ids": ["nope"] }), &p).unwrap_err();
    assert_eq!(err.code, Code::NotFound, "{}", err.message);
    let err = app.call("validate.run", json!({ "skip_tasks": ["deploy"] }), &p).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert!(err.message.contains("available tasks: check-types, lint, test"), "{}", err.message);
    // lint.run can't fix: that's lint.fix, a write
    let err = app.call("lint.run", json!({ "fix": true }), &p).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
}

#[test]
fn a_cancelled_call_stops_at_its_first_step() {
    let (_dir, app) = workspace();
    let p = Progress::silent();
    p.cancel();
    assert_eq!(app.call("compile.run", json!({}), &p).unwrap_err().code, Code::Cancelled);
}

#[test]
fn sign_outside_a_workspace_doesnt_need_one() {
    // a bare scope isn't a workspace: the capability builds (and fails on the ids, not on a missing workspace)
    let dir = tempfile::tempdir().unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    assert!(app.get::<bitx_capabilities::build::Sign>().is_ok());
    assert_eq!(app.call("compile.run", json!({}), &Progress::silent()).unwrap_err().code, Code::NotFound);
}

// ---------------------------------------------------------------------------------------------------------------
// the typed methods the CLI's terminal views call (`bitx validate`, `bitx test`, `bitx build`)

#[test]
fn validate_checks_one_at_a_time() {
    let (_dir, app) = workspace();
    let quality = app.get::<bitx_capabilities::build::Quality>().unwrap();
    let p = Progress::silent();
    assert!(quality.validate_select(None, true).unwrap().is_empty());
    // no units: the test check runs nothing, passes and has nothing to note
    let mut notes = Vec::new();
    let r = quality.validate_check("test", &[], &mut |n| notes.push(n), &p).unwrap();
    assert!(!r.failed);
    assert_eq!(r.message, "all tests passed for 0 component(s)");
    assert!(notes.is_empty());
    // a task validate doesn't know is a typed error
    let err = quality.validate_check("deploy", &[], &mut |_| {}, &p).err().unwrap();
    assert_eq!(harmony::Error::from(err).code, Code::InvalidInput);
}

#[test]
fn test_plans_and_compiles_nothing_without_units() {
    let (_dir, app) = workspace();
    let test = app.get::<bitx_capabilities::build::Test>().unwrap();
    let groups = test.plan(&[], true, None).unwrap();
    assert!(groups.is_empty());
    let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = steps.clone();
    let p = Progress::with_sink(move |s, _| seen.lock().unwrap().push(s.to_string()));
    // no Jest group: nothing compiles, no step
    test.compile_for(&groups, &p).unwrap();
    assert!(steps.lock().unwrap().is_empty());
}

#[test]
fn build_selects_and_plans() {
    use bitx_capabilities::build::BuildSelection;
    let (_dir, app) = workspace();
    let pipeline = app.get::<bitx_capabilities::build::Pipeline>().unwrap();
    assert!(matches!(pipeline.select(&[], false).unwrap(), BuildSelection::NothingChanged));
    assert!(matches!(pipeline.select(&[], true).unwrap(), BuildSelection::Ids(ids) if ids.is_empty()));
    assert!(matches!(pipeline.select(&["ui/**".into()], false).unwrap(), BuildSelection::NoMatch(p) if p == "ui/**"));
    // a name matching nothing: bit-core's error as the CLI always printed it, not a typed one
    let err = pipeline.select(&["nope".into()], false).err().unwrap();
    assert_eq!(format!("{err:#}"), "component \"nope\" was not found in the workspace");
    assert!(err.downcast_ref::<harmony::Error>().is_none());
    let plan = pipeline.plan(&[]).unwrap();
    assert!(plan.selected.is_empty() && plan.core.is_empty() && plan.scripted.is_empty() && plan.js.is_empty() && plan.java_roots.is_empty() && plan.unbuilt.is_empty());
    assert!(pipeline.default_out().ends_with("build"));
    // no packages: no script runs
    let mut ran = 0;
    pipeline.run_scripts(&[], pipeline.script_jobs(), false, |_, _| ran += 1);
    assert_eq!(ran, 0);
}
