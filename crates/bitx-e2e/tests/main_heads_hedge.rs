//! Fetching main's heads (`bitx status --updates`) when one scope is slow to answer: with the importer enabled, a
//! scope that hasn't answered within the hedge delay has the importer asked too. Its heads are taken when each is
//! the one the local scope knows or after it - the command finishes without waiting for the scope - and a stale
//! importer head (behind what's known here) is refused, the scope's own answer waited for.
//! The scope is `bitx scope serve` behind a front that holds its answer to requests for the component's object (the
//! scope's URL from the case's scope URL cache, as bit.cloud's lookup would give it); the importer is `bitx scope
//! serve` on a copy of the scope taken earlier, behind a front that maps the importer's paths to the scope's.

use crate::common;

use common::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const S: &str = "org.slow";

/// A server on a free 127.0.0.1 port forwarding every request to `upstream` (`http://host:port`), each on a
/// connection of its own: to `path` instead of the request's own when given, and held for `delay` first when its
/// body has `slow_for`. It records each request's line and body.
struct Front {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Front {
    fn start(upstream: &str, path: Option<&'static str>, slow: Option<(String, Duration)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream = upstream
            .strip_prefix("http://")
            .unwrap()
            .trim_end_matches('/')
            .to_string();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = seen.clone();
        let slow = Arc::new(slow);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (seen, upstream, slow) = (recorded.clone(), upstream.clone(), slow.clone());
                std::thread::spawn(move || {
                    serve_client(client, &upstream, path, &seen, slow.as_ref().as_ref())
                });
            }
        });
        Front {
            url: format!("http://127.0.0.1:{port}"),
            seen,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve_client(
    mut client: TcpStream,
    upstream: &str,
    path: Option<&str>,
    seen: &Mutex<Vec<String>>,
    slow: Option<&(String, Duration)>,
) {
    loop {
        let Some((head, body)) = read_request(&mut client) else {
            return;
        };
        let body_text = String::from_utf8_lossy(&body).to_string();
        seen.lock().unwrap().push(format!(
            "{}\n{body_text}",
            head.lines().next().unwrap_or_default()
        ));
        if let Some((part, delay)) = slow {
            if body_text.contains(part.as_str()) {
                std::thread::sleep(*delay);
            }
        }
        let Ok(mut up) = TcpStream::connect(upstream) else {
            return;
        };
        let mut lines: Vec<String> = head
            .split("\r\n")
            .filter(|l| !l.to_lowercase().starts_with("connection:"))
            .map(String::from)
            .collect();
        if let Some(p) = path {
            let mut parts: Vec<String> = lines[0].split(' ').map(String::from).collect();
            parts[1] = p.to_string();
            lines[0] = parts.join(" ");
        }
        lines.push("Connection: close".into());
        let _ = up.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes());
        let _ = up.write_all(&body);
        let mut answer = Vec::new();
        let _ = up.read_to_end(&mut answer);
        if client.write_all(&answer).is_err() {
            return;
        }
    }
}

/// A request's head (without the blank line) and body (`Content-Length` bytes); None when the client closed.
fn read_request(client: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match client.read(&mut byte) {
            Ok(1) => buf.push(byte[0]),
            _ => return None,
        }
    }
    let head = String::from_utf8_lossy(&buf[..buf.len() - 4]).to_string();
    let len = head
        .lines()
        .find_map(|l| {
            l.to_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    client.read_exact(&mut body).ok()?;
    Some((head, body))
}

fn sha1(s: &str) -> String {
    let mut child = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// The main head of `org.slow/comp1` as the workspace's scope last saw it on the remote.
fn remote_head(w: &Helper) -> String {
    let refs: Value =
        serde_json::from_str(&w.read(&format!(".bit/refs/remotes/{S}/main"))).unwrap();
    let item = refs
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == "comp1")
        .unwrap_or_else(|| panic!("{refs}"));
    item["head"].as_str().unwrap().to_string()
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

/// `status --updates` in `h` with the scope behind `scope_url` (from the scope URL cache, not scope.json) and the
/// importer at `importer_url`: (how long it took, its output).
fn status_updates(h: &Helper, scope_url: &str, importer_url: &str) -> (Duration, String) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        h.root.join("home/.bitx/scope-urls.json"),
        json!({ S: { "url": scope_url, "at": now } }).to_string(),
    )
    .unwrap();
    let started = Instant::now();
    let r = h.run_with(
        "status --updates",
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_IMPORTER", "1"),
            ("BITX_IMPORTER_URL", importer_url),
            ("BITX_IMPORTER_HEDGE_MS", "300"),
        ],
    );
    assert!(r.ok, "status --updates failed:\n{}", r.out);
    (started.elapsed(), r.out)
}

#[test]
fn a_slow_scope_has_the_importer_asked_and_only_a_head_at_or_after_the_known_one_is_taken() {
    let h = Helper::with_remote(S);
    let remote_dir = h.root.join(S);
    h.populate_in(S, 1);
    h.bit("tag");
    h.bit("export");
    // the importer's copy, from now: 0.0.1
    let stale = h.root.join("importer-stale");
    copy_dir(&remote_dir, &stale);

    let b = h.another_workspace("b", S);
    b.bit(&format!("import {S}/comp1 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    // the first workspace sees 0.0.2 on the remote (its scope directory, no importer)
    h.bit("lane create dev");
    h.bit("status --updates");
    assert_eq!(remote_head(&h), remote_head(&b));
    b.bit("tag --unmodified");
    b.bit("export");
    let v3 = remote_head(&b);

    // from now on the scope is a server bitx finds by its URL (as bit.cloud's lookup gives one), slow to send the
    // component's object
    let p = h.path(".bit/scope.json");
    let mut sj: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    sj["remotes"].as_object_mut().unwrap().remove(S);
    std::fs::write(&p, sj.to_string()).unwrap();
    let server = start_scope_server(&h, &remote_dir, &[]);
    let comp = sha1(&format!("{S}/comp1"));

    // the importer has 0.0.1, behind the 0.0.2 known here: refused, the scope's answer (0.0.3) waited for
    let slow = Front::start(
        &server.url,
        None,
        Some((comp.clone(), Duration::from_secs(6))),
    );
    let stale_server = start_scope_server(&h, &stale, &[]);
    let importer = Front::start(&stale_server.url, Some("/api/scope/fetch"), None);
    let (took, out) = status_updates(
        &h,
        &slow.url,
        &format!("{}/importer/api/fetch", importer.url),
    );
    assert!(
        importer.requests().iter().any(|r| r.contains(&comp)),
        "the importer was asked for the component: {:?}\n{out}",
        importer.requests()
    );
    assert!(
        took >= Duration::from_secs(6),
        "the stale importer answer was taken ({took:?}):\n{out}"
    );
    assert_eq!(remote_head(&h), v3, "{out}");

    // the importer has the remote's head (0.0.4), after the 0.0.3 known here: taken, without waiting for the scope
    b.bit("tag --unmodified");
    b.bit("export");
    let v4 = remote_head(&b);
    let fresh = h.root.join("importer-fresh");
    copy_dir(&remote_dir, &fresh);
    let slow = Front::start(
        &server.url,
        None,
        Some((comp.clone(), Duration::from_secs(60))),
    );
    let fresh_server = start_scope_server(&h, &fresh, &[]);
    let importer = Front::start(&fresh_server.url, Some("/api/scope/fetch"), None);
    let (took, out) = status_updates(
        &h,
        &slow.url,
        &format!("{}/importer/api/fetch", importer.url),
    );
    assert!(
        slow.requests().iter().any(|r| r.contains(&comp)),
        "the scope was asked first: {:?}",
        slow.requests()
    );
    assert!(
        took < Duration::from_secs(30),
        "waited for the slow scope ({took:?}):\n{out}"
    );
    assert_eq!(remote_head(&h), v4, "{out}");
    assert!(
        out.contains("comp1"),
        "main's new snap is listed as an update:\n{out}"
    );
}
