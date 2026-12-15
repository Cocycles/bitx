//! `bitx ci run`: one CI entry point that reads the git event and runs the branch ↔ lane lifecycle. A git
//! repository with a bare `origin`, a scope directory as the remote, and mocks on 127.0.0.1 for bit.cloud's GraphQL
//! (change requests) and GitHub's API (a commit's pull requests). Nothing reaches bit.cloud or GitHub: every run sets
//! BITX_BIT_CLOUD=off (bitx then talks only to a loopback API), a fake token and a private HOME.

use crate::common;

use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Command;
use std::sync::{Arc, Mutex};

const R: &str = "ci-scope";

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A git repository with a bare origin, the workspace committed on main (`tagged`: its components tagged and
/// exported first, else new).
fn repo(tagged: bool) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    if tagged {
        h.bit("compile");
        h.bit("tag -m initial");
        h.bit("export");
    }
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["remote", "set-head", "origin", "main"]);
    h
}

fn remote_lanes(h: &Helper) -> Vec<String> {
    let Ok(text) = fs::read_to_string(h.root.join(R).join("index.json")) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_str(&text).unwrap();
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["id"]["name"].as_str().map(String::from))
        .collect()
}

fn change(h: &Helper, text: &str) {
    let f = "comp1/index.js";
    let mut s = h.read(f);
    s.push_str(&format!("\n// {text}\n"));
    h.write(f, &s);
}

// ---------------------------------------------------------------- local reruns of ci pr

#[test]
fn ci_pr_rerun_after_exporting_new_components_snaps_again() {
    let h = repo(false);
    git(&h, &["checkout", "-q", "-b", "feature/new"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    let out = h.bit("ci pr");
    assert!(out.contains("snapped 2 components"), "{out}");
    // the next commit on the branch, run locally again: the lane is replaced with a fresh snap
    change(&h, "two");
    git(&h, &["commit", "-q", "-am", "two"]);
    let out = h.bit("ci pr");
    assert!(out.contains("status      success"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["feature-new"], "{out}");
    let out = h.bit("ci pr --keep-lane");
    assert!(
        out.contains("status      no-changes") || out.contains("status      success"),
        "{out}"
    );
}

#[test]
fn ci_pr_keep_lane_rerun_after_exporting_new_components() {
    let h = repo(false);
    git(&h, &["checkout", "-q", "-b", "feature/keep"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    h.bit("ci pr --keep-lane");
    change(&h, "two");
    git(&h, &["commit", "-q", "-am", "two"]);
    let out = h.bit("ci pr --keep-lane");
    assert!(
        out.contains("reusing it") && out.contains("status      success"),
        "{out}"
    );
    assert_eq!(remote_lanes(&h), vec!["feature-keep"], "{out}");
}

#[test]
fn plain_switch_keeps_the_lanes_versions_on_main() {
    // only ci runs make the lane's new components new again: a plain switch back to main leaves them (legacy)
    let h = repo(false);
    git(&h, &["checkout", "-q", "-b", "feature/sw"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    h.bit("ci pr");
    let bm = h.bitmap();
    assert_eq!(bm["comp1"]["isAvailableOnCurrentLane"], false, "{bm}");
    assert!(
        !bm["comp1"]["version"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{bm}"
    );
}

// ---------------------------------------------------------------- mocks: bit.cloud's GraphQL, GitHub's API

/// One GraphQL request the bit.cloud mock got: its operation and variables.
#[derive(Clone, Debug)]
struct Op {
    name: String,
    vars: Value,
    auth: String,
}

/// bit.cloud's change request API on 127.0.0.1, with state: change requests created, listed by source lane, edited,
/// closed and reopened as the server does (closing a change request that isn't open is an error, like its AccessDenied).
struct Cloud {
    url: String,
    ops: Arc<Mutex<Vec<Op>>>,
    crs: Arc<Mutex<Vec<Value>>>,
    ripple: Arc<Mutex<Option<Ripple>>>,
    /// the remote scope directory change requests bind their lanes in (by hash), when set
    lanes: Arc<Mutex<Option<std::path::PathBuf>>>,
    /// how many Ripple CI reads fail in transit from now on (every other one a dropped connection, else a 502)
    fail_reads: Arc<Mutex<usize>>,
}

/// Ripple CI on the bit.cloud mock: the lane's one job, whose `getJob` answers walk through `phases` (the last one
/// repeats); its container's build log streams `log` (SSE), or fails (`log_fails`: a 503). None: the lane has no job.
struct Ripple {
    phases: Vec<&'static str>,
    polls: usize,
    log: Vec<String>,
    log_fails: bool,
    /// a remote scope directory whose lane `fix-cart` is archived when the job finishes (a merge run racing it)
    archive: Option<std::path::PathBuf>,
    /// a release's job on main instead of the lane's: the versions its CI graph built (`id@version`)
    release_ids: Option<Vec<String>>,
}

const JOB_SLUG: &str = "job-1-slug";
const CONTAINER: &str = "comp1-container";

fn ripple_job(id: &str, phase: &str, with_graph: bool) -> Value {
    let mut job = json!({ "id": id, "slug": format!("{id}-slug"), "name": "fix-cart", "laneId": "ci-scope/fix-cart", "status": { "startedAt": "2026-11-07T10:00:00.000Z", "phase": phase } });
    if phase != "RUNNING" {
        job["status"]["finishedAt"] = "2026-11-07T10:03:12.000Z".into();
    }
    if with_graph {
        let node_phase = if phase == "RUNNING" { "PENDING" } else { phase };
        job["ciGraph"] = json!({ "nodes": [{ "id": CONTAINER, "attr": { "ids": ["ci-scope/comp1@abc"], "status": { "name": CONTAINER, "phase": node_phase } } }] }).to_string().into();
    }
    job
}

/// The Ripple CI operations, when the mock has a Ripple state (None: not a Ripple operation).
fn ripple_answer(ripple: &Mutex<Option<Ripple>>, op: &str, vars: &Value) -> Option<Value> {
    let mut guard = ripple.lock().unwrap();
    let r = guard.as_mut()?;
    let phase = |r: &Ripple, i: usize| r.phases[i.min(r.phases.len() - 1)];
    // "DENIED": bit.cloud refuses the token's Ripple CI reads (an access token before bit.cloud accepts them there)
    if r.phases.first() == Some(&"DENIED") && matches!(op, "listJobs" | "getJob") {
        return Some(json!({ "errors": [{ "message": "access denied" }] }));
    }
    // a release's job on main: no lane, its graph the release's versions
    let release = |mut job: Value, r: &Ripple| {
        if let Some(ids) = &r.release_ids {
            job["laneId"] = Value::Null;
            if job.get("ciGraph").is_some() {
                let p = job["status"]["phase"].clone();
                job["ciGraph"] = json!({ "nodes": [{ "id": CONTAINER, "attr": { "ids": ids, "status": { "name": CONTAINER, "phase": p } } }] }).to_string().into();
            }
        }
        job
    };
    Some(match op {
        "listJobs" => {
            json!({ "data": { op: [release(ripple_job("job-1", phase(r, 0), false), r)] } })
        }
        "getJob" => {
            let p = phase(r, r.polls);
            r.polls += 1;
            if let Some(dir) = r.archive.as_ref().filter(|_| p != "RUNNING") {
                let file = dir.join("index.json");
                let mut v: Value =
                    serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
                if let Some(lanes) = v["lanes"].as_array_mut() {
                    lanes.retain(|l| l["id"]["name"] != "fix-cart");
                }
                fs::write(&file, v.to_string()).unwrap();
            }
            json!({ "data": { "getJob": release(ripple_job(vars["jobId"].as_str().unwrap_or("job-1"), p, true), r) } })
        }
        "simulateLane" => json!({ "data": { op: ripple_job("sim-1", "RUNNING", false) } }),
        "getComponentBuildSummary" => {
            json!({ "data": { op: { "id": "ci-scope/comp1@abc", "name": "comp1", "tasks": [{ "name": "TypeScript", "status": { "status": "FAILURE" } }, { "name": "JestTest", "status": { "status": "SUCCESS" } }] } } })
        }
        _ => return None,
    })
}

fn op_name(body: &Value) -> String {
    let q = body["query"].as_str().unwrap_or_default().trim_start();
    let rest = q
        .strip_prefix("query ")
        .or_else(|| q.strip_prefix("mutation "))
        .unwrap_or(q);
    rest.split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or_default()
        .to_string()
}

/// The hash of a lane (`scope/name`) in the scope directory `index`'s index.json.
fn lane_hash_in(index: Option<&std::path::Path>, lane: &str) -> Value {
    let (Some(dir), Some((_, name))) = (index, lane.split_once('/')) else {
        return Value::Null;
    };
    let v: Value = fs::read_to_string(dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["id"]["name"] == name)
        .map(|l| l["hash"].clone())
        .unwrap_or(Value::Null)
}

/// `index`: the remote scope directory, whose lane a new change request is bound to by hash (bit.cloud's
/// `sourceLaneHash`, set when it's created and never updated).
fn cloud_answer(
    crs: &Mutex<Vec<Value>>,
    op: &str,
    v: &Value,
    index: Option<&std::path::Path>,
) -> Value {
    let mut crs = crs.lock().unwrap();
    let find =
        |crs: &mut Vec<Value>, n: &Value| crs.iter().position(|c| c["changeRequestId"] == *n);
    match op {
        "listChangeRequests" => {
            let lanes: Vec<Value> = v["filters"]["source"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            json!({ "data": { op: crs.iter().filter(|c| lanes.contains(&c["source"]["laneId"])).cloned().collect::<Vec<_>>() } })
        }
        "createChangeRequest" => {
            let n = crs.len() as u64 + 1;
            let input = &v["changeReq"];
            let hash = lane_hash_in(index, input["sourceId"].as_str().unwrap_or_default());
            let cr = json!({ "id": format!("cr-{n}"), "changeRequestId": n, "slug": n.to_string(), "name": input["name"], "description": input["description"], "status": "OPEN", "source": { "laneId": input["sourceId"], "hash": hash } });
            crs.push(cr.clone());
            json!({ "data": { op: cr } })
        }
        "editChangeRequest" => match find(&mut crs, &v["changeRequestId"]) {
            Some(i) => {
                for k in ["name", "description"] {
                    if !v["editCr"][k].is_null() {
                        crs[i][k] = v["editCr"][k].clone();
                    }
                }
                json!({ "data": { op: crs[i].clone() } })
            }
            None => json!({ "errors": [{ "message": "change request not found" }] }),
        },
        "closeChangeRequest" | "openChangeRequest" => match find(&mut crs, &v["changeRequestId"]) {
            Some(i) => {
                let (from, to) = if op == "closeChangeRequest" {
                    ("OPEN", "CLOSED")
                } else {
                    ("CLOSED", "OPEN")
                };
                if crs[i]["status"] != from {
                    return json!({ "errors": [{ "message": "access denied" }] });
                }
                crs[i]["status"] = to.into();
                json!({ "data": { op: crs[i].clone() } })
            }
            None => json!({ "errors": [{ "message": "change request not found" }] }),
        },
        _ => json!({ "errors": [{ "message": format!("unexpected operation {op}") }] }),
    }
}

impl Cloud {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let ops = Arc::new(Mutex::new(Vec::new()));
        let crs = Arc::new(Mutex::new(Vec::new()));
        let ripple: Arc<Mutex<Option<Ripple>>> = Arc::new(Mutex::new(None));
        let lanes: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::new(Mutex::new(None));
        let fail_reads = Arc::new(Mutex::new(0usize));
        let (rec, state, ripple_state, lanes_state, failing) = (
            ops.clone(),
            crs.clone(),
            ripple.clone(),
            lanes.clone(),
            fail_reads.clone(),
        );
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
                let mut out = stream;
                // a build log: the container's lines as server-sent events
                if first
                    .split_whitespace()
                    .nth(1)
                    .is_some_and(|p| p.starts_with("/ripple-ci/api/job/log/"))
                {
                    let (log, fails) = ripple_state
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|r| (r.log.clone(), r.log_fails))
                        .unwrap_or_default();
                    if fails {
                        let _ = write!(out, "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 11\r\nconnection: close\r\n\r\nunavailable");
                        continue;
                    }
                    let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n");
                    for l in log {
                        let _ = write!(out, "data: {}\n\n", json!({ "message": l }));
                    }
                    continue;
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let name = op_name(&body);
                rec.lock().unwrap().push(Op {
                    name: name.clone(),
                    vars: body["variables"].clone(),
                    auth,
                });
                if matches!(name.as_str(), "listJobs" | "getJob" | "getJobBySlug") {
                    let mut left = failing.lock().unwrap();
                    if *left > 0 {
                        *left -= 1;
                        if *left % 2 == 1 {
                            drop(out);
                        } else {
                            let _ = write!(out, "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 11\r\nconnection: close\r\n\r\nbad gateway");
                        }
                        continue;
                    }
                }
                let index = lanes_state.lock().unwrap().clone();
                let resp = ripple_answer(&ripple_state, &name, &body["variables"])
                    .unwrap_or_else(|| {
                        cloud_answer(&state, &name, &body["variables"], index.as_deref())
                    })
                    .to_string();
                let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Cloud {
            url,
            ops,
            crs,
            ripple,
            lanes,
            fail_reads,
        }
    }

    /// New change requests are bound to their lane's hash in the scope directory `dir`, as bit.cloud binds them.
    fn bind_lanes_in(&self, dir: std::path::PathBuf) {
        *self.lanes.lock().unwrap() = Some(dir);
    }

    /// The lane's Ripple CI job from now on: its phases, poll by poll, and its build log.
    fn ripple(&self, phases: Vec<&'static str>, log: Vec<&'static str>) {
        *self.ripple.lock().unwrap() = Some(Ripple {
            phases,
            polls: 0,
            log: log.into_iter().map(String::from).collect(),
            log_fails: false,
            archive: None,
            release_ids: None,
        });
    }

    /// A release's Ripple CI job on main from now on: its phases, and the versions its CI graph built.
    fn ripple_release(&self, phases: Vec<&'static str>, ids: Vec<String>) {
        *self.ripple.lock().unwrap() = Some(Ripple {
            phases,
            polls: 0,
            log: Vec::new(),
            log_fails: false,
            archive: None,
            release_ids: Some(ids),
        });
    }

    /// The job's build log from now on (`None`: fetching it fails).
    fn ripple_log(&self, log: Option<Vec<String>>) {
        if let Some(r) = self.ripple.lock().unwrap().as_mut() {
            r.log_fails = log.is_none();
            r.log = log.unwrap_or_default();
        }
    }

    /// The lane `fix-cart` is archived from the remote scope directory `dir` as the job finishes.
    fn archive_on_finish(&self, dir: std::path::PathBuf) {
        if let Some(r) = self.ripple.lock().unwrap().as_mut() {
            r.archive = Some(dir);
        }
    }

    /// The next `n` Ripple CI reads fail in transit.
    fn fail_reads(&self, n: usize) {
        *self.fail_reads.lock().unwrap() = n;
    }

    fn ops(&self) -> Vec<Op> {
        self.ops.lock().unwrap().clone()
    }

    /// How many requests of an operation it got.
    fn count(&self, name: &str) -> usize {
        self.ops().iter().filter(|o| o.name == name).count()
    }

    fn crs(&self) -> Vec<Value> {
        self.crs.lock().unwrap().clone()
    }
}

/// GitHub's API on 127.0.0.1: every commit's pull requests are `pulls`.
fn github(pulls: Value) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let path = first
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            let body = if path.starts_with("/repos/acme/shop/commits/") && path.ends_with("/pulls")
            {
                pulls.to_string()
            } else {
                "[]".into()
            };
            let mut out = stream;
            let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    url
}

/// `bitx ci run <args>` as a GitHub Actions job for `event` with `payload`, against the mocks.
fn ci_run_with(
    h: &Helper,
    cloud: &Cloud,
    gh: Option<&str>,
    event: Option<(&str, Value)>,
    args: &str,
    env: &[(&str, &str)],
) -> Run {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(["ci", "run"])
        .args(with_change_request(args))
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BIT_CONFIG_SYMPHONY_URL", &cloud.url)
        .env("BIT_CONFIG_USER_TOKEN", "fake-token")
        .env_remove("BIT_CLOUD_TOKEN")
        .env_remove("BIT_CLOUD_ID_TOKEN")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .env_remove("BIT_CONFIG_CLOUD_DOMAIN")
        .env_remove("BITX_CR_GIT_SOURCE")
        .env_remove("CIRCLE_BRANCH")
        .env_remove("BITX_DEBUG");
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    if let Some((name, payload)) = event {
        let file = h.root.join(format!(
            "event-{}.json",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&file, payload.to_string()).unwrap();
        c.env("GITHUB_ACTIONS", "true")
            .env("GITHUB_EVENT_NAME", name)
            .env("GITHUB_EVENT_PATH", &file)
            .env("GITHUB_REPOSITORY", "acme/shop");
    }
    if let Some(api) = gh {
        c.env("GITHUB_API_URL", api)
            .env("GITHUB_TOKEN", "not-a-real-token");
    }
    c.envs(env.iter().copied());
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

fn ci_run(h: &Helper, cloud: &Cloud, event: &str, payload: Value, args: &str) -> String {
    let r = ci_run_with(h, cloud, None, Some((event, payload)), args, &[]);
    assert!(r.ok, "bitx ci run {args} ({event}) failed:\n{}", r.out);
    r.out
}

fn push(branch: &str) -> Value {
    json!({ "ref": format!("refs/heads/{branch}"), "repository": { "default_branch": "main", "full_name": "acme/shop" } })
}

fn pull_request(h: &Helper, action: &str, merged: bool, title: &str) -> Value {
    let head = git(h, &["rev-parse", "HEAD"]);
    json!({
        "action": action,
        "repository": { "default_branch": "main" },
        "pull_request": { "number": 7, "title": title, "body": "Fixes the cart total.", "html_url": "https://github.com/acme/shop/pull/7", "merged": merged, "head": { "ref": "fix/cart", "sha": head }, "base": { "ref": "main" } }
    })
}

/// A tagged workspace on the branch `fix/cart` with one commit changing comp1.
fn on_branch() -> Helper {
    let h = repo(true);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    change(&h, "cart");
    git(&h, &["commit", "-q", "-am", "fix: the cart total"]);
    h
}

// ---------------------------------------------------------------- events

/// A pull request's API changes are what it changes compared with where it branched from its base - not with the
/// components' last versions (main may have moved since they were tagged).
#[test]
fn pull_request_api_changes_are_measured_from_its_base_branch() {
    let h = repo(true);
    // main moves on after the tag: comp1 gets an API of two functions
    h.write(
        "comp1/index.js",
        "export function total() { return 1; }\nexport function legacy() { return 2; }\n",
    );
    git(&h, &["commit", "-q", "-am", "comp1: total and legacy"]);
    git(&h, &["push", "-q", "origin", "main"]);
    // the pull request removes one
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("comp1/index.js", "export function total() { return 1; }\n");
    git(&h, &["commit", "-q", "-am", "fix: drop legacy"]);
    let base = git(&h, &["rev-parse", "--short=7", "main"]);
    let cloud = Cloud::start();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Drop legacy"),
        "--no-verify --json",
    );
    let v: Value = serde_json::Deserializer::from_str(&out)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["apiBase"], format!("main @ {base}"), "{v}");
    let api = v["api"].as_array().unwrap_or_else(|| panic!("no api: {v}"));
    assert_eq!(api.len(), 1, "only comp1's API changed since main: {v}");
    assert!(api[0]["id"].as_str().unwrap().ends_with("comp1"), "{v}");
    // against its last version (CommonJS, no named exports) both would be new; against main, one is gone
    assert_eq!(api[0]["bump"], "major", "{v}");
    assert!(
        api[0]["summary"].as_str().unwrap().contains("`legacy`"),
        "{v}"
    );
}

#[test]
fn push_to_a_branch_verifies_and_keeps_one_lane_with_its_history() {
    let h = on_branch();
    h.bit("install");
    let cloud = Cloud::start();
    let out = ci_run(&h, &cloud, "push", push("fix/cart"), "");
    assert!(
        out.contains("push → lane") && out.contains("verified"),
        "{out}"
    );
    assert!(out.contains("snapped 1 component"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
    assert!(
        cloud.ops().is_empty(),
        "a push opens no change request: {:?}",
        cloud.ops()
    );
    // the next push reuses the lane: its history grows
    change(&h, "again");
    git(&h, &["commit", "-q", "-am", "fix: again"]);
    let out = ci_run(&h, &cloud, "push", push("fix/cart"), "--no-verify");
    assert!(
        out.contains("reusing it") && out.contains("snapped 1 component"),
        "{out}"
    );
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
    h.bit("lane import ci-scope/fix-cart");
    let log = h.bit("log ci-scope/comp1");
    assert!(
        log.contains("fix: the cart total") && log.contains("fix: again"),
        "{log}"
    );
}

#[test]
fn without_change_request_a_pull_request_exports_its_lane_and_touches_no_change_request() {
    let h = on_branch();
    let cloud = Cloud::start();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify --plain",
    );
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
    assert!(cloud.crs().is_empty(), "{out}");
    assert!(
        cloud
            .ops()
            .iter()
            .all(|o| !o.name.contains("ChangeRequest")),
        "{:?}",
        cloud
            .ops()
            .iter()
            .map(|o| o.name.clone())
            .collect::<Vec<_>>()
    );
    // a pull request's edit has nothing to do without change requests
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "edited", false, "Cart fix, renamed"),
        "--plain",
    );
    assert!(out.contains("change requests are off"), "{out}");
    assert!(cloud
        .ops()
        .iter()
        .all(|o| !o.name.contains("ChangeRequest")));
}

#[test]
fn pull_request_opens_then_updates_its_change_request_and_reruns_create_nothing() {
    let h = on_branch();
    let cloud = Cloud::start();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify",
    );
    assert!(out.contains("change request #1 created"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
    let crs = cloud.crs();
    assert_eq!(crs.len(), 1);
    assert_eq!(crs[0]["name"], "Cart fix");
    assert_eq!(crs[0]["source"]["laneId"], "ci-scope/fix-cart");
    let desc = crs[0]["description"].as_str().unwrap();
    assert!(
        desc.starts_with("Fixes the cart total.")
            && desc.contains("[#7](https://github.com/acme/shop/pull/7)"),
        "{desc}"
    );
    assert!(cloud.ops().iter().all(|o| o.auth == "Bearer fake-token"));
    // no gitSource unless BITX_CR_GIT_SOURCE=1: bit.cloud's schema doesn't have it yet
    let create = cloud
        .ops()
        .into_iter()
        .find(|o| o.name == "createChangeRequest")
        .unwrap();
    assert!(
        create.vars["changeReq"].get("gitSource").is_none()
            && create.vars["changeReq"].get("createdVia").is_none(),
        "{:?}",
        create.vars
    );

    // the same event again: nothing new
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify --json",
    );
    // stdout's JSON document comes first (the run's own output went to stderr)
    let v: Value = serde_json::Deserializer::from_str(&out)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["command"], "ci run");
    assert_eq!(v["event"], "pull_request.opened");
    assert_eq!(v["changeRequest"]["result"], "unchanged", "{v}");
    assert_eq!(cloud.count("createChangeRequest"), 1);
    assert_eq!(cloud.count("editChangeRequest"), 0);

    // a later push to the pull request, retitled: the lane gets the snap, the change request the title
    change(&h, "more");
    git(&h, &["commit", "-q", "-am", "fix: more"]);
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "synchronize", false, "Cart total fix"),
        "--no-verify",
    );
    assert!(
        out.contains("change request #1 updated") && out.contains("snapped 1 component"),
        "{out}"
    );
    assert_eq!(cloud.count("createChangeRequest"), 1);
    assert_eq!(cloud.crs()[0]["name"], "Cart total fix");
}

#[test]
fn git_source_is_sent_behind_its_switch() {
    let h = on_branch();
    let cloud = Cloud::start();
    let r = ci_run_with(
        &h,
        &cloud,
        None,
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--no-verify",
        &[("BITX_CR_GIT_SOURCE", "1")],
    );
    assert!(r.ok, "{}", r.out);
    let create = cloud
        .ops()
        .into_iter()
        .find(|o| o.name == "createChangeRequest")
        .unwrap();
    assert_eq!(create.vars["changeReq"]["createdVia"], "git");
    assert_eq!(
        create.vars["changeReq"]["gitSource"],
        json!({ "provider": "github", "repo": "acme/shop", "prNumber": 7, "prUrl": "https://github.com/acme/shop/pull/7", "branch": "fix/cart", "baseBranch": "main" })
    );
}

#[test]
fn pull_request_closed_unmerged_closes_the_change_request_and_archives_the_lane() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify",
    );
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "closed", false, "Cart fix"),
        "",
    );
    assert!(
        out.contains("change request #1 closed") && out.contains("archived"),
        "{out}"
    );
    assert_eq!(cloud.crs()[0]["status"], "CLOSED");
    assert!(remote_lanes(&h).is_empty(), "{out}");
    // a rerun: already closed, the lane already gone
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "closed", false, "Cart fix"),
        "",
    );
    assert!(out.contains("already closed") && out.contains("no lane 'ci-scope/fix-cart' on the remote (the branch never snapped one, or it's archived already)"), "{out}");
    assert_eq!(cloud.count("closeChangeRequest"), 1);
}

#[test]
fn pull_request_closed_merged_leaves_it_to_the_push() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify",
    );
    let before = cloud.ops().len();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "closed", true, "Cart fix"),
        "",
    );
    assert!(
        out.contains("nothing to do") && out.contains("the push to main releases it"),
        "{out}"
    );
    assert!(out.contains("status      no-action"), "{out}");
    assert_eq!(cloud.ops().len(), before, "{:?}", cloud.ops());
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
}

#[test]
fn a_direct_push_to_the_default_branch_merges_without_a_pull_request() {
    // no pull request: no "merged PR", and no lane to clean up is expected, not a warning
    let h = repo(true);
    change(&h, "direct");
    git(&h, &["commit", "-q", "-am", "fix: straight to main"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("tagged 1 component") && r.out.contains("pushed to main"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("merged PR"), "{}", r.out);
    assert!(
        r.out.contains("no pull request lane to archive")
            && !r.out.contains("unable to detect the source branch"),
        "{}",
        r.out
    );
}

#[test]
fn push_to_the_default_branch_merges_and_closes_the_change_request_as_merged_once() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify",
    );
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #7 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let gh = github(
        json!([{ "number": 7, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix/cart" }, "base": { "ref": "main" } }]),
    );
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let sha_env = [("GITHUB_SHA", sha.as_str())];
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &sha_env,
    );
    assert!(r.ok, "{}", r.out);
    let out = r.out;
    assert!(
        out.contains("push → merge") && out.contains("tagged 1 component"),
        "{out}"
    );
    assert!(out.contains("merged PR #7"), "{out}");
    assert!(out.contains("change request #1 closed as merged"), "{out}");
    assert!(
        out.contains("archived") && remote_lanes(&h).is_empty(),
        "{out}"
    );
    let cr = &cloud.crs()[0];
    assert_eq!(cr["status"], "CLOSED");
    let desc = cr["description"].as_str().unwrap();
    assert!(
        desc.contains("Merged in git (pull request #7")
            && desc.contains("released by `bitx ci merge`: ci-scope/comp1@0.0.2"),
        "{desc}"
    );
    assert!(h.bitmap().to_string().contains("0.0.2"));

    // the same push again: nothing tagged twice, the change request not marked twice
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &sha_env,
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("no components to tag") && r.out.contains("already closed"),
        "{}",
        r.out
    );
    assert!(!h.bitmap().to_string().contains("0.0.3"), "{}", h.bitmap());
    assert_eq!(cloud.count("closeChangeRequest"), 1);
    assert_eq!(cloud.count("editChangeRequest"), 1);
}

/// The merge run's bump keywords are its merged commits', read before it pulls: main moving on meanwhile (another
/// merge, a commit-back) doesn't lose them, and a merge whose own run never ran (GitHub cancels a pending run when
/// a newer one queues) has its keyword released by the next run.
#[test]
fn the_merge_reads_the_bump_keywords_of_every_commit_it_releases() {
    let h = repo(true);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    let merge = |h: &Helper| {
        let sha = git(h, &["rev-parse", "HEAD"]);
        // (a CI that sets the git author: the commit-back is told by its content, not by bitx's bot author)
        let r = ci_run_with(
            h,
            &cloud,
            Some(&gh),
            Some(("push", push("main"))),
            "",
            &[
                ("GITHUB_SHA", sha.as_str()),
                ("GIT_AUTHOR_EMAIL", "ci@example.com"),
                ("GIT_COMMITTER_EMAIL", "ci@example.com"),
            ],
        );
        assert!(r.ok, "{}", r.out);
        r.out
    };
    // a first release: its commit-back marks where the next run starts
    let f = "comp2/index.js";
    h.write(f, &format!("{}\n// first\n", h.read(f)));
    git(&h, &["commit", "-q", "-am", "first"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = merge(&h);
    assert!(
        out.contains("tagged 2 components") && out.contains("pushed to main"),
        "{out}"
    );
    // a merge asking for a minor whose run never ran, then a plain one
    change(&h, "minor");
    git(
        &h,
        &[
            "commit",
            "-q",
            "-am",
            "feat: the minor one\n\nBIT-BUMP-MINOR",
        ],
    );
    let minor = git(&h, &["rev-parse", "--short=7", "HEAD"]);
    h.write(f, &format!("{}\n// plain\n", h.read(f)));
    git(&h, &["commit", "-q", "-am", "fix: a plain one"]);
    git(&h, &["push", "-q", "origin", "main"]);
    // main moves on before this run pulls: another commit lands
    let other = h.root.join("other");
    let origin = h.root.join("origin.git");
    let run_git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(
        &h.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    fs::write(other.join("NOTES.md"), "notes\n").unwrap();
    run_git(&other, &["add", "NOTES.md"]);
    run_git(&other, &["commit", "-q", "-m", "docs: notes"]);
    run_git(&other, &["push", "-q", "origin", "main"]);
    let out = merge(&h);
    assert!(out.contains(&format!("found BIT-BUMP-MINOR keyword in commit message {minor} (merged earlier; released by this run)")), "{out}");
    assert!(out.contains("auto-detected version bump: minor"), "{out}");
    let bm = h.bitmap().to_string();
    assert!(bm.contains("0.1.0"), "minor releases: {bm}");
    // the next run with nothing new merged: the minor isn't applied again
    let out = merge(&h);
    assert!(
        out.contains("no components to tag") || out.contains("nothing to tag"),
        "{out}"
    );
}

/// Merges racing each other: GitHub runs the first merge's run while the next two land (and cancels the middle one's
/// pending run). The first run's pull brings them in and releases them all, so it reads their bump keywords too; the
/// last merge's run then finds them released by the commit-back and applies nothing again. A merge landing while a
/// run releases (after its pull) goes under that run's commit-back: the commit-back says what it released up to, and
/// the next run releases the late merge with its keyword.
#[test]
fn racing_merges_release_each_bump_keyword_once() {
    let h = repo(true);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    let origin = h.root.join("origin.git");
    let other = h.root.join("other");
    let run_git = |dir: &std::path::Path, args: &[&str]| -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let append = |dir: &std::path::Path, f: &str, text: &str| {
        let p = dir.join(f);
        let s = fs::read_to_string(&p).unwrap();
        fs::write(&p, format!("{s}\n// {text}\n")).unwrap();
    };
    // the run of the commit checked out (a CI job checks out its push's commit)
    let merge_at = |h: &Helper, sha: &str| {
        git(h, &["reset", "-q", "--hard", sha]);
        let r = ci_run_with(
            h,
            &cloud,
            Some(&gh),
            Some(("push", push("main"))),
            "",
            &[
                ("GITHUB_SHA", sha),
                ("GIT_AUTHOR_EMAIL", "ci@example.com"),
                ("GIT_COMMITTER_EMAIL", "ci@example.com"),
            ],
        );
        assert!(r.ok, "{}", r.out);
        r.out
    };
    let version = |h: &Helper, name: &str| -> String {
        let bm = h.bitmap();
        let (_, e) = bm
            .as_object()
            .unwrap()
            .iter()
            .find(|(k, _)| k.ends_with(&format!("/{name}")) || k.as_str() == name)
            .unwrap_or_else(|| panic!("{bm}"));
        e["version"].as_str().unwrap_or_default().to_string()
    };
    // a first release: its commit-back marks where the next run starts
    append(&h.ws, "comp2/index.js", "first");
    git(&h, &["commit", "-q", "-am", "first"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let head = git(&h, &["rev-parse", "HEAD"]);
    let out = merge_at(&h, &head);
    assert!(out.contains("pushed to main"), "{out}");
    let (c1, c2) = (version(&h, "comp1"), version(&h, "comp2"));
    assert!(
        c1.starts_with("0.0.") && c2.starts_with("0.0."),
        "{}",
        h.bitmap()
    );

    // three merges within seconds: #25 (plain), #26 (BIT-BUMP-MINOR), #27 (plain)
    append(&h.ws, "comp2/index.js", "#25");
    git(
        &h,
        &["commit", "-q", "-am", "Merge pull request #25 from acme/a"],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let first = git(&h, &["rev-parse", "HEAD"]);
    run_git(
        &h.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    append(&other, "comp1/index.js", "#26");
    run_git(
        &other,
        &[
            "commit",
            "-q",
            "-am",
            "Merge pull request #26 from acme/b\n\nBIT-BUMP-MINOR",
        ],
    );
    let minor = run_git(&other, &["rev-parse", "HEAD"]);
    append(&other, "comp2/index.js", "#27");
    run_git(
        &other,
        &["commit", "-q", "-am", "Merge pull request #27 from acme/c"],
    );
    let last = run_git(&other, &["rev-parse", "HEAD"]);
    run_git(&other, &["push", "-q", "origin", "main"]);

    // #25's run: its pull brings #26 and #27, released here - #26's keyword with them, for what #26 changed (comp1):
    // comp2, changed by #25 and #27, bumps as without it
    let out = merge_at(&h, &first);
    assert!(out.contains(&format!("found BIT-BUMP-MINOR keyword in commit message {} (merged since; released by this run)", &minor[..7])), "{out}");
    assert!(
        out.contains(&format!("auto-detected version bump: minor for {R}/comp1 "))
            && out.contains("pushed to main"),
        "{out}"
    );
    let c2_next = format!(
        "0.0.{}",
        c2.trim_start_matches("0.0.").parse::<u32>().unwrap() + 1
    );
    assert_eq!(
        (version(&h, "comp1"), version(&h, "comp2")),
        ("0.1.0".to_string(), c2_next.clone()),
        "{out}"
    );
    // the version message has each merge it released
    let log = h.bit(&format!("log {R}/comp1"));
    assert!(
        log.contains("Merge pull request #26") && log.contains("Merge pull request #25"),
        "{log}"
    );

    // #27's run (#26's was cancelled): released already - no keyword applied again, nothing tagged
    let out = merge_at(&h, &last);
    assert!(!out.contains("BIT-BUMP-MINOR"), "{out}");
    assert!(out.contains("no components to tag"), "{out}");
    assert_eq!(version(&h, "comp2"), c2_next);

    // a merge landing while a run releases: pushed from the commit-back message script (after the run's pull)
    let script = h.root.join("late-merge.sh");
    let marker = h.root.join("late-merge.done");
    fs::write(&script, format!(
        "#!/bin/sh\nif [ ! -f '{m}' ]; then\n  touch '{m}'\n  cd '{o}' && git pull -q origin main >/dev/null 2>&1 && printf '\\n// late\\n' >> comp1/index.js && git -c user.name=dev -c user.email=dev@example.com commit -q -am 'Merge pull request #29 from acme/late' -m 'BIT-BUMP-MINOR' >/dev/null 2>&1 && git push -q origin main >/dev/null 2>&1\nfi\necho 'chore: update .bitmap and lockfiles as needed [skip ci]'\n",
        m = shell_path(&marker), o = shell_path(&other)
    )).unwrap();
    git(&h, &["pull", "-q", "--rebase", "origin", "main"]);
    let ws = h.read("workspace.jsonc");
    h.write(
        "workspace.jsonc",
        &ws.replacen(
            "{",
            &format!(
                "{{\n  \"teambit.git/ci\": {{ \"commitMessageScript\": \"sh {}\" }},",
                shell_path(&script)
            ),
            1,
        ),
    );
    append(&h.ws, "comp2/index.js", "#28");
    git(
        &h,
        &["commit", "-q", "-am", "Merge pull request #28 from acme/d"],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let d = git(&h, &["rev-parse", "HEAD"]);
    let out = merge_at(&h, &d);
    assert!(marker.exists(), "the script ran: {out}");
    assert!(
        out.contains("moved while this run released") && out.contains("pushed to main"),
        "{out}"
    );
    assert!(
        !out.contains("BIT-BUMP-MINOR"),
        "#29 isn't released by #28's run: {out}"
    );
    assert_eq!(
        version(&h, "comp2"),
        format!(
            "0.0.{}",
            c2.trim_start_matches("0.0.").parse::<u32>().unwrap() + 2
        ),
        "{out}"
    );
    let late = run_git(&other, &["rev-parse", "HEAD"]);
    let back = git(&h, &["log", "-1", "--format=%B", "origin/main"]);
    assert!(
        back.contains("[skip ci]") && back.contains(&format!("Bitx-Released: {d}")),
        "{back}"
    );
    // #29's run: the commit-back is on top of it, but didn't release it - its keyword applies
    let out = merge_at(&h, &late);
    assert!(
        out.contains("found BIT-BUMP-MINOR keyword in commit message")
            && out.contains("auto-detected version bump: minor"),
        "{out}"
    );
    assert_eq!(version(&h, "comp1"), "0.2.0", "{out}");
    // and once: a rerun releases nothing
    let head = git(&h, &["rev-parse", "HEAD"]);
    let out = merge_at(&h, &head);
    assert!(
        !out.contains("BIT-BUMP-MINOR") && out.contains("no components to tag"),
        "{out}"
    );
}

/// A merge that changes no component (a README) tags nothing and writes no commit-back: its bump keyword applies to
/// nothing - not to the next merge's components, which its run reads with it.
#[test]
fn a_keyword_of_a_merge_that_tags_nothing_doesnt_carry_over() {
    let h = repo(true);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    let merge = |h: &Helper| {
        let sha = git(h, &["rev-parse", "HEAD"]);
        let r = ci_run_with(
            h,
            &cloud,
            Some(&gh),
            Some(("push", push("main"))),
            "",
            &[("GITHUB_SHA", sha.as_str())],
        );
        assert!(r.ok, "{}", r.out);
        r.out
    };
    let version = |h: &Helper, name: &str| -> String {
        let bm = h.bitmap();
        let (_, e) = bm
            .as_object()
            .unwrap()
            .iter()
            .find(|(k, _)| k.ends_with(&format!("/{name}")) || k.as_str() == name)
            .unwrap_or_else(|| panic!("{bm}"));
        e["version"].as_str().unwrap_or_default().to_string()
    };
    // a first release: its commit-back marks where the next run starts
    change(&h, "first");
    git(&h, &["commit", "-q", "-am", "first"]);
    git(&h, &["push", "-q", "origin", "main"]);
    assert!(merge(&h).contains("pushed to main"));
    let before = version(&h, "comp1");
    // a README-only merge asking for a minor: nothing to tag
    h.write("README.md", "# how releases happen\n");
    git(&h, &["add", "README.md"]);
    git(
        &h,
        &[
            "commit",
            "-q",
            "-m",
            "Merge pull request #57 from acme/readme\n\nreadme: how releases happen BIT-BUMP-MINOR",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let out = merge(&h);
    assert!(
        out.contains("no components to tag")
            && out.contains("its merge changes none of the components this run tags"),
        "{out}"
    );
    // the next, plain merge: a patch, not the README's minor
    change(&h, "a comment");
    git(
        &h,
        &[
            "commit",
            "-q",
            "-am",
            "Merge pull request #58 from acme/comment",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let out = merge(&h);
    assert!(!out.contains("auto-detected version bump: minor"), "{out}");
    let n: u32 = before.rsplit('.').next().unwrap().parse().unwrap();
    let (major_minor, _) = before.rsplit_once('.').unwrap();
    assert_eq!(
        version(&h, "comp1"),
        format!("{major_minor}.{}", n + 1),
        "a patch:\n{out}"
    );
    // its version message is #58's: not the README merge's, which released nothing
    let log = h.bit(&format!("log {R}/comp1"));
    assert!(
        log.contains("Merge pull request #58")
            && !log.contains("#57")
            && !log.contains("how releases happen"),
        "{log}"
    );
}

/// Two pull requests merged together: the first merge's run releases both (the second's run is cancelled, or finds
/// nothing), and archives both lanes - not only its own merge's.
#[test]
fn a_merge_run_archives_the_lane_of_every_merge_it_releases() {
    let h = repo(true);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    for (branch, file) in [
        ("feat/one", "comp1/index.js"),
        ("feat/two", "comp2/index.js"),
    ] {
        git(&h, &["checkout", "-q", "main"]);
        git(&h, &["checkout", "-q", "-b", branch]);
        h.write(file, &format!("{}\n// {branch}\n", h.read(file)));
        git(&h, &["commit", "-q", "-am", &format!("feat: {branch}")]);
        h.bit("ci pr");
    }
    let mut lanes = remote_lanes(&h);
    lanes.sort();
    assert_eq!(lanes, vec!["feat-one", "feat-two"]);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feat/one",
            "-m",
            "Merge pull request #1 from acme/feat/one",
        ],
    );
    let first = git(&h, &["rev-parse", "HEAD"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feat/two",
            "-m",
            "Merge pull request #2 from acme/feat/two",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    git(&h, &["reset", "-q", "--hard", &first]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", first.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("tagged 2 components"), "{}", r.out);
    assert!(
        r.out
            .contains("merged feat/two too: archiving its lane ci-scope/feat-two"),
        "{}",
        r.out
    );
    assert!(
        remote_lanes(&h).is_empty(),
        "both lanes archived: {}",
        r.out
    );
}

/// A pull request squashed from one commit keeps the commit's message, not the pull request's title: a bump keyword in
/// the title is read from the merged pull request.
#[test]
fn a_bump_keyword_in_the_squashed_pull_requests_title_counts() {
    let h = repo(true);
    let cloud = Cloud::start();
    change(&h, "squashed");
    git(&h, &["commit", "-q", "-am", "fix: the one commit"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let gh = github(
        json!([{ "number": 30, "merged_at": "2026-12-01T00:00:00Z", "merge_commit_sha": sha, "title": "feat: a bigger change BIT-BUMP-MINOR", "head": { "ref": "feat/bigger" }, "base": { "ref": "main" } }]),
    );
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("found BIT-BUMP-MINOR keyword in commit message")
            && r.out.contains("auto-detected version bump: minor"),
        "{}",
        r.out
    );
    assert!(h.bitmap().to_string().contains("0.1.0"), "{}", h.bitmap());
}

/// The merged branch's deletion often archives its lane before the merge run gets to it: gone is what the cleanup
/// wants - not an error, and nothing to say on every merge.
#[test]
fn a_merge_whose_lane_the_branch_deletion_archived_first_says_nothing_of_it() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(&h, &cloud, "push", push("fix/cart"), "--no-verify");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
    fresh_checkout(&h);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #7 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    ci_run(
        &h,
        &cloud,
        "delete",
        json!({ "ref": "fix/cart", "ref_type": "branch", "repository": { "default_branch": "main" } }),
        "",
    );
    assert!(remote_lanes(&h).is_empty());
    let gh = github(
        json!([{ "number": 7, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix/cart" }, "base": { "ref": "main" } }]),
    );
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("tagged 1 component"), "{}", r.out);
    assert!(
        !r.out.contains("nothing to archive") && !r.out.contains("attempting to archive"),
        "{}",
        r.out
    );
    assert!(
        !r.out.contains("error archiving") && !r.out.contains("✖"),
        "{}",
        r.out
    );
    // the source branch's lane note says what became of it
    assert!(r.out.contains("source branch fix/cart: its lane ci-scope/fix-cart was never created, or the branch's deletion archived it already"), "{}", r.out);
    assert!(!r.out.contains("is archived"), "{}", r.out);
}

/// A merged branch that never got a lane (no CI run snapped it): the cleanup doesn't say its lane is archived.
#[test]
fn a_merge_of_a_branch_that_never_got_a_lane_says_so() {
    let h = on_branch();
    let cloud = Cloud::start();
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #7 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let gh = github(
        json!([{ "number": 7, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix/cart" }, "base": { "ref": "main" } }]),
    );
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "--no-verify",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("source branch fix/cart: its lane ci-scope/fix-cart was never created"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("is archived"), "{}", r.out);
}

#[test]
fn delete_event_deletes_the_branch_lane() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(&h, &cloud, "push", push("fix/cart"), "--no-verify");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
    let out = ci_run(
        &h,
        &cloud,
        "delete",
        json!({ "ref": "fix/cart", "ref_type": "branch", "repository": { "default_branch": "main" } }),
        "",
    );
    assert!(
        out.contains("delete → delete lane") && out.contains("archived"),
        "{out}"
    );
    assert!(remote_lanes(&h).is_empty());
    // a tag's deletion: nothing
    let out = ci_run(
        &h,
        &cloud,
        "delete",
        json!({ "ref": "v1", "ref_type": "tag" }),
        "",
    );
    assert!(out.contains("nothing to do"), "{out}");
}

#[test]
fn other_events_do_nothing_and_no_ci_event_fails() {
    let h = on_branch();
    let cloud = Cloud::start();
    let out = ci_run(&h, &cloud, "workflow_dispatch", json!({}), "");
    assert!(
        out.contains("the \"workflow_dispatch\" event has no Bit action")
            && out.contains("bitx ci pr"),
        "{out}"
    );
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "labeled", false, "x"),
        "",
    );
    assert!(out.contains("pull request action \"labeled\""), "{out}");
    let r = ci_run_with(&h, &cloud, None, None, "", &[]);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("found no CI event")
            && r.out.contains("bitx ci verify")
            && r.out.contains("bitx ci merge"),
        "{}",
        r.out
    );
    assert!(remote_lanes(&h).is_empty() && cloud.ops().is_empty());
}

#[test]
fn dry_run_exports_nothing_and_opens_no_change_request() {
    let h = on_branch();
    let cloud = Cloud::start();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify --dry-run",
    );
    assert!(out.contains("dry-run"), "{out}");
    assert!(
        remote_lanes(&h).is_empty() && cloud.ops().is_empty(),
        "{out}"
    );
    // (tracked files: the run's install writes the bit.lock this fixture never committed - its packages, as any install)
    assert_eq!(
        git(&h, &["status", "--porcelain", "--untracked-files=no"]),
        "",
        "a dry run writes nothing:\n{out}"
    );
}

#[test]
fn ci_pr_change_request_flag_opens_one_from_the_commit() {
    let h = on_branch();
    let cloud = Cloud::start();
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(["ci", "pr", "--change-request"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BIT_CONFIG_SYMPHONY_URL", &cloud.url)
        .env("BIT_CONFIG_USER_TOKEN", "fake-token")
        .env_remove("BIT_CLOUD_TOKEN")
        .env_remove("BIT_CLOUD_ID_TOKEN")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .env_remove("BITX_CR_GIT_SOURCE");
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    let out = c.output().unwrap();
    let text = strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(out.status.success(), "{text}");
    assert!(text.contains("change request #1 created"), "{text}");
    assert_eq!(cloud.crs()[0]["name"], "fix: the cart total");
    // without the flag: no change request
    change(&h, "plain");
    git(&h, &["commit", "-q", "-am", "plain"]);
    h.bit("ci pr");
    assert_eq!(
        cloud.count("createChangeRequest") + cloud.count("editChangeRequest"),
        1
    );
}

#[test]
fn a_fresh_ci_checkout_builds_on_the_branch_lane_of_new_components() {
    // CI's checkout of the branch: new components in git's .bitmap (ci pr doesn't commit it), a lane on the remote
    let h = repo(false);
    git(&h, &["checkout", "-q", "-b", "feature/new"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    let fresh = h.root.join("fresh");
    assert!(Command::new(posix_tool("cp"))
        .arg("-R")
        .arg(&h.ws)
        .arg(&fresh)
        .status()
        .unwrap()
        .success());
    let cloud = Cloud::start();
    ci_run(&h, &cloud, "push", push("feature/new"), "--no-verify");
    // the next push's job starts from that checkout again
    fs::rename(&h.ws, h.root.join("first-job")).unwrap();
    fs::rename(&fresh, &h.ws).unwrap();
    change(&h, "two");
    git(&h, &["commit", "-q", "-am", "two"]);
    let out = ci_run(&h, &cloud, "push", push("feature/new"), "--no-verify");
    assert!(
        out.contains("reusing it") && out.contains("status      success"),
        "{out}"
    );
    assert_eq!(remote_lanes(&h), vec!["feature-new"]);
}

/// Two pull requests cut from the same main: A (comp2) merges and is released; B (comp1), behind main now, pushes
/// again onto its existing lane. B's lane gets only B's change: comp2 isn't snapped with B's older copy of it (a
/// revert of A's merged change), and comp1's snap builds on the lane's head as before.
#[test]
fn a_branch_behind_main_snaps_only_its_own_changes_on_its_lane() {
    let h = repo(true);
    let cloud = Cloud::start();
    let gh = github(json!([]));
    // B: cut from main, its lane created
    git(&h, &["checkout", "-q", "-b", "fix/b"]);
    change(&h, "b one");
    git(&h, &["commit", "-q", "-am", "b: one"]);
    let out = ci_run(&h, &cloud, "push", push("fix/b"), "--no-verify");
    assert!(out.contains("snapped 1 component"), "{out}");
    // A: merged into main and released there - comp2 0.0.2 (comp1 0.0.2 as its dependent)
    fresh_checkout(&h);
    git(&h, &["checkout", "-q", "main"]);
    let f = "comp2/index.js";
    h.write(f, &format!("{}\n// a: merged\n", h.read(f)));
    git(&h, &["commit", "-q", "-am", "a: comp2"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok && r.out.contains("tagged 2 components"), "{}", r.out);
    let comp2_main = main_head(&h, "comp2");
    // B pushes again, its branch still on the old main
    git(&h, &["checkout", "-q", "fix/b"]);
    fresh_checkout(&h);
    change(&h, "b two");
    git(&h, &["commit", "-q", "-am", "b: two"]);
    let index = remote_index(&h);
    let lane_hash = index["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"]["name"] == "fix-b")
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let before: Vec<String> = remote_object(&h, &lane_hash)["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["head"].as_str().unwrap().to_string())
        .collect();
    let out = ci_run(&h, &cloud, "push", push("fix/b"), "--no-verify");
    assert!(
        out.contains("reusing it") && out.contains("snapped 1 component"),
        "{out}"
    );
    let index = remote_index(&h);
    let lane_hash = index["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"]["name"] == "fix-b")
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let lane = remote_object(&h, &lane_hash);
    let heads: std::collections::BTreeMap<String, String> = lane["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"]["name"].as_str().unwrap().to_string(),
                c["head"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        heads.keys().collect::<Vec<_>>(),
        ["comp1"],
        "only B's component is on its lane: {out}"
    );
    assert_eq!(
        parents(&h, &heads["comp1"]),
        before,
        "comp1's snap builds on the lane's head: {out}"
    );
    // main's release of comp2 is untouched
    assert_eq!(main_head(&h, "comp2"), comp2_main);
}

// ---------------------------------------------------------------- the lane mirrors the branch through its life

/// A fresh CI checkout of the branch's head: the files as committed (a run leaves `.bitmap` at the lane's versions,
/// which CI never commits).
fn fresh_checkout(h: &Helper) {
    git(h, &["reset", "-q", "--hard"]);
    git(h, &["clean", "-fdq"]);
}

/// An object of the remote scope directory, as JSON.
fn remote_object(h: &Helper, hash: &str) -> Value {
    let p = h
        .root
        .join(R)
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..]);
    let bytes = fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let mut plain = Vec::new();
    flate2::read::ZlibDecoder::new(&bytes[..])
        .read_to_end(&mut plain)
        .unwrap();
    let nul = plain.iter().position(|b| *b == 0).unwrap();
    serde_json::from_slice(&plain[nul + 1..]).unwrap()
}

fn remote_index(h: &Helper) -> Value {
    serde_json::from_str(&fs::read_to_string(h.root.join(R).join("index.json")).unwrap()).unwrap()
}

/// The remote lane `fix-cart`: its object's hash and its heads by component name.
fn remote_lane(h: &Helper) -> Option<(String, std::collections::BTreeMap<String, String>)> {
    let index = remote_index(h);
    let hash = index["lanes"]
        .as_array()?
        .iter()
        .find(|l| l["id"]["name"] == "fix-cart")?["hash"]
        .as_str()?
        .to_string();
    let heads = remote_object(h, &hash)["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"]["name"].as_str().unwrap().to_string(),
                c["head"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    Some((hash, heads))
}

/// A remote Version's parents.
fn parents(h: &Helper, version: &str) -> Vec<String> {
    remote_object(h, version)["parents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

/// A component's head on main, on the remote.
fn main_head(h: &Helper, name: &str) -> String {
    let index = remote_index(h);
    let hash = index["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == name)
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    remote_object(h, &hash)["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The git commit the remote lane's history last marks it as mirroring (its LaneHistory found by `laneHash`).
fn mirrored_commit(h: &Helper, lane_hash: &str) -> Option<String> {
    let objects = h.root.join(R).join("objects");
    for dir in fs::read_dir(&objects).unwrap().flatten() {
        for f in fs::read_dir(dir.path()).unwrap().flatten() {
            let hash = format!(
                "{}{}",
                dir.file_name().to_string_lossy(),
                f.file_name().to_string_lossy()
            );
            let bytes = fs::read(f.path()).unwrap();
            let mut plain = Vec::new();
            if flate2::read::ZlibDecoder::new(&bytes[..])
                .read_to_end(&mut plain)
                .is_err()
                || !plain.starts_with(b"LaneHistory ")
            {
                continue;
            }
            let v = remote_object(h, &hash);
            if v["laneHash"] != lane_hash {
                continue;
            }
            let entries = v["history"].as_object().unwrap();
            let newest = entries
                .values()
                .filter(|e| e.get("gitMirror").is_some())
                .max_by_key(|e| {
                    e["log"]["date"]
                        .as_str()
                        .unwrap_or("0")
                        .parse::<u128>()
                        .unwrap_or(0)
                })?;
            return newest["gitMirror"]["commit"].as_str().map(String::from);
        }
    }
    None
}

/// The lane-sync row of a `--json` run.
fn lane_sync(out: &str) -> Value {
    serde_json::Deserializer::from_str(out)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|e| panic!("{e}: {out}"))["laneSync"]
        .clone()
}

/// One lane per branch, mirroring it through the pull request's life: opened (created), pushed (snapped on top), the
/// same event again (nothing), force-pushed (reset: the snaps on main's heads, what the branch no longer changes
/// dropped), main released and merged into the branch (reset onto main's new versions), closed (archived), reopened
/// (back under the same lane object, so its change request is on it again), merged (released from main). After
/// each step: the remote lane's object, heads and parents, and the change request calls.
#[test]
fn the_lane_mirrors_the_pull_request_branch_through_its_life() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.bind_lanes_in(h.root.join(R));
    let sync = |action: &str, title: &str| {
        let out = ci_run(
            &h,
            &cloud,
            "pull_request",
            pull_request(&h, action, false, title),
            "--no-verify --json",
        );
        (lane_sync(&out), out)
    };
    let main1 = main_head(&h, "comp1");

    // 1. opened: the lane is created and exported, its change request bound to it
    let (ls, out) = sync("opened", "Cart fix");
    let c1 = git(&h, &["rev-parse", "HEAD"]);
    assert_eq!(ls["mode"], "created", "{out}");
    let (lane_hash, heads) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_eq!(heads.keys().collect::<Vec<_>>(), ["comp1"], "{out}");
    assert_eq!(parents(&h, &heads["comp1"]), vec![main1.clone()]);
    assert_eq!(
        mirrored_commit(&h, &lane_hash).as_deref(),
        Some(c1.as_str()),
        "{out}"
    );
    assert_eq!(cloud.count("createChangeRequest"), 1);
    assert_eq!(cloud.crs()[0]["source"]["hash"], lane_hash.as_str());

    // 2. a push: this commit's snaps on top of the lane's (comp2 changed, comp1 comes along as its dependent)
    fresh_checkout(&h);
    let f = "comp2/index.js";
    h.write(f, &format!("{}\n// pushed\n", h.read(f)));
    git(&h, &["commit", "-q", "-am", "fix: comp2 too"]);
    let c2 = git(&h, &["rev-parse", "HEAD"]);
    let (ls, out) = sync("synchronize", "Cart fix");
    assert_eq!(ls["mode"], "fast-forward", "{out}");
    let (hash2, heads2) = remote_lane(&h).unwrap();
    assert_eq!(hash2, lane_hash, "the same lane object: {out}");
    assert_eq!(
        heads2.keys().collect::<Vec<_>>(),
        ["comp1", "comp2"],
        "{out}"
    );
    assert_eq!(
        parents(&h, &heads2["comp1"]),
        vec![heads["comp1"].clone()],
        "on top of the lane's snap: {out}"
    );
    assert_eq!(
        mirrored_commit(&h, &lane_hash).as_deref(),
        Some(c2.as_str())
    );

    // 2'. the same event again: it mirrors that commit already
    fresh_checkout(&h);
    let (ls, out) = sync("synchronize", "Cart fix");
    assert_eq!(ls["mode"], "already-mirrors", "{out}");
    assert!(out.contains("\"status\": \"no-changes\""), "{out}");
    assert_eq!(
        remote_lane(&h).unwrap(),
        (hash2.clone(), heads2.clone()),
        "{out}"
    );
    assert_eq!(cloud.count("createChangeRequest"), 1);

    // 3. a force-push: the branch rewritten from main, changing comp1 only - the lane is reset to it, same object
    fresh_checkout(&h);
    git(&h, &["reset", "-q", "--hard", "main"]);
    change(&h, "rewritten");
    git(
        &h,
        &["commit", "-q", "-am", "fix: the cart total, rewritten"],
    );
    let r1 = git(&h, &["rev-parse", "HEAD"]);
    let (ls, out) = sync("synchronize", "Cart fix");
    assert_eq!(ls["mode"], "reset-rewritten", "{out}");
    assert!(
        ls["text"].as_str().unwrap().contains("force-pushed"),
        "{ls}"
    );
    let (hash3, heads3) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_eq!(
        hash3, lane_hash,
        "the lane keeps its object - its change request is bound to it: {out}"
    );
    assert_eq!(
        heads3.keys().collect::<Vec<_>>(),
        ["comp1"],
        "comp2 isn't changed on the branch any more: {out}"
    );
    assert_eq!(
        parents(&h, &heads3["comp1"]),
        vec![main1.clone()],
        "on main's head, not the old lane snaps: {out}"
    );
    assert_eq!(
        mirrored_commit(&h, &lane_hash).as_deref(),
        Some(r1.as_str())
    );
    assert_eq!(cloud.count("createChangeRequest"), 1, "{out}");
    assert_eq!(cloud.crs()[0]["status"], "OPEN");
    // the run's summary says so (the pull request comment's line: report.rs's tests)
    assert!(
        out.contains("lane sync") && out.contains("reset to match the force-pushed branch"),
        "{out}"
    );

    // 4. main moves on: comp1 released there, then merged into the branch - the lane is reset onto main's version
    fresh_checkout(&h);
    git(&h, &["checkout", "-q", "main"]);
    fresh_checkout(&h);
    h.write("comp1/extra.js", "module.exports = 'extra';\n");
    h.bit("tag -m main-extra");
    h.bit("export");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "release comp1 with extra.js"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let main2 = main_head(&h, "comp1");
    assert_ne!(main2, main1);
    git(&h, &["checkout", "-q", "fix/cart"]);
    fresh_checkout(&h);
    git(&h, &["merge", "-q", "--no-edit", "main"]);
    let m1 = git(&h, &["rev-parse", "HEAD"]);
    let (ls, out) = sync("synchronize", "Cart fix");
    assert_eq!(ls["mode"], "reset-base-moved", "{out}");
    let (hash4, heads4) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_eq!(hash4, lane_hash, "{out}");
    assert_eq!(heads4.keys().collect::<Vec<_>>(), ["comp1"], "{out}");
    assert_eq!(
        parents(&h, &heads4["comp1"]),
        vec![main2.clone()],
        "based on main's newest comp1: {out}"
    );
    assert_eq!(
        mirrored_commit(&h, &lane_hash).as_deref(),
        Some(m1.as_str())
    );

    // 6. closed without merging: the change request closed, the lane archived (its object in the scope's trash)
    fresh_checkout(&h);
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "closed", false, "Cart fix"),
        "",
    );
    assert!(
        out.contains("change request #1 closed") && out.contains("archived"),
        "{out}"
    );
    assert!(remote_lane(&h).is_none(), "{out}");
    assert!(
        h.root
            .join(R)
            .join("trash")
            .join(&lane_hash[..2])
            .join(&lane_hash[2..])
            .is_file(),
        "{out}"
    );
    assert_eq!(cloud.crs()[0]["status"], "CLOSED");

    // 7. reopened: the lane comes back as the same lane object (its change request's), under the same name - one
    // lane, no duplicate - and the change request is reopened
    fresh_checkout(&h);
    let (ls, out) = sync("reopened", "Cart fix");
    assert_eq!(ls["mode"], "recreated", "{out}");
    let (hash7, heads7) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_eq!(hash7, lane_hash, "{out}");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
    assert_eq!(heads7.keys().collect::<Vec<_>>(), ["comp1"], "{out}");
    assert_eq!(parents(&h, &heads7["comp1"]), vec![main2.clone()], "{out}");
    assert_eq!(cloud.crs()[0]["status"], "OPEN", "{out}");
    assert_eq!(
        (
            cloud.count("createChangeRequest"),
            cloud.count("openChangeRequest")
        ),
        (1, 1),
        "{out}"
    );

    // 8. merged: released from main, the change request closed as merged, the lane archived
    fresh_checkout(&h);
    git(&h, &["checkout", "-q", "main"]);
    fresh_checkout(&h);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #7 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let gh = github(
        json!([{ "number": 7, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix/cart" }, "base": { "ref": "main" } }]),
    );
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh),
        Some(("push", push("main"))),
        "",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("tagged 1 component")
            && r.out.contains("change request #1 closed as merged"),
        "{}",
        r.out
    );
    assert!(remote_lane(&h).is_none(), "{}", r.out);
    assert_ne!(main_head(&h, "comp1"), main2, "{}", r.out);
    assert_eq!(cloud.crs()[0]["status"], "CLOSED");
}

/// Without change requests, a reopened pull request's lane is made anew under the same name: one lane on the
/// remote, the archived one's object left in the trash.
#[test]
fn a_reopened_pull_requests_lane_comes_back_once_without_change_requests() {
    let h = on_branch();
    let cloud = Cloud::start();
    ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "opened", false, "Cart fix"),
        "--no-verify --plain",
    );
    let (first, _) = remote_lane(&h).unwrap();
    fresh_checkout(&h);
    ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "closed", false, "Cart fix"),
        "--plain",
    );
    assert!(remote_lane(&h).is_none());
    fresh_checkout(&h);
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "reopened", false, "Cart fix"),
        "--no-verify --plain --json",
    );
    assert_eq!(lane_sync(&out)["mode"], "created", "{out}");
    let (again, heads) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_ne!(again, first, "a new lane object: {out}");
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
    assert_eq!(heads.keys().collect::<Vec<_>>(), ["comp1"]);
    assert!(
        cloud
            .ops()
            .iter()
            .all(|o| !o.name.contains("ChangeRequest")),
        "{:?}",
        cloud
            .ops()
            .iter()
            .map(|o| o.name.clone())
            .collect::<Vec<_>>()
    );
    // the next push builds on it
    fresh_checkout(&h);
    change(&h, "after reopening");
    git(&h, &["commit", "-q", "-am", "fix: after reopening"]);
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        pull_request(&h, "synchronize", false, "Cart fix"),
        "--no-verify --plain --json",
    );
    assert_eq!(lane_sync(&out)["mode"], "fast-forward", "{out}");
}

/// A pull request's CI checkout is its merge with main: the lane mirrors the pull request's head, and the push
/// event's run of the same commit has nothing more to snap.
#[test]
fn a_merge_checkout_mirrors_the_pull_requests_head() {
    let h = on_branch();
    let head = git(&h, &["rev-parse", "HEAD"]);
    // main moves on after the branch forked
    git(&h, &["checkout", "-q", "main"]);
    h.write("notes.md", "main moved\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "notes"]);
    git(&h, &["push", "-q", "origin", "main"]);
    // GitHub's refs/pull/7/merge: main merged with the head, checked out detached
    git(&h, &["checkout", "-q", "--detach", "main"]);
    git(&h, &["merge", "-q", "--no-ff", "--no-edit", &head]);
    let cloud = Cloud::start();
    let mut payload = pull_request(&h, "opened", false, "Cart fix");
    payload["pull_request"]["head"]["sha"] = head.clone().into();
    let out = ci_run(
        &h,
        &cloud,
        "pull_request",
        payload,
        "--no-verify --plain --json",
    );
    assert!(out.contains("checked out the pull request's head"), "{out}");
    assert_eq!(git(&h, &["rev-parse", "HEAD"]), head);
    let (lane_hash, _) = remote_lane(&h).unwrap_or_else(|| panic!("no lane: {out}"));
    assert_eq!(
        mirrored_commit(&h, &lane_hash).as_deref(),
        Some(head.as_str()),
        "{out}"
    );
    // the push event of that commit
    fresh_checkout(&h);
    git(&h, &["checkout", "-q", "fix/cart"]);
    let out = ci_run(
        &h,
        &cloud,
        "push",
        push("fix/cart"),
        "--no-verify --plain --json",
    );
    assert_eq!(lane_sync(&out)["mode"], "already-mirrors", "{out}");
}

// ---------------------------------------------------------------- the pull request's report: comment, check, --wait

/// One request GitHub's mock got.
#[derive(Clone, Debug)]
struct GhReq {
    method: String,
    path: String,
    body: Value,
}

/// GitHub's REST API on 127.0.0.1 with state: a pull request's issue comments (listed, created, edited) and check
/// runs (created, updated), as acme/shop's.
struct GitHubApi {
    url: String,
    reqs: Arc<Mutex<Vec<GhReq>>>,
    comments: Arc<Mutex<Vec<Value>>>,
    checks: Arc<Mutex<Vec<Value>>>,
    /// pull requests opened through the API (the release pull request): number, head, base, title, body, state
    pulls: Arc<Mutex<Vec<Value>>>,
    /// how many of the next comment posts and edits fail with a 502 (GitHub's transient errors)
    fail_comments: Arc<Mutex<u32>>,
}

fn github_answer(
    comments: &Mutex<Vec<Value>>,
    checks: &Mutex<Vec<Value>>,
    pulls: &Mutex<Vec<Value>>,
    r: &GhReq,
) -> (u16, Value) {
    let query = r
        .path
        .split_once('?')
        .map(|(_, q)| q.to_string())
        .unwrap_or_default();
    let param = |k: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
            .map(String::from)
    };
    let path = r.path.split('?').next().unwrap_or_default();
    let Some(rest) = path.strip_prefix("/repos/acme/shop/") else {
        return (404, json!({ "message": "Not Found" }));
    };
    let parts: Vec<&str> = rest.split('/').collect();
    match (r.method.as_str(), parts.as_slice()) {
        ("GET", ["issues", _, "comments"]) => (200, Value::Array(comments.lock().unwrap().clone())),
        ("POST", ["issues", _, "comments"]) => {
            let mut c = comments.lock().unwrap();
            let comment = json!({ "id": 100 + c.len() as u64, "body": r.body["body"] });
            c.push(comment.clone());
            (201, comment)
        }
        ("PATCH", ["issues", "comments", id]) => {
            let mut c = comments.lock().unwrap();
            match c.iter_mut().find(|x| x["id"].to_string() == *id) {
                Some(x) => {
                    x["body"] = r.body["body"].clone();
                    (200, x.clone())
                }
                None => (404, json!({ "message": "Not Found" })),
            }
        }
        ("POST", ["check-runs"]) => {
            let mut c = checks.lock().unwrap();
            let mut check = r.body.clone();
            check["id"] = (500 + c.len() as u64).into();
            c.push(check.clone());
            (201, check)
        }
        ("PATCH", ["check-runs", id]) => {
            let mut c = checks.lock().unwrap();
            match c.iter_mut().find(|x| x["id"].to_string() == *id) {
                Some(x) => {
                    for (k, v) in r.body.as_object().unwrap() {
                        x[k] = v.clone();
                    }
                    (200, x.clone())
                }
                None => (404, json!({ "message": "Not Found" })),
            }
        }
        ("GET", ["commits", _, "pulls"]) => (200, json!([])),
        ("GET", ["pulls"]) => {
            let head =
                param("head").map(|h| h.split_once(':').map(|(_, b)| b.to_string()).unwrap_or(h));
            let list: Vec<Value> = pulls
                .lock()
                .unwrap()
                .iter()
                .filter(|p| {
                    p["state"] == "open"
                        && head.as_ref().is_none_or(|h| p["head"] == h.as_str())
                        && param("base").is_none_or(|b| p["base"] == b.as_str())
                })
                .cloned()
                .collect();
            (200, Value::Array(list))
        }
        ("POST", ["pulls"]) => {
            let mut l = pulls.lock().unwrap();
            let pull = json!({ "number": 40 + l.len() as u64, "head": r.body["head"], "base": r.body["base"], "title": r.body["title"], "body": r.body["body"], "state": "open", "html_url": format!("https://github.com/acme/shop/pull/{}", 40 + l.len()) });
            l.push(pull.clone());
            (201, pull)
        }
        ("PATCH", ["pulls", n]) => {
            let mut l = pulls.lock().unwrap();
            match l.iter_mut().find(|p| p["number"].to_string() == *n) {
                Some(p) => {
                    for (k, v) in r.body.as_object().unwrap() {
                        p[k] = v.clone();
                    }
                    (200, p.clone())
                }
                None => (404, json!({ "message": "Not Found" })),
            }
        }
        _ => (404, json!({ "message": "Not Found" })),
    }
}

impl GitHubApi {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (reqs, comments, checks, pulls) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        );
        let fail_comments = Arc::new(Mutex::new(0u32));
        let (rec, cs, ks, ps, fc) = (
            reqs.clone(),
            comments.clone(),
            checks.clone(),
            pulls.clone(),
            fail_comments.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let mut parts = first.split_whitespace();
                let req = GhReq {
                    method: parts.next().unwrap_or_default().into(),
                    path: parts.next().unwrap_or_default().into(),
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                };
                rec.lock().unwrap().push(req.clone());
                let failing = req.method != "GET" && req.path.contains("/comments") && {
                    let mut n = fc.lock().unwrap();
                    let fail = *n > 0;
                    *n = n.saturating_sub(1);
                    fail
                };
                let (status, resp) = if failing {
                    (502, json!({ "message": "Bad Gateway" }))
                } else {
                    github_answer(&cs, &ks, &ps, &req)
                };
                let resp = resp.to_string();
                let mut out = stream;
                let _ = write!(out, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        GitHubApi {
            url,
            reqs,
            comments,
            checks,
            pulls,
            fail_comments,
        }
    }

    fn reqs(&self) -> Vec<GhReq> {
        self.reqs.lock().unwrap().clone()
    }

    /// The requests of a method to a path prefix (under the repository).
    fn count(&self, method: &str, prefix: &str) -> usize {
        self.reqs()
            .iter()
            .filter(|r| {
                r.method == method && r.path.starts_with(&format!("/repos/acme/shop/{prefix}"))
            })
            .count()
    }

    fn comments(&self) -> Vec<Value> {
        self.comments.lock().unwrap().clone()
    }

    fn checks(&self) -> Vec<Value> {
        self.checks.lock().unwrap().clone()
    }

    fn pulls(&self) -> Vec<Value> {
        self.pulls.lock().unwrap().clone()
    }
}

/// `ci run` of a pull request event against both mocks, polling Ripple CI every 50ms.
fn pr_run(h: &Helper, cloud: &Cloud, gh: &GitHubApi, action: &str, args: &str) -> Run {
    let args = format!("--no-verify --wait-interval 50ms {args}");
    ci_run_with(
        h,
        cloud,
        Some(&gh.url),
        Some(("pull_request", pull_request(h, action, false, "Cart fix"))),
        &args,
        &[],
    )
}

#[test]
fn without_wait_the_pull_request_gets_the_links_and_a_running_build() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "");
    assert!(r.ok, "{}", r.out);
    let comments = gh.comments();
    assert_eq!(comments.len(), 1, "{}", r.out);
    let body = comments[0]["body"].as_str().unwrap();
    assert!(body.starts_with("<!-- bitx-ci -->"), "{body}");
    assert!(body.starts_with("<!-- bitx-ci -->\n### bitx · "), "{body}");
    assert!(
        body.contains("⏳ running on Ripple CI")
            && body.contains("lane `ci-scope/fix-cart`")
            && body.contains("[change request #1]("),
        "{body}"
    );
    assert!(
        body.contains("| `ci-scope/comp1` |") && body.contains("⏳ building"),
        "{body}"
    );
    assert!(
        body.contains(&format!(
            "[{JOB_SLUG}](https://bit.cloud/ci-scope/~lane/fix-cart/~ripple-ci/job/{JOB_SLUG})"
        )),
        "{body}"
    );
    let checks = gh.checks();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "bitx");
    assert_eq!(checks[0]["status"], "in_progress");
    assert_eq!(checks[0]["head_sha"], git(&h, &["rev-parse", "HEAD"]));
    assert!(checks[0]["details_url"]
        .as_str()
        .unwrap()
        .ends_with(JOB_SLUG));
    // not waited for: no job polled
    assert_eq!(cloud.count("getJob"), 0);
}

/// `--wait` with no bit.cloud login and an export to a scope directory (or a self-hosted scope server): there's no
/// Ripple CI build to wait for, so the run passes with the build unchecked - the failure is for an export to
/// bit.cloud only (`report::fails_without_login`, unit-tested with the error's wording).
#[test]
fn wait_without_a_login_passes_when_the_export_went_to_a_scope_directory() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let no_login = [("BIT_CONFIG_USER_TOKEN", ""), ("BIT_CLOUD_TOKEN", "")];
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--no-verify --wait-interval 50ms --wait",
        &no_login,
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out.contains("--wait needs a bit.cloud login"),
        "{}",
        r.out
    );
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{}", r.out);
    assert!(
        gh.comments()[0]["body"]
            .as_str()
            .unwrap()
            .contains("Ripple CI not checked"),
        "{}",
        r.out
    );
}

#[test]
fn wait_reports_success_and_updates_the_one_comment_in_place() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "RUNNING", "SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait --json");
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::Deserializer::from_str(&r.out)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|e| panic!("{e}: {}", r.out));
    assert_eq!(v["ripple"]["build"]["result"], "success", "{v}");
    // the comment: created while running, then edited with the result
    assert_eq!(gh.count("POST", "issues/7/comments"), 1);
    assert_eq!(gh.count("PATCH", "issues/comments/"), 1);
    let comments = gh.comments();
    assert_eq!(comments.len(), 1);
    let body = comments[0]["body"].as_str().unwrap();
    assert!(
        body.contains("✅ Ripple CI passed")
            && body.contains("| ✅ built |")
            && body.contains("1/1 built")
            && body.contains("took 3m 12s"),
        "{body}"
    );
    // the check: created in progress, then completed
    assert_eq!(gh.count("POST", "check-runs"), 1);
    assert_eq!(gh.count("PATCH", "check-runs/"), 1);
    let check = &gh.checks()[0];
    assert_eq!(
        (check["status"].as_str(), check["conclusion"].as_str()),
        (Some("completed"), Some("success")),
        "{check}"
    );
    assert!(
        check["output"]["summary"]
            .as_str()
            .unwrap()
            .contains("Ripple CI passed"),
        "{check}"
    );

    // the next push: the same comment, found by its marker, edited again; a new check run on the new commit
    change(&h, "more");
    git(&h, &["commit", "-q", "-am", "fix: more"]);
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--wait");
    assert!(r.ok, "{}", r.out);
    assert_eq!(gh.comments().len(), 1, "{}", r.out);
    assert_eq!(gh.count("POST", "issues/7/comments"), 1);
    assert_eq!(gh.count("PATCH", "issues/comments/"), 2);
    let checks = gh.checks();
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[1]["head_sha"], git(&h, &["rev-parse", "HEAD"]));
    assert_eq!(checks[1]["conclusion"], "success");
}

#[test]
fn a_failed_build_is_reported_then_fails_the_run() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(
        vec!["RUNNING", "FAILURE"],
        vec![
            "compiling comp1",
            "error TS2322: Type 'string' is not assignable to type 'number'.",
            "    at check (index.ts:3:7)",
        ],
    );
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(!r.ok, "a failed build fails the run:\n{}", r.out);
    assert!(
        r.out.contains("the Ripple CI build failed: ci-scope/comp1"),
        "{}",
        r.out
    );
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("❌ Ripple CI failed") && body.contains("| ❌ failed: TypeScript |"),
        "{body}"
    );
    assert!(
        body.contains("<details><summary>❌ `ci-scope/comp1` · TypeScript</summary>")
            && body.contains("error TS2322"),
        "{body}"
    );
    assert!(
        !body.contains("at check (index.ts"),
        "stack frames are left out: {body}"
    );
    let check = &gh.checks()[0];
    assert_eq!(
        (check["status"].as_str(), check["conclusion"].as_str()),
        (Some("completed"), Some("failure")),
        "{check}"
    );
    // the export happened: the lane stays for the fix, nothing is rolled back
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
    assert!(!r.out.contains("Rolling Back"), "{}", r.out);
}

/// A Ripple CI build log as the build pipeline writes it: `errors` of TypeScript's task in comp1, then a failed test.
fn pipeline_log(errors: Vec<String>) -> Vec<String> {
    let mut log = vec!["installing dependencies".to_string(), "The following errors were found while running the build pipeline".into(), "Failed task 1: \"teambit.typescript/typescript:TypescriptCompile\" of env \"teambit.harmony/node\"".into()];
    log.extend(errors);
    log.extend([
        "".to_string(),
        "Failed task 2: \"teambit.defender/tester:JestTest\"".into(),
        "  ● comp1 › adds".into(),
        "    at Object.<anonymous> (index.spec.js:4:3)".into(),
        "Found 2 errors in 1 components".into(),
    ]);
    log
}

/// A failed build's errors, per failed task: in the job log (outside the collapsed group, with the job's link), as
/// annotations (on their line when it has one, and one per component), and folded in the pull request's comment.
#[test]
fn a_failed_builds_errors_reach_the_log_the_annotations_and_the_comment() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "FAILURE"], vec![]);
    let secret = "npm_abcdefghijklmnopqrstuvwxyz0123456789";
    cloud.ripple_log(Some(pipeline_log(vec![
        "index.js(1,7): error TS2322: Type 'string' is not assignable to type 'number'.".into(),
        // a build log's line that would be a workflow command, and a token: neither does anything
        "::warning title=injected::from the build log".into(),
        format!("//registry.npmjs.org/:_authToken={secret}"),
    ])));
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(!r.ok, "{}", r.out);
    let stop = r
        .out
        .find("::stop-commands::bitx-")
        .unwrap_or_else(|| panic!("{}", r.out));
    let token = r.out[stop + "::stop-commands::".len()..]
        .lines()
        .next()
        .unwrap()
        .to_string();
    let injected = r
        .out
        .find("::warning title=injected::")
        .unwrap_or_else(|| panic!("{}", r.out));
    let resumed = r
        .out
        .find(&format!("\n::{token}::"))
        .unwrap_or_else(|| panic!("commands resumed:\n{}", r.out));
    assert!(stop < injected && injected < resumed, "{}", r.out);
    assert!(!r.out.contains(secret), "{}", r.out);
    let url = format!("https://bit.cloud/ci-scope/~lane/fix-cart/~ripple-ci/job/{JOB_SLUG}");
    // the job log
    let at = r
        .out
        .find("✖ ci-scope/comp1 · TypeScript")
        .unwrap_or_else(|| panic!("{}", r.out));
    let log = &r.out[at..];
    assert!(log.contains("  teambit.typescript/typescript:TypescriptCompile\n       index.js(1,7): error TS2322: Type 'string'"), "{log}");
    assert!(
        log.contains("  teambit.defender/tester:JestTest\n         ● comp1 › adds"),
        "{log}"
    );
    assert!(log.contains(&format!("full log: {url}")), "{log}");
    assert!(
        !log.contains("Found 2 errors") && !log.contains("at Object.<anonymous>"),
        "{log}"
    );
    assert!(
        r.out[..at].rfind("::endgroup::") > r.out[..at].rfind("::group::"),
        "the errors are outside the collapsed group:\n{}",
        r.out
    );
    // the annotations: on the line, and the component's
    assert!(r.out.contains("::error file=comp1/index.js,line=1,col=7,title=TS2322 · ci-scope/comp1::Type 'string' is not assignable"), "{}", r.out);
    assert!(r.out.contains("::error title=Ripple CI · ci-scope/comp1 · TypeScript::[teambit.typescript/typescript:TypescriptCompile]%0Aindex.js(1,7): error TS2322"), "{}", r.out);
    let check = &gh.checks()[0];
    let sent: Vec<Value> = gh
        .reqs()
        .iter()
        .filter(|q| q.path.contains("/check-runs"))
        .flat_map(|q| {
            q.body["output"]["annotations"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    assert!(
        sent.iter().any(|a| a["path"] == "comp1/index.js"
            && a["start_line"] == 1
            && a["annotation_level"] == "failure"),
        "{sent:?}\n{check}"
    );
    // the comment
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(body.contains("| ❌ failed: TypeScript |"), "{body}");
    assert!(body.contains("<details><summary>❌ `ci-scope/comp1` · TypeScript</summary>\n\n`teambit.typescript/typescript:TypescriptCompile`\n\n```\nindex.js(1,7): error TS2322"), "{body}");
    assert!(
        body.contains("`teambit.defender/tester:JestTest`")
            && body.contains(&format!("The full log: [the Ripple CI job]({url})")),
        "{body}"
    );
    assert!(
        !body.contains(secret) && body.contains("_authToken=***"),
        "{body}"
    );
    assert!(
        !sent.iter().any(|a| a.to_string().contains(secret)),
        "{sent:?}"
    );
}

/// A build log that can't be fetched: the report is what it was without it - the component, its failed task, the
/// job's link - and says the log isn't there; the run fails for the build, not for the log.
#[test]
fn a_failed_build_whose_log_cant_be_fetched_is_still_reported() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "FAILURE"], vec![]);
    cloud.ripple_log(None);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("the Ripple CI build failed: ci-scope/comp1"),
        "{}",
        r.out
    );
    assert!(r.out.contains("✖ ci-scope/comp1 · TypeScript\n     the build log isn't available (it couldn't be fetched): see the full log\n   full log: https://bit.cloud/"), "{}", r.out);
    assert!(
        r.out.contains(
            "::error title=Ripple CI · ci-scope/comp1 · TypeScript::the build log isn't available"
        ),
        "{}",
        r.out
    );
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("| ❌ failed: TypeScript |")
            && body.contains("<details><summary>❌ `ci-scope/comp1` · TypeScript</summary>")
            && body.contains("the build log isn't available"),
        "{body}"
    );
    assert_eq!(gh.checks()[0]["conclusion"], "failure");
}

/// A huge build log: the job log, the annotation and the comment show its first lines and how many more there are,
/// a giant line clipped; the whole log is a link away.
#[test]
fn a_huge_build_log_is_capped() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "FAILURE"], vec![]);
    let mut errors = vec![format!(
        "index.js(1,1): error TS2322: {}",
        "x".repeat(100_000)
    )];
    errors.extend(
        (2..=5000).map(|i| format!("index.js({i},1): error TS2304: Cannot find name 'n{i}'.")),
    );
    cloud.ripple_log(Some(pipeline_log(errors)));
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(!r.ok, "{}", r.out);
    let at = r
        .out
        .find("✖ ci-scope/comp1 · TypeScript")
        .unwrap_or_else(|| panic!("{}", r.out));
    let log = &r.out[at..r.out[at..]
        .find("full log: ")
        .map(|i| at + i)
        .unwrap_or_else(|| panic!("{}", r.out))];
    assert_eq!(
        log.matches("error TS2304").count(),
        24,
        "25 lines of the component, the clipped one first:\n{log}"
    );
    // the first 25 of TypeScript's 5000, and JestTest's one line past the cap
    assert!(
        log.contains("… 4976 more lines") && log.contains("  teambit.defender/tester:JestTest"),
        "{log}"
    );
    assert!(
        log.lines().all(|l| l.chars().count() < 500),
        "a giant line is clipped"
    );
    assert!(
        r.out.len() < 200_000,
        "the job log stays bounded: {} bytes",
        r.out.len()
    );
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert_eq!(body.matches("error TS2304").count(), 19, "{body}");
    assert!(
        body.contains("… 4981 more lines") && body.len() < 20_000,
        "{} bytes: {body}",
        body.len()
    );
}

#[test]
fn wait_times_out() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait --wait-timeout 1s");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("didn't finish within --wait-timeout"),
        "{}",
        r.out
    );
    let check = &gh.checks()[0];
    assert_eq!(check["conclusion"], "timed_out", "{check}");
    assert!(gh.comments()[0]["body"]
        .as_str()
        .unwrap()
        .contains("timed out"));
}

/// GitHub's API failing for a moment (a 502, a DNS lookup that failed once): the comment is posted again, a few
/// times with a growing wait; failing for good, the job says so - a warning annotation and its summary - and the run
/// still passes.
#[test]
fn a_transient_github_error_is_retried_and_a_lasting_one_is_visible() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING"], vec![]);
    let gh = GitHubApi::start();
    *gh.fail_comments.lock().unwrap() = 2;
    let summary = h.root.join("step-summary.md");
    let env = [
        ("BITX_CI_RETRY_MS", "20"),
        ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
    ];
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--no-verify --wait-interval 50ms",
        &env,
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("(try 1/4), trying again") && r.out.contains("(try 2/4), trying again"),
        "{}",
        r.out
    );
    assert_eq!(gh.comments().len(), 1, "{}", r.out);
    assert!(
        !fs::read_to_string(&summary)
            .unwrap_or_default()
            .contains("couldn't post"),
        "{}",
        r.out
    );
    // GitHub down for longer than the retries: not posted, said
    *gh.fail_comments.lock().unwrap() = 10;
    let _ = fs::remove_file(&summary);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "synchronize", false, "Cart fix"),
        )),
        "--no-verify --wait-interval 50ms",
        &env,
    );
    assert!(
        r.ok,
        "a comment that couldn't be posted doesn't fail the run: {}",
        r.out
    );
    let writes = gh
        .reqs()
        .iter()
        .filter(|q| q.method != "GET" && q.path.contains("/comments"))
        .count();
    assert_eq!(writes, 3 + 4, "{}", r.out);
    assert!(r.out.contains("::warning title=The pull request's comment wasn't posted::couldn't post the pull request's comment"), "{}", r.out);
    let md = fs::read_to_string(&summary).unwrap();
    assert!(
        md.starts_with("> ⚠️ couldn't post the pull request's comment: ")
            && md.contains("HTTP 502"),
        "{md}"
    );
}

#[test]
fn without_a_github_token_nothing_is_posted_and_the_summary_has_the_build() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let summary = h.root.join("step-summary.md");
    let env = [
        ("GITHUB_API_URL", gh.url.as_str()),
        ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
    ];
    let r = ci_run_with(
        &h,
        &cloud,
        None,
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--no-verify --wait --wait-interval 50ms",
        &env,
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("aren't posted: no GITHUB_TOKEN"),
        "{}",
        r.out
    );
    assert!(gh.reqs().is_empty(), "{:?}", gh.reqs());
    assert!(r.out.contains("build       success"), "{}", r.out);
    let md = fs::read_to_string(&summary).unwrap();
    assert!(md.contains("| Ripple build | [success"), "{md}");
}

#[test]
fn dry_run_posts_nothing() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait --dry-run");
    assert!(r.ok, "{}", r.out);
    assert!(
        gh.reqs().is_empty() && cloud.ops().is_empty(),
        "{:?}",
        gh.reqs()
    );
    // (tracked files: the run's install writes the bit.lock this fixture never committed - its packages, as any install)
    assert_eq!(
        git(&h, &["status", "--porcelain", "--untracked-files=no"]),
        "",
        "a dry run writes nothing:\n{}",
        r.out
    );
}

#[test]
fn simulate_is_opt_in_and_reported() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        cloud.count("simulateLane"),
        0,
        "no simulation unless asked for"
    );
    change(&h, "sim");
    git(&h, &["commit", "-q", "-am", "fix: sim"]);
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--wait --simulate");
    assert!(r.ok, "{}", r.out);
    let sim = cloud
        .ops()
        .into_iter()
        .find(|o| o.name == "simulateLane")
        .expect("a simulation");
    assert_eq!(sim.vars["laneId"], "ci-scope/fix-cart");
    assert_eq!(
        sim.vars["options"]["network"],
        json!({ "scopeIds": ["ci-scope"] })
    );
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("**Simulation** [sim-1-slug]") && body.contains("✅ Ripple CI passed"),
        "{body}"
    );
}

// ---------------------------------------------------------------- --build: the build pipeline in the CI job

const PASSING_SPEC: &str = "describe('comp1', () => {\n  it('should pass', () => {\n    expect(true).toBe(true);\n  });\n});\n";
const FAILING_SPEC: &str = "describe('comp1', () => {\n  it('should fail', () => {\n    expect(true).toBe(false);\n  });\n});\n";

/// A tagged workspace on the branch `feature/built` with one commit changing comp1 and adding `spec` as its test.
fn built_branch(spec: &str) -> Helper {
    let h = repo(true);
    git(&h, &["checkout", "-q", "-b", "feature/built"]);
    change(&h, "built");
    h.write("comp1/comp1.spec.js", spec);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: built in ci"]);
    h
}

/// The `--json` document of a run (stdout's first JSON value).
fn json_doc(out: &str) -> Value {
    serde_json::Deserializer::from_str(&out[out.find('{').unwrap_or(0)..])
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap_or_else(|e| panic!("{e}: {out}"))
}

/// A component's builder data at a version, from the workspace's local scope.
fn builder_of(h: &Helper, id: &str, hash: &str) -> (Value, Value) {
    let v = h.json(&format!("cat-component {id}@{hash}"));
    let b = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .cloned()
        .unwrap_or_else(|| panic!("no builder data: {v}"));
    (v, b["data"].clone())
}

#[test]
fn ci_pr_build_exports_the_built_versions_with_their_artifacts() {
    let h = built_branch(PASSING_SPEC);
    let r = h.run("ci pr --build --json");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("[Compiler: TSCompiler]")
            && r.out.contains("[Tester: JestTest]")
            && r.out.contains("[Pkg: PackComponents]"),
        "{}",
        r.out
    );
    assert!(
        jest_has(&r.out, "✓ should pass"),
        "the tests ran: {}",
        r.out
    );
    let doc = json_doc(&r.out);
    assert_eq!(doc["status"], "success", "{doc}");
    assert_eq!(doc["localBuild"]["result"], "success", "{doc}");
    assert_eq!(remote_lanes(&h), vec!["feature-built"]);
    let hash = doc["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "ci-scope/comp1")
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let (v, data) = builder_of(&h, "ci-scope/comp1", &hash);
    assert_eq!(v["buildStatus"], "succeed", "{v}");
    let tasks: Vec<String> = data["pipeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{}:{}",
                t["taskId"].as_str().unwrap(),
                t["taskName"].as_str().unwrap()
            )
        })
        .collect();
    // legacy's report: the tasks that ran on the component, of the node env's build pipeline then its snap pipeline
    assert_eq!(
        tasks,
        [
            "teambit.compilation/compiler:TSCompiler",
            "teambit.defender/tester:JestTest",
            "teambit.semantics/schema:ExtractSchema",
            "teambit.preview/preview:GeneratePreview",
            "teambit.pkg/pkg:PackComponents"
        ],
        "{data}"
    );
    assert_eq!(
        data["aspectsData"][0]["data"]["tests"]["success"], true,
        "{data}"
    );
    // the export carried the artifacts: the package tarball's object is in the remote scope
    let tar = data["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "package tar file")
        .unwrap_or_else(|| panic!("{data}"))["files"][0]["file"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        h.root
            .join(R)
            .join("objects")
            .join(&tar[..2])
            .join(&tar[2..])
            .is_file(),
        "the remote lacks the tarball {tar}"
    );
    assert!(
        data["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "schema")
            && data["artifacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["name"] == "preview-component"),
        "{data}"
    );
}

/// `ci merge --build`'s commit-back has the release (.bitmap), never build output: Bit's preview bundle (a build's
/// preview task writes `public/bit-preview` into the workspace) or the caches a managed CI job keeps in the project
/// dir - though the workspace's .gitignore lacks them. A bundle the workspace had stays where it was.
#[test]
fn ci_merge_build_commits_the_release_without_build_output() {
    let h = built_branch(PASSING_SPEC);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feature/built",
            "-m",
            "Merge pull request #3 from acme/feature/built",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    h.write("public/bit-preview/preview.js", "/* a preview bundle */\n");
    h.write(".bitx-runtime/marker", "");
    let r = h.run("ci merge --build");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("[Tester: JestTest]"),
        "the build ran: {}",
        r.out
    );
    let files = git(&h, &["show", "--name-only", "--format=", "origin/main"]);
    assert!(files.lines().any(|f| f == ".bitmap"), "{files}");
    assert!(
        !files.contains("public/") && !files.contains(".bitx-"),
        "build output committed: {files}"
    );
    assert!(
        h.path("public/bit-preview/preview.js").is_file(),
        "{}",
        r.out
    );
}

#[test]
fn ci_pr_build_with_a_failing_test_exports_nothing_and_rolls_back() {
    let h = built_branch(FAILING_SPEC);
    let r = h.run("ci pr --build");
    assert!(!r.ok, "a failing test fails the run:\n{}", r.out);
    assert!(
        r.out
            .contains("Failed task 1: \"teambit.defender/tester:JestTest\""),
        "{}",
        r.out
    );
    assert!(jest_has(&r.out, "✕ should fail"), "{}", r.out);
    assert!(
        r.out.contains("Rolling Back") && r.out.contains("workspace restored"),
        "{}",
        r.out
    );
    assert!(remote_lanes(&h).is_empty(), "nothing exported");
    let bm = h.bitmap();
    assert!(bm["_bit_lane"].is_null(), "back on main: {bm}");
    assert!(
        h.json("status")["modifiedComponents"]
            .to_string()
            .contains("comp1"),
        "the snap was reset: comp1 is modified again"
    );
}

/// A pull request whose tests fail in `ci verify`: the run fails before any export, and still reports - the pull
/// request's comment and failed check, and the job's summary.
#[test]
fn a_failing_test_in_verify_is_reported_on_the_pull_request() {
    let h = built_branch(FAILING_SPEC);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let summary = h.root.join("step-summary.md");
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "",
        &[("GITHUB_STEP_SUMMARY", summary.to_str().unwrap())],
    );
    assert!(!r.ok, "a failing test fails the run:\n{}", r.out);
    assert!(r.out.contains("tests failed"), "{}", r.out);
    // the error is printed once, with the summary: not again by the process on its way out
    assert!(!r.out.contains("error: tests failed"), "{}", r.out);
    assert!(remote_lanes(&h).is_empty(), "nothing exported: {}", r.out);
    let comments = gh.comments();
    assert_eq!(comments.len(), 1, "{}", r.out);
    let body = comments[0]["body"].as_str().unwrap();
    assert!(
        body.contains("❌ `bitx ci run` failed") && body.contains("tests failed"),
        "{body}"
    );
    // what failed, not "their output is above": the failed test at its spec file, and its assertion
    assert!(
        body.contains("The run failed during verify: tests failed: 1 failed test in "),
        "{body}"
    );
    assert!(
        body.contains("✗ comp1/comp1.spec.js:3 · ")
            && body.contains("should fail · ci-scope/comp1"),
        "{body}"
    );
    assert!(body.contains("expect(received).toBe(expected)"), "{body}");
    assert!(!body.contains("their output is above"), "{body}");
    // (setup-node's matchers are the workflow's to remove: bitx leaves a caller's own steps' annotations alone)
    assert!(!r.out.contains("::remove-matcher"), "{}", r.out);
    let checks = gh.checks();
    assert_eq!(checks.len(), 1, "{}", r.out);
    assert_eq!(checks[0]["conclusion"], "failure", "{}", checks[0]);
    assert!(r.out.contains("bitx ci run summary"), "{}", r.out);
    let md =
        fs::read_to_string(&summary).unwrap_or_else(|e| panic!("no job summary ({e}): {}", r.out));
    assert!(
        md.contains("tests failed")
            && md.contains("should fail")
            && md.contains("expect(received).toBe(expected)"),
        "{md}"
    );
}

#[test]
fn ci_pr_build_loose_exports_despite_a_failing_test() {
    let h = built_branch(FAILING_SPEC);
    let r = h.run("ci pr --build --loose --json");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("allowed by --loose"), "{}", r.out);
    let doc = json_doc(&r.out);
    assert_eq!(remote_lanes(&h), vec!["feature-built"]);
    let hash = doc["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "ci-scope/comp1")
        .unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let (v, data) = builder_of(&h, "ci-scope/comp1", &hash);
    assert_eq!(v["buildStatus"], "succeed", "{v}");
    let tester = data["pipeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["taskId"] == "teambit.defender/tester")
        .cloned()
        .unwrap();
    assert!(
        !tester["errors"].as_array().unwrap().is_empty(),
        "the failure stays in the report: {tester}"
    );
    assert_eq!(
        data["aspectsData"][0]["data"]["tests"]["success"], false,
        "{data}"
    );
}

#[test]
fn ci_run_build_reports_the_jobs_build_on_the_pull_request() {
    let h = built_branch(PASSING_SPEC);
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--build");
    assert!(r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("### bitx · ✅ No public API changes · ✅ built in CI"),
        "{body}"
    );
    assert!(body.contains("**Build** ran in this CI job (`bitx ci run --build`), not on Ripple CI: success · 1/1 built"), "{body}");
    assert!(
        body.contains("| `teambit.defender/tester:JestTest` (teambit.harmony/node) | ✅ 1/1 ·"),
        "{body}"
    );
    assert!(
        body.contains("| `teambit.pkg/pkg:PackComponents` (teambit.harmony/node) | ✅ 1/1 ·"),
        "{body}"
    );
    assert!(
        body.contains("| Component | Version | Built in CI |") && body.contains("| ✅ built |"),
        "{body}"
    );
    assert!(body.contains("**Ripple CI** not waited for"), "{body}");
    let check = &gh.checks()[0];
    assert_eq!(
        (
            check["status"].as_str(),
            check["conclusion"].as_str(),
            check["output"]["title"].as_str()
        ),
        (
            Some("completed"),
            Some("success"),
            Some("✅ No public API changes · ✅ built in CI")
        ),
        "{check}"
    );
    // no Ripple CI wait without --wait
    assert_eq!(cloud.count("getJob"), 0);

    // a failing test: the run fails, nothing more is exported, the comment folds the failed task's log
    h.write("comp1/comp1.spec.js", FAILING_SPEC);
    git(&h, &["commit", "-q", "-am", "test: break it"]);
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--build");
    assert!(!r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("❌ `bitx ci run` failed") && body.contains("| ❌ failed: JestTest |"),
        "{body}"
    );
    assert!(
        body.contains("The build in this job failed: its failed tasks are below."),
        "{body}"
    );
    assert!(
        body.contains(
            "<details><summary>❌ `ci-scope/comp1` · `teambit.defender/tester:JestTest`</summary>"
        ) && body.contains("● comp1 › should fail"),
        "{body}"
    );
    assert_eq!(gh.checks()[1]["conclusion"], "failure");
}

#[test]
fn ci_pr_wait_reports_on_the_events_pull_request() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let event = h.root.join("pr-event.json");
    fs::write(
        &event,
        pull_request(&h, "synchronize", false, "Cart fix").to_string(),
    )
    .unwrap();
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args([
            "ci",
            "pr",
            "--keep-lane",
            "--wait",
            "--wait-interval",
            "50ms",
        ])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BIT_CONFIG_SYMPHONY_URL", &cloud.url)
        .env("BIT_CONFIG_USER_TOKEN", "fake-token")
        .env_remove("BIT_CLOUD_TOKEN")
        .env_remove("BIT_CLOUD_ID_TOKEN")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .env_remove("BIT_CONFIG_CLOUD_DOMAIN");
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    c.env("GITHUB_ACTIONS", "true")
        .env("GITHUB_EVENT_NAME", "pull_request")
        .env("GITHUB_EVENT_PATH", &event)
        .env("GITHUB_REPOSITORY", "acme/shop")
        .env("GITHUB_HEAD_REF", "fix/cart")
        .env("GITHUB_API_URL", &gh.url)
        .env("GITHUB_TOKEN", "not-a-real-token");
    let out = c.output().unwrap();
    let text = strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(out.status.success(), "{text}");
    assert_eq!(gh.count("POST", "issues/7/comments"), 1, "{text}");
    assert!(gh.comments()[0]["body"]
        .as_str()
        .unwrap()
        .contains("✅ Ripple CI passed"));
    let check = &gh.checks()[0];
    assert_eq!(
        (
            check["head_sha"].as_str().unwrap(),
            check["conclusion"].as_str()
        ),
        (git(&h, &["rev-parse", "HEAD"]).as_str(), Some("success"))
    );
    // no change request without --change-request
    assert_eq!(cloud.count("createChangeRequest"), 0);
}

/// Every run of a pull request updates its one comment and check run - one that fails, and one with nothing new to
/// export after it - whether or not change requests are on: the comment never keeps an older run's outcome.
/// bit.cloud refusing the token's Ripple CI reads: the report says the build wasn't checked and why, links the lane's
/// builds on bit.cloud, and a rerun with nothing new exported says there's no new build.
#[test]
fn a_ripple_ci_status_bitx_cant_read_says_why_and_links_the_builds() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["DENIED"], vec![]);
    let gh = GitHubApi::start();
    let run = |action: &str| {
        ci_run_with(
            &h,
            &cloud,
            Some(&gh.url),
            Some(("pull_request", pull_request(&h, action, false, "Cart fix"))),
            "--no-verify --plain --json",
            &[],
        )
    };
    let r = run("opened");
    assert!(r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("➖ Ripple CI not checked") && !body.contains("unknown"),
        "{body}"
    );
    assert!(
        body.contains("[builds on bit.cloud](") && body.contains("/~lane/fix-cart/~ripple-ci)"),
        "{body}"
    );
    assert!(body.contains("(the token can't read Ripple CI for ci-scope: set BIT\\_CLOUD\\_TOKEN to a token with Ripple access)"), "{body}");
    assert!(
        !body.contains("((") && !body.contains("))") && !body.contains("isn't affected"),
        "{body}"
    );
    assert!(
        body.contains("**Lane** `ci-scope/fix-cart` created"),
        "{body}"
    );
    // the job's log says it, as a warning annotation: the check stays neutral, the run passes
    assert!(r.out.contains("::warning title=Ripple CI not checked::the token can't read Ripple CI for ci-scope: set BIT_CLOUD_TOKEN to a token with Ripple access"), "{}", r.out);
    assert_eq!(gh.checks()[0]["conclusion"], "neutral");
    // nothing new to export: no new build is expected
    let r = run("synchronize");
    assert!(r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("➖ no new build: nothing new exported") && !body.contains("not checked"),
        "{body}"
    );
}

/// `--wait` gates the run on Ripple CI: bit.cloud refusing the token's reads fails it, saying why.
#[test]
fn wait_fails_when_the_token_cant_read_ripple_ci() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["DENIED"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("--wait needs to read the Ripple CI build, and bit.cloud refused: the token can't read Ripple CI for ci-scope: set BIT_CLOUD_TOKEN to a token with Ripple access"), "{}", r.out);
    // the pull request got its report first
    assert!(
        gh.comments()[0]["body"]
            .as_str()
            .unwrap()
            .contains("Ripple CI not checked"),
        "{:?}",
        gh.comments()
    );
}

/// A failed verification's pull request comment lists the issues that failed it, not only that it failed.
#[test]
fn a_failed_verification_lists_its_issues_in_the_pull_request() {
    let h = on_branch();
    let mut s = h.read("comp1/index.js");
    s.push_str("\nrequire('definitely-not-installed-pkg-xyz');\n");
    h.write("comp1/index.js", &s);
    git(&h, &["commit", "-q", "-am", "use a missing package"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--plain",
        &[],
    );
    assert!(!r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("Workspace status verification failed"),
        "{body}"
    );
    assert!(
        body.contains("comp1: missing packages")
            && body.contains("definitely-not-installed-pkg-xyz"),
        "{body}"
    );
}

/// A verification issue whose words sound like the run's setup (a registry, a network, a 403) is still the
/// workspace's: the comment lists it, not a registry or permission failure.
#[test]
fn a_verification_issue_naming_a_registry_is_listed_not_read_as_a_setup_failure() {
    let h = on_branch();
    let mut s = h.read("comp1/index.js");
    s.push_str("\nrequire('registry-network-403-forbidden-client');\n");
    h.write("comp1/index.js", &s);
    git(&h, &["commit", "-q", "-am", "use a missing package"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        "--plain",
        &[],
    );
    assert!(!r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("Workspace status verification failed")
            && body.contains("registry-network-403-forbidden-client"),
        "{body}"
    );
    assert!(
        !body.contains("a package registry couldn't provide")
            && !body.contains("have permission for this")
            && !body.contains("A network request failed"),
        "{body}"
    );
}

#[test]
fn every_run_of_a_pull_request_updates_its_report_without_change_requests() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let gh = GitHubApi::start();
    let run = |action: &str, args: &str| {
        ci_run_with(
            &h,
            &cloud,
            Some(&gh.url),
            Some(("pull_request", pull_request(&h, action, false, "Cart fix"))),
            &format!("--no-verify --plain --json {args}"),
            &[],
        )
    };
    let r = run("opened", "");
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        json_doc(&r.out)["action"],
        "lane",
        "no change request without --change-request: {}",
        r.out
    );
    assert_eq!(gh.comments().len(), 1, "{}", r.out);
    assert_eq!(cloud.count("createChangeRequest"), 0);
    // a failed run: the same comment says so
    let r = run("synchronize", "--lane not-a-lane-id");
    assert!(!r.ok, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("### bitx · ❌ `bitx ci run` failed") && body.contains("The run failed"),
        "{body}"
    );
    assert_eq!(gh.checks().last().unwrap()["conclusion"], "failure");
    // then a run with nothing new to snap: the comment is this run's again
    let r = run("synchronize", "");
    assert!(r.ok, "{}", r.out);
    assert_eq!(gh.comments().len(), 1, "{}", r.out);
    assert_eq!(gh.count("PATCH", "issues/comments/"), 2, "{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(!body.contains("failed"), "the failure is gone: {body}");
    assert!(body.contains("Nothing new to snap"), "{body}");
    let check = gh.checks().last().unwrap().clone();
    assert_eq!(
        check["head_sha"],
        git(&h, &["rev-parse", "HEAD"]),
        "{check}"
    );
    assert_ne!(check["conclusion"], "failure", "{check}");
}

/// A breaking pull request: the comment leads with the verdict and the API changes, the consumer repository named
/// with --impact-repo shows each use linked to its line, the check run fails on it (--fail-on breaking, the default)
/// with an annotation where the export was removed, and the job summary has the same report.
#[test]
fn a_breaking_pull_request_reports_its_impact_and_fails_the_check() {
    let h = repo(true);
    h.write(
        "comp1/index.js",
        "export function total() { return 1; }\nexport function legacy() { return 2; }\n",
    );
    // (a README whose code sample names it: the annotation stays on the source)
    h.write(
        "comp1/README.md",
        "# comp1\n\n```js\nlegacy();\ntotal();\n```\n",
    );
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-am", "comp1: total and legacy"]);
    git(&h, &["push", "-q", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("comp1/index.js", "export function total() { return 1; }\n");
    h.write("comp1/README.md", "# comp1\n\n```js\ntotal();\n```\n");
    git(&h, &["commit", "-q", "-am", "fix: drop legacy"]);
    // a consumer repository, read in place: its uses link to its commit on GitHub
    let consumer = h.root.join("storefront");
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(consumer.join("src/pay.ts"), "import { legacy, total } from '@ci-scope/comp1';\n\nexport const pay = () => total() + legacy();\n").unwrap();
    let cgit = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&consumer)
                .args(args)
                .env("GIT_AUTHOR_NAME", "dev")
                .env("GIT_AUTHOR_EMAIL", "dev@example.com")
                .env("GIT_COMMITTER_NAME", "dev")
                .env("GIT_COMMITTER_EMAIL", "dev@example.com")
                .output()
                .unwrap()
                .status
                .success(),
            "git {args:?}"
        )
    };
    cgit(&["init", "-q", "-b", "main"]);
    cgit(&["add", "-A"]);
    cgit(&["commit", "-q", "-m", "storefront"]);
    cgit(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/storefront.git",
    ]);
    let sha = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&consumer)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let summary = h.root.join("step-summary.md");
    let env = [
        ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
        ("GITHUB_RUN_ID", "42"),
        ("GITHUB_SERVER_URL", "https://github.com"),
    ];
    let args = format!("--no-verify --plain --impact-repo {}", consumer.display());
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Drop legacy"),
        )),
        &args,
        &env,
    );
    assert!(r.ok, "an API change never fails the run itself:\n{}", r.out);
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    let base = git(&h, &["rev-parse", "--short=7", "main"]);
    // (comp1 is 0.0.1: below 1.0 a breaking change bumps the minor, in the headline as in the Bump column)
    assert!(
        body.contains("### bitx · 🔴 1 API change · 1 breaking (minor, 0.x)")
            && body.contains("(0.x: a breaking change bumps the minor)"),
        "{body}"
    );
    assert!(
        body.contains(&format!("#### API changes · since `main @ {base}`"))
            && body.contains("| `ci-scope/comp1` | `legacy` "),
        "{body}"
    );
    assert!(body.contains("🔴 **Breaks [acme/storefront](https://github.com/acme/storefront)** · 2 uses\n\n- `legacy` was removed · 2 uses: "), "{body}");
    assert!(body.contains(&format!("[`src/pay.ts:1`](https://github.com/acme/storefront/blob/{sha}/src/pay.ts#L1), [`src/pay.ts:3`]")), "{body}");
    assert!(body.contains("```diff\n- legacy()\n```"), "{body}");
    assert!(
        body.contains("[job log](https://github.com/acme/shop/actions/runs/42)"),
        "{body}"
    );
    assert!(
        !body.contains("not-a-real-token") && !body.contains("fake-token"),
        "{body}"
    );
    // the check run: failed by the policy, the same report, the removed export annotated in the head commit
    let check = &gh.checks()[0];
    assert_eq!(
        (check["name"].as_str(), check["conclusion"].as_str()),
        (Some("bitx"), Some("failure")),
        "{check}"
    );
    assert!(
        check["output"]["title"]
            .as_str()
            .unwrap()
            .starts_with("🔴 1 API change · 1 breaking (minor, 0.x)"),
        "{check}"
    );
    assert_eq!(
        check["output"]["summary"].as_str().unwrap(),
        body.replacen("<!-- bitx-ci -->", "", 1).trim_start(),
        "{check}"
    );
    let sent: Vec<Value> = gh
        .reqs()
        .iter()
        .filter(|r| r.path.contains("/check-runs"))
        .flat_map(|r| {
            r.body["output"]["annotations"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let note = sent
        .iter()
        .find(|a| a["path"] == "comp1/index.js")
        .unwrap_or_else(|| panic!("no annotation on comp1/index.js: {sent:?}"));
    assert!(
        !sent
            .iter()
            .any(|a| a["path"].as_str().is_some_and(|p| p.ends_with("README.md"))),
        "{sent:?}"
    );
    assert_eq!(
        (
            note["start_line"].as_u64(),
            note["annotation_level"].as_str()
        ),
        (Some(1), Some("failure")),
        "{note}"
    );
    assert!(
        note["title"]
            .as_str()
            .unwrap()
            .contains("Breaking API change")
            && note["message"].as_str().unwrap().contains("legacy"),
        "{note}"
    );
    // the job summary: the same report, then the run's table
    let md = fs::read_to_string(&summary).unwrap();
    assert!(
        md.starts_with("### bitx · 🔴 1 API change · 1 breaking (minor, 0.x)")
            && md.contains("| Lane |"),
        "{md}"
    );
    // --fail-on never: the check doesn't fail on it, the annotation is a warning (a new run: its own check run)
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "synchronize", false, "Drop legacy"),
        )),
        "--no-verify --plain --fail-on never",
        &env,
    );
    assert!(r.ok, "{}", r.out);
    let check = gh.checks().last().unwrap().clone();
    assert_ne!(check["conclusion"], "failure", "{check}");
    let last = gh
        .reqs()
        .into_iter()
        .filter(|r| r.path.contains("/check-runs"))
        .last()
        .unwrap();
    assert!(
        last.body["output"]["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["annotation_level"] == "warning"),
        "{:?}",
        last.body
    );
}

// ---------------------------------------------------------------- GitLab, Azure DevOps, Bitbucket

/// One request a git host's mock got.
#[derive(Clone, Debug)]
struct HostReq {
    method: String,
    path: String,
    body: Value,
    auth: String,
}

/// A git host's REST API on 127.0.0.1 (GitLab's, Azure DevOps' or Bitbucket's, by `kind`) with state: the pull
/// request's comments (listed, created, edited) and the statuses set; the merged pull request of every commit is
/// `merged`.
struct HostApi {
    url: String,
    reqs: Arc<Mutex<Vec<HostReq>>>,
    comments: Arc<Mutex<Vec<Value>>>,
    statuses: Arc<Mutex<Vec<Value>>>,
}

fn gitlab_answer(
    comments: &mut Vec<Value>,
    statuses: &mut Vec<Value>,
    merged: &Value,
    method: &str,
    parts: &[&str],
    body: &Value,
) -> (u16, Value) {
    match (method, parts) {
        ("GET", ["api", "v4", "projects", "42"]) => (200, json!({ "default_branch": "main" })),
        ("GET", ["api", "v4", "projects", "42", "merge_requests", "7", "notes"]) => {
            (200, Value::Array(comments.clone()))
        }
        ("POST", ["api", "v4", "projects", "42", "merge_requests", "7", "notes"]) => {
            let note =
                json!({ "id": 200 + comments.len() as u64, "body": body["body"], "system": false });
            comments.push(note.clone());
            (201, note)
        }
        ("PUT", ["api", "v4", "projects", "42", "merge_requests", "7", "notes", id]) => {
            match comments.iter_mut().find(|n| n["id"].to_string() == *id) {
                Some(n) => {
                    n["body"] = body["body"].clone();
                    (200, n.clone())
                }
                None => (404, json!({ "message": "404 Not found" })),
            }
        }
        ("POST", ["api", "v4", "projects", "42", "statuses", sha]) => {
            let mut s = body.clone();
            s["sha"] = (*sha).into();
            s["id"] = (300 + statuses.len() as u64).into();
            statuses.push(s.clone());
            (201, s)
        }
        ("GET", ["api", "v4", "projects", "42", "repository", "commits", _, "merge_requests"]) => {
            (200, merged.clone())
        }
        _ => (404, json!({ "message": "404 Not found" })),
    }
}

fn azure_answer(
    comments: &mut Vec<Value>,
    statuses: &mut Vec<Value>,
    merged: &Value,
    method: &str,
    parts: &[&str],
    body: &Value,
) -> (u16, Value) {
    let Some(rest) =
        parts.strip_prefix(&["acme", "Shop", "_apis", "git", "repositories", "repo-id"][..])
    else {
        return (404, json!({ "message": "not found" }));
    };
    match (method, rest) {
        ("GET", []) => (200, json!({ "defaultBranch": "refs/heads/main" })),
        ("GET", ["pullrequests", "17"]) => (
            200,
            json!({ "pullRequestId": 17, "title": "Cart fix", "description": "Fixes the cart total." }),
        ),
        ("GET", ["pullRequests", "17", "threads"]) => (
            200,
            json!({ "value": comments.clone(), "count": comments.len() }),
        ),
        ("POST", ["pullRequests", "17", "threads"]) => {
            let thread = json!({ "id": 60 + comments.len() as u64, "status": body["status"], "comments": [{ "id": 1, "content": body["comments"][0]["content"] }] });
            comments.push(thread.clone());
            (200, thread)
        }
        ("PATCH", ["pullRequests", "17", "threads", t, "comments", "1"]) => {
            match comments.iter_mut().find(|x| x["id"].to_string() == *t) {
                Some(x) => {
                    x["comments"][0]["content"] = body["content"].clone();
                    (200, x["comments"][0].clone())
                }
                None => (404, json!({ "message": "thread not found" })),
            }
        }
        ("POST", ["pullRequests", "17", "statuses"]) => {
            let mut s = body.clone();
            s["id"] = (statuses.len() as u64 + 1).into();
            statuses.push(s.clone());
            (200, s)
        }
        ("POST", ["pullrequestquery"]) => {
            let sha = body["queries"][0]["items"][0]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let found = if body["queries"][0]["type"] == "lastMergeCommit" {
                merged.clone()
            } else {
                json!([])
            };
            (
                200,
                json!({ "queries": body["queries"], "results": [{ sha: found }] }),
            )
        }
        _ => (404, json!({ "message": "not found" })),
    }
}

fn bitbucket_answer(
    comments: &mut Vec<Value>,
    statuses: &mut Vec<Value>,
    merged: &Value,
    method: &str,
    parts: &[&str],
    body: &Value,
) -> (u16, Value) {
    let Some(rest) = parts.strip_prefix(&["2.0", "repositories", "acme", "shop"][..]) else {
        return (404, json!({ "error": { "message": "not found" } }));
    };
    match (method, rest) {
        ("GET", []) => (
            200,
            json!({ "full_name": "acme/shop", "mainbranch": { "name": "main" } }),
        ),
        ("GET", ["pullrequests", "7"]) => (
            200,
            json!({ "id": 7, "title": "Cart fix", "description": "Fixes the cart total.", "links": { "html": { "href": "https://bitbucket.org/acme/shop/pull-requests/7" } } }),
        ),
        ("GET", ["pullrequests", "7", "comments"]) => {
            (200, json!({ "values": comments.clone(), "pagelen": 100 }))
        }
        ("POST", ["pullrequests", "7", "comments"]) => {
            let c = json!({ "id": 900 + comments.len() as u64, "content": { "raw": body["content"]["raw"] } });
            comments.push(c.clone());
            (201, c)
        }
        ("PUT", ["pullrequests", "7", "comments", id]) => {
            match comments.iter_mut().find(|c| c["id"].to_string() == *id) {
                Some(c) => {
                    c["content"]["raw"] = body["content"]["raw"].clone();
                    (200, c.clone())
                }
                None => (404, json!({ "error": { "message": "no comment" } })),
            }
        }
        ("POST", ["commit", sha, "statuses", "build"]) => {
            let mut s = body.clone();
            s["sha"] = (*sha).into();
            statuses.push(s.clone());
            (201, s)
        }
        ("GET", ["commit", _, "pullrequests"]) => (200, json!({ "values": merged })),
        _ => (404, json!({ "error": { "message": "not found" } })),
    }
}

impl HostApi {
    fn start(kind: &'static str, merged: Value) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (reqs, comments, statuses) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        );
        let (rec, cs, ss) = (reqs.clone(), comments.clone(), statuses.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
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
                    if lower.starts_with("authorization:")
                        || lower.starts_with("private-token:")
                        || lower.starts_with("job-token:")
                    {
                        auth = h.trim().to_string();
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let mut parts = first.split_whitespace();
                let req = HostReq {
                    method: parts.next().unwrap_or_default().into(),
                    path: parts.next().unwrap_or_default().into(),
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                    auth,
                };
                rec.lock().unwrap().push(req.clone());
                let path = req.path.split('?').next().unwrap_or_default().to_string();
                let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                let (mut c, mut s) = (cs.lock().unwrap(), ss.lock().unwrap());
                let (status, resp) = match kind {
                    "gitlab" => {
                        gitlab_answer(&mut c, &mut s, &merged, &req.method, &segs, &req.body)
                    }
                    "azure" => azure_answer(&mut c, &mut s, &merged, &req.method, &segs, &req.body),
                    _ => bitbucket_answer(&mut c, &mut s, &merged, &req.method, &segs, &req.body),
                };
                drop((c, s));
                let resp = resp.to_string();
                let mut out = stream;
                let _ = write!(out, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        HostApi {
            url,
            reqs,
            comments,
            statuses,
        }
    }

    fn reqs(&self) -> Vec<HostReq> {
        self.reqs.lock().unwrap().clone()
    }

    fn count(&self, method: &str, contains: &str) -> usize {
        self.reqs()
            .iter()
            .filter(|r| r.method == method && r.path.contains(contains))
            .count()
    }

    fn comments(&self) -> Vec<Value> {
        self.comments.lock().unwrap().clone()
    }

    fn statuses(&self) -> Vec<Value> {
        self.statuses.lock().unwrap().clone()
    }
}

/// The run's arguments, with `--change-request` (change requests are opt-in; these tests drive them) unless the test
/// asks for a `--plain` run.
fn with_change_request(args: &str) -> Vec<String> {
    let mut v: Vec<String> = args
        .split_whitespace()
        .filter(|a| *a != "--plain")
        .map(String::from)
        .collect();
    if !args.split_whitespace().any(|a| a == "--plain") {
        v.push("--change-request".into());
    }
    v
}

/// Every CI provider's variables are dropped from the inherited environment: a run sees only the job it's given.
fn is_ci_var(k: &str) -> bool {
    [
        "GITHUB_",
        "GITLAB_",
        "CI_",
        "BUILD_",
        "SYSTEM_",
        "BITBUCKET_",
        "BITX_GITLAB_",
        "BITX_AZURE_",
        "BITX_BITBUCKET_",
        "BITX_GIT_CONTEXT",
    ]
    .iter()
    .any(|p| k.starts_with(p))
        || k == "TF_BUILD"
}

/// `bitx ci run <args>` as a GitLab, Azure Pipelines or Bitbucket job with `vars`, against the mocks.
fn provider_run(h: &Helper, cloud: &Cloud, vars: &[(&str, String)], args: &str) -> Run {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(["ci", "run"])
        .args(with_change_request(args))
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BIT_CONFIG_SYMPHONY_URL", &cloud.url)
        .env("BIT_CONFIG_USER_TOKEN", "fake-token")
        .env_remove("BIT_CLOUD_TOKEN")
        .env_remove("BIT_CLOUD_ID_TOKEN")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
        .env_remove("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .env_remove("BIT_CONFIG_CLOUD_DOMAIN")
        .env_remove("BITX_CR_GIT_SOURCE")
        .env_remove("CIRCLE_BRANCH")
        .env_remove("BITX_DEBUG");
    for (k, _) in std::env::vars().filter(|(k, _)| is_ci_var(k)) {
        c.env_remove(k);
    }
    c.envs(vars.iter().map(|(k, v)| (*k, v.as_str())));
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

fn owned(vars: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    vars.iter()
        .map(|(k, v)| (&*Box::leak(k.to_string().into_boxed_str()), v.to_string()))
        .collect()
}

fn gitlab_job(api: &HostApi, extra: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = owned(&[
        ("GITLAB_CI", "true"),
        ("CI_PROJECT_ID", "42"),
        ("CI_PROJECT_PATH", "acme/shop"),
        ("CI_SERVER_URL", "https://gitlab.com"),
        ("CI_SERVER_HOST", "gitlab.com"),
        ("CI_DEFAULT_BRANCH", "main"),
        (
            "CI_PIPELINE_URL",
            "https://gitlab.com/acme/shop/-/pipelines/9",
        ),
        ("BITX_GITLAB_TOKEN", "not-a-real-token"),
    ]);
    v.push(("BITX_GITLAB_API_URL", format!("{}/api/v4", api.url)));
    v.extend(owned(extra));
    v
}

fn gitlab_mr(h: &Helper, api: &HostApi) -> Vec<(&'static str, String)> {
    let head = git(h, &["rev-parse", "HEAD"]);
    gitlab_job(
        api,
        &[
            ("CI_PIPELINE_SOURCE", "merge_request_event"),
            ("CI_COMMIT_SHA", &head),
            ("CI_MERGE_REQUEST_IID", "7"),
            ("CI_MERGE_REQUEST_TITLE", "Cart fix"),
            ("CI_MERGE_REQUEST_DESCRIPTION", "Fixes the cart total."),
            ("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME", "fix/cart"),
            ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "main"),
            (
                "CI_MERGE_REQUEST_PROJECT_URL",
                "https://gitlab.com/acme/shop",
            ),
        ],
    )
}

fn azure_job(api: &HostApi, extra: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = owned(&[
        ("TF_BUILD", "True"),
        ("SYSTEM_COLLECTIONURI", "https://dev.azure.com/acme/"),
        ("SYSTEM_TEAMPROJECT", "Shop"),
        ("BUILD_REPOSITORY_NAME", "shop"),
        ("BUILD_REPOSITORY_ID", "repo-id"),
        ("BUILD_REPOSITORY_PROVIDER", "TfsGit"),
        ("BUILD_BUILDID", "55"),
        ("SYSTEM_ACCESSTOKEN", "not-a-real-token"),
    ]);
    v.push(("BITX_AZURE_API_URL", format!("{}/acme", api.url)));
    v.extend(owned(extra));
    v
}

fn azure_pr(h: &Helper, api: &HostApi) -> Vec<(&'static str, String)> {
    let head = git(h, &["rev-parse", "HEAD"]);
    azure_job(
        api,
        &[
            ("BUILD_REASON", "PullRequest"),
            ("BUILD_SOURCEBRANCH", "refs/pull/17/merge"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTID", "17"),
            ("SYSTEM_PULLREQUEST_SOURCEBRANCH", "refs/heads/fix/cart"),
            ("SYSTEM_PULLREQUEST_TARGETBRANCH", "refs/heads/main"),
            ("SYSTEM_PULLREQUEST_SOURCECOMMITID", &head),
        ],
    )
}

fn bitbucket_job(api: &HostApi, extra: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let mut v = owned(&[
        ("BITBUCKET_BUILD_NUMBER", "42"),
        ("BITBUCKET_REPO_FULL_NAME", "acme/shop"),
        ("BITBUCKET_WORKSPACE", "acme"),
        (
            "BITBUCKET_GIT_HTTP_ORIGIN",
            "http://bitbucket.org/acme/shop",
        ),
        ("BITX_BITBUCKET_TOKEN", "not-a-real-token"),
    ]);
    v.push(("BITX_BITBUCKET_API_URL", format!("{}/2.0", api.url)));
    v.extend(owned(extra));
    v
}

fn bitbucket_pr(h: &Helper, api: &HostApi) -> Vec<(&'static str, String)> {
    let head = git(h, &["rev-parse", "HEAD"]);
    bitbucket_job(
        api,
        &[
            ("BITBUCKET_BRANCH", "fix/cart"),
            ("BITBUCKET_COMMIT", &head),
            ("BITBUCKET_PR_ID", "7"),
            ("BITBUCKET_PR_DESTINATION_BRANCH", "main"),
        ],
    )
}

/// The merged pull request of the default branch's push, as each host's API answers it.
fn merged_answer(kind: &str) -> Value {
    match kind {
        "gitlab" => {
            json!([{ "iid": 7, "state": "merged", "source_branch": "fix/cart", "target_branch": "main", "merged_at": "2026-11-01T00:00:00Z" }])
        }
        "azure" => {
            json!([{ "pullRequestId": 17, "status": "completed", "sourceRefName": "refs/heads/fix/cart", "targetRefName": "refs/heads/main", "closedDate": "2026-11-01T00:00:00Z" }])
        }
        _ => {
            json!([{ "id": 7, "state": "MERGED", "source": { "branch": { "name": "fix/cart" } }, "destination": { "branch": { "name": "main" } } }])
        }
    }
}

/// A pull request's `ci run --wait` on a provider: the CR opened, the one comment created while running then edited
/// with the result, the status set running then passed; the next push edits the same comment. Returns the comment.
fn reports_on_the_pull_request(
    kind: &'static str,
    job: fn(&Helper, &HostApi) -> Vec<(&'static str, String)>,
) -> (Helper, Cloud, HostApi, String) {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "RUNNING", "SUCCESS"], vec![]);
    let api = HostApi::start(kind, merged_answer(kind));
    let r = provider_run(
        &h,
        &cloud,
        &job(&h, &api),
        "--no-verify --wait --wait-interval 50ms",
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("→ lane + change request") && r.out.contains("change request #1 created"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("runs no pipeline for") && r.out.contains("a deleted branch"),
        "{}",
        r.out
    );
    let cr = &cloud.crs()[0];
    assert_eq!(cr["name"], "Cart fix", "{}", r.out);
    assert!(
        cr["description"]
            .as_str()
            .unwrap()
            .starts_with("Fixes the cart total."),
        "{cr}"
    );
    let comments = api.comments();
    assert_eq!(comments.len(), 1, "{}", r.out);
    let statuses = api.statuses();
    assert_eq!(statuses.len(), 2, "running, then the result: {}", r.out);
    // the next push: the comment found by its marker and edited, not a second one
    change(&h, "more");
    git(&h, &["commit", "-q", "-am", "fix: more"]);
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let r = provider_run(
        &h,
        &cloud,
        &job(&h, &api),
        "--no-verify --wait --wait-interval 50ms",
    );
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("'s comment updated"), "{}", r.out);
    assert_eq!(api.comments().len(), 1, "{}", r.out);
    let body = match kind {
        "azure" => api.comments()[0]["comments"][0]["content"]
            .as_str()
            .unwrap()
            .to_string(),
        "bitbucket" => api.comments()[0]["content"]["raw"]
            .as_str()
            .unwrap()
            .to_string(),
        _ => api.comments()[0]["body"].as_str().unwrap().to_string(),
    };
    assert!(
        body.contains("✅ Ripple CI passed") && body.contains("| `ci-scope/comp1` |"),
        "{body}"
    );
    assert!(
        api.reqs()
            .iter()
            .all(|r| r.auth.contains("not-a-real-token")),
        "{:?}",
        api.reqs()
    );
    (h, cloud, api, body)
}

/// After the pull request's run: merged into main with a message that doesn't name the branch, then the push to
/// main's run - the merged pull request found through the host's API, its change request closed as merged, its lane
/// archived.
fn merges_on_the_push_to_main(
    h: &Helper,
    cloud: &Cloud,
    kind: &str,
    job: &dyn Fn(&str) -> Vec<(&'static str, String)>,
) -> String {
    git(h, &["checkout", "-q", "main"]);
    git(
        h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Cart fix (squashed)",
        ],
    );
    git(h, &["push", "-q", "origin", "main"]);
    let sha = git(h, &["rev-parse", "HEAD"]);
    let r = provider_run(h, cloud, &job(&sha), "");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("→ merge") && r.out.contains("tagged 1 component"),
        "{}",
        r.out
    );
    let host = match kind {
        "gitlab" => "GitLab",
        "azure" => "Azure DevOps",
        _ => "Bitbucket",
    };
    assert!(
        r.out
            .contains(&format!("found source branch from {host}: fix/cart")),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("change request #1 closed as merged"),
        "{}",
        r.out
    );
    assert!(remote_lanes(h).is_empty(), "{}", r.out);
    assert_eq!(cloud.crs()[0]["status"], "CLOSED");
    r.out
}

#[test]
fn gitlab_merge_request_reports_and_the_push_to_main_merges() {
    let (h, cloud, api, body) = reports_on_the_pull_request("gitlab", gitlab_mr);
    assert!(body.starts_with("<!-- bitx-ci -->"), "{body}");
    let s = api.statuses();
    let head = git(&h, &["rev-parse", "HEAD"]);
    assert_eq!(
        (s[0]["name"].as_str(), s[0]["state"].as_str()),
        (Some("bitx"), Some("running")),
        "{s:?}"
    );
    assert_eq!(s[1]["state"], "success");
    assert_eq!(s.last().unwrap()["sha"], head.as_str());
    assert!(
        s[0]["target_url"].as_str().unwrap().ends_with(JOB_SLUG),
        "{s:?}"
    );
    assert!(
        api.reqs().iter().all(|r| r
            .auth
            .to_lowercase()
            .starts_with("private-token: not-a-real-token")),
        "{:?}",
        api.reqs()
    );
    let desc = cloud.crs()[0]["description"].as_str().unwrap().to_string();
    assert!(
        desc.contains("GitLab merge request [!7](https://gitlab.com/acme/shop/-/merge_requests/7)"),
        "{desc}"
    );

    let job = |sha: &str| {
        gitlab_job(
            &api,
            &[
                ("CI_PIPELINE_SOURCE", "push"),
                ("CI_COMMIT_BRANCH", "main"),
                ("CI_COMMIT_SHA", sha),
                ("BITX_GIT_CONTEXT_PROVIDERS", "all"),
                ("BITX_DEBUG", "1"),
            ],
        )
    };
    let out = merges_on_the_push_to_main(&h, &cloud, "gitlab", &job);
    assert!(
        api.count("GET", "/repository/commits/") >= 1,
        "{:?}",
        api.reqs()
    );
    // behind the switch, the export's git context is GitLab's, with the merged merge request
    assert!(
        out.contains(r#""provider":"gitlab""#) && out.contains(r#""prNumber":7"#),
        "{out}"
    );
    let desc = cloud.crs()[0]["description"].as_str().unwrap().to_string();
    assert!(desc.contains("Merged in git (pull request #7"), "{desc}");
}

/// On GitLab, a failed build's errors go to the job log, to the merge request's comment and - the ones with a file
/// and line - to the job's Code Quality report.
#[test]
fn gitlab_gets_a_failed_builds_errors_in_its_code_quality_report() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "FAILURE"], vec![]);
    cloud.ripple_log(Some(pipeline_log(vec![
        "index.js(1,7): error TS2322: Type 'string' is not assignable to type 'number'.".into(),
    ])));
    let api = HostApi::start("gitlab", merged_answer("gitlab"));
    let report = h.root.join("gl-code-quality-report.json");
    let mut vars = gitlab_mr(&h, &api);
    vars.push((
        "BITX_CODEQUALITY_REPORT",
        report.to_string_lossy().to_string(),
    ));
    let r = provider_run(&h, &cloud, &vars, "--no-verify --wait --wait-interval 50ms");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("✖ ci-scope/comp1 · TypeScript")
            && r.out.contains("index.js(1,7): error TS2322"),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("comp1/index.js:1:7: error TS2322: Type 'string' is not assignable"),
        "{}",
        r.out
    );
    let entries: Vec<Value> = serde_json::from_str(
        &fs::read_to_string(&report).unwrap_or_else(|e| panic!("{e}: {}", r.out)),
    )
    .unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["location"]["path"] == "comp1/index.js"
                && e["location"]["lines"]["begin"] == 1
                && e["check_name"] == "TS2322"),
        "{entries:?}"
    );
    let body = api.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("<details><summary>❌ `ci-scope/comp1` · TypeScript</summary>")
            && body.contains("error TS2322"),
        "{body}"
    );
}

#[test]
fn gitlab_git_context_is_off_without_the_switch_and_job_token_posts_nothing() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["SUCCESS"], vec![]);
    let api = HostApi::start("gitlab", json!([]));
    let mut vars: Vec<(&'static str, String)> = gitlab_mr(&h, &api)
        .into_iter()
        .filter(|(k, _)| *k != "BITX_GITLAB_TOKEN")
        .collect();
    vars.push(("CI_JOB_TOKEN", "job-token".into()));
    vars.push(("BITX_DEBUG", "1".into()));
    let r = provider_run(&h, &cloud, &vars, "--no-verify --wait --wait-interval 50ms");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out
            .contains(r#"export push-options: {"origin":"export"}"#),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("aren't posted: no BITX_GITLAB_TOKEN: CI_JOB_TOKEN can't write"),
        "{}",
        r.out
    );
    assert!(
        api.comments().is_empty() && api.statuses().is_empty(),
        "{:?}",
        api.reqs()
    );
}

#[test]
fn azure_pull_request_reports_and_the_push_to_main_merges() {
    let (h, cloud, api, body) = reports_on_the_pull_request("azure", azure_pr);
    assert!(body.starts_with("[//]: # (bitx-ci)"), "{body}");
    assert_eq!(api.comments()[0]["status"], "closed");
    let s = api.statuses();
    assert_eq!(
        (s[0]["state"].as_str(), s[1]["state"].as_str()),
        (Some("pending"), Some("succeeded")),
        "{s:?}"
    );
    assert_eq!(
        s[0]["context"],
        json!({ "name": "bitx", "genre": "bitx-ci" })
    );
    assert!(
        api.reqs().iter().all(|r| r
            .auth
            .eq_ignore_ascii_case("Authorization: Bearer not-a-real-token")
            && r.path.contains("api-version=7.0")),
        "{:?}",
        api.reqs()
    );
    // the pull request's title and description came from the API (Azure's variables don't carry them)
    assert_eq!(api.count("GET", "/pullrequests/17"), 2);
    let desc = cloud.crs()[0]["description"].as_str().unwrap().to_string();
    assert!(desc.contains("Azure DevOps pull request [#17](https://dev.azure.com/acme/Shop/_git/shop/pullrequest/17)"), "{desc}");
    let job = |sha: &str| {
        azure_job(
            &api,
            &[
                ("BUILD_REASON", "IndividualCI"),
                ("BUILD_SOURCEBRANCH", "refs/heads/main"),
                ("BUILD_SOURCEBRANCHNAME", "main"),
                ("BUILD_SOURCEVERSION", sha),
            ],
        )
    };
    merges_on_the_push_to_main(&h, &cloud, "azure", &job);
    assert!(
        api.count("POST", "/pullrequestquery") >= 1,
        "{:?}",
        api.reqs()
    );
    // the default branch from the API: Azure's variables don't name it
    assert!(
        api.reqs().iter().any(|r| r.method == "GET"
            && r.path
                .starts_with("/acme/Shop/_apis/git/repositories/repo-id?")),
        "{:?}",
        api.reqs()
    );
}

#[test]
fn bitbucket_pull_request_reports_and_the_push_to_main_merges() {
    let (h, cloud, api, body) = reports_on_the_pull_request("bitbucket", bitbucket_pr);
    assert!(
        body.starts_with("[//]: # (bitx-ci)") && !body.contains("<sub>"),
        "{body}"
    );
    let s = api.statuses();
    let head = git(&h, &["rev-parse", "HEAD"]);
    assert_eq!(
        (s[0]["state"].as_str(), s[1]["state"].as_str()),
        (Some("INPROGRESS"), Some("SUCCESSFUL")),
        "{s:?}"
    );
    assert_eq!(
        (s[0]["key"].as_str(), s[0]["name"].as_str()),
        (Some("bitx-ci"), Some("bitx"))
    );
    assert_eq!(s.last().unwrap()["sha"], head.as_str());
    assert!(
        api.reqs().iter().all(|r| r
            .auth
            .eq_ignore_ascii_case("Authorization: Bearer not-a-real-token")),
        "{:?}",
        api.reqs()
    );
    let desc = cloud.crs()[0]["description"].as_str().unwrap().to_string();
    assert!(
        desc.contains(
            "Bitbucket pull request [#7](https://bitbucket.org/acme/shop/pull-requests/7)"
        ),
        "{desc}"
    );
    let job = |sha: &str| {
        bitbucket_job(
            &api,
            &[("BITBUCKET_BRANCH", "main"), ("BITBUCKET_COMMIT", sha)],
        )
    };
    merges_on_the_push_to_main(&h, &cloud, "bitbucket", &job);
    assert!(
        api.count("GET", "/pullrequests") >= 1 && api.count("GET", "/commit/") >= 1,
        "{:?}",
        api.reqs()
    );
}

// ---------------------------------------------------------------- manifest mode: the release pull request

/// A manifest-mode npm workspace (no .bitmap) with a bare origin: `a` and `b` (on `a`), tagged and exported once,
/// committed and pushed.
fn manifest_repo() -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "package.json",
        &pretty(json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })),
    );
    h.write(
        "packages/a/package.json",
        &pretty(json!({ "name": "a", "version": "1.0.0", "main": "index.ts" })),
    );
    h.write(
        "packages/a/index.ts",
        "export function add(x: number, y: number): number { return x + y; }\n",
    );
    h.write("packages/b/package.json", &pretty(json!({ "name": "b", "version": "1.0.0", "main": "index.ts", "dependencies": { "a": "^1.0.0" } })));
    h.write(
        "packages/b/index.ts",
        "import { add } from 'a';\nexport const b = (): number => add(1, 2);\n",
    );
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    h.bit("tag -m initial");
    h.bit("export");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["remote", "set-head", "origin", "main"]);
    h
}

fn lock_entry(lock: &str, dir: &str) -> Value {
    let v: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    v["components"][dir].clone()
}

/// Manifest mode releases through a release pull request: a merge opens it with the next versions in the files
/// (nothing tagged, nothing pushed to main); merging it tags exactly those versions and exports, still pushing
/// nothing to main; the next merge's release pull request carries the lock settled.
#[test]
fn manifest_mode_releases_through_a_release_pull_request() {
    let h = manifest_repo();
    let initial = lock_entry(&h.read("bit.lock"), "packages/a")["version"]
        .as_str()
        .unwrap()
        .to_string();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let run = |what: &str| {
        let sha = git(&h, &["rev-parse", "HEAD"]);
        let r = ci_run_with(
            &h,
            &cloud,
            Some(&gh.url),
            Some(("push", push("main"))),
            "--skip-install --release-mode pr",
            &[("GITHUB_SHA", sha.as_str())],
        );
        assert!(r.ok, "{what}:\n{}", r.out);
        eprintln!("==== {what}\n{}", r.out);
        // each CI job starts from a clean checkout of the pushed commit
        git(&h, &["reset", "-q", "--hard"]);
        r.out
    };

    // a feature merged: new API in a
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let merged = git(&h, &["rev-parse", "HEAD"]);
    let out = run("the feature's merge");
    assert!(!out.contains("tagged"), "a merge tags nothing:\n{out}");
    assert_eq!(
        git(&h, &["ls-remote", "origin", "refs/heads/main"])
            .split_whitespace()
            .next(),
        Some(merged.as_str()),
        "nothing pushed to main:\n{out}"
    );
    let pulls = gh.pulls();
    assert_eq!(pulls.len(), 1, "{out}");
    assert_eq!(
        (pulls[0]["head"].as_str(), pulls[0]["base"].as_str()),
        (Some("bitx/release"), Some("main"))
    );
    let next_a = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/a",
    )["nextVersion"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    let next_b = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/b",
    )["nextVersion"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(next_a, initial);
    assert!(
        git(&h, &["show", "origin/bitx/release:packages/a/package.json"])
            .contains(&format!("\"version\": \"{next_a}\""))
    );
    assert!(
        git(&h, &["show", "origin/bitx/release:packages/b/package.json"])
            .contains(&format!("\"version\": \"{next_b}\""))
    );
    let title = pulls[0]["title"].as_str().unwrap();
    assert!(
        title.contains(&format!("a {next_a}")) && title.contains(&format!("b {next_b}")),
        "{title}"
    );
    eprintln!(
        "==== the release pull request\n{}\n\n{}",
        pulls[0]["title"].as_str().unwrap(),
        pulls[0]["body"].as_str().unwrap()
    );
    assert!(
        pulls[0]["body"]
            .as_str()
            .unwrap()
            .contains("dependency bumped"),
        "{}",
        pulls[0]["body"]
    );

    // a second merge before releasing: the same pull request, regenerated
    h.write("packages/a/README.md", "# a\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "docs: a readme"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = run("the second merge");
    assert_eq!(gh.pulls().len(), 1, "one release pull request:\n{out}");
    assert!(out.contains("pull request #40 updated"), "{out}");

    // merging the release pull request releases exactly its versions
    git(&h, &["fetch", "-q", "origin"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "release (#40)",
            "origin/bitx/release",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let release = git(&h, &["rev-parse", "HEAD"]);
    let out = run("the release pull request's merge");
    assert!(out.contains("tagged 2 components"), "{out}");
    assert!(
        out.contains(&format!("a@{next_a}")) && out.contains(&format!("b@{next_b}")),
        "{out}"
    );
    assert!(out.contains("exported 2 components"), "{out}");
    assert_eq!(
        git(&h, &["ls-remote", "origin", "refs/heads/main"])
            .split_whitespace()
            .next(),
        Some(release.as_str()),
        "nothing pushed to main:\n{out}"
    );
    assert_eq!(
        gh.pulls()[0]["state"],
        "closed",
        "nothing left to release closes it:\n{out}"
    );

    // a rerun of the same push releases nothing twice
    let out = run("the rerun");
    assert!(!out.contains("tagged"), "{out}");
    assert!(out.contains("2 soft tag(s) already released"), "{out}");

    // a developer who pulled the release: a local tag settles the released soft tags, tagging nothing again
    let local = h.bit("tag -m again");
    assert!(
        !local.contains(&format!("a@{next_a}")) && !local.contains("→ "),
        "{local}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // the next merge: its release pull request carries the lock settled (a's released version, no soft tag)
    h.write("packages/b/index.ts", "import { add, sub } from 'a';\nexport const b = (): number => add(1, 2);\nexport const c = (): number => sub(3, 2);\n");
    git(&h, &["commit", "-q", "-am", "feat: c"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = run("the next merge");
    git(&h, &["fetch", "-q", "origin"]);
    let lock = git(&h, &["show", "origin/bitx/release:bit.lock"]);
    assert_eq!(
        lock_entry(&lock, "packages/a")["version"],
        next_a.as_str(),
        "{lock}\n{out}"
    );
    assert!(
        lock_entry(&lock, "packages/a")["nextVersion"].is_null(),
        "{lock}"
    );
    assert!(
        lock_entry(&lock, "packages/b")["nextVersion"]["version"].is_string(),
        "{lock}"
    );
    assert_eq!(gh.pulls().len(), 2, "a new release pull request:\n{out}");
}

/// The version in bit.lock of the package at `dir`, and its next patch, minor and major.
fn lock_versions(h: &Helper, dir: &str) -> (String, String, String, String) {
    let v = lock_entry(&h.read("bit.lock"), dir)["version"]
        .as_str()
        .unwrap()
        .to_string();
    let n: Vec<u64> = v.split('.').map(|p| p.parse().unwrap()).collect();
    (
        v.clone(),
        format!("{}.{}.{}", n[0], n[1], n[2] + 1),
        format!("{}.{}.0", n[0], n[1] + 1),
        format!("{}.0.0", n[0] + 1),
    )
}

/// A push to main in release-PR mode, as its CI job runs it from a clean checkout of the pushed commit.
fn release_run(h: &Helper, cloud: &Cloud, gh: &GitHubApi, what: &str) -> String {
    let sha = git(h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        h,
        cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode pr",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{what}:\n{}", r.out);
    eprintln!("==== {what}\n{}", r.out);
    git(h, &["reset", "-q", "--hard"]);
    r.out
}

/// The release pull request merged, as GitHub merges it: its branch into main, pushed.
fn merge_release_pull_request(h: &Helper) {
    git(h, &["fetch", "-q", "origin"]);
    git(
        h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "release (#40)",
            "origin/bitx/release",
        ],
    );
    git(h, &["push", "-q", "origin", "main"]);
}

/// A pull request's run (`fix/cart` → main) in release-PR mode.
fn release_mode_pr_run(h: &Helper, cloud: &Cloud, gh: &GitHubApi, title: &str) -> String {
    let r = ci_run_with(
        h,
        cloud,
        Some(&gh.url),
        Some(("pull_request", pull_request(h, "opened", false, title))),
        "--no-verify --skip-install --release-mode pr",
        &[],
    );
    assert!(r.ok, "{}", r.out);
    eprintln!("==== the pull request {title}\n{}", r.out);
    r.out
}

/// The release pull request's merge released `a` and `b`; then its run is rerun (`GITHUB_RUN_ATTEMPT` 2) with
/// `--wait`, nothing left to export, against a failed release job on main whose CI graph built `job_ids(released)`
/// (`released`: the merge's versions, `id@version`).
fn rerun_of_a_release(job_ids: impl Fn(&[String]) -> Vec<String>) -> (Run, Cloud) {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the feature's merge");
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(out.contains("tagged 2 components"), "{out}");
    let lock = h.read("bit.lock");
    let released: Vec<String> = ["packages/a", "packages/b"]
        .iter()
        .map(|d| {
            let e = lock_entry(&lock, d);
            format!(
                "{}@{}",
                e["id"].as_str().unwrap(),
                e["nextVersion"]["version"].as_str().unwrap()
            )
        })
        .collect();
    cloud.ripple_release(vec!["FAILURE"], job_ids(&released));
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode pr --wait --wait-timeout 20s --wait-interval 50ms",
        &[("GITHUB_SHA", sha.as_str()), ("GITHUB_RUN_ATTEMPT", "2")],
    );
    assert!(
        r.out.contains("2 soft tag(s) already released") && !r.out.contains("tagged 2"),
        "{}",
        r.out
    );
    (r, cloud)
}

/// A rerun of a release whose Ripple CI job is proven to be that release's (it built every released version): a
/// failed build fails the rerun under `--wait`, as it did the first attempt.
#[test]
fn a_releases_rerun_fails_on_its_own_failed_ripple_build() {
    let (r, _) = rerun_of_a_release(|released| released.to_vec());
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("the Ripple CI build of the release failed"),
        "{}",
        r.out
    );
}

/// A rerun whose latest release job on main built other versions (another release's, an older one): a warning only,
/// never the run's failure nor a wait.
#[test]
fn a_releases_rerun_only_warns_on_an_unrelated_failed_ripple_build() {
    let (r, _) = rerun_of_a_release(|released| {
        released
            .iter()
            .map(|v| format!("{}@9.9.9", v.split('@').next().unwrap()))
            .collect()
    });
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("::warning title=Ripple CI not checked for the rerun::this rerun released nothing new, and the latest Ripple CI release build of ci-scope failed"), "{}", r.out);
    assert!(
        !r.out.contains("the Ripple CI build of the release failed") && !r.out.contains("⏳"),
        "{}",
        r.out
    );
}

/// After a release pull request's merge released its versions (bit.lock keeps their soft tags: nothing is committed
/// back), they're the current versions: status shows nothing modified, and a later unrelated pull request snaps only
/// its own change - not the released components again. The release pull request's commit gets its "bitx" check from
/// the run that pushed it (GitHub runs no workflow for a push made with GITHUB_TOKEN).
#[test]
fn after_a_release_an_unrelated_pull_request_snaps_nothing_released() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = release_run(&h, &cloud, &gh, "the feature's merge");
    // the release pull request's commit has its "bitx" check, a success
    git(&h, &["fetch", "-q", "origin"]);
    let release_sha = git(&h, &["rev-parse", "origin/bitx/release"]);
    let checks = gh.checks();
    let check = checks
        .iter()
        .find(|c| c["head_sha"] == release_sha.as_str())
        .unwrap_or_else(|| {
            panic!("no check on the release pull request's commit {release_sha}: {checks:?}\n{out}")
        });
    assert_eq!(
        (check["name"].as_str(), check["conclusion"].as_str()),
        (Some("bitx"), Some("success")),
        "{check}"
    );
    assert!(
        out.contains("posted on the release pull request's commit"),
        "{out}"
    );

    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(out.contains("tagged 2 components"), "{out}");
    // bit.lock as main has it: the released versions still as soft tags
    assert!(
        lock_entry(&h.read("bit.lock"), "packages/a")["nextVersion"].is_object(),
        "{}",
        h.read("bit.lock")
    );
    let st = h.json("status");
    assert_eq!(
        st["modifiedComponents"],
        json!([]),
        "released components aren't modified: {st}"
    );
    assert_eq!(
        st["softTaggedComponents"],
        json!([]),
        "released soft tags are settled: {st}"
    );
    let human = h.bit("status");
    assert!(
        !human.contains("modified") && !human.contains("breaking"),
        "{human}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // an unrelated pull request: only b's own change is snapped
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write(
        "packages/b/index.ts",
        "import { add } from 'a';\nexport const b = (): number => add(1, 2);\n// tidy\n",
    );
    git(&h, &["commit", "-q", "-am", "fix: tidy b"]);
    // (a CI job's fresh checkout: its status block already shows the released versions, not changes since the
    // previous ones)
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Tidy b");
    let status_block = out
        .split("Workspace Status")
        .nth(1)
        .and_then(|s| s.split("::endgroup::").next())
        .unwrap_or_default();
    assert!(
        !status_block.contains("soft-tagged")
            && !status_block.contains("behind")
            && !status_block.contains("● a"),
        "the status block before the import:\n{status_block}\n{out}"
    );
    assert!(
        out.contains("snapped 1 component") && out.contains("◆ ci-scope/b"),
        "{out}"
    );
    assert!(
        !out.contains("◆ ci-scope/a"),
        "a was released: not snapped again\n{out}"
    );
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(
        body.contains("| `ci-scope/b` |") && !body.contains("| `ci-scope/a` |"),
        "{body}"
    );
}

/// A deletion alone is a release: merged, it opens the release pull request (listed as a deletion), and merging that
/// tags the deletion and exports it. bit.lock then drops the deleted package, and later pull requests don't snap the
/// deletion again.
#[test]
fn a_deletion_alone_is_released_through_the_release_pull_request() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let (b, b_patch, _, _) = lock_versions(&h, "packages/b");
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = release_run(&h, &cloud, &gh, "the deletion's merge");
    assert!(
        !out.contains("clean — nothing to tag or export") && out.contains("soft-removed"),
        "the status view shows the deletion:\n{out}"
    );
    let pulls = gh.pulls();
    assert_eq!(
        pulls.len(),
        1,
        "a release pull request for the deletion:\n{out}"
    );
    let title = pulls[0]["title"].as_str().unwrap();
    let body = pulls[0]["body"].as_str().unwrap();
    git(&h, &["fetch", "-q", "origin"]);
    // the release pull request's commit keeps the pending deletion in bit.lock, with its next version (a patch)
    let released = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/b",
    );
    assert_eq!(
        (
            released["version"].as_str(),
            released["nextVersion"]["version"].as_str()
        ),
        (Some(b.as_str()), Some(b_patch.as_str())),
        "a deletion is a patch: {released}"
    );
    assert!(title.contains(&format!("b {b_patch} (deleted)")), "{title}");
    assert!(
        body.contains(&format!(
            "| `ci-scope/b` | `{b}` → **`{b_patch}`** | 🗑️ deleted |"
        )),
        "{body}"
    );

    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(
        out.contains("tagged 1 component") && out.contains("(deleted)"),
        "{out}"
    );
    let remote: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !remote.contains(&format!("{R}/b")) && remote.contains(&format!("{R}/a")),
        "{remote:?}"
    );
    // the export confirmed, the settle takes b out of the tracked components (bit.lock keeps a record of the released
    // deletion - where it was, for a recovery); a status sees nothing to delete
    let st = h.json("status");
    assert_eq!(st["locallySoftRemoved"], json!([]), "{st}");
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        (
            b["deleted"].as_bool(),
            b["id"].as_str(),
            b["version"].as_str()
        ),
        (
            Some(true),
            Some(format!("{R}/b").as_str()),
            Some(b_patch.as_str())
        ),
        "{}",
        h.read("bit.lock")
    );
    // (a fresh clone's status doesn't fetch the record's version: it's no component - only a's)
    fresh_scope(&h);
    let st = h.run("status");
    assert!(st.ok && !st.out.contains("fetching 2"), "{}", st.out);
    git(&h, &["reset", "-q", "--hard"]);
    // a rerun from a fresh checkout (bit.lock still has the pending deletion) releases nothing twice
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a rerun");
    assert!(!out.contains("tagged"), "{out}");

    // a later pull request: the released deletion isn't snapped again
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/a/README.md", "# a\n");
    h.write(
        "packages/a/index.ts",
        "export function add(x: number, y: number): number { return x + y; }\n// tidy\n",
    );
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "fix: tidy a"]);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Tidy a");
    assert!(
        out.contains("◆ ci-scope/a") && !out.contains("(deleted)"),
        "{out}"
    );
}

/// A CI job's local scope: a fresh checkout has none of the objects (the remote stays configured, as bit.cloud is).
fn fresh_scope(h: &Helper) {
    let dot_bit = h.ws.join(".bit");
    let scope_json = fs::read_to_string(dot_bit.join("scope.json")).unwrap();
    fs::remove_dir_all(&dot_bit).unwrap();
    fs::create_dir_all(dot_bit.join("objects")).unwrap();
    fs::write(dot_bit.join("scope.json"), scope_json).unwrap();
}

/// The open release pull request (the mock keeps closed ones).
fn open_release_pull(gh: &GitHubApi) -> Value {
    gh.pulls()
        .into_iter()
        .rev()
        .find(|p| p["state"] != "closed")
        .unwrap_or_else(|| panic!("no open release pull request: {:?}", gh.pulls()))
}

/// A pull request's run from a fresh checkout after a release pull request's merge released its soft tags (bit.lock
/// isn't committed back): the import lists the released versions - the soft tags are settled before it - not the
/// versions bit.lock had before the release, shown as old ones.
#[test]
fn a_pull_request_after_a_release_imports_the_released_versions() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let (initial, ..) = lock_versions(&h, "packages/a");
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the feature's merge");
    git(&h, &["fetch", "-q", "origin"]);
    let next_a = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/a",
    )["nextVersion"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(
        out.contains(&format!("a@{next_a}")) && out.contains("exported"),
        "{out}"
    );

    fresh_scope(&h);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/b/README.md", "# b\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "docs: b"]);
    let out = release_mode_pr_run(&h, &cloud, &gh, "docs: b");
    let first_import = out.split("Workspace Status").next().unwrap();
    assert!(
        first_import.contains("soft tag(s) already released"),
        "settled before the import:\n{out}"
    );
    assert!(
        !first_import.contains(&format!("{R}/a@{initial}")),
        "the version before the release isn't imported as current:\n{out}"
    );
    for line in first_import.lines().filter(|l| l.contains('↓')) {
        assert!(
            line.contains("(latest)") && !line.contains("deleted"),
            "{line}\n{out}"
        );
    }
}

/// A package first released through the release pull request - new until then: bit.lock has no version for it, only
/// its soft tag - is settled like the others in the next CI job (a fresh checkout), and deleting it afterwards is
/// detected and released through the next release pull request, whose merge leaves main's bit.lock without it.
#[test]
fn a_package_first_released_by_the_release_pull_request_is_settled_and_its_deletion_released() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "packages/c/package.json",
        &pretty(json!({ "name": "c", "version": "0.0.0", "main": "index.ts" })),
    );
    h.write("packages/c/index.ts", "export const c = (): number => 3;\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: c"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the new package's merge");
    git(&h, &["fetch", "-q", "origin"]);
    let planned = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/c",
    );
    assert_eq!(planned["version"], "", "{planned}");
    let next_c = planned["nextVersion"]["version"]
        .as_str()
        .unwrap_or_else(|| panic!("{planned}"))
        .to_string();
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(
        out.contains(&format!("{R}/c@{next_c}")) && out.contains("exported"),
        "{out}"
    );
    // main's bit.lock: c's entry as the release pull request wrote it (nothing is committed back)
    assert_eq!(
        lock_entry(&git(&h, &["show", "HEAD:bit.lock"]), "packages/c")["version"],
        ""
    );

    // the next job, from a fresh checkout: c is settled at its released version with the others
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a rerun from a fresh checkout");
    assert!(
        out.contains("soft tag(s) already released") && out.contains(&format!("{R}/c@{next_c}")),
        "{out}"
    );
    assert!(out.contains("clean — nothing to tag or export"), "{out}");
    assert!(!out.contains("tagged"), "{out}");
    // and a fresh clone's import settles it too, and imports it
    fresh_scope(&h);
    h.bit("import");
    let c = lock_entry(&h.read("bit.lock"), "packages/c");
    assert_eq!(
        (c["version"].as_str(), c["exported"].as_bool()),
        (Some(next_c.as_str()), Some(true)),
        "{c}"
    );
    assert!(c["nextVersion"].is_null(), "{c}");
    let st = h.json("status");
    assert_eq!(
        (
            &st["newComponents"],
            &st["modifiedComponents"],
            &st["softTaggedComponents"]
        ),
        (&json!([]), &json!([]), &json!([])),
        "{st}"
    );
    git(&h, &["reset", "-q", "--hard"]);
    // asked for by id, it's imported - not refused as a new component never exported
    fresh_scope(&h);
    let r = h.run(&format!("import {R}/c"));
    assert!(r.ok && !r.out.contains("not exported"), "{}", r.out);
    git(&h, &["reset", "-q", "--hard"]);

    // deleting it: the pull request snaps the deletion on its lane
    fresh_scope(&h);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    git(&h, &["rm", "-rq", "packages/c"]);
    git(&h, &["commit", "-q", "-m", "chore: c removed"]);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Remove c");
    assert!(
        out.contains(&format!("{R}/c")) && out.contains("(deleted)"),
        "the deletion is snapped:\n{out}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // merged: the release pull request lists the deletion, a patch
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "chore: c removed (#8)",
            "fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the deletion's merge");
    let n: Vec<u64> = next_c.split('.').map(|p| p.parse().unwrap()).collect();
    let c_patch = format!("{}.{}.{}", n[0], n[1], n[2] + 1);
    let pull = open_release_pull(&gh);
    assert!(
        pull["title"]
            .as_str()
            .unwrap()
            .contains(&format!("c {c_patch} (deleted)")),
        "{pull}\n{out}"
    );

    // merging it releases the deletion; main's bit.lock (the release pull request's commit) has no entry for it
    merge_release_pull_request(&h);
    let merged_lock = git(&h, &["show", "HEAD:bit.lock"]);
    assert_eq!(
        lock_entry(&merged_lock, "packages/c")["nextVersion"]["version"],
        c_patch.as_str(),
        "the pending deletion, in bit.lock:\n{merged_lock}"
    );
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the deletion's release");
    assert!(
        out.contains("tagged 1 component")
            && out.contains(&format!("{R}/c@{c_patch}"))
            && out.contains("(deleted)"),
        "{out}"
    );
    let remote: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !remote.contains(&format!("{R}/c")) && remote.contains(&format!("{R}/a")),
        "{remote:?}"
    );
    // a rerun releases nothing twice
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the rerun of the deletion's release");
    assert!(!out.contains("tagged"), "{out}");
}

/// A fresh clone after a release pull request's release (bit.lock still has the released soft tags): `bitx install`
/// settles them as the CI import does, so status shows the released versions - not changes since the previous ones,
/// nor a breaking one.
#[test]
fn a_fresh_clone_after_a_release_installs_and_shows_the_released_versions() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    // a breaking change in a (sub replaces add's second export)
    h.write("packages/a/index.ts", "export function add(x: number, y: number, z = 0): number { return x + y + z; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the feature's merge");
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(out.contains("tagged 2 components"), "{out}");
    git(&h, &["reset", "-q", "--hard"]);
    let lock = h.read("bit.lock");
    let next_a = lock_entry(&lock, "packages/a")["nextVersion"]["version"]
        .as_str()
        .unwrap_or_else(|| panic!("{lock}"))
        .to_string();

    // a fresh clone: status before anything is fetched doesn't call the released versions changes
    fresh_scope(&h);
    let human = strip_ansi(&h.bit("status"));
    assert!(
        !human.contains("modified") && !human.contains("breaking"),
        "{human}"
    );
    git(&h, &["reset", "-q", "--hard"]);
    // read-only (an IDE's status): nothing written, bit.lock keeps its soft tags
    fresh_scope(&h);
    let out = h
        .command("status --json")
        .env("BITX_READ_ONLY", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        h.read("bit.lock"),
        lock,
        "a read-only status writes nothing"
    );
    // offline: nothing settled, and the lookup isn't skipped next time - back online, a status settles them
    fresh_scope(&h);
    let scope_json = h.read(".bit/scope.json");
    let mut offline: Value = serde_json::from_str(&scope_json).unwrap();
    offline["remotes"][R] = json!("http://127.0.0.1:1");
    h.write(
        ".bit/scope.json",
        &serde_json::to_string_pretty(&offline).unwrap(),
    );
    h.run("status --json");
    assert!(
        lock_entry(&h.read("bit.lock"), "packages/a")["nextVersion"].is_object(),
        "offline: nothing settled\n{}",
        h.read("bit.lock")
    );
    // (no answer is remembered for a few minutes - status runs often: a status right after doesn't ask again)
    let unanswered = h.ws.join(".bit/cache/nbit/lookups-unanswered");
    assert!(unanswered.is_file(), "the unanswered lookup is remembered");
    h.write(".bit/scope.json", &scope_json);
    h.run("status --json");
    assert!(
        lock_entry(&h.read("bit.lock"), "packages/a")["nextVersion"].is_object(),
        "not asked again yet\n{}",
        h.read("bit.lock")
    );
    // (those minutes passed)
    fs::remove_file(&unanswered).unwrap();
    assert!(h.run("status --json").ok);
    assert_eq!(
        lock_entry(&h.read("bit.lock"), "packages/a")["version"],
        next_a.as_str(),
        "online again: settled\n{}",
        h.read("bit.lock")
    );
    git(&h, &["reset", "-q", "--hard"]);
    // install settles them
    fresh_scope(&h);
    h.bit("install");
    let a = lock_entry(&h.read("bit.lock"), "packages/a");
    assert_eq!(a["version"], next_a.as_str(), "{a}");
    assert!(a["nextVersion"].is_null(), "{a}");
    let st = h.json("status");
    assert_eq!(
        (&st["modifiedComponents"], &st["softTaggedComponents"]),
        (&json!([]), &json!([])),
        "{st}"
    );
    let human = strip_ansi(&h.bit("status"));
    assert!(
        !human.contains("modified")
            && !human.contains("breaking")
            && !human.contains("soft-tagged"),
        "{human}"
    );
}

/// A release pull request's merge whose run didn't finish (cancelled by the next merge's): the next merge's run still
/// releases the deletion the release commit took out of bit.lock.
#[test]
fn a_deletion_whose_release_run_was_cancelled_is_released_by_the_next_merge() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let (_, b_patch, _, _) = lock_versions(&h, "packages/b");
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the deletion's merge");
    // the release pull request merged; its run is cancelled before it starts
    merge_release_pull_request(&h);
    // another merge right after it
    h.write("packages/a/README.md", "# a\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "docs: a readme"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the next merge's run");
    assert!(
        out.contains(&format!("{R}/b@{b_patch}")) && out.contains("(deleted)"),
        "the deletion is released:\n{out}"
    );
    let remote: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!remote.contains(&format!("{R}/b")), "{remote:?}");
    // and the run after it doesn't release it again, nor mention it
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a rerun");
    assert!(!out.contains("tagged") && !out.contains("◆"), "{out}");
}

/// A repository with an older release history (a released deletion whose entry an older bitx kept in bit.lock with a
/// later soft tag, then dropped by a later release pull request's commit, merged with a merge commit): no run ever
/// releases that deletion again - a deletion its scope already records, at any version, is never planned - and the
/// runs stay green.
#[test]
fn an_old_release_commit_never_re_releases_a_released_deletion() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let entry_b = lock_entry(&h.read("bit.lock"), "packages/b");
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the deletion's merge");
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the deletion's release");
    assert!(
        out.contains("tagged 1 component") && out.contains("(deleted)"),
        "{out}"
    );
    // an older bitx kept the released deletion's entry in main's bit.lock
    let set_b = |h: &Helper, e: Option<&Value>| {
        let mut lock: Value = {
            let t = h.read("bit.lock");
            serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
        };
        let c = lock["components"].as_object_mut().unwrap();
        match e {
            Some(e) => {
                c.insert("packages/b".into(), e.clone());
            }
            None => {
                c.shift_remove("packages/b");
            }
        }
        h.write(
            "bit.lock",
            &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
        );
    };
    // (with a soft tag of a later version than the deletion's: what a history-reading run restored - a deletion it
    // must never release again)
    let mut kept = entry_b.clone();
    kept["nextVersion"] = json!({ "version": "1.0.2", "message": "release" });
    kept["config"] = json!({ "teambit.component/remove": { "removed": true } });
    set_b(&h, Some(&kept));
    git(
        &h,
        &[
            "commit",
            "-q",
            "-am",
            "chore: bit.lock as an older bitx left it",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    // a release pull request's commit (the release branch's, by Bit CI) dropped it; merged with a merge commit
    git(&h, &["checkout", "-q", "-b", "old-release"]);
    set_b(&h, None);
    let out = Command::new("git")
        .args(["commit", "-q", "-am", "release: 2 components"])
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "Bit CI")
        .env("GIT_AUTHOR_EMAIL", "bit-ci[bot]@bit.cloud")
        .env("GIT_COMMITTER_NAME", "Bit CI")
        .env("GIT_COMMITTER_EMAIL", "bit-ci[bot]@bit.cloud")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge pull request #35 from acme/bitx/release",
            "old-release",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    // the run on that leftover, then later merges: nothing re-released, every run green
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the leftover's merge");
    assert!(
        !out.contains(&format!("{R}/b@")) && !out.contains("tagged"),
        "b's deletion isn't released again:\n{out}"
    );
    for (i, what) in ["the old release's merge", "a later merge", "another merge"]
        .iter()
        .enumerate()
    {
        if i > 0 {
            h.write("packages/a/README.md", &format!("# a {i}\n"));
            git(&h, &["add", "-A"]);
            git(&h, &["commit", "-q", "-m", &format!("docs: a {i}")]);
            git(&h, &["push", "-q", "origin", "main"]);
        }
        fresh_scope(&h);
        let out = release_run(&h, &cloud, &gh, what);
        assert!(
            !out.contains(&format!("{R}/b@"))
                && !out.contains("(deleted)")
                && !out.contains("tagged"),
            "{what}: b's deletion isn't released again:\n{out}"
        );
    }
}

/// A recovery whose bit.lock entry is behind its scope (its version older than the head, which records the
/// deletion): the pending recovery (`removed: false`) is kept - it's released only once the version it's on is the
/// head, or the head isn't a deletion.
#[test]
fn a_recovery_behind_a_deleted_head_stays_pending() {
    let h = manifest_repo();
    let entry_b = lock_entry(&h.read("bit.lock"), "packages/b");
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    let out = h.bit("tag -m deleted");
    assert!(
        out.contains("(deleted)") || out.contains("deleted"),
        "{out}"
    );
    h.bit("export");
    // b back, its bit.lock entry still at its version before the deletion, marked for recovery
    git(&h, &["checkout", "HEAD~1", "--", "packages/b"]);
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    let mut e = entry_b.clone();
    e["config"] = json!({ "teambit.component/remove": { "removed": false } });
    lock["components"]["packages/b"] = e;
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    h.json("status");
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        b["config"]["teambit.component/remove"]["removed"], false,
        "the recovery is still pending: {b}"
    );
}

/// The guard against deleting twice doesn't fail open: when the local scope can't say whether a component's head is
/// a deletion (its head's Version isn't here), its deletion isn't recorded - it says why.
#[test]
fn a_deletion_whose_head_state_is_unknown_is_not_recorded() {
    let h = manifest_repo();
    let head = main_head(&h, "b");
    fs::remove_file(
        h.ws.join(".bit")
            .join("objects")
            .join(&head[..2])
            .join(&head[2..]),
    )
    .unwrap();
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    let r = h.run("tag -m deleted");
    assert!(
        !r.out.contains("(deleted)"),
        "no deletion recorded on an unknown head:\n{}",
        r.out
    );
    assert!(
        r.out
            .contains("whether it's already deleted on its scope is unknown"),
        "says why:\n{}",
        r.out
    );
}

/// How a release pull request is merged.
#[derive(Clone, Copy)]
enum MergeStyle {
    /// a merge commit (the release branch's commit is its second parent)
    MergeCommit,
    /// squashed, with only the pull request's title as the message
    SquashTitleOnly,
    /// rebased: the release commit replayed on main
    Rebase,
}

/// pnpm mode (pnpm-lock.yaml the package lockfile), committed and pushed.
fn pnpm_mode(h: &Helper) {
    let ws = h.read("workspace.jsonc");
    h.write(
        "workspace.jsonc",
        &ws.replacen(
            "\"teambit.dependencies/dependency-resolver\": {",
            "\"teambit.dependencies/dependency-resolver\": {\n    \"lockfile\": \"pnpm\",",
            1,
        ),
    );
    assert!(
        h.read("workspace.jsonc").contains("\"lockfile\": \"pnpm\""),
        "{}",
        h.read("workspace.jsonc")
    );
    h.bit("install");
    assert!(
        h.ws.join("pnpm-lock.yaml").is_file(),
        "pnpm mode writes pnpm-lock.yaml"
    );
    git(h, &["add", "-A"]);
    git(h, &["commit", "-q", "-m", "chore: pnpm-lock.yaml"]);
    git(h, &["push", "-q", "origin", "main"]);
}

/// A deletion released through the release pull request merged as `style` (in pnpm mode: pnpm-lock.yaml the package
/// lockfile): the pending deletion lives in bit.lock and is released from it exactly once; a rerun tags nothing.
fn a_deletion_is_released_once(style: MergeStyle, pnpm: bool) {
    let h = manifest_repo();
    if pnpm {
        pnpm_mode(&h);
    }
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let (_, b_patch, _, _) = lock_versions(&h, "packages/b");
    git(&h, &["rm", "-rq", "packages/b"]);
    if pnpm {
        // (the pull request deleting b updates pnpm-lock.yaml, as its author's install does: b's importer goes)
        h.bit("install");
        h.bit("install --frozen");
        git(&h, &["add", "-A"]);
    }
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the deletion's merge");
    let title = open_release_pull(&gh)["title"]
        .as_str()
        .unwrap()
        .to_string();
    git(&h, &["fetch", "-q", "origin"]);
    match style {
        MergeStyle::MergeCommit => merge_release_pull_request(&h),
        MergeStyle::SquashTitleOnly => {
            git(&h, &["merge", "-q", "--squash", "origin/bitx/release"]);
            git(&h, &["commit", "-q", "-m", &format!("{title} (#40)")]);
            git(&h, &["push", "-q", "origin", "main"]);
        }
        MergeStyle::Rebase => {
            git(&h, &["cherry-pick", "origin/bitx/release"]);
            git(&h, &["push", "-q", "origin", "main"]);
        }
    }
    // main's bit.lock has the pending deletion
    assert_eq!(
        lock_entry(&git(&h, &["show", "HEAD:bit.lock"]), "packages/b")["nextVersion"]["version"],
        b_patch.as_str()
    );
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the release's run");
    assert!(
        out.contains("tagged 1 component")
            && out.contains(&format!("{R}/b@{b_patch}"))
            && out.contains("(deleted)"),
        "{out}"
    );
    let remote: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!remote.contains(&format!("{R}/b")), "{remote:?}");
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a rerun");
    // (bit.lock still carries the released deletion until the next release pull request: settled, not tagged)
    assert!(!out.contains("tagged") && !out.contains("◆"), "{out}");
    // a dry run on main once the release happened writes nothing (bit.lock's settle included)
    git(&h, &["reset", "-q", "--hard"]);
    fresh_scope(&h);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode pr --dry-run",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        git(&h, &["status", "--porcelain"]),
        "",
        "a dry run writes nothing:\n{}",
        r.out
    );
    if pnpm {
        // pnpm-lock.yaml stays consistent: a frozen install passes after the release
        git(&h, &["reset", "-q", "--hard"]);
        h.bit("install --frozen");
    }
}

#[test]
fn a_deletion_released_by_a_merge_committed_release_pull_request_is_released_once() {
    a_deletion_is_released_once(MergeStyle::MergeCommit, false);
}

#[test]
fn a_deletion_released_by_a_squash_merge_with_only_the_title_is_released_once() {
    a_deletion_is_released_once(MergeStyle::SquashTitleOnly, false);
}

#[test]
fn a_deletion_released_by_a_rebase_merged_release_pull_request_is_released_once() {
    a_deletion_is_released_once(MergeStyle::Rebase, false);
}

#[test]
fn a_deletion_in_pnpm_mode_is_released_once() {
    a_deletion_is_released_once(MergeStyle::MergeCommit, true);
}

/// A pull request that drops a package's bit.lock entry along with its directory (not a release commit) releases
/// nothing when merged: no deletion is tagged, none bypasses the release pull request.
#[test]
fn a_pull_request_dropping_a_lock_entry_releases_nothing() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    git(&h, &["rm", "-rq", "packages/b"]);
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    lock["components"]
        .as_object_mut()
        .unwrap()
        .shift_remove("packages/b");
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    git(&h, &["add", "-A"]);
    git(
        &h,
        &["commit", "-q", "-m", "chore: b removed, its entry too"],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let out = release_run(&h, &cloud, &gh, "the merge");
    assert!(
        !out.contains("tagged") && !out.contains("(deleted)"),
        "{out}"
    );
    assert!(
        gh.pulls().iter().all(|p| !p["title"]
            .as_str()
            .unwrap_or_default()
            .contains("(deleted)")),
        "{:?}",
        gh.pulls()
    );
    let remote: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        remote.contains(&format!("{R}/b")),
        "nothing released: {remote:?}"
    );
}

/// A new package whose id another component already has, at the version of its soft tag (a name used before, a
/// package moved from elsewhere): that version isn't its own, so the settle leaves it new with its soft tag.
#[test]
fn a_new_package_is_not_settled_at_another_components_version() {
    let h = manifest_repo();
    // the remote has ci-scope/d@0.0.1 - another workspace's component, other files
    let other = h.another_workspace("other", R);
    other.write("d/index.js", "module.exports = () => 'not this one';\n");
    other.bit("add d");
    other.bit("tag -m other");
    other.bit("export");
    // here, a new package d, soft-tagged 0.0.1 as a release pull request writes it
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "packages/d/package.json",
        &pretty(json!({ "name": "d", "version": "0.0.0", "main": "index.ts" })),
    );
    h.write("packages/d/index.ts", "export const d = (): number => 4;\n");
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    lock["components"]["packages/d"] = json!({ "id": format!("{R}/d"), "version": "", "nextVersion": { "version": "0.0.1", "message": "release" } });
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: d"]);
    fresh_scope(&h);
    h.bit("import");
    h.json("status");
    let d = lock_entry(&h.read("bit.lock"), "packages/d");
    assert_eq!(
        (d["version"].as_str(), d["exported"].as_bool()),
        (Some(""), None),
        "not settled at another component's version: {d}"
    );
    assert_eq!(d["nextVersion"]["version"], "0.0.1", "{d}");
}

/// A single-package repository (its package at the root): a keyword bumps that package - the comment's bump and the
/// merge's tag agree.
#[test]
fn a_keyword_in_a_single_package_repository_bumps_its_package() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "package.json",
        &pretty(json!({ "name": "solo", "version": "1.0.0", "main": "index.ts" })),
    );
    h.write(
        "index.ts",
        "export function add(x: number, y: number): number { return x + y; }\n",
    );
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    h.bit("tag -m initial");
    h.bit("export");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["remote", "set-head", "origin", "main"]);
    let lock: Value =
        serde_json::from_str(&h.read("bit.lock")[h.read("bit.lock").find('{').unwrap()..]).unwrap();
    let (dir, entry) = lock["components"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .map(|(d, e)| (d.clone(), e.clone()))
        .unwrap_or_else(|| panic!("{lock}"));
    let v = entry["version"].as_str().unwrap().to_string();
    let n: Vec<u64> = v.split('.').map(|p| p.parse().unwrap()).collect();
    let minor = format!("{}.{}.0", n[0], n[1] + 1);
    // the pull request: a tidy, its title asking for a minor
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write(
        "index.ts",
        "export function add(x: number, y: number): number { return x + y; }\n// tidy\n",
    );
    git(&h, &["commit", "-q", "-am", "chore: tidy"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Tidy BIT-BUMP-MINOR"),
        )),
        "--no-verify --skip-install --release-mode on-merge",
        &[],
    );
    assert!(r.ok, "{}", r.out);
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(
        body.contains(&format!("**minor** · {v} → {minor}")),
        "the comment promises a minor:\n{body}\n{}",
        r.out
    );
    // merged with a merge commit carrying the title: the tag is that minor
    git(&h, &["reset", "-q", "--hard"]);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #7 from acme/fix/cart\n\nTidy BIT-BUMP-MINOR",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode on-merge",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains(&format!("@{minor}")),
        "the merge tags the minor the comment promised:\n{}",
        r.out
    );
    let lock = h.read("bit.lock");
    assert!(
        lock_entry(&lock, &dir)["version"].as_str() == Some(minor.as_str())
            || lock.contains(&minor),
        "{lock}"
    );
}

/// A component deleted on the remote, re-added by a pull request: its report says it's deleted on bit.cloud and how
/// to recover it; recovered, it's snapped on the branch's lane, and the report's bump - a feature: the recovery
/// re-adds its API - is what the release pull request then tags.
#[test]
fn a_component_deleted_on_the_remote_and_re_added_says_so_and_bumps_as_the_release_does() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let comment = |gh: &GitHubApi| {
        gh.comments()
            .last()
            .map(|c| c["body"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default()
    };
    let before_delete = git(&h, &["rev-parse", "HEAD"]);
    // b deleted and released
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the deletion's merge");
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the release pull request's merge");
    assert!(out.contains("(deleted)"), "{out}");
    git(&h, &["reset", "-q", "--hard"]);
    // a pull request bringing b back
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    git(&h, &["checkout", &before_delete, "--", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "revert: b back"]);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Bring b back");
    let body = comment(&gh);
    // (the release took b's entry out of main's bit.lock, so b comes back as a package added after its deletion was
    // released: recovered by the next tag, as on a merge that releases - else the comment says how to recover it)
    let auto = body.contains("♻️ 1 recovered");
    assert!(
        body.contains("deleted on bit.cloud")
            && (auto || body.contains(&format!("bitx recover {R}/b"))),
        "the deletion is said, with how to recover:\n{body}\n{out}"
    );
    assert!(auto || !body.contains("changed since"), "{body}");
    // recovered: released again, bumped from its last version
    let _ = h.run(&format!("recover {R}/b"));
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "--allow-empty", "-m", "recover b"]);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Bring b back");
    let body = comment(&gh);
    // the recovery is on the branch's lane (snapped by this run, or by the first, which recovered it already): the
    // pull request builds what merging releases
    assert!(
        (out.contains(&format!("◆ {R}/b")) || body.contains("has this commit's changes already"))
            && !body.contains("not created")
            && !body.contains("changes no component"),
        "{body}\n{out}"
    );
    assert!(
        body.contains("**♻️ Recovered**")
            && body.contains("♻️ 1 recovered")
            && !body.contains("Nothing to snap: this pull request changes no component"),
        "{body}\n{out}"
    );
    // (the version merging tags: the API table's bump - a recovery re-adds its API - else the recovery's line)
    let row = body
        .lines()
        .find(|l| l.starts_with(&format!("| `{R}/b` |")))
        .map(String::from)
        .unwrap_or_else(|| {
            body.split("**♻️ Recovered**")
                .nth(1)
                .unwrap_or_default()
                .to_string()
        });
    let promised = row
        .split(" → ")
        .nth(1)
        .map(|v| {
            v.split(|c: char| !(c.is_ascii_digit() || c == '.'))
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default();
    assert!(!promised.is_empty(), "the version merging tags: {body}");
    // (a recovery re-adds its API: a feature, as `bitx impact` says - not "no public API changes")
    assert!(
        body.contains("minor")
            && !body.contains("major ·")
            && !body.contains("No public API changes"),
        "{body}"
    );
    // merged: the release pull request tags what the report said
    git(&h, &["reset", "-q", "--hard"]);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #36 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let out = release_run(&h, &cloud, &gh, "the recovery's merge");
    git(&h, &["fetch", "-q", "origin"]);
    let released = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/b",
    );
    assert_eq!(
        released["nextVersion"]["version"].as_str(),
        Some(promised.as_str()),
        "{released}\n{out}"
    );
    // the recovery released: status no longer says b is restored, and bit.lock drops the marker
    merge_release_pull_request(&h);
    let out = release_run(&h, &cloud, &gh, "the recovery's release");
    assert!(out.contains(&format!("{R}/b@{promised}")), "{out}");
    let st = strip_ansi(&h.bit("status"));
    assert!(!st.contains("restored"), "{st}");
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert!(b["config"]["teambit.component/remove"].is_null(), "{b}");
}

/// A semver's next minor.
fn next_minor(v: &str) -> String {
    let n: Vec<u64> = v.split('.').map(|p| p.parse().unwrap()).collect();
    format!("{}.{}.0", n[0], n[1] + 1)
}

/// A semver's next patch.
fn next_patch(v: &str) -> String {
    let n: Vec<u64> = v.split('.').map(|p| p.parse().unwrap()).collect();
    format!("{}.{}.{}", n[0], n[1], n[2] + 1)
}

/// `b` deleted and the deletion released through the release pull request (pnpm mode or not): the repository, its
/// mocks, the commit before the deletion and the version the deletion was released as.
fn released_deletion_of_b(pnpm: bool) -> (Helper, Cloud, GitHubApi, String, String) {
    released_deletion_of_b_with(pnpm, false)
}

/// [`released_deletion_of_b`]; `two_files`: b has a second file, released before the deletion.
fn released_deletion_of_b_with(
    pnpm: bool,
    two_files: bool,
) -> (Helper, Cloud, GitHubApi, String, String) {
    let h = manifest_repo();
    if pnpm {
        pnpm_mode(&h);
    }
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    if two_files {
        h.write(
            "packages/b/util.ts",
            "export const util = (): number => 7;\n",
        );
        git(&h, &["add", "-A"]);
        git(&h, &["commit", "-q", "-m", "feat: b util"]);
        git(&h, &["push", "-q", "origin", "main"]);
        release_run(&h, &cloud, &gh, "b util's merge");
        merge_release_pull_request(&h);
        fresh_scope(&h);
        release_run(&h, &cloud, &gh, "b util's release");
        git(&h, &["reset", "-q", "--hard"]);
    }
    // (b's version as released: bit.lock may still have it as a soft tag, which a status settles)
    fresh_scope(&h);
    h.bit("import");
    h.json("status");
    let (_, b_deleted, _, _) = lock_versions(&h, "packages/b");
    git(&h, &["reset", "-q", "--hard"]);
    let before_delete = git(&h, &["rev-parse", "HEAD"]);
    git(&h, &["rm", "-rq", "packages/b"]);
    if pnpm {
        h.bit("install");
        git(&h, &["add", "-A"]);
    }
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "the deletion's merge");
    merge_release_pull_request(&h);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the deletion's release");
    assert!(
        out.contains(&format!("{R}/b@{b_deleted}")) && out.contains("(deleted)"),
        "{out}"
    );
    git(&h, &["reset", "-q", "--hard"]);
    (h, cloud, gh, before_delete, b_deleted)
}

fn remote_ids(h: &Helper) -> Vec<String> {
    h.json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

/// How a developer brings back a component whose deletion was released.
#[derive(Clone, Copy, PartialEq)]
enum Recovery {
    /// `bitx recover <id>` alone: the files come back from the scope
    Plain,
    /// its files checked out from before the deletion first, then `bitx recover <id>`
    FilesFirst,
}

/// A component deleted on the remote, recovered on a fresh clone's branch: `bitx recover` asks the remote (the local
/// scope has none of it), writes the files back when they're missing, and puts the entry on the deleted head. The
/// pull request snaps nothing unrelated and says merging releases the recovery; merged, main's runs stay green and
/// the release pull request tags the version after the deletion's. Deleting it again then releases that deletion,
/// once.
fn a_recovery_after_a_released_deletion_is_released_from_the_deleted_head(
    how: Recovery,
    pnpm: bool,
) {
    let (h, cloud, gh, before_delete, b_deleted) = released_deletion_of_b(pnpm);
    // a developer's fresh clone, on a branch
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    fresh_scope(&h);
    h.bit("install");
    if how == Recovery::FilesFirst {
        git(&h, &["checkout", &before_delete, "--", "packages/b"]);
    }
    if how == Recovery::Plain && pnpm {
        // (no record of where it was: bit.lock's record of the deletion dropped - it goes under the workspace's
        // package globs, packages/*)
        let mut lock: Value = {
            let t = h.read("bit.lock");
            serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
        };
        lock["components"]
            .as_object_mut()
            .unwrap()
            .shift_remove("packages/b");
        h.write(
            "bit.lock",
            &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
        );
    } else if how == Recovery::Plain {
        // bit.lock keeps the released deletion's record: where it was
        let rec = lock_entry(&h.read("bit.lock"), "packages/b");
        assert_eq!(
            rec["deleted"].as_bool(),
            Some(true),
            "{}",
            h.read("bit.lock")
        );
    }
    if how == Recovery::Plain {
        // `--path` outside the workspace, through `..`, into a component's directory or a non-empty one: refused,
        // nothing written
        h.write("other/keep.txt", "x\n");
        let lock = h.read("bit.lock");
        for bad in [
            "/private/tmp/elsewhere",
            "../elsewhere",
            "packages/a",
            "packages/a/sub",
            "other",
            "*",
        ] {
            let r = if bad == "*" {
                h.run(&format!("recover {R}/* --path packages/b"))
            } else {
                h.run(&format!("recover {R}/b --path {bad}"))
            };
            assert!(!r.ok, "--path {bad} is refused:\n{}", r.out);
            assert_eq!(h.read("bit.lock"), lock, "nothing written for --path {bad}");
        }
        assert!(!h.ws.join("packages/b").exists());
        fs::remove_dir_all(h.ws.join("other")).unwrap();
    }
    // (plain: back where bit.lock recorded it, else under the package globs - no --path needed)
    let r = h.run(&format!("recover {R}/b"));
    assert!(
        r.ok && r.out.contains("recovered") && !r.out.contains("wasn't deleted"),
        "{}",
        r.out
    );
    assert!(
        h.ws.join("packages/b/index.ts").is_file()
            && h.ws.join("packages/b/package.json").is_file(),
        "the files are back:\n{}",
        r.out
    );
    if how == Recovery::Plain {
        assert!(
            r.out.contains("restored in packages/b"),
            "says where:\n{}",
            r.out
        );
        // its package.json, from what its version records
        let pj: Value = serde_json::from_str(&h.read("packages/b/package.json")).unwrap();
        assert_eq!(pj["name"], "b", "{pj}");
        assert!(pj["dependencies"]["a"].is_string(), "{pj}");
        // the version bit.lock records (the deleted head)
        assert_eq!(pj["version"].as_str(), Some(b_deleted.as_str()), "{pj}");
    }
    if pnpm {
        // recover's install kept pnpm-lock.yaml in step: a frozen install passes
        h.bit("install --frozen");
    }
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        b["version"].as_str(),
        Some(b_deleted.as_str()),
        "on the deleted head: {b}\n{}",
        r.out
    );
    assert_eq!(
        b["config"]["teambit.component/remove"]["removed"], false,
        "{b}"
    );
    // (and `checkout head` finds it: it's at the head already)
    let r = h.run(&format!("checkout head {R}/b"));
    assert!(
        r.ok && !r.out.contains("no workspace component matches"),
        "{}",
        r.out
    );
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "revert: b back"]);
    git(&h, &["reset", "-q", "--hard"]);

    // the pull request: the recovery, nothing else snapped
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Bring b back");
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    // the recovery is snapped on the lane (the pull request builds what merging releases), nothing else
    assert!(
        out.contains(&format!("◆ {R}/b")) && body.contains("♻️ 1 recovered"),
        "{body}\n{out}"
    );
    assert!(
        !out.contains(&format!("◆ {R}/a")) && !out.contains("main moved since the branch forked"),
        "{out}"
    );
    assert!(
        !body.contains("No public API changes"),
        "a recovery re-adds its API: {body}"
    );
    let promised = next_minor(&b_deleted);
    assert!(
        body.contains(&format!("{b_deleted} → {promised}")),
        "bumped from the deletion's version: {body}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // merged: main's run plans the recovery, its release tags the version after the deletion's
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix/cart",
            "-m",
            "Merge pull request #36 from acme/fix/cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the recovery's merge");
    assert!(!out.contains("older than the latest"), "{out}");
    git(&h, &["fetch", "-q", "origin"]);
    let planned = lock_entry(
        &git(&h, &["show", "origin/bitx/release:bit.lock"]),
        "packages/b",
    );
    assert_eq!(
        planned["nextVersion"]["version"].as_str(),
        Some(promised.as_str()),
        "{planned}\n{out}"
    );
    merge_release_pull_request(&h);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the recovery's release");
    assert!(
        out.contains(&format!("{R}/b@{promised}"))
            && !out.contains(&format!("{R}/b@{promised} (deleted)")),
        "{out}"
    );
    assert!(
        remote_ids(&h).contains(&format!("{R}/b")),
        "b is back on its scope"
    );
    // the next run: settled, nothing tagged again
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a rerun");
    assert!(!out.contains("tagged"), "{out}");
    // the branch as it was (bit.lock: the recovery pending on the deleted head) after the recovery's release: its
    // recovery is done - onto the released version, the marker gone
    git(&h, &["checkout", "-q", "fix/cart"]);
    fresh_scope(&h);
    h.bit("import");
    h.json("status");
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        b["version"].as_str(),
        Some(promised.as_str()),
        "the released recovery's version: {b}"
    );
    assert!(b["config"]["teambit.component/remove"].is_null(), "{b}");
    git(&h, &["reset", "-q", "--hard"]);
    git(&h, &["checkout", "-q", "main"]);

    // deleted again: released once, as the version after the recovery's
    let again = next_patch(&promised);
    git(&h, &["rm", "-rq", "packages/b"]);
    if pnpm {
        h.bit("install");
        git(&h, &["add", "-A"]);
    }
    git(&h, &["commit", "-q", "-m", "chore: b removed again"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    release_run(&h, &cloud, &gh, "the second deletion's merge");
    let pull = open_release_pull(&gh);
    assert!(
        pull["title"]
            .as_str()
            .unwrap()
            .contains(&format!("b {again} (deleted)")),
        "{pull}"
    );
    merge_release_pull_request(&h);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the second deletion's release");
    assert!(
        out.contains(&format!("{R}/b@{again}")) && out.contains("(deleted)"),
        "{out}"
    );
    assert!(!remote_ids(&h).contains(&format!("{R}/b")), "deleted again");
    fresh_scope(&h);
    let out = release_run(
        &h,
        &cloud,
        &gh,
        "the rerun of the second deletion's release",
    );
    assert!(!out.contains("tagged"), "{out}");
    // a stale branch still recovering b (from before the recovery's release): its recovery was released, and b
    // deleted again since - it isn't moved onto the new deletion and recovered again
    git(&h, &["checkout", "-q", "fix/cart"]);
    fresh_scope(&h);
    h.bit("import");
    h.json("status");
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_ne!(
        b["version"].as_str(),
        Some(again.as_str()),
        "not onto the second deletion: {b}"
    );
    assert!(
        b["config"]["teambit.component/remove"].is_null(),
        "the released recovery is done: {b}"
    );
    git(&h, &["reset", "-q", "--hard"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "Bring b back");
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(
        !body.contains(&format!("the branch recovers {R}/b")) && !body.contains("♻️ 1 recovered"),
        "{body}\n{out}"
    );
    git(&h, &["reset", "-q", "--hard"]);
    git(&h, &["checkout", "-q", "main"]);
    if pnpm {
        git(&h, &["reset", "-q", "--hard"]);
        h.bit("install --frozen");
    }
}

#[test]
fn a_recovery_restoring_the_files_after_a_released_deletion_is_released_from_the_deleted_head() {
    a_recovery_after_a_released_deletion_is_released_from_the_deleted_head(Recovery::Plain, false);
}

#[test]
fn a_recovery_of_files_checked_out_after_a_released_deletion_is_released_from_the_deleted_head() {
    a_recovery_after_a_released_deletion_is_released_from_the_deleted_head(
        Recovery::FilesFirst,
        false,
    );
}

#[test]
fn a_recovery_after_a_released_deletion_in_pnpm_mode_is_released_from_the_deleted_head() {
    a_recovery_after_a_released_deletion_is_released_from_the_deleted_head(Recovery::Plain, true);
}

#[test]
fn a_recovery_of_files_checked_out_in_pnpm_mode_is_released_from_the_deleted_head() {
    a_recovery_after_a_released_deletion_is_released_from_the_deleted_head(
        Recovery::FilesFirst,
        true,
    );
}

/// A recovery an older bitx left behind its deleted head (bit.lock on the version before the deletion, marked
/// `removed: false`) merged into main: main's runs don't fail on "older than the latest" - the recovery goes onto
/// the deleted head - and the release tags the version after the deletion's. `checkout head` finds it too.
#[test]
fn a_recovery_left_behind_its_deleted_head_never_stops_main() {
    let (h, cloud, gh, before_delete, b_deleted) = released_deletion_of_b_with(false, true);
    git(&h, &["checkout", &before_delete, "--", "packages/b"]);
    let entry = lock_entry(
        &git(&h, &["show", &format!("{before_delete}:bit.lock")]),
        "packages/b",
    );
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    let mut e = entry.clone();
    // (on the last version before the deletion, as an older recover left it: a soft tag of it already released)
    if let Some(next) = entry["nextVersion"]["version"].as_str() {
        e["version"] = next.into();
        e.as_object_mut().unwrap().shift_remove("nextVersion");
    }
    e["config"] = json!({ "teambit.component/remove": { "removed": false } });
    lock["components"]["packages/b"] = e;
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    // `checkout head` on it: found, on the deleted head, still recovered
    let r = h.run(&format!("checkout head {R}/b"));
    assert!(
        r.ok && !r.out.contains("no workspace component matches"),
        "{}",
        r.out
    );
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        (
            b["version"].as_str(),
            &b["config"]["teambit.component/remove"]["removed"]
        ),
        (Some(b_deleted.as_str()), &json!(false)),
        "{b}"
    );
    // every file of b's last version before the deletion is still there
    for f in [
        "packages/b/index.ts",
        "packages/b/util.ts",
        "packages/b/package.json",
    ] {
        assert!(h.ws.join(f).is_file(), "{f} kept:\n{}", r.out);
    }
    // main gets the entry as the older bitx left it
    git(&h, &["checkout", "-q", "--", "bit.lock"]);
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    git(&h, &["add", "-A"]);
    git(
        &h,
        &["commit", "-q", "-m", "b back, recovered by an older bitx"],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let promised = next_minor(&b_deleted);
    for what in ["the recovery's merge", "a rerun of it"] {
        fresh_scope(&h);
        let out = release_run(&h, &cloud, &gh, what);
        assert!(!out.contains("older than the latest"), "{out}");
        git(&h, &["fetch", "-q", "origin"]);
        let planned = lock_entry(
            &git(&h, &["show", "origin/bitx/release:bit.lock"]),
            "packages/b",
        );
        assert_eq!(
            planned["nextVersion"]["version"].as_str(),
            Some(promised.as_str()),
            "{planned}\n{out}"
        );
    }
    merge_release_pull_request(&h);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "the recovery's release");
    assert!(out.contains(&format!("{R}/b@{promised}")), "{out}");
    assert!(remote_ids(&h).contains(&format!("{R}/b")));
}

/// The release pull request's mode: main's recovery of a component, merged and not released yet, merged into a branch
/// that changes another component: the pull request's report doesn't present the recovery as its own, and its lane
/// doesn't snap it - only the branch's change.
#[test]
fn mains_pending_recovery_merged_into_a_branch_isnt_the_branchs() {
    let (h, cloud, gh, _, _) = released_deletion_of_b(false);
    // the branch forks, changes a
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    // main recovers b (merged, its release pull request open)
    git(&h, &["checkout", "-q", "main"]);
    let r = h.run(&format!("recover {R}/b"));
    assert!(r.ok, "{}", r.out);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "revert: b back"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    release_run(&h, &cloud, &gh, "the recovery's merge");
    // the branch merges main
    git(&h, &["checkout", "-q", "fix/cart"]);
    git(&h, &["merge", "-q", "--no-edit", "origin/main"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "sub");
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(out.contains(&format!("◆ {R}/a")), "{out}");
    assert!(
        !body.contains("♻️ 1 recovered") && !body.contains("**♻️ Recovered**"),
        "main's recovery isn't the branch's:\n{body}"
    );
    assert!(
        !out.contains(&format!("◆ {R}/b")),
        "main's recovery isn't snapped on the branch's lane:\n{out}"
    );
}

/// A directory bit.lock tracks a component in, holding another package now (another name, none of the tracked one's
/// files): put where a deleted package was (its deletion merged, its release pending), or replacing a live one. That
/// package is new - not the tracked one changed - bit.lock's entry stays as it was, and a tag of it is refused with
/// the ways out, never releasing its code under the tracked id. (A package renamed in place keeps its files: the same
/// component - manifest_release_cycle.)
fn another_package_in_a_tracked_directory(pending_deletion: bool) {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    if pending_deletion {
        git(&h, &["rm", "-rq", "packages/b"]);
        git(&h, &["commit", "-q", "-m", "chore: b removed"]);
        git(&h, &["push", "-q", "origin", "main"]);
        release_run(&h, &cloud, &gh, "the deletion's merge");
        merge_release_pull_request(&h);
    }
    let before = lock_entry(&h.read("bit.lock"), "packages/b");
    // zed, where b is (was)
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "packages/b/package.json",
        &pretty(json!({ "name": "zed", "version": "0.0.0", "main": "index.ts" })),
    );
    h.write(
        "packages/b/index.ts",
        "export const zed = (): string => 'zed';\n",
    );
    let st = h.json("status");
    let ids = |k: &str| {
        st[k]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|c| {
                c.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| c["id"].as_str().unwrap_or_default().to_string())
            })
            .collect::<Vec<_>>()
    };
    assert!(
        ids("newComponents").iter().any(|i| i.ends_with("zed")),
        "zed is new: {st}"
    );
    assert!(
        !ids("modifiedComponents").iter().any(|i| i.ends_with("/b")),
        "b isn't modified by zed's files: {st}"
    );
    assert_eq!(
        lock_entry(&h.read("bit.lock"), "packages/b"),
        before,
        "bit.lock's entry stays as it was"
    );
    // a tag leaves zed out, says why - never tags its code as b
    let r = h.run("tag -m release");
    assert!(
        r.out.contains(&format!("bit.lock tracks {R}/b there"))
            && r.out.contains("left out")
            && !r.out.contains(&format!("{R}/b@"))
            && !r.out.contains(&format!("◆ {R}/b ")),
        "{}",
        r.out
    );
    assert!(
        h.read("packages/b/index.ts").contains("zed"),
        "zed's files stay"
    );
    assert_eq!(lock_entry(&h.read("bit.lock"), "packages/b"), before);
    // a fresh clone (the version's objects not here): a tag never releases zed as b either
    fresh_scope(&h);
    let r = h.run("tag -m release");
    assert!(
        !r.out.contains(&format!("{R}/b@")) && !r.out.contains(&format!("◆ {R}/b ")),
        "{}",
        r.out
    );
}

/// The release pull request's lag: main's committed bit.lock still has a released deletion's entry (its soft tag the
/// deletion), and a new package is merged at its path: the deletion is done, the package is new - main's runs go on.
#[test]
fn a_new_package_at_a_released_deletions_path_is_released_as_itself() {
    let (h, cloud, gh, _, _) = released_deletion_of_b(false);
    h.write(
        "packages/b/package.json",
        "{\n  \"name\": \"zed\",\n  \"version\": \"1.0.0\",\n  \"main\": \"index.ts\"\n}\n",
    );
    h.write("packages/b/index.ts", "export const zed = 1;\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: zed"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "zed's merge");
    assert!(
        !out.contains(&format!("◆ {R}/b")) && !out.contains("left out"),
        "{out}"
    );
    let pull = open_release_pull(&gh);
    let title = pull["title"].as_str().unwrap_or_default();
    assert!(
        title.contains("zed") && !title.contains(" b "),
        "zed is released as itself: {pull}\n{out}"
    );
    // and later runs too
    fresh_scope(&h);
    release_run(&h, &cloud, &gh, "a rerun");
}

/// A new package sharing a file with a deleted one, at its path (the deletion released): never adopted under the
/// deleted id - whatever its files, another name at a deleted component's path is another component.
#[test]
fn a_new_package_sharing_a_file_with_a_deleted_one_isnt_tagged_as_it() {
    let (h, _cloud, _gh, before, _) = released_deletion_of_b(false);
    git(&h, &["checkout", &before, "--", "packages/b/index.ts"]);
    h.write(
        "packages/b/package.json",
        "{\n  \"name\": \"zed\",\n  \"version\": \"1.0.0\",\n  \"main\": \"zed.ts\"\n}\n",
    );
    h.write("packages/b/zed.ts", "export const zed = 1;\n");
    fresh_scope(&h);
    h.bit("import");
    let r = h.run("tag -m zed");
    assert!(
        !r.out.contains(&format!("{R}/b@")) && !r.out.contains(&format!("◆ {R}/b ")),
        "zed released under b's id\n{}",
        r.out
    );
}

#[test]
fn a_package_put_where_a_pending_deletion_was_is_a_new_package() {
    another_package_in_a_tracked_directory(true);
}

#[test]
fn another_package_replacing_a_tracked_one_in_its_directory_is_a_new_package() {
    another_package_in_a_tracked_directory(false);
}

/// A recovery is at least a minor in every mode that bumps by API: a local `bitx tag`, and a merge's `ci merge`.
#[test]
fn a_recovery_is_tagged_at_least_a_minor_by_a_local_tag_and_on_merge() {
    // a local tag
    let (h, _cloud, _gh, _, b_deleted) = released_deletion_of_b(false);
    let r = h.run(&format!("recover {R}/b"));
    assert!(r.ok, "{}", r.out);
    let out = h.bit("tag -m back");
    assert!(
        out.contains(&format!("{R}/b")) && out.contains(&format!("→ {}", next_minor(&b_deleted))),
        "{out}"
    );
    // on merge
    let (h, cloud, gh, _, b_deleted) = released_deletion_of_b(false);
    let r = h.run(&format!("recover {R}/b"));
    assert!(r.ok, "{}", r.out);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "revert: b back"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode on-merge",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(
        r.ok && r.out.contains(&format!("{R}/b@{}", next_minor(&b_deleted))),
        "{}",
        r.out
    );
}

/// `bitx recover` whose install fails afterwards: the recovery is done - said, with what to run - and the command
/// succeeds.
#[test]
fn a_recovery_whose_install_fails_is_still_a_recovery() {
    let (h, _cloud, _gh, _, b_deleted) = released_deletion_of_b(false);
    // (an install that can't reach its registry: a dependency of the workspace's on an unreachable one)
    let mut root: Value = serde_json::from_str(&h.read("package.json")).unwrap();
    root["devDependencies"] = json!({ "left-pad": "^1.3.0" });
    h.write(
        "package.json",
        &(serde_json::to_string_pretty(&root).unwrap() + "\n"),
    );
    h.write(".npmrc", "registry=http://127.0.0.1:9/\n");
    // (the released deletion settled: b isn't in the workspace - recover imports it, then installs)
    h.json("status");
    let r = h.run(&format!("recover {R}/b"));
    assert!(r.ok, "the recovery stands:\n{}", r.out);
    assert!(
        r.out.contains("recovered; the install failed") && r.out.contains("install"),
        "{}",
        r.out
    );
    let b = lock_entry(&h.read("bit.lock"), "packages/b");
    assert_eq!(
        (
            b["version"].as_str(),
            &b["config"]["teambit.component/remove"]["removed"]
        ),
        (Some(b_deleted.as_str()), &json!(false)),
        "{b}"
    );
}

/// A pull request whose bit.lock has a deleted package's entry at its deleted version, with its directory (an old
/// entry checked out with it, never `bitx recover`ed): its lane doesn't snap a recovery the developer didn't make.
#[test]
fn an_old_entry_checked_out_with_its_directory_isnt_recovered_on_the_lane() {
    let (h, cloud, gh, before_delete, b_deleted) = released_deletion_of_b(false);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    git(&h, &["checkout", &before_delete, "--", "packages/b"]);
    let entry = lock_entry(
        &git(&h, &["show", &format!("{before_delete}:bit.lock")]),
        "packages/b",
    );
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    let mut e = entry.clone();
    e["version"] = b_deleted.clone().into();
    e.as_object_mut().unwrap().shift_remove("nextVersion");
    e.as_object_mut().unwrap().shift_remove("config");
    lock["components"]["packages/b"] = e;
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "a: sub, and an old b"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "sub");
    assert!(
        out.contains(&format!("◆ {R}/a")) && !out.contains(&format!("◆ {R}/b")),
        "b isn't recovered without bitx recover:\n{out}"
    );
}

/// The lag with no soft tag (main's bit.lock has the deleted package at its last live version; only its scope's head
/// is the deletion), and a package of another name at its path that copies its main file: main's run goes on, and
/// neither it nor a local tag releases that package as the deleted one.
#[test]
fn a_package_copying_a_deleted_ones_main_file_isnt_released_as_it() {
    let (h, cloud, gh, before, _) = released_deletion_of_b(false);
    let mut lock: Value = {
        let t = h.read("bit.lock");
        serde_json::from_str(&t[t.find('{').unwrap()..]).unwrap()
    };
    let mut e = lock_entry(
        &git(&h, &["show", &format!("{before}:bit.lock")]),
        "packages/b",
    );
    e.as_object_mut().unwrap().remove("nextVersion");
    lock["components"]["packages/b"] = e;
    h.write(
        "bit.lock",
        &(serde_json::to_string_pretty(&lock).unwrap() + "\n"),
    );
    git(&h, &["checkout", &before, "--", "packages/b/index.ts"]);
    h.write(
        "packages/b/package.json",
        "{\n  \"name\": \"zed\",\n  \"version\": \"1.0.0\",\n  \"main\": \"index.ts\"\n}\n",
    );
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: zed where b was"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "zed's merge");
    assert!(!out.contains(&format!("◆ {R}/b")), "{out}");
    fresh_scope(&h);
    h.bit("import");
    let t = h.run("tag -m zed");
    assert!(
        !t.out.contains(&format!("{R}/b@")) && !t.out.contains(&format!("◆ {R}/b ")),
        "zed released as b\n{}",
        t.out
    );
}

/// Offline (the remote unreachable), a fresh scope: neither status, a tag nor a snap versions a package of another
/// name at a deleted component's path as that component.
#[test]
fn offline_a_package_at_a_deleted_ones_path_is_never_versioned_as_it() {
    let (h, _cloud, _gh, before, _) = released_deletion_of_b(false);
    git(&h, &["checkout", &before, "--", "packages/b/index.ts"]);
    h.write(
        "packages/b/package.json",
        "{\n  \"name\": \"zed\",\n  \"version\": \"1.0.0\",\n  \"main\": \"index.ts\"\n}\n",
    );
    h.write("packages/b/zed.ts", "export const zed = 1;\n");
    fresh_scope(&h);
    let remote = h.root.join(R);
    let away = h.root.join("remote-away");
    assert!(remote.is_dir(), "remote dir {remote:?}");
    fs::rename(&remote, &away).unwrap();
    for cmd in ["status", "tag -m zed", "snap -m zed"] {
        let r = h.run(cmd);
        assert!(
            !r.out.contains(&format!("◆ {R}/b "))
                && !r.out.contains(&format!("{R}/b@1.0.3"))
                && !r.out.contains(&format!("{R}/b  1.0")),
            "{cmd} versions zed as b offline\n{}",
            r.out
        );
    }
    fs::rename(&away, &remote).unwrap();
}

/// The release pull request's mode, a pull request behind main: forked before main's release pull request merged
/// (its bit.lock names the versions before that release), its lane gets only what the branch changes since it forked
/// - not main's released components - and its report lists only those. With main merged in while main has changes
/// not released yet, those components' files aren't main's released versions: snapped, so the lane builds what the
/// branch has. And a change the branch reverts is snapped again: the lane never keeps files the branch doesn't have.
fn a_pull_request_behind_main_snaps_only_its_own_changes(pnpm: bool) {
    let h = manifest_repo();
    if pnpm {
        pnpm_mode(&h);
    }
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let a1 = "export function add(x: number, y: number): number { return x + y; }\nexport function sub(x: number, y: number): number { return x - y; }\n";
    // main: a change to a, merged; its release pull request opened
    h.write("packages/a/index.ts", a1);
    git(&h, &["commit", "-q", "-am", "feat: sub"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "a's merge");
    // the branch forks now, and changes only b
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/b/index.ts", "import { add } from 'a';\nexport const b = (): number => add(1, 2);\nexport const b2 = (): number => add(2, 2);\n");
    git(&h, &["commit", "-q", "-am", "feat: b2"]);
    // main's release pull request merges and releases a
    git(&h, &["checkout", "-q", "main"]);
    merge_release_pull_request(&h);
    fresh_scope(&h);
    let out = release_run(&h, &cloud, &gh, "a's release");
    assert!(out.contains(&format!("{R}/a@")), "{out}");
    let comment = |gh: &GitHubApi| {
        gh.comments()
            .last()
            .map(|c| c["body"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default()
    };
    // the pull request, behind main's release: b alone
    git(&h, &["checkout", "-q", "fix/cart"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "b2");
    assert!(
        out.contains(&format!("◆ {R}/b")) && !out.contains(&format!("◆ {R}/a")),
        "a is main's, released: not snapped\n{out}"
    );
    let body = comment(&gh);
    assert!(
        body.contains(&format!("| `{R}/b` |")) && !body.contains(&format!("| `{R}/a` |")),
        "{body}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // main: another change to a, merged, not released yet; the branch merges main
    git(&h, &["checkout", "-q", "main"]);
    git(&h, &["pull", "-q", "--no-rebase", "origin", "main"]);
    h.write(
        "packages/a/index.ts",
        &format!("{a1}export function mul(x: number, y: number): number {{ return x * y; }}\n"),
    );
    git(&h, &["commit", "-q", "-am", "feat: mul"]);
    git(&h, &["push", "-q", "origin", "main"]);
    fresh_scope(&h);
    release_run(&h, &cloud, &gh, "a's second merge");
    git(&h, &["checkout", "-q", "fix/cart"]);
    git(&h, &["merge", "-q", "--no-edit", "origin/main"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "b2");
    assert!(
        out.contains(&format!("◆ {R}/a")),
        "a's files aren't its released version's: snapped, whatever git says\n{out}"
    );
    git(&h, &["reset", "-q", "--hard"]);

    // the branch reverts its change to b: b's snap on the lane is the change - b is snapped again, as the branch has it
    git(
        &h,
        &["checkout", "origin/main", "--", "packages/b/index.ts"],
    );
    git(&h, &["commit", "-q", "-am", "revert: b2"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "b2");
    assert!(
        out.contains(&format!("◆ {R}/b")),
        "the lane's b isn't the branch's any more: snapped\n{out}"
    );
    git(&h, &["reset", "-q", "--hard"]);
}

/// The release pull request's mode: a branch whose only change to a component is a file moved out of it, or a file
/// with a name git quotes (non-ASCII): the component is changed by the branch, and snapped.
fn a_branch_changing_a_component_by_a_move_or_an_odd_name_snaps_it(kind: &str) {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let util: String = (0..30)
        .map(|i| {
            format!("export const v{i} = {i} * 2 + 1; // a long enough line to keep similarity\n")
        })
        .collect();
    h.write("packages/a/util.ts", &util);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "feat: util"]);
    git(&h, &["push", "-q", "origin", "main"]);
    release_run(&h, &cloud, &gh, "util's merge");
    merge_release_pull_request(&h);
    fresh_scope(&h);
    release_run(&h, &cloud, &gh, "util's release");
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    match kind {
        "move" => {
            git(&h, &["mv", "packages/a/util.ts", "packages/b/util.ts"]);
        }
        _ => {
            h.write("packages/a/caf\u{e9}.ts", "export const c = 1;\n");
            h.write(
                "packages/b/index.ts",
                "import { add } from 'a';\nexport const b = (): number => add(1, 3);\n",
            );
        }
    }
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "change"]);
    fresh_scope(&h);
    let out = release_mode_pr_run(&h, &cloud, &gh, "change");
    assert!(
        out.contains(&format!("◆ {R}/a")),
        "a changed on the branch: snapped\n{out}"
    );
}

#[test]
fn a_file_moved_out_of_a_component_snaps_it_in_release_pr_mode() {
    a_branch_changing_a_component_by_a_move_or_an_odd_name_snaps_it("move");
}

#[test]
fn a_file_with_a_non_ascii_name_snaps_its_component_in_release_pr_mode() {
    a_branch_changing_a_component_by_a_move_or_an_odd_name_snaps_it("non-ascii");
}

#[test]
fn a_pull_request_behind_main_snaps_only_its_own_changes_in_release_pr_mode() {
    a_pull_request_behind_main_snaps_only_its_own_changes(false);
}

#[test]
fn a_pull_request_behind_main_snaps_only_its_own_changes_in_pnpm_mode() {
    a_pull_request_behind_main_snaps_only_its_own_changes(true);
}

/// The pull request's report says what merging it does: a moved component (nothing to tag) has no bump; a BIT-BUMP
/// keyword in the branch's commits is every changed component's bump; a deletion is shown as one, a patch.
#[test]
fn the_pull_requests_bumps_are_what_merging_tags() {
    let comment = |_: &Helper, gh: &GitHubApi| {
        gh.comments()
            .last()
            .map(|c| c["body"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default()
    };
    let on_merge = |h: &Helper, cloud: &Cloud, gh: &GitHubApi, title: &str| {
        let r = ci_run_with(
            h,
            cloud,
            Some(&gh.url),
            Some(("pull_request", pull_request(h, "opened", false, title))),
            "--no-verify --skip-install",
            &[],
        );
        assert!(r.ok, "{}", r.out);
        r.out
    };
    // moved: nothing to tag, no bump
    let h = manifest_repo();
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap() + "\n";
    h.write(
        "package.json",
        &pretty(json!({ "name": "root", "private": true, "workspaces": ["packages/*", "libs/*"] })),
    );
    git(&h, &["commit", "-q", "-am", "chore: libs"]);
    git(&h, &["push", "-q", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    fs::create_dir_all(h.ws.join("libs")).unwrap();
    git(&h, &["mv", "packages/b", "libs/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b moved"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let out = on_merge(&h, &cloud, &gh, "Move b");
    let body = comment(&h, &gh);
    assert!(
        !body.contains("minor")
            && !body.contains("major")
            && !body.contains("| Bump |")
            && !body.contains("→"),
        "a move tags nothing:\n{body}\n{out}"
    );

    // a keyword: every changed component's bump
    let h = manifest_repo();
    let (a, _, a_minor, a_major) = lock_versions(&h, "packages/a");
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport const one = 1;\n");
    git(&h, &["commit", "-q", "-am", "feat: one\n\nBIT-BUMP-MAJOR"]);
    let gh = GitHubApi::start();
    let out = on_merge(&h, &cloud, &gh, "One");
    let body = comment(&h, &gh);
    assert!(
        body.contains(&format!("**major** · {a} → {a_major}"))
            && body.contains("asks for a major bump")
            && body.contains("with a squash or rebase merge"),
        "{body}\n{out}"
    );
    assert!(
        !body.contains(&format!("minor · {a} → {a_minor}")),
        "{body}"
    );

    // a keyword in the pull request's title (a merge commit's message carries it): said so, and the bump
    let h = manifest_repo();
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport const one = 1;\n");
    git(&h, &["commit", "-q", "-am", "feat: one"]);
    let gh = GitHubApi::start();
    let out = on_merge(&h, &cloud, &gh, "One BIT-BUMP-MAJOR");
    let body = comment(&h, &gh);
    assert!(
        body.contains(&format!("**major** · {a} → {a_major}"))
            && body.contains("the pull request's title asks for a major bump"),
        "{body}\n{out}"
    );

    // a deletion: shown as one, a patch - not as a breaking API change
    let h = manifest_repo();
    let (b, b_patch, _, b_major) = lock_versions(&h, "packages/b");
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    git(&h, &["rm", "-rq", "packages/b"]);
    git(&h, &["commit", "-q", "-m", "chore: b removed"]);
    let gh = GitHubApi::start();
    let out = on_merge(&h, &cloud, &gh, "Remove b");
    let body = comment(&h, &gh);
    assert!(
        body.contains("🗑️ 1 deleted")
            && body.contains("**🗑️ Deleted**")
            && body.contains(&format!("`ci-scope/b` {b} → {b_patch}")),
        "{body}\n{out}"
    );
    assert!(
        !body.contains(&format!("{b} → {b_major}")) && !body.contains("breaking (major)"),
        "{body}"
    );
    // its API is gone, as `bitx impact` says: never "with no public API change"
    assert!(
        !body.contains("no public API change")
            && body.contains("its public API is removed, breaking anything still using it"),
        "{body}"
    );
    // a deletion alone doesn't fail the check (at most one to review)
    assert!(
        gh.checks().iter().all(|c| c["conclusion"] != "failure"),
        "{:?}\n{out}",
        gh.checks()
    );
    assert!(
        body.contains("merging records the deletion as a patch"),
        "{body}"
    );
    // releasing through the release pull request: that's what records it
    let gh = GitHubApi::start();
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Remove b"),
        )),
        "--no-verify --skip-install --release-mode pr",
        &[],
    );
    assert!(r.ok, "{}", r.out);
    let body = comment(&h, &gh);
    assert!(
        body.contains("the next release pull request records the deletion as a patch")
            && !body.contains("merging records"),
        "{body}"
    );

    // a keyword with no API change: the comment still says what it bumps
    let h = manifest_repo();
    let (a, _, a_minor, _) = lock_versions(&h, "packages/a");
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.write(
        "packages/a/index.ts",
        "export function add(x: number, y: number): number { return x + y; }\n// tidy\n",
    );
    git(
        &h,
        &["commit", "-q", "-am", "chore: tidy\n\nBIT-BUMP-MINOR"],
    );
    let gh = GitHubApi::start();
    let out = on_merge(&h, &cloud, &gh, "Tidy");
    let body = comment(&h, &gh);
    assert!(
        body.contains("✅ No public API changes · minor bump by keyword"),
        "{body}\n{out}"
    );
    assert!(
        body.contains("**Bump** (commit `")
            && body.contains(&format!("`ci-scope/a` **minor** · {a} → {a_minor}")),
        "{body}\n{out}"
    );
    assert!(
        !body.contains(" unit"),
        "the comment says component: {body}"
    );
}

/// A `.bitmap` pull request that only deletes a component (`bitx delete`): its report shows the deletion, and its
/// "bitx" check doesn't fail.
#[test]
fn a_bitmap_pull_request_deleting_a_component_passes_its_check() {
    let h = repo(true);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.bit("delete comp1 --silent");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "chore: comp1 deleted"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "");
    assert!(r.ok, "{}", r.out);
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(body.contains("🗑️ 1 deleted"), "{body}\n{}", r.out);
    let checks = gh.checks();
    assert!(
        !checks.is_empty() && checks.iter().all(|c| c["conclusion"] != "failure"),
        "{checks:?}\n{}",
        r.out
    );
}

/// `--release-mode on-merge` in manifest mode: legacy's merge (tag, export, commit back) instead of a release PR.
#[test]
fn manifest_mode_release_on_merge_tags_and_commits_back() {
    let h = manifest_repo();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    h.write("packages/a/index.ts", "export function add(x: number, y: number): number { return x + y; }\nexport const one = 1;\n");
    git(&h, &["commit", "-q", "-am", "feat: one"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode on-merge",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("tagged") && r.out.contains("pushed to main"),
        "{}",
        r.out
    );
    assert!(gh.pulls().is_empty(), "{}", r.out);
}

/// `--no-export`: a pull request's run exports nothing (no lane on the remote, nothing asked of Ripple CI) but
/// still posts its comment and check - a repository trying bitx in CI before it exports.
#[test]
fn no_export_posts_the_pull_requests_report_and_exports_nothing() {
    let h = on_branch();
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--no-export");
    assert!(r.ok, "{}", r.out);
    assert!(remote_lanes(&h).is_empty(), "nothing exported:\n{}", r.out);
    assert_eq!(gh.comments().len(), 1, "{}", r.out);
    assert_eq!(gh.checks().len(), 1, "{}", r.out);
    assert_ne!(gh.checks()[0]["conclusion"], "failure", "{:?}", gh.checks());
    assert_eq!(
        cloud.count("getJob") + cloud.count("listJobs"),
        0,
        "Ripple CI isn't asked:\n{}",
        r.out
    );
}

/// The release pull request is manifest mode's: a `.bitmap` workspace asking for it (its soft tags record release
/// types, not versions) is refused - it releases on merge; and its branch is never the default branch.
#[test]
fn the_release_pull_request_refuses_a_bitmap_workspace_and_the_default_branch() {
    let h = repo(true);
    change(&h, "direct");
    git(&h, &["commit", "-q", "-am", "fix: straight to main"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let cloud = Cloud::start();
    let gh = GitHubApi::start();
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--release-mode pr",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(
        !r.ok && r.out.contains("needs a manifest-mode workspace"),
        "{}",
        r.out
    );
    assert!(gh.pulls().is_empty(), "{}", r.out);
    let m = manifest_repo();
    let ws = m.read("workspace.jsonc");
    m.write(
        "workspace.jsonc",
        &ws.replacen(
            "{",
            "{\n  \"teambit.git/ci\": { \"releaseBranch\": \"main\" },",
            1,
        ),
    );
    git(&m, &["commit", "-q", "-am", "chore: the release branch"]);
    git(&m, &["push", "-q", "origin", "main"]);
    let sha = git(&m, &["rev-parse", "HEAD"]);
    let r = ci_run_with(
        &m,
        &cloud,
        Some(&gh.url),
        Some(("push", push("main"))),
        "--skip-install --release-mode pr",
        &[("GITHUB_SHA", sha.as_str())],
    );
    assert!(!r.ok && r.out.contains("is a default branch"), "{}", r.out);
}

// ---------------------------------------------------------------- the release gate's Ripple CI waits

/// A pull request that only deletes a component, waiting for Ripple CI: Ripple CI starts no job for a removed version,
/// so none is waited for (nor an older one of the lane reported) - said, and the run passes at once.
#[test]
fn a_delete_only_pull_request_waits_for_no_ripple_job() {
    let h = repo(true);
    git(&h, &["checkout", "-q", "-b", "fix/cart"]);
    h.bit("delete comp1 --silent");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "chore: comp1 deleted"]);
    let cloud = Cloud::start();
    // (the lane's latest job, were it asked for: running for ever)
    cloud.ripple(vec!["RUNNING"], vec![]);
    let gh = GitHubApi::start();
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait --wait-timeout 20s");
    assert!(r.ok, "{}", r.out);
    // (no wall clock: the run asks Ripple CI nothing and says no wait - below)
    assert!(
        !r.out.contains("didn't finish") && !r.out.contains("timed out"),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("nothing for Ripple CI to build: the export only deletes components"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("waiting for Ripple CI"), "{}", r.out);
    assert_eq!(
        cloud.count("listJobs") + cloud.count("getJob"),
        0,
        "Ripple CI isn't asked:\n{}",
        r.out
    );
    let body = gh
        .comments()
        .last()
        .map(|c| c["body"].as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(
        body.contains("🗑️ 1 deleted") && body.contains("➖ nothing for Ripple CI to build"),
        "{body}"
    );
    let check = gh.checks().last().cloned().unwrap();
    assert_eq!(
        (check["status"].as_str(), check["conclusion"].as_str()),
        (Some("completed"), Some("neutral")),
        "{check}"
    );
}

/// Ripple CI reads failing in transit (a dropped connection, a 502) are asked again, waiting longer each time, and
/// the wait goes on; failing for longer than the tries, the build is reported unchecked and the run still passes.
#[test]
fn a_ripple_ci_read_failing_in_transit_is_asked_again() {
    let h = on_branch();
    let cloud = Cloud::start();
    cloud.ripple(vec!["RUNNING", "RUNNING", "SUCCESS"], vec![]);
    cloud.fail_reads(2);
    let gh = GitHubApi::start();
    let env = [("BITX_RIPPLE_RETRY_MS", "20")];
    let args = "--no-verify --wait-interval 50ms --wait";
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "opened", false, "Cart fix"),
        )),
        args,
        &env,
    );
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("Ripple CI success"), "{}", r.out);
    assert_eq!(
        cloud.count("listJobs"),
        3,
        "the lane's job asked for again:\n{}",
        r.out
    );
    assert_eq!(gh.checks().last().unwrap()["conclusion"], "success");
    // failing for good: unchecked (neutral), with why
    change(&h, "more");
    git(&h, &["commit", "-q", "-am", "fix: more"]);
    cloud.ripple(vec!["RUNNING"], vec![]);
    cloud.fail_reads(1000);
    let before = cloud.count("listJobs");
    let r = ci_run_with(
        &h,
        &cloud,
        Some(&gh.url),
        Some((
            "pull_request",
            pull_request(&h, "synchronize", false, "Cart fix"),
        )),
        args,
        &env,
    );
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        cloud.count("listJobs") - before,
        5,
        "tried 5 times:\n{}",
        r.out
    );
    assert!(
        r.out.contains("couldn't find the Ripple CI job"),
        "{}",
        r.out
    );
    assert_eq!(gh.checks().last().unwrap()["conclusion"], "neutral");
}

/// A pull request merged while Ripple CI builds its lane: the merge run archives the lane, so the build's sign fails
/// on a lane that's gone. The build is superseded, not failed: the check is neutral, no component is blamed, and the
/// run passes.
#[test]
fn a_build_whose_lane_the_merge_archived_is_superseded_not_failed() {
    let h = on_branch();
    let cloud = Cloud::start();
    let gone = vec![
        "- running command \"sign\"...",
        "  import objects",
        "lane \"fix-cart\" was not found in scope \"ci-scope\"",
        "LaneNotFound: lane \"fix-cart\" was not found in scope \"ci-scope\"",
    ];
    let gh = GitHubApi::start();
    // "not found" while the lane is still on its scope (a passing glitch): the failure stands
    cloud.ripple(vec!["RUNNING", "FAILURE"], gone.clone());
    let r = pr_run(&h, &cloud, &gh, "opened", "--wait");
    assert!(
        !r.ok && r.out.contains("the Ripple CI build failed") && !r.out.contains("superseded"),
        "{}",
        r.out
    );
    assert_eq!(remote_lanes(&h), vec!["fix-cart"]);
    assert_eq!(gh.checks().last().unwrap()["conclusion"], "failure");
    // the merge run archives the lane while Ripple CI builds it: superseded
    change(&h, "again");
    git(&h, &["commit", "-q", "-am", "fix: again"]);
    cloud.ripple(vec!["RUNNING", "FAILURE"], gone);
    cloud.archive_on_finish(h.root.join(R));
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--wait");
    assert!(r.ok, "a superseded build doesn't fail the run:\n{}", r.out);
    assert!(
        r.out.contains("the lane's build was superseded")
            && !r.out.contains("the Ripple CI build failed"),
        "{}",
        r.out
    );
    assert!(
        remote_lanes(&h).is_empty(),
        "the lane wasn't archived:\n{}",
        r.out
    );
    let body = gh.comments()[0]["body"].as_str().unwrap().to_string();
    assert!(
        body.contains("⏹️ Ripple CI build superseded: the pull request was merged")
            && body.contains("| ⏹️ superseded |"),
        "{body}"
    );
    assert!(
        !body.contains("❌") && !body.contains("LaneNotFound"),
        "{body}"
    );
    let check = gh.checks().last().cloned().unwrap();
    assert_eq!(
        (check["status"].as_str(), check["conclusion"].as_str()),
        (Some("completed"), Some("neutral")),
        "{check}"
    );
    // a real failure next to it still fails
    change(&h, "more");
    git(&h, &["commit", "-q", "-am", "fix: more"]);
    cloud.ripple(
        vec!["FAILURE"],
        vec!["lane \"other-lane\" was not found in scope \"ci-scope\""],
    );
    let r = pr_run(&h, &cloud, &gh, "synchronize", "--wait");
    assert!(
        !r.ok && r.out.contains("the Ripple CI build failed"),
        "{}",
        r.out
    );
}

/// A build that fails in CI points at its output in the job's log, not at a file on the runner that disappears with
/// it: the output went there as the build ran (CI's default), so it isn't printed again - each error once; with the
/// compact output, its last lines are printed at the failure.
#[test]
fn a_failed_build_in_ci_shows_its_output_not_a_runner_path() {
    let h = built_branch(FAILING_SPEC);
    let r = h.run("ci pr --build");
    assert!(!r.ok, "a failing test fails the run:\n{}", r.out);
    assert!(!r.out.contains("build-output.log"), "{}", r.out);
    assert!(
        r.out
            .contains("the tasks' output is in the job's log above")
            && !r.out.contains("==> the tasks' output"),
        "{}",
        r.out
    );
    let r = h.run_with("ci pr --build", &[("BITX_BUILD_OUTPUT", "compact")]);
    assert!(!r.ok, "a failing test fails the run:\n{}", r.out);
    assert!(!r.out.contains("build-output.log"), "{}", r.out);
    assert!(
        r.out.contains("==> the tasks' output") && r.out.contains(": in the job's log above"),
        "{}",
        r.out
    );
}
