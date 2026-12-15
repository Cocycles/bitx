//! How bitx's own HTTP clients reach the network - scope servers and bit.cloud (fetch, import, export, heads), the
//! Bit Cloud APIs, Ripple CI, the advisory lookup, `upgrade` - with the proxy and TLS settings legacy Bit's scope
//! requests honor (`scopes/scope/network/http/http.ts`: `getProxyConfig`, `getNetworkConfig`, and the agent pnpm's
//! `@pnpm/network.agent` makes from them). Package installs keep npm's precedence ([`crate::install::network`]).
//!
//! Bit's global config (`bitx config set`, or `BIT_CONFIG_<KEY>`), key by key, the first one set winning:
//! - proxy for http URLs: `proxy`; for https URLs: `https_proxy`, then `proxy`. `http://`, `https://`, `socks4://`,
//!   `socks4a://`, `socks5://` (`socks://`) and `socks5h://` proxies; credentials in the URL (percent-encoded) are sent
//!   to the proxy and never printed;
//! - hosts that bypass the proxy: `proxy.no_proxy` (comma-separated): an entry matches a host whose trailing labels
//!   it is (`example.com` and `.example.com` match `example.com` and `a.example.com`), `*` every host, and an entry
//!   with a port (`host:8080`) that port only;
//! - certificate verification: `network.strict-ssl`, `network.strict_ssl`, `proxy.strict_ssl` (`false` skips it);
//! - extra CA certificates, added to the OS's trust store: `network.ca`, `proxy.ca` (PEM), else the file
//!   `network.cafile`, `proxy.cafile`; and `NODE_EXTRA_CA_CERTS` (Node adds it to legacy's roots too);
//! - a client certificate: `network.cert`, `proxy.cert` and `network.key`, `proxy.key` (PEM, or a PEM file's path).
//!
//! Without a proxy in Bit's config, the environment's (`ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, either case, and
//! `NO_PROXY`) is used, as bitx's clients always did - legacy (Node) ignores it for scope requests. The settings are
//! read again when Bit's config file changes.

use std::sync::{Arc, OnceLock};

use crate::install::npm_config::redact;

/// A setting's value and where it came from.
pub type Sourced<T> = (T, String);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BitNetwork {
    pub http_proxy: Option<Sourced<String>>,
    pub https_proxy: Option<Sourced<String>>,
    pub no_proxy: Option<Sourced<Vec<String>>>,
    /// None: verify
    pub strict_ssl: Option<Sourced<bool>>,
    /// PEM data of the extra CA certificates
    pub ca: Vec<Sourced<Vec<u8>>>,
    /// the client certificate's PEM chain and key, and where they came from
    pub client_cert: Option<(Vec<u8>, Vec<u8>, String)>,
    /// settings that couldn't be used (a CA file that can't be read)
    pub warnings: Vec<String>,
}

fn usable(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v != "false" && v != "null" && v != "undefined"
}

/// A PEM setting's data: the value itself when it holds PEM (`\n` escapes as newlines), else the file it names.
fn pem_value(v: &str, home: &std::path::Path) -> std::io::Result<Vec<u8>> {
    if v.contains("-----BEGIN") {
        return Ok(v.replace("\\n", "\n").into_bytes());
    }
    std::fs::read(expand_home(v.trim(), home))
}

fn expand_home(v: &str, home: &std::path::Path) -> std::path::PathBuf {
    match v.strip_prefix("~/").or_else(|| v.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None => v.into(),
    }
}

fn list(v: &str) -> Vec<String> {
    v.split(',')
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

impl BitNetwork {
    /// The settings from Bit's global config (`bit`) and the environment (`env`, names as given).
    pub fn resolve(
        bit: &dyn Fn(&str) -> Option<String>,
        env: &dyn Fn(&str) -> Option<String>,
        home: &std::path::Path,
    ) -> Self {
        let mut n = BitNetwork::default();
        let bit_str = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                bit(k)
                    .filter(|v| usable(v))
                    .map(|v| (v.trim().to_string(), format!("Bit config {k}")))
            })
        };
        let env_str = |names: &[&str]| {
            names.iter().find_map(|k| {
                env(k)
                    .filter(|v| usable(v))
                    .map(|v| (v.trim().to_string(), format!("environment {k}")))
            })
        };

        n.http_proxy = bit_str(&["proxy"]);
        n.https_proxy = bit_str(&["https_proxy", "proxy"]);
        if n.http_proxy.is_some() || n.https_proxy.is_some() {
            n.no_proxy = bit_str(&["proxy.no_proxy"]).map(|(v, s)| (list(&v), s));
        } else {
            // the environment's, as ureq reads it: one proxy for every URL, the first that parses
            for name in [
                "ALL_PROXY",
                "all_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
            ] {
                let Some((v, source)) = env_str(&[name]) else {
                    continue;
                };
                if let Err(e) = ureq::Proxy::new(&v) {
                    n.warnings.push(format!(
                        "the proxy {} ({source}) can't be used: {e}",
                        redact(&v)
                    ));
                    continue;
                }
                n.http_proxy = Some((v.clone(), source.clone()));
                n.https_proxy = Some((v, source));
                n.no_proxy = env_str(&["NO_PROXY", "no_proxy"]).map(|(v, s)| (list(&v), s));
                break;
            }
        }

        for k in [
            "network.strict-ssl",
            "network.strict_ssl",
            "proxy.strict_ssl",
        ] {
            let Some(v) = bit(k)
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty())
            else {
                continue;
            };
            match v.as_str() {
                "true" => n.strict_ssl = Some((true, format!("Bit config {k}"))),
                "false" => n.strict_ssl = Some((false, format!("Bit config {k}"))),
                // legacy takes any other string as false; a typo doesn't turn verification off here
                _ => n.warnings.push(format!(
                    "Bit config {k} is \"{v}\", neither true nor false: certificates are verified"
                )),
            }
            break;
        }

        // legacy's `ca` (PEM), else its `cafile`
        let ca_inline = ["network.ca", "proxy.ca"]
            .iter()
            .find_map(|k| bit(k).filter(|v| usable(v)).map(|v| (v, *k)));
        match ca_inline {
            Some((v, k)) if v.contains("-----BEGIN") => n.ca.push((
                v.replace("\\n", "\n").into_bytes(),
                format!("Bit config {k}"),
            )),
            Some((_, k)) => n.warnings.push(format!(
                "Bit config {k} isn't PEM certificate data (a file goes in network.cafile)"
            )),
            None => {
                if let Some((f, k)) = ["network.cafile", "proxy.cafile"]
                    .iter()
                    .find_map(|k| bit(k).filter(|v| usable(v)).map(|v| (v, *k)))
                {
                    let path = expand_home(f.trim(), home);
                    match std::fs::read(&path) {
                        Ok(b) => {
                            n.ca.push((b, format!("Bit config {k}: {}", path.display())))
                        }
                        Err(e) => n.warnings.push(format!(
                            "the CA file {} (Bit config {k}) can't be read: {e}",
                            path.display()
                        )),
                    }
                }
            }
        }
        if let Some(f) = env("NODE_EXTRA_CA_CERTS").filter(|v| usable(v)) {
            let path = expand_home(f.trim(), home);
            match std::fs::read(&path) {
                Ok(b) => n.ca.push((
                    b,
                    format!("environment NODE_EXTRA_CA_CERTS: {}", path.display()),
                )),
                Err(e) => n.warnings.push(format!(
                    "the CA file {} (environment NODE_EXTRA_CA_CERTS) can't be read: {e}",
                    path.display()
                )),
            }
        }

        let cert = ["network.cert", "proxy.cert"]
            .iter()
            .find_map(|k| bit(k).filter(|v| usable(v)).map(|v| (v, *k)));
        let key = ["network.key", "proxy.key"]
            .iter()
            .find_map(|k| bit(k).filter(|v| usable(v)).map(|v| (v, *k)));
        match (cert, key) {
            (Some((c, ck)), Some((k, kk))) => match (pem_value(&c, home), pem_value(&k, home)) {
                (Ok(c), Ok(k)) => n.client_cert = Some((c, k, format!("Bit config {ck} and {kk}"))),
                (Err(e), _) => n.warnings.push(format!("the client certificate (Bit config {ck}) can't be read: {e}")),
                (_, Err(e)) => n.warnings.push(format!("the client key (Bit config {kk}) can't be read: {e}")),
            },
            (Some((_, k)), None) => n.warnings.push(format!("Bit config {k} is set without a key (network.key): no client certificate is sent")),
            (None, Some((_, k))) => n.warnings.push(format!("Bit config {k} is set without a certificate (network.cert): no client certificate is sent")),
            (None, None) => {}
        }
        n
    }

    /// The proxy a request to `url` goes through, if any.
    pub fn proxy_for(&self, url: &str) -> Option<&Sourced<String>> {
        let (scheme, host, port) = url_host_port(url)?;
        let proxy = if scheme.eq_ignore_ascii_case("https") {
            self.https_proxy.as_ref()
        } else {
            self.http_proxy.as_ref()
        }?;
        if self
            .no_proxy
            .as_ref()
            .is_some_and(|(l, _)| no_proxy_matches(l, &host, port))
        {
            return None;
        }
        Some(proxy)
    }

    /// One line per setting in effect, credentials redacted (for `bitx doctor`).
    pub fn describe(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some((p, s)) = &self.https_proxy {
            out.push(format!(
                "scope requests: https proxy {} (from {s})",
                redact(p)
            ));
        }
        if let Some((p, s)) = &self.http_proxy {
            out.push(format!(
                "scope requests: http proxy {} (from {s})",
                redact(p)
            ));
        }
        if let Some((l, s)) = &self.no_proxy {
            out.push(format!(
                "scope requests: no proxy for {} (from {s})",
                l.join(",")
            ));
        }
        if let Some((b, s)) = &self.strict_ssl {
            out.push(format!("scope requests: strict-ssl {b} (from {s})"));
        }
        for (_, s) in &self.ca {
            out.push(format!("scope requests: extra CA certificates from {s}"));
        }
        if let Some((_, _, s)) = &self.client_cert {
            out.push(format!("scope requests: client certificate from {s}"));
        }
        out
    }
}

/// `(scheme, host, port)` of a URL: the host lower-cased, without brackets around an IPv6 address; the port the
/// URL's, else its scheme's.
fn url_host_port(url: &str) -> Option<(&str, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "https" => 443,
        _ => 80,
    };
    let (host, port) = split_host_port(authority);
    let host = host.to_ascii_lowercase();
    (!host.is_empty()).then(|| (scheme, host, port.unwrap_or(default_port)))
}

/// `host[:port]`, `[v6]:port`, a bare IPv6 address (no port).
fn split_host_port(s: &str) -> (&str, Option<u16>) {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']').unwrap_or((rest, ""));
        return (h, after.strip_prefix(':').and_then(|p| p.parse().ok()));
    }
    if s.matches(':').count() == 1 {
        if let Some((h, p)) = s.rsplit_once(':') {
            if let Ok(p) = p.parse() {
                return (h, Some(p));
            }
        }
    }
    (s, None)
}

/// Whether `host` (port `port`) bypasses the proxy: legacy's (pnpm's `checkNoProxy`) trailing-label match, plus `*`
/// for every host, a leading `*.`, an entry's port, and a prefix (`10.*`, `192.168.`: ureq's reading of `NO_PROXY`).
pub fn no_proxy_matches(entries: &[String], host: &str, port: u16) -> bool {
    let host_labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).rev().collect();
    entries.iter().any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        if entry == "*" {
            return true;
        }
        let (name, entry_port) = split_host_port(&entry);
        if entry_port.is_some_and(|p| p != port) {
            return false;
        }
        // a prefix: up to a trailing `*` or `.`
        if !name.starts_with(['*', '.']) && name.ends_with(['*', '.']) {
            let prefix = name.trim_end_matches('*');
            return !prefix.is_empty() && host.starts_with(prefix);
        }
        let name = name.trim_start_matches('*');
        let labels: Vec<&str> = name.split('.').filter(|l| !l.is_empty()).rev().collect();
        !labels.is_empty()
            && labels
                .iter()
                .enumerate()
                .all(|(i, l)| host_labels.get(i) == Some(l))
    })
}

/// A TLS configuration: the OS's trust store plus `cas` (PEM; the web's roots too, for a system with none), no
/// verification at all with `verify` false, and a client certificate.
pub fn tls_config(
    verify: bool,
    cas: &[&[u8]],
    client: Option<ureq::tls::ClientCert>,
) -> ureq::tls::TlsConfig {
    use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig};
    let b = TlsConfig::builder().client_cert(client);
    if !verify {
        return b.disable_verification(true).build();
    }
    if cas.is_empty() {
        return b.root_certs(RootCerts::PlatformVerifier).build();
    }
    let mut certs: Vec<Certificate<'static>> = Vec::new();
    for c in rustls_native_certs::load_native_certs().certs {
        certs.push(Certificate::from_der(c.as_ref()).to_owned());
    }
    for c in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        certs.push(Certificate::from_der(c.as_ref()).to_owned());
    }
    for pem in cas {
        for item in ureq::tls::parse_pem(pem).flatten() {
            if let PemItem::Certificate(c) = item {
                certs.push(c);
            }
        }
    }
    b.root_certs(RootCerts::new_with_certs(&certs)).build()
}

/// A client certificate from PEM data: the certificate chain and the private key.
fn client_cert(cert: &[u8], key: &[u8]) -> Result<ureq::tls::ClientCert, String> {
    use ureq::tls::PemItem;
    let certs: Vec<_> = ureq::tls::parse_pem(cert)
        .flatten()
        .filter_map(|i| {
            if let PemItem::Certificate(c) = i {
                Some(c)
            } else {
                None
            }
        })
        .collect();
    let key = ureq::tls::parse_pem(key).flatten().find_map(|i| {
        if let PemItem::PrivateKey(k) = i {
            Some(k)
        } else {
            None
        }
    });
    match (certs.is_empty(), key) {
        (false, Some(k)) => Ok(ureq::tls::ClientCert::new_with_certs(&certs, k)),
        (true, _) => Err("no certificate in the client certificate's PEM".into()),
        (_, None) => Err("no private key in the client key's PEM".into()),
    }
}

/// This process's settings and the TLS configuration they make (built once: the OS's certificates take a moment).
pub struct Shared {
    pub settings: BitNetwork,
    tls: OnceLock<ureq::tls::TlsConfig>,
}

impl Shared {
    fn tls(&self) -> ureq::tls::TlsConfig {
        self.tls
            .get_or_init(|| {
                let s = &self.settings;
                let client =
                    s.client_cert
                        .as_ref()
                        .and_then(|(c, k, src)| match client_cert(c, k) {
                            Ok(cc) => Some(cc),
                            Err(e) => {
                                warn_once(&format!("{e} ({src}): no client certificate is sent"));
                                None
                            }
                        });
                let cas: Vec<&[u8]> = s.ca.iter().map(|(p, _)| p.as_slice()).collect();
                tls_config(s.strict_ssl.as_ref().is_none_or(|(v, _)| *v), &cas, client)
            })
            .clone()
    }
}

/// A setting that can't be used, said once per process (on stderr: stdout may be JSON).
fn warn_once(msg: &str) {
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.iter().any(|m| m == msg) {
        return;
    }
    said.push(msg.to_string());
    // (a message names a setting's value: never its credentials)
    let msg = crate::diag::redact::text(msg);
    crate::progress::log(&format!("network: {msg}"));
    eprintln!("warning: {msg}");
}

/// The settings this process's clients use: Bit's global config and the environment, read again when the config
/// file changes (a long-running `bitx start` takes a `bitx config set proxy` in its next client).
pub fn current() -> Arc<Shared> {
    static CURRENT: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
    let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    refresh(&mut cur, config_stamp(), || {
        let cfg = crate::remote::GlobalConfig::load();
        let settings = BitNetwork::resolve(
            &|k| cfg.get(k),
            &|k| std::env::var(k).ok(),
            &crate::platform::home_dir(),
        );
        for w in &settings.warnings {
            warn_once(w);
        }
        settings
    })
}

type Cached = Option<(Option<std::time::SystemTime>, Arc<Shared>)>;

/// The cached settings while the config file's `stamp` is the one they were read at, else `load`ed again - the same
/// settings keeping their TLS configuration (loading the OS's certificates takes a moment).
fn refresh(
    cur: &mut Cached,
    stamp: Option<std::time::SystemTime>,
    load: impl FnOnce() -> BitNetwork,
) -> Arc<Shared> {
    if let Some((s, shared)) = cur.as_ref() {
        if *s == stamp {
            return shared.clone();
        }
    }
    let settings = load();
    let shared = match cur.as_ref() {
        Some((_, old)) if old.settings == settings => old.clone(),
        _ => Arc::new(Shared {
            settings,
            tls: OnceLock::new(),
        }),
    };
    *cur = Some((stamp, shared.clone()));
    shared
}

/// When Bit's global config file last changed (None: there's none).
fn config_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(crate::remote::GlobalConfig::config_dir().join("config.json"))
        .and_then(|m| m.modified())
        .ok()
}

type Builder = ureq::config::ConfigBuilder<ureq::typestate::AgentScope>;

/// A base configuration with this process's TLS settings (CAs, strict-ssl, client certificate) and no proxy.
pub fn base_config() -> Builder {
    // (every request timed into the log: crate::diag::http)
    crate::diag::http::config_builder()
        .tls_config(current().tls())
        .proxy(None)
}

/// An HTTP client that sends each request through the proxy its URL takes (or none): one agent per proxy in effect.
#[derive(Clone)]
pub struct HttpAgent {
    purpose: &'static str,
    direct: ureq::Agent,
    http: Option<ureq::Agent>,
    https: Option<ureq::Agent>,
    net: Arc<Shared>,
}

impl std::fmt::Debug for HttpAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpAgent")
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// The client for `purpose` (a label: "scope", "bit-cloud", ...), each of its agents configured by `configure`
/// (timeouts, status handling) on top of the shared TLS and proxy settings.
pub fn http_agent(purpose: &'static str, configure: impl Fn(Builder) -> Builder) -> HttpAgent {
    let net = current();
    let build = |proxy: Option<&Sourced<String>>| -> Option<ureq::Agent> {
        let p = match proxy {
            Some((url, source)) => match ureq::Proxy::new(url) {
                Ok(p) => Some(p),
                Err(e) => {
                    warn_once(&format!(
                        "the proxy {} ({source}) can't be used: {e}",
                        redact(url)
                    ));
                    return None;
                }
            },
            None => None,
        };
        Some(configure(base_config()).proxy(p).build().into())
    };
    let s = &net.settings;
    let https = s.https_proxy.as_ref().and_then(|p| build(Some(p)));
    let http = match (&s.http_proxy, &s.https_proxy) {
        (Some(h), Some(hs)) if h.0 == hs.0 => https.clone(),
        (Some(h), _) => build(Some(h)),
        (None, _) => None,
    };
    HttpAgent {
        purpose,
        direct: build(None).expect("a client without a proxy"),
        http,
        https,
        net,
    }
}

impl HttpAgent {
    /// The agent a request to `url` goes out on.
    pub fn agent_for(&self, url: &str) -> &ureq::Agent {
        let https = url
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("https:"));
        let proxied = if https {
            self.https.as_ref()
        } else {
            self.http.as_ref()
        };
        match proxied {
            Some(a) if self.net.settings.proxy_for(url).is_some() => a,
            _ => &self.direct,
        }
    }

    pub fn purpose(&self) -> &'static str {
        self.purpose
    }

    pub fn get(&self, url: impl AsRef<str>) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let url = url.as_ref();
        self.agent_for(url).get(url)
    }

    pub fn head(&self, url: impl AsRef<str>) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let url = url.as_ref();
        self.agent_for(url).head(url)
    }

    pub fn delete(
        &self,
        url: impl AsRef<str>,
    ) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let url = url.as_ref();
        self.agent_for(url).delete(url)
    }

    pub fn post(&self, url: impl AsRef<str>) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let url = url.as_ref();
        self.agent_for(url).post(url)
    }

    pub fn put(&self, url: impl AsRef<str>) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let url = url.as_ref();
        self.agent_for(url).put(url)
    }

    pub fn patch(&self, url: impl AsRef<str>) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        let url = url.as_ref();
        self.agent_for(url).patch(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn resolve(bit: &[(&str, &str)], env: &[(&str, &str)]) -> BitNetwork {
        let bit: HashMap<String, String> = bit
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let env: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        BitNetwork::resolve(
            &|k| bit.get(k).cloned(),
            &|k| env.get(k).cloned(),
            std::path::Path::new("/nonexistent-home"),
        )
    }

    fn proxy(n: &BitNetwork, url: &str) -> Option<String> {
        n.proxy_for(url).map(|(p, _)| p.clone())
    }

    /// legacy's getProxyConfig: http URLs take `proxy`, https ones `https_proxy` then `proxy`
    #[test]
    fn proxies_in_legacy_precedence() {
        let n = resolve(&[("proxy", "http://p:1")], &[]);
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://p:1")
        );
        assert_eq!(
            proxy(&n, "http://scope.example/x").as_deref(),
            Some("http://p:1")
        );
        let n = resolve(
            &[("proxy", "http://p:1"), ("https_proxy", "http://ps:2")],
            &[],
        );
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://ps:2")
        );
        assert_eq!(
            proxy(&n, "http://scope.example/x").as_deref(),
            Some("http://p:1")
        );
        let n = resolve(&[("https_proxy", "http://ps:2")], &[]);
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://ps:2")
        );
        assert_eq!(
            proxy(&n, "http://scope.example/x"),
            None,
            "legacy has no http proxy without `proxy`"
        );
        assert_eq!(n.https_proxy.as_ref().unwrap().1, "Bit config https_proxy");
    }

    /// Bit's config wins over the environment; the environment's proxy (and its NO_PROXY) when Bit sets none
    #[test]
    fn the_environment_only_without_a_bit_proxy() {
        let env = [
            ("HTTPS_PROXY", "http://env:3"),
            ("NO_PROXY", "internal.example"),
        ];
        let n = resolve(&[("proxy", "http://bit:1")], &env);
        assert_eq!(
            proxy(&n, "https://internal.example/x").as_deref(),
            Some("http://bit:1"),
            "the environment's NO_PROXY is for its proxy"
        );
        let n = resolve(&[], &env);
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://env:3")
        );
        assert_eq!(
            proxy(&n, "http://scope.example/x").as_deref(),
            Some("http://env:3")
        );
        assert_eq!(proxy(&n, "https://a.internal.example/x"), None);
        let n = resolve(
            &[],
            &[
                ("ALL_PROXY", "socks5h://s:4"),
                ("HTTPS_PROXY", "http://env:3"),
            ],
        );
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("socks5h://s:4")
        );
        let n = resolve(&[], &[]);
        assert_eq!(proxy(&n, "https://scope.example/x"), None);
        // an empty setting is none
        let n = resolve(&[("proxy", "")], &[("https_proxy", "http://env:3")]);
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://env:3")
        );
    }

    #[test]
    fn no_proxy_entries() {
        let n = resolve(
            &[
                ("proxy", "http://p:1"),
                ("proxy.no_proxy", "corp.example, 127.0.0.1:4000 ,.lan"),
            ],
            &[],
        );
        assert_eq!(proxy(&n, "https://corp.example/x"), None);
        assert_eq!(proxy(&n, "https://scope.corp.example/x"), None);
        assert!(proxy(&n, "https://notcorp.example/x").is_some());
        assert_eq!(proxy(&n, "http://127.0.0.1:4000/x"), None);
        assert!(
            proxy(&n, "http://127.0.0.1:4001/x").is_some(),
            "an entry's port is that port only"
        );
        assert_eq!(proxy(&n, "http://box.lan/x"), None);
        let l = |s: &str| list(s);
        assert!(no_proxy_matches(&l("*"), "anything.example", 443));
        assert!(no_proxy_matches(&l("*.example.com"), "a.example.com", 443));
        assert!(no_proxy_matches(
            &l("example.com:443"),
            "a.example.com",
            443
        ));
        assert!(!no_proxy_matches(
            &l("example.com:8443"),
            "a.example.com",
            443
        ));
        assert!(no_proxy_matches(&l("::1,[::1]:80"), "::1", 443));
        assert_eq!(
            url_host_port("https://u:p@Scope.Example/x"),
            Some(("https", "scope.example".to_string(), 443))
        );
        assert_eq!(
            url_host_port("http://[::1]:8080/x"),
            Some(("http", "::1".to_string(), 8080))
        );
    }

    /// legacy's getNetworkConfig: network.* before proxy.*; `ca` before `cafile`
    #[test]
    fn tls_settings_in_legacy_precedence() {
        let n = resolve(
            &[
                ("proxy.strict_ssl", "true"),
                ("network.strict_ssl", "false"),
            ],
            &[],
        );
        assert_eq!(
            n.strict_ssl,
            Some((false, "Bit config network.strict_ssl".to_string()))
        );
        let n = resolve(
            &[
                ("network.strict-ssl", "true"),
                ("network.strict_ssl", "false"),
            ],
            &[],
        );
        assert_eq!(n.strict_ssl.unwrap().0, true);
        let n = resolve(&[("network.strict-ssl", "maybe")], &[]);
        assert!(
            n.strict_ssl.is_none() && n.warnings.len() == 1,
            "{:?}",
            n.warnings
        );

        let pem = "-----BEGIN CERTIFICATE-----\\nAAAA\\n-----END CERTIFICATE-----";
        let n = resolve(
            &[("proxy.ca", pem), ("network.cafile", "/nonexistent/ca.pem")],
            &[],
        );
        assert_eq!(n.ca.len(), 1, "a ca and no cafile read: {:?}", n.warnings);
        assert_eq!(n.ca[0].1, "Bit config proxy.ca");
        assert!(String::from_utf8_lossy(&n.ca[0].0).contains("-----\nAAAA\n-----"));
        let n = resolve(
            &[
                ("proxy.cafile", "/nonexistent/proxy.pem"),
                ("network.cafile", "/nonexistent/network.pem"),
            ],
            &[],
        );
        assert!(
            n.ca.is_empty() && n.warnings.len() == 1 && n.warnings[0].contains("network.pem"),
            "{:?}",
            n.warnings
        );
        let n = resolve(&[], &[("NODE_EXTRA_CA_CERTS", "/nonexistent/extra.pem")]);
        assert!(n.warnings[0].contains("extra.pem"));

        let n = resolve(
            &[
                ("proxy.cert", "-----BEGIN CERTIFICATE-----"),
                ("network.key", "-----BEGIN PRIVATE KEY-----"),
            ],
            &[],
        );
        assert_eq!(
            n.client_cert.as_ref().unwrap().2,
            "Bit config proxy.cert and network.key"
        );
        let n = resolve(&[("network.cert", "-----BEGIN CERTIFICATE-----")], &[]);
        assert!(n.client_cert.is_none() && n.warnings.len() == 1);
    }

    /// the settings are read again when the config file's modification time changes, and only then
    #[test]
    fn a_changed_config_is_read_again() {
        use std::time::{Duration, SystemTime};
        let (t1, t2) = (
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1)),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(2)),
        );
        let mut cur: Cached = None;
        let a = refresh(&mut cur, t1, || resolve(&[("proxy", "http://p:1")], &[]));
        let b = refresh(&mut cur, t1, || panic!("read again with the same stamp"));
        assert!(Arc::ptr_eq(&a, &b));
        // touched, same settings: the same (its TLS configuration kept)
        let c = refresh(&mut cur, t2, || resolve(&[("proxy", "http://p:1")], &[]));
        assert!(Arc::ptr_eq(&a, &c));
        // changed
        let d = refresh(&mut cur, t1, || resolve(&[("proxy", "http://q:2")], &[]));
        assert_eq!(
            proxy(&d.settings, "https://scope.example/").as_deref(),
            Some("http://q:2")
        );
        // the file removed
        let e = refresh(&mut cur, None, || resolve(&[], &[]));
        assert_eq!(proxy(&e.settings, "https://scope.example/"), None);
    }

    /// the environment's NO_PROXY prefixes (`10.*`, `192.168.`), as ureq read them
    #[test]
    fn prefix_entries() {
        let l = |s: &str| list(s);
        assert!(no_proxy_matches(&l("10.*"), "10.1.2.3", 80));
        assert!(no_proxy_matches(&l("192.168."), "192.168.0.7", 443));
        assert!(!no_proxy_matches(&l("192.168."), "10.192.168.1", 443));
        assert!(no_proxy_matches(&l("intranet*"), "intranet-git", 443));
        assert!(
            no_proxy_matches(&l("10.*:8080"), "10.0.0.1", 8080)
                && !no_proxy_matches(&l("10.*:8080"), "10.0.0.1", 80)
        );
        // suffixes as before
        assert!(
            no_proxy_matches(&l(".corp"), "a.corp", 443)
                && no_proxy_matches(&l("*.corp"), "a.corp", 443)
        );
        let n = resolve(
            &[],
            &[
                ("HTTPS_PROXY", "http://env:3"),
                ("NO_PROXY", "localhost,10.*"),
            ],
        );
        assert_eq!(proxy(&n, "http://10.20.30.40:3000/x"), None);
        assert!(proxy(&n, "http://11.0.0.1/x").is_some());
    }

    /// an environment proxy that doesn't parse: the next one, with a warning (as ureq skipped it)
    #[test]
    fn an_unusable_environment_proxy_falls_through() {
        let n = resolve(
            &[],
            &[
                ("ALL_PROXY", "fakeproto://user:s3cret@x:1"),
                ("HTTPS_PROXY", "http://env:3"),
            ],
        );
        assert_eq!(
            proxy(&n, "https://scope.example/x").as_deref(),
            Some("http://env:3")
        );
        assert_eq!(n.warnings.len(), 1, "{:?}", n.warnings);
        assert!(
            n.warnings[0].contains("ALL_PROXY") && !n.warnings[0].contains("s3cret"),
            "{:?}",
            n.warnings
        );
    }

    /// a scheme-less proxy URL's credentials (ureq takes `user:password@host:port`) are masked too
    #[test]
    fn schemeless_credentials_are_redacted() {
        let n = resolve(&[("proxy", "user:s3cret@127.0.0.1:9")], &[]);
        let d = n.describe().join("\n");
        assert!(
            !d.contains("s3cret") && !d.contains("user") && d.contains("***@127.0.0.1:9"),
            "{d}"
        );
        // (taken, or refused with a warning: neither shows the password)
        let n = resolve(&[], &[("HTTPS_PROXY", "http://user:pa/ss@proxy.corp:3128")]);
        let d = format!("{}\n{}", n.describe().join("\n"), n.warnings.join("\n"));
        assert!(
            !d.contains("pa/ss") && d.contains("***@proxy.corp:3128"),
            "{d}"
        );
    }

    /// credentials in a proxy URL are never in what's printed
    #[test]
    fn credentials_are_redacted() {
        let n = resolve(&[("proxy", "http://user:s3cret@p.example:8080")], &[]);
        let d = n.describe().join("\n");
        assert!(
            !d.contains("s3cret") && !d.contains("user") && d.contains("p.example:8080"),
            "{d}"
        );
    }
}
