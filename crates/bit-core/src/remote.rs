//! Talking to bit.cloud (and any HTTP scope). See docs/research/protocol.md.

use crate::program::BIT;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::object::RawObject;

/// The Bit release whose protocol we speak; the server only requires a valid semver > 0.0.782.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const FETCH_SCHEMA: &str = "0.0.3";

/// bitx's global config (`<globals dir>/config/config.json`): its own, no longer the legacy CLI's - the legacy one is
/// imported once (`config_dir`).
pub struct GlobalConfig {
    values: Value,
}

impl GlobalConfig {
    /// bitx's global directory: `BIT_GLOBALS_DIR`, else ~/Library/Caches/Bitx on macOS and Linux alike; on Windows
    /// %LOCALAPPDATA%\Bitx, else ~/.bitx.
    pub fn dir() -> PathBuf {
        globals_dir("Bitx", ".bitx")
    }

    /// The legacy CLI's global directory (its CACHE_ROOT: ~/Library/Caches/Bit, %LOCALAPPDATA%\Bit, else ~/.bit):
    /// imported from once, and where its own files (debug.log, global scope, capsules) are.
    pub fn legacy_dir() -> PathBuf {
        globals_dir("Bit", ".bit")
    }

    /// `<globals dir>/config`. Its first use in a process imports the legacy CLI's config when bitx has none yet.
    pub fn config_dir() -> PathBuf {
        static IMPORTED: std::sync::Once = std::sync::Once::new();
        let dir = Self::dir().join("config");
        IMPORTED.call_once(|| {
            if let Err(e) = import_legacy_config(&dir) {
                crate::progress::log(&format!(
                    "config: importing the legacy CLI's config failed: {e:#}"
                ));
            }
        });
        dir
    }

    pub fn load() -> Self {
        let path = Self::config_dir().join("config.json");
        let values = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        Self { values }
    }

    /// `BIT_CONFIG_<KEY>` (dots → underscores, upper-cased) overrides the file, like the legacy CLI. `user.token`
    /// is the token from the environment first (`env_token`: BIT_CLOUD_TOKEN, then BIT_CONFIG_USER_TOKEN).
    pub fn get(&self, key: &str) -> Option<String> {
        if key == TOKEN_KEY {
            if let Some((t, _)) = env_token() {
                return Some(t);
            }
        }
        let env_key = format!("BIT_CONFIG_{}", key.replace('.', "_").to_uppercase());
        if let Ok(v) = std::env::var(env_key) {
            return Some(v);
        }
        self.values[key].as_str().map(String::from)
    }

    /// The bit.cloud token: the environment's (`env_token`: `--token`, BIT_CLOUD_TOKEN, BIT_CONFIG_USER_TOKEN), else
    /// the config file's `user.token` (set explicitly with `bitx config set`, or where there's no OS credential
    /// store), else the store `bitx login` saves it in.
    pub fn token(&self) -> Option<String> {
        self.token_with_source().map(|(t, _)| t)
    }

    /// `token`, with where it came from (for messages: never the token itself).
    pub fn token_with_source(&self) -> Option<(String, TokenSource)> {
        let t = env_token().or_else(|| self.login_token().map(|t| (t, TokenSource::Login)));
        // (never in the log, wherever it came from)
        if let Some((t, _)) = &t {
            crate::diag::redact::register(t);
        }
        t
    }

    /// The token in the config file itself (`user.token`), not the environment's or the OS store's: for masking it.
    pub fn file_token(&self) -> Option<String> {
        self.values[TOKEN_KEY]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(String::from)
    }

    /// The token `bitx login` saved (the config file's `user.token`, the OS store), else the legacy CLI's login -
    /// never the environment's.
    pub fn login_token(&self) -> Option<String> {
        self.values[TOKEN_KEY]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(String::from)
            .or_else(crate::keychain::token)
            .or_else(|| {
                // (`bitx logout` ignores the legacy login it logged out of: that token, until a new login replaces it)
                Self::legacy_token().filter(|t| {
                    self.values[LEGACY_LOGGED_OUT_KEY].as_str()
                        != Some(token_fingerprint(t).as_str())
                })
            })
    }

    /// The legacy CLI's login token, if any (see [`Self::login_token`]).
    pub fn legacy_login_token() -> Option<String> {
        Self::legacy_token()
    }

    /// The legacy CLI's login: `user.token` in its config file, read on every use while bitx has no token of its own
    /// (the config was imported once, before that login perhaps; or the store is off after the import moved the
    /// token into it). Read only: the legacy CLI's files are never written. (`BIT_GLOBALS_DIR`: one directory for
    /// both, the file bitx's own config already read.)
    fn legacy_token() -> Option<String> {
        let legacy = Self::legacy_dir().join("config").join("config.json");
        std::fs::read(legacy)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v[TOKEN_KEY].as_str().map(String::from))
            .filter(|t| !t.is_empty())
    }

    /// Every key and value in the file (as the legacy CLI stores them, all strings).
    pub fn all(&self) -> Vec<(String, String)> {
        self.values
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect()
    }

    /// Sets (`Some`) or deletes (`None`) a key in the file, read fresh so concurrent writers' other keys stay.
    pub fn write(key: &str, value: Option<&str>) -> anyhow::Result<()> {
        let path = Self::config_dir().join("config.json");
        let mut values: serde_json::Map<String, Value> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        match value {
            Some(v) => {
                values.insert(key.to_string(), Value::String(v.to_string()));
            }
            None => {
                values.shift_remove(key);
            }
        }
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_vec_pretty(&Value::Object(values))?)?;
        Ok(())
    }

    /// bit.cloud's domain (`cloud_domain`, default bit.cloud).
    pub fn cloud_domain(&self) -> String {
        self.get("cloud_domain")
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "bit.cloud".into())
    }

    pub fn symphony_url(&self) -> String {
        if let Some(u) = self.get("symphony_url") {
            return if u.starts_with("http") {
                u
            } else {
                format!("https://{u}")
            };
        }
        match self.get("cloud_domain").as_deref() {
            None | Some("bit.cloud") => "https://api.v2.bit.cloud".into(),
            Some(d) => format!("https://api.{d}"),
        }
    }
}

/// `BITX_BIT_CLOUD=off` (sandboxed runs, the test suite): bit.cloud's registry is never asked, nor its API for
/// anything a command can do without (account and search queries, impact, Ripple, scope settings, add's collision
/// check) - only a loopback stand-in. Components a command needs from a scope (an env to import, a remote to export
/// to) are still fetched from it.
pub fn bit_cloud_off() -> bool {
    std::env::var("BITX_BIT_CLOUD").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// Whether a request to bit.cloud's `url` (its API, its registry) may be sent: always, but with `BITX_BIT_CLOUD=off`
/// only to a loopback stand-in.
pub fn cloud_url_allowed(url: &str) -> bool {
    !bit_cloud_off() || crate::ripple::is_loopback(url)
}

/// bit.cloud's own registry hosts: `node-registry.bit.cloud` and `node-registry.<cloud_domain>` - read once. Never
/// what Bit's `registry` setting points at (a company's Artifactory, often the npmrc's registry too), nor npm's.
fn cloud_registry_hosts() -> &'static [String] {
    static HOSTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    HOSTS.get_or_init(|| {
        let cfg = GlobalConfig::load();
        let mut hosts = vec![
            bare_host(crate::install::registry::BIT_REGISTRY),
            format!("node-registry.{}", cfg.cloud_domain().to_ascii_lowercase()),
        ];
        hosts.retain(|h| !h.is_empty() && h != "registry.npmjs.org");
        hosts.sort();
        hosts.dedup();
        hosts
    })
}

/// A URL's host name alone (no credentials or port), lower-cased.
fn bare_host(url: &str) -> String {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?'])
        .next()
        .unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    host.split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Whether `url` is bit.cloud's registry.
pub fn is_cloud_registry_url(url: &str) -> bool {
    cloud_registry_hosts().contains(&bare_host(url))
}

/// Every ureq agent's last guard for `BITX_BIT_CLOUD=off` ([`crate::platform::http_config`], the registry's agents):
/// a request to bit.cloud's registry - an npmrc route to it, any path that builds one - is refused before it's sent,
/// and logged.
pub struct CloudGate;

impl ureq::middleware::Middleware for CloudGate {
    fn handle(
        &self,
        request: ureq::http::Request<ureq::SendBody>,
        next: ureq::middleware::MiddlewareNext,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        if bit_cloud_off() {
            let uri = request.uri().to_string();
            if is_cloud_registry_url(&uri) && !crate::ripple::is_loopback(&uri) {
                let shown = uri.split(['?', '#']).next().unwrap_or(&uri).to_string();
                crate::progress::log(&format!(
                    "bit.cloud is off (BITX_BIT_CLOUD=off): refused {} {shown}",
                    request.method()
                ));
                return Err(ureq::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("bit.cloud is off (BITX_BIT_CLOUD=off): {shown} isn't asked"),
                )));
            }
        }
        next.handle(request)
    }
}

const TOKEN_KEY: &str = "user.token";
/// The legacy login `bitx logout` logged out of (a fingerprint of its token, never the token): ignored from then on.
pub const LEGACY_LOGGED_OUT_KEY: &str = "bitx.legacy_login_logged_out";

/// A token's fingerprint (sha256, hex): matches a token without storing it.
pub fn token_fingerprint(token: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// The bit.cloud token's environment variable (CI secrets): wins over the legacy name.
pub const TOKEN_ENV: &str = "BIT_CLOUD_TOKEN";
/// Legacy Bit's `user.token` config as an environment variable: still read, after `TOKEN_ENV`.
pub const LEGACY_TOKEN_ENV: &str = "BIT_CONFIG_USER_TOKEN";

/// `--token` on the command line (it wins over the environment's).
static TOKEN_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Where the bit.cloud token came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenSource {
    Flag,
    BitCloudToken,
    BitConfigUserToken,
    /// `bitx login`'s saved token (the OS store, bitx's config, or the legacy CLI's)
    Login,
}

impl TokenSource {
    /// How a message names it.
    pub fn describe(self) -> &'static str {
        match self {
            TokenSource::Flag => "the --token flag",
            TokenSource::BitCloudToken => "the BIT_CLOUD_TOKEN environment variable",
            TokenSource::BitConfigUserToken => "the BIT_CONFIG_USER_TOKEN environment variable",
            TokenSource::Login => crate::cmds!("this machine's login ({BIT} login)"),
        }
    }
}

fn non_empty_env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

/// The token the environment gives: `--token`, else BIT_CLOUD_TOKEN, else BIT_CONFIG_USER_TOKEN (an empty variable -
/// a CI secret that isn't set - counts as unset).
pub fn env_token() -> Option<(String, TokenSource)> {
    if TOKEN_FLAG.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(t) = non_empty_env(TOKEN_ENV) {
            return Some((t, TokenSource::Flag));
        }
    }
    non_empty_env(TOKEN_ENV)
        .map(|t| (t, TokenSource::BitCloudToken))
        .or_else(|| non_empty_env(LEGACY_TOKEN_ENV).map(|t| (t, TokenSource::BitConfigUserToken)))
}

/// At the start of a command (before any thread): `--token`'s value as the process's token, and the environment's
/// token under both names, so the processes bitx runs (Bit's runtime reads BIT_CONFIG_USER_TOKEN) get the same one.
pub fn init_token_env(flag: Option<&str>) {
    if let Some(t) = flag.filter(|t| !t.is_empty()) {
        std::env::set_var(TOKEN_ENV, t);
        TOKEN_FLAG.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(t) = non_empty_env(TOKEN_ENV) {
        std::env::set_var(LEGACY_TOKEN_ENV, t);
    }
}

/// `BIT_GLOBALS_DIR`, else `name` under ~/Library/Caches (macOS and Linux alike, legacy's layout); on Windows under
/// %LOCALAPPDATA%, else `dot_name` in the home dir.
fn globals_dir(name: &str, dot_name: &str) -> PathBuf {
    if let Some(d) = std::env::var_os("BIT_GLOBALS_DIR") {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
            return PathBuf::from(d).join(name);
        }
        return crate::platform::home_dir().join(dot_name);
    }
    crate::platform::home_dir()
        .join("Library")
        .join("Caches")
        .join(name)
}

/// The legacy CLI's global config, brought into bitx's `config_dir` the first time bitx has none: every value
/// (user.name / user.email, cloud domain, `bit config set` values) and the global remotes. The token goes to the OS
/// credential store where there is one (keychain.rs), not into the new file. The legacy files stay as they are, so
/// the legacy CLI stays logged in and configured.
fn import_legacy_config(config_dir: &std::path::Path) -> Result<()> {
    let legacy = GlobalConfig::legacy_dir().join("config");
    // one directory for both (BIT_GLOBALS_DIR), or imported already
    if legacy == config_dir || config_dir.join("config.json").exists() {
        return Ok(());
    }
    let Some(mut values) = std::fs::read(legacy.join("config.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Map<String, Value>>(&b).ok())
    else {
        return Ok(());
    };
    std::fs::create_dir_all(config_dir)?;
    if let Some(token) = values
        .get("user.token")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
        .map(String::from)
    {
        if crate::keychain::enabled() {
            match crate::keychain::token() {
                // a login with this bitx already put one there: that one is newer
                Some(_) => {
                    values.shift_remove("user.token");
                }
                None => match crate::keychain::set_token(&token) {
                    Ok(()) => {
                        values.shift_remove("user.token");
                    }
                    // (the store refused: the token stays in the file, as a login would keep it)
                    Err(e) => crate::progress::log(&format!("config: the OS credential store refused the imported token ({e}); kept in the config file")),
                },
            }
        }
    }
    let remotes = legacy.join("global-remotes.json");
    let new_remotes = config_dir.join("global-remotes.json");
    if remotes.is_file() && !new_remotes.exists() {
        std::fs::copy(&remotes, &new_remotes)?;
    }
    // written last, through a temporary file: config.json existing is what marks the import done
    let tmp = config_dir.join(format!("config.json.tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&Value::Object(values))?)?;
    std::fs::rename(&tmp, config_dir.join("config.json"))?;
    crate::progress::log(&format!(
        "config: imported the legacy CLI's config from {}",
        legacy.display()
    ));
    Ok(())
}

pub struct Remote {
    agent: crate::platform::HttpAgent,
    token: Option<String>,
    symphony: String,
    scope_urls: Mutex<HashMap<String, String>>,
    /// bit.cloud's central importer (`<symphony>/importer/api/fetch/<scope>`), when enabled: opt-in
    /// (BITX_IMPORTER=1, `bitx.importer` in the config, or legacy's `features: cloud-importer`)
    importer: Option<(String, crate::platform::HttpAgent)>,
    /// BITX_IMPORTER=shadow: ask both, use the scope's answer, log any difference (evidence before opting in)
    importer_shadow: bool,
    /// the importer failed once in this process: the rest of it fetches from the scopes directly
    importer_down: std::sync::atomic::AtomicBool,
    /// scopes the importer answered with a gap (objects it doesn't hold): the rest of the process asks them
    /// directly, instead of a second round trip for every request
    importer_gaps: Mutex<std::collections::HashSet<String>>,
    /// `(scope, hash)` objects a scope was asked for and didn't send (it doesn't hold them): not asked again in this
    /// process (a history walk otherwise re-asks the same missing parents batch after batch)
    absent_objects: Mutex<std::collections::HashSet<(String, String)>>,
    /// the workspace's scope directories as remotes (`file://` in scope.json): answered from disk
    file_remotes: HashMap<String, std::path::PathBuf>,
    /// the workspace's scope servers (`http://` in scope.json): scope → URL, instead of bit.cloud's lookup
    http_remotes: HashMap<String, String>,
    /// how long a hedged request (`fetch_direct_hedged`) waits for the scope before asking the importer too
    /// (BITX_IMPORTER_HEDGE_MS, `bitx.importerHedgeMs` in the config; 5 s)
    hedge_after: Duration,
    /// a background refresh that must never stall the command ([`Remote::quick`]): connecting is bounded, and a
    /// remote that can't be reached isn't asked again (no retries of a scope lookup or of a fetch at a cached URL)
    quick: bool,
}

impl Remote {
    pub fn new() -> Self {
        let cfg = GlobalConfig::load();
        let agent: crate::platform::HttpAgent = crate::platform::http_agent("scope", |c| {
            c.timeout_global(Some(Duration::from_secs(300)))
                .http_status_as_error(false)
        });
        let symphony = cfg.symphony_url();
        let importer_shadow = std::env::var("BITX_IMPORTER")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("shadow"))
            || cfg
                .get("bitx.importer")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("shadow"));
        let importer = (importer_shadow || importer_enabled(&cfg)).then(|| {
            // a stuck importer must not stall a command: quick to connect and to start answering, else the scope
            let agent: crate::platform::HttpAgent = crate::platform::http_agent("importer", |c| {
                c.timeout_connect(Some(Duration::from_secs(10)))
                    .timeout_recv_response(Some(Duration::from_secs(60)))
                    .timeout_global(Some(Duration::from_secs(300)))
                    .http_status_as_error(false)
            });
            // BITX_IMPORTER_URL: another importer (self-hosted, or a test double)
            (
                std::env::var("BITX_IMPORTER_URL")
                    .unwrap_or_else(|_| format!("{symphony}/importer/api/fetch")),
                agent,
            )
        });
        let hedge_after = std::env::var("BITX_IMPORTER_HEDGE_MS")
            .ok()
            .or_else(|| cfg.get("bitx.importerHedgeMs"))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(Duration::from_secs(5), Duration::from_millis);
        Self {
            agent,
            token: cfg.token(),
            symphony,
            scope_urls: Mutex::new(HashMap::new()),
            importer,
            importer_shadow,
            importer_down: std::sync::atomic::AtomicBool::new(false),
            importer_gaps: Mutex::new(Default::default()),
            absent_objects: Mutex::new(Default::default()),
            file_remotes: crate::file_remote::remotes(),
            http_remotes: crate::file_remote::http_remotes(),
            hedge_after,
            quick: false,
        }
    }

    /// A remote for a refresh that must never stall the command (install's head refresh): resolving and connecting
    /// bounded (`BITX_REMOTE_CONNECT_TIMEOUT`, seconds; 4), an answer due within a minute, and a remote that can't be
    /// reached failing at once - no retried scope lookup, no second try at a cached scope URL (it's forgotten, so the
    /// next command looks it up again). A blackholed remote costs the connect timeout, once.
    pub fn quick() -> Self {
        Self::quick_with(Duration::from_secs(4))
    }

    /// [`Remote::quick`] connecting within `connect` (`BITX_REMOTE_CONNECT_TIMEOUT` still wins): a lookup a command
    /// that runs often makes on the side (status's soft tags), where a blackholed remote must cost a few seconds.
    pub fn quick_with(connect: Duration) -> Self {
        let connect = std::env::var("BITX_REMOTE_CONNECT_TIMEOUT")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| *s > 0.0)
            .map_or(connect, Duration::from_secs_f64);
        let mut r = Self::new();
        r.agent = crate::platform::http_agent("scope", |c| {
            c.timeout_resolve(Some(connect))
                .timeout_connect(Some(connect))
                .timeout_recv_response(Some(Duration::from_secs(60)))
                .timeout_global(Some(Duration::from_secs(300)))
                .http_status_as_error(false)
        });
        r.quick = true;
        r
    }

    /// A copy with this one's settings, sharing its connections: for a request on a thread that may outlive the
    /// caller's wait (the slower half of a hedged fetch is left to finish on its own).
    fn detached(&self) -> Remote {
        use std::sync::atomic::Ordering::Relaxed;
        Remote {
            agent: self.agent.clone(),
            token: self.token.clone(),
            symphony: self.symphony.clone(),
            scope_urls: Mutex::new(self.scope_urls.lock().unwrap().clone()),
            importer: self.importer.clone(),
            importer_shadow: self.importer_shadow,
            importer_down: std::sync::atomic::AtomicBool::new(self.importer_down.load(Relaxed)),
            importer_gaps: Mutex::new(self.importer_gaps.lock().unwrap().clone()),
            absent_objects: Mutex::new(Default::default()),
            file_remotes: self.file_remotes.clone(),
            http_remotes: self.http_remotes.clone(),
            hedge_after: self.hedge_after,
            quick: self.quick,
        }
    }

    /// `fetch_direct`, hedged: when the importer is in use and `scope` (one of bit.cloud's) hasn't answered within
    /// `hedge_after`, the importer is asked for `ids` plus `extra` too. Its answer is taken when `accept` takes it
    /// (returning what to use: the importer's pointers can be stale, so the caller checks them), else - rejected, or
    /// the importer failed - the scope's is waited for. Whichever is left running finishes on its own thread.
    pub fn fetch_direct_hedged(
        &self,
        scope: &str,
        ids: &[String],
        extra: &[String],
        options: Value,
        accept: impl Fn(Vec<RawFetched>) -> std::result::Result<Vec<RawFetched>, String>,
    ) -> Result<Vec<RawFetched>> {
        use std::sync::mpsc::{channel, RecvTimeoutError};
        let hedge = self.uses_importer()
            && !self.file_remotes.contains_key(scope)
            && !self.http_remotes.contains_key(scope)
            && !self.importer_gaps.lock().unwrap().contains(scope);
        if !hedge {
            return self.fetch_direct(scope, ids, options);
        }
        enum Answer {
            Scope(Result<Vec<RawFetched>>),
            Importer(Result<Vec<RawFetched>>),
        }
        let (tx, rx) = channel();
        {
            let (direct, tx, scope, ids, options) = (
                self.detached(),
                tx.clone(),
                scope.to_string(),
                ids.to_vec(),
                options.clone(),
            );
            std::thread::spawn(move || {
                let _ = tx.send(Answer::Scope(direct.fetch_direct(&scope, &ids, options)));
            });
        }
        match rx.recv_timeout(self.hedge_after) {
            Ok(Answer::Scope(r)) => return r,
            Ok(Answer::Importer(_)) => unreachable!("the importer wasn't asked yet"),
            Err(RecvTimeoutError::Disconnected) => {
                bail!("fetching from {scope}: the request thread ended without an answer")
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        crate::progress::log(&format!(
            "{scope} didn't answer within {:?}: asking the importer too",
            self.hedge_after
        ));
        {
            let (importer, scope, options) = (self.detached(), scope.to_string(), options);
            let all: Vec<String> = ids.iter().chain(extra).cloned().collect();
            std::thread::spawn(move || {
                let _ = tx.send(Answer::Importer(
                    importer.fetch_importer_raw(&scope, &all, options),
                ));
            });
        }
        loop {
            match rx.recv() {
                Ok(Answer::Scope(r)) => return r,
                Ok(Answer::Importer(Ok(objs))) => match accept(objs) {
                    Ok(out) => {
                        crate::progress::log(&format!(
                            "{scope}: took the importer's answer (the scope is still answering)"
                        ));
                        return Ok(out);
                    }
                    Err(why) => crate::progress::log(&format!(
                        "{scope}: the importer's answer isn't taken ({why}): waiting for the scope"
                    )),
                },
                Ok(Answer::Importer(Err(e))) => crate::progress::log(&format!(
                    "{scope}: the importer failed ({e:#}): waiting for the scope"
                )),
                Err(_) => {
                    bail!("fetching from {scope}: the request thread ended without an answer")
                }
            }
        }
    }

    /// Whether `scope` is one of the workspace's scope directories (`file://` remotes).
    pub fn is_file_remote(&self, scope: &str) -> bool {
        self.file_remotes.contains_key(scope)
    }

    /// Whether `scope` is a remote the workspace configures (a scope directory or a scope server), not one of
    /// bit.cloud's: a scope name without a dot is known to be one then.
    pub fn is_configured_remote(&self, scope: &str) -> bool {
        self.file_remotes.contains_key(scope) || self.http_remotes.contains_key(scope)
    }

    /// Whether `scope` is served by a scope server the workspace configures (`http://` in scope.json).
    pub fn is_http_remote(&self, scope: &str) -> bool {
        self.http_remotes.contains_key(scope)
    }

    /// Whether fetches go through bit.cloud's importer first
    pub fn uses_importer(&self) -> bool {
        self.importer.is_some()
            && !self.importer_shadow
            && !self
                .importer_down
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The importer's raw answer (no checks), for comparing it with the scope's (importer-check)
    pub(crate) fn fetch_importer_raw(
        &self,
        scope: &str,
        ids: &[String],
        options: Value,
    ) -> Result<Vec<RawFetched>> {
        let (base, agent) = self
            .importer
            .as_ref()
            .ok_or_else(|| anyhow!("the importer isn't configured"))?;
        self.fetch_from(agent, &format!("{base}/{scope}"), scope, ids, options, true)
    }

    /// Like `new`, with the importer configured whatever the config says (importer-check)
    pub fn with_importer() -> Self {
        let mut r = Self::new();
        if r.importer.is_none() {
            let agent: crate::platform::HttpAgent = crate::platform::http_agent("importer", |c| {
                c.timeout_connect(Some(Duration::from_secs(10)))
                    .timeout_recv_response(Some(Duration::from_secs(60)))
                    .timeout_global(Some(Duration::from_secs(300)))
                    .http_status_as_error(false)
            });
            r.importer = Some((
                std::env::var("BITX_IMPORTER_URL")
                    .unwrap_or_else(|_| format!("{}/importer/api/fetch", r.symphony)),
                agent,
            ));
        }
        r
    }

    /// The importer's answer, trusted only when it passes check_importer_response (plus the ScopeMeta it omits).
    /// Its pointers (Components, version and lane histories: the objects that change, under ids from names, so a
    /// stale copy passes every check) are the scope's: the importer has served a Component's previous head.
    fn fetch_via_importer(
        &self,
        scope: &str,
        ids: &[String],
        options: &Value,
    ) -> Result<Vec<RawFetched>> {
        let (base, agent) = self
            .importer
            .as_ref()
            .ok_or_else(|| anyhow!("no importer"))?;
        let mut pointer_opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": options["allowExternal"] == true });
        if let Some(l) = options.get("laneId") {
            pointer_opts["laneId"] = l.clone();
        }
        // a component request's pointers are known up front: asked from the scope meanwhile
        let known: Vec<String> = if options["type"] == "component" {
            ids.iter()
                .flat_map(|id| {
                    let bare = id.split('@').next().unwrap_or(id);
                    let mut h = vec![crate::hash::sha1_hex(bare.as_bytes())];
                    if options["includeVersionHistory"] == true {
                        h.push(crate::hash::sha1_hex(
                            format!("{bare}:VersionHistory").as_bytes(),
                        ));
                    }
                    h
                })
                .collect()
        } else {
            Vec::new()
        };
        let (out, early) = std::thread::scope(|sc| {
            let h = (!known.is_empty())
                .then(|| sc.spawn(|| self.fetch_direct(scope, &known, pointer_opts.clone())));
            let out = self.fetch_from(
                agent,
                &format!("{base}/{scope}"),
                scope,
                ids,
                options.clone(),
                true,
            );
            (
                out,
                h.map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow!("pointer fetch panicked")))
                }),
            )
        });
        let mut out = out?;
        check_integrity(&out)?;
        let is_pointer = |k: crate::object::ObjectType| {
            matches!(
                k,
                crate::object::ObjectType::Component
                    | crate::object::ObjectType::VersionHistory
                    | crate::object::ObjectType::LaneHistory
                    | crate::object::ObjectType::Lane
            )
        };
        let late: Vec<String> = out
            .iter()
            .filter(|f| is_pointer(f.object.kind) && !known.contains(&f.hash))
            .map(|f| f.hash.clone())
            .collect();
        let mut fresh: Vec<RawFetched> = match early {
            Some(r) => {
                r.map_err(|e| anyhow!(ImporterGap(format!("the scope's pointers: {e:#}"))))?
            }
            None => Vec::new(),
        };
        if !late.is_empty() {
            fresh.extend(
                self.fetch_direct(scope, &late, pointer_opts)
                    .map_err(|e| anyhow!(ImporterGap(format!("the scope's pointers: {e:#}"))))?,
            );
        }
        let fresh_hashes: std::collections::HashSet<String> =
            fresh.iter().map(|f| f.hash.clone()).collect();
        if let Some(gone) = out
            .iter()
            .find(|f| is_pointer(f.object.kind) && !fresh_hashes.contains(&f.hash))
        {
            return Err(anyhow!(ImporterGap(format!(
                "the scope doesn't have {} {}",
                gone.object.kind.as_str(),
                gone.hash
            ))));
        }
        out.retain(|f| !is_pointer(f.object.kind));
        out.extend(fresh);
        if let Err(gap) = check_complete(&out, ids, options) {
            return Err(anyhow!(ImporterGap(format!("{gap:#}"))));
        }
        // the scope sends its ScopeMeta with components; the importer doesn't (it's just the name)
        if options["type"] == "component" {
            let meta = RawObject::json(
                crate::object::ObjectType::ScopeMeta,
                crate::hash::sha1_hex(scope.as_bytes()),
                &json!({ "name": scope }),
            )?;
            if !out.iter().any(|f| f.hash == meta.hash) {
                out.push(RawFetched {
                    hash: meta.hash.clone(),
                    compressed: meta.compress()?,
                    object: meta,
                });
            }
        }
        Ok(out)
    }

    pub fn is_logged_in(&self) -> bool {
        self.token.is_some()
    }

    /// bit.cloud's API (`symphony_url`): `BITX_BIT_CLOUD=off` lets only a loopback one be asked.
    pub fn cloud_api_allowed(&self) -> bool {
        cloud_url_allowed(&self.symphony)
    }

    /// A query or mutation on bit.cloud's central GraphQL: its `data`, or the first error's message.
    fn cloud_graphql(&self, query: &str, variables: Value) -> Result<Value> {
        if !self.cloud_api_allowed() {
            bail!("bit.cloud is off (BITX_BIT_CLOUD=off): its API isn't asked");
        }
        let url = format!("{}/graphql", self.symphony);
        let req = self
            .agent
            .post(&url)
            .header("content-type", "application/json");
        let req = match &self.token {
            Some(t) => crate::device::authorize(req, "POST", &url, t),
            None => req,
        };
        let mut resp = req
            .send_json(&json!({ "query": query, "variables": variables }))
            .map_err(|e| anyhow!("asking bit.cloud: {e}"))?;
        let v: Value = resp
            .body_mut()
            .read_json()
            .context("reading bit.cloud's answer")?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            bail!("{}", errs[0]["message"].as_str().unwrap_or("unknown error"));
        }
        Ok(v["data"].clone())
    }

    /// Whether the logged-in user may create scopes under `owner`: bit.cloud's own rule for it (the scope service's
    /// `isAccountAdmin`, which its createScope mutation and the npm registry's scope provisioning check) - the owner
    /// is the user's own account, or an org the user is an admin of. Asked through `account { isAdmin }`, which
    /// answers with that same check. None when bit.cloud doesn't say (not logged in: it answers no `isAdmin`).
    pub fn may_create_scopes(&self, owner: &str) -> Result<Option<bool>> {
        if self.token.is_none() {
            return Ok(None);
        }
        let data = self.cloud_graphql("query accountAdmin($accountName: String) { account(accountName: $accountName) { isAdmin } }", json!({ "accountName": owner }))?;
        Ok(data["account"]["isAdmin"].as_bool())
    }

    /// Creates scope `<owner>.<name>` on bit.cloud, private unless `public`. First through Hope's `provisionScope`
    /// (the npm registry's provisioning on first publish: the display name, description, icon and color generated
    /// from `packages` - `[{ packageName, description?, keywords? }]` - and skipped for a given description), else,
    /// on a bit.cloud that doesn't have it yet, the scope service's plain createScope (a Harmony scope). Both refuse
    /// unless the user is an admin of `owner`.
    pub fn create_scope(
        &self,
        owner: &str,
        name: &str,
        description: Option<&str>,
        display_name: Option<&str>,
        public: bool,
        packages: &Value,
    ) -> Result<()> {
        if self.token.is_none() {
            bail!("not logged in: run `{BIT} login`");
        }
        let mut input = json!({ "owner": owner, "name": name, "private": !public });
        if let Some(d) = description {
            input["description"] = json!(d);
        }
        if let Some(n) = display_name {
            input["displayName"] = json!(n);
        }
        if packages.as_array().is_some_and(|p| !p.is_empty()) {
            input["packages"] = packages.clone();
        }
        match self.cloud_graphql("mutation provisionScope($input: ProvisionScopeInput!) { provisionScope(input: $input) { scopeId } }", json!({ "input": input })) {
            Ok(_) => {}
            Err(e) if unknown_operation(&format!("{e:#}")) => {
                crate::progress::log(&format!("scope create: bit.cloud has no provisionScope ({e:#}); createScope instead"));
                let mut input = json!({ "scope": name, "owner": owner, "visibility": public, "harmony": true });
                if let Some(d) = description {
                    input["description"] = json!(d);
                }
                if let Some(n) = display_name {
                    input["displayName"] = json!(n);
                }
                self.cloud_graphql("mutation createScope($input: CreateScope) { createScope(input: $input) { __typename } }", json!({ "input": input }))?;
            }
            Err(e) => return Err(e),
        }
        let scope = format!("{owner}.{name}");
        // (a lookup cached before the scope existed has nothing to say about it now)
        self.forget_scope_url(&scope);
        Ok(())
    }

    /// A scope's display name, description and visibility: the scope service's `getScope` on the central GraphQL.
    pub fn scope_settings(&self, scope: &str) -> Result<crate::scope_update::Settings> {
        let data = self.cloud_graphql("query scopeSettings($id: String!) { getScope(id: $id) { displayName description visibility } }", json!({ "id": scope }))?;
        let s = &data["getScope"];
        if s.is_null() {
            bail!("scope {scope} not found");
        }
        Ok(scope_settings_of(s))
    }

    /// Sets a scope's display name, description and visibility: the scope service's `editScope`, the mutation the
    /// website's scope settings page runs (scope admins only), with every one of them given, as that page gives them.
    pub fn edit_scope(
        &self,
        scope: &str,
        to: &crate::scope_update::Settings,
    ) -> Result<crate::scope_update::Settings> {
        if self.token.is_none() {
            bail!("not logged in: run `{BIT} login`");
        }
        let mut input = json!({ "id": scope });
        if let Some(n) = &to.display_name {
            input["displayName"] = json!(n);
        }
        if let Some(d) = &to.description {
            input["description"] = json!(d);
        }
        if let Some(p) = to.public {
            input["visibility"] = json!(p);
        }
        let data = self.cloud_graphql("mutation editScope($input: EditScope) { editScope(input: $input) { displayName description visibility } }", json!({ "input": input }))?;
        if data["editScope"].is_null() {
            bail!("bit.cloud didn't return the scope");
        }
        Ok(scope_settings_of(&data["editScope"]))
    }

    /// (`url`: the POST's, for the request signature that binds the token to this machine - device.rs)
    fn with_common_headers<T>(
        &self,
        mut req: ureq::RequestBuilder<T>,
        url: &str,
        verb: &str,
    ) -> ureq::RequestBuilder<T> {
        // the bit.cloud token goes to bit.cloud, never to a scope server the workspace names
        // (a URL at or under one, compared by scheme, host, port and path - and anything that isn't a plain URL, with
        // userinfo or a backslash, counts as one: it gets no token either)
        let to_scope_server = crate::install::npm_config::credential_origin(url).is_none()
            || self
                .http_remotes
                .values()
                .any(|r| crate::install::npm_config::under(url, r) || url.starts_with(r.as_str()));
        if let Some(t) = self.token.as_ref().filter(|_| !to_scope_server) {
            req = crate::device::authorize(req, "POST", url, t);
        }
        req.header("x-verb", verb)
            .header("x-client-version", CLIENT_VERSION)
            .header("x-request-id", &uuid::Uuid::new_v4().to_string())
            .header("connection", "keep-alive")
    }

    /// `getScope(id) { apis { url } }` on the central GraphQL, cached per process and on disk for a day (a
    /// lookup costs a round trip on every command). A request that fails at a cached URL drops it and retries
    /// with a fresh lookup (`forget_scope_url`).
    pub fn scope_url(&self, scope: &str) -> Result<String> {
        // a scope server the workspace names: no lookup
        if let Some(u) = self.http_remotes.get(scope) {
            return Ok(u.clone());
        }
        if let Some(u) = self.scope_urls.lock().unwrap().get(scope) {
            return Ok(u.clone());
        }
        if let Some(u) = disk_scope_url(scope) {
            self.scope_urls
                .lock()
                .unwrap()
                .insert(scope.to_string(), u.clone());
            return Ok(u);
        }
        // bit.cloud's lookup host refused a connection earlier in this command (no DNS, no route, refused, not
        // permitted): every scope's lookup goes there, so it fails now, as that one did, not after three tries of its own
        let lookup = format!("lookup:{}", url_host(&self.symphony));
        if let Some(down) = down_lookup(&lookup) {
            return Err(down.error(scope, &lookup));
        }
        let body = json!({
            "query": "query GET_SCOPE($id: String!) { getScope(id: $id) { isLegacy apis { url } } }",
            "variables": { "id": scope },
        });
        // tries: a connection failure 3 times, as before; an answer that isn't one (a 5xx, an empty or garbled body)
        // up to LOOKUP_TRIES times, waiting 0.5s, 1s, 2s, 4s - then the host counts as down, as a refused one does; no
        // scope in a 200 (bit.cloud under load answers so for a moment) twice. "Not found" only when bit.cloud says
        // so - in an error, or with no scope on both tries - else the lookup says bit.cloud couldn't be reached.
        let mut last_err: Option<ureq::Error>;
        // (the last answer that wasn't one, and how many tries said "no such scope")
        let mut bad_answer: Option<String> = None;
        let mut no_scope = 0u32;
        let mut attempt = 0u32;
        loop {
            let url = format!("{}/graphql", self.symphony);
            let req = self
                .agent
                .post(&url)
                .header("content-type", "application/json");
            let req = match &self.token {
                Some(t) => crate::device::authorize(req, "POST", &url, t),
                None => req,
            };
            match req.send_json(&body) {
                Ok(mut resp) => {
                    // (the host answers: not down, whatever an earlier refusal said)
                    clear_down_lookup(&lookup);
                    last_err = None;
                    let status = resp.status().as_u16();
                    let text = resp.body_mut().read_to_string().unwrap_or_default();
                    match lookup_answer(status, &text) {
                        LookupAnswer::Url(url) => {
                            self.scope_urls
                                .lock()
                                .unwrap()
                                .insert(scope.to_string(), url.clone());
                            save_scope_url(scope, Some(&url));
                            return Ok(url);
                        }
                        LookupAnswer::Error(msg) => {
                            if msg.contains("access denied") {
                                bail!("scope \"{scope}\" was not found or you don't have access to it (are you logged in?)");
                            }
                            bail!("resolving scope \"{scope}\": {msg}");
                        }
                        // (a quick lookup takes one "no such scope" for an answer: it must never stall)
                        LookupAnswer::NoScope
                            if self.quick || no_scope + 1 >= LOOKUP_NO_SCOPE_TRIES =>
                        {
                            bail!("scope \"{scope}\" was not found on bit.cloud");
                        }
                        LookupAnswer::NoScope => {
                            no_scope += 1;
                            bad_answer = Some("no scope in bit.cloud's answer".into());
                        }
                        LookupAnswer::Transient(why) => bad_answer = Some(why),
                    }
                    // (a quick lookup asks twice at most: it must never stall)
                    if attempt + 1 >= if self.quick { 2 } else { LOOKUP_TRIES } {
                        break;
                    }
                    let wait = lookup_retry_wait() * 2u32.pow(attempt);
                    crate::progress::log(&format!(
                        "scope lookup: {scope}: {} (try {}/{LOOKUP_TRIES}), asking again in {}ms",
                        bad_answer.as_deref().unwrap_or(""),
                        attempt + 1,
                        wait.as_millis()
                    ));
                    std::thread::sleep(wait);
                }
                Err(e) => {
                    // (quick: a network failure isn't retried - offline, three tries only triple the wait)
                    // (but a first connect timeout is tried once more: it may be a single dropped packet)
                    // (a connection refused outright isn't retried either: a second later it's refused the same way -
                    // a timeout or an error answer is)
                    let give_up = refused_outright(&e)
                        || (self.quick
                            && network_error(&e)
                            && !(attempt == 0
                                && matches!(e, ureq::Error::Timeout(ureq::Timeout::Connect))));
                    last_err = Some(e);
                    if give_up || attempt + 1 >= 3 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500 * (u64::from(attempt) + 1)));
                }
            }
            attempt += 1;
        }
        let Some(e) = last_err else {
            // bit.cloud answered every try, never with the scope or an error: it couldn't be asked, not "not found" -
            // and the other scopes' lookups in this command fail at once (for DOWN_LOOKUP_TTL), not after as many tries
            let why = bad_answer.unwrap_or_default();
            let msg = format!("resolving scope \"{scope}\": couldn't get an answer from bit.cloud ({}) after {} tries - {why}; try again", url_host(&self.symphony), attempt + 1);
            let down = DownLookup {
                cause: format!("{NO_ANSWER}{why}"),
                connect: false,
                since: std::time::Instant::now(),
            };
            DOWN_LOOKUPS
                .lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(lookup.clone(), down);
            return Err(anyhow::Error::new(Unreachable(msg)));
        };
        // (typed, so a caller can tell bit.cloud unreachable from an answer: see is_unreachable) - said in words: a
        // sandbox or firewall blocking the connection reads "io: Operation not permitted (os error 1)" alone
        if network_error(&e) {
            let down = DownLookup {
                cause: e.to_string(),
                connect: connect_failure(&e),
                since: std::time::Instant::now(),
            };
            // (refused outright: the other scopes' lookups in this command fail at once)
            if refused_outright(&e) {
                DOWN_LOOKUPS
                    .lock()
                    .unwrap()
                    .get_or_insert_with(Default::default)
                    .insert(lookup.clone(), down.clone());
            }
            return Err(down.error(scope, &lookup));
        }
        Err(anyhow!("resolving scope \"{scope}\": {e}"))
    }

    /// The components of a scope matching `namespaces` (the part of a pattern after the scope, like `ui/**`),
    /// from the scope's GraphQL (`scope { components(namespaces) }`, legacy's `bit list <scope>`), as
    /// (id, deprecated).
    pub fn list(
        &self,
        scope: &str,
        namespaces: Option<&str>,
    ) -> Result<Vec<(crate::models::ComponentId, bool)>> {
        Ok(self
            .list_with_versions(scope, namespaces)?
            .into_iter()
            .map(|(id, deprecated, _)| (id, deprecated))
            .collect())
    }

    /// `list`, each component with its latest version on the scope (`""` when the scope doesn't say).
    pub fn list_with_versions(
        &self,
        scope: &str,
        namespaces: Option<&str>,
    ) -> Result<Vec<(crate::models::ComponentId, bool, String)>> {
        if let Some(dir) = self.file_remotes.get(scope) {
            return crate::file_remote::list(dir);
        }
        let url = format!("{}/graphql", self.scope_url(scope)?);
        let body = json!({
            "query": "query list($namespaces: [String!]) { scope { components(namespaces: $namespaces) { id { scope version name } deprecation { isDeprecate } } } }",
            "variables": { "namespaces": namespaces.map(|n| vec![n]) },
        });
        let req = self
            .with_common_headers(self.agent.post(&url), &url, "read")
            .header("content-type", "application/json");
        let mut resp = req
            .send_json(&body)
            .with_context(|| format!("listing {scope}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if status >= 400 {
            bail!("{}", remote_error(scope, status, &text));
        }
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("reading {scope}'s component list"))?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            bail!(
                "listing {scope}: {}",
                errs[0]["message"].as_str().unwrap_or("unknown error")
            );
        }
        Ok(v["data"]["scope"]["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let id = crate::models::ComponentId::new(
                    c["id"]["scope"].as_str()?,
                    c["id"]["name"].as_str()?,
                );
                Some((
                    id,
                    c["deprecation"]["isDeprecate"] == true,
                    c["id"]["version"].as_str().unwrap_or_default().to_string(),
                ))
            })
            .collect())
    }

    /// A GraphQL query against a scope (`verb`: "read" / "write"): its `data`, or the first error.
    pub fn graphql(&self, scope: &str, query: &str, variables: Value, verb: &str) -> Result<Value> {
        let url = format!("{}/graphql", self.scope_url(scope)?);
        let req = self
            .with_common_headers(self.agent.post(&url), &url, verb)
            .header("content-type", "application/json");
        let mut resp = req
            .send_json(&json!({ "query": query, "variables": variables }))
            .with_context(|| format!("querying {scope}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if status >= 400 {
            bail!("{}", remote_error(scope, status, &text));
        }
        let v: Value =
            serde_json::from_str(&text).with_context(|| format!("reading {scope}'s response"))?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            bail!(
                "{scope}: {}",
                errs[0]["message"].as_str().unwrap_or("unknown error")
            );
        }
        Ok(v["data"].clone())
    }

    /// Which of `hashes` the scope holds: a scope directory looked at directly, a scope server asked through its
    /// GraphQL `scope { hasObjects(hashes) }`, in batches. The variable is `[String]!`, the schema's argument type
    /// (legacy's client declares `[String!]`, which a scope rejects - one reason legacy never calls it).
    pub fn has_objects(
        &self,
        scope: &str,
        hashes: &[String],
    ) -> Result<std::collections::BTreeSet<String>> {
        if let Some(dir) = self.file_remotes.get(scope) {
            let repo = crate::repo::Repository::open(dir)?;
            return Ok(hashes.iter().filter(|h| repo.has(h)).cloned().collect());
        }
        let mut out = std::collections::BTreeSet::new();
        for chunk in hashes.chunks(2000) {
            let data = self.graphql(
                scope,
                "query hasObjects($hashes: [String]!) { scope { hasObjects(hashes: $hashes) } }",
                json!({ "hashes": chunk }),
                "read",
            )?;
            let list = data["scope"]["hasObjects"]
                .as_array()
                .ok_or_else(|| anyhow!("{scope} didn't answer which objects it has"))?;
            // only what was asked about (an answer is never trusted beyond the question)
            let asked: std::collections::HashSet<&str> = chunk.iter().map(String::as_str).collect();
            out.extend(
                list.iter()
                    .filter_map(|h| h.as_str())
                    .filter(|h| asked.contains(h))
                    .map(String::from),
            );
        }
        Ok(out)
    }

    /// A scope's lanes (or the ones named): (lane id, [(component, head)]).
    pub fn list_lanes(
        &self,
        scope: &str,
        ids: &[String],
    ) -> Result<
        Vec<(
            crate::heads::LaneId,
            Vec<(crate::models::ComponentId, String)>,
        )>,
    > {
        if let Some(dir) = self.file_remotes.get(scope) {
            return crate::file_remote::list_lanes(dir, ids);
        }
        let data = self.graphql(
            scope,
            "query Lanes($ids: [String!]) { lanes { list(ids: $ids) { id { name scope } components: laneComponentIds { name scope version } } } }",
            json!({ "ids": ids }),
            "read",
        )?;
        Ok(data["lanes"]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| {
                let id = crate::heads::LaneId {
                    scope: l["id"]["scope"].as_str()?.to_string(),
                    name: l["id"]["name"].as_str()?.to_string(),
                };
                let comps = l["components"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        Some((
                            crate::models::ComponentId::new(
                                c["scope"].as_str()?,
                                c["name"].as_str()?,
                            ),
                            c["version"].as_str()?.to_string(),
                        ))
                    })
                    .collect();
                Some((id, comps))
            })
            .collect())
    }

    /// Drop a cached scope URL (it failed): the next request looks it up again.
    pub fn forget_scope_url(&self, scope: &str) {
        if self.http_remotes.contains_key(scope) {
            return;
        }
        self.scope_urls.lock().unwrap().remove(scope);
        save_scope_url(scope, None);
    }

    /// `POST /api/scope/fetch` → objects from the tar stream (with `.BIT.START`/`.BIT.END` framing). A
    /// connection failure at a cached scope URL retries once after a fresh lookup.
    /// An "object" request skips what the scope already didn't send in this process, and records what it doesn't
    /// send now.
    pub fn fetch(&self, scope: &str, ids: &[String], options: Value) -> Result<Vec<RawFetched>> {
        if options["type"] != "object" {
            return self.fetch_uncached(scope, ids, options);
        }
        let wanted: Vec<String> = {
            let absent = self.absent_objects.lock().unwrap();
            ids.iter()
                .filter(|h| !absent.contains(&(scope.to_string(), (*h).clone())))
                .cloned()
                .collect()
        };
        if wanted.is_empty() {
            return Ok(vec![]);
        }
        let out = self.fetch_uncached(scope, &wanted, options)?;
        let got: std::collections::HashSet<&str> = out.iter().map(|f| f.hash.as_str()).collect();
        let mut absent = self.absent_objects.lock().unwrap();
        absent.extend(
            wanted
                .iter()
                .filter(|h| !got.contains(h.as_str()))
                .map(|h| (scope.to_string(), h.clone())),
        );
        Ok(out)
    }

    fn fetch_uncached(
        &self,
        scope: &str,
        ids: &[String],
        options: Value,
    ) -> Result<Vec<RawFetched>> {
        if let Some(dir) = self.file_remotes.get(scope) {
            return crate::file_remote::fetch(dir, scope, ids, &options);
        }
        // shadow: both, the scope's answer used, differences logged
        if self.importer_shadow && self.importer.is_some() && !self.http_remotes.contains_key(scope)
        {
            let (via_importer, direct) = std::thread::scope(|sc| {
                // the raw answer (the checks are reported, not applied, so both answers can be compared)
                let h = sc.spawn(|| {
                    let (base, agent) = self.importer.as_ref().expect("importer");
                    self.fetch_from(
                        agent,
                        &format!("{base}/{scope}"),
                        scope,
                        ids,
                        options.clone(),
                        true,
                    )
                });
                let d = self.fetch_direct(scope, ids, options.clone());
                (
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow!("importer thread panicked"))),
                    d,
                )
            });
            shadow_compare(scope, ids, &options, &via_importer, &direct);
            return direct;
        }
        // the importer first when enabled; any failure there (including a response failing the checks) falls
        // back to the scope, and the rest of the process asks the scopes directly
        // (a lane is pointers: always the scope's)
        // (a scope server the workspace names is asked itself: bit.cloud's importer doesn't hold it)
        if self.uses_importer()
            && options["type"] != "lane"
            && !self.http_remotes.contains_key(scope)
            && !self.importer_gaps.lock().unwrap().contains(scope)
        {
            match self.fetch_via_importer(scope, ids, &options) {
                Ok(out) => return Ok(out),
                // something asked for isn't in the answer: this request from the scope (usually it lacks it too),
                // and the scope's later requests too
                Err(e) if e.downcast_ref::<ImporterGap>().is_some() => {
                    self.importer_gaps.lock().unwrap().insert(scope.to_string());
                    crate::progress::log(&format!(
                        "importer: {scope}: {e:#}: asking the scope directly from now on"
                    ));
                }
                Err(e) => {
                    self.importer_down
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    crate::progress::log(&format!(
                        "importer failed for {scope} ({e:#}): fetching from the scopes directly"
                    ));
                }
            }
        }
        self.fetch_direct(scope, ids, options)
    }

    pub(crate) fn fetch_direct(
        &self,
        scope: &str,
        ids: &[String],
        options: Value,
    ) -> Result<Vec<RawFetched>> {
        // a scope directory is the scope itself (never a lookup on bit.cloud for it)
        if let Some(dir) = self.file_remotes.get(scope) {
            return crate::file_remote::fetch(dir, scope, ids, &options);
        }
        match self.fetch_once(scope, ids, options.clone()) {
            // (quick: an unreachable remote isn't asked again - the cached URL is forgotten for the next command -
            // except once after a connect timeout, which may be a single dropped packet)
            Err(e) if self.quick && is_unreachable(&e) => {
                let e = if e.chain().any(|c| {
                    c.downcast_ref::<ureq::Error>()
                        .is_some_and(|u| matches!(u, ureq::Error::Timeout(ureq::Timeout::Connect)))
                }) {
                    match self.fetch_once(scope, ids, options) {
                        Ok(r) => return Ok(r),
                        Err(again) => again,
                    }
                } else {
                    e
                };
                if format!("{e:#}").contains("fetching from") {
                    // the host it couldn't connect to, named before its URL is forgotten: each bit.cloud scope has a
                    // host of its own, and a caller dropping that host's other requests mustn't drop the lookup's
                    let host = self.endpoint_of(scope);
                    self.forget_scope_url(scope);
                    if let Some(host) = host.filter(|_| {
                        e.chain()
                            .any(|c| c.downcast_ref::<ureq::Error>().is_some_and(connect_failure))
                    }) {
                        return Err(anyhow::Error::new(HostUnreachable {
                            host,
                            msg: format!("{e:#}"),
                        }));
                    }
                }
                Err(e)
            }
            Err(e) if format!("{e:#}").contains("fetching from") => {
                self.forget_scope_url(scope);
                self.fetch_once(scope, ids, options)
            }
            r => r,
        }
    }

    fn fetch_once(&self, scope: &str, ids: &[String], options: Value) -> Result<Vec<RawFetched>> {
        let url = format!("{}/api/scope/fetch", self.scope_url(scope)?);
        self.fetch_from(&self.agent, &url, scope, ids, options, false)
    }

    /// POST a fetch request (`{ids, fetchOptions}`, the scope's and the importer's shared protocol) → its objects
    fn fetch_from(
        &self,
        agent: &crate::platform::HttpAgent,
        url: &str,
        scope: &str,
        ids: &[String],
        options: Value,
        require_framing: bool,
    ) -> Result<Vec<RawFetched>> {
        let mut fetch_options = options;
        fetch_options["fetchSchema"] = FETCH_SCHEMA.into();
        let body = json!({ "ids": ids, "fetchOptions": fetch_options });
        let req = self
            .with_common_headers(agent.post(url), url, "read")
            .header("content-type", "application/json")
            .header(
                "x-bit-request-id",
                &format!("{:06}", rand_u32() % 1_000_000),
            );
        let mut resp = req
            .send_json(&body)
            .with_context(|| format!("fetching from {scope}"))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            bail!("{}", remote_error(scope, status, &text));
        }
        let reader = resp.body_mut().as_reader();
        let out = parse_object_tar(reader, scope, require_framing);
        let via = if url.contains("/importer/") {
            " (importer)"
        } else {
            ""
        };
        crate::progress::log(&format!(
            "fetch {scope}{via}: {} ids → {} objects",
            ids.len(),
            out.as_ref().map_or(0, |o| o.len())
        ));
        out
    }
}

/// The exporter's `push-options` header: `{"origin":"export"}` (bit.cloud treats any other origin differently), with
/// a CI export's git context as `git`. JSON with every non-ASCII character escaped (`\uXXXX`): a header value is
/// ASCII, and a branch name needn't be.
pub fn push_options_header(git: Option<&crate::git_context::GitContext>) -> String {
    push_options_header_from("export", git)
}

/// `push_options_header` with legacy's export origin (`exportOrigin`: `export`, `update-dependencies`, `tag`), which
/// bit.cloud reads to tell a user's export from Ripple's own.
pub fn push_options_header_from(
    origin: &str,
    git: Option<&crate::git_context::GitContext>,
) -> String {
    let mut options = json!({ "origin": origin });
    if let Some(g) = git {
        options["git"] = serde_json::to_value(g).expect("a GitContext serializes");
    }
    let mut out = String::new();
    for c in options.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            // only inside JSON strings (serde escapes nothing else): UTF-16 code units, as JSON spells them
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

impl Remote {
    /// bit.cloud's central exporter (scope/export: pushToCentralHub): one tar of `<scope>/<hash>` entries,
    /// `push-options` (`push_options_header`: a CI export's git context with it), `x-objects-hash` over the buffers;
    /// an NDJSON response whose `end` line carries `{successIds, failedScopes, errors}`.
    pub fn push_hub(
        &self,
        entries: &[(String, Vec<u8>)],
        git: Option<&crate::git_context::GitContext>,
    ) -> Result<Value> {
        self.push_hub_with(entries, push_options_header(git))
    }

    /// `push_hub` with the `push-options` header given (a sign's: `{origin: "sign", sign, signComponents,
    /// idsHashMaps}`)
    pub fn push_hub_with(
        &self,
        entries: &[(String, Vec<u8>)],
        push_options: String,
    ) -> Result<Value> {
        let body = object_tar(entries)?;
        crate::progress::log(&format!("export: push-options {push_options}"));
        let mut hasher = sha1_smol::Sha1::new();
        for (_, b) in entries {
            hasher.update(b);
        }
        let url = format!("{}/exporter/api/put", self.symphony);
        let objects_hash = hasher.digest().to_string();
        let mb = body.len() as f64 / 1e6;
        let started = std::time::Instant::now();
        // cut off before the whole body went out (or no connection): bit.cloud discards a partial upload, so
        // it's sent again - 3 more tries, 5s/10s/20s apart, the same objects hash (like legacy's retry). The
        // whole body sent and the answer lost: AnswerLost (export waits for bit.cloud's heads, no resend).
        const RETRIES: u32 = 3;
        let mut attempt = 0;
        let mut resp = loop {
            let label = if attempt == 0 {
                "to bit.cloud".to_string()
            } else {
                format!("to bit.cloud (try {} of {})", attempt + 1, RETRIES + 1)
            };
            crate::progress::phase(format!("uploading {mb:.1} MB {label}"), 0);
            let req = self
                .with_common_headers(export_agent().post(&url), &url, "write")
                .header("push-options", &push_options)
                .header("x-objects-hash", &objects_hash);
            let sent_all = std::sync::atomic::AtomicBool::new(false);
            let mut reader = SentTracker {
                body: &body,
                pos: 0,
                done: &sent_all,
                label: &label,
                shown: 0,
            };
            match req.header("content-length", body.len().to_string()).send(ureq::SendBody::from_reader(&mut reader)) {
                // a request timeout or a busy/unavailable gateway: nothing was stored (bit.cloud stores only a complete
                // upload, and the same objects hash makes a resend a no-op) - sent again, like legacy's retry, which
                // retries any failed attempt
                Ok(mut r) if matches!(r.status().as_u16(), 408 | 429 | 502 | 503 | 504) && attempt < RETRIES => {
                    let code = r.status().as_u16();
                    let _ = r.body_mut().read_to_string();
                    let wait = 5u64 << attempt;
                    crate::progress::log(&format!("export: bit.cloud answered HTTP {code} to the upload ({:.0}s), sending it again in {wait}s", started.elapsed().as_secs_f64()));
                    crate::progress::phase(format!("bit.cloud answered HTTP {code} (nothing stored) · sending it again in {wait}s"), 0);
                    std::thread::sleep(Duration::from_secs(wait));
                    attempt += 1;
                }
                Ok(r) => break r,
                // a reset: the server closed with unread data - it didn't take the upload (re-sending is safe either
                // way: bit.cloud takes the same objects again as a no-op)
                Err(e) if sent_all.load(std::sync::atomic::Ordering::SeqCst) && !(is_reset(&e) && attempt < RETRIES) => {
                    return Err(anyhow::Error::new(AnswerLost(format!("no answer from bit.cloud after uploading {mb:.1} MB ({e})"))));
                }
                Err(e) if attempt < RETRIES => {
                    let wait = 5u64 << attempt;
                    crate::progress::log(&format!("export: the upload was cut off ({e}), sending it again in {wait}s"));
                    crate::progress::phase(format!("the upload was cut off ({e}) · sending it again in {wait}s"), 0);
                    std::thread::sleep(Duration::from_secs(wait));
                    attempt += 1;
                }
                Err(e) => bail!("the upload to bit.cloud was cut off ({e}), {} times: nothing was exported (bit.cloud discards a partial upload), run {BIT} export again", RETRIES + 1),
            }
        };
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            if status == 408 {
                bail!("bit.cloud timed out receiving the upload ({mb:.1} MB, {} tries): nothing was exported, run {BIT} export again (a slow connection to bit.cloud)", RETRIES + 1);
            }
            let err = remote_error("bit.cloud", status, &text);
            if status == 401 || status == 403 || is_auth_refusal(&text) {
                bail!("{}", export_auth_error(&err, &entry_scopes(entries)));
            }
            bail!("{err}");
        }
        // the exporter streams a line per step while it stores the objects (as legacy shows them)
        crate::progress::step(
            format!("uploaded {mb:.1} MB to bit.cloud"),
            Some(started.elapsed()),
        );
        crate::progress::phase("bit.cloud is storing the export", 0);
        let started = std::time::Instant::now();
        let mut end = None;
        for line in std::io::BufRead::lines(std::io::BufReader::new(resp.body_mut().as_reader())) {
            let line = line.map_err(|e| {
                anyhow::Error::new(AnswerLost(format!(
                    "the connection to bit.cloud dropped while it stored the export ({e})"
                )))
            })?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(m) = v["message"].as_str().filter(|m| !m.is_empty()) {
                crate::progress::phase(format!("bit.cloud: {m}"), 0);
            }
            if v["end"].as_bool() == Some(true) {
                end = Some(v);
            }
        }
        let end = end.ok_or_else(|| {
            anyhow!("bit.cloud's exporter didn't finish the export (no final response line)")
        })?;
        // the whole final line in the log: what failed and why, for a retry or a report
        crate::progress::log(&format!(
            "export: bit.cloud's final response: {}",
            serde_json::to_string(&end).unwrap_or_default()
        ));
        let data = end["data"].clone();
        if data["isError"].as_bool() == Some(true)
            || data["failedScopes"]
                .as_array()
                .is_some_and(|f| !f.is_empty())
        {
            let failed: Vec<String> = data["failedScopes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(String::from))
                .collect();
            // a list of errors, or bit.cloud's exporter's map of scope → the scope's error (persistRemotes)
            let message = |e: &Value| {
                e["message"]
                    .as_str()
                    .or(e["error"].as_str())
                    .or(e.as_str())
                    .map(String::from)
                    .unwrap_or_else(|| e.to_string())
            };
            let errors: Vec<String> = match &data["errors"] {
                Value::Object(by_scope) => by_scope
                    .iter()
                    .map(|(scope, e)| format!("{scope}: {}", message(e)))
                    .collect(),
                other => other
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(message)
                    .collect(),
            };
            let stored = data["successIds"].as_array().map_or(0, |a| a.len());
            // queued behind another export of the same scope (legacy's ServerIsBusy): stored and pending, not refused -
            // exporting again only joins the queue
            let all_text = format!(
                "{} {}",
                end["message"].as_str().unwrap_or_default(),
                errors.join(" ")
            );
            if all_text.contains("server is busy by other exports") {
                let current = all_text
                    .split("current export-id in queue is \"")
                    .nth(1)
                    .and_then(|s| s.split('"').next())
                    .unwrap_or("another export")
                    .to_string();
                // the scope: the failed one, else the message's `scope "<name>". error: …`
                let scope = failed
                    .first()
                    .cloned()
                    .or_else(|| {
                        all_text
                            .split("scope \"")
                            .nth(1)
                            .and_then(|s| s.split('"').next())
                            .map(String::from)
                    })
                    .unwrap_or_else(|| "the scope".into());
                return Err(anyhow::Error::new(ExportQueued {
                    scope,
                    current,
                    waited: None,
                    ci: false,
                    pending: Vec::new(),
                }));
            }
            // refused for the token (bit.cloud's "please make sure that your logged in to bit.cloud"): which token
            // was sent and what to do about it, bit.cloud's own words kept
            if is_auth_refusal(&all_text) {
                let said = errors
                    .first()
                    .cloned()
                    .or_else(|| {
                        end["message"]
                            .as_str()
                            .or(data["message"].as_str())
                            .map(String::from)
                    })
                    .unwrap_or_default();
                let scopes = if failed.is_empty() {
                    entry_scopes(entries)
                } else {
                    failed.clone()
                };
                bail!(
                    "{}",
                    export_auth_error(
                        &format!("bit.cloud refused the export: \"{}\"", said.trim()),
                        &scopes
                    )
                );
            }
            let mut msg = String::from("bit.cloud didn't complete the export");
            if !failed.is_empty() {
                msg.push_str(&format!(" (failed scopes: {})", failed.join(", ")));
            }
            if !errors.is_empty() {
                msg.push_str(&format!(":\n  {}", errors.join("\n  ")));
            } else if let Some(m) = end["message"].as_str().or(data["message"].as_str()) {
                msg.push_str(&format!(": {m}"));
            }
            msg.push_str(&format!("\n  ({stored} components stored; nothing is recorded locally, so {BIT} export can be run again)"));
            bail!("{msg}");
        }
        crate::progress::step("bit.cloud stored the export", Some(started.elapsed()));
        Ok(data)
    }

    /// Delete (archive) lanes on their remotes - legacy `lane remove --remote`. A scope directory (`file://`) drops them
    /// from its index, a scope server (`http://`) through its delete route; bit.cloud's central hub (deleteViaCentralHub: `<symphony>/exporter/api/delete`, `{laneIds}`, an
    /// NDJSON answer like export's) archives them. Returns the removed lanes (`scope/name`); a lane the remote doesn't
    /// have is simply not in it.
    pub fn delete_lanes(&self, lanes: &[crate::heads::LaneId], force: bool) -> Result<Vec<String>> {
        let mut removed = Vec::new();
        let (local, hub): (Vec<_>, Vec<_>) = lanes
            .iter()
            .partition(|l| self.file_remotes.contains_key(&l.scope));
        for l in local {
            crate::file_remote::delete_lane(&self.file_remotes[&l.scope], l, force)?;
            removed.push(format!("{}/{}", l.scope, l.name));
        }
        // a scope server the workspace names: its own delete route (legacy's Http.deleteMany, `lanes: true`)
        let (served, hub): (Vec<_>, Vec<_>) = hub
            .into_iter()
            .partition(|l| self.http_remotes.contains_key(&l.scope));
        for l in served {
            let base = &self.http_remotes[&l.scope];
            let answer = self.scope_post(base, "delete", &json!({ "ids": [format!("{}/{}", l.scope, l.name)], "force": force, "lanes": true }))?;
            removed.extend(
                answer["removedLanes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(String::from)),
            );
        }
        if hub.is_empty() {
            return Ok(removed);
        }
        let ids: Vec<String> = hub
            .iter()
            .map(|l| format!("{}/{}", l.scope, l.name))
            .collect();
        let url = format!("{}/exporter/api/delete", self.symphony);
        let options = json!({ "force": force, "idsAreLanes": true }).to_string();
        let req = self
            .with_common_headers(self.agent.post(&url), &url, "write")
            .header("content-type", "application/json")
            .header("delete-options", &options);
        let mut resp = req
            .send_json(&json!({ "laneIds": ids }))
            .context("deleting lanes on bit.cloud")?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            bail!("{}", remote_error("bit.cloud", status, &text));
        }
        let mut end = None;
        for line in std::io::BufRead::lines(std::io::BufReader::new(resp.body_mut().as_reader())) {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else {
                continue;
            };
            if v["end"].as_bool() == Some(true) || !v["data"].is_null() {
                end = Some(v);
            }
        }
        let end = end.ok_or_else(|| {
            anyhow!("bit.cloud didn't answer the lane deletion (no final response line)")
        })?;
        if end["data"]["isError"].as_bool() == Some(true) {
            bail!(
                "bit.cloud didn't delete the lanes: {}",
                end["message"].as_str().unwrap_or("unknown error")
            );
        }
        removed.extend(
            end["data"]["removedLanes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(String::from)),
        );
        Ok(removed)
    }

    /// The directory of a scope-directory remote (`file://` in scope.json).
    pub fn file_remote_dir(&self, scope: &str) -> Option<std::path::PathBuf> {
        self.file_remotes.get(scope).cloned()
    }

    /// Run a scope server action (legacy `bit run-action <name> <remote> <options>`: `api/scope/action`).
    pub fn run_action(&self, scope: &str, name: &str, options: &Value) -> Result<Value> {
        let base = self.scope_url(scope)?;
        self.scope_post(
            &base,
            "action",
            &json!({ "name": name, "options": options }),
        )
    }

    /// POST a JSON body to a scope server route (`action`, …).
    fn scope_post(&self, base: &str, route: &str, json_body: &Value) -> Result<Value> {
        let url = format!("{base}/api/scope/{route}");
        let req = self.with_common_headers(self.agent.post(&url), &url, "write");
        let mut resp = req
            .header("content-type", "application/json")
            .send_json(json_body)
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if status >= 400 {
            return Err(ScopeRefused(remote_error(base, status, &text)).into());
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }
}

/// A scope server answered a request with an error (a merge conflict, a validation failure): its decision, not a
/// failure to reach it - asking again gets the same answer.
#[derive(Debug)]
pub struct ScopeRefused(pub String);

impl std::fmt::Display for ScopeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ScopeRefused {}

/// The connection reset by the other side (it closed with data unread).
fn is_reset(e: &ureq::Error) -> bool {
    matches!(e, ureq::Error::Io(io) if matches!(io.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe))
}

/// The upload's body, read by the HTTP client: `done` once its last byte was read (handed to the connection).
struct SentTracker<'a> {
    body: &'a [u8],
    pos: usize,
    done: &'a std::sync::atomic::AtomicBool,
    /// where it goes (`to bit.cloud`), for the live `uploading <sent> / <total> MB …` line
    label: &'a str,
    /// bytes sent when the line was last updated
    shown: usize,
}

impl Read for SentTracker<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (self.body.len() - self.pos).min(buf.len());
        buf[..n].copy_from_slice(&self.body[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos - self.shown >= 1 << 20 || self.pos == self.body.len() {
            self.shown = self.pos;
            crate::progress::update(format!(
                "uploading {:.1} / {:.1} MB {}",
                self.pos as f64 / 1e6,
                self.body.len() as f64 / 1e6,
                self.label
            ));
        }
        // the last byte handed over (with a content-length the client reads exactly that much, no final 0)
        if self.pos == self.body.len() {
            self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(n)
    }
}

/// An export bit.cloud queued behind another export of the same scope (legacy's ServerIsBusy, after its exporter
/// waited a minute for the scope): its objects are pending on bit.cloud, which completes it once the scope is free -
/// not refused. `current` is the export holding the scope (`<epoch ms>-<random>`).
#[derive(Debug, Clone)]
pub struct ExportQueued {
    pub scope: String,
    pub current: String,
    /// how long bitx waited for the queue to clear, sending the export again (`ExportOptions::busy_wait`), and how
    /// many times it was sent
    pub waited: Option<(Duration, u32)>,
    /// said for a CI job (its advice: re-run the job), not a terminal's user
    pub ci: bool,
    /// what bit.cloud shows once it completed the queued export (`org.s/comp@1.2.3`, or `lane org.s/name`): a CI job
    /// re-run before that would make new versions (their hashes aren't the queued ones') that conflict with it
    pub pending: Vec<String>,
}

/// How long an export may hold a scope before bit.cloud's queue counts as stuck (a normal export takes a minute or
/// two; bit.cloud completes a queued one "in a few minutes").
const QUEUE_STUCK_AFTER: Duration = Duration::from_secs(15 * 60);

impl ExportQueued {
    /// How long the export holding the scope has held it: its id starts with the time it began (ms since the epoch).
    pub fn holding_for(&self) -> Option<Duration> {
        let ms: u64 = self.current.split('-').next()?.parse().ok()?;
        let began = std::time::UNIX_EPOCH + Duration::from_millis(ms);
        std::time::SystemTime::now().duration_since(began).ok()
    }

    /// Whether the export holding the scope has held it so long that bit.cloud's queue looks stuck.
    pub fn stuck(&self) -> bool {
        self.holding_for().is_some_and(|d| d >= QUEUE_STUCK_AFTER)
    }
}

/// `73m`, `2h 05m`, `45s`: a wait or an age in words.
fn rough_duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=89 => format!("{s}s"),
        90..=5399 => format!("{}m", (s + 30) / 60),
        _ => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

impl std::fmt::Display for ExportQueued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (scope, current) = (&self.scope, &self.current);
        let age = self
            .holding_for()
            .map(|d| format!(", started {} ago", rough_duration(d)))
            .unwrap_or_default();
        let waited = self.waited.map(|(d, n)| {
            format!(
                "bitx waited {} for it to clear, sending the export {n} time{}.",
                rough_duration(d),
                if n == 1 { "" } else { "s" }
            )
        });
        if self.ci {
            // (the first line is the pull request's one-line reason: the wait and the advice on the next)
            writeln!(f, "bit.cloud is busy with another export of {scope} (export {current}{age}): this export is queued behind it.")?;
            // (a re-run makes new versions, whose hashes aren't the queued ones': before bit.cloud completed the queued
            // export they'd conflict with it - after, the re-run takes bit.cloud's)
            let shows = match self.pending.len() {
                0 => format!("bit.cloud has completed the queued export to {scope}"),
                n if n <= 4 => format!("bit.cloud shows {}", self.pending.join(", ")),
                n => format!(
                    "bit.cloud shows {} and {} more",
                    self.pending[..3].join(", "),
                    n - 3
                ),
            };
            let rerun = format!("Re-run this job once {shows}: a run before that makes new versions that conflict with the queued ones.");
            let advice = if self.stuck() {
                format!("Export {current} has held {scope} for over 15 minutes: bit.cloud's export queue for {scope} looks stuck, and no export to it completes until it's released. Ask bit.cloud support to release export {current}. {rerun}")
            } else {
                format!("bit.cloud completes a queued export once {scope} is free (usually within minutes). {rerun}")
            };
            write!(
                f,
                "  {}",
                waited
                    .into_iter()
                    .chain([advice])
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        } else {
            writeln!(f, "bit.cloud queued this export: {scope} is busy with export {current}{age}, and bit.cloud will complete yours after it.{}", waited.map(|w| format!(" {w}")).unwrap_or_default())?;
            if self.stuck() {
                write!(f, "  Export {current} has held {scope} for over 15 minutes: bit.cloud's export queue for {scope} looks stuck, and no export to it completes until it's released.\n  Ask bit.cloud support to release export {current}; then `{BIT} export` again (it sends only what bit.cloud doesn't have).")
            } else {
                write!(f, "  Don't export again (it would only join the queue). In a few minutes: on a lane, `{BIT} lane fetch` brings bit.cloud's state here\n  (nothing left to export once it completed); if it still shows as not exported after ~15 minutes, run {BIT} export again or contact support.")
            }
        }
    }
}

impl std::error::Error for ExportQueued {}

/// An export's answer lost after its objects were sent (the connection dropped): bit.cloud may have stored
/// it, or be storing it still - not a failed export.
#[derive(Debug)]
pub struct AnswerLost(pub String);

impl std::fmt::Display for AnswerLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AnswerLost {}

/// The client exports go through: no timeout once connected - an export is never cut off while it uploads or
/// the server stores it (the shared 5-minute cap counted the upload too: 76 MB took 3m42s, then bit.cloud
/// needed more than the 1m20s left to store 3,131 objects - it stored them, bitx had given up). Only
/// connecting is bounded.
fn export_agent() -> crate::platform::HttpAgent {
    crate::platform::http_agent("scope", |c| {
        c.timeout_global(None)
            .timeout_connect(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
    })
}

/// A scope server export (export-scope-components): put (tar of `<hash>` entries) with a clientId, then
/// ExportValidate and ExportPersist (3 tries); a failed put/validate removes the pending dir.
pub fn push_direct(remote: &Remote, base: &str, objects: &[(String, Vec<u8>)]) -> Result<()> {
    push_direct_with(remote, base, objects, &json!({}))
}

/// `push_direct` with more push options on the put (a sign's `{"sign": true}`)
pub fn push_direct_with(
    remote: &Remote,
    base: &str,
    objects: &[(String, Vec<u8>)],
    extra: &Value,
) -> Result<()> {
    let client_id = format!(
        "{}-{:016x}",
        crate::lane::now_ms(),
        (rand_u32() as u64) << 32 | rand_u32() as u64
    );
    let body = object_tar(objects)?;
    let put_url = format!("{base}/api/scope/put");
    let mut options = json!({ "clientId": client_id });
    for (k, v) in extra.as_object().into_iter().flatten() {
        options[k] = v.clone();
    }
    let req = remote
        .with_common_headers(export_agent().post(&put_url), &put_url, "write")
        .header("push-options", &options.to_string());
    let mut resp = req
        .send(&body[..])
        .with_context(|| format!("POST {put_url}"))?;
    if resp.status().as_u16() >= 400 {
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        bail!("{}", remote_error(base, resp.status().as_u16(), &text));
    }
    // like legacy: validate with isResumingExport (always), persist with the clientId alone
    let action = |name: &str| {
        let options = if name == "ExportPersist" {
            json!({ "clientId": client_id })
        } else {
            json!({ "clientId": client_id, "isResumingExport": true })
        };
        remote.scope_post(base, "action", &json!({ "name": name, "options": options }))
    };
    if let Err(e) = action("ExportValidate") {
        let _ = action("RemovePendingDir");
        return Err(e.context("the remote didn't accept the export"));
    }
    let mut last = None;
    for _ in 0..3 {
        match action("ExportPersist") {
            Ok(_) => return Ok(()),
            // the scope refused the export (a merge conflict): final, nothing left pending
            Err(e) if e.downcast_ref::<ScopeRefused>().is_some() => {
                let _ = action("RemovePendingDir");
                return Err(e);
            }
            Err(e) => last = Some(e),
        }
    }
    // pending objects stay on the remote: the export can be resumed with this id
    Err(last
        .unwrap()
        .context(format!("persisting failed (resume id {client_id})")))
}

/// `--resume <id>`: an export the scope server holds as pending under `client_id` (put, then validate or persist
/// failed) - validated and persisted, nothing sent again (legacy's validateRemotes + persistRemotes).
pub fn resume_direct(remote: &Remote, base: &str, client_id: &str) -> Result<()> {
    let action = |name: &str| {
        let options = if name == "ExportPersist" {
            json!({ "clientId": client_id })
        } else {
            json!({ "clientId": client_id, "isResumingExport": true })
        };
        remote.scope_post(base, "action", &json!({ "name": name, "options": options }))
    };
    action("ExportValidate").map_err(|e| {
        e.context(format!(
            "the export {client_id} can't be resumed on {base} (is it still pending there?)"
        ))
    })?;
    let mut last = None;
    for _ in 0..3 {
        match action("ExportPersist") {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last
        .unwrap()
        .context(format!("persisting failed (resume id {client_id})")))
}

/// An uncompressed tar of named entries (the stored, deflated object bytes).
fn object_tar(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes) in entries {
        // like tar-stream's pack (legacy): a plain ustar entry, no content-type on the request
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, &bytes[..])?;
    }
    Ok(builder.into_inner()?)
}

impl Default for Remote {
    fn default() -> Self {
        Self::new()
    }
}

/// A fetched object: the exact on-disk (deflated) bytes plus its decoded header.
pub struct RawFetched {
    pub hash: String,
    pub compressed: Vec<u8>,
    pub object: RawObject,
}

fn parse_object_tar(
    reader: impl Read,
    scope: &str,
    require_framing: bool,
) -> Result<Vec<RawFetched>> {
    let mut archive = tar::Archive::new(reader);
    let mut out = Vec::new();
    let mut started = false;
    let mut ended = false;
    for entry in archive.entries().context("reading fetch response")? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().to_string();
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut buf)?;
        match name.as_str() {
            ".BIT.START" => started = true,
            ".BIT.END" => ended = true,
            ".BIT.ERROR" => bail!(
                "the remote scope {scope} failed: {}",
                String::from_utf8_lossy(&buf)
            ),
            _ => {
                let hash = name.rsplit('/').next().unwrap_or(&name).to_string();
                let object = RawObject::decompress(&buf)
                    .with_context(|| format!("object {hash} from {scope}"))?;
                if object.hash != hash {
                    bail!(
                        "object {hash} from {scope} has a mismatching header hash {}",
                        object.hash
                    );
                }
                out.push(RawFetched {
                    hash,
                    compressed: buf,
                    object,
                });
            }
        }
    }
    if started && !ended {
        bail!("the remote scope {scope} terminated the stream unexpectedly");
    }
    // a response without its start/end markers may have been cut off: not trusted where it's required
    if require_framing && !(started && ended) {
        bail!("the response from {scope} isn't complete (no start/end markers)");
    }
    Ok(out)
}

/// bit.cloud's words for a request it refused for the token: none sent, or one it doesn't accept for the scope.
fn is_auth_refusal(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "logged in",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "invalid token",
        "token is invalid",
        "token has expired",
        "permission denied",
        "access denied",
    ]
    .iter()
    .any(|m| t.contains(m))
}

/// The scopes of an export's `<scope>/<hash>` entries, sorted, each once.
fn entry_scopes(entries: &[(String, Vec<u8>)]) -> Vec<String> {
    let set: std::collections::BTreeSet<String> = entries
        .iter()
        .filter_map(|(k, _)| k.split_once('/').map(|(s, _)| s.to_string()))
        .collect();
    set.into_iter().collect()
}

/// An export bit.cloud refused for the token: what bit.cloud said, which token bitx sent (where it came from - never
/// the token), and the likely fix.
pub fn export_auth_error(said: &str, scopes: &[String]) -> String {
    let scopes = if scopes.is_empty() {
        "the scope".to_string()
    } else {
        scopes.join(", ")
    };
    match GlobalConfig::load().token_with_source() {
        Some((_, source)) => format!(
            "{said}\n  token used: {}\n  likely fix: that token is invalid or expired, or it has no write access to {scopes}: create a bit.cloud access token with write access to {scopes} and set it as {}",
            source.describe(),
            match source {
                TokenSource::Login => crate::cmds!("your login ({BIT} login), or BIT_CLOUD_TOKEN in CI").to_string(),
                TokenSource::BitConfigUserToken => format!("{LEGACY_TOKEN_ENV} (or {TOKEN_ENV})"),
                _ => TOKEN_ENV.to_string(),
            }
        ),
        None => format!("{said}\n  token used: none (no BIT_CLOUD_TOKEN, no BIT_CONFIG_USER_TOKEN, not logged in)\n  likely fix: the token is missing: set BIT_CLOUD_TOKEN to a bit.cloud access token with write access to {scopes} (in CI, a repository secret), or run {BIT} login"),
    }
}

fn remote_error(scope: &str, status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let code = v["code"].as_i64().or_else(|| v["error"]["code"].as_i64());
    let message = v["message"]
        .as_str()
        .or_else(|| v["error"]["message"].as_str())
        .unwrap_or(body);
    match code {
        Some(127) => format!("component not found on {scope}: {message}"),
        Some(128) | Some(130) => {
            format!("permission denied on {scope} (are you logged in? run \"bit login\")")
        }
        Some(129) => format!("remote scope {scope} not found"),
        Some(138) => format!("lane not found on {scope}: {message}"),
        _ if status == 401 || status == 403 => {
            format!("permission denied on {scope} (HTTP {status})")
        }
        _ => format!(
            "{scope} responded with HTTP {status}: {}",
            message.chars().take(300).collect::<String>()
        ),
    }
}

fn rand_u32() -> u32 {
    let b = uuid::Uuid::new_v4();
    u32::from_le_bytes(b.as_bytes()[..4].try_into().unwrap())
}

/// `~/.bitx/scope-urls.json`: scope → { url, at (epoch secs) }.
fn scope_url_cache_path() -> PathBuf {
    crate::platform::home_dir()
        .join(".bitx")
        .join("scope-urls.json")
}

const SCOPE_URL_TTL_SECS: u64 = 24 * 60 * 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A remote that couldn't be reached at all (no DNS, no route, refused, timed out), as opposed to one answering
/// with an error or without what was asked.
#[derive(Debug)]
pub struct Unreachable(pub String);
impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unreachable {}

fn network_error(e: &ureq::Error) -> bool {
    matches!(
        e,
        ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::Io(_)
            | ureq::Error::Timeout(_)
            | ureq::Error::ConnectProxyFailed(_)
    )
}

/// Whether a remote request failed because the remote couldn't be reached (the network, DNS, a timeout) - asking it
/// again soon would fail the same way - rather than because of what it answered (an error, a "not found").
pub fn is_unreachable(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<Unreachable>().is_some()
            || c.downcast_ref::<HostUnreachable>().is_some()
            || c.downcast_ref::<ureq::Error>().is_some_and(network_error)
            || c.downcast_ref::<std::io::Error>().is_some()
    })
}

/// A host that couldn't be connected to at all (no DNS, no route, refused, the connection timed out): `host` names it
/// (`lookup:<host>` for bit.cloud's scope lookup).
#[derive(Debug)]
pub struct HostUnreachable {
    pub host: String,
    pub msg: String,
}
impl std::fmt::Display for HostUnreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for HostUnreachable {}

/// Connecting failed - the name didn't resolve, no route, refused, or the connection (not an answer) timed out - as
/// opposed to a slow or broken answer, or a local I/O error.
fn connect_failure(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::*;
    match e {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
        ureq::Error::Timeout(t) => matches!(t, ureq::Timeout::Resolve | ureq::Timeout::Connect),
        ureq::Error::Io(io) => matches!(
            io.kind(),
            ConnectionRefused
                | HostUnreachable
                | NetworkUnreachable
                | AddrNotAvailable
                | NetworkDown
        ),
        _ => false,
    }
}

/// A connection the network refused outright - the name doesn't resolve, no route, refused, or not permitted (a
/// firewall, a sandbox): tried again a second later, it's refused the same way. A timeout (a dropped packet, a slow
/// host) or an error answer (a 5xx) isn't one: those are retried.
fn refused_outright(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::*;
    match e {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(io) => matches!(
            io.kind(),
            ConnectionRefused
                | HostUnreachable
                | NetworkUnreachable
                | AddrNotAvailable
                | NetworkDown
                | PermissionDenied
        ),
        _ => false,
    }
}

/// bit.cloud lookup hosts (`lookup:<host>`) that refused a connection in this process, with how: a scope lookup
/// through one fails at once - an offline or firewalled machine pays one refused connection per command, not three
/// tries per scope. For [`DOWN_LOOKUP_TTL`] only: a long-running process (`start`, an IDE's) tries the host again
/// after it, as after a laptop's sleep or a VPN reconnect; an answer from the host clears it at once.
static DOWN_LOOKUPS: Mutex<Option<HashMap<String, DownLookup>>> = Mutex::new(None);

#[derive(Clone)]
struct DownLookup {
    /// the refused connection's error
    cause: String,
    /// connecting failed (no DNS, no route, refused), as opposed to a refusal by the machine (not permitted)
    connect: bool,
    /// when the connection was refused
    since: std::time::Instant,
}

/// A down lookup host's cause when it answered, never usably (5xx, garbled), rather than refused the connection.
const NO_ANSWER: &str = "no usable answer: ";

/// How long a refused lookup host counts as down: a one-shot command's lookups all fall inside it.
const DOWN_LOOKUP_TTL: Duration = Duration::from_secs(45);

impl DownLookup {
    /// The error a lookup of `scope` through the down host fails with: the same as the refused one's.
    fn error(&self, scope: &str, lookup: &str) -> anyhow::Error {
        let host = lookup.strip_prefix("lookup:").unwrap_or(lookup);
        let msg = match self.cause.strip_prefix(NO_ANSWER) {
            // (it answered, never usably: not the network)
            Some(why) => format!("resolving scope \"{scope}\": couldn't get an answer from bit.cloud ({host}) - {why}; try again"),
            None => format!("resolving scope \"{scope}\": couldn't reach bit.cloud ({host}) - check the network connection ({})", self.cause),
        };
        // (connecting failed - no DNS, no route, refused: the lookup host itself is down, said so)
        if self.connect {
            return anyhow::Error::new(HostUnreachable {
                host: lookup.to_string(),
                msg,
            });
        }
        anyhow::Error::new(Unreachable(msg))
    }
}

/// The lookup host's refusal, while it still counts (an expired one is dropped: the host is tried again).
fn down_lookup(lookup: &str) -> Option<DownLookup> {
    let mut g = DOWN_LOOKUPS.lock().unwrap();
    let d = g.as_mut()?;
    match d.get(lookup) {
        Some(down) if down.since.elapsed() < DOWN_LOOKUP_TTL => Some(down.clone()),
        Some(_) => {
            d.remove(lookup);
            None
        }
        None => None,
    }
}

fn clear_down_lookup(lookup: &str) {
    if let Some(d) = DOWN_LOOKUPS.lock().unwrap().as_mut() {
        d.remove(lookup);
    }
}

/// How many times a scope lookup is asked when bit.cloud's answer isn't one (a 5xx, a garbled body, no scope).
const LOOKUP_TRIES: u32 = 5;
/// How many answers without the scope make it "not found" (bit.cloud under load answers so for a moment): asked once
/// more, half a second later - a scope that really isn't there costs that much.
const LOOKUP_NO_SCOPE_TRIES: u32 = 2;

/// The first wait before a lookup is asked again (doubled after each): 0.5s, else `BITX_LOOKUP_RETRY_MS` (tests).
fn lookup_retry_wait() -> Duration {
    Duration::from_millis(
        std::env::var("BITX_LOOKUP_RETRY_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(500),
    )
}

/// What bit.cloud's answer to a scope lookup (`getScope`) says.
#[derive(Debug, PartialEq)]
enum LookupAnswer {
    /// the scope's URL
    Url(String),
    /// an error bit.cloud gave: its message (access denied, not found) - asking again says the same
    Error(String),
    /// a 200 with no scope in it: "not found" when it says so every time, else a moment's glitch
    NoScope,
    /// not an answer: a 5xx, a 408/429, an empty or garbled body (why) - asked again
    Transient(String),
}

fn lookup_answer(status: u16, text: &str) -> LookupAnswer {
    let v: Option<Value> = serde_json::from_str(text).ok();
    if status >= 500 || status == 408 || status == 429 {
        return LookupAnswer::Transient(format!("HTTP {status}"));
    }
    let Some(v) = v.filter(Value::is_object) else {
        let why = if text.trim().is_empty() {
            "an empty answer".to_string()
        } else {
            "an answer that isn't JSON".to_string()
        };
        // (a 4xx with a body that isn't GraphQL's: an answer, said with its status)
        if status >= 400 {
            return LookupAnswer::Error(format!("HTTP {status}"));
        }
        return LookupAnswer::Transient(why);
    };
    if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        return LookupAnswer::Error(
            errs[0]["message"]
                .as_str()
                .unwrap_or("unknown error")
                .to_string(),
        );
    }
    if status >= 400 {
        return LookupAnswer::Error(format!("HTTP {status}"));
    }
    if v.get("data").is_none_or(|d| !d.is_object()) {
        return LookupAnswer::Transient("an answer without data".into());
    }
    match v["data"]["getScope"]["apis"]["url"].as_str() {
        Some(u) if !u.is_empty() => LookupAnswer::Url(u.to_string()),
        _ => LookupAnswer::NoScope,
    }
}

/// The host part of a URL (`https://host:port/path` → `host:port`).
fn url_host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

impl Remote {
    /// The host `scope`'s requests go to as far as known without asking anything (a scope server the workspace
    /// names, a URL looked up before) - else bit.cloud's lookup host (`lookup:<host>`), which a request asks first.
    /// None: a scope directory (never a host).
    pub fn endpoint_of(&self, scope: &str) -> Option<String> {
        if self.file_remotes.contains_key(scope) {
            return None;
        }
        if let Some(u) = self
            .http_remotes
            .get(scope)
            .cloned()
            .or_else(|| self.scope_urls.lock().unwrap().get(scope).cloned())
            .or_else(|| disk_scope_url(scope))
        {
            return Some(url_host(&u));
        }
        Some(format!("lookup:{}", url_host(&self.symphony)))
    }

    /// When `e` (a request to `scope`) failed connecting to a host, that host ([`Remote::endpoint_of`]'s form): its
    /// other requests would fail the same way. None: anything else - a slow or broken answer, a refusal, a local error
    /// - which is that request's alone.
    pub fn unreachable_host(&self, scope: &str, e: &anyhow::Error) -> Option<String> {
        if let Some(h) = e.chain().find_map(|c| c.downcast_ref::<HostUnreachable>()) {
            return Some(h.host.clone());
        }
        if e.chain()
            .any(|c| c.downcast_ref::<ureq::Error>().is_some_and(connect_failure))
        {
            return self.endpoint_of(scope);
        }
        None
    }
}

/// An importer answer missing something asked for (not a broken answer)
#[derive(Debug)]
struct ImporterGap(String);
impl std::fmt::Display for ImporterGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ImporterGap {}

/// What an importer response must satisfy to be used: every content-addressed object matches its content
/// (file sources, components, histories…), and every object or component asked for is there. Anything else
/// drops the whole response (the scope is asked instead).
fn check_importer_response(out: &[RawFetched], ids: &[String], options: &Value) -> Result<()> {
    check_integrity(out)?;
    check_complete(out, ids, options)
}

/// Every content-addressed object matches its content: a mismatch is a broken answer (the importer goes)
pub(crate) fn check_integrity(out: &[RawFetched]) -> Result<()> {
    for f in out {
        let expected = match f.object.kind {
            crate::object::ObjectType::Source => Some(crate::hash::sha1_hex(&f.object.body)),
            k => serde_json::from_slice::<Value>(&f.object.body)
                .ok()
                .and_then(|v| crate::verify::content_hash(k, &v)),
        };
        if let Some(e) = expected.filter(|e| *e != f.hash) {
            bail!("object {} doesn't match its content ({e})", f.hash);
        }
    }
    Ok(())
}

/// Every object and component asked for is there. The scope leaves out the same ones when they don't exist
/// (a component only on a lane): a gap is re-asked from the scope for that request, the importer stays
fn check_complete(out: &[RawFetched], ids: &[String], options: &Value) -> Result<()> {
    let got: std::collections::HashSet<&str> = out.iter().map(|f| f.hash.as_str()).collect();
    // every version arrives with what it references: its files' contents, its flattened edges and dependency
    // graph (and its build artifacts when they were asked for) - else a later snap or checkout misses objects
    // (an "object" fetch asks for exactly those objects: both the scope and the importer send just them)
    let with_artifacts = options["includeArtifacts"] == true;
    let whole_components = options["type"] == "component";
    for f in out
        .iter()
        .filter(|f| whole_components && f.object.kind == crate::object::ObjectType::Version)
    {
        let Ok(v) = serde_json::from_slice::<Value>(&f.object.body) else {
            continue;
        };
        let mut refs: Vec<&str> = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["file"].as_str())
            .collect();
        refs.extend(
            ["flattenedEdgesRef", "dependenciesGraphRef"]
                .iter()
                .filter_map(|k| v[*k].as_str()),
        );
        if with_artifacts {
            for e in v["extensions"].as_array().into_iter().flatten() {
                for a in e["data"]["artifacts"].as_array().into_iter().flatten() {
                    refs.extend(
                        a["files"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|x| x["file"].as_str()),
                    );
                }
            }
        }
        if let Some(missing) = refs.into_iter().find(|r| !got.contains(r)) {
            bail!("version {} arrived without its object {missing}", f.hash);
        }
    }
    match options["type"].as_str() {
        Some("object") => {
            if let Some(missing) = ids.iter().find(|h| !got.contains(h.as_str())) {
                bail!("object {missing} was asked for but not sent");
            }
        }
        Some("component") => {
            for id in ids {
                let (bare, version) = id
                    .split_once('@')
                    .map_or((id.as_str(), None), |(b, v)| (b, Some(v)));
                let hash = crate::hash::sha1_hex(bare.as_bytes());
                let Some(comp) = out.iter().find(|f| f.hash == hash) else {
                    bail!("component {bare} was asked for but not sent")
                };
                // the version asked for (else the head its Component names) arrives too: the importer has sent an
                // older version along with a Component whose head is the newer one
                let Ok(c) = serde_json::from_slice::<Value>(&comp.object.body) else {
                    continue;
                };
                let want = match version {
                    Some(v) if v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
                        Some(v.to_string())
                    }
                    Some(v) => c["versions"][v].as_str().map(String::from),
                    None => c["head"].as_str().map(String::from),
                };
                if let Some(missing) = want.filter(|h| !got.contains(h.as_str())) {
                    bail!("component {id} arrived without its version {missing}");
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// BITX_IMPORTER=shadow: the importer's answer against the scope's, object by object (content, not the
/// compressed bytes), differences appended to ~/.bitx/logs/importer-shadow.log
fn shadow_compare(
    scope: &str,
    ids: &[String],
    options: &Value,
    importer: &Result<Vec<RawFetched>>,
    direct: &Result<Vec<RawFetched>>,
) {
    use std::collections::BTreeMap;
    let line = match (importer, direct) {
        (Ok(ra), Ok(rb)) => {
            // ScopeMeta: the importer leaves it out of component answers (bitx adds it)
            let map =
                |v: &Vec<RawFetched>| -> BTreeMap<String, (crate::object::ObjectType, Vec<u8>)> {
                    v.iter()
                        .filter(|f| f.object.kind != crate::object::ObjectType::ScopeMeta)
                        .map(|f| (f.hash.clone(), (f.object.kind, f.object.body.clone())))
                        .collect()
                };
            let (a, b) = (map(ra), map(rb));
            // the checks bitx applies to importer answers: the scope's answer through the same ones, to tell an
            // importer gap from something neither has (a component that isn't on main)
            let checks = match (
                check_importer_response(ra, ids, options),
                check_importer_response(rb, ids, options),
            ) {
                (Ok(()), _) => String::new(),
                (Err(e), Ok(())) => format!(" check-fails-only-importer=({e:#})"),
                (Err(e), Err(_)) => format!(" check-fails-both=({e:#})"),
            };
            let only_importer: Vec<&String> = a.keys().filter(|k| !b.contains_key(*k)).collect();
            let only_scope: Vec<&String> = b.keys().filter(|k| !a.contains_key(*k)).collect();
            let differ: Vec<&String> = a
                .iter()
                .filter(|(k, v)| b.get(*k).is_some_and(|w| w != *v))
                .map(|(k, _)| k)
                .collect();
            if only_importer.is_empty() && only_scope.is_empty() && differ.is_empty() {
                format!(
                    "same {scope} {} {} objects{checks}",
                    options["type"].as_str().unwrap_or("?"),
                    b.len()
                )
            } else {
                format!("DIFFER {scope} {} ids={:?} only-importer={only_importer:?} only-scope={only_scope:?} different-content={differ:?}{checks}", options["type"].as_str().unwrap_or("?"), ids)
            }
        }
        (Err(e), Ok(b)) => format!(
            "IMPORTER-FAILED {scope} {} ({} objects from the scope): {e:#}",
            options["type"].as_str().unwrap_or("?"),
            b.len()
        ),
        (Ok(_), Err(e)) => format!(
            "SCOPE-FAILED {scope} {} (the importer answered): {e:#}",
            options["type"].as_str().unwrap_or("?")
        ),
        (Err(a), Err(b)) => format!("BOTH-FAILED {scope}: importer {a:#} / scope {b:#}"),
    };
    let path = crate::platform::bitx_dir()
        .join("logs")
        .join("importer-shadow.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = f.write_all(format!("{} {line}\n", now_secs()).as_bytes());
    }
}

/// A `ScopeDescriptor`'s `{ displayName description visibility }`
fn scope_settings_of(s: &Value) -> crate::scope_update::Settings {
    crate::scope_update::Settings {
        display_name: s["displayName"].as_str().map(str::to_string),
        description: s["description"].as_str().map(str::to_string),
        public: s["visibility"].as_bool(),
    }
}

/// A GraphQL validation error saying the server's schema lacks an operation or its input type (`Cannot query field
/// "provisionScope" on type "Mutation"`, `Unknown type "ProvisionScopeInput"`): an older bit.cloud, not a refusal.
fn unknown_operation(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("cannot query field")
        || m.contains("unknown type")
        || m.contains("unknown field")
        || m.contains("unknown argument")
}

/// The importer is opt-in: BITX_IMPORTER=1, `bitx.importer: true` in the config (BIT_CONFIG_BITX_IMPORTER), or
/// legacy's feature toggle (`features` with cloud-importer / cloud-importer-v2)
fn importer_enabled(cfg: &GlobalConfig) -> bool {
    let on = |v: &str| {
        matches!(
            v.trim().to_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    };
    if let Ok(v) = std::env::var("BITX_IMPORTER") {
        return on(&v);
    }
    if let Some(v) = cfg.get("bitx.importer") {
        return on(&v);
    }
    cfg.get("features").is_some_and(|f| {
        f.split(',')
            .any(|x| matches!(x.trim(), "cloud-importer" | "cloud-importer-v2"))
    })
}

fn disk_scope_url(scope: &str) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(scope_url_cache_path()).ok()?).ok()?;
    let e = &v[scope];
    let fresh = now_secs().saturating_sub(e["at"].as_u64()?) < SCOPE_URL_TTL_SECS;
    fresh.then(|| e["url"].as_str().map(String::from)).flatten()
}

fn save_scope_url(scope: &str, url: Option<&str>) {
    // (unit tests never touch the user's cache)
    if cfg!(test) {
        return;
    }
    let path = scope_url_cache_path();
    let mut v: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({}));
    let Some(obj) = v.as_object_mut() else { return };
    match url {
        Some(u) => {
            obj.insert(scope.to_string(), json!({ "url": u, "at": now_secs() }));
        }
        None => {
            obj.shift_remove(scope);
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // best effort: a cache
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod push_options_tests {
    /// legacy's exportOrigin: Ripple's update-dependencies and tag-from-scope exports say so to bit.cloud
    #[test]
    fn the_export_origin_is_sent() {
        assert_eq!(super::push_options_header(None), r#"{"origin":"export"}"#);
        assert_eq!(
            super::push_options_header_from("update-dependencies", None),
            r#"{"origin":"update-dependencies"}"#
        );
        assert_eq!(
            super::push_options_header_from("tag", None),
            r#"{"origin":"tag"}"#
        );
    }
}

#[cfg(test)]
mod provision_tests {
    #[test]
    fn an_older_schema_reads_as_unknown_not_as_a_refusal() {
        assert!(super::unknown_operation(
            "Cannot query field \"provisionScope\" on type \"Mutation\"."
        ));
        assert!(super::unknown_operation(
            "Unknown type \"ProvisionScopeInput\"."
        ));
        assert!(!super::unknown_operation(
            "Only admin users are allowed to create scopes."
        ));
    }
}

#[cfg(test)]
mod push_retry_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    fn remote_at(symphony: String) -> Remote {
        Remote {
            agent: crate::platform::http_agent("scope", |c| c),
            token: None,
            symphony,
            scope_urls: Mutex::new(HashMap::new()),
            importer: None,
            importer_shadow: false,
            importer_down: std::sync::atomic::AtomicBool::new(false),
            importer_gaps: Mutex::new(Default::default()),
            absent_objects: Mutex::new(Default::default()),
            file_remotes: HashMap::new(),
            http_remotes: HashMap::new(),
            hedge_after: Duration::from_secs(5),
            quick: false,
        }
    }

    /// A quick refresh that can't connect to a scope's own host (each bit.cloud scope has one) names that host -
    /// not bit.cloud's lookup - even though the scope's cached URL is forgotten: the other scopes' lookups go on.
    #[test]
    fn a_dead_scope_host_is_named_not_the_lookup() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let mut r = remote_at("http://127.0.0.1:1".into());
        r.quick = true;
        r.scope_urls
            .lock()
            .unwrap()
            .insert("org.dead".into(), format!("http://127.0.0.1:{port}"));
        let Err(e) = r.fetch_direct(
            "org.dead",
            &["org.dead/comp".into()],
            json!({ "type": "component" }),
        ) else {
            panic!("a dead host answered")
        };
        assert_eq!(
            r.unreachable_host("org.dead", &e).as_deref(),
            Some(format!("127.0.0.1:{port}").as_str()),
            "{e:#}"
        );
        // (its URL forgotten: the next command looks it up again)
        assert!(r.scope_urls.lock().unwrap().get("org.dead").is_none());
        // another, uncached scope still goes to the lookup, which isn't down
        assert_eq!(
            r.endpoint_of("org.other").as_deref(),
            Some("lookup:127.0.0.1:1")
        );
    }

    /// A lookup host that refuses the connection isn't tried three times (with a second and a half of waits), and the
    /// other scopes' lookups in the same process fail at once, with the same kind of error.
    #[test]
    fn a_refused_lookup_host_fails_once_for_every_scope() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let r = remote_at(format!("http://127.0.0.1:{port}"));
        let t = std::time::Instant::now();
        let Err(first) = r.scope_url("org.one") else {
            panic!("a closed port answered")
        };
        // (Windows takes ~2s to give up on one refused connection: it sends the SYN again twice)
        let limit = if cfg!(windows) { 3500 } else { 1000 };
        assert!(
            t.elapsed() < Duration::from_millis(limit),
            "retried: {:?}",
            t.elapsed()
        );
        let lookup = format!("lookup:127.0.0.1:{port}");
        assert_eq!(
            r.unreachable_host("org.one", &first).as_deref(),
            Some(lookup.as_str()),
            "{first:#}"
        );
        // another scope, another Remote of the same command: no connection tried, the same answer
        let t = std::time::Instant::now();
        let Err(second) = remote_at(format!("http://127.0.0.1:{port}")).scope_url("org.two") else {
            panic!("a down lookup answered")
        };
        assert!(
            t.elapsed() < Duration::from_millis(100),
            "{:?}",
            t.elapsed()
        );
        assert!(is_unreachable(&second), "{second:#}");
        assert_eq!(
            r.unreachable_host("org.two", &second).as_deref(),
            Some(lookup.as_str())
        );
        assert!(
            format!("{second:#}").contains("resolving scope \"org.two\": couldn't reach bit.cloud"),
            "{second:#}"
        );
    }

    /// A refused lookup host counts as down for a while only: a long-running process tries it again after that, and
    /// an answer from it clears the mark at once.
    #[test]
    fn a_down_lookup_host_is_tried_again_after_a_while_or_once_it_answers() {
        let mark = |host: &str, ago: Duration| {
            let down = DownLookup {
                cause: "io: Connection refused".into(),
                connect: true,
                since: std::time::Instant::now() - ago,
            };
            DOWN_LOOKUPS
                .lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(host.into(), down);
        };
        mark("lookup:recent.test", Duration::from_secs(1));
        assert!(down_lookup("lookup:recent.test").is_some());
        mark(
            "lookup:stale.test",
            DOWN_LOOKUP_TTL + Duration::from_secs(1),
        );
        assert!(
            down_lookup("lookup:stale.test").is_none(),
            "an expired mark still counts"
        );
        assert!(
            DOWN_LOOKUPS
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .get("lookup:stale.test")
                .is_none(),
            "an expired mark stays"
        );
        clear_down_lookup("lookup:recent.test");
        assert!(down_lookup("lookup:recent.test").is_none());
        // a host answering a lookup clears its mark: an HTTP server standing in for bit.cloud's lookup (its answer an
        // error, so no scope URL is cached on disk)
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let lookup = format!("lookup:127.0.0.1:{port}");
        mark(&lookup, Duration::from_secs(1));
        let e = remote_at(format!("http://127.0.0.1:{port}"))
            .scope_url("org.any")
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("couldn't reach bit.cloud"),
            "a down host was asked: {e:#}"
        );
        let t = std::thread::spawn(move || {
            let body = r#"{"errors":[{"message":"no such scope"}]}"#;
            let (mut s, _) = server.accept().unwrap();
            answer(&mut s, &format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len()));
        });
        mark(&lookup, DOWN_LOOKUP_TTL + Duration::from_secs(1));
        let e = remote_at(format!("http://127.0.0.1:{port}"))
            .scope_url("org.any")
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("no such scope"),
            "the host wasn't asked again: {e:#}"
        );
        t.join().unwrap();
        mark(&lookup, Duration::ZERO);
        clear_down_lookup(&lookup);
        assert!(down_lookup(&lookup).is_none());
    }

    /// A timeout isn't a refusal: it may be one dropped packet, and is retried.
    #[test]
    fn only_a_refused_connection_is_not_retried() {
        let refused = ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused",
        ));
        let denied = ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Operation not permitted",
        ));
        assert!(
            refused_outright(&refused)
                && refused_outright(&denied)
                && refused_outright(&ureq::Error::HostNotFound)
        );
        assert!(!refused_outright(&ureq::Error::Timeout(
            ureq::Timeout::Connect
        )));
        assert!(!refused_outright(&ureq::Error::Timeout(
            ureq::Timeout::Global
        )));
        assert!(!refused_outright(&ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset"
        ))));
    }

    /// reads one request (headers + content-length body) and answers it
    fn answer(stream: &mut std::net::TcpStream, response: &str) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap();
            }
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        let mut body = vec![0; len];
        std::io::Read::read_exact(&mut reader, &mut body).unwrap();
        stream.write_all(response.as_bytes()).unwrap();
        stream.flush().unwrap();
    }

    /// A remote that can't be reached (nothing listening: no connection) is told from one that answers with an error:
    /// asking the first again in the same command would fail the same way.
    #[test]
    fn an_unreachable_remote_is_told_from_one_that_answers() {
        let scope = format!("acme.unreachable-{}", rand_u32());
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let e = remote_at(format!("http://{closed}"))
            .scope_url(&scope)
            .unwrap_err();
        assert!(is_unreachable(&e), "{e:#}");
        assert!(
            e.to_string().starts_with(&format!(
                "resolving scope \"{scope}\": couldn't reach bit.cloud (127.0.0.1:"
            )),
            "{e}"
        );
        // bit.cloud answering that the scope isn't there: reachable
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let body = r#"{"errors":[{"message":"scope not found"}]}"#;
            answer(&mut s, &format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()));
        });
        let e = remote_at(format!("http://{addr}"))
            .scope_url(&scope)
            .unwrap_err();
        assert!(!is_unreachable(&e), "{e:#}");
        server.join().unwrap();
        assert!(!is_unreachable(&anyhow!(
            "fetching from {scope}: 404 not found"
        )));
    }

    #[test]
    fn a_timed_out_upload_is_sent_again() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            answer(
                &mut s,
                "HTTP/1.1 408 Request Timeout\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
            drop(s);
            let (mut s, _) = listener.accept().unwrap();
            let end = r#"{"end":true,"message":"all objects were persisted successfully!","data":{"successIds":["s/a@1"],"failedScopes":[]}}"#;
            let body = format!("{end}\n");
            answer(
                &mut s,
                &format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                ),
            );
        });
        let remote = remote_at(format!("http://{addr}"));
        let data = remote
            .push_hub(&[("s/abc".into(), b"obj".to_vec())], None)
            .unwrap();
        assert_eq!(data["successIds"][0], "s/a@1");
        server.join().unwrap();
    }

    #[test]
    fn an_export_refused_for_the_token_says_which_token_and_the_fix() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // bit.cloud's exporter refusing an upload without a (valid) token
            let end = r#"{"end":true,"message":"please make sure that your logged in to bit.cloud","data":{"isError":true,"successIds":[],"failedScopes":["org.s"],"errors":[]}}"#;
            let body = format!("{end}\n");
            answer(
                &mut s,
                &format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                ),
            );
        });
        let remote = remote_at(format!("http://{addr}"));
        let err = remote
            .push_hub(&[("org.s/abc".into(), b"obj".to_vec())], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("bit.cloud refused the export: \"please make sure that your logged in to bit.cloud\""), "{err}");
        assert!(
            err.contains("token used: ") && err.contains("write access to org.s"),
            "{err}"
        );
        server.join().unwrap();
    }

    #[test]
    fn a_failed_scope_says_why() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // bit.cloud's exporter: the closing message as always, the scope's error in a map by scope
            let end = r#"{"end":true,"message":"all objects were persisted successfully!","data":{"successIds":[],"failedScopes":["org.s"],"errors":{"org.s":"unable to save Version object: the policy version is not a valid semver"}}}"#;
            let body = format!("{end}\n");
            answer(
                &mut s,
                &format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                ),
            );
        });
        let remote = remote_at(format!("http://{addr}"));
        let err = remote
            .push_hub(&[("org.s/abc".into(), b"obj".to_vec())], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("failed scopes: org.s") && err.contains("org.s: unable to save Version object: the policy version is not a valid semver"), "{err}");
        server.join().unwrap();
    }

    /// A lookup server on 127.0.0.1 answering each request with the next raw reply (then the last one again);
    /// counts the requests.
    fn lookup_server(replies: Vec<String>) -> (String, std::sync::Arc<Mutex<usize>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let count = std::sync::Arc::new(Mutex::new(0usize));
        let seen = count.clone();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let n = {
                    let mut c = seen.lock().unwrap();
                    *c += 1;
                    *c
                };
                answer(&mut s, &replies[(n - 1).min(replies.len() - 1)]);
            }
        });
        (format!("http://{addr}"), count)
    }

    fn http(status: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    /// (as `Remote::new`'s agent: an error status is an answer, not a transport error)
    fn lookup_remote(url: String) -> Remote {
        let mut r = remote_at(url);
        r.agent = crate::platform::http_agent("scope", |c| c.http_status_as_error(false));
        r
    }

    /// bit.cloud's lookup glitching for a moment - a 502, an empty body, garbled JSON, a 200 without the scope - is
    /// asked again until it answers with the scope.
    #[test]
    fn a_glitching_scope_lookup_is_asked_again() {
        std::env::set_var("BITX_LOOKUP_RETRY_MS", "1");
        let scope = format!("acme.glitch-{}", rand_u32());
        let found = http(
            "200 OK",
            r#"{"data":{"getScope":{"isLegacy":false,"apis":{"url":"https://scope.test"}}}}"#,
        );
        let (url, count) = lookup_server(vec![
            http("502 Bad Gateway", "<html>bad gateway</html>"),
            http("200 OK", ""),
            http("200 OK", "{\"da"),
            http("200 OK", r#"{"data":{"getScope":null}}"#),
            found,
        ]);
        assert_eq!(
            lookup_remote(url).scope_url(&scope).unwrap(),
            "https://scope.test"
        );
        assert_eq!(*count.lock().unwrap(), 5);
    }

    /// "Not found" only when bit.cloud says so: in an error at once, or with no scope on every try. Answers that
    /// aren't one, on every try: bit.cloud couldn't be asked - never "not found".
    #[test]
    fn a_scope_is_not_found_only_when_bit_cloud_says_so() {
        std::env::set_var("BITX_LOOKUP_RETRY_MS", "1");
        let scope = format!("acme.missing-{}", rand_u32());
        let (url, count) = lookup_server(vec![http("200 OK", r#"{"data":{"getScope":null}}"#)]);
        let e = lookup_remote(url).scope_url(&scope).unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("scope \"{scope}\" was not found on bit.cloud")
        );
        assert!(!is_unreachable(&e));
        assert_eq!(*count.lock().unwrap(), LOOKUP_NO_SCOPE_TRIES as usize);
        let (url, count) = lookup_server(vec![http(
            "200 OK",
            r#"{"errors":[{"message":"scope not found"}]}"#,
        )]);
        let e = lookup_remote(url).scope_url(&scope).unwrap_err();
        assert!(e.to_string().contains("scope not found"), "{e:#}");
        assert_eq!(*count.lock().unwrap(), 1);
        let (url, count) = lookup_server(vec![http("503 Service Unavailable", "busy")]);
        let e = lookup_remote(url.clone()).scope_url(&scope).unwrap_err();
        let msg = format!("{e:#}");
        assert!(
            msg.contains("couldn't get an answer from bit.cloud")
                && msg.contains("HTTP 503")
                && !msg.contains("not found"),
            "{msg}"
        );
        assert!(is_unreachable(&e), "{msg}");
        assert_eq!(*count.lock().unwrap(), LOOKUP_TRIES as usize);
        // (exhausted: the host counts as down, as a refused one does - the next scope's lookup fails at once)
        assert!(down_lookup(&format!("lookup:{}", url_host(&url))).is_some());
        let t = std::time::Instant::now();
        let e = lookup_remote(url.clone())
            .scope_url(&format!("{scope}-other"))
            .unwrap_err();
        assert!(
            t.elapsed() < Duration::from_millis(100),
            "{:?}",
            t.elapsed()
        );
        let msg = format!("{e:#}");
        assert!(
            msg.contains("couldn't get an answer from bit.cloud")
                && msg.contains("HTTP 503")
                && !msg.contains("network")
                && is_unreachable(&e),
            "{msg}"
        );
        assert_eq!(
            *count.lock().unwrap(),
            LOOKUP_TRIES as usize,
            "the down host was asked again"
        );
    }

    #[test]
    fn lookup_answers() {
        assert_eq!(
            lookup_answer(200, r#"{"data":{"getScope":{"apis":{"url":"u"}}}}"#),
            LookupAnswer::Url("u".into())
        );
        assert_eq!(
            lookup_answer(200, r#"{"data":{"getScope":null}}"#),
            LookupAnswer::NoScope
        );
        assert_eq!(
            lookup_answer(200, r#"{"data":{"getScope":{"apis":null}}}"#),
            LookupAnswer::NoScope
        );
        assert_eq!(
            lookup_answer(200, r#"{"errors":[{"message":"access denied"}]}"#),
            LookupAnswer::Error("access denied".into())
        );
        assert!(matches!(lookup_answer(200, ""), LookupAnswer::Transient(_)));
        assert!(matches!(
            lookup_answer(200, "<html>"),
            LookupAnswer::Transient(_)
        ));
        assert!(matches!(
            lookup_answer(200, "{}"),
            LookupAnswer::Transient(_)
        ));
        assert!(matches!(
            lookup_answer(502, r#"{"errors":[{"message":"bad gateway"}]}"#),
            LookupAnswer::Transient(_)
        ));
        assert!(matches!(lookup_answer(429, ""), LookupAnswer::Transient(_)));
        assert_eq!(
            lookup_answer(401, "nope"),
            LookupAnswer::Error("HTTP 401".into())
        );
    }

    /// A queued export says how long the export holding the scope has held it, and - for a CI job or a terminal -
    /// what to do: wait, or (held over 15 minutes) ask support to release it.
    #[test]
    fn a_queued_export_says_how_long_the_scope_is_held_and_what_to_do() {
        let id = |ago: u64| {
            format!(
                "{}-1",
                (std::time::SystemTime::now() - Duration::from_secs(ago))
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis()
            )
        };
        let q = |ago: u64, ci: bool| ExportQueued {
            scope: "org.s".into(),
            current: id(ago),
            waited: ci.then_some((Duration::from_secs(300), 4)),
            ci,
            pending: vec!["org.s/a@1.0.1".into()],
        };
        assert!(q(60, false)
            .holding_for()
            .is_some_and(|d| d >= Duration::from_secs(60) && d < Duration::from_secs(70)));
        assert!(!q(60, false).stuck() && q(20 * 60, false).stuck());
        assert!(ExportQueued {
            current: "another export".into(),
            ..q(0, false)
        }
        .holding_for()
        .is_none());
        let t = q(60, false).to_string();
        assert!(
            t.starts_with("bit.cloud queued this export: org.s is busy with export ")
                && t.contains("started 60s ago")
                && t.contains("Don't export again"),
            "{t}"
        );
        let t = q(73 * 60, false).to_string();
        assert!(
            t.contains("started 73m ago")
                && t.contains("looks stuck")
                && t.contains("Ask bit.cloud support to release export"),
            "{t}"
        );
        let t = q(60, true).to_string();
        assert!(t.starts_with("bit.cloud is busy with another export of org.s (export ") && t.contains("bitx waited 5m for it to clear, sending the export 4 times") && t.contains("Re-run this job once bit.cloud shows org.s/a@1.0.1: a run before that makes new versions that conflict with the queued ones."), "{t}");
        assert!(!t.contains("lane fetch"), "{t}");
        let t = q(3 * 3600, true).to_string();
        assert!(
            t.contains("started 3h 00m ago")
                && t.contains("Ask bit.cloud support to release export")
                && t.contains("Re-run this job once bit.cloud shows org.s/a@1.0.1"),
            "{t}"
        );
        let many = ExportQueued {
            pending: (1..=6).map(|i| format!("org.s/c{i}@1.0.0")).collect(),
            ..q(60, true)
        }
        .to_string();
        assert!(
            many.contains(
                "bit.cloud shows org.s/c1@1.0.0, org.s/c2@1.0.0, org.s/c3@1.0.0 and 3 more"
            ),
            "{many}"
        );
        assert_eq!(rough_duration(Duration::from_secs(45)), "45s");
        assert_eq!(rough_duration(Duration::from_secs(300)), "5m");
        assert_eq!(
            rough_duration(Duration::from_secs(2 * 3600 + 5 * 60)),
            "2h 05m"
        );
    }
}
