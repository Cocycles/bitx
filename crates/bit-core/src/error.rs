//! Errors that say what kind of failure they are, for callers that react to the kind rather than the text (the
//! Harmony 2 API maps [`Code`] to its own codes: HTTP status, `bitx cap` exit code). The text is the whole point for
//! everyone else: a [`Coded`] error displays exactly its message, so a site that used `bail!("...")` and now returns
//! `Err(not_found(format!("...")))` prints, chains (`{:#}`) and debug-prints (`{:?}`) byte for byte as before.
//!
//! bit-core knows nothing of Harmony: the mapping lives with the capabilities, which find a [`Coded`] in an error's
//! chain by downcasting.

use std::fmt;

/// What kind of failure this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Bad input: a malformed id, name, pattern or option value.
    InvalidInput,
    /// A component, version, lane, scope or remote that doesn't exist (here, or on the remote).
    NotFound,
    /// Merge conflicts, or a name already taken.
    Conflict,
    /// The workspace's state doesn't allow it yet (local changes to export or reset first, a lane checked out).
    PreconditionFailed,
    /// Not logged in, or no access.
    PermissionDenied,
}

/// An error with a [`Code`]; displays its message, nothing more.
#[derive(Debug, Clone)]
pub struct Coded {
    pub code: Code,
    pub message: String,
    /// a finer, stable reason within the code, for callers that react to it (agents, `--json`):
    /// `local-changes-conflict`, `local-changes-removed`
    pub reason: Option<&'static str>,
    /// what the reason is about (the components and files), as the JSON surfaces show it
    pub details: Option<serde_json::Value>,
}

impl fmt::Display for Coded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

/// The [`Code`] of the first [`Coded`] error in `e`'s chain, if any.
pub fn code_of(e: &anyhow::Error) -> Option<Code> {
    e.chain().find_map(|c| c.downcast_ref::<Coded>()).map(|c| c.code)
}

pub fn coded(code: Code, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Coded { code, message: message.into(), reason: None, details: None })
}

/// A coded error with a stable `reason` and its `details` ([`Coded::reason`]).
pub fn coded_with_reason(code: Code, reason: &'static str, message: impl Into<String>, details: serde_json::Value) -> anyhow::Error {
    anyhow::Error::new(Coded { code, message: message.into(), reason: Some(reason), details: Some(details) })
}

/// The first [`Coded`] error in `e`'s chain that has a reason.
pub fn reasoned(e: &anyhow::Error) -> Option<&Coded> {
    e.chain().filter_map(|c| c.downcast_ref::<Coded>()).find(|c| c.reason.is_some())
}

pub fn invalid_input(message: impl Into<String>) -> anyhow::Error {
    coded(Code::InvalidInput, message)
}

pub fn not_found(message: impl Into<String>) -> anyhow::Error {
    coded(Code::NotFound, message)
}

pub fn conflict(message: impl Into<String>) -> anyhow::Error {
    coded(Code::Conflict, message)
}

pub fn precondition_failed(message: impl Into<String>) -> anyhow::Error {
    coded(Code::PreconditionFailed, message)
}

pub fn permission_denied(message: impl Into<String>) -> anyhow::Error {
    coded(Code::PermissionDenied, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A coded error prints exactly what `anyhow!` printed, alone or under context.
    #[test]
    fn prints_like_anyhow() {
        // (`{:?}` ends with the backtrace when one is captured: its frames differ between the two)
        let no_backtrace = std::env::var_os("RUST_BACKTRACE").is_none() && std::env::var_os("RUST_LIB_BACKTRACE").is_none();
        let plain = anyhow::anyhow!("lane {} already exists", "s/x");
        let typed = conflict(format!("lane {} already exists", "s/x"));
        assert_eq!(format!("{typed}"), format!("{plain}"));
        assert_eq!(format!("{typed:#}"), format!("{plain:#}"));
        if no_backtrace {
            assert_eq!(format!("{typed:?}"), format!("{plain:?}"));
        }
        let (plain, typed) = (plain.context("creating"), typed.context("creating"));
        assert_eq!(format!("{typed:#}"), format!("{plain:#}"));
        if no_backtrace {
            assert_eq!(format!("{typed:?}"), format!("{plain:?}"));
        }
        assert_eq!(code_of(&typed), Some(Code::Conflict));
        assert_eq!(code_of(&plain), None);
    }
}
