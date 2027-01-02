//! A workspace running in a Bit Cloud cloud workspace (its pod sets `_WORKSPACE_ID`) tells Bit Cloud when it changed,
//! as legacy Bit did through the `@teambit/workspaces.workspace-events` plugin: `POST <api>/cloud-workspaces/api/on-change`
//! with `{"workspaceId": …}`. Bit Cloud then reads the pod's state again itself (the lane its badge shows, the
//! components, their status) - the request only says "something changed".
//!
//! - A command: the workspace's state files (`.bitmap`, `workspace.jsonc`, `bit.lock`, the scope's last export and a
//!   manifest-mode workspace's lane) are hashed before it runs ([`begin`]) and again at its end ([`finish`], from
//!   [`crate::diag::end`], which every way a command ends goes through); one request when they differ. Never during
//!   the command: Bit Cloud ignores a second request within a few seconds, so an early one could swallow the last.
//! - `bitx watch`, `bitx start`, `bitx run -w`: a component's change sends one request once the changes stop for a few
//!   seconds ([`changed_while_watching`]).
//!
//! The command is never affected: nothing is printed (Bit Cloud parses commands' `--json` output), a failure or a panic
//! goes to bitx's log only, the exit code stays, and the request is waited for at most [`TIMEOUT`]. Without
//! `_WORKSPACE_ID` none of this runs.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::progress;

/// Set by Bit Cloud in a cloud workspace's pod: the workspace's id.
pub const WORKSPACE_ID_ENV: &str = "_WORKSPACE_ID";

/// Bit Cloud's API, as legacy's plugin read it (default: bit.cloud's, `GlobalConfig::symphony_url`).
pub const API_ENV: &str = "BIT_CLOUD_API";

const ON_CHANGE_PATH: &str = "/cloud-workspaces/api/on-change";

/// The longest a command's end waits for the request (connect and response).
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// A watch sends once its changes stop for this long ...
const DEBOUNCE: Duration = Duration::from_secs(5);
/// ... or once they have gone on for this long.
const MAX_DELAY: Duration = Duration::from_secs(30);

/// The cloud workspace's id, when bitx runs in one.
pub fn workspace_id() -> Option<String> {
    std::env::var(WORKSPACE_ID_ENV).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The workspace's state as the command found it: its root and its state files' hashes (None: no such file).
#[derive(PartialEq, Debug)]
struct State {
    root: PathBuf,
    hashes: Vec<Option<u64>>,
}

struct Before {
    cwd: PathBuf,
    state: Option<State>,
}

static BEFORE: Mutex<Option<Before>> = Mutex::new(None);

/// The workspace around `cwd` (the nearest directory up with a workspace.jsonc or .bitmap) and its state files.
fn state_at(cwd: &Path) -> Option<State> {
    use crate::workspace::{BITMAP, WORKSPACE_JSONC};
    let root = cwd.ancestors().find(|d| d.join(WORKSPACE_JSONC).is_file() || d.join(BITMAP).is_file())?;
    let scope = crate::workspace::scope_path_for(root);
    let files = [root.join(BITMAP), root.join(WORKSPACE_JSONC), root.join("bit.lock"), scope.join("last-export.json"), crate::workspace::manifest::state_path(&scope)];
    let hashes = files.iter().map(|f| std::fs::read(f).ok().map(|b| hash(&b))).collect();
    Some(State { root: root.to_path_buf(), hashes })
}

fn hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Before the command runs (the CLI's `main`): the workspace's state, to compare with at its end. Nothing outside a
/// cloud workspace. Registers [`finish`] for the command's end ([`crate::diag::end`]).
pub fn begin() {
    crate::diag::on_end(finish);
    if workspace_id().is_none() {
        return;
    }
    match crate::diag::caught(|| std::env::current_dir().ok().map(|cwd| Before { state: state_at(&cwd), cwd })) {
        Ok(Some(b)) => *BEFORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(b),
        Ok(None) => {}
        Err(p) => progress::log_file(&format!("cloud workspace: reading the workspace's state failed: {}", crate::diag::panic_message(&*p))),
    }
}

/// The command's end: one request when its workspace's state changed since [`begin`], waited for at most [`TIMEOUT`].
pub fn finish() {
    let Some(before) = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let Some(id) = workspace_id() else { return };
    match crate::diag::caught(|| state_at(&before.cwd) != before.state) {
        Ok(true) => send_bounded(id, "the command changed the workspace"),
        Ok(false) => {}
        Err(p) => progress::log_file(&format!("cloud workspace: reading the workspace's state failed: {}", crate::diag::panic_message(&*p))),
    }
}

/// A watch saw a change (a component's file, .bitmap, workspace.jsonc): one request once the changes stop for
/// [`DEBOUNCE`] (or after [`MAX_DELAY`] of them), sent from a thread of its own - the watch never waits for it.
pub fn changed_while_watching() {
    if workspace_id().is_none() {
        return;
    }
    static TX: OnceLock<Option<Mutex<mpsc::Sender<()>>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<()>();
        std::thread::Builder::new().name("cloud-workspace-watch".into()).spawn(move || debounce(rx)).ok().map(|_| Mutex::new(tx))
    });
    if let Some(tx) = tx {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(());
    }
}

fn debounce(rx: mpsc::Receiver<()>) {
    while rx.recv().is_ok() {
        let first = Instant::now();
        loop {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(()) if first.elapsed() < MAX_DELAY => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                _ => break,
            }
        }
        // (changes during the request come as the next round)
        if let Some(id) = workspace_id() {
            send_bounded(id, "the watch saw a change");
        }
    }
}

/// [`send`] on a thread of its own, waited for at most [`TIMEOUT`]: a hung server or DNS lookup doesn't hold the
/// command's end longer (the thread goes with the process). A panic in it is logged, never a crash.
fn send_bounded(id: String, why: &'static str) {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("cloud-workspace".into()).spawn(move || {
        if let Err(p) = crate::diag::caught(|| send(&id, why)) {
            progress::log_file(&format!("cloud workspace: telling Bit Cloud of the change failed: {}", crate::diag::panic_message(&*p)));
        }
        let _ = tx.send(());
    });
    match spawned {
        Ok(_) => {
            if rx.recv_timeout(TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
                progress::log_file(&format!("cloud workspace: Bit Cloud didn't answer the change notice within {} s: left behind", TIMEOUT.as_secs()));
            }
        }
        Err(e) => progress::log_file(&format!("cloud workspace: couldn't start the change notice: {e}")),
    }
}

/// Where the request goes, and whether the bit.cloud token may go with it: `BIT_CLOUD_API` when set (the token only to
/// a trusted one, [`trusted_api`]), else the API bitx's config names (bit.cloud's by default, as every bit.cloud request
/// of bitx).
fn target() -> (String, bool) {
    match std::env::var(API_ENV).ok().map(|v| v.trim().trim_end_matches('/').to_string()).filter(|v| !v.is_empty()) {
        Some(api) => {
            let trusted = trusted_api(&api);
            (api, trusted)
        }
        None => (crate::global_config::GlobalConfig::load().symphony_url().trim_end_matches('/').to_string(), true),
    }
}

/// A `BIT_CLOUD_API` the token may be sent to: bit.cloud's over https (`bit.cloud`, `*.bit.cloud`), or this machine
/// (`http://localhost`, `http://127.0.0.1`: a test's stand-in).
fn trusted_api(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else { return false };
    let host = uri.host().unwrap_or_default().to_ascii_lowercase();
    match uri.scheme_str().map(str::to_ascii_lowercase).as_deref() {
        Some("https") => host == "bit.cloud" || host.ends_with(".bit.cloud"),
        Some("http") => host == "localhost" || host == "127.0.0.1",
        _ => false,
    }
}

/// `POST <api>/cloud-workspaces/api/on-change`: its outcome in the log only.
fn send(id: &str, why: &str) {
    // (a network setting that can't be used is logged, not printed: the command's output stays as it was)
    let _quiet = crate::net::QuietWarnings::enter();
    let (api, trusted) = target();
    let url = format!("{api}{ON_CHANGE_PATH}");
    let shown = crate::diag::redact::url(&url);
    if !crate::cloud_gate::cloud_url_allowed(&url) {
        progress::log_file(&format!("cloud workspace: bit.cloud is off (BITX_BIT_CLOUD=off): {shown} isn't told of the change"));
        return;
    }
    // (no redirects: the token never follows one to another host)
    let agent = crate::platform::http_agent("cloud-workspace", |c| c.timeout_global(Some(TIMEOUT)).http_status_as_error(false).max_redirects(0));
    // a loopback target goes direct, never through a proxy (the proxy would see the token over plain http)
    let loopback = crate::cloud_gate::is_loopback(&url);
    let plain_http = url.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("http:"));
    let token = if !trusted {
        progress::log_file(&format!("cloud workspace: {API_ENV} {shown} isn't bit.cloud's: the change notice goes without the token"));
        None
    } else if plain_http && !loopback && agent.proxied(&url) {
        progress::log_file(&format!("cloud workspace: {shown} is plain http through a proxy: the change notice goes without the token"));
        None
    } else {
        crate::global_config::GlobalConfig::load().token()
    };
    let mut req = if loopback { agent.direct().post(&url) } else { agent.post(&url) }.header("content-type", "application/json");
    if let Some(t) = token.filter(|t| !t.is_empty()) {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let body = serde_json::json!({ "workspaceId": id }).to_string();
    match req.send(body.as_bytes()) {
        Ok(r) if r.status().is_success() => progress::debug(&format!("cloud workspace: told Bit Cloud ({why}): {shown} {}", r.status().as_u16())),
        Ok(r) => progress::log_file(&format!("cloud workspace: Bit Cloud answered the change notice ({why}) with HTTP {}: {shown}", r.status().as_u16())),
        Err(e) => progress::log_file(&format!("cloud workspace: telling Bit Cloud of the change ({why}) failed: {shown}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_goes_to_bit_cloud_and_loopback_only() {
        for url in ["https://api.v2.bit.cloud", "https://bit.cloud", "https://api.staging.bit.cloud/", "HTTPS://API.V2.BIT.CLOUD", "http://127.0.0.1:4000", "http://localhost:80"] {
            assert!(trusted_api(url), "{url}");
        }
        for url in [
            "http://api.v2.bit.cloud",
            "https://api.v2.bit.cloud.example.com",
            "https://evilbit.cloud",
            "https://bit.cloud@example.com",
            "https://example.com/?x=.bit.cloud",
            "https://127.0.0.1",
            "http://127.0.0.2",
            "ftp://bit.cloud",
            "not a url",
        ] {
            assert!(!trusted_api(url), "{url}");
        }
    }

    #[test]
    fn the_state_changes_with_the_files_contents_only() {
        let dir = std::env::temp_dir().join(format!("bitx-cloud-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(state_at(&dir.join("sub")), None);
        std::fs::write(dir.join(".bitmap"), "{}").unwrap();
        let a = state_at(&dir.join("sub")).unwrap();
        assert_eq!(a.root, dir);
        std::fs::write(dir.join(".bitmap"), "{}").unwrap();
        assert_eq!(state_at(&dir.join("sub")).as_ref(), Some(&a));
        std::fs::write(dir.join(".bitmap"), "{\"_bit_lane\": {}}").unwrap();
        assert_ne!(state_at(&dir.join("sub")).as_ref(), Some(&a));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
