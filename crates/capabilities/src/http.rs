//! The capabilities over HTTP, on bitx's server (`bitx start`):
//!
//! - `GET  /api/v1`               every capability and method, with schemas (`harmony.capabilities`)
//! - `POST /api/v1/lanes/create`  calls `lanes.create`: the method name with `/` for `.`, JSON in, JSON out
//!
//! Errors are `{"error": {code, message, hint?}}` with the code's HTTP status (docs/harmony-2.md, D3).
//!
//! Only connections from this machine are served: their peer address is a loopback one, whatever the request's
//! headers say (`bitx start --host` lets other machines connect; there's no auth here). And since any web page the
//! user opens can send localhost requests, every request must also name a loopback host (or one in `BITX_API_HOSTS`, comma-separated: DNS rebinding), carry no other site's
//! `Origin`, and a POST must be `application/json` (a cross-site page can't send that without a CORS preflight,
//! which this server never approves).

use bit_core::ui::server::{Request, Response};
use harmony::{App, Error, Progress};
use serde_json::{json, Value};

const PREFIX: &str = "/api/v1";

/// The response for a request under `/api/v1`; `None` for any other path.
pub fn handle(app: &App, req: &Request) -> Option<Response> {
    let rest = req.path.strip_prefix(PREFIX)?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let rest = rest.trim_matches('/');
    Some(match respond(app, req, rest) {
        Ok(v) => Response::json(&v),
        Err(e) => error(&e),
    })
}

fn respond(app: &App, req: &Request, rest: &str) -> Result<Value, Error> {
    allowed(req)?;
    match (req.method.as_str(), rest) {
        ("GET" | "HEAD", "") => Ok(app.describe()),
        ("POST", "") => Err(Error::invalid_input("POST /api/v1/<capability>/<method>, e.g. /api/v1/lanes/create")),
        ("POST", path) => {
            let json_body = req.header("content-type").is_some_and(|c| c.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"));
            if !json_body {
                return Err(Error::invalid_input("the body must be JSON, sent with Content-Type: application/json"));
            }
            let input: Value = if req.body.iter().all(u8::is_ascii_whitespace) {
                json!({})
            } else {
                serde_json::from_slice(&req.body).map_err(|e| Error::invalid_input(format!("the body isn't JSON: {e}")))?
            };
            app.call(&path.replace('/', "."), input, &Progress::silent())
        }
        _ => Err(Error::invalid_input(format!("{} isn't supported here: methods are called with POST", req.method))),
    }
}

/// The peer, host and origin checks in the module docs.
fn allowed(req: &Request) -> Result<(), Error> {
    let denied = |why: String| Err(Error::new(harmony::Code::PermissionDenied, why));
    if !req.from_this_machine() {
        return denied("only connections from this machine can call the API".to_string());
    }
    let host = req.header("host").unwrap_or("");
    let name = host_name(host);
    let extra = std::env::var("BITX_API_HOSTS").unwrap_or_default();
    if !is_loopback(name) && !extra.split(',').map(str::trim).any(|h| !h.is_empty() && h.eq_ignore_ascii_case(name)) {
        return denied(format!("host {host:?} isn't this machine (allow it with BITX_API_HOSTS)"));
    }
    if let Some(origin) = req.header("origin") {
        let origin_host = origin.split_once("://").map(|(_, h)| h).unwrap_or(origin);
        if !origin_host.eq_ignore_ascii_case(host) {
            return denied(format!("requests from {origin} aren't accepted"));
        }
    }
    Ok(())
}

/// `localhost:3000` → `localhost`, `[::1]:3000` → `::1`.
fn host_name(host: &str) -> &str {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("");
    }
    host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
}

fn is_loopback(name: &str) -> bool {
    name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn error(e: &Error) -> Response {
    let body = serde_json::to_vec(&json!({ "error": e })).unwrap_or_default();
    Response::new(e.code.http_status(), "application/json; charset=utf-8", body)
}
