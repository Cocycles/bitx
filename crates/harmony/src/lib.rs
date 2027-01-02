//! Harmony 2: compose an app from capabilities.
//!
//! - A [`Capability`] is the composable unit: a domain with its own state, dependencies, config and API.
//! - Its [`Api`] lists the methods exposed to people (CLI), apps (HTTP) and agents (MCP), each read or write.
//! - An [`App`] is an array of capabilities. It validates the graph when built and constructs each capability
//!   lazily, once, the first time something needs it.
//! - An [`ExtPoint`] is a typed hook other capabilities contribute to (replaces Harmony's slots); a [`HookPoint`]
//!   is an ordered extension point whose handlers can stop an action.
//!
//! See `docs/harmony-2.md` for the design. This crate has no dependency on bitx, so it can be extracted.

mod api;
mod app;
mod capability;
mod error;
mod ext;
mod progress;

pub use api::{Api, Kind, MethodInfo};
pub use app::{App, AppBuilder, ConfigSource, WriteLock};
pub use capability::{Capability, Dep, Deps, Optional};
pub use error::{Code, CodeOf, Error, ReasonOf, Result};
pub use ext::{Contributed, Contributions, ExtPoint, HookHandler, HookPoint, WriteGuard, WriteGuards};
pub use progress::Progress;
