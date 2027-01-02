//! bitx's Harmony 2 capabilities. They wrap bit-core as it is (its code moves into them when touched), and the
//! CLI's commands call them. See `docs/harmony-2.md`.
//!
//! The pattern every capability follows:
//! - **Typed public methods** `fn(&self, Input, &Progress) -> anyhow::Result<Output>`. The CLI calls these
//!   directly, so it gets bit-core's errors exactly as before (same text, chain and downcasts) and prints what it
//!   always printed. Input and Output are serde + JsonSchema structs.
//! - **The same methods, exposed** in `api()` (read / write / sensitive_write). There, errors become typed
//!   [`harmony::Error`]s: one raised anywhere in the chain keeps its code, anything else is `internal`.
//! - **Typed errors** where a caller should react differently (not found, conflict): wrap the original message,
//!   never rewrite it: `Error::not_found(format!("{e:#}")).hint(..).into()`. bit-core's own coded errors
//!   (`bit_core::error::not_found(..)` etc., same text as the `bail!` they replace) get their code at the exposed
//!   API by themselves ([`code_of`]).
//! - **bit-core's report for hand-written views**: where the CLI prints more than the serializable output has, the
//!   output also carries bit-core's own report in a `#[serde(skip)] core` field (see `build.rs`).
//! - **Progress**: a method reports its first step only once it has work to do (nothing selected: no step), so the
//!   CLI can start its progress line at that step and draw nothing for an early return, as before.

pub mod apps;
pub mod build;
pub mod cloud;
pub mod deps;
pub mod envs;
pub mod http;
pub mod impact;
pub mod scope;
pub mod units;

use harmony::App;
use std::path::PathBuf;

/// The app these capabilities make, for a host running in `cwd`.
pub fn app(cwd: PathBuf) -> harmony::Result<App> {
    App::builder()
        .provide(scope::Host { cwd })
        .with::<scope::Store>()
        .with::<units::Workspace>()
        .with::<units::Units>()
        .with::<units::Lanes>()
        .with::<envs::Env>()
        .with::<deps::Deps>()
        .with::<deps::Install>()
        .with::<impact::Graph>()
        .with::<impact::PublicApi>()
        .with::<impact::Impact>()
        .with::<build::Compile>()
        .with::<build::Quality>()
        .with::<build::Test>()
        .with::<build::Pipeline>()
        .with::<build::Sign>()
        .with::<scope::Remote>()
        .with::<apps::Apps>()
        .with::<cloud::Account>()
        .with::<cloud::RemoteScopes>()
        .with::<cloud::Ripple>()
        .with::<cloud::ChangeRequestsCap>()
        .error_codes(code_of)
        .build()
}

/// bit-core's coded errors ([`bit_core::error::Coded`]: not found, conflict...) as the exposed API's codes. bit-core
/// knows nothing of Harmony; its messages stay exactly what the CLI prints.
pub(crate) fn code_of(e: &(dyn std::error::Error + 'static)) -> Option<harmony::Code> {
    use bit_core::error::Code as C;
    use harmony::Code;
    Some(match e.downcast_ref::<bit_core::error::Coded>()?.code {
        C::InvalidInput => Code::InvalidInput,
        C::NotFound => Code::NotFound,
        C::Conflict => Code::Conflict,
        C::PreconditionFailed => Code::PreconditionFailed,
        C::PermissionDenied => Code::PermissionDenied,
    })
}
