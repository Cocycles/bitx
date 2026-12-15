//! A registry (or the proxy in front of it) that stops answering never keeps an install going for hours: every request
//! to it waits out its timeouts, four tries each, so an install of thousands of packages took hours before failing.
//! Once a host fails a run of requests in a row - no answer, or headers and then a body that never comes - it isn't
//! asked again this install, for metadata as for downloads, and the install fails saying it couldn't reach it.
//!
//! Offline: the registry is a server on 127.0.0.1 that takes every connection and never answers, with
//! `BITX_REGISTRY_RESPONSE_TIMEOUT=1` so a timeout is a second, not a minute. A registry overloaded for a moment (a
//! burst of 503s, at the start or mid-download) is still a registry that answers: retried, never cut off.

use crate::common;

use common::*;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A registry on 127.0.0.1 that reads each request and never answers it. Counts the requests it got.
struct Stalled {
    url: String,
    asked: Arc<AtomicUsize>,
}

impl Stalled {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let n = asked.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let n = n.clone();
                std::thread::spawn(move || serve(client, &n));
            }
        });
        Stalled { url, asked }
    }
}

fn serve(mut client: TcpStream, asked: &AtomicUsize) {
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match client.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    asked.fetch_add(1, Ordering::SeqCst);
    // taken, never answered: held open until the install gave up on it
    let _ = client.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = client.read(&mut buf);
}

/// `n` packages (`stalled-1`…) in the workspace policy.
fn policy_with(h: &Helper, n: usize) {
    let p = h.path("workspace.jsonc");
    let text = std::fs::read_to_string(&p).unwrap();
    let deps: Vec<String> = (1..=n)
        .map(|i| format!("\"stalled-{i}\": \"1.0.0\""))
        .collect();
    assert!(text.contains("\"dependencies\": {}"), "{text}");
    std::fs::write(
        &p,
        text.replacen(
            "\"dependencies\": {}",
            &format!("\"dependencies\": {{ {} }}", deps.join(", ")),
            1,
        ),
    )
    .unwrap();
}

fn install(h: &Helper, registry: &str) -> (Run, Duration) {
    let started = Instant::now();
    let r = h.run_with(
        "install",
        &[
            ("BITX_NPM_REGISTRY_URL", registry),
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
            ("BITX_REGISTRY_RESPONSE_TIMEOUT", "1"),
        ],
    );
    (r, started.elapsed())
}

/// A registry that takes connections and never answers: once a run of metadata requests timed out, the rest aren't
/// sent. Before, each of the 200 packages was asked four times (800 requests, a timeout each: with the default
/// minute-long timeout, 25 minutes for 200 packages, hours for a real workspace).
#[test]
fn metadata_from_a_registry_that_never_answers_stops_being_asked() {
    let h = Helper::new();
    policy_with(&h, 200);
    let reg = Stalled::start();
    let (r, took) = install(&h, &reg.url);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("couldn't be fetched") && r.out.contains("connections are being cut"),
        "{}",
        r.out
    );
    let asked = reg.asked.load(Ordering::SeqCst);
    // (asked for 20 s - HOST_CUT_OFF_FOR, so a proxy that resets the first connections isn't cut off - then no more:
    // about 350 requests at one second each, not all 800)
    assert!(
        asked < 500,
        "{asked} metadata requests to a registry that answered none:\n{}",
        r.out
    );
    assert!(took < Duration::from_secs(60), "{took:?}:\n{}", r.out);
}

/// A front for `upstream` (an npm registry on 127.0.0.1) that answers requests `from+1`..=`from+n` with HTTP 503
/// itself - a registry overloaded for a moment - and forwards every other one. Counts the requests it got.
struct Overloaded {
    url: String,
    asked: Arc<AtomicUsize>,
}

impl Overloaded {
    fn start(upstream: &str, from: usize, n: usize) -> Self {
        let rest = upstream.strip_prefix("http://").unwrap();
        let (host, path) = rest
            .split_once('/')
            .map(|(h, p)| (h.to_string(), format!("/{p}")))
            .unwrap_or((rest.to_string(), String::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}{path}", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let counter = asked.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (counter, host) = (counter.clone(), host.clone());
                std::thread::spawn(move || {
                    let k = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    overloaded_or_forwarded(client, &host, k > from && k <= from + n);
                });
            }
        });
        Overloaded { url, asked }
    }
}

/// One client request: a 503, or the upstream's own answer (each on a connection of its own).
fn overloaded_or_forwarded(mut client: TcpStream, upstream: &str, overloaded: bool) {
    use std::io::Write;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match client.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    if overloaded {
        let _ = client.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        );
        return;
    }
    let text = String::from_utf8_lossy(&head[..head.len() - 4]).to_string();
    let mut lines: Vec<&str> = text
        .split("\r\n")
        .filter(|l| !l.to_lowercase().starts_with("connection:"))
        .collect();
    lines.push("Connection: close");
    let Ok(mut up) = TcpStream::connect(upstream) else {
        return;
    };
    if up
        .write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
        .is_err()
    {
        return;
    }
    let mut answer = Vec::new();
    let _ = up.read_to_end(&mut answer);
    let _ = client.write_all(&answer);
}

/// `n` packages `burst-1`… published to a registry of the case, in the workspace policy.
fn published(h: &Helper, n: usize) -> NpmRegistry {
    let npm = h.extra_npm_registry("npm", &[]);
    for i in 1..=n {
        npm.publish(h, &Package::new(&format!("burst-{i}"), "1.0.0"));
    }
    let p = h.path("workspace.jsonc");
    let text = std::fs::read_to_string(&p).unwrap();
    let deps: Vec<String> = (1..=n)
        .map(|i| format!("\"burst-{i}\": \"1.0.0\""))
        .collect();
    std::fs::write(
        &p,
        text.replacen(
            "\"dependencies\": {}",
            &format!("\"dependencies\": {{ {} }}", deps.join(", ")),
            1,
        ),
    )
    .unwrap();
    npm
}

fn install_through(h: &Helper, registry: &str) -> Run {
    let store = h.root.join("fresh-store").display().to_string();
    h.run_with(
        "install",
        &[
            ("BITX_NPM_REGISTRY_URL", registry),
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
            ("BITX_STORE", &store),
        ],
    )
}

/// A registry that answers its first 40 requests with 503 (overloaded as the install starts, more requests than the
/// install sends at once) is a registry that answers: each request is retried with backoff, the host is never cut
/// off, and the install succeeds.
#[test]
fn a_registry_overloaded_as_the_install_starts_is_not_cut_off() {
    let h = Helper::new();
    let npm = published(&h, 60);
    let front = Overloaded::start(&npm.url, 0, 40);
    let r = install_through(&h, &front.url);
    assert!(r.ok, "{}", r.out);
    assert!(
        h.path("node_modules/burst-60/package.json").exists(),
        "{}",
        r.out
    );
    assert!(front.asked.load(Ordering::SeqCst) > 40);
}

/// The same burst of 503s in the middle of the downloads: retried, never cut off, the install succeeds (it failed,
/// saying connections were being cut, when gateway errors counted as a host that's down).
#[test]
fn a_registry_overloaded_mid_download_is_not_cut_off() {
    let h = Helper::new();
    let npm = published(&h, 60);
    // (the 60 metadata requests answered, then the next 40 - downloads - overloaded)
    let front = Overloaded::start(&npm.url, 60, 40);
    let r = install_through(&h, &front.url);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("connections are being cut"), "{}", r.out);
    assert!(
        h.path("node_modules/burst-1/package.json").exists(),
        "{}",
        r.out
    );
}

/// A front for `upstream` that answers requests for `package` (its metadata or its tarball) with HTTP 409 Conflict
/// - bit.cloud's registry answered one for a package mid-update - the first `times` times, and forwards the rest.
struct Conflicted {
    url: String,
    conflicts: Arc<AtomicUsize>,
}

impl Conflicted {
    fn start(upstream: &str, package: &str, times: usize) -> Self {
        let rest = upstream.strip_prefix("http://").unwrap();
        let (host, path) = rest
            .split_once('/')
            .map(|(h, p)| (h.to_string(), format!("/{p}")))
            .unwrap_or((rest.to_string(), String::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}{path}", listener.local_addr().unwrap());
        let conflicts = Arc::new(AtomicUsize::new(0));
        let (counter, package) = (conflicts.clone(), package.to_string());
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let (counter, host, package) = (counter.clone(), host.clone(), package.clone());
                std::thread::spawn(move || {
                    use std::io::Write;
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match client.read(&mut byte) {
                            Ok(1) => head.push(byte[0]),
                            _ => return,
                        }
                    }
                    let line = String::from_utf8_lossy(&head)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let target = line.split(' ').nth(1).unwrap_or_default();
                    let asks = target.ends_with(&format!("/{package}"))
                        || target.contains(&format!("/{package}/-/"));
                    if asks && counter.fetch_add(1, Ordering::SeqCst) < times {
                        let _ = client.write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        return;
                    }
                    let text = String::from_utf8_lossy(&head[..head.len() - 4]).to_string();
                    let mut lines: Vec<&str> = text
                        .split("\r\n")
                        .filter(|l| !l.to_lowercase().starts_with("connection:"))
                        .collect();
                    lines.push("Connection: close");
                    let Ok(mut up) = TcpStream::connect(&host) else {
                        return;
                    };
                    if up
                        .write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
                        .is_err()
                    {
                        return;
                    }
                    let mut answer = Vec::new();
                    let _ = up.read_to_end(&mut answer);
                    let _ = client.write_all(&answer);
                });
            }
        });
        Conflicted { url, conflicts }
    }
}

/// `conflict-top`, depending on `conflict-dep`, published to a registry of the case and in the workspace policy.
fn published_with_dependency(h: &Helper) -> NpmRegistry {
    let npm = h.extra_npm_registry("npm", &[]);
    npm.publish(h, &Package::new("conflict-dep", "1.0.0"));
    npm.publish(
        h,
        &Package::new("conflict-top", "1.0.0")
            .manifest(serde_json::json!({ "dependencies": { "conflict-dep": "^1.0.0" } })),
    );
    let p = h.path("workspace.jsonc");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(
        &p,
        text.replacen(
            "\"dependencies\": {}",
            "\"dependencies\": { \"conflict-top\": \"1.0.0\" }",
            1,
        ),
    )
    .unwrap();
    npm
}

/// A 409 for one package, once: retried like a 503, the install succeeds, bit.lock records the package with its
/// dependent, and a frozen install finds nothing to resolve. Before, the 409 left the package out as "couldn't
/// resolve", the install still passed with an incomplete bit.lock, and the next `install --frozen` failed.
#[test]
fn a_registry_conflict_once_is_retried_and_the_lock_is_complete() {
    let h = Helper::new();
    let npm = published_with_dependency(&h);
    let front = Conflicted::start(&npm.url, "conflict-dep", 1);
    let r = install_through(&h, &front.url);
    assert!(r.ok, "{}", r.out);
    assert!(
        front.conflicts.load(Ordering::SeqCst) >= 2,
        "the package was asked for again after the 409"
    );
    let lock = std::fs::read_to_string(h.path("bit.lock")).unwrap();
    assert!(
        lock.contains("conflict-top@1.0.0") && lock.contains("conflict-dep@1.0.0"),
        "{lock}"
    );
    assert!(
        h.path("node_modules/conflict-top/package.json").exists(),
        "{}",
        r.out
    );
    let store = h.root.join("fresh-store").display().to_string();
    let frozen = h.run_with(
        "install --frozen",
        &[
            ("BITX_NPM_REGISTRY_URL", &front.url),
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
            ("BITX_STORE", &store),
        ],
    );
    assert!(frozen.ok, "{}", frozen.out);
}

/// A 409 that outlasts the retries is no answer about the package: the install fails naming it and the status, and
/// writes no bit.lock that leaves it (and its dependent) out.
#[test]
fn a_registry_conflict_that_persists_fails_the_install_without_a_partial_lock() {
    let h = Helper::new();
    let npm = published_with_dependency(&h);
    let lock_before = std::fs::read_to_string(h.path("bit.lock")).ok();
    let front = Conflicted::start(&npm.url, "conflict-dep", usize::MAX);
    let r = install_through(&h, &front.url);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("conflict-dep") && r.out.contains("409"),
        "{}",
        r.out
    );
    assert_eq!(
        std::fs::read_to_string(h.path("bit.lock")).ok(),
        lock_before,
        "{}",
        r.out
    );
}

/// A front for `upstream` that answers the first `times` requests for each path (a package's metadata, its tarball)
/// with HTTP 429 and `Retry-After: 1` - a registry several CI jobs rate-limit at once - and forwards the rest.
struct RateLimiting {
    url: String,
    limited: Arc<AtomicUsize>,
}

impl RateLimiting {
    fn start(upstream: &str, times: usize) -> Self {
        let rest = upstream.strip_prefix("http://").unwrap();
        let (host, path) = rest
            .split_once('/')
            .map(|(h, p)| (h.to_string(), format!("/{p}")))
            .unwrap_or((rest.to_string(), String::new()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}{path}", listener.local_addr().unwrap());
        let limited = Arc::new(AtomicUsize::new(0));
        let seen: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>> = Arc::default();
        let counter = limited.clone();
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let (counter, host, seen) = (counter.clone(), host.clone(), seen.clone());
                std::thread::spawn(move || {
                    use std::io::Write;
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match client.read(&mut byte) {
                            Ok(1) => head.push(byte[0]),
                            _ => return,
                        }
                    }
                    let line = String::from_utf8_lossy(&head)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    let target = line.split(' ').nth(1).unwrap_or_default().to_string();
                    let n = {
                        let mut seen = seen.lock().unwrap();
                        let n = seen.entry(target).or_default();
                        *n += 1;
                        *n
                    };
                    if n <= times {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let _ = client.write_all(b"HTTP/1.1 429 Too Many Requests\r\nretry-after: 1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        return;
                    }
                    let text = String::from_utf8_lossy(&head[..head.len() - 4]).to_string();
                    let mut lines: Vec<&str> = text
                        .split("\r\n")
                        .filter(|l| !l.to_lowercase().starts_with("connection:"))
                        .collect();
                    lines.push("Connection: close");
                    let Ok(mut up) = TcpStream::connect(&host) else {
                        return;
                    };
                    if up
                        .write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
                        .is_err()
                    {
                        return;
                    }
                    let mut answer = Vec::new();
                    let _ = up.read_to_end(&mut answer);
                    let _ = client.write_all(&answer);
                });
            }
        });
        RateLimiting { url, limited }
    }
}

/// A registry that rate-limits every package's first four requests (429, Retry-After: 1) - more than the usual four
/// tries - is waited out: the install slows down for it, says it's rate-limited, and succeeds with every package.
#[test]
fn a_rate_limiting_registry_is_waited_out() {
    let h = Helper::new();
    let npm = published(&h, 20);
    let front = RateLimiting::start(&npm.url, 4);
    let r = install_through(&h, &front.url);
    assert!(r.ok, "{}", r.out);
    assert!(
        front.limited.load(Ordering::SeqCst) >= 80,
        "{} rate-limited answers",
        front.limited.load(Ordering::SeqCst)
    );
    for i in 1..=20 {
        assert!(
            h.path(&format!("node_modules/burst-{i}/package.json"))
                .exists(),
            "burst-{i}:\n{}",
            r.out
        );
    }
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(log.contains("is rate-limiting this install"), "{log}");
}
