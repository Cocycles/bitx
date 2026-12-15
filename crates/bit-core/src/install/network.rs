//! How an install reaches the registries: proxies, TLS trust and concurrency, from npm's configuration
//! ([`super::npm_config`]), the environment, and the settings legacy Bit honors (workspace.jsonc's
//! `teambit.dependencies/dependency-resolver` and Bit's global config).
//!
//! Precedence, setting by setting (legacy's: the dependency-resolver config, then the package manager's, then Bit's):
//! - proxy: workspace.jsonc `httpsProxy` / `proxy`, then npm's `https-proxy` or `proxy` (pnpm's `http-proxy`: the
//!   same), then the environment as npm reads it (any case: `https_proxy` for https URLs; for http ones
//!   `https_proxy`, `http_proxy`, `proxy`), then Bit's `https_proxy` / `proxy`;
//! - no proxy: workspace.jsonc `noProxy`, npm's `noproxy` (`no-proxy`), `NO_PROXY`, Bit's `proxy.no_proxy`; a host
//!   matches an entry by its trailing domain labels (npm's `isNoProxy`);
//! - `strict-ssl`: workspace.jsonc `strictSsl`, npm's `strict-ssl`, Bit's `network.strict-ssl`;
//! - extra CA certificates, all of them added to the OS's trust store: workspace.jsonc `ca` / `cafile`, npm's `ca`
//!   / `cafile`, Bit's `network.ca` / `network.cafile`, and `NODE_EXTRA_CA_CERTS`;
//! - concurrency: workspace.jsonc `networkConcurrency`, npm's (pnpm's) `network-concurrency`, Bit's
//!   `network.concurrency`; tarballs download 16 at a time without one, as pnpm.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

use super::npm_config::{redact, split_url, Inputs, NpmConfig};

/// Tarballs downloaded at once when nothing configures it (pnpm's `network-concurrency` default).
pub const DEFAULT_TARBALL_CONCURRENCY: usize = 16;
/// Metadata requests at once when nothing configures it.
pub const DEFAULT_METADATA_CONCURRENCY: usize = 32;

/// A setting's value and where it came from.
pub type Sourced<T> = (T, String);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Network {
    pub https_proxy: Option<Sourced<String>>,
    pub http_proxy: Option<Sourced<String>>,
    pub no_proxy: Option<Sourced<Vec<String>>>,
    /// None: verify (npm's default)
    pub strict_ssl: Option<Sourced<bool>>,
    /// PEM data of the extra CA certificates
    pub ca: Vec<Sourced<Vec<u8>>>,
    pub concurrency: Option<Sourced<usize>>,
    /// settings that couldn't be used (a CA file that can't be read)
    pub warnings: Vec<String>,
}

fn usable(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && v != "false" && v != "null"
}

fn json_str(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| usable(s))
        .map(String::from)
}

fn json_list(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => s
            .split(',')
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())
            .collect(),
        Value::Array(a) => a
            .iter()
            .filter_map(|e| e.as_str())
            .flat_map(|s| s.split(','))
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_count(v: &Value) -> Option<usize> {
    match v {
        Value::Number(n) => n.as_u64().map(|n| n as usize),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| *n > 0)
}

impl Network {
    /// The settings from npm's configuration, the environment, workspace.jsonc's dependency-resolver config (`dr`)
    /// and Bit's global config (`bit`).
    pub fn resolve(
        npm: &NpmConfig,
        sys: &Inputs,
        dr: &Value,
        bit: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let mut n = Network::default();
        const WS: &str = "workspace.jsonc (teambit.dependencies/dependency-resolver)";
        let npm_str = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                npm.get_with_source(k)
                    .filter(|(v, _)| usable(v))
                    .map(|(v, s)| (v.trim().to_string(), format!("{s} ({k})")))
            })
        };
        let bit_str = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                bit(k)
                    .filter(|v| usable(v))
                    .map(|v| (v.trim().to_string(), format!("Bit config {k}")))
            })
        };
        let env = |names: &[&str]| {
            names.iter().find_map(|name| {
                sys.var_any_case(name)
                    .filter(|(_, v)| usable(v))
                    .map(|(k, v)| (v.trim().to_string(), format!("environment {k}")))
            })
        };

        let npm_proxy = npm_str(&["https-proxy", "proxy", "http-proxy"]);
        n.https_proxy = [json_str(&dr["httpsProxy"]), json_str(&dr["proxy"])]
            .into_iter()
            .flatten()
            .next()
            .map(|v| (v, WS.to_string()))
            .or_else(|| npm_proxy.clone())
            .or_else(|| env(&["https_proxy"]))
            .or_else(|| bit_str(&["https_proxy", "proxy"]));
        n.http_proxy = [json_str(&dr["proxy"]), json_str(&dr["httpsProxy"])]
            .into_iter()
            .flatten()
            .next()
            .map(|v| (v, WS.to_string()))
            .or(npm_proxy)
            .or_else(|| env(&["https_proxy", "http_proxy", "proxy"]))
            .or_else(|| bit_str(&["proxy", "https_proxy"]));

        let npm_no_proxy = ["noproxy", "no-proxy"].iter().find_map(|k| {
            let list: Vec<String> = npm
                .get_list(k)
                .iter()
                .flat_map(|v| v.split(','))
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty())
                .collect();
            (!list.is_empty()).then(|| {
                (
                    list,
                    npm.get_with_source(k)
                        .map(|(_, s)| format!("{s} ({k})"))
                        .unwrap_or_default(),
                )
            })
        });
        let ws_no_proxy = json_list(&dr["noProxy"]);
        n.no_proxy = (!ws_no_proxy.is_empty())
            .then(|| (ws_no_proxy, WS.to_string()))
            .or(npm_no_proxy)
            .or_else(|| env(&["no_proxy"]).map(|(v, s)| (json_list(&Value::String(v)), s)))
            .or_else(|| {
                bit_str(&["proxy.no_proxy"]).map(|(v, s)| (json_list(&Value::String(v)), s))
            });

        n.strict_ssl = parse_bool(&dr["strictSsl"])
            .map(|b| (b, WS.to_string()))
            .or_else(|| {
                npm.get_with_source("strict-ssl").and_then(|(v, s)| {
                    parse_bool(&Value::String(v.into())).map(|b| (b, format!("{s} (strict-ssl)")))
                })
            })
            .or_else(|| {
                [
                    "network.strict-ssl",
                    "network.strict_ssl",
                    "proxy.strict_ssl",
                ]
                .iter()
                .find_map(|k| {
                    bit(k)
                        .and_then(|v| parse_bool(&Value::String(v)))
                        .map(|b| (b, format!("Bit config {k}")))
                })
            });

        n.concurrency = parse_count(&dr["networkConcurrency"])
            .map(|c| (c, WS.to_string()))
            .or_else(|| {
                npm.get_with_source("network-concurrency")
                    .and_then(|(v, s)| {
                        parse_count(&Value::String(v.into()))
                            .map(|c| (c, format!("{s} (network-concurrency)")))
                    })
            })
            .or_else(|| {
                bit("network.concurrency")
                    .and_then(|v| parse_count(&Value::String(v)))
                    .map(|c| (c, "Bit config network.concurrency".to_string()))
            });

        // extra CA certificates: every source's, added to the OS's trust store
        let mut add_pem = |pem: String, source: String| {
            let pem = pem.replace("\\n", "\n");
            if pem.contains("-----BEGIN") {
                n.ca.push((pem.into_bytes(), source));
            }
        };
        for v in json_list_raw(&dr["ca"]) {
            add_pem(v, format!("{WS} ca"));
        }
        for v in npm.get_list("ca").into_iter().filter(|v| usable(v)) {
            let s = npm
                .get_with_source("ca")
                .map(|(_, s)| format!("{s} (ca)"))
                .unwrap_or_default();
            add_pem(v, s);
        }
        for k in ["network.ca", "proxy.ca"] {
            if let Some(v) = bit(k).filter(|v| usable(v)) {
                add_pem(v, format!("Bit config {k}"));
            }
        }
        let mut files: Vec<(std::path::PathBuf, String)> = Vec::new();
        if let Some(f) = json_str(&dr["cafile"]) {
            files.push((sys_path(sys, &f), format!("{WS} cafile")));
        }
        if let Some((f, s)) = npm.get_with_source("cafile").filter(|(v, _)| usable(v)) {
            files.push((sys_path(sys, f), format!("{s} (cafile)")));
        }
        for k in ["network.cafile", "proxy.cafile"] {
            if let Some(f) = bit(k).filter(|v| usable(v)) {
                files.push((sys_path(sys, &f), format!("Bit config {k}")));
            }
        }
        if let Some(f) = sys.var("NODE_EXTRA_CA_CERTS") {
            files.push((
                sys_path(sys, f),
                "environment NODE_EXTRA_CA_CERTS".to_string(),
            ));
        }
        for (path, source) in files {
            match std::fs::read(&path) {
                Ok(bytes) => n.ca.push((bytes, format!("{source}: {}", path.display()))),
                Err(e) => n.warnings.push(format!(
                    "the CA file {} ({source}) can't be read: {e}",
                    path.display()
                )),
            }
        }
        n
    }

    pub fn tarball_concurrency(&self) -> usize {
        self.concurrency
            .as_ref()
            .map_or(DEFAULT_TARBALL_CONCURRENCY, |(c, _)| *c)
    }

    pub fn metadata_concurrency(&self) -> usize {
        self.concurrency
            .as_ref()
            .map_or(DEFAULT_METADATA_CONCURRENCY, |(c, _)| *c)
    }

    /// The proxy a request to `url` goes through, if any.
    pub fn proxy_for(&self, url: &str) -> Option<&Sourced<String>> {
        let (scheme, host, _) = split_url(url)?;
        let proxy = if scheme.eq_ignore_ascii_case("https") {
            self.https_proxy.as_ref()
        } else {
            self.http_proxy.as_ref()
        }?;
        if self
            .no_proxy
            .as_ref()
            .is_some_and(|(list, _)| no_proxy_matches(list, &host))
        {
            return None;
        }
        Some(proxy)
    }

    /// One line per setting in effect, credentials redacted (for `bitx doctor` and an install that can't connect).
    pub fn describe(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some((p, s)) = &self.https_proxy {
            out.push(format!("https proxy {} (from {s})", redact(p)));
        }
        if let Some((p, s)) = &self.http_proxy {
            if self.https_proxy.as_ref().is_none_or(|(h, _)| h != p) {
                out.push(format!("http proxy {} (from {s})", redact(p)));
            }
        }
        if let Some((l, s)) = &self.no_proxy {
            out.push(format!("no proxy for {} (from {s})", l.join(",")));
        }
        if let Some((b, s)) = &self.strict_ssl {
            out.push(format!("strict-ssl {b} (from {s})"));
        }
        for (_, s) in &self.ca {
            out.push(format!("extra CA certificates from {s}"));
        }
        if let Some((c, s)) = &self.concurrency {
            out.push(format!("network-concurrency {c} (from {s})"));
        }
        out
    }
}

fn sys_path(sys: &Inputs, v: &str) -> std::path::PathBuf {
    let home_rel = v.strip_prefix("~/").or_else(|| {
        if sys.windows {
            v.strip_prefix("~\\")
        } else {
            None
        }
    });
    match home_rel {
        Some(rest) => sys.home.join(rest),
        None if std::path::Path::new(v).is_absolute() => v.into(),
        None => sys.cwd.join(v),
    }
}

/// A string or a list of strings, each as it is (PEM data has no commas to split at, but may hold several certificates).
fn json_list_raw(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) if usable(s) => vec![s.clone()],
        Value::Array(a) => a
            .iter()
            .filter_map(|e| e.as_str())
            .filter(|s| usable(s))
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

/// npm's `isNoProxy`: an entry matches a host whose trailing labels are the entry's (`example.com` and
/// `.example.com` match `example.com` and `a.example.com`); `*` matches every host (and a leading `*.` is a dot).
pub fn no_proxy_matches(list: &[String], host: &str) -> bool {
    let hostname = host
        .rsplit_once(':')
        .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()))
        .map_or(host, |(h, _)| h);
    let host_labels: Vec<&str> = hostname.split('.').rev().collect();
    list.iter().any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        if entry == "*" {
            return true;
        }
        let entry = entry.trim_start_matches('*');
        let labels: Vec<&str> = entry.split('.').filter(|l| !l.is_empty()).rev().collect();
        !labels.is_empty()
            && labels
                .iter()
                .enumerate()
                .all(|(i, l)| host_labels.get(i) == Some(l))
    })
}

/// The HTTP clients an install uses: one per proxy in effect, each with the TLS trust the settings give.
pub struct Agents {
    direct: ureq::Agent,
    https: Option<ureq::Agent>,
    http: Option<ureq::Agent>,
    settings: Network,
}

impl Agents {
    pub fn for_url(&self, url: &str) -> &ureq::Agent {
        let https = url
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("https:"));
        let proxied = if https {
            self.https.as_ref()
        } else {
            self.http.as_ref()
        };
        match proxied {
            Some(a) if self.settings.proxy_for(url).is_some() => a,
            _ => &self.direct,
        }
    }
}

/// The settings an install runs with, and their clients (built once: loading the OS's certificates takes a moment).
pub struct NetworkState {
    pub settings: Network,
    agents: OnceLock<Arc<Agents>>,
}

impl NetworkState {
    pub fn agents(&self) -> Arc<Agents> {
        self.agents
            .get_or_init(|| Arc::new(build_agents(&self.settings)))
            .clone()
    }
}

static CURRENT: Mutex<Option<Arc<NetworkState>>> = Mutex::new(None);

/// Make `settings` the ones this process's registry clients use (kept as they are when they didn't change).
pub fn install(settings: Network) -> Arc<NetworkState> {
    let mut cur = CURRENT.lock().unwrap();
    if let Some(c) = cur.as_ref().filter(|c| c.settings == settings) {
        return c.clone();
    }
    let state = Arc::new(NetworkState {
        settings,
        agents: OnceLock::new(),
    });
    *cur = Some(state.clone());
    state
}

/// The settings the registry clients use: the last [`install`]ed (by `Registries::load`), else none.
pub fn current() -> Arc<NetworkState> {
    let mut cur = CURRENT.lock().unwrap();
    cur.get_or_insert_with(|| {
        Arc::new(NetworkState {
            settings: Network::default(),
            agents: OnceLock::new(),
        })
    })
    .clone()
}

pub(crate) fn tls_config(n: &Network) -> ureq::tls::TlsConfig {
    // the OS's trust store (and the web's roots, for a system with none) plus the configured certificates
    let cas: Vec<&[u8]> = n.ca.iter().map(|(p, _)| p.as_slice()).collect();
    crate::net::tls_config(n.strict_ssl.as_ref().is_none_or(|(s, _)| *s), &cas, None)
}

/// How long a registry may take to start answering a request (`BITX_REGISTRY_RESPONSE_TIMEOUT`, seconds; 60): a slow
/// proxy can be given longer, and a test a registry that never answers without waiting a minute per request.
fn response_timeout() -> Duration {
    Duration::from_secs(
        std::env::var("BITX_REGISTRY_RESPONSE_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n: &u64| *n > 0)
            .unwrap_or(60),
    )
}

fn build_agents(n: &Network) -> Agents {
    let tls = tls_config(n);
    let build = |proxy: Option<&str>| -> Option<ureq::Agent> {
        let proxy = match proxy {
            Some(p) => Some(ureq::Proxy::new(p).ok()?),
            None => None,
        };
        // every phase bounded: a registry that stalls mid-response (seen on a body read that never ended) must fail
        // the request, not hang the install
        Some(
            crate::diag::http::config_builder()
                .tls_config(tls.clone())
                .proxy(proxy)
                .timeout_global(Some(Duration::from_secs(300)))
                .timeout_connect(Some(Duration::from_secs(20)))
                .timeout_recv_response(Some(response_timeout()))
                .timeout_recv_body(Some(Duration::from_secs(180)))
                .http_status_as_error(false)
                .build()
                .into(),
        )
    };
    Agents {
        direct: build(None).expect("a client without a proxy"),
        https: n.https_proxy.as_ref().and_then(|(p, _)| build(Some(p))),
        http: n.http_proxy.as_ref().and_then(|(p, _)| build(Some(p))),
        settings: n.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sys(env: &[(&str, &str)]) -> Inputs {
        Inputs {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            home: "/nonexistent-home".into(),
            cwd: "/nonexistent-cwd".into(),
            node: None,
            npm: None,
            windows: false,
            macos: false,
        }
    }

    fn npm(env: &[(&str, &str)]) -> NpmConfig {
        let dir = std::env::temp_dir().join(format!("bitx-net-{}", uuid::Uuid::new_v4().simple()));
        NpmConfig::from_inputs(&dir, &sys(env))
    }

    #[test]
    fn proxies_in_precedence() {
        let none = |_: &str| None;
        // the environment as npm reads it: https_proxy for https URLs, any case
        let env = [
            ("HTTPS_PROXY", "http://env-https:1"),
            ("http_proxy", "http://env-http:2"),
        ];
        let n = Network::resolve(&npm(&[]), &sys(&env), &Value::Null, &none);
        assert_eq!(
            n.proxy_for("https://registry.example/x").unwrap().0,
            "http://env-https:1"
        );
        assert_eq!(
            n.proxy_for("http://registry.example/x").unwrap().0,
            "http://env-https:1"
        );
        let n = Network::resolve(
            &npm(&[]),
            &sys(&[("http_proxy", "http://env-http:2")]),
            &Value::Null,
            &none,
        );
        assert!(
            n.proxy_for("https://registry.example/x").is_none(),
            "npm doesn't take http_proxy for https"
        );
        assert_eq!(
            n.proxy_for("http://registry.example/x").unwrap().0,
            "http://env-http:2"
        );
        // npm's config over the environment, workspace.jsonc over both, Bit's config last
        let n = Network::resolve(
            &npm(&[("npm_config_proxy", "http://npm-proxy:3")]),
            &sys(&env),
            &Value::Null,
            &none,
        );
        assert_eq!(
            n.proxy_for("https://r.example/").unwrap().0,
            "http://npm-proxy:3"
        );
        let n = Network::resolve(
            &npm(&[("npm_config_proxy", "http://npm-proxy:3")]),
            &sys(&env),
            &json!({ "httpsProxy": "http://ws:4" }),
            &none,
        );
        assert_eq!(n.proxy_for("https://r.example/").unwrap().0, "http://ws:4");
        let bit = |k: &str| (k == "proxy").then(|| "http://bit:5".to_string());
        let n = Network::resolve(&npm(&[]), &sys(&[]), &Value::Null, &bit);
        assert_eq!(n.proxy_for("https://r.example/").unwrap().0, "http://bit:5");
        // no proxy
        let n = Network::resolve(
            &npm(&[("npm_config_noproxy", "internal.example,.corp")]),
            &sys(&env),
            &Value::Null,
            &none,
        );
        assert!(n.proxy_for("https://art.internal.example/x").is_none());
        assert!(n.proxy_for("https://corp/x").is_none());
        assert!(n.proxy_for("https://registry.npmjs.org/x").is_some());
    }

    #[test]
    fn tls_and_concurrency() {
        let none = |_: &str| None;
        let n = Network::resolve(
            &npm(&[
                ("npm_config_strict_ssl", "false"),
                ("npm_config_network_concurrency", "4"),
            ]),
            &sys(&[]),
            &Value::Null,
            &none,
        );
        assert_eq!(n.strict_ssl.as_ref().unwrap().0, false);
        assert_eq!(n.tarball_concurrency(), 4);
        assert_eq!(n.metadata_concurrency(), 4);
        let n = Network::resolve(
            &npm(&[]),
            &sys(&[]),
            &json!({ "networkConcurrency": 2, "strictSsl": "true" }),
            &none,
        );
        assert_eq!(n.tarball_concurrency(), 2);
        assert_eq!(n.strict_ssl.as_ref().unwrap().0, true);
        let n = Network::resolve(&npm(&[]), &sys(&[]), &Value::Null, &none);
        assert_eq!(
            (n.tarball_concurrency(), n.metadata_concurrency()),
            (DEFAULT_TARBALL_CONCURRENCY, DEFAULT_METADATA_CONCURRENCY)
        );
        let n = Network::resolve(
            &npm(&[]),
            &sys(&[("NODE_EXTRA_CA_CERTS", "/nonexistent/ca.pem")]),
            &Value::Null,
            &none,
        );
        assert!(n.ca.is_empty() && n.warnings.len() == 1, "{:?}", n.warnings);
    }

    #[test]
    fn no_proxy_entries() {
        let l = |s: &str| s.split(',').map(String::from).collect::<Vec<_>>();
        assert!(no_proxy_matches(&l("example.com"), "a.example.com"));
        assert!(no_proxy_matches(&l(".example.com"), "example.com"));
        assert!(no_proxy_matches(&l("*.example.com"), "a.example.com"));
        assert!(no_proxy_matches(
            &l("localhost,127.0.0.1"),
            "127.0.0.1:4873"
        ));
        assert!(!no_proxy_matches(&l("example.com"), "badexample.com"));
        assert!(no_proxy_matches(&l("*"), "anything"));
    }
}
