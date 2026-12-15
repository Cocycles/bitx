//! A merge's export that bit.cloud queues behind another export of the scope ("busy with export …"): the run waits a
//! while, then fails with CI advice and keeps its tags; bit.cloud completing the queued export later, the next run
//! takes bit.cloud's versions - it doesn't tag them again - and commits them back.
//!
//! bit.cloud is a stub on 127.0.0.1 (BIT_CONFIG_SYMPHONY_URL): its scope lookup points at a `bitx scope serve` of a
//! bare scope (what the workspace imports from and checks heads against), and its exporter stores an upload in that
//! scope (put, validate, persist) or answers that the scope is busy - storing it later, when the case says bit.cloud
//! completed it. Nothing reaches bit.cloud.

use crate::common;

use common::*;
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

const SCOPE: &str = "acme.shop";

fn git(dir: &Path, args: &[&str]) -> String {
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
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// What the exporter does with an upload.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Put {
    /// stored in the scope
    Store,
    /// not stored: the scope is busy with another export (kept, for `complete_last`)
    Busy,
}

/// One HTTP request to `base` (`http://127.0.0.1:port`): its status and body.
fn http(base: &str, path: &str, headers: &[(&str, String)], body: &[u8]) -> (u16, String) {
    let addr = base.trim_start_matches("http://");
    let mut s = TcpStream::connect(addr).unwrap();
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

/// Store an upload (bit.cloud's exporter tar: `<scope>/<hash>` entries) in the scope server at `backend`, as a scope
/// takes an export: put, validate, persist.
fn store(backend: &str, tar: &[u8]) {
    let id = format!(
        "{}-hub",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let (code, text) = http(
        backend,
        "/api/scope/put",
        &[("push-options", json!({ "clientId": id }).to_string())],
        tar,
    );
    assert_eq!(code, 200, "put: {text}");
    for (name, options) in [
        (
            "ExportValidate",
            json!({ "clientId": id, "isResumingExport": true }),
        ),
        ("ExportPersist", json!({ "clientId": id })),
    ] {
        let body = json!({ "name": name, "options": options }).to_string();
        let (code, text) = http(
            backend,
            "/api/scope/action",
            &[("content-type", "application/json".into())],
            body.as_bytes(),
        );
        assert_eq!(code, 200, "{name}: {text}");
    }
}

/// bit.cloud's exporter answering that the scope is busy with export `current`.
fn busy_answer(current: &str) -> Value {
    let msg = format!("fatal: the server is busy by other exports. total exports (including yours) in the queue: 2,\nthe current export-id in queue is \"{current}\".\nin a few minutes, bit.cloud will try to complete the export for you.\n");
    json!({ "end": true, "message": "", "data": { "isError": true, "successIds": [], "failedScopes": [SCOPE], "errors": [{ "message": msg }] } })
}

/// The bit.cloud stub (see the module's doc).
struct Hub {
    url: String,
    puts: Arc<Mutex<Vec<Put>>>,
    modes: Arc<Mutex<VecDeque<Put>>>,
    last: Arc<Mutex<Option<Vec<u8>>>>,
    backend: String,
    /// the bare scope behind the scope server
    dir: std::path::PathBuf,
}

impl Hub {
    fn start(backend: &str, dir: &Path) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (puts, modes, last) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(VecDeque::from([Put::Store]))),
            Arc::new(Mutex::new(None)),
        );
        let (p, m, l, be) = (
            puts.clone(),
            modes.clone(),
            last.clone(),
            backend.to_string(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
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
                let path = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let text = String::from_utf8_lossy(&body).to_string();
                let resp = if path.starts_with("/exporter/api/put") {
                    let mode = {
                        let mut q = m.lock().unwrap();
                        if q.len() > 1 {
                            q.pop_front().unwrap()
                        } else {
                            *q.front().unwrap()
                        }
                    };
                    p.lock().unwrap().push(mode);
                    *l.lock().unwrap() = Some(body.clone());
                    match mode {
                        Put::Store => {
                            store(&be, &body);
                            format!(
                                "{}\n",
                                json!({ "end": true, "data": { "successIds": [], "metadata": { "jobs": [] } } })
                            )
                        }
                        Put::Busy => format!(
                            "{}\n",
                            busy_answer(&format!(
                                "{}-77",
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_millis()
                                    - 40_000
                            ))
                        ),
                    }
                } else if path == "/graphql" && text.contains("getScope") {
                    json!({ "data": { "getScope": { "isLegacy": false, "apis": { "url": be } } } })
                        .to_string()
                } else {
                    json!({ "data": null }).to_string()
                };
                let mut out = stream;
                let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Hub {
            url,
            puts,
            modes,
            last,
            backend: backend.to_string(),
            dir: dir.to_path_buf(),
        }
    }

    /// The exporter's answers from now on (the last one repeats).
    fn answer(&self, modes: &[Put]) {
        *self.modes.lock().unwrap() = modes.iter().copied().collect();
    }

    fn puts(&self) -> usize {
        self.puts.lock().unwrap().len()
    }

    /// bit.cloud completes the queued export: the last upload stored in the scope.
    fn complete_last(&self) {
        let tar = self.last.lock().unwrap().clone().expect("no upload");
        store(&self.backend, &tar);
    }
}

/// `bitx <args>` as a CI job against the stub: no token or CI identity of the machine's, `env` on top.
fn bitx(h: &Helper, hub: &Hub, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env("BITX_RUNTIME", "lazy");
    for k in [
        "BIT_CLOUD_TOKEN",
        "BIT_CONFIG_USER_TOKEN",
        "BIT_CLOUD_ID_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "BIT_CONFIG_CLOUD_DOMAIN",
        "BITX_CI_AUTH_URL",
        "BITX_DEBUG",
        "GITLAB_CI",
        "TF_BUILD",
        "BITBUCKET_BUILD_NUMBER",
        "CIRCLE_BRANCH",
        "BITX_CR_GIT_SOURCE",
    ] {
        c.env_remove(k);
    }
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    c.env("BIT_CONFIG_SYMPHONY_URL", &hub.url)
        .env("BIT_CLOUD_TOKEN", "tok-secret-1234")
        .env("BITX_CI_EXPORT_BUSY_WAIT", "1")
        .env("BITX_EXPORT_BUSY_RETRY_MS", "200");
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

/// A workspace on bit.cloud's scope acme.shop (no remote of its own: it exports to the stub), its two independent
/// components tagged and exported, committed on main with a bare origin; and the stub with its scope server.
fn repo() -> (Helper, Hub) {
    let h = Helper::new_with_scope(SCOPE);
    // the scope bit.cloud serves: a bare scope behind `bitx scope serve`, not a remote of the workspace's own
    let dir = h.remote(SCOPE);
    let p = h.path(".bit/scope.json");
    let mut v: Value = serde_json::from_str(&h.read(".bit/scope.json")).unwrap();
    v["remotes"].as_object_mut().unwrap().remove(SCOPE);
    fs::write(p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let server = start_scope_server(&h, &dir, &[]);
    let hub = Hub::start(&server.url, &dir);
    h.keep(server);
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            &format!("module.exports = () => '{c}';"),
        );
        h.bit(&format!("add {c}"));
    }
    let r = bitx(&h, &hub, &["tag", "-m", "initial"], &[]);
    assert!(r.ok, "{}", r.out);
    let r = bitx(&h, &hub, &["export"], &[]);
    assert!(r.ok, "{}", r.out);
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    git(
        &h.root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(&h.ws, &["init", "-q", "-b", "main"]);
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-q", "-m", "initial"]);
    git(
        &h.ws,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&h.ws, &["push", "-q", "-u", "origin", "main"]);
    git(&h.ws, &["remote", "set-head", "origin", "main"]);
    (h, hub)
}

/// A change to `comp`, committed and pushed to main (a merge).
fn merge_change(h: &Helper, comp: &str, text: &str) -> String {
    h.write(
        &format!("{comp}/index.js"),
        &format!("module.exports = () => '{comp} {text}';"),
    );
    git(
        &h.ws,
        &["commit", "-q", "-am", &format!("fix: {comp} {text}")],
    );
    git(&h.ws, &["push", "-q", "origin", "main"]);
    git(&h.ws, &["rev-parse", "HEAD"])
}

/// `bitx ci run` for the push of `sha` to main (GitHub Actions).
fn merge_run(h: &Helper, hub: &Hub, sha: &str) -> Run {
    let file = h.root.join(format!("push-{sha}.json"));
    fs::write(&file, json!({ "ref": "refs/heads/main", "repository": { "default_branch": "main", "full_name": "acme/shop" } }).to_string()).unwrap();
    let file = file.to_string_lossy().to_string();
    bitx(
        h,
        hub,
        &["ci", "run", "--skip-install"],
        &[
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_EVENT_NAME", "push"),
            ("GITHUB_EVENT_PATH", &file),
            ("GITHUB_REPOSITORY", "acme/shop"),
            ("GITHUB_REF", "refs/heads/main"),
            ("GITHUB_SHA", sha),
        ],
    )
}

/// A new CI runner for the next job: the checkout as git has it, no local scope.
fn fresh_runner(h: &Helper) {
    git(&h.ws, &["fetch", "-q", "origin"]);
    git(&h.ws, &["reset", "-q", "--hard", "origin/main"]);
    git(&h.ws, &["clean", "-fdq"]);
    let _ = fs::remove_dir_all(h.path(".bit"));
}

/// main's version of `comp` in origin's `.bitmap`.
fn origin_version(h: &Helper, comp: &str) -> String {
    git(&h.ws, &["fetch", "-q", "origin"]);
    let s = git(&h.ws, &["show", "origin/main:.bitmap"]);
    let v: Value = serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap();
    v[comp]["version"].as_str().unwrap_or_default().to_string()
}

/// The versions of `comp` the scope bit.cloud serves has (its Component object, read in the bare scope).
fn scope_versions(h: &Helper, hub: &Hub, comp: &str) -> Vec<String> {
    let out = Command::new(bin())
        .current_dir(&hub.dir)
        .args(["cat-component", &format!("{SCOPE}/{comp}")])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value =
        serde_json::from_str(&text[text.find('{').unwrap_or(0)..]).unwrap_or(Value::Null);
    let mut tags: Vec<String> = v["versions"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    tags.sort();
    tags
}

/// A merge whose export stays queued: the run fails with CI advice naming the versions to wait for, keeps its tags,
/// and commits nothing back.
#[test]
fn a_queued_merge_fails_with_ci_advice_keeps_its_tags_and_commits_nothing_back() {
    let (h, hub) = repo();
    let before = git(&h.ws, &["rev-parse", "origin/main"]);
    let sha = merge_change(&h, "comp1", "two");
    hub.answer(&[Put::Busy]);
    let r = merge_run(&h, &hub, &sha);
    assert!(!r.ok, "{}", r.out);
    assert!(hub.puts() >= 2, "not sent again:\n{}", r.out);
    assert!(
        r.out.contains(&format!(
            "bit.cloud is busy with another export of {SCOPE} (export "
        )),
        "{}",
        r.out
    );
    assert!(r.out.contains(&format!("Re-run this job once bit.cloud shows {SCOPE}/comp1@0.0.2: a run before that makes new versions that conflict with the queued ones")), "{}", r.out);
    assert!(
        r.out
            .contains("bit.cloud queued the export: its versions are kept")
            && !r.out.contains("Rolling Back"),
        "{}",
        r.out
    );
    assert_eq!(
        git(&h.ws, &["ls-remote", "origin", "refs/heads/main"])
            .split_whitespace()
            .next()
            .unwrap(),
        sha,
        "a commit-back was pushed:\n{}",
        r.out
    );
    assert_ne!(sha, before);
    assert_eq!(origin_version(&h, "comp1"), "0.0.1");
}

/// The queued export completed by bit.cloud after the run failed: the job's re-run takes bit.cloud's version - it
/// doesn't tag it again - and commits it back; the next merge continues from it.
#[test]
fn a_merge_bit_cloud_completed_later_is_adopted_committed_back_and_continued() {
    let (h, hub) = repo();
    let sha = merge_change(&h, "comp1", "two");
    hub.answer(&[Put::Busy]);
    let r = merge_run(&h, &hub, &sha);
    assert!(!r.ok, "{}", r.out);
    // bit.cloud completes it later
    hub.complete_last();
    assert!(
        scope_versions(&h, &hub, "comp1").contains(&"0.0.2".to_string()),
        "{:?}",
        scope_versions(&h, &hub, "comp1")
    );
    // the job re-run on a new runner: nothing to tag, bit.cloud's version committed back
    hub.answer(&[Put::Store]);
    let puts = hub.puts();
    fresh_runner(&h);
    let r = merge_run(&h, &hub, &sha);
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out.contains("tagged 1 component"),
        "tagged again:\n{}",
        r.out
    );
    assert!(
        r.out
            .contains("bit.cloud has newer versions this repository doesn't record"),
        "{}",
        r.out
    );
    assert_eq!(hub.puts(), puts, "exported again:\n{}", r.out);
    assert_eq!(origin_version(&h, "comp1"), "0.0.2", "{}", r.out);
    assert!(
        !scope_versions(&h, &hub, "comp1").contains(&"0.0.3".to_string()),
        "{}",
        r.out
    );
    // the next merge: from 0.0.2
    fresh_runner(&h);
    let sha = merge_change(&h, "comp1", "three");
    let r = merge_run(&h, &hub, &sha);
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("tagged 1 component") && r.out.contains(&format!("{SCOPE}/comp1@0.0.3")),
        "{}",
        r.out
    );
    assert_eq!(origin_version(&h, "comp1"), "0.0.3", "{}", r.out);
    assert_eq!(origin_version(&h, "comp2"), "0.0.1", "{}", r.out);
}

/// Completed later, and the next run is a later merge (not a re-run): it takes bit.cloud's version of the queued
/// component, doesn't tag it again, tags its own change, and commits both back.
#[test]
fn the_next_merge_after_a_completed_queued_export_adopts_it_and_tags_only_its_own() {
    let (h, hub) = repo();
    let sha = merge_change(&h, "comp1", "two");
    hub.answer(&[Put::Busy]);
    assert!(!merge_run(&h, &hub, &sha).ok);
    hub.complete_last();
    hub.answer(&[Put::Store]);
    fresh_runner(&h);
    let sha = merge_change(&h, "comp2", "two");
    let r = merge_run(&h, &hub, &sha);
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("tagged 1 component")
            && r.out.contains(&format!("{SCOPE}/comp2@0.0.2"))
            && !r.out.contains(&format!("{SCOPE}/comp1@0.0.3")),
        "{}",
        r.out
    );
    assert_eq!(origin_version(&h, "comp1"), "0.0.2", "{}", r.out);
    assert_eq!(origin_version(&h, "comp2"), "0.0.2", "{}", r.out);
}
