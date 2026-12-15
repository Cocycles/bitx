//! pnpm 12's engine for `bitx install` (workspace.jsonc `"installer": "pnpm"`): pnpm's Rust crates, called in
//! process (no Node), with the workspace's projects in memory - the same input Bit gives pnpm 12's engine.

mod config;
mod error;
mod frozen;
mod install;
mod log;

pub use frozen::{install_frozen, lockfile_yaml, virtual_store_name, write_lockfile};
pub use install::{install, InstallOptions, NodeApiProject};
pub use log::set_log_sink;

/// The engine's errors, as a message (pnpm's diagnostic: code, message, hint).
pub(crate) mod engine_error {
    #[derive(Debug)]
    pub struct Error(pub String);
    impl Error {
        pub fn from_reason(reason: impl Into<String>) -> Self {
            Error(reason.into())
        }
    }
    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl std::error::Error for Error {}
    pub type Result<T> = std::result::Result<T, Error>;
}
