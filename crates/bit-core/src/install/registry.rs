//! npm registries: which registry serves a package (from .npmrc), auth, and tarball download into a
//! content-addressed store verified by the lockfile integrity.

use std::collections::HashMap;
use crate::program::BIT;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use sha2::{Digest, Sha512};

pub const NPM_REGISTRY: &str = "https://registry.npmjs.org";
pub const BIT_REGISTRY: &str = "https://node-registry.bit.cloud";

/// npm's registry: `BITX_NPM_REGISTRY_URL` when set (for tests: a local registry standing in for npm, so what bitx
/// does when npm lacks a package runs offline), else registry.npmjs.org.
pub fn npm_registry() -> String {
    url_override("BITX_NPM_REGISTRY_URL").unwrap_or_else(|| NPM_REGISTRY.to_string())
}

/// bit.cloud's registry: `BITX_BIT_REGISTRY_URL` when set (for tests: a local stand-in for it), else the `registry`
/// in Bit's global config (legacy's CFG_REGISTRY_URL_KEY, `bit config set registry <url>`: a self-hosted bit.cloud's),
/// else node-registry.bit.cloud.
pub fn bit_registry() -> String {
    url_override("BITX_BIT_REGISTRY_URL").or_else(configured_bit_registry).unwrap_or_else(|| BIT_REGISTRY.to_string())
}

/// The `registry` Bit's global config sets (read once per process)
fn configured_bit_registry() -> Option<String> {
    static CONFIGURED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    CONFIGURED
        .get_or_init(|| crate::remote::GlobalConfig::load().get("registry").map(|v| v.trim().trim_end_matches('/').to_string()).filter(|v| v.starts_with("http://") || v.starts_with("https://")))
        .clone()
}

/// [`BIT_DEFAULT_SOURCE`], naming Bit's config when its `registry` (a self-hosted bit.cloud's) is the one.
fn bit_default_source() -> String {
    if url_override("BITX_BIT_REGISTRY_URL").is_none() && configured_bit_registry().is_some() {
        return "Bit's registry (`registry` in Bit's config): Bit's default, proxying npm".to_string();
    }
    BIT_DEFAULT_SOURCE.to_string()
}

fn url_override(var: &str) -> Option<String> {
    std::env::var(var).ok().map(|v| v.trim().trim_end_matches('/').to_string()).filter(|v| !v.is_empty())
}

/// npm's abbreviated metadata, full metadata as the fallback
pub const ABBREVIATED_METADATA: &str = "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8";

/// Where the default registry comes from when it is bit.cloud's: legacy's `installFromBitDevRegistry` (default true)
/// replaces an unset or npm default registry with Bit's, which proxies npm for the packages it doesn't hold itself.
pub const BIT_DEFAULT_SOURCE: &str = "bit.cloud's registry: Bit's default, proxying npm";

/// Registry routing and credentials from npm's configuration (every source npm reads: see `npm_config`), plus the
/// bit.cloud token.
pub struct Registries {
    default: String,
    /// where `default` comes from ("npm's default" without a configured one, [`BIT_DEFAULT_SOURCE`] when Bit's)
    default_source: String,
    /// the default is Bit's registry, put in place of npm's (it proxies npm): see [`Registries::load`]
    bit_default: bool,
    scoped: HashMap<String, String>,
    scoped_source: HashMap<String, String>,
    npm: super::npm_config::NpmConfig,
    network: std::sync::Arc<super::network::NetworkState>,
    /// host → (connection-level failures in a row, requests that got an answer): a host that never answered and
    /// cut a run of connections is not asked again this install (`Downloader::fetch_from`)
    hosts: std::sync::Mutex<HashMap<String, (u32, u32)>>,
    bit_token: Option<String>,
    /// the file remotes' components as packages: asked before any registry
    scopes: super::scope_registry::ScopePackages,
    /// `name@version` → where its tarball is: the packument's `dist.tarball` (read while resolving, or recorded in a
    /// dependency graph's or bit.lock's `resolution`), downloaded from as pnpm does (see `Registries::tarball_for`)
    tarballs: std::sync::Mutex<HashMap<String, String>>,
}

/// Whether a default registry is npm's, the one legacy replaces with Bit's: registry.npmjs.org (legacy compares with
/// `https://registry.npmjs.org/`, or that starting with the configured value, which may lack the trailing slash), or
/// the stand-in for npm's (`BITX_NPM_REGISTRY_URL`, tests).
fn is_npm_registry(uri: &str) -> bool {
    let uri = uri.trim();
    uri.is_empty() || uri == NPM_REGISTRY || format!("{NPM_REGISTRY}/").starts_with(uri) || uri.trim_end_matches('/') == npm_registry()
}

impl Registries {
    /// legacy's `DependencyResolverMain.getRegistries`: npm's configuration's registries, then - with
    /// `installFromBitDevRegistry` (default true) and a default registry that is unset or npm's - Bit's registry as
    /// the default instead (`bit_registry()`: `registry` in Bit's config, else node-registry.bit.cloud), with the
    /// user's bit.cloud token always sent to it: "bit registry will proxy it". A custom default registry (an
    /// Artifactory) and the .npmrc's scope routes stay as configured. `BITX_BIT_CLOUD=off` keeps npm's in place of
    /// bit.cloud's own registry (a loopback stand-in for it, `BITX_BIT_REGISTRY_URL`, is still put in its place, and
    /// so is Bit's `registry` set to another host - a company's registry).
    pub fn load(workspace_root: &Path, bit_token: Option<String>) -> Self {
        let ws_config = crate::workspace::Workspace::find(workspace_root).ok().and_then(|ws| ws.config().ok().flatten());
        let dr = ws_config.as_ref().map(|c| c["teambit.dependencies/dependency-resolver"].clone()).unwrap_or(serde_json::Value::Null);
        let bit = bit_registry();
        let from_bit = dr["installFromBitDevRegistry"] != false
            // BITX_BIT_CLOUD=off: never ask bit.cloud's own registry (sandboxed runs, tests that must stay off
            // bit.cloud); a local stand-in for it (BITX_BIT_REGISTRY_URL on loopback) still answers, and Bit's
            // `registry` set to a company's registry (an Artifactory) stays the default as legacy has it
            && (crate::remote::cloud_url_allowed(&bit) || !crate::remote::is_cloud_registry_url(&bit));
        let sys = super::npm_config::Inputs::current();
        let npm = super::npm_config::NpmConfig::from_inputs(workspace_root, &sys);
        let globals = crate::remote::GlobalConfig::load();
        let network = super::network::install(super::network::Network::resolve(&npm, &sys, &dr, &|k| globals.get(k)));
        let (default, default_source, bit_default) = match npm.registry() {
            Some((r, s)) if !(from_bit && is_npm_registry(&r)) => (r, s, false),
            Some((_, s)) => (bit_registry(), format!("{}, in place of npm's registry set in {s}", bit_default_source()), true),
            None if from_bit => (bit_registry(), bit_default_source(), true),
            None => (npm_registry(), "npm's default".to_string(), false),
        };
        let scoped_full = npm.scoped_registries();
        // (a registry's own path may hold a token - Gemfury's - so the log never shows it)
        crate::diag::redact::register_registry(&default);
        for (r, _) in scoped_full.values() {
            crate::diag::redact::register_registry(r);
        }
        Registries {
            default,
            default_source,
            bit_default,
            scoped: scoped_full.iter().map(|(s, (r, _))| (s.clone(), r.clone())).collect(),
            scoped_source: scoped_full.into_iter().map(|(s, (_, src))| (s, src)).collect(),
            npm,
            network,
            hosts: Default::default(),
            bit_token,
            scopes: super::scope_registry::ScopePackages::new(workspace_root),
            tarballs: Default::default(),
        }
    }

    /// Whether the default registry is Bit's, proxying npm (`installFromBitDevRegistry`).
    pub fn bit_is_default(&self) -> bool {
        self.bit_default
    }

    /// Whether `name` comes from npm: npm's registry itself, or Bit's default registry proxying it (not a scope an
    /// .npmrc routes elsewhere, nor a custom default registry).
    pub fn from_npm(&self, name: &str) -> bool {
        let r = self.registry_for(name);
        r == npm_registry() || (self.bit_default && r == self.default)
    }

    /// The default registry (no trailing slash) and where it was configured.
    pub fn default_registry(&self) -> (&str, &str) {
        (&self.default, &self.default_source)
    }

    /// A scope's configured registry and where it was configured.
    pub fn scoped_registry(&self, scope: &str) -> Option<(&str, &str)> {
        let r = self.scoped.get(scope)?;
        Some((r.as_str(), self.scoped_source.get(scope).map_or("", String::as_str)))
    }

    /// The configured scopes, sorted.
    pub fn scopes(&self) -> Vec<String> {
        let mut s: Vec<String> = self.scoped.keys().cloned().collect();
        s.sort();
        s
    }

    /// npm's configuration as read for this install.
    pub fn npm_config(&self) -> &super::npm_config::NpmConfig {
        &self.npm
    }

    /// The proxies, TLS and concurrency settings this install uses.
    pub fn network(&self) -> &super::network::Network {
        &self.network.settings
    }

    /// The host of `url` cut a run of connections and never answered this install - or answered earlier and then
    /// failed a long run in a row (it stopped answering mid-install): not asked again.
    pub fn host_cut_off(&self, url: &str) -> Option<u32> {
        let host = super::npm_config::host_of(url)?;
        let hosts = self.hosts.lock().unwrap();
        let (failed, answered) = *hosts.get(&host)?;
        (failed >= if answered == 0 { HOST_CUT_OFF_AFTER } else { HOST_STALLED_AFTER }).then_some(failed)
    }

    /// Record how a request to `url` ended: answered, or failed in a way that says the host is down (`connection_failed`:
    /// below HTTP, or a gateway error - [`host_down`]).
    pub fn note_connection(&self, url: &str, connection_failed: bool) {
        let Some(host) = super::npm_config::host_of(url) else { return };
        let mut hosts = self.hosts.lock().unwrap();
        let e = hosts.entry(host).or_default();
        if connection_failed {
            e.0 += 1;
        } else {
            e.0 = 0;
            e.1 += 1;
        }
    }

    /// Forget the hosts cut off (a second, slower pass tries them again).
    pub fn reset_cut_off_hosts(&self) {
        self.hosts.lock().unwrap().clear();
    }

    /// The packages the workspace's file remotes (bare scopes) serve.
    pub fn scope_packages(&self) -> &super::scope_registry::ScopePackages {
        &self.scopes
    }

    pub fn registry_for(&self, name: &str) -> String {
        if let Some(scope) = name.strip_prefix('@').and_then(|n| n.split('/').next()) {
            if let Some(reg) = self.scoped.get(&format!("@{scope}")) {
                return reg.clone();
            }
        }
        self.default.clone()
    }

    /// pnpm's `registries` (`default` and scopes, with a trailing slash) and `authHeaderByUri` (`//host/path/` → header).
    pub fn pnpm_config(&self) -> (HashMap<String, String>, HashMap<String, String>) {
        let mut registries: HashMap<String, String> = self.scoped.iter().map(|(s, r)| (s.clone(), format!("{r}/"))).collect();
        registries.insert("default".into(), format!("{}/", self.default));
        let mut auth: HashMap<String, String> = HashMap::new();
        for r in registries.values() {
            if let Some(h) = self.auth_header(r, r.trim_end_matches('/')) {
                let uri = format!("{}/", r.trim_start_matches("https:").trim_start_matches("http:").trim_end_matches('/'));
                auth.insert(uri, h);
            }
        }
        (registries, auth)
    }

    /// The `Authorization` header a request to `url` (for `registry`) carries: the credentials npm's configuration
    /// has for the URL (or, on the registry's host, the registry's), else the user's bit.cloud token on Bit's
    /// registry - the default one (`bit_registry()`), or a scope route to node-registry.bit.cloud (legacy's
    /// `getBitAuthConfig` and `addAuthToScopedBitRegistries`: `user.token`, always sent).
    pub fn auth_header(&self, url: &str, registry: &str) -> Option<String> {
        if let Some(c) = self.npm.credential_for(url, Some(registry)) {
            return Some(c.header());
        }
        let bit = [bit_registry(), BIT_REGISTRY.to_string()];
        if bit.iter().any(|b| registry.starts_with(b.as_str()) && url.starts_with(b.as_str())) {
            return self.bit_token.as_ref().map(|t| format!("Bearer {t}"));
        }
        None
    }

    /// `{registry}/{name}/-/{unscoped-name}-{version}.tgz`
    pub fn tarball_url(&self, name: &str, version: &str) -> String {
        let unscoped = name.rsplit('/').next().unwrap_or(name);
        format!("{}/{name}/-/{unscoped}-{version}.tgz", self.registry_for(name))
    }

    /// Remember where `name@version`'s tarball is: a packument's `dist.tarball`, or a `resolution.tarball` a graph or
    /// bit.lock recorded - relative to the package's registry when it's relative (pnpm's `new URL(tarball, registry)`).
    pub fn remember_tarball(&self, name: &str, version: &str, tarball: &str) {
        let Some(url) = resolve_url(tarball, &self.registry_for(name)) else { return };
        self.tarballs.lock().unwrap().insert(format!("{name}@{version}"), url);
    }

    /// Where `name@version`'s tarball is downloaded from: the `dist.tarball` known for it (`remember_tarball`),
    /// whatever its host, else the registry's standard path (`tarball_url`) - pnpm's choice, a resolution from the
    /// packument downloading exactly its `dist.tarball`, a lockfile entry without one the standard path.
    pub fn tarball_for(&self, name: &str, version: &str) -> (String, bool) {
        match self.tarballs.lock().unwrap().get(&format!("{name}@{version}")) {
            Some(u) => (u.clone(), true),
            None => (self.tarball_url(name, version), false),
        }
    }

    /// The tarball URL known for `name@version` to record in a lockfile entry: only one the registry's standard path
    /// isn't (pnpm's `toLockfileResolution`: compared without the protocol, `%2f` as `/`), so bit.lock stays as it
    /// was for every registry that serves the standard path.
    pub fn tarball_to_record(&self, name: &str, version: &str) -> Option<String> {
        let (url, known) = self.tarball_for(name, version);
        let bare = |u: &str| u.replace("%2f", "/").replace("%2F", "/").split_once("://").map(|(_, r)| r.to_string()).unwrap_or_default();
        (known && bare(&url) != bare(&self.tarball_url(name, version))).then_some(url)
    }
}

/// `url` resolved against `base` (a registry, no trailing slash), as `new URL(url, base + "/")` does for the forms a
/// registry or lockfile gives: absolute, scheme-relative (`//host/…`), root-relative (`/…`), or relative to `base`.
fn resolve_url(url: &str, base: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let (scheme, rest) = base.split_once("://")?;
    if let Some((their, after)) = url.split_once("://") {
        // the registry's own host under the other scheme (a registry behind a TLS-terminating proxy that describes
        // itself as `http://`): the registry's scheme - its credentials never go out over plain HTTP, and the
        // port the registry listens on answers the registry's protocol
        if !their.eq_ignore_ascii_case(scheme) && super::npm_config::host_of(url).is_some() && super::npm_config::host_of(url) == super::npm_config::host_of(base) {
            return Some(format!("{scheme}://{after}"));
        }
        return Some(url.to_string());
    }
    if let Some(r) = url.strip_prefix("//") {
        return Some(format!("{scheme}://{r}"));
    }
    let origin = &rest[..rest.find('/').unwrap_or(rest.len())];
    Some(match url.strip_prefix('/') {
        Some(path) => format!("{scheme}://{origin}/{path}"),
        None => format!("{}/{url}", base.trim_end_matches('/')),
    })
}

/// How many times a registry request is made before its failure counts (the first try included).
pub const ATTEMPTS: u32 = 4;

/// Connection-level failures in a row, from a host that never answered this install, after which it isn't asked
/// again (see `Registries::host_cut_off`).
pub const HOST_CUT_OFF_AFTER: u32 = 24;

/// Connection-level failures in a row after which a host that did answer earlier in this install isn't asked again
/// either: a registry or proxy that stopped answering (every request waits out its timeouts, four tries each - with
/// thousands of packages, hours).
pub const HOST_STALLED_AFTER: u32 = 32;

/// Whether a request's failure says its host isn't serving right now: a failure below HTTP ([`connection_level`]), or
/// a gateway's 502/503/504 (a proxy whose upstream doesn't answer - an Artifactory asked for a package only another
/// registry has can take a minute to say so, every time). These count toward cutting a host off.
pub fn host_down(err: &str) -> bool {
    connection_level(err) || [" responded with HTTP 502", " responded with HTTP 503", " responded with HTTP 504"].iter().any(|m| err.contains(m))
}

/// Whether a request's failure happened below HTTP: no connection, a connection cut or refused, no answer in time,
/// a TLS handshake that failed - what a network that blocks a host gives (not a status the registry answered with,
/// nor an integrity mismatch).
pub fn connection_level(err: &str) -> bool {
    if err.contains(" responded with HTTP ") || err.contains("integrity check failed") {
        return false;
    }
    let e = err.to_lowercase();
    ["os error", "io:", "io error", "connection", "timed out", "timeout", "no complete response", "broke off", "reset", "refused", "broken pipe", "unexpected eof", "dns", "lookup", "tls", "certificate", "not attempted", "network"]
        .iter()
        .any(|m| e.contains(m))
}

/// Whether a registry request's failure is worth another try: no answer in time, a connection refused or cut off,
/// the registry's rate limit (429) or a server error (5xx, an overloaded proxy's 502/503/504) - not an answer that
/// stays the same (404, a refused token).
pub fn transient(err: &str) -> bool {
    if let Some(status) = err.split("HTTP ").nth(1).and_then(|r| r.get(..3)).and_then(|c| c.parse::<u16>().ok()) {
        return status == 408 || status == 429 || status >= 500;
    }
    let e = err.to_lowercase();
    ["timed out", "timeout", "no complete response", "connection", "broke off", "reset", "broken pipe", "unexpected eof", "dns", "lookup", "temporarily", "network", "io error", "io:", "os error", "tls"]
        .iter()
        .any(|m| e.contains(m))
}

/// The wait before retry `attempt` (1 = the first retry) of a request that failed with `err`: doubling from half a
/// second (a rate limit from two seconds), with up to half of it again at random so concurrent requests don't retry in
/// step, never past 30 s - or the registry's own `Retry-After` when it sent one (also at most 30 s).
pub fn backoff(attempt: u32, err: &str) -> Duration {
    const MAX_MS: u64 = 30_000;
    if let Some(secs) = err.split("retry after ").nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse::<u64>().ok()) {
        return Duration::from_millis((secs * 1000).min(MAX_MS));
    }
    let base: u64 = if err.contains("HTTP 429") { 2000 } else { 500 };
    let ms = base.saturating_mul(1u64 << attempt.saturating_sub(1).min(10)).min(MAX_MS);
    let jitter = (uuid::Uuid::new_v4().as_u128() as u64) % (ms / 2 + 1);
    Duration::from_millis((ms + jitter).min(MAX_MS))
}

/// ` (retry after N s)` when the registry said when to come back (`Retry-After` in seconds), else nothing.
fn retry_after_note<B>(resp: &ureq::http::Response<B>) -> String {
    resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).map(|s| format!(" (retry after {s} s)")).unwrap_or_default()
}

/// Why bit.cloud's registry answered 404 (or 400) to a request without a token: its private packages answer so to
/// anyone not logged in.
fn not_logged_in_hint() -> String {
    format!("not logged in to bit.cloud: its private packages answer 404 - run \"{BIT} login\", or set BIT_CLOUD_TOKEN")
}

/// Whether `url` is on bit.cloud's registry (node-registry.bit.cloud, or the configured bit registry).
fn on_bit_registry(url: &str) -> bool {
    [bit_registry(), BIT_REGISTRY.to_string()].iter().any(|b| url.strip_prefix(b.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// `{url} responded with HTTP {status}`, with [`not_logged_in_hint`] when it's bit.cloud's registry answering 404 or
/// 400 to a request that carried no token (`sent_auth`: an Authorization header went with it).
fn status_error<B>(url: &str, resp: &ureq::http::Response<B>, sent_auth: bool) -> anyhow::Error {
    let code = resp.status().as_u16();
    let hint = if !sent_auth && (code == 404 || code == 400) && on_bit_registry(url) { format!("; {}", not_logged_in_hint()) } else { String::new() };
    anyhow!("{url} responded with HTTP {}{}{hint}", resp.status(), retry_after_note(resp))
}

/// [`not_logged_in_hint`] once, at the end, in an error that joined several requests' failures.
fn hint_once(e: anyhow::Error) -> anyhow::Error {
    let msg = format!("{e:#}");
    let hint = format!("; {}", not_logged_in_hint());
    if msg.matches(hint.as_str()).count() < 2 {
        return e;
    }
    anyhow!("{}{hint}", msg.replace(hint.as_str(), ""))
}

/// One message for an install whose failures are (nearly) all connections to one host that failed below HTTP - a
/// network that blocks the host, with hundreds of packages each listing the same error: the host, how many packages,
/// and the registry and proxy settings bitx uses with where each came from. None when the failures are anything else.
pub fn unreachable_summary(failures: &[String], regs: &Registries) -> Option<Vec<String>> {
    let mut by_host: HashMap<String, usize> = HashMap::new();
    let mut example: HashMap<String, &str> = HashMap::new();
    for f in failures.iter().filter(|f| connection_level(f)) {
        let Some(url) = f.find("http://").or_else(|| f.find("https://")).map(|i| &f[i..]) else { continue };
        let Some(host) = super::npm_config::host_of(url.split_whitespace().next().unwrap_or(url)) else { continue };
        *by_host.entry(host.clone()).or_default() += 1;
        // (an error that says what happened, rather than that the host was skipped after it)
        let e = example.entry(host).or_insert(f);
        if e.contains("not attempted") && !f.contains("not attempted") {
            *e = f;
        }
    }
    let (host, n) = by_host.into_iter().max_by_key(|(_, n)| *n)?;
    if n * 10 < failures.len() * 9 || (n < 3 && n < failures.len()) {
        return None;
    }
    let (default, source) = regs.default_registry();
    let mut lines = vec![format!(
        "couldn't reach {host} ({n} {}): connections are being cut. Is a registry or proxy configured for npm that bitx didn't find? bitx uses: registry {}/ (from {source})",
        if n == 1 { "package" } else { "packages" },
        super::npm_config::redact(default)
    )];
    if regs.bit_is_default() && super::npm_config::host_of(default).as_deref() == Some(host.as_str()) {
        lines.push("bit.cloud's registry is Bit's default, serving npm's packages too (installFromBitDevRegistry): a network that blocks it can install from npm directly with \"installFromBitDevRegistry\": false in workspace.jsonc's teambit.dependencies/dependency-resolver".into());
    }
    for scope in regs.scopes() {
        if let Some((r, s)) = regs.scoped_registry(&scope).filter(|(r, _)| super::npm_config::host_of(r).as_deref() == Some(host.as_str())) {
            lines.push(format!("{scope}:registry {}/ (from {s})", super::npm_config::redact(r)));
        }
    }
    let net = regs.network();
    lines.extend(net.describe());
    if net.https_proxy.is_none() && net.http_proxy.is_none() {
        lines.push("no proxy (none in npm's config, workspace.jsonc, Bit's config, or HTTPS_PROXY)".into());
    }
    if let Some(e) = example.get(&host) {
        lines.push(format!("first error: {e}"));
    }
    Some(lines)
}

/// Where [`Downloader::dist_integrity`] records `name@version`'s integrity once it looked it up
fn integrity_cache_file(name: &str, version: &str) -> PathBuf {
    crate::platform::bitx_dir().join("cache").join("integrity").join(crate::hash::sha1_hex(format!("{name}@{version}").as_bytes()))
}

/// `name@version`'s integrity as [`Downloader::dist_integrity`] recorded it (a published version's never changes), without
/// the registry: None when it was never looked up on this machine
pub fn cached_integrity(name: &str, version: &str) -> Option<String> {
    std::fs::read_to_string(integrity_cache_file(name, version)).ok().map(|s| s.trim().to_string()).filter(|i| !i.is_empty())
}

/// `~/.bitx/store/v1/<sha512-hex>/` holds an extracted package (the tarball's `package/` contents).
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let base = crate::platform::store_dir();
        let root = base.join("v1");
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn path_for(&self, integrity: &str) -> Result<PathBuf> {
        let (algo, hex) = integrity_digest(integrity)?;
        Ok(self.root.join(algo).join(&hex[..2]).join(&hex[2..]))
    }

    pub fn has(&self, integrity: &str) -> bool {
        self.path_for(integrity).map(|p| p.join(".complete").exists()).unwrap_or(false)
    }

    /// [`Store::has`], and the entry recorded as used now when it is: its `.complete` marker's modification time,
    /// rewritten when it's a day old (one stat per package, a write at most once a day) - what store pruning
    /// (`install::prune`) reads as the last time an install used the package.
    pub fn has_and_mark(&self, integrity: &str) -> bool {
        let Ok(marker) = self.path_for(integrity).map(|p| p.join(".complete")) else { return false };
        let Ok(meta) = fs::metadata(&marker) else { return false };
        if meta.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|a| a > Duration::from_secs(24 * 60 * 60)) {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(&marker) {
                let _ = f.set_modified(std::time::SystemTime::now());
            }
        }
        true
    }
}

/// `sha512-<base64>` (preferred) or `sha1-<base64>` → (algorithm, hex digest).
pub fn integrity_digest(integrity: &str) -> Result<(&'static str, String)> {
    let parts: Vec<&str> = integrity.split_whitespace().collect();
    let (algo, b64) = if let Some(b) = parts.iter().find_map(|i| i.strip_prefix("sha512-")) {
        ("sha512", b)
    } else if let Some(b) = parts.iter().find_map(|i| i.strip_prefix("sha1-")) {
        ("sha1", b)
    } else {
        bail!("unsupported integrity \"{integrity}\"");
    };
    let raw = base64::engine::general_purpose::STANDARD.decode(b64).context("decoding integrity")?;
    Ok((algo, raw.iter().map(|b| format!("{b:02x}")).collect()))
}

pub struct Downloader {
    /// the clients for the proxies and TLS trust the last loaded `Registries` configured (see `network`)
    agents: std::sync::Arc<super::network::Agents>,
}

impl Downloader {
    pub fn new() -> Self {
        Self { agents: super::network::current().agents() }
    }

    fn agent(&self, url: &str) -> &ureq::Agent {
        self.agents.for_url(url)
    }

    /// Download, verify against `integrity`, extract into the store. Returns the downloaded byte count.
    /// Returns the downloaded byte count, and the registry's integrity when the recorded one matched no
    /// tarball and the registry's own did (the package is then stored under the registry's integrity).
    pub fn fetch_into_store(
        &self,
        regs: &Registries,
        store: &Store,
        name: &str,
        version: &str,
        integrity: &str,
        accept_published: bool,
    ) -> Result<(usize, Option<String>)> {
        // a tarball's URL, a git repository's commit (see `remote`)
        if super::remote::is_remote_version(version) {
            return self.fetch_remote(regs, store, version, integrity).map(|n| (n, None)).with_context(|| format!("fetching {name}@{version}"));
        }
        self.fetch_into_store_from_any(regs, store, name, version, integrity, accept_published).map_err(hint_once)
    }

    /// [`Self::fetch_into_store`]'s download, each fallback registry's failure joined to the first's.
    fn fetch_into_store_from_any(
        &self,
        regs: &Registries,
        store: &Store,
        name: &str,
        version: &str,
        integrity: &str,
        accept_published: bool,
    ) -> Result<(usize, Option<String>)> {
        // a file remote's component: the tarball its scope stores, never downloaded
        if let Some(packed) = regs.scope_packages().tarball(name, version)? {
            verify(&packed.bytes, integrity)?;
            extract(&packed.bytes, &store.path_for(integrity)?)?;
            return Ok((packed.bytes.len(), None));
        }
        let registry = regs.registry_for(name);
        let integrity_failed = |e: &anyhow::Error| format!("{e:#}").contains("integrity check failed");
        // the packument's dist.tarball when known (pnpm downloads exactly that), else the registry's standard path
        let (url, _) = regs.tarball_for(name, version);
        let first = match self.fetch_from(regs, store, &registry, &url, integrity) {
            // the same version can be a different tarball on a scoped registry than on npm (bit.cloud
            // repacks @teambit packages published to npm too); the recorded integrity says which one: npm's - through
            // the default registry configured (an Artifactory proxying npm), never npm itself past it
            Err(e) if registry != regs.default && integrity_failed(&e) => {
                let unscoped = name.rsplit('/').next().unwrap_or(name);
                let npm = regs.default.clone();
                let npm_url = format!("{npm}/{name}/-/{unscoped}-{version}.tgz");
                self.fetch_from(regs, store, &npm, &npm_url, integrity)
                    .map_err(|npm_err| anyhow!("{e:#} (from {registry}); {npm}: {npm_err:#}"))
            }
            // ...and through Bit's default registry: a package it holds itself and npm has too (@pnpm/network.ca-file
            // @1.0.2, published by Bit, has a different tarball on each), whose bit.lock records npm's tarball (written
            // by an install from npm directly - `installFromBitDevRegistry: false`, or another machine's - bit.lock
            // records the version and integrity, not where it came from): npm's own, from npm, the registry Bit's proxies
            Err(e) if regs.bit_default && registry == regs.default && integrity_failed(&e) => {
                let unscoped = name.rsplit('/').next().unwrap_or(name);
                let npm = npm_registry();
                let npm_url = format!("{npm}/{name}/-/{unscoped}-{version}.tgz");
                self.fetch_from(regs, store, &npm, &npm_url, integrity).map_err(|npm_err| anyhow!("{e:#} (from {registry}); {npm}: {npm_err:#}"))
            }
            r => r,
        };
        // a tarball not where it was looked for (the standard path, for a version only an integrity was recorded
        // for): a registry that lays tarballs out its own way (an Artifactory's `-/@scope/name-1.0.0.tgz`, another
        // path prefix or host), or keeps a version's key normalized but its file as published (esprima-fb's
        // `3001.1.0-dev-harmony-fb` is `esprima-fb-3001.0001.0000-dev-harmony-fb.tgz`) - the packument's
        // dist.tarball says where, whatever its host (credentials go only where they're configured for: see
        // `auth_header`). Not when the registry's host is cut off: its packument wouldn't come either
        let first = match first {
            Err(e) if !integrity_failed(&e) && regs.host_cut_off(&registry).is_none() => match self.dist_tarball(regs, &registry, name, version).filter(|u| *u != url) {
                Some(alt) => {
                    regs.remember_tarball(name, version, &alt);
                    self.fetch_from(regs, store, &registry, &alt, integrity).map_err(|t| anyhow!("{e:#}; {alt}: {t:#}"))
                }
                None => Err(e),
            },
            r => r,
        };
        match first {
            Ok(n) => Ok((n, None)),
            // a recorded integrity no registry serves (recorded from a mirror): the registry's published
            // dist.integrity, only when asked to accept it (it's then recorded in bit.lock, for review)
            Err(e) if integrity_failed(&e) => {
                let published = self.dist_integrity(regs, name, version).map_err(|m| anyhow!("{e:#}; registry metadata: {m:#}"))?;
                if published == integrity {
                    return Err(e);
                }
                if !accept_published {
                    return Err(anyhow!(
                        "{e:#}: the recorded integrity matches no tarball the registry serves; the registry publishes {published}. \
                         {BIT} install --accept-registry-integrity accepts it and records it in bit.lock"
                    ));
                }
                let n = self
                    .fetch_from(regs, store, &registry, &regs.tarball_for(name, version).0, &published)
                    .map_err(|r| anyhow!("{e:#}; against the registry's integrity: {r:#}"))?;
                Ok((n, Some(published)))
            }
            Err(e) => Err(e),
        }
    }

    /// A version's `dist.tarball` from its packument (resolved against the registry when relative), on any host
    fn dist_tarball(&self, regs: &Registries, registry: &str, name: &str, version: &str) -> Option<String> {
        let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
        let v = self.get_json_deadline(regs, registry, &url, "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8").ok()?;
        resolve_url(v["versions"][version]["dist"]["tarball"].as_str()?, registry)
    }

    fn fetch_from(&self, regs: &Registries, store: &Store, registry: &str, url: &str, integrity: &str) -> Result<usize> {
        let bytes = self.get_bytes(regs, registry, url)?;
        // a login page, a proxy's error page served with 200: not a tarball (every registry's is gzipped), so not an
        // integrity mismatch either - the packument's dist.tarball is asked for instead
        if !bytes.starts_with(&[0x1f, 0x8b]) {
            let head: String = String::from_utf8_lossy(&bytes[..bytes.len().min(40)]).chars().filter(|c| !c.is_control()).collect();
            bail!("{url}: the response isn't a tarball ({} bytes, starting {head:?})", bytes.len());
        }
        // the caller names the package
        verify(&bytes, integrity)?;
        extract(&bytes, &store.path_for(integrity)?)?;
        Ok(bytes.len())
    }

    /// GET `url`'s body with `registry`'s credentials, retried on a connection failure, a broken-off body or a
    /// transient HTTP status.
    pub(crate) fn get_bytes(&self, regs: &Registries, registry: &str, url: &str) -> Result<Vec<u8>> {
        let url = url.to_string();
        let registry = registry.to_string();
        let mut last: Option<anyhow::Error> = None;
        for attempt in 0..ATTEMPTS {
            if let Some(e) = &last {
                std::thread::sleep(backoff(attempt, &format!("{e:#}")));
            }
            // a host that cut every connection so far: not asked again (an install of 1,400 packages would otherwise
            // spend minutes retrying each against a network that blocks it)
            if let Some(n) = regs.host_cut_off(&url) {
                let why = last.as_ref().map(|e| format!("{e:#}")).unwrap_or_else(|| "earlier connections failed".into());
                return Err(anyhow!("{url}: connection not attempted: {n} connections to its host in a row failed ({})", why.rsplit(": ").next().unwrap_or(&why)));
            }
            let mut req = self.agent(&url).get(&url).header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION")));
            let auth = regs.auth_header(&url, &registry);
            if let Some(h) = &auth {
                req = req.header("Authorization", h);
            }
            let call = req.call();
            match call {
                Ok(mut resp) if resp.status().is_success() => {
                    let mut bytes = Vec::new();
                    // a body cut off part-way (a connection reset, a stalled read) is tried again, like no answer - and
                    // counts as one (a proxy that sends headers, then stalls every body, answers nothing)
                    if let Err(e) = resp.body_mut().with_config().limit(2 * 1024 * 1024 * 1024).reader().read_to_end(&mut bytes) {
                        regs.note_connection(&url, true);
                        last = Some(anyhow!("{url}: the download broke off after {} bytes: {e}", bytes.len()));
                        continue;
                    }
                    regs.note_connection(&url, false);
                    return Ok(bytes);
                }
                Ok(resp) => {
                    let e = status_error(&url, &resp, auth.is_some());
                    regs.note_connection(&url, host_down(&format!("{e:#}")));
                    // (a 404, a refused token: the same answer next time)
                    if !transient(&format!("{e:#}")) {
                        return Err(e);
                    }
                    last = Some(e);
                }
                Err(e) => {
                    regs.note_connection(&url, true);
                    last = Some(anyhow!("{url}: {e}"));
                }
            }
        }
        Err(last.unwrap())
    }
}

impl Downloader {
    /// GET registry JSON (abbreviated metadata when the registry supports it), with the registry's token.
    /// `get_json_as`, given at most 120 s on a detached thread: a connection that stalls mid-response (a body read
    /// seen blocked for half an hour despite the client's timeouts) becomes an error instead of hanging the install.
    pub fn get_json_deadline(&self, regs: &Registries, registry: &str, url: &str, accept: &str) -> Result<serde_json::Value> {
        self.get_json_within(regs, registry, url, accept, Duration::from_secs(120))
    }

    /// `get_json_deadline` with its own limit.
    pub fn get_json_within(&self, regs: &Registries, registry: &str, url: &str, accept: &str, limit: Duration) -> Result<serde_json::Value> {
        self.fetch_within(regs, registry, url, accept, limit, false)
    }

    /// A package's registry metadata, read straight into what an install uses (`SlimPackument`): a full document
    /// (every version's readme, description, maintainers: tens of MB for a popular package) never sits in memory as
    /// JSON - 3,500 of them took a cold install of Bit's runtime to 6.5 GB, and an 8 GB CI runner down with it
    pub fn get_packument_deadline(&self, regs: &Registries, registry: &str, url: &str, accept: &str) -> Result<serde_json::Value> {
        self.fetch_within(regs, registry, url, accept, Duration::from_secs(120), true)
    }

    fn fetch_within(&self, regs: &Registries, registry: &str, url: &str, accept: &str, limit: Duration, slim: bool) -> Result<serde_json::Value> {
        let agent = self.agent(url).clone();
        let auth = regs.auth_header(url, registry);
        let (url_s, accept_s) = (url.to_string(), accept.to_string());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(if slim { Self::fetch_packument(&agent, auth.as_deref(), &url_s, &accept_s) } else { Self::fetch_json(&agent, auth.as_deref(), &url_s, &accept_s) });
        });
        rx.recv_timeout(limit).unwrap_or_else(|_| Err(anyhow!("{url}: no complete response within {} s", limit.as_secs())))
    }

    fn fetch_packument(agent: &ureq::Agent, auth: Option<&str>, url: &str, accept: &str) -> Result<serde_json::Value> {
        let mut req = agent.get(url).header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION"))).header("accept", accept);
        if let Some(h) = auth {
            req = req.header("Authorization", h);
        }
        let mut resp = req.call().with_context(|| format!("fetching {url}"))?;
        if !resp.status().is_success() {
            return Err(status_error(url, &resp, auth.is_some()));
        }
        let reader = std::io::BufReader::new(resp.body_mut().with_config().limit(256 * 1024 * 1024).reader());
        let slim: SlimPackument = serde_json::from_reader(reader).with_context(|| format!("reading {url}"))?;
        Ok(serde_json::to_value(slim)?)
    }

    fn fetch_json(agent: &ureq::Agent, auth: Option<&str>, url: &str, accept: &str) -> Result<serde_json::Value> {
        let mut req = agent.get(url).header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION"))).header("accept", accept);
        if let Some(h) = auth {
            req = req.header("Authorization", h);
        }
        let mut resp = req.call().with_context(|| format!("fetching {url}"))?;
        if !resp.status().is_success() {
            return Err(status_error(url, &resp, auth.is_some()));
        }
        Ok(resp.body_mut().with_config().limit(256 * 1024 * 1024).read_json()?)
    }

    pub fn get_json(&self, regs: &Registries, registry: &str, url: &str) -> Result<serde_json::Value> {
        self.get_json_as(regs, registry, url, "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8")
    }

    /// GET registry JSON with an explicit `accept` (full metadata carries publish times).
    pub fn get_json_as(&self, regs: &Registries, registry: &str, url: &str, accept: &str) -> Result<serde_json::Value> {
        let mut req = self.agent(url).get(url).header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION"))).header("accept", accept);
        let auth = regs.auth_header(url, registry);
        if let Some(h) = &auth {
            req = req.header("Authorization", h);
        }
        let mut resp = req.call().with_context(|| format!("fetching {url}"))?;
        if !resp.status().is_success() {
            return Err(status_error(url, &resp, auth.is_some()));
        }
        Ok(resp.body_mut().with_config().limit(256 * 1024 * 1024).read_json()?)
    }

    /// The registry's `dist.integrity` for `name@version` (for graph entries recorded without one).
    pub fn dist_integrity(&self, regs: &Registries, name: &str, version: &str) -> Result<String> {
        if let Some(i) = regs.scope_packages().integrity(name, version)? {
            return Ok(i);
        }
        // a published version's integrity never changes: one looked up before, whose tarball the store holds, is
        // known without the registry (an install from dependency graphs - bitx sign - works offline on a warm store)
        let cache = integrity_cache_file(name, version);
        if let Some(i) = cached_integrity(name, version).filter(|i| Store::open().is_ok_and(|st| st.has(i))) {
            return Ok(i);
        }
        let i = self.dist_integrity_uncached(regs, name, version)?;
        if std::fs::create_dir_all(cache.parent().unwrap()).is_ok() {
            let _ = std::fs::write(&cache, &i);
        }
        Ok(i)
    }

    fn dist_integrity_uncached(&self, regs: &Registries, name: &str, version: &str) -> Result<String> {
        let registry = regs.registry_for(name);
        let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
        let v = self.get_json(regs, &registry, &url).with_context(|| format!("fetching metadata of {name}"))?;
        let dist = &v["versions"][version]["dist"];
        if let Some(t) = dist["tarball"].as_str() {
            regs.remember_tarball(name, version, t);
        }
        dist["integrity"]
            .as_str()
            .map(String::from)
            .or_else(|| dist["shasum"].as_str().map(|s| {
                let bytes: Vec<u8> = (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect();
                format!("sha1-{}", base64::engine::general_purpose::STANDARD.encode(bytes))
            }))
            .ok_or_else(|| match v["dist-tags"]["latest"].as_str() {
                // the component's version is tagged, but its package isn't on the registry (yet)
                Some(latest) => anyhow!("{name}@{version} isn't published on {registry} (its latest there is {latest})"),
                None => anyhow!("{name}@{version} was not found in {registry}"),
            })
    }
}

impl Default for Downloader {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn verify(bytes: &[u8], integrity: &str) -> Result<()> {
    let (algo, expected) = integrity_digest(integrity)?;
    let got: String = match algo {
        "sha512" => Sha512::digest(bytes).iter().map(|b| format!("{b:02x}")).collect(),
        _ => crate::hash::sha1_hex(bytes),
    };
    if got != expected {
        bail!("integrity check failed (expected {algo} {}…, got {}…, {} bytes)", &expected[..12.min(expected.len())], &got[..12.min(got.len())], bytes.len());
    }
    Ok(())
}

/// Extract a .tgz into `dest`, stripping the top-level directory (usually `package/`).
pub(crate) fn extract(tgz: &[u8], dest: &Path) -> Result<()> {
    let tmp = dest.with_extension(format!("tmp{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_path_buf();
        let mut comps = path.components();
        comps.next(); // top-level dir
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() || rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue;
        }
        let out = tmp.join(&rel);
        match entry.header().entry_type() {
            tar::EntryType::Directory => fs::create_dir_all(&out)?,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut buf = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut buf)?;
                fs::write(&out, buf)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = entry.header().mode().unwrap_or(0o644);
                    let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                    fs::set_permissions(&out, fs::Permissions::from_mode(mode))?;
                }
            }
            _ => {}
        }
    }
    fs::write(tmp.join(".complete"), b"")?;
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p)?;
    }
    if fs::rename(&tmp, dest).is_err() {
        // another process won the race; keep theirs
        let _ = fs::remove_dir_all(&tmp);
    }
    Ok(())
}

/// What an install reads of a package's registry metadata; serde skips every other field while reading, so it's
/// never held (see `Downloader::get_packument_deadline`)
#[derive(serde::Deserialize, serde::Serialize)]
struct SlimPackument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<serde_json::Value>,
    #[serde(default, rename = "dist-tags", skip_serializing_if = "Option::is_none")]
    dist_tags: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    time: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<serde_json::Value>,
    #[serde(default)]
    versions: std::collections::BTreeMap<String, SlimVersion>,
}

/// A version's manifest, as much as the install reads of it
#[derive(serde::Deserialize, serde::Serialize)]
struct SlimVersion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dependencies: Option<serde_json::Value>,
    #[serde(default, rename = "optionalDependencies", skip_serializing_if = "Option::is_none")]
    optional_dependencies: Option<serde_json::Value>,
    #[serde(default, rename = "peerDependencies", skip_serializing_if = "Option::is_none")]
    peer_dependencies: Option<serde_json::Value>,
    #[serde(default, rename = "peerDependenciesMeta", skip_serializing_if = "Option::is_none")]
    peer_dependencies_meta: Option<serde_json::Value>,
    #[serde(default, rename = "bundleDependencies", skip_serializing_if = "Option::is_none")]
    bundle_dependencies: Option<serde_json::Value>,
    #[serde(default, rename = "bundledDependencies", skip_serializing_if = "Option::is_none")]
    bundled_dependencies: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bin: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directories: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dist: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    os: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpu: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    libc: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engines: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scripts: Option<LifecycleScripts>,
    #[serde(default, rename = "hasInstallScript", skip_serializing_if = "Option::is_none")]
    has_install_script: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deprecated: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gypfile: Option<serde_json::Value>,
    #[serde(default, rename = "_hasShrinkwrap", skip_serializing_if = "Option::is_none")]
    has_shrinkwrap: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    license: Option<serde_json::Value>,
}

/// The lifecycle scripts an install runs (a manifest's other scripts aren't read)
#[derive(serde::Deserialize, serde::Serialize)]
struct LifecycleScripts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preinstall: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    postinstall: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepare: Option<serde_json::Value>,
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    /// What a registry request is tried again for: no answer, a cut-off download, a rate limit, a server error - not
    /// a 404 or a refused token.
    #[test]
    fn transient_failures() {
        for e in [
            "https://registry.npmjs.org/x responded with HTTP 503",
            "https://registry.npmjs.org/x responded with HTTP 429 (retry after 3 s)",
            "https://registry.npmjs.org/x responded with HTTP 502",
            "https://registry.npmjs.org/x: no complete response within 120 s",
            "https://registry.npmjs.org/x: timeout: global",
            "https://registry.npmjs.org/x.tgz: the download broke off after 1024 bytes: connection reset by peer",
            "fetching https://registry.npmjs.org/x: io: Connection refused",
        ] {
            assert!(transient(e), "{e}");
        }
        for e in ["https://registry.npmjs.org/x responded with HTTP 404", "https://node-registry.bit.cloud/x responded with HTTP 401", "integrity check failed (expected sha512 …)"] {
            assert!(!transient(e), "{e}");
        }
    }

    /// Doubling waits with jitter, a rate limit's longer, the registry's Retry-After when it sent one - all capped.
    #[test]
    fn backoff_grows_and_is_capped() {
        let ms = |a, e| backoff(a, e).as_millis() as u64;
        let e = "x responded with HTTP 503";
        assert!((500..=750).contains(&ms(1, e)), "{}", ms(1, e));
        assert!((1000..=1500).contains(&ms(2, e)));
        assert!((4000..=6000).contains(&ms(4, e)));
        assert!(ms(20, e) <= 30_000);
        assert!(ms(1, "x responded with HTTP 429") >= 2000);
        assert_eq!(ms(1, "x responded with HTTP 429 (retry after 7 s)"), 7000);
        assert_eq!(ms(1, "x responded with HTTP 503 (retry after 600 s)"), 30_000);
    }

    fn regs_with(default: &str, bit_default: bool, scoped: &[(&str, &str)]) -> (Registries, PathBuf) {
        let dir = std::env::temp_dir().join(format!("bitx-regs-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        // (no .npmrc read: the routing as it is without one)
        let regs = Registries {
            default: default.to_string(),
            default_source: BIT_DEFAULT_SOURCE.into(),
            bit_default,
            scoped: scoped.iter().map(|(s, r)| (s.to_string(), r.to_string())).collect(),
            scoped_source: HashMap::new(),
            npm: Default::default(),
            network: super::super::network::current(),
            hosts: Default::default(),
            bit_token: Some("test-token".into()),
            scopes: super::super::scope_registry::ScopePackages::new(&dir),
            tarballs: Default::default(),
        };
        (regs, dir)
    }

    /// pnpm's `new URL(tarball, registry)` for recorded tarballs
    #[test]
    fn tarball_urls_resolve_against_the_registry() {
        let base = "https://art.example.com/api/npm/npm";
        assert_eq!(resolve_url("https://cdn.example.com/a.tgz", base).as_deref(), Some("https://cdn.example.com/a.tgz"));
        assert_eq!(resolve_url("//cdn.example.com/a.tgz", base).as_deref(), Some("https://cdn.example.com/a.tgz"));
        assert_eq!(resolve_url("/files/a.tgz", base).as_deref(), Some("https://art.example.com/files/a.tgz"));
        assert_eq!(resolve_url("a/-/a-1.0.0.tgz", base).as_deref(), Some("https://art.example.com/api/npm/npm/a/-/a-1.0.0.tgz"));
        assert_eq!(resolve_url(" ", base), None);
        // (the registry's host as http: the registry's https; another host keeps its own scheme)
        assert_eq!(resolve_url("http://art.example.com/api/npm/npm/a/-/a-1.0.0.tgz", base).as_deref(), Some("https://art.example.com/api/npm/npm/a/-/a-1.0.0.tgz"));
        assert_eq!(resolve_url("http://cdn.example.com/a.tgz", base).as_deref(), Some("http://cdn.example.com/a.tgz"));
    }

    /// The packument's dist.tarball is where a download goes; only a non-standard one is recorded (pnpm's rule:
    /// compared without the protocol, `%2f` as `/`)
    #[test]
    fn known_tarballs_win_and_only_non_standard_ones_are_recorded() {
        let (regs, dir) = regs_with("https://art.example.com/npm", false, &[]);
        assert_eq!(regs.tarball_for("@s/p", "1.0.0"), ("https://art.example.com/npm/@s/p/-/p-1.0.0.tgz".to_string(), false));
        regs.remember_tarball("@s/p", "1.0.0", "http://art.example.com/npm/@s%2fp/-/p-1.0.0.tgz");
        assert_eq!(regs.tarball_for("@s/p", "1.0.0").0, "https://art.example.com/npm/@s%2fp/-/p-1.0.0.tgz");
        assert_eq!(regs.tarball_to_record("@s/p", "1.0.0"), None);
        regs.remember_tarball("@s/p", "1.0.0", "https://art.example.com/npm/-/@s/p-1.0.0.tgz");
        assert_eq!(regs.tarball_to_record("@s/p", "1.0.0").as_deref(), Some("https://art.example.com/npm/-/@s/p-1.0.0.tgz"));
        assert_eq!(regs.tarball_to_record("q", "1.0.0"), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Credentials only where configured for, or on the registry's own host: never to a tarball's other host
    #[test]
    fn a_registry_token_never_goes_to_another_host() {
        let (mut regs, dir) = regs_with("https://art.example.com/npm", false, &[]);
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join(".npmrc"), "//art.example.com/npm/:_authToken=secret\n").unwrap();
        let sys = super::super::npm_config::Inputs { env: vec![], home: dir.join("home"), cwd: ws.clone(), node: None, npm: None, windows: false, macos: false };
        regs.npm = super::super::npm_config::NpmConfig::from_inputs(&ws, &sys);
        let reg = "https://art.example.com/npm";
        assert_eq!(regs.auth_header("https://art.example.com/npm/-/@s/p-1.0.0.tgz", reg).as_deref(), Some("Bearer secret"));
        assert_eq!(regs.auth_header("https://art.example.com/files/p-1.0.0.tgz", reg).as_deref(), Some("Bearer secret"));
        assert_eq!(regs.auth_header("https://cdn.example.com/npm/p-1.0.0.tgz", reg), None);
        assert_eq!(regs.auth_header("https://art.example.com:8443/npm/p-1.0.0.tgz", reg), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Bit's registry as the default (proxying npm): every package's metadata and tarball from it, a Bit
    /// component's and npm's alike, with the bit.cloud token; a scope routed elsewhere goes there, without it.
    #[test]
    fn bit_default_serves_every_package_and_gets_the_token() {
        let (regs, dir) = regs_with(&bit_registry(), true, &[("@other", "https://other.example/npm")]);
        for name in ["@teambit/mdx.ui.mdx-scope-context", "react"] {
            assert_eq!(regs.registry_for(name), bit_registry());
            assert!(regs.from_npm(name), "{name}");
        }
        assert_eq!(regs.tarball_url("react", "18.2.0"), format!("{}/react/-/react-18.2.0.tgz", bit_registry()));
        assert_eq!(regs.registry_for("@other/util"), "https://other.example/npm");
        assert!(!regs.from_npm("@other/util"));
        assert!(regs.auth_header(&format!("{}/react", bit_registry()), &bit_registry()).is_some_and(|t| t == "Bearer test-token"));
        assert!(regs.auth_header("https://other.example/npm/@other%2Futil", "https://other.example/npm").is_none());
        // (a scope routed to node-registry.bit.cloud gets the token too, legacy's addAuthToScopedBitRegistries)
        assert!(regs.auth_header(&format!("{BIT_REGISTRY}/@acme%2Fx"), BIT_REGISTRY).is_some());
        assert!(regs.auth_header(&format!("{}/x", npm_registry()), &npm_registry()).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// npm's registry as configured, the ones legacy replaces with Bit's: unset, registry.npmjs.org with or without
    /// its trailing slash; never a custom one.
    #[test]
    fn which_defaults_are_npms() {
        for r in ["", "https://registry.npmjs.org", "https://registry.npmjs.org/"] {
            assert!(is_npm_registry(r), "{r}");
        }
        for r in ["https://artifactory.example/api/npm/npm", "https://registry.yarnpkg.com", "http://registry.npmjs.org"] {
            assert!(!is_npm_registry(r), "{r}");
        }
    }
}
