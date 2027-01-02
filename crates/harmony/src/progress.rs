//! Progress and cooperative cancellation for one call (design decision D2). Each surface decides where reports
//! go (terminal line, WebSocket events, MCP progress notifications, a job's status); capability code only
//! reports steps and checks for cancellation at safe points.

use crate::error::{Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

type Sink = dyn Fn(&str, Option<(usize, usize)>) + Send + Sync;

#[derive(Clone)]
pub struct Progress {
    cancel: Arc<AtomicBool>,
    sink: Option<Arc<Sink>>,
}

impl Progress {
    /// Reports go nowhere; never cancelled unless [`Progress::cancel`] is called. For tests and internal calls.
    pub fn silent() -> Self {
        Progress { cancel: Arc::new(AtomicBool::new(false)), sink: None }
    }

    /// Reports go to `sink` as (step, optional done/total).
    pub fn with_sink(sink: impl Fn(&str, Option<(usize, usize)>) + Send + Sync + 'static) -> Self {
        Progress { cancel: Arc::new(AtomicBool::new(false)), sink: Some(Arc::new(sink)) }
    }

    /// Start a step. Returns `Cancelled` if the caller cancelled, so `p.step("…")?` is also a safe point.
    pub fn step(&self, name: &str) -> Result<()> {
        self.check()?;
        if let Some(sink) = &self.sink {
            sink(name, None);
        }
        Ok(())
    }

    /// Report counts within the current step.
    pub fn count(&self, name: &str, done: usize, total: usize) {
        if let Some(sink) = &self.sink {
            sink(name, Some((done, total)));
        }
    }

    /// Ask the call to stop at its next safe point.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// A safe point: `Err(Cancelled)` if the caller cancelled.
    pub fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err(Error::cancelled())
        } else {
            Ok(())
        }
    }
}
