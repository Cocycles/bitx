//! `cocycles.cloud/ripple` in-process, against a mock Ripple CI API on 127.0.0.1: the requests it sends, how it finds a
//! job (an argument, the current lane, the last export), the phase and simulation refusals, and the error paths. These
//! were bitx-e2e's `ripple` cases that test behavior; the CLI's text, JSON shape and flags stay there.
//!
//! Nothing reaches bit.cloud: bit.cloud is off (`BITX_BIT_CLOUD=off`: only a loopback API), the global config is a temp
//! directory, the token a fake one. The environment is process-wide, so the cases here take turns ([`Env`]).

use bit_core::workspace::init::{init, InitOptions};
use bitx_cap_ripple::ripple::JobSource;
use bitx_cap_ripple::{JobActionInput, JobListInput, JobStatusInput, Ripple, SimulateInput};
use harmony::{Capability, Code, Progress};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

const TOKEN: &str = "fake-token";
const LANE: &str = "org.scope/dev";

/// The account capability Ripple depends on (in the app, `bitx-capabilities`' `cocycles.cloud/account`).
struct Account;

impl Capability for Account {
    const ID: &'static str = "cocycles.cloud/account";
    type Deps = ();
    type Config = serde_json::Value;
    fn new(_: (), _: serde_json::Value) -> harmony::Result<Self> {
        Ok(Account)
    }
}

/// Ripple for a host in `cwd`.
fn app(cwd: &Path) -> harmony::App {
    harmony::App::builder()
        .provide(bitx_cap_kernel::Host { cwd: cwd.to_path_buf() })
        .with::<Account>()
        .with::<Ripple<Account>>()
        .error_codes(bitx_cap_kernel::code_of)
        .build()
        .unwrap()
}

fn ripple(cwd: &Path) -> Arc<Ripple<Account>> {
    app(cwd).get::<Ripple<Account>>().unwrap()
}

/// This case's turn with the process environment: bit.cloud off, the API at `api`, logged in with `token` (none:
/// logged out). Held for the whole case.
struct Env(#[allow(dead_code)] MutexGuard<'static, ()>);

fn env(api: &str, token: Option<&str>) -> Env {
    static TURN: Mutex<()> = Mutex::new(());
    static ONCE: std::sync::Once = std::sync::Once::new();
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    ONCE.call_once(|| {
        std::env::set_var("BIT_GLOBALS_DIR", tempfile::tempdir().unwrap().keep());
        std::env::set_var("BITX_BIT_CLOUD", "off");
        // a failed read is still asked again, 4 times, but 10ms apart rather than 1s (1+2+4+8: 15s a case)
        std::env::set_var("BITX_RIPPLE_RETRY_MS", "10");
        for k in ["BIT_CLOUD_TOKEN", "BITX_KEYCHAIN", "BIT_CONFIG_CLOUD_DOMAIN"] {
            std::env::remove_var(k);
        }
    });
    std::env::set_var("BIT_CONFIG_SYMPHONY_URL", api);
    match token {
        Some(t) => std::env::set_var("BIT_CONFIG_USER_TOKEN", t),
        None => std::env::remove_var("BIT_CONFIG_USER_TOKEN"),
    }
    Env(turn)
}

/// One request the mock got: method, path, Authorization header, JSON body
#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    auth: String,
    body: Value,
}

impl Req {
    /// The GraphQL operation (`listJobs`, `getJob`, `getJobBySlug`, `retryJob`, ...)
    fn op(&self) -> String {
        let q = self.body["query"].as_str().unwrap_or_default().trim_start();
        let rest = q.strip_prefix("query ").or_else(|| q.strip_prefix("mutation ")).unwrap_or(q);
        rest.split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or_default().to_string()
    }
}

type Route = Box<dyn Fn(&Req) -> (u16, Value) + Send + Sync>;

/// The mock API: GraphQL answered by `route`
struct Mock {
    url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
}

impl Mock {
    fn new(route: Route) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let recorded = reqs.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let (mut len, mut auth) = (0usize, String::new());
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let lower = h.to_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization:") {
                        auth = h[14..].trim().to_string();
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let mut parts = first.split_whitespace();
                let req = Req {
                    method: parts.next().unwrap_or_default().to_string(),
                    path: parts.next().unwrap_or_default().to_string(),
                    auth,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                };
                recorded.lock().unwrap().push(req.clone());
                let (status, resp) = route(&req);
                let resp = resp.to_string();
                let mut out = stream;
                let _ = write!(out, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Mock { url, reqs }
    }

    /// GraphQL answered by operation: `getJob` by job id and by slug are told apart (`getJobBySlug`)
    fn graphql(answers: Vec<(&'static str, Value)>) -> Self {
        Self::new(Box::new(move |r: &Req| {
            let op = r.op();
            let data = answers.iter().find(|(o, _)| *o == op).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
            let field = if op == "getJobBySlug" { "getJob".to_string() } else { op };
            (200, json!({ "data": { field: data } }))
        }))
    }

    fn reqs(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }

    fn ops(&self) -> Vec<String> {
        self.reqs().iter().filter(|r| r.path == "/graphql").map(Req::op).collect()
    }
}

/// A workspace whose defaultScope is `org.scope` (owner `org`)
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("org.scope".into()), ..Default::default() }).unwrap();
    dir
}

/// A workspace on the lane `org.scope/dev`, exported or not
fn on_lane(exported: bool) -> tempfile::TempDir {
    let dir = workspace();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    bit_core::lane::create(&ws, "dev", None).unwrap();
    let path = dir.path().join(".bitmap");
    let bitmap = std::fs::read_to_string(&path).unwrap();
    let (from, to) = if exported { ("\"exported\": false", "\"exported\": true") } else { ("\"exported\": true", "\"exported\": false") };
    std::fs::write(&path, bitmap.replace(from, to)).unwrap();
    let ctx = bitx_cap_ripple::ripple::WorkspaceContext::detect(dir.path());
    assert_eq!((ctx.current_lane.as_deref(), ctx.lane_never_exported), (Some(LANE), !exported));
    dir
}

/// Writes the workspace's `last-export.json`
fn write_last_export(dir: &Path, last: &Value) {
    let scope = bit_core::workspace::Workspace::find(dir).unwrap().scope_path;
    std::fs::write(scope.join("last-export.json"), last.to_string()).unwrap();
}

/// A job as listJobs returns it
fn listed_job(id: &str, phase: &str) -> Value {
    json!({
        "id": id,
        "name": format!("build {id}"),
        "laneId": LANE,
        "simulation": false,
        "user": { "username": "alice", "displayName": "Alice" },
        "status": { "startedAt": "2026-11-01T10:00:00.000Z", "finishedAt": "2026-11-01T10:01:30.000Z", "phase": phase },
    })
}

/// A full job (getJob): one failed container (comp1), one succeeded (comp2), one not built (comp3)
fn full_job(id: &str, phase: &str) -> Value {
    let node = |id: &str, ids: Vec<&str>, name: &str, phase: &str| json!({ "id": id, "attr": json!({ "ids": ids, "status": { "name": name, "phase": phase } }).to_string() });
    let graph = json!({ "nodes": [
        node("n1", vec!["org.scope/comp1@0.0.2"], "container-1", "FAILURE"),
        node("n2", vec!["org.scope/comp2@0.0.5"], "container-2", "SUCCESS"),
        node("n3", vec!["org.scope/comp3@0.0.1"], "container-3", "PENDING"),
    ] });
    json!({
        "id": id,
        "slug": format!("{id}-slug"),
        "name": format!("build {id}"),
        "laneId": LANE,
        "hash": "abc",
        "simulation": false,
        "user": { "username": "alice", "displayName": "Alice" },
        "status": { "startedAt": "2026-11-01T10:00:00.000Z", "finishedAt": null, "phase": phase },
        "ciGraph": graph.to_string(),
        "ciComponentGraph": null,
    })
}

fn simulated() -> Value {
    json!({ "id": "job-1", "slug": "job-1-slug", "name": "sim", "laneId": LANE, "simulation": true, "status": { "startedAt": null, "finishedAt": null, "phase": "PENDING" } })
}

fn p() -> Progress {
    Progress::silent()
}

// ---------------------------------------------------------------- finding the job

#[test]
fn status_finds_the_latest_job_of_the_current_lane() {
    let dir = on_lane(true);
    let m = Mock::graphql(vec![("listJobs", json!([listed_job("job-7", "SUCCESS")])), ("getJob", full_job("job-7", "SUCCESS"))]);
    let _env = env(&m.url, Some(TOKEN));
    let r = ripple(dir.path());
    let found = r.status(JobStatusInput::default(), &p()).unwrap();
    assert_eq!(found.source, Some(JobSource::Lane));
    assert_eq!(found.job.as_ref().map(|j| j.id()), Some("job-7"));
    let reqs = m.reqs();
    assert_eq!((reqs[0].method.as_str(), reqs[0].path.as_str(), reqs[0].auth.as_str()), ("POST", "/graphql", "Bearer fake-token"));
    assert_eq!(reqs[0].body["variables"], json!({ "filters": { "lanes": [LANE] }, "limit": 1, "offset": null }));
    assert_eq!(reqs[1].body["variables"], json!({ "jobId": "job-7" }));
    // a given lane wins over the current lane
    r.status(JobStatusInput { lane: Some("org.scope/other".into()), ..Default::default() }, &p()).unwrap();
    assert_eq!(m.reqs()[2].body["variables"]["filters"], json!({ "lanes": ["org.scope/other"] }));
}

#[test]
fn status_on_main_follows_your_last_export() {
    let dir = workspace();
    let last = json!({ "timestamp": "2026-01-01T00:00:00.000Z", "rippleJobs": ["old-slug", "job-1-slug"], "exportedComponents": ["org.scope/comp1@0.0.2"] });
    write_last_export(dir.path(), &last);
    let m = Mock::graphql(vec![("getJobBySlug", full_job("job-1", "FAILURE"))]);
    let _env = env(&m.url, Some(TOKEN));
    let app = app(dir.path());
    let found = app.call("ripple.status", json!({}), &p()).unwrap();
    assert_eq!(found["source"], "last-export");
    assert_eq!(found["job"]["id"], "job-1");
    assert_eq!(found["last_export"]["rippleJobs"], last["rippleJobs"]);
    // the last export's latest job, by slug
    let r = &m.reqs()[0];
    assert_eq!(r.op(), "getJobBySlug");
    assert!(r.body["query"].as_str().unwrap().contains("getJob(slug: $slug)"));
    assert_eq!(r.body["variables"], json!({ "slug": "job-1-slug" }));
    // bitx's own export writes `"lane": null` on main: the same
    let mut bitx_written = last.clone();
    bitx_written["lane"] = Value::Null;
    write_last_export(dir.path(), &bitx_written);
    assert_eq!(app.call("ripple.status", json!({}), &p()).unwrap()["source"], "last-export");
    // a last export of a lane isn't used for main: nothing to resolve, nothing asked
    let mut on_lane = last.clone();
    on_lane["lane"] = json!({ "scope": "org.scope", "name": "dev" });
    write_last_export(dir.path(), &on_lane);
    let before = m.reqs().len();
    let found = app.call("ripple.status", json!({}), &p()).unwrap();
    assert_eq!(found["job"], Value::Null);
    assert_eq!(found["error"], "Could not find a Ripple CI job. Provide a job ID, use --lane, or run from a workspace with a recent export.");
    assert_eq!(m.reqs().len(), before);
}

#[test]
fn retry_follows_the_last_export_of_the_current_lane() {
    let dir = on_lane(true);
    let last = json!({ "timestamp": "2026-01-01T00:00:00.000Z", "rippleJobs": ["job-1-slug"], "lane": { "scope": "org.scope", "name": "dev" }, "exportedComponents": ["org.scope/comp1"] });
    write_last_export(dir.path(), &last);
    let m = Mock::graphql(vec![("getJobBySlug", full_job("job-1", "SUCCESS"))]);
    let _env = env(&m.url, Some(TOKEN));
    let r = ripple(dir.path());
    let refused = r.retry(JobActionInput::default(), &p()).unwrap();
    assert_eq!(refused.error.as_deref(), Some("Last export job is SUCCESS (job-1), cannot retry. Provide a specific job ID."));
    assert_eq!((refused.job_id, refused.job.is_none()), (None, true));
    assert!(!m.ops().contains(&"retryJob".to_string()), "{:?}", m.ops());
    drop(_env);
    let missing = Mock::graphql(vec![]);
    let _env = env(&missing.url, Some(TOKEN));
    let r = ripple(dir.path());
    assert_eq!(r.retry(JobActionInput::default(), &p()).unwrap().error.as_deref(), Some("Could not find Ripple CI job for your last export \"job-1-slug\"."));
}

// ---------------------------------------------------------------- phases

#[test]
fn stop_takes_the_running_phases_in_any_case() {
    let dir = on_lane(true);
    let stopped = json!({ "id": "job-2", "slug": "s", "name": "n", "laneId": LANE, "status": { "phase": "STOPPED" } });
    for phase in ["RUNNING", "IN_PROGRESS", "processing"] {
        let m = Mock::graphql(vec![("listJobs", json!([listed_job("job-2", phase)])), ("stopJob", stopped.clone())]);
        let _env = env(&m.url, Some(TOKEN));
        let done = ripple(dir.path()).stop(JobActionInput::default(), &p()).unwrap();
        assert_eq!((done.job_id.as_deref(), done.error.as_deref()), (Some("job-2"), None), "{phase}");
        assert_eq!(done.job.as_ref().map(|j| j.id()), Some("job-2"));
        assert_eq!(m.ops(), ["listJobs", "stopJob"], "{phase}");
        assert_eq!(m.reqs().last().unwrap().body["variables"], json!({ "jobId": "job-2" }));
    }
}

// ---------------------------------------------------------------- simulate

#[test]
fn simulate_looks_up_the_persisted_job_and_widens_the_network() {
    let dir = on_lane(false);
    // another lane: no exported check; the started job has no id yet and is looked up by slug
    let m = Mock::graphql(vec![("simulateLane", json!({ "id": null, "slug": "job-1-slug", "status": null })), ("getJobBySlug", simulated())]);
    let _env = env(&m.url, Some(TOKEN));
    let input = SimulateInput { lane: Some("org.scope/other".into()), owners: Some("org,acme".into()), exclude_scopes: Some("org.legacy".into()), ..Default::default() };
    let s = ripple(dir.path()).simulate(input, &p()).unwrap();
    assert_eq!(serde_json::to_value(&s.network).unwrap(), json!({ "ownerIds": ["org", "acme"], "excludeScopeIds": ["org.legacy"] }));
    assert!(!s.defaulted_to_lane_scope);
    assert_eq!(s.job.id(), "job-1");
    assert_eq!(m.ops(), ["simulateLane", "getJobBySlug"]);
    assert_eq!(m.reqs()[0].body["variables"]["laneId"], "org.scope/other");
}

#[test]
fn simulate_refusals_send_nothing() {
    let dir = on_lane(false);
    let main = workspace();
    let m = Mock::graphql(vec![("simulateLane", simulated())]);
    let _env = env(&m.url, Some(TOKEN));
    let app = app(dir.path());
    for (lane, msg) in [
        (None, "lane \"org.scope/dev\" was never exported. a simulation runs against the lane on bit.cloud, run \"bitx export\" first"),
        (Some("org.scope/dev"), "was never exported"),
        (Some("main"), "\"main\" is the default lane. a simulation needs a lane whose changes are tested against their dependents on main"),
        (Some("org.scope/main"), "is the default lane"),
        (Some("nodelimiter"), "invalid --lane \"nodelimiter\", expected \"scope/lane-name\". invalid lane-id, \"nodelimiter\" is missing a delimiter \"(/)\""),
    ] {
        let err = app.call("ripple.simulate", json!({ "lane": lane }), &p()).unwrap_err();
        assert!(err.message.contains(msg), "{lane:?}: {}", err.message);
    }
    let err = ripple(main.path()).simulate(SimulateInput::default(), &p()).err().unwrap();
    assert_eq!(format!("{err:#}"), "a simulation requires a lane. switch to a lane or pass --lane <scope/lane-name>");
    assert!(m.reqs().is_empty(), "{:?}", m.reqs());
}

// ---------------------------------------------------------------- errors

#[test]
fn not_logged_in_fails_without_a_request() {
    let dir = workspace();
    let m = Mock::graphql(vec![("listJobs", json!([]))]);
    let _env = env(&m.url, None);
    let app = app(dir.path());
    for (method, input) in [
        ("ripple.list", json!({})),
        ("ripple.status", json!({ "job": "job-1" })),
        ("ripple.errors", json!({ "job": "job-1" })),
        ("ripple.retry", json!({ "job": "job-1" })),
        ("ripple.stop", json!({ "job": "job-1" })),
        ("ripple.simulate", json!({ "lane": "org.scope/dev" })),
    ] {
        let err = app.call(method, input, &p()).unwrap_err();
        assert_eq!(err.code, Code::PermissionDenied, "{method}: {}", err.message);
        assert!(err.message.contains("You are not logged in. Please run \"bitx login\" first."), "{method}: {}", err.message);
    }
    assert!(m.reqs().is_empty());
}

#[test]
fn api_failures_are_errors() {
    let dir = workspace();
    // nothing listening
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let env_ = env(&format!("http://127.0.0.1:{port}"), Some(TOKEN));
    let err = ripple(dir.path()).list(JobListInput::default(), &p()).err().unwrap();
    assert!(format!("{err:#}").contains("Ripple CI API request failed"), "{err:#}");
    drop(env_);

    let m = Mock::new(Box::new(|_| (500, json!({ "message": "down" }))));
    let env_ = env(&m.url, Some(TOKEN));
    let err = ripple(dir.path()).status(JobStatusInput { job: Some("job-1".into()), ..Default::default() }, &p()).err().unwrap();
    assert!(format!("{err:#}").contains("Ripple CI API returned HTTP 500"), "{err:#}");
    drop(env_);

    let m = Mock::new(Box::new(|_| (200, json!({ "errors": [{ "message": "boom" }, { "message": "bang" }] }))));
    let _env = env(&m.url, Some(TOKEN));
    let err = ripple(dir.path()).list(JobListInput::default(), &p()).err().unwrap();
    assert!(format!("{err:#}").contains("Ripple CI API error: boom, bang"), "{err:#}");
    // exposed: the same message, coded
    let err = app(dir.path()).call("ripple.errors", json!({ "job": "job-1" }), &p()).unwrap_err();
    assert!(err.message.contains("Ripple CI API error: boom, bang"), "{}", err.message);
}

#[test]
fn bit_cloud_off_allows_only_a_local_api() {
    let dir = workspace();
    let _env = env("https://api.ripple.invalid", Some(TOKEN));
    let err = ripple(dir.path()).list(JobListInput::default(), &p()).err().unwrap();
    assert!(format!("{err:#}").contains("BITX_BIT_CLOUD=off"), "{err:#}");
    for method in ["ripple.list", "ripple.status", "ripple.errors"] {
        let err = app(dir.path()).call(method, json!({}), &p()).unwrap_err();
        assert_eq!(err.code, Code::Unavailable, "{method}: {}", err.message);
        assert!(err.message.contains("bit.cloud is off"), "{method}: {}", err.message);
    }
}
