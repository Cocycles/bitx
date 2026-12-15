//! pnpm's engine's events into bitx's log (`~/.bitx/logs/bitx.log`, through the sink bitx sets): its stages, every
//! request retry, failed lifecycle scripts, warnings and errors, and a summary of each install (packages fetched,
//! scripts run). The engine's own HTTP client isn't ureq: this is how its requests reach the log.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use pnpm_reporter::{
    FetchingProgressMessage, LifecycleMessage, LogEvent, LogLevel, Reporter, Stage,
};

static SINK: OnceLock<fn(&str)> = OnceLock::new();
static FETCHED: AtomicUsize = AtomicUsize::new(0);
static SCRIPTS: AtomicUsize = AtomicUsize::new(0);
static RETRIES: AtomicUsize = AtomicUsize::new(0);

/// Where the engine's lines go (bitx's log); none set, they're dropped.
pub fn set_log_sink(sink: fn(&str)) {
    let _ = SINK.set(sink);
}

fn log(line: &str) {
    if let Some(sink) = SINK.get() {
        sink(line);
    }
}

/// A URL without its query (tokens travel in some) or credentials.
fn short_url(url: &str) -> String {
    let u = url.split(['?', '#']).next().unwrap_or(url);
    match u.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            let host = rest[..end]
                .rsplit_once('@')
                .map(|(_, h)| h)
                .unwrap_or(&rest[..end]);
            format!("{scheme}://{host}{}", &rest[end..])
        }
        None => u.to_string(),
    }
}

/// The reporter the engine runs with.
pub struct LogReporter;

impl Reporter for LogReporter {
    fn emit(event: &LogEvent) {
        match event {
            LogEvent::Stage(s) => {
                let stage = match s.stage {
                    Stage::ResolutionStarted => "resolution started",
                    Stage::ResolutionDone => "resolution done",
                    Stage::ImportingStarted => "importing started",
                    Stage::ImportingDone => "importing done",
                };
                log(&format!("pnpm: {stage}"));
            }
            LogEvent::RequestRetry(r) => {
                RETRIES.fetch_add(1, Ordering::Relaxed);
                let status = r
                    .error
                    .http_status_code
                    .as_deref()
                    .or(r.error.code.as_deref())
                    .unwrap_or("");
                log(&format!(
                    "pnpm: retry {}/{} {} {} {status}: {}",
                    r.attempt,
                    r.max_retries,
                    r.method,
                    short_url(&r.url),
                    r.error.message
                ));
            }
            LogEvent::FetchingProgress(f) => {
                if let FetchingProgressMessage::Started {
                    attempt,
                    package_id,
                    ..
                } = &f.message
                {
                    FETCHED.fetch_add(1, Ordering::Relaxed);
                    if *attempt > 1 {
                        log(&format!("pnpm: fetching {package_id}, attempt {attempt}"));
                    }
                }
            }
            LogEvent::Lifecycle(l) => match &l.message {
                LifecycleMessage::Script { .. } => {
                    SCRIPTS.fetch_add(1, Ordering::Relaxed);
                }
                LifecycleMessage::Exit {
                    dep_path,
                    exit_code,
                    stage,
                    optional,
                    ..
                } if *exit_code != 0 => {
                    log(&format!(
                        "pnpm: {dep_path} {stage} script exited {exit_code}{}",
                        if *optional { " (optional)" } else { "" }
                    ));
                }
                _ => {}
            },
            LogEvent::BrokenModules(b) => {
                log(&format!("pnpm: node_modules is missing {}", b.missing))
            }
            LogEvent::Pnpm(p) if matches!(p.level, LogLevel::Warn | LogLevel::Error) => {
                log(&format!("pnpm: {}", p.message))
            }
            LogEvent::Global(g) if matches!(g.level, LogLevel::Warn | LogLevel::Error) => {
                log(&format!("pnpm: {}", g.message))
            }
            _ => {}
        }
    }
}

/// An install starts: the counters from zero.
pub(crate) fn begin() {
    FETCHED.store(0, Ordering::Relaxed);
    SCRIPTS.store(0, Ordering::Relaxed);
    RETRIES.store(0, Ordering::Relaxed);
}

/// An install ended: its summary line.
pub(crate) fn end(took: std::time::Duration, ok: bool) {
    log(&format!(
        "pnpm: install {} in {:.1}s: {} packages fetched, {} lifecycle scripts, {} retries",
        if ok { "done" } else { "failed" },
        took.as_secs_f64(),
        FETCHED.load(Ordering::Relaxed),
        SCRIPTS.load(Ordering::Relaxed),
        RETRIES.load(Ordering::Relaxed)
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_queries_and_credentials() {
        assert_eq!(
            short_url("https://u:p@registry.example/a/-/a-1.tgz?token=x"),
            "https://registry.example/a/-/a-1.tgz"
        );
    }
}
