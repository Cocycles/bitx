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
    /// A stable, finer reason within the code that callers (agents) can branch on, e.g. `local-changes-conflict`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<serde_json::Value>>,
}

impl Error {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), hint: None, reason: None, details: None }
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
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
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

/// Finds the code of an error the app's capabilities raise with their own types (e.g. a library's "not found"),
/// given one error of a chain. Set with [`crate::AppBuilder::error_codes`]: this crate knows none of those types.
pub type CodeOf = fn(&(dyn std::error::Error + 'static)) -> Option<Code>;

/// Finds the reason (and its details) of an error the app's capabilities raise with their own types, given one error
/// of a chain. Set with [`crate::AppBuilder::error_reasons`].
pub type ReasonOf = fn(&(dyn std::error::Error + 'static)) -> Option<(String, Option<serde_json::Value>)>;

impl Error {
    /// `e` as the exposed API reports it: a [`Error`] anywhere in the chain keeps its code (and hint, details);
    /// else the first code `code_of` finds in the chain; else `internal`. The message is the whole chain (`{e:#}`),
    /// what the CLI prints.
    pub fn from_anyhow(e: anyhow::Error, code_of: Option<CodeOf>) -> Self {
        Self::from_anyhow_with(e, code_of, None)
    }

    /// [`Error::from_anyhow`], with the reason and details `reason_of` finds in the chain.
    pub fn from_anyhow_with(e: anyhow::Error, code_of: Option<CodeOf>, reason_of: Option<ReasonOf>) -> Self {
        if let Some(typed) = e.chain().find_map(|c| c.downcast_ref::<Error>()) {
            return typed.clone();
        }
        let code = code_of.and_then(|f| e.chain().find_map(f)).unwrap_or(Code::Internal);
        let mut out = Error::new(code, format!("{e:#}"));
        if let Some((reason, details)) = reason_of.and_then(|f| e.chain().find_map(f)) {
            out.reason = Some(reason);
            out.details = details.map(Box::new);
        }
        out
    }
}

/// Capability methods return `anyhow::Result`, so the CLI keeps getting bit-core's errors untouched (their chains
/// and downcasts). At the exposed API, a [`Error`] anywhere in the chain keeps its code; anything else is
/// `internal`, with the whole chain as its message. ([`crate::App::call`] also recognizes the app's own coded
/// errors: [`crate::AppBuilder::error_codes`].)
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::from_anyhow(e, None)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::invalid_input(e.to_string())
    }
}
