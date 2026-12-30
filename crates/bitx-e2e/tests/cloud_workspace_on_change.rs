//! A Bit Cloud cloud workspace (`_WORKSPACE_ID` set, as its pod does) tells Bit Cloud when a command changed the
//! workspace, as legacy's `@teambit/workspaces.workspace-events` plugin did: one `POST <BIT_CLOUD_API>/cloud-workspaces/api/on-change`
//! with `{"workspaceId": …}` at the command's end, the bit.cloud token only to a trusted API. Read-only commands, and
//! any command outside a cloud workspace, send nothing. A server that's down, failing or hung changes nothing in the
//! command's output or exit code, and holds its end at most ~2 s. `bitx watch` sends once, debounced, after several
//! component changes.
//!
//! Bit Cloud is a stand-in on 127.0.0.1 recording each request. Nothing reaches bit.cloud.

use crate::common;

use common::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ON_CHANGE: &str = "/cloud-workspaces/api/on-change";
const WORKSPACE_ID: &str = "cw-1234";
const TOKEN: &str = "test-token-cloud-ws";

/// One request the stand-in received.
#[derive(Debug, Clone)]
struct Request {
    method: String,
    /// the request target as sent (an absolute URL when it came through the stand-in as a proxy)
    path: String,
    /// names lower-cased
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ok,
    Fail,
    /// reads the request, never answers
    Hang,
}

/// The Bit Cloud stand-in.
struct Cloud {
    url: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

impl Cloud {
    fn start(mode: Mode) -> Cloud {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let record = record.clone();
                std::thread::spawn(move || serve(conn, mode, record));
            }
        });
        Cloud { url, seen }
    }

    fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    fn on_change(&self) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.path.ends_with(ON_CHANGE)).collect()
    }
}

/// A request line and its headers (None: the connection closed first).
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<(String, HashMap<String, String>)> {
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut headers = HashMap::new();
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).ok()? == 0 || l == "\r\n" {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Some((first.trim().to_string(), headers))
}

fn serve(conn: TcpStream, mode: Mode, record: Arc<Mutex<Vec<Request>>>) {
    let mut out = conn.try_clone().unwrap();
    let mut reader = BufReader::new(conn);
    let Some((mut first, mut headers)) = read_head(&mut reader) else { return };
    // (as a proxy: a CONNECT tunnel, the request itself inside it)
    if first.starts_with("CONNECT ") {
        let _ = out.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
        let Some(inner) = read_head(&mut reader) else { return };
        (first, headers) = inner;
    }
    let mut parts = first.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    let _ = reader.read_exact(&mut body);
    record.lock().unwrap().push(Request { method, path, headers, body: String::from_utf8_lossy(&body).to_string() });
    match mode {
        Mode::Ok => {
            let _ = out.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
        }
        Mode::Fail => {
            let _ = out.write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 5\r\nconnection: close\r\n\r\nboom!");
        }
        Mode::Hang => std::thread::sleep(Duration::from_secs(60)),
    }
}

/// A URL nothing listens on.
fn unreachable_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// The bit.cloud token in the case's global config (`user.token`), as `bitx login` leaves it.
fn login(h: &Helper) {
    let home = h.root.join("home");
    let dir = if cfg!(windows) { home.join("AppData").join("Local").join("Bitx") } else { home.join("Library").join("Caches").join("Bitx") };
    let config = dir.join("config").join("config.json");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let mut values: Value = std::fs::read(&config).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    values["user.token"] = json!(TOKEN);
    std::fs::write(&config, serde_json::to_vec_pretty(&values).unwrap()).unwrap();
}

/// `bitx <line>` in a cloud workspace whose Bit Cloud API is `api`: its output, and how long it took.
fn run_in_cloud(h: &Helper, line: &str, api: &str) -> (Output, Duration) {
    let started = Instant::now();
    let out = h.command_with(line, &[("_WORKSPACE_ID", WORKSPACE_ID), ("BIT_CLOUD_API", api)]).stdin(Stdio::null()).output().unwrap();
    (out, started.elapsed())
}

fn ok_in_cloud(h: &Helper, line: &str, cloud: &Cloud) {
    let (out, _) = run_in_cloud(h, line, &cloud.url);
    assert!(out.status.success(), "bitx {line} failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn assert_notice(r: &Request, with_token: bool) {
    assert_eq!(r.method, "POST");
    assert_eq!(r.headers.get("content-type").map(String::as_str), Some("application/json"), "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("body isn't JSON ({e}): {r:?}"));
    assert_eq!(body, json!({ "workspaceId": WORKSPACE_ID }));
    if with_token {
        assert_eq!(r.headers.get("authorization").map(String::as_str), Some(format!("Bearer {TOKEN}").as_str()), "{r:?}");
    } else {
        assert!(!r.headers.contains_key("authorization"), "the token went to an untrusted API: {r:?}");
    }
}

#[test]
fn lane_create_tells_bit_cloud_once() {
    let h = Helper::new();
    login(&h);
    let cloud = Cloud::start(Mode::Ok);
    ok_in_cloud(&h, "lane create x", &cloud);
    let got = cloud.requests();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].path, ON_CHANGE);
    assert_notice(&got[0], true);
}

#[test]
fn snap_and_switch_tell_bit_cloud_once_each() {
    let h = Helper::new();
    login(&h);
    h.populate(2);
    h.bit("lane create dev");
    let cloud = Cloud::start(Mode::Ok);
    ok_in_cloud(&h, "snap -m first", &cloud);
    assert_eq!(cloud.on_change().len(), 1, "snap: {:?}", cloud.requests());
    ok_in_cloud(&h, "switch main", &cloud);
    let got = cloud.on_change();
    assert_eq!(got.len(), 2, "switch: {:?}", cloud.requests());
    for r in &got {
        assert_notice(r, true);
    }
}

#[test]
fn read_only_commands_tell_bit_cloud_nothing() {
    let h = Helper::new();
    login(&h);
    h.populate(2);
    h.bit("lane create dev");
    let cloud = Cloud::start(Mode::Ok);
    for line in ["status", "status --json", "lane list", "list", "show comp1"] {
        ok_in_cloud(&h, line, &cloud);
        assert!(cloud.requests().is_empty(), "{line} sent: {:?}", cloud.requests());
    }
}

#[test]
fn outside_a_cloud_workspace_nothing_is_sent() {
    let h = Helper::new();
    login(&h);
    let cloud = Cloud::start(Mode::Ok);
    let out = h.command_with("lane create x", &[("BIT_CLOUD_API", &cloud.url)]).env_remove("_WORKSPACE_ID").output().unwrap();
    assert!(out.status.success());
    let out = h.command_with("lane create y", &[("BIT_CLOUD_API", &cloud.url), ("_WORKSPACE_ID", "  ")]).output().unwrap();
    assert!(out.status.success());
    assert!(cloud.requests().is_empty(), "{:?}", cloud.requests());
}

/// The same command (`add --json`, what Bit Cloud parses) in two fresh workspaces, outside a cloud workspace and in
/// one whose Bit Cloud is `api`: the same stdout, stderr and exit code, and at most ~2 s longer (the request's bound) -
/// whatever Bit Cloud does.
fn unaffected_by(api: &str) {
    const LINE: &str = "add comp1 --json";
    let baseline = Helper::new();
    baseline.write("comp1/index.js", "module.exports = () => 'comp1';");
    let started = Instant::now();
    let plain = baseline.command(LINE).env_remove("_WORKSPACE_ID").stdin(Stdio::null()).output().unwrap();
    let normal = started.elapsed();
    let h = Helper::new();
    login(&h);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    let (out, took) = run_in_cloud(&h, LINE, api);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), plain.status.code());
    assert_eq!(String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&plain.stdout));
    assert_eq!(String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&plain.stderr));
    // (2 s for the request, the rest a busy machine's noise)
    assert!(took <= normal + Duration::from_millis(3000), "took {took:?}, {normal:?} without the notice");
}

#[test]
fn an_unreachable_bit_cloud_changes_nothing() {
    unaffected_by(&unreachable_url());
}

#[test]
fn a_failing_bit_cloud_changes_nothing() {
    let cloud = Cloud::start(Mode::Fail);
    unaffected_by(&cloud.url);
    assert_eq!(cloud.on_change().len(), 1, "{:?}", cloud.requests());
}

#[test]
fn a_hung_bit_cloud_holds_the_command_two_seconds_at_most() {
    let cloud = Cloud::start(Mode::Hang);
    unaffected_by(&cloud.url);
    assert_eq!(cloud.on_change().len(), 1, "{:?}", cloud.requests());
}

/// A loopback `BIT_CLOUD_API` (plain http) with a proxy in the environment and no `NO_PROXY`: the notice goes to it
/// directly, never through the proxy - which would see the token in the clear.
#[test]
fn a_loopback_api_is_never_reached_through_a_proxy() {
    let h = Helper::new();
    login(&h);
    let cloud = Cloud::start(Mode::Ok);
    let proxy = Cloud::start(Mode::Ok);
    let mut c = h.command_with("lane create x", &[("_WORKSPACE_ID", WORKSPACE_ID), ("BIT_CLOUD_API", &cloud.url)]);
    for k in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY"] {
        c.env(k, &proxy.url);
    }
    let out = c.env("NO_PROXY", "").env("no_proxy", "").stdin(Stdio::null()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(proxy.requests().is_empty(), "the proxy saw: {:?}", proxy.requests());
    let got = cloud.on_change();
    assert_eq!(got.len(), 1, "{:?}", cloud.requests());
    assert_notice(&got[0], true);
}

/// A trusted API answering with a redirect to another host: not followed, so the token never goes there.
#[test]
fn a_redirect_is_not_followed() {
    let h = Helper::new();
    login(&h);
    let other = Cloud::start(Mode::Ok);
    // ("localhost": another host than the API's 127.0.0.1)
    let target = format!("{}{ON_CHANGE}", other.url.replace("127.0.0.1", "localhost"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut out = conn.try_clone().unwrap();
            let mut reader = BufReader::new(conn);
            if let Some((_, headers)) = read_head(&mut reader) {
                let mut body = vec![0; headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0)];
                let _ = reader.read_exact(&mut body);
                let _ = out.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nlocation: {target}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes());
            }
        }
    });
    let (out, _) = run_in_cloud(&h, "lane create x", &api);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(other.requests().is_empty(), "the redirect was followed: {:?}", other.requests());
}

/// A `BIT_CLOUD_API` that isn't bit.cloud's (nor this machine) gets the notice without the token. (It's reached
/// through the stand-in as the proxy: bitx's network settings apply to the notice too.)
#[test]
fn an_untrusted_api_gets_no_token() {
    let h = Helper::new();
    login(&h);
    let cloud = Cloud::start(Mode::Ok);
    let mut c = h.command_with("lane create x", &[("_WORKSPACE_ID", WORKSPACE_ID), ("BIT_CLOUD_API", "http://cloud-api.example.com")]);
    for k in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY"] {
        c.env(k, &cloud.url);
    }
    // (bit.cloud's own API isn't asked here: BITX_BIT_CLOUD=off would refuse any API but a loopback one)
    let out = c.env_remove("BITX_BIT_CLOUD").env("NO_PROXY", "").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let got = cloud.on_change();
    assert_eq!(got.len(), 1, "{:?}", cloud.requests());
    assert_notice(&got[0], false);
}

/// `bitx watch`: several component changes in a row, one notice once they stop.
#[test]
fn watch_tells_bit_cloud_once_after_a_burst_of_changes() {
    let h = Helper::new();
    login(&h);
    h.populate(2);
    let cloud = Cloud::start(Mode::Ok);
    let log = h.root.join("watch.log");
    let f = std::fs::File::create(&log).unwrap();
    let mut child = h
        .command_with("watch", &[("_WORKSPACE_ID", WORKSPACE_ID), ("BIT_CLOUD_API", &cloud.url)])
        .stdin(Stdio::null())
        .stdout(Stdio::from(f.try_clone().unwrap()))
        .stderr(Stdio::from(f))
        .spawn()
        .unwrap();
    struct Kill<'a>(&'a mut std::process::Child);
    impl Drop for Kill<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _kill = Kill(&mut child);
    let started = Instant::now();
    while !std::fs::read_to_string(&log).unwrap_or_default().contains("watching") && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(std::fs::read_to_string(&log).unwrap_or_default().contains("watching"), "watch didn't start: {}", std::fs::read_to_string(&log).unwrap_or_default());
    // (the start's own late events, if any, sent and done with)
    std::thread::sleep(Duration::from_secs(7));
    let before = cloud.on_change().len();
    for i in 0..4 {
        h.write("comp2/index.js", &format!("module.exports = () => 'comp2 v{i}';"));
        std::thread::sleep(Duration::from_millis(700));
    }
    // the changes go on for ~3 s, then the debounce's 5 s
    let waited = Instant::now();
    while cloud.on_change().len() == before && waited.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(200));
    }
    // (and no second one after it)
    std::thread::sleep(Duration::from_secs(7));
    let got = cloud.on_change();
    assert_eq!(got.len(), before + 1, "watch output:\n{}\nrequests: {got:?}", std::fs::read_to_string(&log).unwrap_or_default());
    assert_notice(got.last().unwrap(), true);
}
