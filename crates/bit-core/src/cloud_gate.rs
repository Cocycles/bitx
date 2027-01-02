//! `BITX_BIT_CLOUD=off`: which requests to bit.cloud may be sent, and the ureq middleware that refuses the rest.
//! Below remote: every HTTP agent (platform, diag) installs the gate.

use crate::global_config::GlobalConfig;

/// bit.cloud's npm registry (what Bit's packages are installed from, and what a company registry proxies for them).
pub const BIT_REGISTRY: &str = "https://node-registry.bit.cloud";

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
    !bit_cloud_off() || is_loopback(url)
}

/// Whether `url`'s host is this machine (`localhost`, a loopback address): the stand-ins `BITX_BIT_CLOUD=off` allows.
pub fn is_loopback(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if host.starts_with('[') { host.split(']').next().map(|h| &h[1..]).unwrap_or_default() } else { host.split(':').next().unwrap_or_default() };
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// bit.cloud's own registry hosts: `node-registry.bit.cloud` and `node-registry.<cloud_domain>` - read once. Never
/// what Bit's `registry` setting points at (a company's Artifactory, often the npmrc's registry too), nor npm's.
fn cloud_registry_hosts() -> &'static [String] {
    static HOSTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    HOSTS.get_or_init(|| {
        let cfg = GlobalConfig::load();
        let mut hosts = vec![bare_host(BIT_REGISTRY), format!("node-registry.{}", cfg.cloud_domain().to_ascii_lowercase())];
        hosts.retain(|h| !h.is_empty() && h != "registry.npmjs.org");
        hosts.sort();
        hosts.dedup();
        hosts
    })
}

/// A URL's host name alone (no credentials or port), lower-cased.
fn bare_host(url: &str) -> String {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', '?']).next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    host.split(':').next().unwrap_or_default().to_ascii_lowercase()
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
    fn handle(&self, request: ureq::http::Request<ureq::SendBody>, next: ureq::middleware::MiddlewareNext) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        if bit_cloud_off() {
            let uri = request.uri().to_string();
            if is_cloud_registry_url(&uri) && !is_loopback(&uri) {
                let shown = uri.split(['?', '#']).next().unwrap_or(&uri).to_string();
                crate::progress::log(&format!("bit.cloud is off (BITX_BIT_CLOUD=off): refused {} {shown}", request.method()));
                return Err(ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("bit.cloud is off (BITX_BIT_CLOUD=off): {shown} isn't asked"))));
            }
        }
        next.handle(request)
    }
}

#[cfg(test)]
mod loopback_tests {
    use super::is_loopback;

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://127.0.0.1:4000"));
        assert!(is_loopback("http://localhost/x"));
        assert!(is_loopback("http://[::1]:80"));
        assert!(!is_loopback("https://api.v2.bit.cloud"));
        assert!(!is_loopback("https://127.0.0.1.evil.com"));
    }
}
