//! `bitx cap [method] [json]` (preview, hidden): the Harmony 2 capabilities through `App::call`, the same entry
//! point HTTP and MCP will use. Prints JSON; on failure prints `{"error": …}` and exits with the error code's exit
//! code (docs/harmony-2.md, D3).

use anyhow::Result;
use serde_json::{json, Value};

/// The capabilities app for this command's directory. Commands take what they need from it
/// (`app.get::<Lanes>()?`) and call its typed methods; a writing command first takes `app.lock_writes(..)`.
pub fn app() -> Result<harmony::App> {
    Ok(bitx_capabilities::app(std::env::current_dir()?)?)
}

/// The workspace's write lock (docs/harmony-2.md, D1) for a writing command, held until the value drops. Outside a
/// workspace there's nothing to lock and nothing fails. Take it once, where the command is dispatched (or in a
/// function only the dispatch calls): never in a function another command also calls in-process - the lock isn't
/// reentrant, so a nested take would wait for itself.
pub fn lock_writes(method: &str) -> Result<harmony::WriteLock> {
    Ok(app()?.lock_writes(method, &harmony::Progress::silent())?)
}

/// A capability call's progress drawn as `command`'s progress line ([`crate::progress_view::Progress`]): the line
/// starts at the call's first step, so what the call does before it (selecting, returning early with nothing to do)
/// draws nothing, as when the command drew the line itself. The step names are the API's; the line keeps the
/// command's own label.
pub struct Line {
    pub progress: harmony::Progress,
    view: std::sync::Arc<std::sync::Mutex<Option<crate::progress_view::Progress>>>,
}

pub fn line(command: &str) -> Line {
    let view: std::sync::Arc<std::sync::Mutex<Option<crate::progress_view::Progress>>> = Default::default();
    let (slot, command) = (view.clone(), command.to_string());
    let progress = harmony::Progress::with_sink(move |_, counts| {
        if counts.is_none() {
            let mut v = slot.lock().unwrap_or_else(|e| e.into_inner());
            if v.is_none() {
                *v = Some(crate::progress_view::Progress::start(&command));
            }
        }
    });
    Line { progress, view }
}

impl Line {
    /// End the line, when it started.
    pub fn finish(self) {
        let view = self.view.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(v) = view {
            v.finish();
        }
    }
}

pub fn run(method: Option<&str>, input: Option<&str>) -> Result<()> {
    let app = app()?;
    let result = match method {
        None => Ok(serde_json::to_value(app.methods())?),
        Some(m) => match input.map(serde_json::from_str::<Value>).transpose() {
            Ok(input) => app.call(m, input.unwrap_or_else(|| json!({})), &harmony::Progress::silent()),
            Err(e) => Err(harmony::Error::invalid_input(format!("input isn't JSON: {e}"))),
        },
    };
    match result {
        Ok(out) => {
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Err(e) => {
            println!("{}", serde_json::to_string_pretty(&json!({ "error": e }))?);
            let code = e.code.exit_code();
            bit_core::diag::end(code, Some(&anyhow::anyhow!("{e}")));
            std::process::exit(code);
        }
    }
}
