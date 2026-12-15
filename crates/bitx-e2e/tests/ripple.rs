//! `bitx ripple` (legacy `bit ripple`, scopes/cloud/ripple) against a mock Ripple CI API on 127.0.0.1: legacy's
//! GraphQL requests, lane / last-export auto-detection, the phase refusals, text and JSON output, and the error
//! paths. Nothing reaches bit.cloud: every run sets BITX_BIT_CLOUD=off (bitx then only talks to a loopback API),
//! points the API at the mock and uses a fake token in a private HOME.

use crate::common;

use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

const TOKEN: &str = "fake-token";
const LANE: &str = "org.scope/dev";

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
        let rest = q
            .strip_prefix("query ")
            .or_else(|| q.strip_prefix("mutation "))
            .unwrap_or(q);
        rest.split(|c: char| c == '(' || c.is_whitespace())
            .next()
            .unwrap_or_default()
            .to_string()
    }
}

type Route = Box<dyn Fn(&Req) -> (u16, Value) + Send + Sync>;

/// The mock API: GraphQL answered by `route`, build logs (SSE) from `logs` (container → lines)
struct Mock {
    url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
}

impl Mock {
    fn new(route: Route, logs: Vec<(&str, Vec<&str>)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let recorded = reqs.clone();
        let logs: Vec<(String, Vec<String>)> = logs
            .into_iter()
            .map(|(c, l)| (c.to_string(), l.into_iter().map(String::from).collect()))
            .collect();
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
                let mut out = stream;
                if let Some(rest) = req.path.strip_prefix("/ripple-ci/api/job/log/") {
                    let container = rest.rsplit('/').next().unwrap_or_default();
                    match logs.iter().find(|(c, _)| c == container) {
                        Some((_, lines)) => {
                            let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n");
                            for l in lines {
                                let _ = write!(out, "data: {}\n\n", json!({ "message": l }));
                            }
                        }
                        None => {
                            let _ = write!(out, "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        }
                    }
                    continue;
                }
                let (status, resp) = route(&req);
                let resp = resp.to_string();
                let _ = write!(out, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Mock { url, reqs }
    }

    /// GraphQL answered by operation: `getJob` by job id and by slug are told apart (`getJobBySlug`)
    fn graphql(answers: Vec<(&'static str, Value)>) -> Self {
        Self::with_logs(answers, vec![])
    }

    fn with_logs(answers: Vec<(&'static str, Value)>, logs: Vec<(&str, Vec<&str>)>) -> Self {
        Self::new(
            Box::new(move |r: &Req| {
                let op = r.op();
                let data = answers
                    .iter()
                    .find(|(o, _)| *o == op)
                    .map(|(_, v)| v.clone())
                    .unwrap_or(Value::Null);
                let field = if op == "getJobBySlug" {
                    "getJob".to_string()
                } else {
                    op
                };
                (200, json!({ "data": { field: data } }))
            }),
            logs,
        )
    }

    fn reqs(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }

    fn ops(&self) -> Vec<String> {
        self.reqs()
            .iter()
            .filter(|r| r.path == "/graphql")
            .map(Req::op)
            .collect()
    }
}

/// `bitx ripple <args>` in `h`'s workspace against `api`, with `token` (none: logged out)
fn ripple(h: &Helper, api: &str, token: Option<&str>, args: &str) -> Run {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .arg("ripple")
        .args(args.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BIT_CONFIG_SYMPHONY_URL", api)
        .env_remove("BIT_CONFIG_CLOUD_DOMAIN")
        .env_remove("BIT_GLOBALS_DIR")
        .env_remove("BITX_DEBUG");
    match token {
        Some(t) => c.env("BIT_CONFIG_USER_TOKEN", t),
        None => c.env_remove("BIT_CONFIG_USER_TOKEN"),
    };
    let out = c.output().unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
        ok: out.status.success(),
    }
}

fn ok(h: &Helper, m: &Mock, args: &str) -> String {
    let r = ripple(h, &m.url, Some(TOKEN), args);
    assert!(r.ok, "bitx ripple {args} failed:\n{}", r.out);
    r.out
}

fn ok_json(h: &Helper, m: &Mock, args: &str) -> Value {
    let out = ok(h, m, args);
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("bitx ripple {args}: {e}\n{out}"))
}

/// A workspace whose defaultScope is `org.scope` (owner `org`)
fn workspace() -> Helper {
    Helper::new_with_scope("org.scope")
}

/// A workspace on the lane `org.scope/dev`, exported or not
fn on_lane(exported: bool) -> Helper {
    let h = workspace();
    h.bit("lane create dev");
    let mut bitmap = h.read(".bitmap");
    let (from, to) = if exported {
        ("\"exported\": false", "\"exported\": true")
    } else {
        ("\"exported\": true", "\"exported\": false")
    };
    bitmap = bitmap.replace(from, to);
    h.write(".bitmap", &bitmap);
    assert_eq!(
        h.bitmap()["_bit_lane"]["exported"],
        exported,
        "{}",
        h.read(".bitmap")
    );
    h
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

const BUILD_LOG: [&str; 5] = [
    "installing dependencies",
    "compiling",
    "\u{1b}[31mTypeError: x is not a function\u{1b}[39m",
    "    at build (index.js:1:1)",
    "1 failed task",
];

// ---------------------------------------------------------------- list

#[test]
fn list_filters_by_the_workspace_owner_and_prints_legacy_json() {
    let h = workspace();
    let jobs = json!([
        listed_job("job-1", "SUCCESS"),
        listed_job("job-2", "FAILURE")
    ]);
    let m = Mock::graphql(vec![("listJobs", jobs.clone())]);
    let out = ok_json(&h, &m, "list --json");
    assert_eq!(out, json!({ "jobs": jobs }));
    let r = &m.reqs()[0];
    assert_eq!(
        (r.method.as_str(), r.path.as_str(), r.auth.as_str()),
        ("POST", "/graphql", "Bearer fake-token")
    );
    assert_eq!(r.op(), "listJobs");
    assert!(r.body["query"]
        .as_str()
        .unwrap()
        .contains("listJobs(filters: $filters, limit: $limit, offset: $offset)"));
    assert_eq!(r.body["variables"]["filters"], json!({ "owners": ["org"] }));
    assert_eq!(r.body["variables"]["limit"], 20);
}

#[test]
fn list_prints_a_table_with_the_owner_header() {
    let h = workspace();
    let mut sim = listed_job("job-2", "RUNNING");
    sim["simulation"] = json!(true);
    let m = Mock::graphql(vec![(
        "listJobs",
        json!([listed_job("job-1", "SUCCESS"), sim]),
    )]);
    let out = ok(&h, &m, "list");
    assert!(
        out.starts_with("showing jobs for owner \"org\" (use --all for all jobs)"),
        "{out}"
    );
    for s in [
        "Job ID",
        "Name",
        "Scope",
        "Status",
        "User",
        "Started",
        "Duration",
        "job-1",
        "build job-1",
        "org.scope",
        "SUCCESS",
        "alice",
        "1m 30s",
        "(simulation)",
        "RUNNING",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
}

#[test]
fn list_flags_map_to_server_filters_and_the_user_filter_is_client_side() {
    let h = workspace();
    let mut bob = listed_job("job-3", "SUCCESS");
    bob["user"]["username"] = json!("bob");
    let m = Mock::graphql(vec![(
        "listJobs",
        json!([
            listed_job("job-1", "SUCCESS"),
            bob,
            listed_job("job-2", "SUCCESS")
        ]),
    )]);
    // --lane drops the default owner; --status is upper-cased; --user overfetches and filters
    let out = ok_json(
        &h,
        &m,
        "list --lane org.scope/dev --status failure --user ALI -l 1 --json",
    );
    assert_eq!(out["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(out["jobs"][0]["id"], "job-1");
    let vars = &m.reqs()[0].body["variables"];
    assert_eq!(
        vars["filters"],
        json!({ "lanes": ["org.scope/dev"], "status": "FAILURE" })
    );
    assert_eq!(vars["limit"], 100);
    // --all: no owner; -o keeps it; -s scope
    ok(&h, &m, "list --all");
    ok(&h, &m, "list -s org.other -o acme");
    let reqs = m.reqs();
    assert_eq!(reqs[1].body["variables"]["filters"], json!({}));
    assert_eq!(
        reqs[2].body["variables"]["filters"],
        json!({ "owners": ["acme"], "scopes": ["org.other"] })
    );
}

#[test]
fn list_without_jobs_suggests_all_and_rejects_a_bad_limit() {
    let h = workspace();
    let m = Mock::graphql(vec![("listJobs", json!([]))]);
    let out = ok(&h, &m, "list");
    assert_eq!(
        out.trim(),
        "No Ripple CI jobs found for owner \"org\". Use --all to see jobs from all owners."
    );
    assert_eq!(
        ok(&h, &m, "list --scope org.x").trim(),
        "No Ripple CI jobs found for scope \"org.x\"."
    );
    let r = ripple(&h, &m.url, Some(TOKEN), "list --limit zero");
    assert!(
        !r.ok
            && r.out
                .contains("Invalid --limit value \"zero\". Expected a positive integer."),
        "{}",
        r.out
    );
}

// ---------------------------------------------------------------- log

#[test]
fn log_of_a_job_id_shows_the_details_and_components() {
    let h = workspace();
    let job = full_job("job-1", "FAILURE");
    let m = Mock::graphql(vec![("getJob", job.clone())]);
    let out = ok(&h, &m, "log job-1");
    for s in [
        "Job Details",
        "ID:       job-1",
        "Name:     build job-1",
        "Status:   FAILURE",
        "Lane:     org.scope/dev",
        "User:     Alice (alice)",
        "Started:",
        "URL:      https://bit.cloud/org/scope/~lane/dev/~ripple-ci/job/job-1-slug",
        "Components (3)",
        "Use --component <id>",
        "✗ org.scope/comp1",
        "✓ org.scope/comp2",
        "○ org.scope/comp3",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
    assert!(!out.contains("Finished:"), "no finish time:\n{out}");
    let r = &m.reqs()[0];
    assert_eq!(r.op(), "getJob");
    assert_eq!(r.body["variables"], json!({ "jobId": "job-1" }));
    assert_eq!(
        ok_json(&h, &m, "log job-1 --json"),
        json!({ "job": job, "source": "arg" })
    );
}

#[test]
fn log_of_a_component_asks_for_its_built_version() {
    let h = workspace();
    let summary = json!({ "id": "org.scope/comp1@0.0.2", "name": "org.scope/comp1", "tasks": [
        { "name": "teambit.compiler/compiler", "description": "compile", "startTime": "2026-11-01T10:00:05.000Z", "status": { "status": "SUCCESS", "warnings": 0 } },
        { "name": "teambit.defender/tester", "description": "test", "startTime": null, "status": { "status": "FAILURE", "warnings": 2 } },
    ] });
    let m = Mock::graphql(vec![
        ("getJob", full_job("job-1", "FAILURE")),
        ("getComponentBuildSummary", summary.clone()),
    ]);
    let out = ok(&h, &m, "log job-1 -c org.scope/comp1");
    for s in [
        "Build Tasks for org.scope/comp1",
        "Task",
        "Warnings",
        "teambit.compiler/compiler",
        "teambit.defender/tester",
        "FAILURE",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
    let r = m
        .reqs()
        .into_iter()
        .find(|r| r.op() == "getComponentBuildSummary")
        .unwrap();
    assert_eq!(
        r.body["variables"],
        json!({ "jobId": "job-1", "componentId": "org.scope/comp1@0.0.2" })
    );
    let j = ok_json(&h, &m, "log job-1 --component org.scope/comp1 --json");
    assert_eq!(j["componentBuild"], summary);
    assert_eq!(j["source"], "arg");
}

#[test]
fn log_finds_the_latest_job_of_the_current_lane() {
    let h = on_lane(true);
    let m = Mock::graphql(vec![
        ("listJobs", json!([listed_job("job-7", "SUCCESS")])),
        ("getJob", full_job("job-7", "SUCCESS")),
    ]);
    let j = ok_json(&h, &m, "log --json");
    assert_eq!(j["source"], "lane");
    assert_eq!(j["job"]["id"], "job-7");
    let reqs = m.reqs();
    assert_eq!(
        reqs[0].body["variables"],
        json!({ "filters": { "lanes": [LANE] }, "limit": 1, "offset": null })
    );
    assert_eq!(reqs[1].body["variables"], json!({ "jobId": "job-7" }));
    // --lane wins over the current lane
    ok(&h, &m, "log --lane org.scope/other");
    assert_eq!(
        m.reqs()[2].body["variables"]["filters"],
        json!({ "lanes": ["org.scope/other"] })
    );
}

#[test]
fn log_on_main_follows_your_last_export() {
    let h = workspace();
    let last = json!({ "timestamp": "2026-01-01T00:00:00.000Z", "rippleJobs": ["old-slug", "job-1-slug"], "exportedComponents": ["org.scope/comp1@0.0.2"] });
    let scope = if h.path(".bit").is_dir() {
        h.path(".bit")
    } else {
        h.path(".git/bit")
    };
    std::fs::write(
        scope.join("last-export.json"),
        serde_json::to_string_pretty(&last).unwrap(),
    )
    .unwrap();
    let m = Mock::graphql(vec![("getJobBySlug", full_job("job-1", "FAILURE"))]);
    let out = ok(&h, &m, "log");
    assert!(
        out.starts_with("✗ Your last export (")
            && out
                .lines()
                .next()
                .unwrap()
                .ends_with("days ago) to main failed."),
        "{out}"
    );
    let r = &m.reqs()[0];
    assert_eq!(r.op(), "getJobBySlug");
    assert!(r.body["query"]
        .as_str()
        .unwrap()
        .contains("getJob(slug: $slug)"));
    assert_eq!(r.body["variables"], json!({ "slug": "job-1-slug" }));
    let j = ok_json(&h, &m, "log --json");
    assert_eq!(j["source"], "last-export");
    assert_eq!(j["lastExport"], last);
    // bitx's own export writes `"lane": null` on main: the same
    let mut bitx_written = last.clone();
    bitx_written["lane"] = Value::Null;
    std::fs::write(scope.join("last-export.json"), bitx_written.to_string()).unwrap();
    assert_eq!(ok_json(&h, &m, "log --json")["source"], "last-export");
    // a last export of a lane isn't used for main: nothing to resolve
    let mut on_lane = last.clone();
    on_lane["lane"] = json!({ "scope": "org.scope", "name": "dev" });
    std::fs::write(scope.join("last-export.json"), on_lane.to_string()).unwrap();
    let out = ok(&h, &m, "log");
    assert_eq!(out.trim(), "Could not find a Ripple CI job. Provide a job ID, use --lane, or run from a workspace with a recent export.");
}

#[test]
fn log_reports_a_missing_job() {
    let h = workspace();
    let m = Mock::graphql(vec![]);
    assert_eq!(ok(&h, &m, "log nope").trim(), "Job \"nope\" not found.");
    assert_eq!(
        ok_json(&h, &m, "log nope --json"),
        json!({ "job": null, "source": "arg" })
    );
    assert_eq!(
        ok(&h, &m, "log --lane org.scope/x").trim(),
        "No Ripple CI job found for lane \"org.scope/x\"."
    );
}

// ---------------------------------------------------------------- errors

#[test]
fn errors_summarize_the_failed_containers_logs() {
    let h = workspace();
    let job = full_job("job-1", "FAILURE");
    let m = Mock::with_logs(
        vec![("getJob", job.clone())],
        vec![("container-1", BUILD_LOG.to_vec())],
    );
    let out = ok(&h, &m, "errors job-1");
    for s in [
        "Ripple CI Errors — build job-1",
        "Job ID: job-1",
        "Status: FAILURE",
        "Lane:   org.scope/dev",
        "URL:    https://bit.cloud/org/scope/~lane/dev/~ripple-ci/job/job-1-slug",
        "1 component(s) with build failures:",
        "  org.scope/comp1",
        "    TypeError: x is not a function",
        "    1 failed task",
        "1 component(s) not built (blocked by failure):",
        "○ org.scope/comp3",
        "1 component(s) built successfully.",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
    assert!(
        !out.contains("compiling") && !out.contains("at build"),
        "the error section only, no stack frames:\n{out}"
    );
    let log_req = m.reqs().into_iter().find(|r| r.method == "GET").unwrap();
    assert_eq!(log_req.path, "/ripple-ci/api/job/log/job-1/container-1");
    assert_eq!(log_req.auth, "Bearer fake-token");
    let full = ok(&h, &m, "errors job-1 --full-log");
    assert!(
        full.contains("    compiling") && full.contains("at build (index.js:1:1)"),
        "{full}"
    );

    let j = ok_json(&h, &m, "errors job-1 --json");
    assert_eq!(j["job"], job);
    assert_eq!(j["source"], "arg");
    assert_eq!(
        j["ciNodes"][0],
        json!({ "componentIds": ["org.scope/comp1"], "versionedIds": ["org.scope/comp1@0.0.2"], "containerName": "container-1", "phase": "FAILURE" })
    );
    assert_eq!(j["ciNodes"].as_array().unwrap().len(), 3);
    assert_eq!(j["containerLogs"], json!({ "container-1": BUILD_LOG[2..] }));
    assert_eq!(
        ok_json(&h, &m, "errors job-1 --json --full-log")["containerLogs"]["container-1"],
        json!(BUILD_LOG)
    );
}

#[test]
fn errors_without_failures_and_without_a_log() {
    let h = workspace();
    let m = Mock::graphql(vec![("getJob", full_job("job-1", "FAILURE"))]);
    // the failed container's log isn't served
    assert!(ok(&h, &m, "errors job-1").contains("    Build log not available."));
    let mut ok_job = full_job("job-2", "SUCCESS");
    ok_job["ciGraph"] = json!(json!({ "nodes": [{ "id": "n1", "attr": { "ids": ["org.scope/comp1@1.0.0"], "status": { "phase": "SUCCESS" } } }] }).to_string());
    let m = Mock::graphql(vec![("getJob", ok_job)]);
    assert!(ok(&h, &m, "errors job-2").contains("All 1 component(s) built successfully."));
    let mut no_graph = full_job("job-3", "FAILURE");
    no_graph["ciGraph"] = Value::Null;
    let m = Mock::graphql(vec![("getJob", no_graph)]);
    assert!(ok(&h, &m, "errors job-3")
        .contains("Could not determine which components are in this job."));
}

#[test]
fn errors_report_a_missing_job() {
    let h = workspace();
    let m = Mock::graphql(vec![("listJobs", json!([]))]);
    assert_eq!(ok(&h, &m, "errors nope").trim(), "Job \"nope\" not found.");
    assert_eq!(
        ok_json(&h, &m, "errors nope --json"),
        json!({ "error": "No job found", "job": null, "ciNodes": [], "containerLogs": {}, "source": "arg" })
    );
    assert_eq!(
        ok(&h, &m, "errors --lane org.scope/x").trim(),
        "No Ripple CI job found for lane \"org.scope/x\"."
    );
    let before = m.reqs().len();
    assert_eq!(ok(&h, &m, "errors").trim(), "Could not find a Ripple CI job. Provide a job ID, use --lane, or run from a workspace with a recent export.");
    assert_eq!(
        m.reqs().len(),
        before,
        "nothing to ask on main without a last export"
    );
}

// ---------------------------------------------------------------- retry / stop

#[test]
fn retry_refuses_a_lane_job_that_did_not_fail() {
    let h = on_lane(true);
    let m = Mock::graphql(vec![("listJobs", json!([listed_job("job-2", "RUNNING")]))]);
    let msg = "Latest job for lane \"org.scope/dev\" is RUNNING (job-2), cannot retry. Provide a specific job ID.";
    assert_eq!(ok(&h, &m, "retry").trim(), msg);
    assert_eq!(ok_json(&h, &m, "retry --json"), json!({ "error": msg }));
    assert!(!m.ops().contains(&"retryJob".to_string()), "{:?}", m.ops());
}

#[test]
fn retry_a_failed_lane_job_or_a_given_id() {
    let h = on_lane(true);
    let retried = json!({ "id": "job-9", "slug": "job-9-slug", "name": "retry", "laneId": LANE, "status": { "startedAt": null, "finishedAt": null, "phase": "PENDING" } });
    let m = Mock::graphql(vec![
        ("listJobs", json!([listed_job("job-2", "failed")])),
        ("retryJob", retried.clone()),
    ]);
    let out = ok(&h, &m, "retry");
    for s in [
        "Successfully retried job \"job-2\".",
        "New Job ID: job-9",
        "Status:     PENDING",
        "URL:        https://bit.cloud/org/scope/~lane/dev/~ripple-ci/job/job-9-slug",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
    let r = m.reqs().into_iter().find(|r| r.op() == "retryJob").unwrap();
    assert!(r.body["query"]
        .as_str()
        .unwrap()
        .trim_start()
        .starts_with("mutation retryJob($jobId: ID!)"));
    assert_eq!(r.body["variables"], json!({ "jobId": "job-2" }));
    // an explicit id isn't phase-checked
    assert_eq!(
        ok_json(&h, &m, "retry job-5 --json"),
        json!({ "job": retried })
    );
    let null = Mock::graphql(vec![]);
    assert_eq!(
        ok(&h, &null, "retry job-5").trim(),
        "Failed to retry job \"job-5\". Make sure the job exists and has failed."
    );
    assert_eq!(
        ok_json(&h, &null, "retry job-5 --json"),
        json!({ "job": null })
    );
}

#[test]
fn stop_only_running_lane_jobs() {
    let h = on_lane(true);
    let m = Mock::graphql(vec![("listJobs", json!([listed_job("job-2", "SUCCESS")]))]);
    let msg = "Latest job for lane \"org.scope/dev\" is SUCCESS (job-2), cannot stop. Provide a specific job ID.";
    assert_eq!(ok(&h, &m, "stop").trim(), msg);
    assert_eq!(ok_json(&h, &m, "stop --json"), json!({ "error": msg }));
    assert!(!m.ops().contains(&"stopJob".to_string()));

    let stopped = json!({ "id": "job-2", "slug": "s", "name": "n", "laneId": LANE, "status": { "phase": "STOPPED" } });
    for phase in ["RUNNING", "IN_PROGRESS", "processing"] {
        let m = Mock::graphql(vec![
            ("listJobs", json!([listed_job("job-2", phase)])),
            ("stopJob", stopped.clone()),
        ]);
        assert_eq!(
            ok(&h, &m, "stop").trim(),
            "Successfully stopped job \"job-2\"."
        );
        assert_eq!(
            m.reqs().last().unwrap().body["variables"],
            json!({ "jobId": "job-2" })
        );
    }
    let m = Mock::graphql(vec![("stopJob", stopped.clone())]);
    assert_eq!(
        ok_json(&h, &m, "stop job-2 --json"),
        json!({ "job": stopped })
    );
    let null = Mock::graphql(vec![]);
    assert_eq!(
        ok(&h, &null, "stop job-3").trim(),
        "Failed to stop job \"job-3\". Make sure the job exists and is currently running."
    );
}

#[test]
fn retry_follows_the_last_export_of_the_current_lane() {
    let h = on_lane(true);
    let scope = if h.path(".bit").is_dir() {
        h.path(".bit")
    } else {
        h.path(".git/bit")
    };
    let last = json!({ "timestamp": "2026-01-01T00:00:00.000Z", "rippleJobs": ["job-1-slug"], "lane": { "scope": "org.scope", "name": "dev" }, "exportedComponents": ["org.scope/comp1"] });
    std::fs::write(scope.join("last-export.json"), last.to_string()).unwrap();
    let m = Mock::graphql(vec![("getJobBySlug", full_job("job-1", "SUCCESS"))]);
    assert_eq!(
        ok(&h, &m, "retry").trim(),
        "Last export job is SUCCESS (job-1), cannot retry. Provide a specific job ID."
    );
    let missing = Mock::graphql(vec![]);
    assert_eq!(
        ok(&h, &missing, "retry").trim(),
        "Could not find Ripple CI job for your last export \"job-1-slug\"."
    );
}

// ---------------------------------------------------------------- simulate

fn simulated() -> Value {
    json!({ "id": "job-1", "slug": "job-1-slug", "name": "sim", "laneId": LANE, "simulation": true, "status": { "startedAt": null, "finishedAt": null, "phase": "PENDING" } })
}

#[test]
fn simulate_the_current_lane_in_its_scope() {
    let h = on_lane(true);
    let m = Mock::graphql(vec![("simulateLane", simulated())]);
    let j = ok_json(&h, &m, "simulate --json");
    assert_eq!(
        j,
        json!({ "laneId": LANE, "job": simulated(), "network": { "scopeIds": ["org.scope"] }, "url": "https://bit.cloud/org/scope/~lane/dev/~ripple-ci/job/job-1-slug" })
    );
    let r = &m.reqs()[0];
    assert!(r.body["query"]
        .as_str()
        .unwrap()
        .contains("simulateLane(laneId: $laneId, options: $options)"));
    assert_eq!(
        r.body["variables"],
        json!({ "laneId": LANE, "options": { "network": { "scopeIds": ["org.scope"] } } })
    );
    let out = ok(&h, &m, "simulate");
    for s in [
        "started a Ripple CI simulation for lane \"org.scope/dev\".",
        "job id:  job-1",
        "status:  PENDING",
        "network: scopes org.scope (default: the lane scope. use --scopes/--owners to widen)",
        "url:     https://bit.cloud/org/scope/~lane/dev/~ripple-ci/job/job-1-slug",
        "bitx ripple log job-1",
        "bitx ripple errors job-1",
    ] {
        assert!(out.contains(s), "{s} missing:\n{out}");
    }
}

#[test]
fn simulate_flags_and_the_persisted_job_lookup() {
    let h = on_lane(false);
    // --lane names another lane: no exported check; the started job is looked up by slug
    let m = Mock::graphql(vec![
        (
            "simulateLane",
            json!({ "id": null, "slug": "job-1-slug", "status": null }),
        ),
        ("getJobBySlug", simulated()),
    ]);
    let j = ok_json(
        &h,
        &m,
        "simulate --lane org.scope/other --owners org,acme --exclude-scopes org.legacy --json",
    );
    assert_eq!(
        j["network"],
        json!({ "ownerIds": ["org", "acme"], "excludeScopeIds": ["org.legacy"] })
    );
    assert_eq!(j["job"]["id"], "job-1");
    assert_eq!(m.ops(), vec!["simulateLane", "getJobBySlug"]);
    assert_eq!(m.reqs()[0].body["variables"]["laneId"], "org.scope/other");
}

#[test]
fn simulate_refusals_send_nothing() {
    let h = on_lane(false);
    let m = Mock::graphql(vec![("simulateLane", simulated())]);
    for (args, msg) in [
        ("simulate", "lane \"org.scope/dev\" was never exported. a simulation runs against the lane on bit.cloud, run \"bitx export\" first"),
        ("simulate --lane org.scope/dev", "was never exported"),
        ("simulate --lane main", "\"main\" is the default lane. a simulation needs a lane whose changes are tested against their dependents on main"),
        ("simulate --lane org.scope/main", "is the default lane"),
        ("simulate --lane nodelimiter", "invalid --lane \"nodelimiter\", expected \"scope/lane-name\". invalid lane-id, \"nodelimiter\" is missing a delimiter \"(/)\""),
    ] {
        let r = ripple(&h, &m.url, Some(TOKEN), args);
        assert!(!r.ok && r.out.contains(msg), "{args}:\n{}", r.out);
    }
    let main = workspace();
    let r = ripple(&main, &m.url, Some(TOKEN), "simulate");
    assert!(
        !r.ok
            && r.out.contains(
                "a simulation requires a lane. switch to a lane or pass --lane <scope/lane-name>"
            ),
        "{}",
        r.out
    );
    assert!(m.reqs().is_empty(), "{:?}", m.reqs());
}

// ---------------------------------------------------------------- errors paths

#[test]
fn not_logged_in_fails_without_a_request() {
    let h = workspace();
    let m = Mock::graphql(vec![("listJobs", json!([]))]);
    for args in [
        "list",
        "log job-1",
        "errors job-1",
        "retry job-1",
        "stop job-1",
        "simulate --lane org.scope/dev",
    ] {
        let r = ripple(&h, &m.url, None, args);
        assert!(
            !r.ok
                && r.out
                    .contains("You are not logged in. Please run \"bitx login\" first."),
            "{args}:\n{}",
            r.out
        );
    }
    assert!(m.reqs().is_empty());
}

#[test]
fn api_failures_are_errors() {
    let h = workspace();
    // nothing listening
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let r = ripple(&h, &format!("http://127.0.0.1:{port}"), Some(TOKEN), "list");
    assert!(
        !r.ok && r.out.contains("Ripple CI API request failed"),
        "{}",
        r.out
    );
    let m = Mock::new(Box::new(|_| (500, json!({ "message": "down" }))), vec![]);
    let r = ripple(&h, &m.url, Some(TOKEN), "log job-1");
    assert!(
        !r.ok && r.out.contains("Ripple CI API returned HTTP 500"),
        "{}",
        r.out
    );
    let m = Mock::new(
        Box::new(|_| {
            (
                200,
                json!({ "errors": [{ "message": "boom" }, { "message": "bang" }] }),
            )
        }),
        vec![],
    );
    let r = ripple(&h, &m.url, Some(TOKEN), "list");
    assert!(
        !r.ok && r.out.contains("Ripple CI API error: boom, bang"),
        "{}",
        r.out
    );
}

#[test]
fn bit_cloud_off_allows_only_a_local_api() {
    let h = workspace();
    let r = ripple(&h, "https://api.ripple.invalid", Some(TOKEN), "list");
    assert!(!r.ok && r.out.contains("BITX_BIT_CLOUD=off"), "{}", r.out);
}

#[test]
fn ripple_without_a_subcommand() {
    let h = workspace();
    let r = ripple(&h, "http://127.0.0.1:9", Some(TOKEN), "");
    assert!(
        !r.ok
            && r.out.contains(
                "[ripple] please specify a subcommand. See --help for available commands."
            ),
        "{}",
        r.out
    );
}
