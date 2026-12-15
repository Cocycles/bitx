//! Every HTTP request bitx makes through ureq, timed (to the response's headers): a ureq middleware every agent gets
//! ([`crate::platform::http_agent`], [`config_builder`] for an agent with its own TLS). Each request is a debug line
//! (`GET registry.npmjs.org/react 200 120ms`); failures, retries and requests over 5 s are always logged; the
//! command's end has a summary (count, failures, the slowest 5). The heartbeat lists what's in flight.
//! Lines carry the method, host and path only - never a query string, credentials or headers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{human, redact};
use crate::progress;

/// A request slower than this is always logged.
pub const SLOW: Duration = Duration::from_secs(5);
/// At most this many failure lines per command (the summary counts the rest).
const MAX_FAILURE_LINES: usize = 20;

#[derive(Default)]
struct Stats {
    count: usize,
    failed: usize,
    retried: usize,
    failure_lines: usize,
    /// (duration, "GET host/path 200") - the slowest 5
    slowest: Vec<(Duration, String)>,
    /// per method+URL: the attempt number of the request in progress (1 again after a success - a poll repeats a
    /// request without retrying it) and whether the last one failed
    attempts: HashMap<String, (u32, bool)>,
}

static STATS: Mutex<Option<Stats>> = Mutex::new(None);
static IN_FLIGHT: Mutex<Vec<(u64, String, Instant)>> = Mutex::new(Vec::new());
static IN_FLIGHT_N: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The logging middleware.
pub struct Logger;

impl ureq::middleware::Middleware for Logger {
    fn handle(
        &self,
        request: ureq::http::Request<ureq::SendBody>,
        next: ureq::middleware::MiddlewareNext,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let method = request.method().as_str().to_string();
        let what = format!("{method} {}", target(&request.uri().to_string()));
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let attempt = {
            let mut g = STATS.lock().unwrap_or_else(|p| p.into_inner());
            let s = g.get_or_insert_with(Default::default);
            let (n, last_failed) = s.attempts.entry(what.clone()).or_insert((0, false));
            *n = if *last_failed { *n + 1 } else { 1 };
            *n
        };
        let started = Instant::now();
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((id, what.clone(), started));
        IN_FLIGHT_N.fetch_add(1, Ordering::Relaxed);
        let result = next.handle(request);
        let took = started.elapsed();
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(i, _, _)| *i != id);
        IN_FLIGHT_N.fetch_sub(1, Ordering::Relaxed);
        let outcome = match &result {
            Ok(r) => r.status().as_u16().to_string(),
            Err(e) => format!("failed ({e})"),
        };
        record(
            &what,
            &outcome,
            result.as_ref().map(|r| r.status().as_u16()).ok(),
            took,
            attempt,
        );
        result
    }
}

/// `host/path` of a URL (no scheme, credentials, query or fragment).
fn target(uri: &str) -> String {
    let u = redact::url(uri);
    u.split_once("://").map(|(_, r)| r.to_string()).unwrap_or(u)
}

/// Count a finished request and log what's worth a line.
fn record(what: &str, outcome: &str, status: Option<u16>, took: Duration, attempt: u32) {
    // a server error, a refusal, a transport failure (a 404 is an answer: registries and remotes are asked about
    // what may not exist)
    let failed = status.is_none_or(|s| s >= 400 && s != 404);
    let retry = attempt > 1;
    let line = if retry {
        format!("http: {what} {outcome} {} (attempt {attempt})", human(took))
    } else {
        format!("http: {what} {outcome} {}", human(took))
    };
    let always = {
        let mut g = STATS.lock().unwrap_or_else(|p| p.into_inner());
        let s = g.get_or_insert_with(Default::default);
        s.count += 1;
        if let Some(a) = s.attempts.get_mut(what) {
            a.1 = status.is_none_or(|c| c >= 500 || c == 429 || c == 408);
        }
        if retry {
            s.retried += 1;
        }
        let mut show_failure = false;
        if failed {
            s.failed += 1;
            if s.failure_lines < MAX_FAILURE_LINES {
                s.failure_lines += 1;
                show_failure = true;
            }
        }
        if s.slowest.len() < 5 || s.slowest.last().is_some_and(|(d, _)| took > *d) {
            s.slowest.push((
                took,
                format!(
                    "{what} {} {}",
                    status
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "failed".into()),
                    human(took)
                ),
            ));
            s.slowest.sort_by(|a, b| b.0.cmp(&a.0));
            s.slowest.truncate(5);
        }
        show_failure || retry || took >= SLOW
    };
    if always {
        progress::log_file(&line);
    } else {
        progress::debug(&line);
    }
}

/// Requests running now: (`GET host/path`, for how long), the oldest first.
pub fn in_flight() -> Vec<(String, Duration)> {
    let g = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
    g.iter().map(|(_, w, t)| (w.clone(), t.elapsed())).collect()
}

/// How many requests run now (lock-free: from a signal handler).
pub fn in_flight_count() -> usize {
    IN_FLIGHT_N.load(Ordering::Relaxed)
}

/// The command's summary line, when it made requests: `http: 412 requests, 0 failed, 1 retried; slowest: …`.
pub fn summary() {
    let g = STATS.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = g.as_ref().filter(|s| s.count > 0) else {
        return;
    };
    let slowest: Vec<&str> = s.slowest.iter().map(|(_, l)| l.as_str()).collect();
    progress::log_file(&format!(
        "http: {} requests, {} failed, {} retried; slowest: {}",
        s.count,
        s.failed,
        s.retried,
        slowest.join(", ")
    ));
}

/// A ureq agent config with the request log, for an agent that sets its own TLS (the registry's, with npm's CAs):
/// `ureq::Agent::config_builder()` otherwise.
pub fn config_builder() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    // (and `BITX_BIT_CLOUD=off`'s last guard: a request to bit.cloud's registry refused before it's sent)
    ureq::Agent::config_builder()
        .middleware(Logger)
        .middleware(crate::remote::CloudGate)
}

/// For an HTTP client bitx doesn't build with ureq (pnpm's engine): one request's outcome, counted and logged as
/// ureq's are. `attempt` is 1 for the first try.
pub fn record_external(
    method: &str,
    url: &str,
    status: Option<u16>,
    error: Option<&str>,
    took: Duration,
    attempt: u32,
) {
    let what = format!("{method} {}", target(url));
    let outcome = match (status, error) {
        (Some(s), _) => s.to_string(),
        (None, Some(e)) => format!("failed ({e})"),
        (None, None) => "failed".into(),
    };
    record(&what, &outcome, status, took, attempt);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_carry_no_query_or_credentials() {
        assert_eq!(
            target("https://u:secret@registry.example/a/-/a-1.0.0.tgz?token=x"),
            "registry.example/a/-/a-1.0.0.tgz"
        );
        assert_eq!(
            target("http://localhost:4873/react"),
            "localhost:4873/react"
        );
    }

    #[test]
    fn the_summary_keeps_the_slowest_five() {
        for i in 0..8u64 {
            record(
                &format!("GET host/p{i}"),
                "200",
                Some(200),
                Duration::from_millis(100 * i),
                1,
            );
        }
        record("GET host/p1", "503", Some(503), Duration::from_millis(5), 2);
        let g = STATS.lock().unwrap();
        let s = g.as_ref().unwrap();
        assert!(s.count >= 9 && s.failed >= 1 && s.retried >= 1);
        assert_eq!(s.slowest.len(), 5);
        assert!(
            s.slowest[0].1.starts_with("GET host/p7 200"),
            "{:?}",
            s.slowest
        );
    }
}
