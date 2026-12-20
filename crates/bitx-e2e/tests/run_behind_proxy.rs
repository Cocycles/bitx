//! `bitx run` in a sandbox whose only way out is an HTTP proxy: Bit's runtime passes an agent of its own to its scope
//! requests (remote resolution, object fetches from bit.cloud) and ignores the proxy environment variables, so its
//! first request spoke TLS to a network answering plain HTTP. bitx's preload (node_env.rs) sends them through the
//! proxy - `HTTPS_PROXY` or `bitx config set https_proxy`, the credentials in its URL as Proxy-Authorization on
//! CONNECT, `NO_PROXY` hosts direct - and a request failing on the proxy says what to set instead of Bit's stack.
//! Bit's engine only: the app's own requests go as they would without bitx, unless `BITX_NODE_PROXY=all`.
//!
//! Offline: Bit's framework is a stand-in whose `loadBit` makes the request the way Bit's scope client does (node-fetch
//! over `https.request`, an agentkeepalive-like agent of its own) to a `.invalid` host, the proxy a loopback CONNECT
//! proxy recording what it's asked and tunnelling to a loopback server that only reads.

use crate::common;

use common::*;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

const HOST: &str = "scope.example.invalid";

fn has_node() -> bool {
    std::process::Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// A loopback CONNECT proxy wanting `auth` (a `Proxy-Authorization` value; None: none); each request's head recorded,
/// a tunnel it opens going to a loopback server that reads and closes, whatever host was asked for.
struct Proxy {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Proxy {
    fn start(auth: Option<&'static str>) -> Self {
        let sink = TcpListener::bind("127.0.0.1:0").unwrap();
        let sink_port = sink.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut c in sink.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || {
                    let mut reader = std::io::BufReader::new(client.try_clone().unwrap());
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        head.push_str(&line);
                    }
                    s.lock().unwrap().push(head.clone());
                    let mut client = client;
                    if let Some(want) = auth {
                        if !head.lines().any(|l| l.eq_ignore_ascii_case(&format!("proxy-authorization: {want}"))) {
                            let _ = client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\nContent-Length: 0\r\n\r\n");
                            return;
                        }
                    }
                    let Ok(up) = TcpStream::connect(("127.0.0.1", sink_port)) else { return };
                    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                    let (mut c2, mut u2) = (client.try_clone().unwrap(), up.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c2, &mut u2);
                    });
                    let (mut up, mut client) = (up, client);
                    let _ = std::io::copy(&mut up, &mut client);
                    let _ = client.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        Proxy { port, seen }
    }

    fn connects_to(&self, host_port: &str) -> Vec<String> {
        let want = format!("CONNECT {host_port} HTTP/1.1");
        self.seen.lock().unwrap().iter().filter(|h| h.lines().next() == Some(want.as_str())).cloned().collect()
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// A loopback server answering TLS in plain HTTP - what a sandbox's network does to a connection not through its
/// proxy (`EPROTO … wrong version number`).
fn plain_http_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf);
            let _ = c.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    port
}

/// The host an app's own request goes to.
const APP_HOST: &str = "app.example.invalid";

/// A Node script making one https request to `APP_HOST` on the default agent, then exiting (an app's server asking
/// an API).
fn app_request_js() -> String {
    format!("const req = require('https').get('https://{APP_HOST}/api', (res) => {{ res.resume(); process.exit(0); }});\nreq.on('error', () => process.exit(0));\nsetTimeout(() => process.exit(0), 15000).unref();\n")
}

/// Bit's framework as a stand-in: `loadBit` forks the app's server (its own request to `APP_HOST`), waits for it,
/// then POSTs to `$SCOPE_URL` (default `https://scope.example.invalid/graphql`)
/// on an agent of its own, a failure thrown as node-fetch words it under Bit's remote resolution.
fn stand_in_bit(h: &Helper) {
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        &format!(
            "const https = require('https');\nconst path = require('path');\nconst agent = new https.Agent({{ keepAlive: true, maxSockets: 15 }});\nexports.loadBit = () => new Promise((resolve, reject) => {{\n  require('child_process').fork(path.join(__dirname, 'app-server.js')).on('exit', () => {{\n    const url = process.env.SCOPE_URL || 'https://{HOST}/graphql';\n    const req = https.request(url, {{ method: 'POST', agent, headers: {{ 'content-type': 'application/json' }} }}, (res) => {{ res.resume(); res.on('end', () => {{ console.log('scope answered ' + res.statusCode); process.exit(0); }}); }});\n    req.on('error', (e) => reject(new Error(`bitdev.node: request to ${{url}} failed, reason: ${{e.message}}`)));\n    req.end('{{}}');\n  }});\n}});\n"
        ),
    );
    // the app's server, which Bit's runtime forks: its own request to an API
    h.write("node_modules/@teambit/bit/dist/app-server.js", &app_request_js());
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
}

fn run(h: &Helper, env: &[(&str, &str)]) -> Run {
    let mut all = vec![("BITX_BIT_CLOUD", "off")];
    all.extend_from_slice(env);
    h.run_with("run my-app --skip-compile --no-browser", &all)
}

/// `HTTPS_PROXY` with credentials: Bit's runtime asks the proxy for a tunnel to the scope's host, the credentials
/// (decoded) as Basic Proxy-Authorization; the password never printed.
#[test]
fn the_runtime_s_scope_requests_go_through_https_proxy_with_its_credentials() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    // `Basic base64("corp-user:s3cr@t")`
    let proxy = Proxy::start(Some("Basic Y29ycC11c2VyOnMzY3JAdA=="));
    let url = format!("http://corp-user:s3cr%40t@127.0.0.1:{}", proxy.port);
    let r = run(&h, &[("HTTPS_PROXY", &url), ("NO_PROXY", "localhost,127.0.0.1")]);
    let connects = proxy.connects_to(&format!("{HOST}:443"));
    assert!(!connects.is_empty(), "the runtime's request didn't go through the proxy: {:?}\n{}", proxy.heads(), r.out);
    assert!(!r.out.contains("s3cr"), "the proxy's password printed:\n{}", r.out);
    // Bit's engine only: the app's server it forked asks its API as it would without bitx
    assert!(proxy.connects_to(&format!("{APP_HOST}:443")).is_empty(), "the app's own request went through the proxy: {:?}", proxy.heads());
    // the lower-case names too
    let proxy = Proxy::start(None);
    let r = run(&h, &[("https_proxy", &format!("http://127.0.0.1:{}", proxy.port))]);
    assert!(!proxy.connects_to(&format!("{HOST}:443")).is_empty(), "{:?}\n{}", proxy.heads(), r.out);
}

/// `BITX_NODE_PROXY=all`: the app's server Bit's runtime forks sends its own request through the proxy too.
#[test]
fn bitx_node_proxy_all_proxies_the_app_s_own_requests() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let proxy = Proxy::start(None);
    let r = run(&h, &[("HTTPS_PROXY", &format!("http://127.0.0.1:{}", proxy.port)), ("BITX_NODE_PROXY", "all")]);
    assert!(!proxy.connects_to(&format!("{APP_HOST}:443")).is_empty(), "{:?}\n{}", proxy.heads(), r.out);
    assert!(!proxy.connects_to(&format!("{HOST}:443")).is_empty(), "{:?}\n{}", proxy.heads(), r.out);
}

/// A package-script app (its own dev script, no Bit runtime) is the user's process: its request goes as it would
/// without bitx - through the proxy only with `BITX_NODE_PROXY=all`.
#[test]
fn a_package_script_app_is_proxied_only_with_all() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "root", "private": true, "workspaces": ["apps/*"] }"#);
    h.write("apps/web/package.json", r#"{ "name": "web", "version": "1.0.0", "main": "index.js", "dependencies": { "next": "^16.0.0" }, "scripts": { "dev": "node serve.js" } }"#);
    h.write("apps/web/index.js", "module.exports = {};\n");
    h.write("apps/web/serve.js", &app_request_js());
    let proxy = Proxy::start(None);
    let url = format!("http://127.0.0.1:{}", proxy.port);
    let r = h.run_with("run web --skip-compile", &[("HTTPS_PROXY", &url)]);
    assert!(proxy.heads().is_empty(), "{:?}\n{}", proxy.heads(), r.out);
    let r = h.run_with("run web --skip-compile", &[("HTTPS_PROXY", &url), ("BITX_NODE_PROXY", "all")]);
    assert!(!proxy.connects_to(&format!("{APP_HOST}:443")).is_empty(), "{:?}\n{}", proxy.heads(), r.out);
}

/// `bitx config set https_proxy` (bitx's config, which Bit's runtime doesn't read) reaches the runtime's requests.
#[test]
fn bitx_config_s_proxy_reaches_the_runtime() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let proxy = Proxy::start(Some("Basic Y29ycC11c2VyOnMzY3JAdA=="));
    h.bit(&format!("config set https_proxy http://corp-user:s3cr%40t@127.0.0.1:{}", proxy.port));
    let r = run(&h, &[]);
    assert!(!proxy.connects_to(&format!("{HOST}:443")).is_empty(), "{:?}\n{}", proxy.heads(), r.out);
    assert!(!r.out.contains("s3cr"), "{}", r.out);
    // BITX_NODE_PROXY=off: left to Bit's own settings
    let before = proxy.heads().len();
    let r = run(&h, &[("BITX_NODE_PROXY", "off")]);
    assert_eq!(proxy.heads().len(), before, "{:?}\n{}", proxy.heads(), r.out);
}

/// A `NO_PROXY` host goes straight to it: the proxy sees nothing.
#[test]
fn a_no_proxy_host_goes_direct() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let proxy = Proxy::start(None);
    let r = run(&h, &[("HTTPS_PROXY", &format!("http://127.0.0.1:{}", proxy.port)), ("NO_PROXY", "localhost,example.invalid")]);
    assert!(proxy.heads().is_empty(), "{:?}\n{}", proxy.heads(), r.out);
    assert!(!r.ok, "{}", r.out);
}

/// Credentials the proxy refuses: the run fails saying so - the proxy named without its password, what to set -
/// instead of Bit's stack.
#[test]
fn a_refused_proxy_says_what_to_set() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let proxy = Proxy::start(Some("Basic Y29ycC11c2VyOnMzY3JAdA=="));
    let r = run(&h, &[("HTTPS_PROXY", &format!("http://corp-user:planted-wrong-pass@127.0.0.1:{}", proxy.port))]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("the proxy http://***@127.0.0.1:{} (environment HTTPS_PROXY) refused to tunnel to {HOST}:443: HTTP/1.1 407", proxy.port)), "{}", r.out);
    assert!(r.out.contains("hint: the request went through the proxy from environment HTTPS_PROXY") && r.out.contains("bitx config set https_proxy"), "{}", r.out);
    assert!(!r.out.contains("planted-wrong-pass"), "{}", r.out);
    assert!(!r.out.contains("    at "), "Bit's stack printed:\n{}", r.out);
}

/// A TLS connection a network answers in plain HTTP (`EPROTO … wrong version number`): a hint naming the proxy
/// settings - with no proxy set, to set one; with one set, that the host went direct (loopback, NO_PROXY).
#[test]
fn a_tls_request_answered_in_plain_http_hints_at_the_proxy() {
    if !has_node() {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let scope = format!("https://127.0.0.1:{}/graphql", plain_http_server());
    let r = run(&h, &[("SCOPE_URL", &scope)]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("hint: a TLS connection was answered in plain HTTP, as on a network that only lets an HTTP proxy out") && r.out.contains("HTTPS_PROXY"), "{}", r.out);
    assert!(!r.out.contains("    at "), "{}", r.out);
    let proxy = Proxy::start(None);
    let r = run(&h, &[("SCOPE_URL", &scope), ("HTTPS_PROXY", &format!("http://127.0.0.1:{}", proxy.port)), ("NO_PROXY", "internal.example")]);
    assert!(r.out.contains("hint: a TLS connection was answered in plain HTTP: the request didn't go through the proxy from environment HTTPS_PROXY") && r.out.contains("internal.example"), "{}", r.out);
}
