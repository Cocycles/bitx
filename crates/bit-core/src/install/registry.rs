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
/// The npm scopes of Bit's own packages on bit.cloud's registry: a company registry proxies node-registry.bit.cloud
/// for them (npm has only some of their versions, and other tarballs for some of those)
pub const BIT_CLOUD_SCOPES: &[&str] = &["@teambit", "@bitdev", "@bitdesign"];

/// What helps when Bit's packages can't come from `registry`, as said in messages: npm's own registry (bit.cloud's
/// left out - `BITX_BIT_CLOUD=off`, `installFromBitDevRegistry: false`) doesn't have the ones only on bit.cloud; a
/// company registry has to proxy bit.cloud for Bit's scopes
pub fn bit_cloud_scopes_hint(registry: &str) -> String {
    if is_npm_registry(registry) {
        return format!(
            "{registry} is npm's registry, which doesn't have Bit's packages that are only on bit.cloud, and bit.cloud's registry is off here (BITX_BIT_CLOUD=off or installFromBitDevRegistry: false): allow bit.cloud, or use a company registry that proxies {BIT_REGISTRY} for {}",
            BIT_CLOUD_SCOPES.join(", ")
        );
    }
    format!("{registry} has to proxy {BIT_REGISTRY} for {} (and npm for the rest)", BIT_CLOUD_SCOPES.join(", "))
}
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
    /// how each host's requests went this install ([`HostRecord`]): one that stopped answering is not asked again
    /// (`Registries::host_cut_off`)
    hosts: std::sync::Mutex<HashMap<String, HostRecord>>,
    /// requests in flight per host, and how many a host that rate-limited this install is given at once ([`Gate`])
    /// (shared with the turns handed out: a turn can outlive the call that took it - see `Downloader::fetch_within`)
    gates: std::sync::Arc<std::sync::Mutex<HashMap<String, Gate>>>,
    gate_freed: std::sync::Arc<std::sync::Condvar>,
    bit_token: Option<String>,
    /// the file remotes' components as packages: asked before any registry
    scopes: super::scope_registry::ScopePackages,
    /// `name@version` → where its tarball is: the packument's `dist.tarball` (read while resolving, or recorded in a
    /// dependency graph's or bit.lock's `resolution`), downloaded from as pnpm does (see `Registries::tarball_for`)
    tarballs: std::sync::Mutex<HashMap<String, String>>,
    /// `name@version`s whose tarball wasn't where it was looked for, and came from the packument's dist.tarball
    /// instead: a lockfile's record of where it is is rewritten (see `Registries::tarball_moved`)
    moved: std::sync::Mutex<std::collections::HashSet<String>>,
    /// `name@version` → the URL recorded on another host that couldn't serve its tarball, the registry's standing in
    /// (see `Downloader::fetch_into_store`), and how that host failed: only the recorded integrity is accepted from the
    /// registry
    stood_in: std::sync::Mutex<HashMap<String, (String, String)>>,
    /// `name@version`s this install takes from another machine's stored dependency graph, not from the workspace's own
    /// lock (see [`Registries::mark_seeded`])
    seeded: std::sync::Mutex<std::collections::HashSet<String>>,
    /// seeded `name@version`s whose recorded tarball couldn't be fetched and that the registry serves other bytes for:
    /// resolved again by the install (`name@version` → why), never installed against the recorded pin
    reresolve: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    /// `name@version` → the tarball pin bit.lock (or a dependency graph) recorded that this install replaced with the
    /// registry's, and why: reported, so a dropped pin is reviewed in bit.lock's diff, never silent
    pins_dropped: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    /// each package's tarball fetch this install made (see `Downloader::fetch_into_store`): shared by the install's
    /// passes, so a package is fetched once - not again by the next step that wants it
    fetched: FetchedTarballs,
    /// each packument this install fetched, by URL and accept header (see [`Packuments`]): shared by its resolve
    /// passes, the metadata a trimmed copy has to be read whole again for, and the integrity and tarball lookups
    packuments: Packuments,
    /// an install bitx runs for itself in ~/.bitx/runtime (Bit's runtime): its messages don't suggest the workspace's
    /// remedies
    bitx_tool: bool,
}

/// Whether a default registry is npm's, the one legacy replaces with Bit's: registry.npmjs.org (legacy compares with
/// `https://registry.npmjs.org/`, or that starting with the configured value, which may lack the trailing slash), or
/// the stand-in for npm's (`BITX_NPM_REGISTRY_URL`, tests).
fn is_npm_registry(uri: &str) -> bool {
    let uri = uri.trim();
    uri.is_empty() || uri == NPM_REGISTRY || format!("{NPM_REGISTRY}/").starts_with(uri) || uri.trim_end_matches('/') == npm_registry()
}

/// The workspace's `teambit.dependencies/dependency-resolver` config (null without one)
fn dependency_resolver_config(workspace_root: &Path) -> serde_json::Value {
    let ws_config = crate::workspace::Workspace::find(workspace_root).ok().and_then(|ws| ws.config().ok().flatten());
    ws_config.as_ref().map(|c| c["teambit.dependencies/dependency-resolver"].clone()).unwrap_or(serde_json::Value::Null)
}

/// The default registry ([`Registries::load`]), where it comes from, and whether it's Bit's put in place of npm's
fn default_registry_of(npm: &super::npm_config::NpmConfig, dr: &serde_json::Value) -> (String, String, bool) {
    let bit = bit_registry();
    let from_bit = dr["installFromBitDevRegistry"] != false
        // BITX_BIT_CLOUD=off: never ask bit.cloud's own registry (sandboxed runs, tests that must stay off
        // bit.cloud); a local stand-in for it (BITX_BIT_REGISTRY_URL on loopback) still answers, and Bit's
        // `registry` set to a company's registry (an Artifactory) stays the default as legacy has it
        && (crate::remote::cloud_url_allowed(&bit) || !crate::remote::is_cloud_registry_url(&bit));
    match npm.registry() {
        Some((r, s)) if !(from_bit && is_npm_registry(&r)) => (r, s, false),
        Some((_, s)) => (bit, format!("{}, in place of npm's registry set in {s}", bit_default_source()), true),
        None if from_bit => (bit, bit_default_source(), true),
        None => (npm_registry(), "npm's default".to_string(), false),
    }
}

/// Where `project`'s installs would fetch packages from when that isn't bit.cloud's own registry (None: it is) - its
/// default registry, or a scope route for one of [`BIT_CLOUD_SCOPES`]. Bit's release lockfile records bit.cloud's tarballs
/// (bit.cloud builds its own `@teambit/*`, `@bitdev/*` and `@pnpm/network.*` - npm's copies have other integrities,
/// some versions are on bit.cloud only), so it holds only for installs from bit.cloud's registry: a company registry
/// (an Artifactory proxying npm, even with Bit's scopes routed to bit.cloud) serves other bytes for some of them.
/// Read without [`Registries::load`]'s side effects (the network settings it installs).
pub fn not_bit_cloud(project: &Path) -> Option<String> {
    // (read once per project and process: `outdated()` asks on every command that may need the runtime - and again
    // once the project has an .npmrc of its own, or no longer has it: Bit's runtime's routes it to bit.cloud's registry)
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashMap<(PathBuf, bool), Option<String>>>> = std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    let key = (project.to_path_buf(), project.join(".npmrc").exists());
    if let Some(r) = seen.lock().unwrap().get(&key) {
        return r.clone();
    }
    let r = not_bit_cloud_with(project, &super::npm_config::Inputs::current());
    seen.lock().unwrap().insert(key, r.clone());
    r
}

fn not_bit_cloud_with(project: &Path, sys: &super::npm_config::Inputs) -> Option<String> {
    let npm = super::npm_config::NpmConfig::from_inputs(project, sys);
    let (default, ..) = default_registry_of(&npm, &dependency_resolver_config(project));
    let scoped = npm.scoped_registries();
    let stand_in = url_override("BITX_BIT_REGISTRY_URL");
    let on_bit = |url: &str| crate::remote::is_cloud_registry_url(url) || stand_in.as_deref() == Some(url.trim_end_matches('/'));
    std::iter::once(default).chain(BIT_CLOUD_SCOPES.iter().filter_map(|s| scoped.get(*s).map(|(r, _)| r.clone()))).find(|r| !on_bit(r))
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
        let dr = dependency_resolver_config(workspace_root);
        let sys = super::npm_config::Inputs::current();
        let npm = super::npm_config::NpmConfig::from_inputs(workspace_root, &sys);
        let globals = crate::remote::GlobalConfig::load();
        let network = super::network::install(super::network::Network::resolve(&npm, &sys, &dr, &|k| globals.get(k)));
        let (default, default_source, bit_default) = default_registry_of(&npm, &dr);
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
            gates: Default::default(),
            gate_freed: Default::default(),
            bit_token,
            scopes: super::scope_registry::ScopePackages::new(workspace_root),
            tarballs: Default::default(),
            moved: Default::default(),
            stood_in: Default::default(),
            seeded: Default::default(),
            reresolve: Default::default(),
            pins_dropped: Default::default(),
            fetched: current_install_fetches(),
            packuments: current_install_packuments(),
            bitx_tool: super::is_bitx_tool_install(workspace_root),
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

    /// The packages this install downloaded into the store so far (`name@version` → bytes): every pass and step of it.
    pub fn downloaded(&self) -> HashMap<String, usize> {
        self.fetched.downloaded()
    }

    /// The packuments this install fetched ([`Packuments`]).
    pub fn packuments(&self) -> &Packuments {
        &self.packuments
    }

    /// npm's configuration as read for this install.
    pub fn npm_config(&self) -> &super::npm_config::NpmConfig {
        &self.npm
    }

    /// The proxies, TLS and concurrency settings this install uses.
    pub fn network(&self) -> &super::network::Network {
        &self.network.settings
    }

    /// The host of `url` stopped answering: not asked again this install. A host that never answered, after
    /// [`HOST_CUT_OFF_AFTER`] connection-level failures in a row; one that answered earlier, only once it has failed
    /// at least [`stalled_after`] requests in a row below HTTP *and* answered nothing for [`HOST_STALLED_FOR`] - a
    /// registry overloaded for a moment (timeouts, dropped connections, a burst of 503s) keeps being asked, with each
    /// request's own retries and backoff. `in_flight`: how many requests the asking pool sends at once (downloads'
    /// and metadata's differ), so a stalled host is cut after about two rounds of timeouts whichever pool meets it.
    pub fn host_cut_off(&self, url: &str, in_flight: usize) -> Option<u32> {
        let host = super::npm_config::host_of(url)?;
        let hosts = self.hosts.lock().unwrap();
        let h = hosts.get(&host)?;
        let cut = match h.last_answer {
            None => h.failed >= HOST_CUT_OFF_AFTER && h.first_failure.is_some_and(|t| t.elapsed() >= HOST_CUT_OFF_FOR),
            Some(at) => h.failed >= stalled_after(in_flight) && at.elapsed() >= HOST_STALLED_FOR,
        };
        cut.then_some(h.failed)
    }


    /// Record how a request to `url` ended: answered (any HTTP status - a 5xx or a 429 is the registry answering, and
    /// is retried with backoff), or failed below HTTP (`connection_failed`: no connection, a timeout, a body that
    /// never finished - [`connection_level`]).
    pub fn note_connection(&self, url: &str, connection_failed: bool) {
        let Some(host) = super::npm_config::host_of(url) else { return };
        let mut hosts = self.hosts.lock().unwrap();
        let e = hosts.entry(host).or_default();
        if connection_failed {
            if e.failed == 0 {
                e.first_failure = Some(std::time::Instant::now());
            }
            e.failed += 1;
        } else {
            e.failed = 0;
            e.first_failure = None;
            e.last_answer = Some(std::time::Instant::now());
        }
    }

    /// A turn to send a request to `url`'s host: at once, unless the host rate-limited this install and already has as
    /// many requests in flight as it's given now ([`Registries::note_rate_limited`]). Given back when dropped.
    pub(crate) fn host_turn(&self, url: &str) -> HostTurn {
        let host = super::npm_config::host_of(url).unwrap_or_default();
        let mut gates = self.gates.lock().unwrap();
        loop {
            let g = gates.entry(host.clone()).or_default();
            if g.limit.is_none_or(|l| g.in_flight < l) {
                g.in_flight += 1;
                break;
            }
            gates = self.gate_freed.wait(gates).unwrap();
        }
        HostTurn { gates: self.gates.clone(), freed: self.gate_freed.clone(), host }
    }

    /// `url`'s host answered 429 (or 503 with a Retry-After): it's given half the requests it has in flight from now on,
    /// at least one, so the install stops hammering it. Logged (and shown on the progress line) at most every 10 s.
    pub(crate) fn note_rate_limited(&self, url: &str, wait: Duration) {
        let host = super::npm_config::host_of(url).unwrap_or_default();
        let mut gates = self.gates.lock().unwrap();
        let g = gates.entry(host.clone()).or_default();
        let now_limit = (g.in_flight / 2).max(1);
        g.limit = Some(g.limit.map_or(now_limit, |l| l.min(now_limit)));
        g.answered_since = 0;
        let due = g.said.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
        if due {
            g.said = Some(std::time::Instant::now());
            let line = format!("{host} is rate-limiting this install: waiting {} s, then {} request(s) at a time", wait.as_secs().max(1), g.limit.unwrap_or(1));
            crate::progress::log(&format!("registry: {line}"));
            let (phase, ..) = crate::progress::snapshot();
            if let Some(p) = phase {
                let base = p.split(" · rate-limited:").next().unwrap_or(&p).to_string();
                crate::progress::update(format!("{base} · rate-limited: {line}"));
            }
        }
    }

    /// `url`'s host answered (not a rate limit): one that rate-limited this install is given one more request at a
    /// time after twice as many answers as it's given now, back to no limit at [`RATE_LIMIT_RECOVERED`].
    pub(crate) fn note_answered(&self, url: &str) {
        let host = super::npm_config::host_of(url).unwrap_or_default();
        let mut gates = self.gates.lock().unwrap();
        let Some(g) = gates.get_mut(&host) else { return };
        let Some(l) = g.limit else { return };
        g.answered_since += 1;
        if g.answered_since >= 2 * l {
            g.answered_since = 0;
            g.limit = (l + 1 < RATE_LIMIT_RECOVERED).then_some(l + 1);
            if g.limit.is_none() {
                crate::progress::log(&format!("registry: {host} no longer rate-limits this install: requests at full speed again"));
            }
            self.gate_freed.notify_all();
        }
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
        // (the same scheme, host and port as Bit's registry, at or under its path, for the registry and the URL
        // alike: never `node-registry.bit.cloud.evil.com`, `node-registry.bit.cloud@evil.com` or another port)
        let bit = [bit_registry(), BIT_REGISTRY.to_string()];
        if bit.iter().any(|b| super::npm_config::under(registry, b) && super::npm_config::under(url, b)) {
            return self.bit_token.as_ref().map(|t| format!("Bearer {t}"));
        }
        None
    }

    /// `{registry}/{name}/-/{unscoped-name}-{version}.tgz`
    pub fn tarball_url(&self, name: &str, version: &str) -> String {
        let unscoped = name.rsplit('/').next().unwrap_or(name);
        let version = super::package_version(version);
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

    /// Whether `name@version`'s tarball came from somewhere else than first tried this install (a recorded URL, or
    /// the standard path, that didn't serve it): its lockfile entry says where it is now.
    pub fn tarball_moved(&self, name: &str, version: &str) -> bool {
        self.moved.lock().unwrap().contains(&format!("{name}@{version}"))
    }

    /// The tarball pins this install replaced with the registry's (`name@version: <pin> (<why>)`), sorted.
    pub fn pins_dropped(&self) -> Vec<String> {
        self.pins_dropped.lock().unwrap().iter().map(|(k, v)| format!("{k}: {v}")).collect()
    }

    /// The `name@version`s this install takes from another machine's stored dependency graph alone (nothing of the
    /// workspace's own - bit.lock, pnpm-lock.yaml - records them): one whose recorded tarball can't be fetched and that
    /// the registry serves other bytes for is resolved again (see [`Registries::reresolve`]), where one from the
    /// workspace's own lock fails.
    pub fn mark_seeded(&self, keys: impl IntoIterator<Item = String>) {
        self.seeded.lock().unwrap().extend(keys);
    }

    /// The seeded `name@version`s to resolve again from the registry, each with why.
    pub fn reresolve(&self) -> std::collections::BTreeMap<String, String> {
        self.reresolve.lock().unwrap().clone()
    }

    /// `name@version`'s integrity came from the registry (none was recorded with its pin): a tarball pinned on another
    /// host - or one the registry's packument says is elsewhere - is stale next to it and goes, as when the entry is
    /// resolved again; bit.lock then records the registry's (none for its standard path). `pinned`: the URL known
    /// before the lookup.
    pub fn drop_stale_pin(&self, name: &str, version: &str, pinned: &str) {
        let key = format!("{name}@{version}");
        let registry = self.registry_for(name);
        let mut tarballs = self.tarballs.lock().unwrap();
        let now = tarballs.get(&key).cloned();
        let off_host = super::npm_config::host_of(pinned) != super::npm_config::host_of(&registry);
        if now.as_deref() == Some(pinned) && !off_host {
            return;
        }
        if now.as_deref() == Some(pinned) {
            tarballs.remove(&key);
        }
        drop(tarballs);
        self.moved.lock().unwrap().insert(key.clone());
        self.pins_dropped.lock().unwrap().insert(key, format!("{pinned} (recorded without an integrity: the registry's integrity and tarball are used)"));
    }

    /// The tarball URL known for `name@version` to record in a lockfile entry: only one the registry's standard path
    /// isn't (pnpm's `toLockfileResolution`: compared without the protocol, `%2f` as `/`), so bit.lock stays as it
    /// was for every registry that serves the standard path.
    pub fn tarball_to_record(&self, name: &str, version: &str) -> Option<String> {
        let (url, known) = self.tarball_for(name, version);
        // (without the protocol, and without a registry's `user:pass@`: the packument's URLs carry none)
        let bare = |u: &str| super::npm_config::without_userinfo(u).replace("%2f", "/").replace("%2F", "/").split_once("://").map(|(_, r)| r.to_string()).unwrap_or_default();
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

/// A host's requests in flight, and its limit once it rate-limited this install (see `Registries::host_turn`).
#[derive(Default)]
struct Gate {
    in_flight: usize,
    /// None: no limit (the install's own concurrency is the only one)
    limit: Option<usize>,
    /// answers since the limit last moved
    answered_since: usize,
    /// when the rate limit was last logged
    said: Option<std::time::Instant>,
}

/// A request's turn at its host ([`Registries::host_turn`]): given back when dropped - by whatever thread ends up
/// running the request (it can be moved into one).
pub(crate) struct HostTurn {
    gates: std::sync::Arc<std::sync::Mutex<HashMap<String, Gate>>>,
    freed: std::sync::Arc<std::sync::Condvar>,
    host: String,
}

impl Drop for HostTurn {
    fn drop(&mut self) {
        if let Some(g) = self.gates.lock().unwrap().get_mut(&self.host) {
            g.in_flight = g.in_flight.saturating_sub(1);
        }
        self.freed.notify_all();
    }
}

/// The limit at which a host that rate-limited this install is given its requests without one again.
pub const RATE_LIMIT_RECOVERED: usize = 16;

/// How long a request a registry rate-limits (429, or 503 with a Retry-After) keeps being tried: its waits add up to
/// about this, past the usual [`ATTEMPTS`] - a registry several CI jobs share at once is waited out, not given up on.
pub const RATE_LIMIT_BUDGET: Duration = Duration::from_secs(120);

/// Whether a request's failure is the registry rate-limiting: a 429, or a 503 that says when to come back.
pub fn rate_limited(err: &str) -> bool {
    err.contains("responded with HTTP 429") || (err.contains("responded with HTTP 503") && err.contains("retry after "))
}

/// Whether a request that failed with `last` after `attempt` tries and `waited` in backoff is tried again: up to
/// [`ATTEMPTS`] tries, or, while the registry rate-limits it, until its waits reach [`RATE_LIMIT_BUDGET`].
pub fn try_again(attempt: u32, last: &str, waited: Duration) -> bool {
    if rate_limited(last) {
        return waited < RATE_LIMIT_BUDGET;
    }
    attempt < ATTEMPTS
}

/// How a host's requests went this install (see `Registries::host_cut_off`).
#[derive(Default)]
struct HostRecord {
    /// connection-level failures in a row (no answer since)
    failed: u32,
    /// when the current run of failures started
    first_failure: Option<std::time::Instant>,
    /// when it last answered (any HTTP status)
    last_answer: Option<std::time::Instant>,
}

/// How many times a registry request is made before its failure counts (the first try included).
pub const ATTEMPTS: u32 = 4;

/// Connection-level failures in a row, from a host that never answered this install, after which it isn't asked
/// again (see `Registries::host_cut_off`).
pub const HOST_CUT_OFF_AFTER: u32 = 24;

/// How long a host that never answered must have been failing before it's cut off (with [`HOST_CUT_OFF_AFTER`]): a
/// proxy that resets the first connections, then works, keeps being asked.
pub const HOST_CUT_OFF_FOR: Duration = Duration::from_secs(20);

/// The least connection-level failures in a row after which a host that did answer earlier in this install isn't
/// asked again (with [`HOST_STALLED_FOR`]): a registry or proxy that stopped answering - every request waits out its
/// timeouts, four tries each, which with thousands of packages took hours.
pub const HOST_STALLED_AFTER: u32 = 32;

/// Connection-level failures in a row before a host that answered earlier can be cut off: at least
/// [`HOST_STALLED_AFTER`], and two rounds of the requests the asking pool has in flight at once (a full round can time
/// out together, as one wave).
pub fn stalled_after(in_flight: usize) -> u32 {
    HOST_STALLED_AFTER.max(2 * in_flight as u32)
}

/// How long a host that answered earlier must have answered nothing before it can be cut off.
pub const HOST_STALLED_FOR: std::time::Duration = std::time::Duration::from_secs(90);

/// What an install's tarball fetches came to, by `name@version integrity`: the aspects' planning, the planned
/// packages' download before the plan reads them and the install's own download each want a package, and a package
/// another step fetched (or failed to) isn't fetched again - a private package the registry answers 404 for was asked
/// three times, each with its retries. A failure below HTTP isn't kept (no answer this time: the install's slower
/// pass tries those again), nor a success whose package left the store.
#[derive(Clone, Default)]
pub struct FetchedTarballs(std::sync::Arc<std::sync::Mutex<HashMap<String, Fetched>>>);

#[derive(Clone)]
struct Fetched {
    /// fetched accepting the registry's published integrity (`--accept-registry-integrity`)
    accept_published: bool,
    /// a failure: its message, and what a [`Decided`] failure settled about it (not found or not), kept as it was
    result: std::result::Result<(usize, Option<String>), (String, Option<bool>)>,
}

impl FetchedTarballs {
    /// The fetch of `key` this install already made, as it came - unless it can come out otherwise now: a success whose
    /// package is gone from the store, or an integrity failure without accepting the registry's integrity, asked now
    /// accepting it.
    fn replay(&self, key: &str, store: &Store, accept_published: bool) -> Option<Result<(usize, Option<String>)>> {
        let f = self.0.lock().unwrap().get(key).cloned()?;
        match f.result {
            // (a success that accepted the registry's integrity isn't one for a fetch that doesn't: that fetch fails
            // as it would have, and `--accept-registry-integrity` decides it)
            Ok((_, Some(_))) if !accept_published && f.accept_published => None,
            Ok((n, published)) => {
                let stored = published.clone().unwrap_or_else(|| key.rsplit(' ').next().unwrap_or_default().to_string());
                store.has(&stored).then_some(Ok((n, published)))
            }
            Err((e, _)) if accept_published && !f.accept_published && e.contains("integrity check failed") => None,
            // (what a [`Decided`] failure settled stays settled: a private package bit.cloud answers 400 for, its
            // metadata 404, is left out by every step that asks - not failed by the second for its first status)
            Err((e, Some(true))) => Some(Err(Decided::not_found(e))),
            Err((e, Some(false))) => Some(Err(Decided::failure(e))),
            Err((e, None)) => Some(Err(anyhow!(e))),
        }
    }

    fn record(&self, key: String, accept_published: bool, r: &Result<(usize, Option<String>)>) {
        let result = match r {
            Ok(v) => Ok(v.clone()),
            Err(e) => {
                let msg = format!("{e:#}");
                if connection_level(&msg) || e.chain().any(|c| c.is::<Unsettled>()) {
                    return;
                }
                Err((msg, e.chain().find_map(|c| c.downcast_ref::<Decided>()).map(|d| d.not_found)))
            }
        };
        self.0.lock().unwrap().insert(key, Fetched { accept_published, result });
    }

    /// The packages this install downloaded into the store - its planning's fetches (to read a manifest, an aspect's
    /// files) as well as the fetch step's: `name@version` → bytes.
    fn downloaded(&self) -> HashMap<String, usize> {
        self.0.lock().unwrap().iter().filter_map(|(k, f)| Some((k.split(' ').next()?.to_string(), f.result.as_ref().ok().map(|(n, _)| *n)?))).collect()
    }
}

thread_local! {
    /// The fetches of the install running on this thread (see [`install_fetches`]).
    static INSTALL_FETCHES: std::cell::RefCell<Option<FetchedTarballs>> = const { std::cell::RefCell::new(None) };
    /// The packuments of the install running on this thread (see [`install_fetches`]).
    static INSTALL_PACKUMENTS: std::cell::RefCell<Option<Packuments>> = const { std::cell::RefCell::new(None) };
}

/// One install's tarball fetches and packuments, shared by every `Registries` loaded on this thread until the guard
/// drops: an install's passes each load their own.
pub fn install_fetches() -> InstallFetchesGuard {
    let previous = INSTALL_FETCHES.with(|c| c.borrow().clone());
    INSTALL_FETCHES.with(|c| *c.borrow_mut() = Some(previous.clone().unwrap_or_default()));
    let previous_packuments = INSTALL_PACKUMENTS.with(|c| c.borrow().clone());
    INSTALL_PACKUMENTS.with(|c| *c.borrow_mut() = Some(previous_packuments.clone().unwrap_or_default()));
    InstallFetchesGuard(previous, previous_packuments)
}

/// Ends what [`install_fetches`] began (an install inside another's keeps the outer one's).
pub struct InstallFetchesGuard(Option<FetchedTarballs>, Option<Packuments>);

impl Drop for InstallFetchesGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        INSTALL_FETCHES.with(|c| *c.borrow_mut() = previous);
        let previous = self.1.take();
        INSTALL_PACKUMENTS.with(|c| *c.borrow_mut() = previous);
    }
}

fn current_install_fetches() -> FetchedTarballs {
    INSTALL_FETCHES.with(|c| c.borrow().clone()).unwrap_or_default()
}

fn current_install_packuments() -> Packuments {
    INSTALL_PACKUMENTS.with(|c| c.borrow().clone()).unwrap_or_default()
}

/// The packuments an install fetched, by URL and accept header: each comes from the registry once per install - not
/// again by its next resolve pass, nor when metadata trimmed to the versions one level asked for has to be read whole
/// for a later range (ansi-styles ^4, then ^3), nor by the integrity and tarball lookups. A request for one being
/// fetched waits for it (single flight).
///
/// The documents (the slim form an install reads: `SlimPackument`) are kept on disk, not in memory - one file each in
/// a directory of the install's own under the system's temp directory, removed when the install ends: whole documents
/// held for thousands of packages took a cold install to 9.6 GB, and each resolve pass keeps only its trimmed copy.
/// A failure is kept only when it's the registry's answer for good ([`definitive`]: not found, not allowed); no answer,
/// a rate limit or a server error is asked again by the next lookup, as [`FetchedTarballs`] does.
#[derive(Clone, Default)]
pub struct Packuments(std::sync::Arc<PackumentsInner>);

#[derive(Default)]
struct PackumentsInner {
    entries: std::sync::Mutex<HashMap<String, Packument>>,
    done: std::sync::Condvar,
    /// the directory the documents are written to (made on first use)
    dir: std::sync::OnceLock<Option<PathBuf>>,
    written: std::sync::atomic::AtomicUsize,
}

enum Packument {
    /// being fetched: wait for it
    InFlight,
    /// the slim document, as JSON
    OnDisk(PathBuf),
    /// the registry's answer for good: the error's text
    Failed(String),
}

impl Drop for PackumentsInner {
    fn drop(&mut self) {
        if let Some(Some(dir)) = self.dir.get() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Takes a key's in-flight mark away if its fetch never recorded an outcome (a panic): the waiters fetch themselves.
struct InFlight<'a>(&'a PackumentsInner, &'a str, bool);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.2 {
            let mut m = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(m.get(self.1), Some(Packument::InFlight)) {
                m.remove(self.1);
            }
            self.0.done.notify_all();
        }
    }
}

impl Packuments {
    /// The packument `key` (URL and accept header) as this install fetched it, else `fetch`ed now and kept; and whether
    /// it was kept already.
    pub fn get_or_fetch(&self, key: &str, fetch: impl FnOnce() -> Result<serde_json::Value>) -> (Result<serde_json::Value>, bool) {
        let inner = &*self.0;
        {
            let mut m = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match m.get(key) {
                    Some(Packument::InFlight) => m = inner.done.wait(m).unwrap_or_else(|e| e.into_inner()),
                    Some(Packument::Failed(e)) => return (Err(anyhow!("{e}")), true),
                    Some(Packument::OnDisk(path)) => {
                        let path = path.clone();
                        drop(m);
                        match read_packument(&path) {
                            Ok(v) => return (Ok(v), true),
                            // (its file gone - a temp directory cleaned under the install: fetched again)
                            Err(_) => {
                                m = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
                                if matches!(m.get(key), Some(Packument::OnDisk(p)) if *p == path) {
                                    m.remove(key);
                                }
                            }
                        }
                    }
                    None => {
                        m.insert(key.to_string(), Packument::InFlight);
                        break;
                    }
                }
            }
        }
        let mut flight = InFlight(inner, key, false);
        let r = fetch();
        let kept = match &r {
            Ok(v) => self.write(v).map(Packument::OnDisk),
            Err(e) => Some(format!("{e:#}")).filter(|m| definitive(m)).map(Packument::Failed),
        };
        let mut m = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
        match kept {
            Some(p) => m.insert(key.to_string(), p),
            None => m.remove(key),
        };
        flight.2 = true;
        drop(m);
        inner.done.notify_all();
        (r, false)
    }

    /// Forget `key`: the next lookup fetches it again (a document kept from before a version was published).
    pub fn forget(&self, key: &str) {
        let mut m = self.0.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Packument::OnDisk(p)) = m.get(key) {
            let _ = fs::remove_file(p);
        }
        if !matches!(m.get(key), Some(Packument::InFlight)) {
            m.remove(key);
        }
    }

    /// `doc` written to the install's directory (None: it couldn't be - not kept then)
    fn write(&self, doc: &serde_json::Value) -> Option<PathBuf> {
        let inner = &*self.0;
        let dir = inner
            .dir
            .get_or_init(|| {
                sweep_packument_dirs(&std::env::temp_dir());
                let d = std::env::temp_dir().join(format!("bitx-packuments-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
                fs::create_dir_all(&d).ok().map(|_| d)
            })
            .as_ref()?;
        let path = dir.join(format!("{}.json", inner.written.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let file = fs::File::create(&path).ok()?;
        let mut w = std::io::BufWriter::new(file);
        if serde_json::to_writer(&mut w, doc).is_err() || std::io::Write::flush(&mut w).is_err() {
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(path)
    }

    /// How many packuments are kept (tests)
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.entries.lock().unwrap().values().filter(|p| !matches!(p, Packument::InFlight)).count()
    }
}

/// Removes what an install that didn't end (Ctrl-C, killed, out of memory: its [`Packuments`] never dropped) left in
/// `tmp`: each `bitx-packuments-<pid>-<id>` whose process is gone.
fn sweep_packument_dirs(tmp: &Path) {
    let Ok(entries) = fs::read_dir(tmp) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("bitx-packuments-").and_then(|r| r.split('-').next()).and_then(|p| p.parse::<u32>().ok()) else { continue };
        // (a pid that isn't one - 0, past i32 - is left: kill(2) would read it as a process group)
        if pid > 0 && pid <= i32::MAX as u32 && pid != std::process::id() && !super::process_alive(pid) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

fn read_packument(path: &Path) -> Result<serde_json::Value> {
    Ok(serde_json::from_reader(std::io::BufReader::new(fs::File::open(path)?))?)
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

/// Whether reading a response's body failed for its connection: closed before the body's length came, reset or
/// aborted, stalled past a timeout - not a body over the size limit, nor one that isn't JSON.
fn body_cut(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::*;
    matches!(kind, UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe | TimedOut)
}

/// A JSON body cut off part-way ([`body_cut`]): "broke off", which [`transient`] tries again and [`connection_level`]
/// counts as no answer - as a tarball's download that broke off is. (ureq says "Peer disconnected" for a connection
/// closed or reset before the body's length came, which neither recognized: a packument cut once failed the install.)
fn broke_off(url: &str, e: &dyn std::fmt::Display) -> anyhow::Error {
    anyhow!("{url}: the response broke off: {e}")
}

/// A JSON response's body (at most 256 MB), a cut one "broke off" ([`broke_off`]).
fn json_body(resp: &mut ureq::http::Response<ureq::Body>, url: &str) -> Result<serde_json::Value> {
    resp.body_mut().with_config().limit(256 * 1024 * 1024).read_json().map_err(|e| match e {
        ureq::Error::Io(io) if body_cut(io.kind()) => broke_off(url, &io),
        // a body without a Content-Length (chunked) is parsed as it streams: a cut there is the parser's I/O error
        ureq::Error::Json(j) if j.io_error_kind().is_some_and(body_cut) => broke_off(url, &j),
        e => anyhow!(e),
    })
}

/// Whether a request's failure is its host's name not resolving (no DNS record, no DNS server answering) - the
/// operating system's resolver errors as the HTTP client reports them on macOS, Linux and Windows.
pub fn dns_failure(err: &str) -> bool {
    let e = err.to_lowercase();
    ["failed to lookup address", "nodename nor servname", "name or service not known", "no such host is known", "temporary failure in name resolution", "no address associated with hostname", "dns error", "getaddrinfo"]
        .iter()
        .any(|m| e.contains(m))
}

/// Whether a registry request's failure is worth another try: no answer in time, a connection refused or cut off,
/// the registry's rate limit (429), a request it couldn't take right now (408, 409 - bit.cloud's registry answered one
/// for a package mid-update -, 425) or a server error (5xx, an overloaded proxy's 502/503/504) - not an answer that
/// stays the same (404, a refused token). One still failing after the retries fails the install: only a definitive
/// answer leaves a package out.
pub fn transient(err: &str) -> bool {
    if let Some(status) = err.split("HTTP ").nth(1).and_then(|r| r.get(..3)).and_then(|c| c.parse::<u16>().ok()) {
        // (a 400 from a registry that isn't bit.cloud answering a token-less request: a proxy's hiccup as often as
        // not - retried, then it fails the install; see `definitive`)
        return matches!(status, 408 | 409 | 425 | 429) || status >= 500 || (status == 400 && !definitive(err));
    }
    let e = err.to_lowercase();
    ["timed out", "timeout", "no complete response", "connection", "broke off", "reset", "broken pipe", "unexpected eof", "dns", "lookup", "temporarily", "network", "io error", "io:", "os error", "tls"]
        .iter()
        .any(|m| e.contains(m))
}

/// The HTTP status a request's failure reports (`… responded with HTTP 404 …`), if it got that far.
pub fn http_status(err: &str) -> Option<u16> {
    err.split(" responded with HTTP ").nth(1).and_then(|r| r.get(..3)).and_then(|c| c.parse::<u16>().ok())
}

/// Whether a request's failure is a host name that doesn't exist (no DNS record): asked again it fails the same, so
/// it isn't retried - unlike a resolver that didn't answer this time ("temporary failure in name resolution").
pub fn dns_no_such_host(err: &str) -> bool {
    let e = err.to_lowercase();
    ["nodename nor servname", "name or service not known", "no such host is known", "no address associated with hostname"].iter().any(|m| e.contains(m))
}

/// Whether a registry's answer says for good that a package isn't there for this install: not found (404, 410), or not
/// allowed (401, 403, and bit.cloud's 400 for a private package asked without a token - `status_error` adds its
/// hint then). Any other failure is not an answer about the package: another registry's 400 is retried, then fails.
pub fn definitive(err: &str) -> bool {
    let status = err.split(" responded with HTTP ").nth(1).and_then(|r| r.get(..3)).and_then(|c| c.parse::<u16>().ok());
    match status {
        Some(400) => err.contains(&not_logged_in_hint()),
        Some(s) => matches!(s, 401 | 403 | 404 | 410),
        None => false,
    }
}

/// A package fetch's failure whose not-found question was settled where it was put together, from the status of the
/// request that decides it - not from the first status its text quotes. The registry's answer that the package isn't
/// there though not a 404 for the request itself (bit.cloud's 400 for the tarball of a private package the token can't
/// read, its metadata answered 404; the registry standing in for a pinned host answering 404 or 410); or a failure
/// joining several requests' answers, decided by the one that counts (the alternate tarball's, not the first URL's 404).
#[derive(Debug)]
pub struct Decided {
    message: String,
    not_found: bool,
}

impl Decided {
    /// The registry's answer that the package isn't there: left out of the install and listed ([`not_found`]).
    pub fn not_found(message: String) -> anyhow::Error {
        anyhow::Error::new(Decided { message, not_found: true })
    }

    /// A failure that isn't the package not being there, whatever statuses its text quotes: it fails the install.
    pub fn failure(message: String) -> anyhow::Error {
        anyhow::Error::new(Decided { message, not_found: false })
    }
}

impl std::fmt::Display for Decided {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Decided {}

/// A fetch's failure that isn't settled for the install: the tarball's failure when its metadata didn't answer. Reported
/// as it is (the same text), but not kept for the install's later steps ([`FetchedTarballs`]).
#[derive(Debug)]
struct Unsettled(String);

impl std::fmt::Display for Unsettled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unsettled {}

/// Whether a package's fetch failed with the registry saying it isn't there: what a [`Decided`] failure says, else the
/// request's HTTP status 404 - not a mismatched integrity (whose fallback lookups may answer 404 too: that one stays an
/// error, `--accept-registry-integrity` decides it), nor another status, nor no answer.
pub fn not_found(e: &anyhow::Error) -> bool {
    if let Some(d) = e.chain().find_map(|c| c.downcast_ref::<Decided>()) {
        return d.not_found;
    }
    let msg = format!("{e:#}");
    !msg.contains("integrity check failed") && http_status(&msg) == Some(404)
}

/// Whether a request's failure is bit.cloud's registry answering HTTP 400 for a tarball - a private package the token
/// can't read when its metadata answers 404 too (`Downloader::get_bytes` asks before it retries one).
fn bit_registry_tarball_400(err: &str) -> bool {
    let Some((head, _)) = err.split_once(" responded with HTTP ") else { return false };
    let url = head.rsplit(char::is_whitespace).next().unwrap_or(head);
    http_status(err) == Some(400) && on_bit_registry(url) && url.contains("/-/")
}

/// The packument URL of a tarball on `registry` (`{registry}/@scope/name/-/name-1.0.0.tgz` → `{registry}/@scope%2Fname`).
fn packument_of_tarball(registry: &str, url: &str) -> Option<String> {
    let rest = url.strip_prefix(registry.trim_end_matches('/'))?.strip_prefix('/')?;
    let (name, _) = rest.split_once("/-/")?;
    (!name.is_empty()).then(|| format!("{}/{}", registry.trim_end_matches('/'), name.replacen('/', "%2F", 1)))
}

/// Whether a tarball's failure (`err`, for `url`) is bit.cloud's registry saying the package is private and not for
/// this install: HTTP 400 for the tarball, on bit.cloud's registry, with the package's metadata answered 404 (`meta`,
/// what bit.cloud answers for metadata the token can't read - or no package at all). Not another registry's 400, nor
/// a 400 for a package whose metadata comes (or fails otherwise).
pub fn private_on_bit_registry(url: &str, err: &str, meta: &str) -> bool {
    on_bit_registry(url) && http_status(err) == Some(400) && http_status(meta) == Some(404)
}

/// The wait before retry `attempt` (1 = the first retry) of a request that failed with `err`: doubling from half a
/// second (a rate limit from two seconds), with up to half of it again at random so concurrent requests don't retry in
/// step, never past 30 s - or the registry's own `Retry-After` when it sent one (at most 60 s).
pub fn backoff(attempt: u32, err: &str) -> Duration {
    const MAX_MS: u64 = 30_000;
    if let Some(secs) = err.split("retry after ").nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse::<u64>().ok()) {
        // (a little at random on top, so the requests it held back don't all come back in the same instant)
        let jitter = (uuid::Uuid::new_v4().as_u128() as u64) % 500;
        return Duration::from_millis((secs * 1000).min(60_000) + jitter);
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

/// Whether `url` is bit.cloud's own registry: node-registry.bit.cloud, or its loopback stand-in
/// (`BITX_BIT_REGISTRY_URL`) - not a company registry Bit's `registry` setting names.
pub fn is_bit_cloud_registry(url: &str) -> bool {
    std::iter::once(BIT_REGISTRY.to_string()).chain(url_override("BITX_BIT_REGISTRY_URL")).any(|b| super::npm_config::under(url, &b))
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
    let message = format!("{}{hint}", msg.replace(hint.as_str(), ""));
    // (what a [`Decided`] failure settled stays settled)
    match e.chain().find_map(|c| c.downcast_ref::<Decided>()) {
        Some(d) if d.not_found => Decided::not_found(message),
        Some(_) => Decided::failure(message),
        None => anyhow!(message),
    }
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
    // (a host whose name doesn't resolve - a company registry looked up off its network - isn't one cutting
    // connections: said as it is)
    let of_host: Vec<&String> = failures.iter().filter(|f| f.contains(host.as_str())).collect();
    // (the configured registry standing in for its pinned tarballs refused the request: credentials, not the network)
    let refused = of_host.iter().find_map(|f| ["401", "403"].into_iter().find(|s| f.contains(&format!("either: it answered {s}"))));
    let dns = of_host.iter().any(|f| dns_failure(f));
    let why = match (dns, refused) {
        (true, None) => "its name doesn't resolve (DNS lookup failed): a host only reachable inside a company network or VPN".to_string(),
        (true, Some(s)) => format!("its name doesn't resolve (DNS lookup failed), and the configured registry refused the request in its place (it answered {s}: its credentials are missing or not accepted)"),
        (false, Some(s)) => format!("connections to it fail, and the configured registry refused the request in its place (it answered {s}: its credentials are missing or not accepted)"),
        (false, None) => "connections are being cut".to_string(),
    };
    let mut lines = vec![format!(
        "couldn't reach {host} ({n} {}): {why}. Is a registry or proxy configured for npm that bitx didn't find? bitx uses: registry {}/ (from {source})",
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
        let key = format!("{name}@{version} {integrity}");
        if let Some(r) = regs.fetched.replay(&key, store, accept_published) {
            return r;
        }
        // a tarball's URL, a git repository's commit (see `remote`)
        let r = if super::remote::is_remote_version(version) {
            self.fetch_remote(regs, store, version, integrity).map(|n| (n, None)).with_context(|| format!("fetching {name}@{version}"))
        } else {
            self.fetch_into_store_from_any(regs, store, name, version, integrity, accept_published).map_err(hint_once)
        };
        regs.fetched.record(key, accept_published, &r);
        r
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
        // `auth_header`). Not when the registry's host is cut off, or didn't answer: its packument wouldn't come either.
        // A tarball recorded on another host (a company registry) that can't be reached from here - no DNS, no route,
        // no answer - or that answers it's gone (404, 410) is the same package from the configured registry: its
        // packument's dist.tarball, else the standard path, verified against the same recorded integrity. That's what
        // legacy's install gets when it resolves the version again from the registry (its lockfile entry then records
        // no tarball), and what bitx records too - each such pin reported. Not for a host that refused the request
        // (401, 403: its credentials are the fix), nor one that failed otherwise (5xx: retried, then an error)
        let off_host = super::npm_config::host_of(&url).is_some() && super::npm_config::host_of(&url) != super::npm_config::host_of(&registry);
        let first = match first {
            Err(e) if off_host && !integrity_failed(&e) => {
                let msg = format!("{e:#}");
                let host = super::npm_config::host_of(&url).unwrap_or_default();
                let below_http = connection_level(&msg);
                let why = match http_status(&msg) {
                    _ if below_http && dns_failure(&msg) => Some(format!("{host} doesn't resolve")),
                    _ if below_http => Some(format!("{host} couldn't be reached")),
                    Some(s @ (404 | 410)) => Some(format!("{host} answered HTTP {s}")),
                    _ => None,
                };
                match (why, http_status(&msg)) {
                    (None, Some(401 | 403)) => Err(anyhow!(
                        "{msg}: {host} refused the request - its credentials are missing or not accepted. Configure them for {host} in .npmrc (//{host}/:_authToken=…); the registry's are never sent there"
                    )),
                    (None, _) => Err(e),
                    (Some(_), _) if regs.host_cut_off(&registry, regs.network().tarball_concurrency()).is_some() => Err(e),
                    (Some(why), _) => self.stand_in(regs, store, &registry, name, version, integrity, &url, &why, e, below_http),
                }
            }
            // (not after a failure below HTTP: the registry's host - the packument's too - isn't answering, and asking
            // it again only adds to what a resetting registry is sent)
            Err(e) if !integrity_failed(&e) && !connection_level(&format!("{e:#}")) && regs.host_cut_off(&registry, regs.network().tarball_concurrency()).is_none() => match self.packument_tarball(regs, &registry, name, version) {
                Ok(Some(alt)) if alt != url => {
                    regs.remember_tarball(name, version, &alt);
                    // (not found or not by the alternate's own answer: the first URL's 404 says nothing once the
                    // packument names another - a 5xx from the alternate fails the install with its error)
                    let r = self.fetch_from(regs, store, &registry, &alt, integrity).map_err(|t| {
                        let message = format!("{e:#}; {alt}: {t:#}");
                        if not_found(&t) { Decided::not_found(message) } else { Decided::failure(message) }
                    });
                    if r.is_ok() {
                        regs.moved.lock().unwrap().insert(format!("{name}@{version}"));
                    }
                    r
                }
                // bit.cloud's registry answers 400 for the tarball of a private package the token can't read, and 404
                // for its metadata: not there for this install, as a 404 for the tarball would say - left out and
                // listed, like any version the registry doesn't have. Only there: another registry's 400, or a 400
                // for a package whose metadata it serves, is no answer about the package and still fails the install
                Err(m) if private_on_bit_registry(&url, &format!("{e:#}"), &format!("{m:#}")) => {
                    Err(Decided::not_found(format!("{e:#}; its metadata: {m:#} (bit.cloud's registry answers so for a private package this token can't read)")))
                }
                // (the metadata didn't answer: the tarball's failure - a 404 leaves the package out - holds for this
                // step only; a later step asks again, and may find the tarball the metadata names)
                Err(m) if !not_found(&m) => Err(anyhow::Error::new(Unsettled(format!("{e:#}")))),
                _ => Err(e),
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
                // (the registry standing in for a tarball recorded on another host: only the recorded integrity will do
                // - other bytes under the name and version are another package, a private one's public namesake as
                // like as not, never accepted in its place)
                let key = format!("{name}@{version}");
                let pinned = regs.stood_in.lock().unwrap().get(&key).cloned();
                if let Some((pinned, why)) = pinned {
                    let host = super::npm_config::host_of(&pinned).unwrap_or_default();
                    // (an entry another machine's stored graph recorded - nothing of this workspace's vouches for it: not
                    // installed against its pin either, but resolved again from the registry, as a fresh install
                    // resolves it - see `install::install_passes`. The workspace's own lock stays strict)
                    if regs.seeded.lock().unwrap().contains(&key) {
                        regs.reresolve.lock().unwrap().insert(key, format!("{why}, and {registry} serves another tarball under its name and version"));
                    }
                    return Err(anyhow!(
                        "{e:#}: the recorded tarball's host ({host}) didn't serve it, and {registry} serves another tarball under its name and version ({published}) - not installed in its place"
                    ));
                }
                if !accept_published && regs.bitx_tool {
                    return Err(anyhow!(
                        "{e:#}: the recorded integrity is Bit's release's (bit.cloud's tarball); {registry} serves another ({published}). \
                         Bit's runtime installs from the registry npm is configured with: {}",
                        bit_cloud_scopes_hint(&registry)
                    ));
                }
                if !accept_published {
                    return Err(anyhow!("{}", integrity_mismatch_message(&format!("{e:#}"), &published)));
                }
                let n = self
                    .fetch_from(regs, store, &registry, &regs.tarball_for(name, version).0, &published)
                    .map_err(|r| anyhow!("{e:#}; against the registry's integrity: {r:#}"))?;
                Ok((n, Some(published)))
            }
            Err(e) => Err(e),
        }
    }

    /// The registry's tarball for `name@version` in place of the one recorded at `pinned` (another host, which failed
    /// with `e` - `why` says how): the packument's dist.tarball, else the standard path, against the recorded
    /// integrity. Remembered (and the pin reported as dropped) only once it served the package; a failure is the
    /// pinned host's when that host couldn't be reached and the registry hasn't the version either - an unreachable
    /// host, as without the registry, never a package the registry "couldn't find" left out of the install.
    #[allow(clippy::too_many_arguments)]
    fn stand_in(&self, regs: &Registries, store: &Store, registry: &str, name: &str, version: &str, integrity: &str, pinned: &str, why: &str, e: anyhow::Error, below_http: bool) -> Result<usize> {
        let key = format!("{name}@{version}");
        // (only the recorded integrity is accepted from the registry from now on: see the integrity branch)
        regs.stood_in.lock().unwrap().entry(key.clone()).or_insert_with(|| (pinned.to_string(), why.to_string()));
        let alt = self
            .dist_tarball(regs, registry, name, version)
            .filter(|u| u != pinned)
            .unwrap_or_else(|| regs.tarball_url(name, version));
        if alt == pinned {
            return Err(e);
        }
        match self.fetch_from(regs, store, registry, &alt, integrity) {
            Ok(n) => {
                regs.remember_tarball(name, version, &alt);
                regs.moved.lock().unwrap().insert(key.clone());
                regs.pins_dropped.lock().unwrap().insert(key, format!("{pinned} ({why}; the registry's tarball matched the recorded integrity)"));
                Ok(n)
            }
            // (the registry's status as a bare number: this failure is the pinned host's, not a "not found")
            Err(t) if below_http && definitive(&format!("{t:#}")) => {
                let status = http_status(&format!("{t:#}")).map(|s| s.to_string()).unwrap_or_default();
                Err(anyhow!("{e:#} (the configured registry {registry} doesn't serve {name}@{version} either: it answered {status})"))
            }
            Err(t) if below_http => Err(anyhow!("{e:#}; {alt}: {t:#}")),
            // the pinned host answered 404/410, and so did the registry: not found on either - left out as such (by the
            // registry's own status: the pinned host's 410 first in the text is no reason to fail), with a word on the
            // credentials an Artifactory-style registry answers 404 without. Only the recorded integrity was accepted
            // from the registry: a private package is never replaced by another under its name
            Err(t) if !format!("{t:#}").contains("integrity check failed") && matches!(http_status(&format!("{t:#}")), Some(404 | 410)) => {
                let host = super::npm_config::host_of(pinned).unwrap_or_default();
                Err(Decided::not_found(format!(
                    "{e:#}; {alt}: {t:#} (an Artifactory-style registry answers 404 to a request it isn't authorised for: this may be missing credentials for {host})"
                )))
            }
            // the pinned host answered 404/410 and the registry failed otherwise (5xx after its retries, a refused
            // token): the registry's failure, without the pinned host's status - not a package the registries "couldn't
            // find", left out of the install
            Err(t) => {
                let status = http_status(&format!("{e:#}")).map(|s| s.to_string()).unwrap_or_default();
                Err(anyhow!("{t:#} (the registry stood in for {pinned}, which its host no longer serves: it answered {status})"))
            }
        }
    }

    /// Whether the packument of the tarball at `url` (on `registry`) answers HTTP 404.
    fn packument_404(&self, regs: &Registries, registry: &str, url: &str) -> bool {
        let Some(packument) = packument_of_tarball(registry, url).or_else(|| packument_of_tarball(&bit_registry(), url)) else { return false };
        match self.packument_within(regs, registry, &packument, ABBREVIATED_METADATA, Duration::from_secs(120)) {
            Err(m) => http_status(&format!("{m:#}")) == Some(404),
            Ok(_) => false,
        }
    }

    /// A version's `dist.tarball` from its packument (resolved against the registry when relative), on any host
    fn dist_tarball(&self, regs: &Registries, registry: &str, name: &str, version: &str) -> Option<String> {
        self.packument_tarball(regs, registry, name, version).ok().flatten()
    }

    /// [`Downloader::dist_tarball`], or why the packument didn't come.
    fn packument_tarball(&self, regs: &Registries, registry: &str, name: &str, version: &str) -> Result<Option<String>> {
        let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
        let v = self.packument_with_version(regs, registry, &url, version, Duration::from_secs(120))?;
        Ok(v["versions"][version]["dist"]["tarball"].as_str().and_then(|t| resolve_url(t, registry)))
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
        let mut waited = Duration::ZERO;
        let mut attempt = 0;
        loop {
            if let Some(e) = &last {
                let e = format!("{e:#}");
                if !try_again(attempt, &e, waited) {
                    break;
                }
                let wait = backoff(attempt, &e);
                if rate_limited(&e) {
                    regs.note_rate_limited(&url, wait);
                }
                std::thread::sleep(wait);
                waited += wait;
            }
            attempt += 1;
            // a host that cut every connection so far: not asked again (an install of 1,400 packages would otherwise
            // spend minutes retrying each against a network that blocks it)
            if let Some(n) = regs.host_cut_off(&url, regs.network().tarball_concurrency()) {
                let why = last.as_ref().map(|e| format!("{e:#}")).unwrap_or_else(|| "earlier connections failed".into());
                return Err(anyhow!("{url}: connection not attempted: {n} connections to its host in a row failed ({})", why.rsplit(": ").next().unwrap_or(&why)));
            }
            let mut req = self.agent(&url).get(&url).header("user-agent", concat!("bitx/", env!("CARGO_PKG_VERSION")));
            let auth = regs.auth_header(&url, &registry);
            if let Some(h) = &auth {
                req = req.header("Authorization", h);
            }
            let _turn = regs.host_turn(&url);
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
                    regs.note_answered(&url);
                    return Ok(bytes);
                }
                Ok(resp) => {
                    let e = status_error(&url, &resp, auth.is_some());
                    regs.note_connection(&url, false);
                    if !rate_limited(&format!("{e:#}")) {
                        regs.note_answered(&url);
                    }
                    // (a 404, a refused token: the same answer next time)
                    let msg = format!("{e:#}");
                    if !transient(&msg) {
                        return Err(e);
                    }
                    // bit.cloud's 400 for a tarball whose metadata it answers 404: a private package the token can't
                    // read, the same answer every time - not retried. A 400 for a package whose metadata it serves (or
                    // that fails otherwise) gets the retries any 400 does
                    if attempt == 1 && bit_registry_tarball_400(&msg) && self.packument_404(regs, &registry, &url) {
                        return Err(e);
                    }
                    last = Some(e);
                }
                Err(e) => {
                    regs.note_connection(&url, true);
                    // (a name with no DNS record: the same answer next time)
                    if dns_no_such_host(&e.to_string()) {
                        return Err(anyhow!("{url}: {e}"));
                    }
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
        self.get_packument_within(regs, registry, url, accept, Duration::from_secs(120))
    }

    /// `get_packument_deadline` with its own limit.
    pub fn get_packument_within(&self, regs: &Registries, registry: &str, url: &str, accept: &str, limit: Duration) -> Result<serde_json::Value> {
        self.fetch_within(regs, registry, url, accept, limit, true)
    }

    /// A packument (`url`, asked with `accept`) as this install fetched it ([`Packuments`]), else one request for it
    /// of at most `limit`: the slim document an install reads (`get_packument_within`).
    pub fn packument_within(&self, regs: &Registries, registry: &str, url: &str, accept: &str, limit: Duration) -> Result<serde_json::Value> {
        regs.packuments().get_or_fetch(&format!("{url} {accept}"), || self.get_packument_within(regs, registry, url, accept, limit)).0
    }

    /// [`Downloader::packument_within`] (abbreviated) for a lookup of `version`: a document kept from before the version
    /// was published (a component's package published during the install) is fetched again once when it lacks it.
    pub fn packument_with_version(&self, regs: &Registries, registry: &str, url: &str, version: &str, limit: Duration) -> Result<serde_json::Value> {
        let key = format!("{url} {ABBREVIATED_METADATA}");
        let (r, kept) = regs.packuments().get_or_fetch(&key, || self.get_packument_within(regs, registry, url, ABBREVIATED_METADATA, limit));
        match r {
            Ok(v) if kept && v["versions"][version].is_null() => {
                regs.packuments().forget(&key);
                regs.packuments().get_or_fetch(&key, || self.get_packument_within(regs, registry, url, ABBREVIATED_METADATA, limit)).0
            }
            r => r,
        }
    }

    fn fetch_within(&self, regs: &Registries, registry: &str, url: &str, accept: &str, limit: Duration, slim: bool) -> Result<serde_json::Value> {
        let agent = self.agent(url).clone();
        let auth = regs.auth_header(url, registry);
        let (url_s, accept_s) = (url.to_string(), accept.to_string());
        let (tx, rx) = std::sync::mpsc::channel();
        // (the host turn goes with the request's thread: a request past `limit` that's still running still counts
        // against its host's in-flight limit until it ends)
        let turn = regs.host_turn(url);
        std::thread::spawn(move || {
            let _turn = turn;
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
        let slim: SlimPackument = serde_json::from_reader(reader).map_err(|e| match e.io_error_kind() {
            Some(kind) if body_cut(kind) => broke_off(url, &e),
            _ => anyhow!(e).context(format!("reading {url}")),
        })?;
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
        json_body(&mut resp, url)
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
        json_body(&mut resp, url)
    }

    /// The registry's `dist.integrity` for `name@version` (for graph entries recorded without one).
    pub fn dist_integrity(&self, regs: &Registries, name: &str, version: &str) -> Result<String> {
        // a workspace directory (`file:<dir>`, `link:<dir>`) isn't a version any registry has
        if super::is_local_version(version) {
            bail!("{name}@{version} is a local directory, not a published version: it's linked from the workspace, never fetched from a registry");
        }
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
        // (a component's snap is asked for as its package version, `0.0.0-<hash>`; its tarball remembered for the
        // version as the plan has it)
        let asked = super::package_version(version);
        let v = self.packument_with_version(regs, &registry, &url, &asked, Duration::from_secs(120)).with_context(|| format!("fetching metadata of {name}"))?;
        let dist = &v["versions"][asked.as_ref()]["dist"];
        if let Some(t) = dist["tarball"].as_str() {
            regs.remember_tarball(name, version, t);
        }
        let version = asked.as_ref();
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

/// Where an install failure's message turns to the detail behind it (URLs, digests): `bitx install --verbose` prints
/// it, the summary prints what's before it ([`failure_brief`]).
pub const FAILURE_DETAIL: &str = " · detail: ";

/// An install failure's message without its detail (see [`FAILURE_DETAIL`]).
pub fn failure_brief(failure: &str) -> &str {
    failure.split(FAILURE_DETAIL).next().unwrap_or(failure)
}

/// A recorded integrity no tarball the registry serves matches, said plainly: the locked tarball gone (404/410) with
/// the registry's copy verifying against its `published` integrity, or else the registry serving another tarball - and
/// the flag that accepts it. `failed`: the fetch's failure (URLs and digest prefixes), kept as the detail.
fn integrity_mismatch_message(failed: &str, published: &str) -> String {
    let (algo, hex) = integrity_digest(published).unwrap_or(("sha512", String::new()));
    let prefix = &hex[..12.min(hex.len())];
    // (`verify` says the digest of the bytes it got: the registry's copy is its published tarball when they agree)
    let registry_copy_verifies = !prefix.is_empty() && failed.contains(&format!("got {prefix}…"));
    // (the locked tarball's own answer is the first of the attempts: a 404 from another registry asked after it - the
    // workspace's default one - says nothing about the locked tarball, which may have been served and not verified)
    let locked = failed.split("; ").next().unwrap_or(failed);
    let what = match (http_status(locked), registry_copy_verifies) {
        (Some(s @ (404 | 410)), true) => format!("the locked tarball is gone ({s}); the registry's copy verifies against its published integrity"),
        (_, true) => "the locked tarball isn't the registry's; the registry's copy verifies against its published integrity".to_string(),
        _ => "the locked integrity matches no tarball the registry serves".to_string(),
    };
    format!(
        "integrity check failed: {what}; run `{BIT} install --accept-registry-integrity` to use the registry's (recorded in bit.lock){FAILURE_DETAIL}{failed}; the registry publishes {algo} {prefix}…"
    )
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

/// `serde::Deserialize` for a struct of optional (or defaulted) fields that keeps a key's last value when the document
/// repeats it, as `JSON.parse` (npm's, pnpm's) does - serde's derive rejects it ("duplicate field `modified`": a
/// company registry's copy of a package's metadata can carry a key twice) - and skips the keys it doesn't list unread.
macro_rules! last_wins {
    ($ty:ident { $($field:ident: $key:literal),* $(,)? }) => {
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                struct V;
                impl<'de> serde::de::Visitor<'de> for V {
                    type Value = $ty;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("an object")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<$ty, A::Error> {
                        let mut out = <$ty>::default();
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                $($key => out.$field = map.next_value()?,)*
                                _ => {
                                    map.next_value::<serde::de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok(out)
                    }
                }
                d.deserialize_map(V)
            }
        }
    };
}

/// What an install reads of a package's registry metadata; serde skips every other field while reading, so it's
/// never held (see `Downloader::get_packument_deadline`)
#[derive(serde::Serialize, Default)]
struct SlimPackument {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<serde_json::Value>,
    #[serde(rename = "dist-tags", skip_serializing_if = "Option::is_none")]
    dist_tags: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified: Option<serde_json::Value>,
    versions: std::collections::BTreeMap<String, SlimVersion>,
}

/// A version's manifest, as much as the install reads of it
#[derive(serde::Serialize, Default)]
struct SlimVersion {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependencies: Option<serde_json::Value>,
    #[serde(rename = "optionalDependencies", skip_serializing_if = "Option::is_none")]
    optional_dependencies: Option<serde_json::Value>,
    #[serde(rename = "peerDependencies", skip_serializing_if = "Option::is_none")]
    peer_dependencies: Option<serde_json::Value>,
    #[serde(rename = "peerDependenciesMeta", skip_serializing_if = "Option::is_none")]
    peer_dependencies_meta: Option<serde_json::Value>,
    #[serde(rename = "bundleDependencies", skip_serializing_if = "Option::is_none")]
    bundle_dependencies: Option<serde_json::Value>,
    #[serde(rename = "bundledDependencies", skip_serializing_if = "Option::is_none")]
    bundled_dependencies: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directories: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dist: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    libc: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    engines: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scripts: Option<LifecycleScripts>,
    #[serde(rename = "hasInstallScript", skip_serializing_if = "Option::is_none")]
    has_install_script: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deprecated: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gypfile: Option<serde_json::Value>,
    #[serde(rename = "_hasShrinkwrap", skip_serializing_if = "Option::is_none")]
    has_shrinkwrap: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    license: Option<serde_json::Value>,
}

/// The lifecycle scripts an install runs (a manifest's other scripts aren't read)
#[derive(serde::Serialize, Default)]
struct LifecycleScripts {
    #[serde(skip_serializing_if = "Option::is_none")]
    preinstall: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    install: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    postinstall: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prepare: Option<serde_json::Value>,
}

last_wins!(SlimPackument { name: "name", dist_tags: "dist-tags", time: "time", modified: "modified", versions: "versions" });
last_wins!(SlimVersion { name: "name", version: "version", dependencies: "dependencies", optional_dependencies: "optionalDependencies", peer_dependencies: "peerDependencies", peer_dependencies_meta: "peerDependenciesMeta", bundle_dependencies: "bundleDependencies", bundled_dependencies: "bundledDependencies", bin: "bin", directories: "directories", dist: "dist", os: "os", cpu: "cpu", libc: "libc", engines: "engines", scripts: "scripts", has_install_script: "hasInstallScript", deprecated: "deprecated", gypfile: "gypfile", has_shrinkwrap: "_hasShrinkwrap", license: "license" });
last_wins!(LifecycleScripts { preinstall: "preinstall", install: "install", postinstall: "postinstall", prepare: "prepare" });

#[cfg(test)]
mod slim_tests {
    use super::*;

    /// A key a registry's document repeats (an Artifactory's copy of @csstools/normalize.css carries `modified` twice)
    /// keeps its last value, as npm and pnpm read it - at the top, in a version's manifest, in its scripts - and the
    /// keys an install doesn't read are skipped.
    #[test]
    fn a_repeated_key_keeps_its_last_value() {
        let doc = r#"{
            "name": "@csstools/normalize.css", "modified": "2020-01-01T00:00:00.000Z", "readme": "x",
            "versions": { "12.1.1": {
                "version": "12.1.1", "dist": { "tarball": "old" }, "dist": { "tarball": "new" },
                "scripts": { "postinstall": "a", "test": "t", "postinstall": "b" }, "nested": { "a": [1, { "b": null }] }
            } },
            "time": { "12.1.1": "2024-01-01T00:00:00.000Z" }, "modified": "2024-06-01T00:00:00.000Z", "name": null
        }"#;
        let p: SlimPackument = serde_json::from_str(doc).unwrap();
        assert_eq!(p.modified, Some(serde_json::json!("2024-06-01T00:00:00.000Z")));
        assert_eq!(p.name, None, "null reads as absent, as before");
        let v = &p.versions["12.1.1"];
        assert_eq!(v.dist, Some(serde_json::json!({ "tarball": "new" })));
        assert_eq!(v.scripts.as_ref().and_then(|s| s.postinstall.clone()), Some(serde_json::json!("b")));
        // (what it writes back is what it read, without what it skipped)
        let back = serde_json::to_value(&p).unwrap();
        assert_eq!(back["modified"], "2024-06-01T00:00:00.000Z");
        assert!(back.get("readme").is_none() && back.get("name").is_none());
    }

    #[test]
    fn a_document_that_isnt_an_object_is_an_error() {
        assert!(serde_json::from_str::<SlimPackument>("[1]").is_err());
        assert!(serde_json::from_str::<SlimPackument>(r#"{ "versions": null }"#).is_err());
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    /// An install's fetches, kept for its later steps: a failure answered over HTTP comes back as it was, a failure below
    /// HTTP isn't kept (the slower pass tries again), an integrity failure is tried again when the registry's integrity
    /// is accepted now, and a success only while its package is in the store.
    #[test]
    fn an_install_fetches_each_tarball_once() {
        let dir = std::env::temp_dir().join(format!("bitx-fetched-{}", uuid::Uuid::new_v4().simple()));
        let store = Store { root: dir.clone() };
        let integrity = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode([7u8; 64]));
        let key = |n: &str| format!("{n}@1.0.0 {integrity}");
        let fetched = FetchedTarballs::default();
        let missing = "https://r/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found";
        fetched.record(key("x"), false, &Err(anyhow!(missing)));
        let again = fetched.replay(&key("x"), &store, false).expect("kept").unwrap_err();
        assert_eq!(format!("{again:#}"), missing);
        assert!(fetched.replay(&key("x"), &store, true).is_some(), "a 404 doesn't depend on accepting the integrity");
        // a failure whose not-found was settled comes back settled: bit.cloud's 400 for a private package (its
        // metadata 404) is still not found, and an alternate's 5xx after a first 404 still isn't
        let private = "https://r/x/-/p-1.0.0.tgz responded with HTTP 400 Bad Request; its metadata: https://r/p responded with HTTP 404 Not Found";
        fetched.record(key("p"), false, &Err(Decided::not_found(private.into())));
        let again = fetched.replay(&key("p"), &store, false).expect("kept").unwrap_err();
        assert!(not_found(&again) && format!("{again:#}") == private, "{again:#}");
        let moved = "https://r/m/-/m-1.0.0.tgz responded with HTTP 404 Not Found; https://cdn/m.tgz: https://cdn/m.tgz responded with HTTP 503";
        fetched.record(key("m"), false, &Err(Decided::failure(moved.into())));
        assert!(!not_found(&fetched.replay(&key("m"), &store, false).expect("kept").unwrap_err()));
        fetched.record(key("cut"), false, &Err(anyhow!("https://r/cut/-/cut-1.0.0.tgz: io: Connection reset by peer")));
        assert!(fetched.replay(&key("cut"), &store, false).is_none());
        fetched.record(key("mirror"), false, &Err(anyhow!("integrity check failed (expected sha512-…)")));
        assert!(fetched.replay(&key("mirror"), &store, false).is_some());
        assert!(fetched.replay(&key("mirror"), &store, true).is_none());
        // a success: replayed while the store has the package
        fetched.record(key("ok"), false, &Ok((10, None)));
        assert!(fetched.replay(&key("ok"), &store, false).is_none(), "not in the store");
        let entry = store.path_for(&integrity).unwrap();
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join(".complete"), "").unwrap();
        assert_eq!(fetched.replay(&key("ok"), &store, false).unwrap().unwrap(), (10, None));
        // a success that accepted the registry's integrity: replayed for a fetch that accepts it too, not for one that
        // doesn't (that one fails, unless `--accept-registry-integrity`)
        let published = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode([9u8; 64]));
        let entry = store.path_for(&published).unwrap();
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join(".complete"), "").unwrap();
        fetched.record(key("acc"), true, &Ok((10, Some(published.clone()))));
        assert!(fetched.replay(&key("acc"), &store, true).is_some());
        assert!(fetched.replay(&key("acc"), &store, false).is_none());
        // a 404 whose metadata didn't answer: not kept, a later step asks again
        fetched.record(key("u"), false, &Err(anyhow::Error::new(Unsettled(missing.into()))));
        assert!(fetched.replay(&key("u"), &store, false).is_none());
        // shared by the install's passes: each `Registries` loaded under the guard gets the same record
        {
            let _install = install_fetches();
            current_install_fetches().record(key("y"), false, &Err(anyhow!(missing)));
            assert!(current_install_fetches().replay(&key("y"), &store, false).is_some());
        }
        assert!(current_install_fetches().replay(&key("y"), &store, false).is_none(), "the install ended");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An install's packuments: each fetched once, kept on disk (removed when the install's last `Registries` goes),
    /// the registry's answers for good kept, no answer asked again; shared by the `Registries` loaded under the guard.
    #[test]
    fn packuments_are_fetched_once_per_install() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let memo = Packuments::default();
        let asked = AtomicUsize::new(0);
        let doc = serde_json::json!({ "name": "ansi-styles", "versions": { "3.2.1": {}, "4.3.0": {}, "5.2.0": {} } });
        let fetch = || {
            asked.fetch_add(1, Ordering::SeqCst);
            Ok(doc.clone())
        };
        let (first, kept) = memo.get_or_fetch("https://r/ansi-styles a", fetch);
        assert!(!kept);
        assert_eq!(first.unwrap(), doc);
        // the whole document again, from the install's file: no second request
        let (again, kept) = memo.get_or_fetch("https://r/ansi-styles a", fetch);
        assert!(kept);
        assert_eq!(again.unwrap(), doc);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // another accept header is another document
        memo.get_or_fetch("https://r/ansi-styles b", fetch).0.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        let dir = memo.0.dir.get().cloned().flatten().expect("written to disk");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        // a 404 is the registry's answer: kept, its text as it was
        let not_found = || -> Result<serde_json::Value> {
            asked.fetch_add(1, Ordering::SeqCst);
            Err(anyhow!("https://r/missing responded with HTTP 404 Not Found"))
        };
        let before = asked.load(Ordering::SeqCst);
        let (e, _) = memo.get_or_fetch("https://r/missing a", not_found);
        let (again, kept) = memo.get_or_fetch("https://r/missing a", not_found);
        assert!(kept && definitive(&format!("{:#}", again.unwrap_err())));
        assert_eq!(http_status(&format!("{:#}", e.unwrap_err())), Some(404));
        assert_eq!(asked.load(Ordering::SeqCst), before + 1);
        // no answer, a rate limit, a server error: asked again
        for err in ["https://r/x: io: Connection refused", "https://r/x responded with HTTP 429", "https://r/x responded with HTTP 503", "https://r/x: no complete response within 120 s"] {
            let n = AtomicUsize::new(0);
            let failing = || -> Result<serde_json::Value> {
                n.fetch_add(1, Ordering::SeqCst);
                Err(anyhow!("{err}"))
            };
            let key = format!("{err} a");
            assert!(memo.get_or_fetch(&key, failing).0.is_err());
            assert!(!memo.get_or_fetch(&key, failing).1, "{err}");
            assert_eq!(n.load(Ordering::SeqCst), 2, "{err}");
        }
        // forgotten: fetched again
        memo.forget("https://r/ansi-styles a");
        assert!(!memo.get_or_fetch("https://r/ansi-styles a", fetch).1);
        assert_eq!(memo.len(), 3);

        // shared by every `Registries` loaded under the install's guard, and its files gone once they all are
        let dir = {
            let _install = install_fetches();
            let a = current_install_packuments();
            a.get_or_fetch("https://r/shared a", fetch).0.unwrap();
            assert!(current_install_packuments().get_or_fetch("https://r/shared a", || bail!("asked again")).1);
            a.0.dir.get().cloned().flatten().unwrap()
        };
        assert!(!current_install_packuments().get_or_fetch("https://r/shared a", fetch).1, "the install ended");
        assert!(!dir.exists(), "{} stays", dir.display());
        let kept_dir = memo.0.dir.get().cloned().flatten().unwrap();
        drop(memo);
        assert!(!kept_dir.exists(), "{} stays", kept_dir.display());
    }

    /// Requests for a packument being fetched wait for it (single flight): one request however many ask at once - and
    /// when it fails with no answer, each asks again itself.
    #[test]
    fn an_ended_installs_packuments_are_swept() {
        let tmp = std::env::temp_dir().join(format!("bitx-sweep-{}", uuid::Uuid::new_v4().simple()));
        // a pid no process has (beyond any pid_max), and this process's own
        let dead = tmp.join("bitx-packuments-2147483000-abc");
        let mine = tmp.join(format!("bitx-packuments-{}-def", std::process::id()));
        let other = tmp.join("bitx-other-1-x");
        for d in [&dead, &mine, &other] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("0.json"), "{}").unwrap();
        }
        sweep_packument_dirs(&tmp);
        assert!(!dead.exists(), "a gone process's dir is removed");
        assert!(mine.exists() && other.exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn packuments_are_single_flight() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let memo = Packuments::default();
        let asked = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let (r, _) = memo.get_or_fetch("https://r/react a", || {
                        asked.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(100));
                        Ok(serde_json::json!({ "versions": { "18.0.0": {} } }))
                    });
                    assert!(r.unwrap()["versions"]["18.0.0"].is_object());
                });
            }
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let failed = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let (r, _) = memo.get_or_fetch("https://r/down a", || {
                        failed.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(50));
                        Err(anyhow!("https://r/down: io: Connection refused"))
                    });
                    assert!(r.is_err());
                });
            }
        });
        assert_eq!(failed.load(Ordering::SeqCst), 4);
    }

    /// What a registry request is tried again for: no answer, a cut-off download, a rate limit, a server error - not
    /// a 404 or a refused token.
    #[test]
    fn transient_failures() {
        for e in [
            "https://registry.npmjs.org/x responded with HTTP 503",
            "https://registry.npmjs.org/x responded with HTTP 429 (retry after 3 s)",
            "https://registry.npmjs.org/x responded with HTTP 502",
            "https://node-registry.bit.cloud/@jsonjoy.com%2Fbase64 responded with HTTP 409 Conflict",
            "https://registry.npmjs.org/x responded with HTTP 408 Request Timeout",
            "https://registry.npmjs.org/x responded with HTTP 425 Too Early",
            "https://artifactory.example/x responded with HTTP 400 Bad Request",
            "https://registry.npmjs.org/x: no complete response within 120 s",
            "https://registry.npmjs.org/x: timeout: global",
            "https://registry.npmjs.org/x.tgz: the download broke off after 1024 bytes: connection reset by peer",
            "fetching https://registry.npmjs.org/x: io: Connection refused",
        ] {
            assert!(transient(e), "{e}");
        }
        for e in ["https://registry.npmjs.org/x responded with HTTP 404", "https://node-registry.bit.cloud/x responded with HTTP 401", "https://registry.npmjs.org/x responded with HTTP 403", "integrity check failed (expected sha512 …)"] {
            assert!(!transient(e), "{e}");
        }
    }

    /// What leaves a package out of an install: a registry saying it isn't there, or isn't allowed - never a 409 or a
    /// 5xx that outlasted the retries, nor no answer.
    #[test]
    fn definitive_answers() {
        for e in ["https://r/x responded with HTTP 404 Not Found", "https://r/x responded with HTTP 403 Forbidden", "https://r/x responded with HTTP 401", "https://r/x responded with HTTP 410 Gone"] {
            assert!(definitive(e), "{e}");
        }
        for e in ["https://r/x responded with HTTP 409 Conflict", "https://r/x responded with HTTP 503", "https://r/x responded with HTTP 429", "https://r/x: timeout: global", "https://r/x responded with HTTP 400 Bad Request"] {
            assert!(!definitive(e), "{e}");
        }
        // (bit.cloud's 400 to a request without a token: its private package, not for this user)
        assert!(definitive(&format!("https://node-registry.bit.cloud/x responded with HTTP 400 Bad Request; {}", not_logged_in_hint())));
    }

    /// bit.cloud's 400 for a tarball whose metadata it answers 404: its private package, not there for this token.
    /// Only there: another registry's 400, a 400 with the metadata served or failing otherwise, are no such answer.
    #[test]
    fn a_bit_registry_400_with_its_metadata_404_is_a_private_package() {
        let bit = format!("{}/@acme/utils/-/utils-1.0.0.tgz", bit_registry());
        let tgz_400 = format!("{bit} responded with HTTP 400 Bad Request");
        let meta_404 = format!("{}/@acme%2Futils responded with HTTP 404 Not Found", bit_registry());
        assert!(private_on_bit_registry(&bit, &tgz_400, &meta_404));
        assert!(!private_on_bit_registry("https://registry.example.com/@acme/utils/-/utils-1.0.0.tgz", "https://registry.example.com/@acme/utils/-/utils-1.0.0.tgz responded with HTTP 400 Bad Request", "https://registry.example.com/@acme%2Futils responded with HTTP 404 Not Found"));
        assert!(!private_on_bit_registry(&bit, &tgz_400, &format!("{}/@acme%2Futils responded with HTTP 503 Service Unavailable", bit_registry())));
        assert!(!private_on_bit_registry(&bit, &tgz_400, "timeout: global"));
        assert!(!private_on_bit_registry(&bit, &format!("{bit} responded with HTTP 500 Internal Server Error"), &meta_404));
        // a 400 is retried as any is - bit.cloud's tarball 400 is held back only once its packument answered 404
        // (`get_bytes` asks it): the packument's URL is the tarball's package on the same registry
        assert!(transient(&tgz_400) && bit_registry_tarball_400(&tgz_400));
        assert!(transient("https://registry.example.com/@acme/utils/-/utils-1.0.0.tgz responded with HTTP 400 Bad Request"));
        assert!(!bit_registry_tarball_400("https://registry.example.com/@acme/utils/-/utils-1.0.0.tgz responded with HTTP 400 Bad Request"));
        assert!(!bit_registry_tarball_400(&format!("{}/@acme%2Futils responded with HTTP 400 Bad Request", bit_registry())), "not a tarball");
        assert_eq!(packument_of_tarball(&bit_registry(), &bit).as_deref(), Some(format!("{}/@acme%2Futils", bit_registry()).as_str()));
        assert_eq!(packument_of_tarball("https://r/npm/", "https://r/npm/left-pad/-/left-pad-1.3.0.tgz").as_deref(), Some("https://r/npm/left-pad"));
        assert_eq!(packument_of_tarball("https://r/npm", "https://other/npm/left-pad/-/left-pad-1.3.0.tgz"), None);
    }

    /// A recorded integrity no tarball matches: said plainly (the locked tarball gone, the registry's copy verifying
    /// against its published integrity), with the flag; the URLs and digests after the detail marker only. Still an
    /// integrity failure, never "not found".
    #[test]
    fn an_integrity_mismatch_is_said_plainly_with_the_detail_after_it() {
        use base64::Engine;
        let digest: Vec<u8> = (0u8..64).collect();
        let published = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(&digest));
        let prefix: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
        let gone = format!("https://r/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found; https://cdn/x.tgz: integrity check failed (expected sha512 aaaaaaaaaaaa…, got {prefix}…, 10 bytes)");
        let m = integrity_mismatch_message(&gone, &published);
        let brief = failure_brief(&m);
        assert_eq!(
            brief,
            format!("integrity check failed: the locked tarball is gone (404); the registry's copy verifies against its published integrity; run `{BIT} install --accept-registry-integrity` to use the registry's (recorded in bit.lock)")
        );
        assert!(!brief.contains("https://") && !brief.contains(&prefix), "{brief}");
        assert!(m.contains("https://cdn/x.tgz") && m.contains(&format!("the registry publishes sha512 {prefix}…")), "{m}");
        assert!(!not_found(&anyhow!("{m}")));
        // the locked tarball served (and not verified), then another registry's 404: not "gone"
        let served = format!("integrity check failed (expected sha512 aaaaaaaaaaaa…, got {prefix}…, 10 bytes) (from http://r/npm); http://d/npm: http://d/npm/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found");
        assert!(failure_brief(&integrity_mismatch_message(&served, &published)).starts_with("integrity check failed: the locked tarball isn't the registry's; "));
        // another tarball, not the registry's published one either: no claim about the registry's copy
        let other = "https://r/x/-/x-1.0.0.tgz: integrity check failed (expected sha512 aaaaaaaaaaaa…, got bbbbbbbbbbbb…, 10 bytes)";
        assert!(failure_brief(&integrity_mismatch_message(other, &published)).starts_with("integrity check failed: the locked integrity matches no tarball the registry serves; run "));
        // a failure without detail is its own brief
        assert_eq!(failure_brief("x@1.0.0: https://r/x responded with HTTP 404 Not Found"), "x@1.0.0: https://r/x responded with HTTP 404 Not Found");
    }

    /// Left out as not found: the registry's 404 for the request, or what a [`Decided`] failure settled - decided by the
    /// status of the request that counts, not by a "404" anywhere in the text.
    #[test]
    fn not_found_is_the_status_or_the_answer() {
        assert!(not_found(&anyhow!("https://r/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found")));
        assert!(not_found(&Decided::not_found("https://r/x/-/x-1.0.0.tgz responded with HTTP 400 Bad Request; its metadata: …".into())));
        assert!(not_found(&Decided::not_found("x".into()).context("fetching x@1.0.0")));
        // the registry standing in for a pin that answered 410, itself answering 404: not found (the 410 comes first)
        assert!(not_found(&Decided::not_found("https://pinned/x-1.0.0.tgz responded with HTTP 410 Gone; https://r/x/-/x-1.0.0.tgz: https://r/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found".into())));
        // the first URL's 404, then the packument's alternate failing with a 5xx: the alternate's failure, not "not found"
        assert!(!not_found(&Decided::failure("https://r/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found; https://cdn/x.tgz: https://cdn/x.tgz responded with HTTP 503 Service Unavailable".into())));
        // what was settled survives `hint_once` joining the hint
        let hint = not_logged_in_hint();
        for settled in [true, false] {
            // (each message's first status says the opposite of what was settled)
            let m = if settled { format!("a responded with HTTP 400; {hint}; b responded with HTTP 404; {hint}") } else { format!("a responded with HTTP 404; {hint}; b responded with HTTP 503; {hint}") };
            let e = hint_once(if settled { Decided::not_found(m) } else { Decided::failure(m) });
            assert_eq!(format!("{e:#}").matches(hint.as_str()).count(), 1);
            assert_eq!(not_found(&e), settled);
        }
        for e in [
            "https://r/x/-/x-1.0.0.tgz responded with HTTP 400 Bad Request; not 404",
            "https://r/x/-/x-1.0.0.tgz responded with HTTP 503 Service Unavailable (the registry stood in for a pin; it answered 404)",
            "integrity check failed (expected sha512 …); npm: https://registry.npmjs.org/x/-/x-1.0.0.tgz responded with HTTP 404 Not Found",
            "https://r/x/-/x-1.0.0.tgz: timeout: global",
        ] {
            assert!(!not_found(&anyhow!("{e}")), "{e}");
        }
    }

    /// A rate limit (429, a 503 that says when to come back) is waited out for up to RATE_LIMIT_BUDGET; anything else
    /// gets ATTEMPTS tries.
    #[test]
    fn rate_limits_are_waited_out() {
        let limited = "x responded with HTTP 429 Too Many Requests (retry after 1 s)";
        assert!(rate_limited(limited) && rate_limited("x responded with HTTP 503 (retry after 5 s)"));
        assert!(!rate_limited("x responded with HTTP 503") && !rate_limited("x responded with HTTP 409"));
        assert!(try_again(10, limited, Duration::from_secs(60)));
        assert!(!try_again(10, limited, RATE_LIMIT_BUDGET));
        assert!(try_again(ATTEMPTS - 1, "x responded with HTTP 503", Duration::ZERO));
        assert!(!try_again(ATTEMPTS, "x responded with HTTP 503", Duration::ZERO));
    }

    /// A metadata request past its deadline still counts against its host until its thread ends: the turn goes with
    /// the thread, not with the call that gave up on it.
    #[test]
    fn a_request_past_its_deadline_keeps_its_host_turn() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let held: Vec<_> = l.incoming().flatten().collect();
            std::thread::sleep(Duration::from_secs(30));
            drop(held);
        });
        let (regs, _dir) = regs_with("http://127.0.0.1", false, &[]);
        let host = super::super::npm_config::host_of(&url).unwrap();
        let r = Downloader::new().get_packument_within(&regs, "http://127.0.0.1", &url, ABBREVIATED_METADATA, Duration::from_millis(300));
        assert!(r.is_err());
        assert_eq!(regs.gates.lock().unwrap()[&host].in_flight, 1, "the request is still running");
    }

    /// A packument whose body the connection cut part-way (a registry that promised more than it sent) is a transient
    /// failure, tried again - not the install's end, as it was while ureq's "Peer disconnected" matched no retry rule;
    /// a body that isn't JSON stays an answer.
    #[test]
    fn a_packument_cut_part_way_is_tried_again() {
        use std::io::{Read, Write};
        // the whole request read and the client's side drained before closing: Windows resets a connection closed with
        // unread bytes, which would fail the request before its body
        let serve_raw = |response: String| {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/x", l.local_addr().unwrap());
            std::thread::spawn(move || {
                for mut s in l.incoming().flatten() {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let _ = s.write_all(response.as_bytes());
                    let _ = s.shutdown(std::net::Shutdown::Write);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                    while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
                }
            });
            url
        };
        let serve = |body: &'static str, length: usize| {
            serve_raw(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"))
        };
        let (regs, _dir) = regs_with("http://127.0.0.1", false, &[]);
        let d = Downloader::new();
        let cut = serve(r#"{"name":"x","versions":{"1.0.0":{"#, 4096);
        for e in [d.get_packument_within(&regs, "http://127.0.0.1", &cut, ABBREVIATED_METADATA, Duration::from_secs(30)), d.get_json_within(&regs, "http://127.0.0.1", &cut, ABBREVIATED_METADATA, Duration::from_secs(30))] {
            let e = format!("{:#}", e.unwrap_err());
            assert!(e.contains("broke off") && transient(&e) && connection_level(&e), "{e}");
        }
        // chunked, cut inside a chunk: the body is parsed as it streams
        let body = r#"{"name":"x","versions":{"1.0.0":{"#;
        let chunked = serve_raw(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n1000\r\n{body}"));
        for e in [d.get_packument_within(&regs, "http://127.0.0.1", &chunked, ABBREVIATED_METADATA, Duration::from_secs(30)), d.get_json_within(&regs, "http://127.0.0.1", &chunked, ABBREVIATED_METADATA, Duration::from_secs(30))] {
            let e = format!("{:#}", e.unwrap_err());
            assert!(e.contains("broke off") && transient(&e) && connection_level(&e), "{e}");
        }
        let not_json = "<html>maintenance</html>";
        let bad = serve(not_json, not_json.len());
        let e = format!("{:#}", d.get_packument_within(&regs, "http://127.0.0.1", &bad, ABBREVIATED_METADATA, Duration::from_secs(30)).unwrap_err());
        assert!(!transient(&e), "{e}");
    }

    /// A stalled host is cut after two rounds of the asking pool's requests: downloads' 16 at once, metadata's 32.
    #[test]
    fn the_stall_threshold_follows_the_pool() {
        assert_eq!(stalled_after(16), 32);
        assert_eq!(stalled_after(32), 64);
        assert_eq!(stalled_after(4), HOST_STALLED_AFTER);
    }

    /// A host that rate-limited the install is given half its requests in flight, then more back as it answers.
    #[test]
    fn a_rate_limiting_host_gets_fewer_requests_at_once() {
        let (regs, _dir) = regs_with("http://reg.example", false, &[]);
        let url = "http://reg.example/x";
        let turns: Vec<HostTurn> = (0..8).map(|_| regs.host_turn(url)).collect();
        regs.note_rate_limited(url, Duration::from_secs(1));
        assert_eq!(regs.gates.lock().unwrap()["reg.example"].limit, Some(4));
        drop(turns);
        for _ in 0..8 {
            regs.note_answered(url);
        }
        assert_eq!(regs.gates.lock().unwrap()["reg.example"].limit, Some(5));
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
        assert!((7000..7500).contains(&ms(1, "x responded with HTTP 429 (retry after 7 s)")));
        assert!((60_000..60_500).contains(&ms(1, "x responded with HTTP 503 (retry after 600 s)")));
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
            gates: Default::default(),
            gate_freed: Default::default(),
            bit_token: Some("test-token".into()),
            scopes: super::super::scope_registry::ScopePackages::new(&dir),
            tarballs: Default::default(),
            moved: Default::default(),
            stood_in: Default::default(),
            seeded: Default::default(),
            reresolve: Default::default(),
            pins_dropped: Default::default(),
            fetched: Default::default(),
            packuments: Default::default(),
            bitx_tool: false,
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
        // hostile shapes: a suffix host, userinfo, a backslash, the other scheme on the registry's host
        for url in [
            "https://art.example.com.evil.com/npm/p-1.0.0.tgz",
            "https://art.example.com@evil.com/npm/p-1.0.0.tgz",
            "https://art.example.com:443@evil.com/npm/p-1.0.0.tgz",
            "https://evil.com\\@art.example.com/npm/p-1.0.0.tgz",
            "http://art.example.com/files/p-1.0.0.tgz",
        ] {
            assert_eq!(regs.auth_header(url, reg), None, "{url}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A registry configured with `user:pass@` in its URL: that's its Basic credential, sent to its own scheme, host
    /// and port also where the packument's URLs carry none; never elsewhere, and a URL with other userinfo gets none.
    /// The standard path it compares tarballs against has no userinfo either, so nothing is recorded.
    #[test]
    fn a_registry_url_with_userinfo_is_its_basic_credential() {
        let (regs, dir) = regs_with("http://user:p%40ss@reg.test/npm", false, &[]);
        let reg = "http://user:p%40ss@reg.test/npm";
        let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("user:p@ss"));
        assert_eq!(regs.auth_header("http://reg.test/npm/sa/-/sa-1.0.0.tgz", reg), Some(basic.clone()));
        assert_eq!(regs.auth_header("http://reg.test/files/sa-1.0.0.tgz", reg), Some(basic.clone()));
        assert_eq!(regs.auth_header(&format!("{reg}/sa"), reg), Some(basic));
        for url in ["http://cdn.test/sa-1.0.0.tgz", "http://reg.test:8080/npm/sa-1.0.0.tgz", "https://reg.test/npm/sa-1.0.0.tgz", "http://other:x@reg.test/npm/sa-1.0.0.tgz", "http://reg.test@evil.test/npm/sa-1.0.0.tgz"] {
            assert_eq!(regs.auth_header(url, reg), None, "{url}");
        }
        regs.remember_tarball("sa", "1.0.0", "http://reg.test/npm/sa/-/sa-1.0.0.tgz");
        assert_eq!(regs.tarball_to_record("sa", "1.0.0"), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The bit.cloud token: Bit's registry's scheme, host, port and path only - never a lookalike
    #[test]
    fn the_bit_token_never_goes_to_a_lookalike() {
        let (regs, dir) = regs_with("http://127.0.0.1:4731", true, &[]);
        let bit = bit_registry();
        assert!(regs.auth_header(&format!("{bit}/react/-/react-1.0.0.tgz"), &bit).is_some());
        let (scheme, host) = bit.split_once("://").map(|(s, h)| (s.to_string(), h.to_string())).unwrap();
        let other_scheme = if scheme == "https" { "http" } else { "https" };
        for url in [
            format!("{bit}.evil.com/x.tgz"),
            format!("{bit}@evil.com/x.tgz"),
            format!("{bit}0/x.tgz"),
            format!("{bit}:8443/x.tgz"),
            format!("{bit}-evil/x.tgz"),
            format!("{other_scheme}://{host}/x.tgz"),
            format!("{scheme}://evil.com\\@{host}/x.tgz"),
        ] {
            assert_eq!(regs.auth_header(&url, &bit), None, "{url}");
            // (as its own registry, a URL's own `user:pass@` is all it may get - what it carries anyway - never the token)
            assert!(regs.auth_header(&url, &url).is_none_or(|h| !h.contains("test-token")), "{url} as its own registry");
        }
        // a stand-in on a port: one port is not another that starts with it
        assert!(!super::super::npm_config::under("http://127.0.0.1:47310/x", "http://127.0.0.1:4731"));
        assert!(super::super::npm_config::under("http://127.0.0.1:4731/x", "http://127.0.0.1:4731"));
        assert!(!super::super::npm_config::under("http://127.0.0.1:4731/npm-evil/x", "http://127.0.0.1:4731/npm"));
        assert!(super::super::npm_config::under("http://127.0.0.1:4731/npm/x", "http://127.0.0.1:4731/npm/"));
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

    /// A host whose name doesn't resolve is said to be one, not one cutting connections
    #[test]
    fn an_unresolvable_host_is_reported_as_such() {
        for e in [
            "io: failed to lookup address information: nodename nor servname provided, or not known",
            "io: failed to lookup address information: Name or service not known",
            "io: failed to lookup address information: Temporary failure in name resolution",
            "No such host is known. (os error 11001)",
        ] {
            assert!(dns_failure(e), "{e}");
        }
        assert!(!dns_failure("io: Connection refused (os error 61)") && !dns_failure("timed out reading response"));
        // (a name with no record isn't asked again; a resolver that didn't answer this time is)
        assert!(dns_no_such_host("io: failed to lookup address information: nodename nor servname provided, or not known"));
        assert!(dns_no_such_host("io: failed to lookup address information: Name or service not known"));
        assert!(dns_no_such_host("No such host is known. (os error 11001)"));
        assert!(!dns_no_such_host("io: failed to lookup address information: Temporary failure in name resolution"));
        assert_eq!(http_status("https://h/x.tgz responded with HTTP 404 Not Found"), Some(404));
        assert_eq!(http_status("https://h/x.tgz: io: Connection refused"), None);
        let (regs, dir) = regs_with("https://registry.example.com", false, &[]);
        let dns = |p: &str| format!("{p}@1.0.0: https://pkgs.corp.example/npm/{p}-1.0.0.tgz: io: failed to lookup address information: nodename nor servname provided, or not known");
        let lines = unreachable_summary(&[dns("a"), dns("b"), dns("c")], &regs).unwrap();
        assert!(lines[0].starts_with("couldn't reach pkgs.corp.example (3 packages): its name doesn't resolve (DNS lookup failed)"), "{lines:?}");
        assert!(!lines[0].contains("connections are being cut"), "{lines:?}");
        // (the registry standing in refused the request: said, not "connections are being cut")
        let refused = |p: &str| format!("{p}@1.0.0: https://pkgs.corp.example/npm/{p}-1.0.0.tgz: io: Connection refused (os error 61) (the configured registry https://registry.example.com doesn't serve {p}@1.0.0 either: it answered 401)");
        let lines = unreachable_summary(&[refused("a"), refused("b"), refused("c")], &regs).unwrap();
        assert!(lines[0].contains("the configured registry refused the request in its place (it answered 401") && !lines[0].contains("being cut"), "{lines:?}");
        let cut = |p: &str| format!("{p}@1.0.0: https://pkgs.corp.example/npm/{p}-1.0.0.tgz: io: Connection reset by peer (os error 54)");
        let lines = unreachable_summary(&[cut("a"), cut("b"), cut("c")], &regs).unwrap();
        assert!(lines[0].contains("connections are being cut"), "{lines:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod release_lock_registry_tests {
    use super::*;

    fn not_bit_cloud_for(env: &[(&str, &str)]) -> Option<String> {
        let sys = super::super::npm_config::Inputs {
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            home: "/nonexistent-home".into(),
            cwd: "/nonexistent-cwd".into(),
            node: None,
            npm: None,
            windows: false,
            macos: false,
        };
        not_bit_cloud_with(&std::env::temp_dir().join(format!("bitx-rl-{}", uuid::Uuid::new_v4().simple())), &sys)
    }

    /// Bit's release lockfile (bit.cloud's tarballs) holds for installs from bit.cloud's registry only: npm's default
    /// is replaced by it; a company registry - even with Bit's scopes routed to bit.cloud - or a route of `@teambit`
    /// elsewhere serves other bytes for some of its packages.
    #[test]
    fn release_lock_needs_bit_clouds_registry() {
        if url_override("BITX_BIT_REGISTRY_URL").is_some() || configured_bit_registry().is_some() || crate::remote::bit_cloud_off() {
            return;
        }
        assert_eq!(not_bit_cloud_for(&[]), None);
        assert_eq!(not_bit_cloud_for(&[("npm_config_registry", "https://registry.npmjs.org/")]), None);
        assert_eq!(not_bit_cloud_for(&[("npm_config_registry", "https://node-registry.bit.cloud/")]), None);
        let company = "https://artifactory.example.com/api/npm/npm";
        assert_eq!(not_bit_cloud_for(&[("npm_config_registry", company)]).as_deref(), Some(company));
        assert_eq!(not_bit_cloud_for(&[("npm_config_registry", company), ("npm_config_@teambit:registry", "https://node-registry.bit.cloud/")]).as_deref(), Some(company));
        assert_eq!(not_bit_cloud_for(&[("npm_config_@teambit:registry", company)]).as_deref(), Some(company));
    }

    /// What helps when Bit's packages don't come: a company registry proxies bit.cloud for Bit's scopes; npm's own
    /// registry (bit.cloud's left out) can't have the ones only on bit.cloud - never "npm has to proxy bit.cloud"
    #[test]
    fn bit_cloud_scopes_hint_by_registry() {
        let company = bit_cloud_scopes_hint("https://artifactory.example.com/api/npm/npm");
        assert!(company.contains("has to proxy https://node-registry.bit.cloud for @teambit, @bitdev, @bitdesign"), "{company}");
        let npm = bit_cloud_scopes_hint(&npm_registry());
        assert!(!npm.contains("has to proxy"), "{npm}");
        assert!(npm.contains("only on bit.cloud") && npm.contains("allow bit.cloud, or use a company registry that proxies"), "{npm}");
    }
}
