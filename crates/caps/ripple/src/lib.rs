//! `cocycles.cloud/ripple` and `cocycles.cloud/change-requests`: Ripple CI jobs and change requests on bit.cloud.
//! The first capability crate split out of bit-core and `bitx-capabilities` (docs/harmony-2.md): it owns its logic
//! ([`ripple`], [`change_request`], moved from bit-core) and its capabilities ([`Ripple`], [`ChangeRequestsCap`]), and
//! its tests run in-process against them (`tests/`). bit-core doesn't depend on it; `bitx-capabilities` registers it
//! in its app.

pub mod change_request;
pub mod ripple;

mod cap;
pub use cap::*;
