//! The error model at the exposed API boundary (design decision D3): a small fixed set of codes, each with a
//! hint telling the caller what to do next. Internally, capabilities keep using whatever error type they like;
//! anything that isn't already a [`Error`] becomes `internal`.

use serde::Serialize;
use std::fmt;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What kind of failure this is. Every surface maps it once: CLI exit code, HTTP status, MCP tool error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// Bad or missing input.
    InvalidInput,
    /// A unit, lane, scope or version doesn't exist.
    NotFound,
    /// Merge conflicts, a name already taken, diverged history, or another write in progress.
    Conflict,
    /// A requirement isn't met (checks failing, nothing to snap).
    PreconditionFailed,
    /// Not logged in, or no access.
    PermissionDenied,
    /// Network, remote or registry unreachable.
    Unavailable,
    /// The caller cancelled.
    Cancelled,
    /// Anything else: a bug.
    Internal,
}

impl Code {
    pub fn exit_code(self) -> i32 {
        match self {
            Code::InvalidInput => 2,
            Code::Cancelled => 130,
            _ => 1,
        }
    }

    pub fn http_status(self) -> u16 {
        match self {
            Code::InvalidInput => 400,
            Code::PermissionDenied => 403,
            Code::NotFound => 404,
            Code::Conflict => 409,
            Code::PreconditionFailed => 412,
            Code::Cancelled => 499,
            Code::Unavailable => 503,
            Code::Internal => 500,
        }
    }
}

/// An error as callers see it.
#[derive(Debug, Clone, Serialize)]
pub struct Error {
    pub code: Code,
    pub message: String,
    /// What to do next, e.g. "run lanes.merge-status to see the conflicts".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<serde_json::Value>>,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), hint: None, details: None }
    }
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidInput, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Code::NotFound, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(Code::Conflict, message)
    }
    pub fn precondition_failed(message: impl Into<String>) -> Self {
        Self::new(Code::PreconditionFailed, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Code::Internal, message)
    }
    pub fn cancelled() -> Self {
        Self::new(Code::Cancelled, "cancelled")
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub fn details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(Box::new(details));
        self
    }
}

/// The message alone: a CLI printing an error it got from a capability prints what it always did. Surfaces that
/// can show more (JSON, HTTP, MCP) carry the hint and details separately.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for Error {}

/// Capability methods return `anyhow::Result`, so the CLI keeps getting bit-core's errors untouched (their chains
/// and downcasts). At the exposed API, a [`Error`] anywhere in the chain keeps its code; anything else is
/// `internal`, with the whole chain as its message.
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        if let Some(typed) = e.chain().find_map(|c| c.downcast_ref::<Error>()) {
            return typed.clone();
        }
        Error::internal(format!("{e:#}"))
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::invalid_input(e.to_string())
    }
}
