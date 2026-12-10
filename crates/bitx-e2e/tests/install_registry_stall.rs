//! A registry (or the proxy in front of it) that stops answering never keeps an install going for hours: every request
//! to it waits out its timeouts, four tries each, so an install of thousands of packages took hours before failing.
//! Once a host fails a run of requests in a row - no answer, or headers and then a body that never comes - it isn't
//! asked again this install, for metadata as for downloads, and the install fails saying it couldn't reach it.
//!
//! Offline: the registry is a server on 127.0.0.1 that takes every connection and never answers, with `BITX_REGISTRY_RESPONSE_TIMEOUT=1` so a timeout is a second, not a minute.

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
    let deps: Vec<String> = (1..=n).map(|i| format!("\"stalled-{i}\": \"1.0.0\"")).collect();
    assert!(text.contains("\"dependencies\": {}"), "{text}");
    std::fs::write(&p, text.replacen("\"dependencies\": {}", &format!("\"dependencies\": {{ {} }}", deps.join(", ")), 1)).unwrap();
}

fn install(h: &Helper, registry: &str) -> (Run, Duration) {
    let started = Instant::now();
    let r = h.run_with("install", &[("BITX_NPM_REGISTRY_URL", registry), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_REGISTRY_RESPONSE_TIMEOUT", "1")]);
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
    assert!(r.out.contains("couldn't be fetched") && r.out.contains("connections are being cut"), "{}", r.out);
    let asked = reg.asked.load(Ordering::SeqCst);
    assert!(asked < 200, "{asked} metadata requests to a registry that answered none:\n{}", r.out);
    assert!(took < Duration::from_secs(60), "{took:?}:\n{}", r.out);
}
