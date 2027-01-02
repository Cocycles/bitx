//! `/api/v1` on bitx's server: routing, status codes, and the browser protections.

use bit_core::ui::server::{Request, Response};
use bit_core::workspace::init::{init, InitOptions};
use serde_json::Value;

fn workspace() -> (tempfile::TempDir, harmony::App) {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    (dir, app)
}

fn req(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
    let mut all = vec![("Host".to_string(), "localhost:3000".to_string())];
    for (k, v) in headers {
        all.retain(|(h, _)| !h.eq_ignore_ascii_case(k));
        all.push((k.to_string(), v.to_string()));
    }
    Request { method: method.into(), path: path.into(), query: String::new(), headers: all, body: body.as_bytes().to_vec(), peer: Some("127.0.0.1:50000".parse().unwrap()) }
}

fn post(path: &str, body: &str) -> Request {
    req("POST", path, &[("Content-Type", "application/json")], body)
}

fn body(r: &Response) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

#[test]
fn calls_methods_by_path() {
    let (_dir, app) = workspace();
    let r = bitx_capabilities::http::handle(&app, &post("/api/v1/lanes/create", r#"{"name":"feat"}"#)).unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["id"], "acme.web/feat");

    let r = bitx_capabilities::http::handle(&app, &post("/api/v1/lanes/list", "")).unwrap();
    assert_eq!(body(&r)["current"], "acme.web/feat");
}

#[test]
fn lists_capabilities() {
    let (_dir, app) = workspace();
    let r = bitx_capabilities::http::handle(&app, &req("GET", "/api/v1", &[], "")).unwrap();
    assert_eq!(r.status, 200);
    let ids: Vec<_> = body(&r)["capabilities"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect();
    assert!(ids.contains(&"cocycles.units/lanes".to_string()));
}

#[test]
fn errors_map_to_statuses() {
    let (_dir, app) = workspace();
    let h = |r: Request| bitx_capabilities::http::handle(&app, &r).unwrap();
    let missing = h(post("/api/v1/lanes/show", r#"{"name":"nope"}"#));
    assert_eq!(missing.status, 404);
    assert_eq!(body(&missing)["error"]["code"], "not_found");
    assert_eq!(h(post("/api/v1/lanes/nothing", "{}")).status, 404);
    assert_eq!(h(post("/api/v1/lanes/create", "{oops")).status, 400);
    assert_eq!(h(req("GET", "/api/v1/lanes/list", &[], "")).status, 400);

    // bit-core's own failures: a lane that exists, one that doesn't, the checked-out one
    assert_eq!(h(post("/api/v1/lanes/create", r#"{"name":"feat"}"#)).status, 200);
    let taken = h(post("/api/v1/lanes/create", r#"{"name":"feat"}"#));
    assert_eq!(taken.status, 409);
    assert_eq!(body(&taken)["error"]["code"], "conflict");
    assert_eq!(body(&taken)["error"]["message"], "lane acme.web/feat already exists");
    let gone = h(post("/api/v1/lanes/remove", r#"{"names":["nope"]}"#));
    assert_eq!((gone.status, body(&gone)["error"]["code"].as_str()), (404, Some("not_found")));
    let current = h(post("/api/v1/lanes/remove", r#"{"names":["feat"]}"#));
    assert_eq!((current.status, body(&current)["error"]["code"].as_str()), (412, Some("precondition_failed")));
}

#[test]
fn other_paths_pass_through() {
    let (_dir, app) = workspace();
    for path in ["/api/acme.web/button/~aspect/preview", "/api/v10/x", "/graphql", "/"] {
        assert!(bitx_capabilities::http::handle(&app, &post(path, "{}")).is_none(), "{path}");
    }
}

#[test]
fn browsers_on_other_sites_are_refused() {
    let (_dir, app) = workspace();
    let h = |r: Request| bitx_capabilities::http::handle(&app, &r).unwrap();

    // a cross-site form or fetch without a preflight: not JSON
    let r = h(req("POST", "/api/v1/lanes/create", &[("Content-Type", "text/plain")], r#"{"name":"x"}"#));
    assert_eq!(r.status, 400);
    // another site's page
    let r = h(req("POST", "/api/v1/lanes/create", &[("Content-Type", "application/json"), ("Origin", "https://evil.example")], r#"{"name":"x"}"#));
    assert_eq!(r.status, 403);
    // DNS rebinding: a foreign host name pointing at 127.0.0.1
    let r = h(req("POST", "/api/v1/lanes/create", &[("Content-Type", "application/json"), ("Host", "evil.example:3000")], r#"{"name":"x"}"#));
    assert_eq!(r.status, 403);
    // nothing was created
    let list = h(post("/api/v1/lanes/list", "{}"));
    assert_eq!(body(&list)["lanes"].as_array().unwrap().len(), 1);

    // the UI itself (same origin) and loopback addresses are fine
    let r = h(req("POST", "/api/v1/lanes/list", &[("Content-Type", "application/json"), ("Origin", "http://localhost:3000")], "{}"));
    assert_eq!(r.status, 200);
    let r = h(req("POST", "/api/v1/lanes/list", &[("Content-Type", "application/json; charset=utf-8"), ("Host", "127.0.0.1:3000")], "{}"));
    assert_eq!(r.status, 200);
}

/// `bitx start --host`: another machine's connection is refused, whatever its headers claim.
#[test]
fn other_machines_are_refused() {
    let (_dir, app) = workspace();
    for peer in [Some("192.168.1.20:50000"), Some("[::ffff:10.0.0.7]:50000"), None] {
        let mut r = post("/api/v1/lanes/create", r#"{"name":"x"}"#);
        r.peer = peer.map(|p| p.parse().unwrap());
        assert_eq!(bitx_capabilities::http::handle(&app, &r).unwrap().status, 403, "{peer:?}");
        let mut r = req("GET", "/api/v1", &[], "");
        r.peer = peer.map(|p| p.parse().unwrap());
        assert_eq!(bitx_capabilities::http::handle(&app, &r).unwrap().status, 403, "{peer:?}");
    }
    let list = bitx_capabilities::http::handle(&app, &post("/api/v1/lanes/list", "{}")).unwrap();
    assert_eq!(body(&list)["lanes"].as_array().unwrap().len(), 1);
}
