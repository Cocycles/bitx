//! The cloud capabilities' writes (change requests, Ripple retry / stop) through `App::call`, against a fake bit.cloud
//! GraphQL API on loopback: bit.cloud is off (`BITX_BIT_CLOUD=off` allows only a loopback API), the global config is
//! a temp directory, the token a fake one. Its own test binary: the environment it sets is process-wide.
//!
//! The app is this crate's capabilities alone, with a stand-in for the account capability they depend on.

use bit_core::workspace::init::{init, InitOptions};
use bitx_cap_ripple::{ChangeRequestsCap, CrRef, NoSimulationStarted, Ripple, SimulateInput};
use harmony::{Capability, Code, Progress};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// The account capability both depend on (in the app, `bitx-capabilities`' `cocycles.cloud/account`).
struct Account;

impl Capability for Account {
    const ID: &'static str = "cocycles.cloud/account";
    type Deps = ();
    type Config = serde_json::Value;
    fn new(_: (), _: serde_json::Value) -> harmony::Result<Self> {
        Ok(Account)
    }
}

/// The operations the fake API got, in order: (operation, variables).
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// The fake API's answer to an operation (its GraphQL `data`).
fn answer(op: &str, vars: &Value) -> Value {
    let cr = |status: &str, name: &str, description: &str| {
        json!({ "changeRequestId": 7, "slug": "fix-cart", "name": name, "description": description, "status": status, "source": { "laneId": "acme.web/fix-cart" } })
    };
    match op {
        "createChangeRequest" => {
            let c = &vars["changeReq"];
            json!({ op: cr("OPEN", c["name"].as_str().unwrap_or(""), c["description"].as_str().unwrap_or("")) })
        }
        "editChangeRequest" => {
            let e = &vars["editCr"];
            json!({ op: cr("OPEN", e["name"].as_str().unwrap_or(""), e["description"].as_str().unwrap_or("")) })
        }
        "closeChangeRequest" => json!({ op: cr("CLOSED", "Cart fix", "") }),
        "openChangeRequest" => json!({ op: cr("OPEN", "Cart fix", "") }),
        "listChangeRequests" => json!({ op: [cr("OPEN", "Cart fix", "")] }),
        "retryJob" => json!({ op: { "id": "job-2", "slug": "job-2", "status": { "phase": "RUNNING" } } }),
        "stopJob" => Value::Null,
        // a lane named `none`: Ripple starts nothing
        "simulateLane" if vars["laneId"].as_str().is_some_and(|l| l.ends_with("/none")) => json!({ op: null }),
        "simulateLane" => json!({ op: { "id": "sim-1", "slug": "sim-1", "status": { "phase": "RUNNING" } } }),
        _ => Value::Null,
    }
}

/// The operation a GraphQL document runs: the first field of its selection (`mutation x(...) { field(...) ... }`).
fn operation(query: &str) -> String {
    let body = &query[query.find('{').map_or(0, |i| i + 1)..];
    body.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect()
}

/// Starts the fake API once for this binary, and sets the environment the capabilities read.
/// The returned guard makes the tests take turns: the API's log is shared, so a call from a test
/// running in parallel could otherwise be the "last" call another test asserts on.
fn fake_cloud() -> (Seen, std::sync::MutexGuard<'static, ()>) {
    static TURN: Mutex<()> = Mutex::new(());
    static SEEN: std::sync::OnceLock<Seen> = std::sync::OnceLock::new();
    let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let seen = SEEN.get_or_init(|| {
        let seen: Seen = Default::default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let op = operation(req["query"].as_str().unwrap_or(""));
                log.lock().unwrap().push((op.clone(), req["variables"].clone()));
                let out = json!({ "data": answer(&op, &req["variables"]) }).to_string();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
            }
        });
        let globals = tempfile::tempdir().unwrap().keep();
        std::env::set_var("BIT_GLOBALS_DIR", globals);
        std::env::set_var("BITX_BIT_CLOUD", "off");
        std::env::set_var("BIT_CONFIG_SYMPHONY_URL", format!("http://127.0.0.1:{port}"));
        std::env::set_var("BIT_CLOUD_TOKEN", "fake-token");
        std::env::remove_var("BITX_CR_GIT_SOURCE");
        seen
    })
    .clone();
    (seen, turn)
}

fn app() -> (tempfile::TempDir, harmony::App) {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let app = harmony::App::builder()
        .provide(bitx_cap_kernel::Host { cwd: dir.path().to_path_buf() })
        .with::<Account>()
        .with::<Ripple<Account>>()
        .with::<ChangeRequestsCap<Account>>()
        .error_codes(bitx_cap_kernel::code_of)
        .build()
        .unwrap();
    (dir, app)
}

/// The variables of the last call of `op` the fake API got.
fn last(seen: &Seen, op: &str) -> Value {
    seen.lock().unwrap().iter().rev().find(|(o, _)| o == op).map(|(_, v)| v.clone()).unwrap_or_else(|| panic!("no {op} sent"))
}

#[test]
fn change_requests_create_edit_close_reopen() {
    let (seen, _turn) = fake_cloud();
    let (_dir, app) = app();
    let p = Progress::silent();

    let created = app.call("cr.create", json!({ "lane": "acme.web/fix-cart", "title": "Cart fix", "description": "why", "git": { "provider": "github", "branch": "fix/cart", "pr_number": 7 } }), &p).unwrap();
    assert_eq!(created["change_request"]["number"], 7);
    assert_eq!(created["change_request"]["name"], "Cart fix");
    assert_eq!(created["url"], "https://bit.cloud/acme/web/~change-requests/fix-cart");
    // (no git source sent without BITX_CR_GIT_SOURCE=1, as bit-core sends it)
    assert_eq!(last(&seen, "createChangeRequest")["changeReq"], json!({ "sourceId": "acme.web/fix-cart", "name": "Cart fix", "description": "why" }));

    let edited = app.call("cr.edit", json!({ "lane": "acme.web/fix-cart", "number": 7, "title": "Cart fix v2", "description": "more" }), &p).unwrap();
    assert_eq!(edited["change_request"]["name"], "Cart fix v2");
    // the change request's scope is its lane's
    assert_eq!(last(&seen, "editChangeRequest"), json!({ "scopeId": "acme.web", "changeRequestId": 7, "editCr": { "name": "Cart fix v2", "description": "more" } }));

    let closed = app.call("cr.close", json!({ "lane": "acme.web/fix-cart", "number": 7 }), &p).unwrap();
    assert_eq!(closed["change_request"]["status"], "CLOSED");
    assert_eq!(last(&seen, "closeChangeRequest"), json!({ "scopeId": "acme.web", "changeRequestId": 7 }));

    let reopened = app.call("cr.reopen", json!({ "lane": "acme.web/fix-cart", "number": 7 }), &p).unwrap();
    assert_eq!(reopened["change_request"]["status"], "OPEN");

    let status = app.call("cr.status", json!({ "lane": "acme.web/fix-cart" }), &p).unwrap();
    assert_eq!(status["change_request"]["number"], 7);
}

#[test]
fn change_request_inputs_are_checked() {
    let (_, _turn) = fake_cloud();
    let (_dir, app) = app();
    let err = app.call("cr.close", json!({ "lane": "acme.web/fix-cart" }), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput, "{}", err.message);
    let err = app.call("cr.create", json!({ "lane": "acme.web/x", "title": "t", "unknown": 1 }), &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput, "{}", err.message);
}

#[test]
fn the_typed_methods_share_one_client() {
    let (_, _turn) = fake_cloud();
    let (_dir, app) = app();
    let crs = app.get::<ChangeRequestsCap<Account>>().unwrap();
    assert!(crs.logged_in().unwrap());
    assert_eq!(crs.cloud_domain().unwrap(), "bit.cloud");
    let cr = crs.close(CrRef { lane: "acme.web/fix-cart".into(), number: 7 }, &Progress::silent()).unwrap();
    assert_eq!(cr.change_request.status, "CLOSED");
}

#[test]
fn ripple_retry_and_stop() {
    let (seen, _turn) = fake_cloud();
    let (_dir, app) = app();
    let p = Progress::silent();

    let retried = app.call("ripple.retry", json!({ "job": "job-1" }), &p).unwrap();
    assert_eq!(retried["job_id"], "job-1");
    assert_eq!(retried["job"]["id"], "job-2");
    assert!(retried["url"].as_str().unwrap().contains("job-2"), "{retried}");
    assert_eq!(retried["error"], Value::Null);
    assert_eq!(last(&seen, "retryJob"), json!({ "jobId": "job-1" }));

    // bit.cloud refusing: no job, not an error (the CLI prints its own message)
    let stopped = app.call("ripple.stop", json!({ "job": "job-1" }), &p).unwrap();
    assert_eq!(stopped["job_id"], "job-1");
    assert_eq!(stopped["job"], Value::Null);
    assert_eq!(last(&seen, "stopJob"), json!({ "jobId": "job-1" }));
}

#[test]
fn ripple_simulate_needs_a_lane() {
    let (_, _turn) = fake_cloud();
    let (_dir, app) = app();
    let err = app.call("ripple.simulate", json!({}), &Progress::silent()).unwrap_err();
    assert_eq!(err.message, "a simulation requires a lane. switch to a lane or pass --lane <scope/lane-name>");
}

#[test]
fn ripple_simulate_starts_a_job_in_the_lanes_scope() {
    let (seen, _turn) = fake_cloud();
    let (_dir, app) = app();
    let started = app.call("ripple.simulate", json!({ "lane": "acme.web/fix-cart" }), &Progress::silent()).unwrap();
    assert_eq!(started["job"]["id"], "sim-1", "{started}");
    assert_eq!(started["defaulted_to_lane_scope"], true);
    assert_eq!(last(&seen, "simulateLane")["laneId"], "acme.web/fix-cart");
    assert_eq!(last(&seen, "simulateLane")["options"]["network"]["scopeIds"], json!(["acme.web"]));
    // the caller's deadline and its just-exported lane are in-process only
    for field in ["deadline", "exported"] {
        let err = app.call("ripple.simulate", json!({ "lane": "acme.web/fix-cart", field: true }), &Progress::silent()).unwrap_err();
        assert_eq!(err.code, Code::InvalidInput, "{field}: {}", err.message);
    }
}

#[test]
fn ripple_simulate_typed_deadline_exported_and_no_job() {
    let (_, _turn) = fake_cloud();
    let (dir, app) = app();
    let ripple = app.get::<Ripple<Account>>().unwrap();
    let p = Progress::silent();
    let deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));

    // within the caller's deadline
    let s = ripple.simulate(SimulateInput { lane: Some("acme.web/fix-cart".into()), deadline, ..Default::default() }, &p).unwrap();
    assert_eq!(s.job.id(), "sim-1");

    // Ripple answering without a job: its message as before, told apart by type
    let err = ripple.simulate(SimulateInput { lane: Some("acme.web/none".into()), deadline, ..Default::default() }, &p).err().unwrap();
    assert!(err.downcast_ref::<NoSimulationStarted>().is_some(), "{err:#}");
    assert_eq!(format!("{err:#}"), "failed to start a simulation for lane \"acme.web/none\"");

    // the current lane, never exported: refused, unless the caller has just exported it
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    bit_core::lane::create(&ws, "feat", None).unwrap();
    let err = ripple.simulate(SimulateInput::default(), &p).err().unwrap();
    assert!(format!("{err:#}").contains("was never exported"), "{err:#}");
    let s = ripple.simulate(SimulateInput { exported: true, ..Default::default() }, &p).unwrap();
    assert_eq!(s.lane_id, "acme.web/feat");
}
