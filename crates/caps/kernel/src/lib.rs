//! What every capability crate (`crates/caps/*`) shares, below them all: the host capability (`cocycles.scope/host`)
//! and how bit-core's errors become the exposed API's codes. `bitx-capabilities` re-exports these, so its modules
//! and the CLI name them as before (`bitx_capabilities::scope::Host`).

use harmony::{Capability, Result};
use std::path::PathBuf;

/// What only the host knows. Always provided by the host ([`harmony::AppBuilder::provide`]), never built.
pub struct Host {
    /// the directory the command runs in (the workspace is found from here)
    pub cwd: PathBuf,
}

impl Capability for Host {
    const ID: &'static str = "cocycles.scope/host";
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Err(harmony::Error::internal("the host provides cocycles.scope/host"))
    }
}

/// bit-core's coded errors ([`bit_core::error::Coded`]: not found, conflict...) as the exposed API's codes. bit-core
/// knows nothing of Harmony; its messages stay exactly what the CLI prints.
pub fn code_of(e: &(dyn std::error::Error + 'static)) -> Option<harmony::Code> {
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

/// A bit-core coded error's reason and details ([`bit_core::error::Coded::reason`]: `local-changes-conflict`...), as
/// the exposed API's `reason` and `details`.
pub fn reason_of(e: &(dyn std::error::Error + 'static)) -> Option<(String, Option<serde_json::Value>)> {
    let c = e.downcast_ref::<bit_core::error::Coded>()?;
    Some((c.reason?.to_string(), c.details.clone()))
}

/// An error from bit-core as the exposed API reports it: a [`harmony::Error`] in the chain keeps its code, a bit-core
/// coded error gets its code ([`code_of`]); else not logged in or refused by bit.cloud is `permission_denied`;
/// no answer from the network or bit.cloud turned off is `unavailable`; anything else `internal`. The message is
/// always the original text. (Exposed methods only: a CLI command calling the typed method gets bit-core's error
/// itself.)
pub fn classify(e: anyhow::Error) -> harmony::Error {
    if e.chain().any(|c| c.is::<harmony::Error>() || code_of(c).is_some()) {
        return harmony::Error::from_anyhow_with(e, Some(code_of), Some(reason_of));
    }
    let msg = format!("{e:#}");
    let lower = msg.to_ascii_lowercase();
    let unreachable = e.chain().any(|c| c.is::<bit_core::remote::Unreachable>() || c.is::<bit_core::remote::HostUnreachable>());
    let code = if lower.contains("not logged in") || lower.contains("returned http 401") || lower.contains("returned http 403") {
        harmony::Code::PermissionDenied
    } else if unreachable || lower.contains("api request failed") || lower.contains("bit.cloud is off") || lower.contains("connecting to") {
        harmony::Code::Unavailable
    } else {
        harmony::Code::Internal
    };
    harmony::Error::new(code, msg)
}
