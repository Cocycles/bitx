//! `bitx start` follows the workspace live: a component added (`bitx add`, or a new package in a manifest
//! workspace) shows up in the UI and a removed one leaves it, and a component on an env new since start gets a
//! preview server without a restart. Offline: the prebuilt UI and preview runtime packages (at the versions
//! bitx pins) and the envs are small stand-ins in the workspace's node_modules - a stand-in env's dev server is
//! a plain http server.

use crate::common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

/// The versions bitx's runtime.rs pins (it takes the workspace's copy at exactly that version).
const UI_VERSION: &str = "1.0.1257";
const PREVIEW_VERSION: &str = "1.0.1259";

/// A running `bitx start`, stopped when dropped.
struct Start {
    child: Child,
    port: u16,
    log: std::path::PathBuf,
}

impl Drop for Start {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Start {
    /// An HTTP request to the UI server: the response's body (None: not answering).
    fn request(&self, method: &str, path: &str, body: &str) -> Option<String> {
        self.request_at("127.0.0.1".parse().unwrap(), method, path, body, &[]).map(|(_, body)| body)
    }

    /// An HTTP request to the UI server at `ip` with extra `headers`: the response's status and body (None: not
    /// answering, or no connection)
    fn request_at(&self, ip: std::net::IpAddr, method: &str, path: &str, body: &str, headers: &[(&str, &str)]) -> Option<(u16, String)> {
        let mut s = TcpStream::connect_timeout(&std::net::SocketAddr::new(ip, self.port), Duration::from_secs(3)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(20))).ok()?;
        let host = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")).map_or("localhost", |(_, v)| v);
        let extra: String = headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("host")).map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        s.write_all(req.as_bytes()).ok()?;
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let text = String::from_utf8_lossy(&out).into_owned();
        let (head, body) = text.split_once("\r\n\r\n")?;
        let status = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            return Some((status, dechunk(body)));
        }
        Some((status, body.to_string()))
    }

    fn graphql(&self, query: &str) -> Value {
        let body = json!({ "query": query }).to_string();
        let out = self.request("POST", "/graphql", &body).unwrap_or_default();
        serde_json::from_str(&out).unwrap_or(Value::Null)
    }

    /// The workspace's components as the UI lists them: `scope/name` → the preview server's URL (None: none)
    fn components(&self) -> Vec<(String, Option<String>)> {
        let v = self.graphql("{ workspace { components { id { scope name } server { url } } } }");
        v["data"]["workspace"]["components"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| (format!("{}/{}", c["id"]["scope"].as_str().unwrap_or(""), c["id"]["name"].as_str().unwrap_or("")), c["server"]["url"].as_str().map(String::from)))
            .collect()
    }

    fn server_of(&self, id: &str) -> Option<String> {
        self.components().into_iter().find(|(c, _)| c == id).and_then(|(_, url)| url)
    }

    fn console(&self) -> String {
        strip_ansi(&std::fs::read_to_string(&self.log).unwrap_or_default())
    }

    /// Wait (up to `secs`) until `cond` holds.
    fn wait_for(&self, secs: u64, what: &str, mut cond: impl FnMut(&Start) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if cond(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        panic!("timed out waiting for {what}\ncomponents: {:?}\nconsole:\n{}", self.components(), self.console());
    }
}

/// A chunked HTTP body's content.
fn dechunk(mut body: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = body.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        body = rest[n..].trim_start_matches("\r\n");
    }
    out
}

/// `bitx start` on a free port; returns once its GraphQL API answers. The port is free when picked, but another
/// process (a parallel test, a dev server binding port 0) may take it before bitx binds it: bitx then exits saying
/// it's in use, and another port is tried.
fn start(h: &Helper) -> Start {
    start_with(h, &[], |s| s.graphql("{ workspace { name } }")["data"]["workspace"]["name"].is_string())
}

/// `bitx start` with extra flags, returning once `ready` holds.
fn start_with(h: &Helper, extra: &[&str], ready: impl Fn(&Start) -> bool) -> Start {
    start_with_env(h, extra, &[], ready)
}

/// `bitx start` with extra flags and environment variables, returning once `ready` holds.
fn start_with_env(h: &Helper, extra: &[&str], envs: &[(&str, &str)], ready: impl Fn(&Start) -> bool) -> Start {
    for attempt in 1..=5 {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let log = h.root.join(format!("start-{port}.log"));
        let child = Command::new(bin())
            .current_dir(&h.ws)
            .args(["start", "--port", &port.to_string(), "--no-browser", "--skip-compilation"])
            .args(extra)
            .env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local"))
            .env("CI", "1")
            .env("BITX_BIT_CLOUD", "off")
            .env_remove("BITX_DEBUG")
            .env_remove("BITX_START_HOST")
            .env_remove("BITX_START_TRUST_REMOTE_WRITES")
            .envs(envs.iter().copied())
            .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
            .stderr(Stdio::from(std::fs::File::options().append(true).open(&log).unwrap()))
            .spawn()
            .unwrap();
        let mut s = Start { child, port, log };
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if ready(&s) {
                return s;
            }
            if s.child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let taken = s.child.try_wait().ok().flatten().is_some() && s.console().contains(&format!("port {port} is in use"));
        if !taken || attempt == 5 {
            panic!("the UI didn't answer (bitx start exited, or 60s passed)\nconsole:\n{}", s.console());
        }
    }
    unreachable!()
}

/// Stand-ins for the prebuilt UI (@teambit/ui) and preview runtime (@teambit/preview) at bitx's pinned versions.
fn ui_packages(h: &Helper) {
    h.write("node_modules/@teambit/ui/package.json", &json!({ "name": "@teambit/ui", "version": UI_VERSION }).to_string());
    h.write("node_modules/@teambit/ui/artifacts/ui-bundle/public/bit/workspace.html", "<!doctype html><title>workspace</title>");
    h.write("node_modules/@teambit/preview/package.json", &json!({ "name": "@teambit/preview", "version": PREVIEW_VERSION }).to_string());
    h.write("node_modules/@teambit/preview/artifacts/ui-bundle/static/js/main.stand-in.cjs", "exports.run = function () {};\n");
}

/// A stand-in env package `@acme/envs.<name>` (env id `acme.envs/<name>`): its preview's dev server answers every
/// request with the env's name; `dev_env` is its dev env id (envs that share one share a server).
fn stand_in_env(h: &Helper, name: &str, dev_env: &str) {
    let dir = format!("node_modules/@acme/envs.{name}");
    h.write(&format!("{dir}/package.json"), &json!({ "name": format!("@acme/envs.{name}"), "version": "1.0.0", "main": "dist/index.js" }).to_string());
    h.write(&format!("{dir}/dist/index.js"), "module.exports = require('./env.bit-env.js');\n");
    h.write(&format!("{dir}/dist/mounter.js"), "module.exports = {};\n");
    h.write(&format!("{dir}/dist/docs.js"), "module.exports = {};\n");
    h.write(
        &format!("{dir}/dist/env.bit-env.js"),
        &format!(
            r#"const http = require('http');
const path = require('path');
module.exports = {{
  preview: () => () => ({{
    getDevEnvId: () => {dev_env:?},
    getMounter: () => path.join(__dirname, 'mounter.js'),
    getDocsTemplate: () => path.join(__dirname, 'docs.js'),
    getHostDependencies: () => [],
    getDevServer: () => () => ({{
      listen: (port) => new Promise((resolve) => {{
        const server = http.createServer((req, res) => res.end({name:?}));
        server.listen(port, () => resolve(server));
      }}),
    }}),
  }}),
}};
"#
        ),
    );
}

/// Previews run on Node: without it on PATH there's nothing to preview.
fn node_missing() -> bool {
    Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true)
}

/// `comp` (a directory with an index.js), added on `env`
fn add_on_env(h: &Helper, comp: &str, env: &str) {
    h.write(&format!("{comp}/index.js"), "module.exports = 1;\n");
    h.bit(&format!("add {comp} --env {env}"));
}

/// `/__bitx/preview-status` for a preview URL: ready, starting or failed: …
fn preview_status(s: &Start, url: &str) -> String {
    s.request("GET", &format!("/__bitx/preview-status?path={}", url.replace('/', "%2F")), "").unwrap_or_default()
}

#[test]
fn a_component_on_a_new_env_is_previewed_without_a_restart() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    ui_packages(&h);
    stand_in_env(&h, "env-a", "acme.dev/a");
    stand_in_env(&h, "env-b", "acme.dev/b");
    add_on_env(&h, "comp-a", "acme.envs/env-a");
    let s = start(&h);
    let url_a = s.server_of("my-scope/comp-a").expect("comp-a has a preview server");
    assert!(url_a.contains("acme.envs/env-a"), "{url_a}");
    s.wait_for(60, "env-a's preview server", |s| preview_status(s, &url_a) == "ready");

    add_on_env(&h, "comp-b", "acme.envs/env-b");
    s.wait_for(60, "comp-b in the UI, previewed by env-b's server", |s| s.server_of("my-scope/comp-b").is_some_and(|u| u.contains("acme.envs/env-b")));
    let url_b = s.server_of("my-scope/comp-b").unwrap();
    s.wait_for(60, "env-b's preview server", |s| preview_status(s, &url_b) == "ready");
    assert_eq!(s.request("GET", &url_b, "").as_deref(), Some("env-b"), "the request reaches env-b's dev server");
    // env-a's server kept running
    assert_eq!(preview_status(&s, &url_a), "ready");
    assert_eq!(s.request("GET", &url_a, "").as_deref(), Some("env-a"));
    assert!(!s.console().contains("restart bitx start"), "{}", s.console());
}

#[test]
fn a_new_env_with_a_known_dev_env_joins_its_server() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    ui_packages(&h);
    stand_in_env(&h, "env-a", "acme.dev/shared");
    stand_in_env(&h, "env-c", "acme.dev/shared");
    add_on_env(&h, "comp-a", "acme.envs/env-a");
    let s = start(&h);
    let url_a = s.server_of("my-scope/comp-a").expect("comp-a has a preview server");
    add_on_env(&h, "comp-c", "acme.envs/env-c");
    s.wait_for(60, "comp-c in the UI", |s| s.server_of("my-scope/comp-c").is_some());
    // planned at runtime, it shares env-a's server (same dev env id)
    s.wait_for(30, "env-c planned into env-a's server", |s| s.console().contains("new env"));
    assert_eq!(s.server_of("my-scope/comp-c"), Some(url_a));
}

/// `start --next` serves bitx's own workspace UI from the binary: the app's page (also for a client-side route), its
/// hashed bundle, and its API following the workspace. A shipped build (BITX_REQUIRE_UI, CI) must carry the app; a
/// local `cargo build` without it (no Node) skips.
#[test]
fn start_next_serves_the_workspace_ui_from_the_binary() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    const NO_UI: &str = "built without its workspace UI";
    let s = start_with(&h, &["--next"], |s| s.console().contains(NO_UI) || s.request("GET", "/api/next/workspace", "").is_some_and(|b| b.contains("\"name\"")));
    if s.console().contains(NO_UI) {
        assert!(std::env::var("BITX_REQUIRE_UI").map_or(true, |v| v.is_empty() || v == "0"), "BITX_REQUIRE_UI is set but this bitx has no workspace UI");
        eprintln!("skipped: this bitx was built without its workspace UI (scripts/build-ui.sh)");
        return;
    }
    let page = s.request("GET", "/", "").unwrap_or_default();
    assert!(page.contains("<div id=\"root\">"), "no app page at /:\n{page}\nconsole:\n{}", s.console());
    assert_eq!(s.request("GET", "/u/my-scope/comp1", "").unwrap_or_default(), page, "a client-side route gets the app's page");
    // (a code file's route too: its dot doesn't make it one of the app's files)
    assert_eq!(s.request("GET", "/u/my-scope/comp1/code/index.js", "").unwrap_or_default(), page, "a code file's route gets the app's page");
    let js = page.split("src=\"").nth(1).and_then(|r| r.split('"').next()).expect("the page's bundle");
    assert!(js.starts_with("/assets/main-") && js.ends_with(".js"), "bundle {js}");
    assert!(s.request("GET", js, "").unwrap_or_default().len() > 10_000, "the bundle {js} is served");
    let ids = |s: &Start| -> Vec<String> {
        let v: Value = serde_json::from_str(&s.request("GET", "/api/next/components", "").unwrap_or_default()).unwrap_or(Value::Null);
        v.as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(String::from)).collect()
    };
    s.wait_for(30, "comp1 in the app's components", |s| ids(s).iter().any(|i| i.ends_with("comp1")));
    h.write("comp2/index.js", "module.exports = 2;\n");
    h.bit("add comp2");
    s.wait_for(30, "comp2 in the app's components", |s| ids(s).iter().any(|i| i.ends_with("comp2")));
}

/// An address of this machine other machines reach it at (the interface its default route leaves from; no packet is
/// sent), None without one (an offline machine)
fn non_loopback_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    Some(s.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

/// `bitx start` listens on this machine only unless `--host` says otherwise.
#[test]
fn start_listens_on_this_machine_only_by_default() {
    let h = Helper::new();
    ui_packages(&h);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    let s = start(&h);
    assert!(!s.console().contains("--host"), "no note on the default address:\n{}", s.console());
    // asked as another name (a site its DNS rebinds to 127.0.0.1): nothing, reads included
    let lo: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    for path in ["/graphql?query=%7Bworkspace%7Bname%7D%7D", "/"] {
        let (status, body) = s.request_at(lo, "GET", path, "", &[("Host", "evil.test")]).expect("an answer");
        assert_eq!(status, 403, "{path} as evil.test: {body}");
    }
    let (status, _) = s.request_at(lo, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[("Host", "127.0.0.1")]).expect("an answer");
    assert_eq!(status, 200);
    let Some(ip) = non_loopback_ip() else {
        eprintln!("skipped: this machine has no address but loopback");
        return;
    };
    assert_eq!(s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[]), None, "the UI answered on {ip}:{}", s.port);
    drop(s);
    // `--host 0.0.0.0`: other machines reach it, and the console says so
    let s = start_with(&h, &["--host", "0.0.0.0"], |s| s.graphql("{ workspace { name } }")["data"]["workspace"]["name"].is_string());
    let (status, body) = s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[]).unwrap_or_else(|| panic!("no answer on {ip}:{}\n{}", s.port, s.console()));
    assert!(status == 200 && body.contains("\"name\""), "{status} {body}");
    // asked by its address, as a browser on another machine does; not by another name
    let by_ip = format!("{ip}:{}", s.port);
    assert_eq!(s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[("Host", by_ip.as_str())]).map(|(s, _)| s), Some(200));
    assert_eq!(s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[("Host", "evil.test")]).map(|(s, _)| s), Some(403));
    assert!(s.console().contains(&format!("listening on 0.0.0.0:{} (--host", s.port)), "{}", s.console());
    drop(s);
    // BITX_START_HOST (a container image's setting): the same, without the flag
    let ready = |s: &Start| s.graphql("{ workspace { name } }")["data"]["workspace"]["name"].is_string();
    let s = start_with_env(&h, &[], &[("BITX_START_HOST", "0.0.0.0")], ready);
    let (status, body) = s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[]).unwrap_or_else(|| panic!("no answer on {ip}:{} with BITX_START_HOST\n{}", s.port, s.console()));
    assert!(status == 200 && body.contains("\"name\""), "{status} {body}");
    assert!(s.console().contains(&format!("listening on 0.0.0.0:{}", s.port)), "{}", s.console());
    drop(s);
    // `--host` wins over it
    let s = start_with_env(&h, &["--host", "127.0.0.1"], &[("BITX_START_HOST", "0.0.0.0")], ready);
    assert_eq!(s.request_at(ip, "GET", "/graphql?query=%7Bworkspace%7Bname%7D%7D", "", &[]), None, "--host 127.0.0.1 answered on {ip}:{}", s.port);
}

/// `start --next --host 0.0.0.0`: other machines browse, but a change (a README, running checks) is accepted only
/// from a connection on this machine - whatever the request's headers say.
#[test]
fn start_next_accepts_changes_only_from_this_machine() {
    let Some(ip) = non_loopback_ip() else {
        eprintln!("skipped: this machine has no address but loopback");
        return;
    };
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    const NO_UI: &str = "built without its workspace UI";
    let s = start_with(&h, &["--next", "--host", "0.0.0.0"], |s| s.console().contains(NO_UI) || s.request("GET", "/api/next/workspace", "").is_some_and(|b| b.contains("\"name\"")));
    if s.console().contains(NO_UI) {
        // (CI's binary carries the app: there this case runs, never skips)
        assert!(std::env::var("BITX_REQUIRE_UI").map_or(true, |v| v.is_empty() || v == "0"), "BITX_REQUIRE_UI is set but this bitx has no workspace UI");
        eprintln!("skipped: this bitx was built without its workspace UI (scripts/build-ui.sh)");
        return;
    }
    // asked as another name: not even the reads (who's logged in, a component's files)
    let lo: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    for path in ["/api/next/me", "/api/next/workspace", "/api/next/file?id=my-scope/comp1&path=index.js"] {
        let (status, body) = s.request_at(lo, "GET", path, "", &[("Host", "evil.test")]).expect("an answer");
        assert_eq!(status, 403, "{path} as evil.test: {body}");
    }
    let (status, body) = s.request_at(lo, "GET", "/api/next/file?id=my-scope/comp1&path=index.js", "", &[]).expect("an answer");
    assert!(status == 200 && body.contains("module.exports"), "{status} {body}");
    let origin = format!("http://localhost:{}", s.port);
    let host = format!("localhost:{}", s.port);
    let page = [("Host", host.as_str()), ("Origin", origin.as_str()), ("Sec-Fetch-Site", "same-origin")];
    let readme = json!({ "id": "my-scope/no-such-comp", "content": "x" }).to_string();
    let (status, _) = s.request_at(ip, "GET", "/api/next/workspace", "", &[]).expect("an answer to a read from the network");
    assert_eq!(status, 200);
    for (path, body) in [("/api/next/readme", readme.as_str()), ("/api/next/check", r#"{"task":"test","ids":[]}"#)] {
        let (status, body) = s.request_at(ip, "POST", path, body, &page).expect("an answer");
        assert_eq!(status, 403, "{path} from {ip}: {body}");
    }
    // the app's page on this machine: past the check (no such component)
    let (status, body) = s.request_at("127.0.0.1".parse().unwrap(), "POST", "/api/next/readme", &readme, &page).expect("an answer");
    assert_eq!(status, 404, "{body}");
    drop(s);
    // BITX_START_TRUST_REMOTE_WRITES=1 (a proxy the only way in): the page's own writes from another machine pass,
    // under the name it was reached by - a request without the page's headers still doesn't
    let s = start_with_env(&h, &["--next"], &[("BITX_START_HOST", "0.0.0.0"), ("BITX_START_TRUST_REMOTE_WRITES", "1")], |s| s.request("GET", "/api/next/workspace", "").is_some_and(|b| b.contains("\"name\"")));
    // the proxy's name: a read, and the page's writes - from another machine, or from a proxy beside it (loopback)
    let host = "ws-1.example.test";
    let origin = format!("https://{host}");
    let page = [("Host", host), ("Origin", origin.as_str()), ("Sec-Fetch-Site", "same-origin")];
    assert_eq!(s.request_at(ip, "GET", "/api/next/workspace", "", &[("Host", host)]).map(|(s, _)| s), Some(200));
    for from in [ip, lo] {
        let (status, body) = s.request_at(from, "POST", "/api/next/readme", &readme, &page).expect("an answer");
        assert_eq!(status, 404, "a trusted write from {from}: {body}");
        let (status, body) = s.request_at(from, "POST", "/api/next/readme", &readme, &[("Host", host)]).expect("an answer");
        assert_eq!(status, 403, "a write from {from} without the page's headers: {body}");
    }
    assert!(s.console().contains("BITX_START_TRUST_REMOTE_WRITES=1"), "{}", s.console());
}

#[test]
fn bitx_add_and_remove_show_in_the_ui() {
    let h = Helper::new();
    ui_packages(&h);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    let s = start(&h);
    assert!(s.components().iter().any(|(c, _)| c == "my-scope/comp1"));
    h.write("comp2/index.js", "module.exports = 2;\n");
    h.bit("add comp2");
    s.wait_for(30, "comp2 in the UI", |s| s.components().iter().any(|(c, _)| c == "my-scope/comp2"));
    h.bit("remove comp1 --silent");
    s.wait_for(30, "comp1 gone from the UI", |s| !s.components().iter().any(|(c, _)| c == "my-scope/comp1"));
}

#[test]
fn a_new_manifest_package_shows_in_the_ui() {
    let h = Helper::new();
    ui_packages(&h);
    // manifest mode: no .bitmap, components are the root package.json's workspaces
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write("packages/one/package.json", &json!({ "name": "one", "version": "1.0.0" }).to_string());
    h.write("packages/one/index.js", "module.exports = 1;\n");
    let s = start(&h);
    let names = |s: &Start| s.components().into_iter().map(|(c, _)| c.rsplit('/').next().unwrap_or("").to_string()).collect::<Vec<_>>();
    assert!(names(&s).contains(&"one".to_string()), "{:?}", s.components());
    h.write("packages/two/package.json", &json!({ "name": "two", "version": "1.0.0" }).to_string());
    h.write("packages/two/index.js", "module.exports = 2;\n");
    s.wait_for(30, "packages/two in the UI", |s| names(s).contains(&"two".to_string()));
    h.remove("packages/two");
    s.wait_for(30, "packages/two gone from the UI", |s| !names(s).contains(&"two".to_string()));
}

/// A stand-in env `@acme/envs.refresh` whose dev server builds with webpack (a stand-in that returns the config it
/// is given, after bitx's dev adjustments) and a React Refresh plugin whose overlay module (CommonJS, like
/// @bitdev/react.webpack.refresh-overlay 0.0.6) predates `clearRuntimeErrors`; the server answers with the overlay
/// module the bundler would get.
fn refresh_env(h: &Helper) {
    h.write("node_modules/webpack/package.json", &json!({ "name": "webpack", "version": "5.0.0", "main": "lib/index.js" }).to_string());
    h.write("node_modules/webpack/lib/index.js", "module.exports = function webpack(config) { return config; };\n");
    let dir = "node_modules/@acme/envs.refresh";
    h.write(&format!("{dir}/package.json"), &json!({ "name": "@acme/envs.refresh", "version": "1.0.0", "main": "dist/index.js" }).to_string());
    h.write(&format!("{dir}/dist/index.js"), "module.exports = require('./env.bit-env.js');\n");
    h.write(&format!("{dir}/dist/mounter.js"), "module.exports = {};\n");
    h.write(&format!("{dir}/dist/docs.js"), "module.exports = {};\n");
    h.write(&format!("{dir}/dist/overlay.js"), "module.exports = { showCompileError: () => 'own', handleRuntimeError: () => 'own' };\n");
    h.write(
        &format!("{dir}/dist/env.bit-env.js"),
        r#"const http = require('http');
const path = require('path');
class ReactRefreshPlugin {
  constructor() { this.options = { overlay: { module: path.join(__dirname, 'overlay.js') } }; }
}
module.exports = {
  preview: () => () => ({
    getDevEnvId: () => 'acme.dev/refresh',
    getMounter: () => path.join(__dirname, 'mounter.js'),
    getDocsTemplate: () => path.join(__dirname, 'docs.js'),
    getHostDependencies: () => [],
    getDevServer: () => () => {
      const config = require('webpack')({ plugins: [new ReactRefreshPlugin()] });
      return {
        listen: (port) => new Promise((resolve) => {
          const server = http.createServer((req, res) => res.end(config.plugins[0].options.overlay.module));
          server.listen(port, () => resolve(server));
        }),
      };
    },
  }),
};
"#,
    );
}

#[test]
fn an_old_refresh_overlay_gets_an_es_module_shim_the_bundler_can_load() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    ui_packages(&h);
    refresh_env(&h);
    add_on_env(&h, "comp-r", "acme.envs/refresh");
    let s = start(&h);
    let url = s.server_of("my-scope/comp-r").expect("comp-r has a preview server");
    s.wait_for(60, "the env's preview server", |s| preview_status(s, &url) == "ready");
    let shim = s.request("GET", &url, "").expect("the dev server answers");
    // an ES module in a node_modules dir: rspack bundled the CommonJS shim as an ES module, `require` left as is
    // ("require is not defined" in the browser: no preview rendered), and outside node_modules the refresh loader
    // and the env's Babel rule processed it
    assert!(shim.contains("bitx-refresh-overlay") && shim.replace('\\', "/").contains("/node_modules/") && shim.ends_with(".mjs"), "{shim}");
    // the env's own functions, and what the old overlay lacks as no-ops
    let check = format!(
        "import {{ pathToFileURL }} from 'url'; const o = await import(pathToFileURL({shim:?}).href); console.log([o.showCompileError(), o.handleRuntimeError(), typeof o.clearRuntimeErrors, typeof o.clearCompileError, typeof o.default.clearRuntimeErrors].join(' '));"
    );
    let out = Command::new("node").args(["--input-type=module", "-e", &check]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "own own function function function", "{}", String::from_utf8_lossy(&out.stderr));
}

/// The default preview (an rspack React preview, for envs that run only on Bit's runtime) is installed into ~/.bitx by
/// the first `bitx start` that previews such a component - never by install, status or build planning before it. Its
/// packages come from a local registry (small stand-ins); the case's HOME has no default preview of its own.
#[test]
fn the_default_preview_is_installed_by_start() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    let runtime = h.root.join("home/.bitx/runtime");
    for e in std::fs::read_dir(&runtime).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("default-preview-") {
            unlink(&e.path());
        }
    }
    let default_previews = || -> Vec<String> {
        std::fs::read_dir(&runtime).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("default-preview-") && !n.ends_with(".lock")).collect()
    };
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    for (name, version) in [("@teambit/rspack.dev-services.preview.react-preview", "1.0.10"), ("react", "19.2.7"), ("react-dom", "19.2.7"), ("@mdx-js/react", "3.0.0"), ("@teambit/mdx.ui.mdx-scope-context", "1.0.0")] {
        reg.publish(&h, &Package::new(name, version));
    }
    ui_packages(&h);
    add_on_env(&h, "comp1", "teambit.react/react");
    h.bit("status");
    h.bit("install");
    assert!(default_previews().is_empty(), "{:?}", default_previews());
    let s = start(&h);
    s.wait_for(120, "the default preview's install into ~/.bitx", |_| {
        default_previews().iter().any(|d| runtime.join(d).join("node_modules/@teambit/rspack.dev-services.preview.react-preview/package.json").exists())
    });
}

/// A stand-in rspack (`@rspack/core` at `version`: returns the config it is given, after bitx's dev adjustments) and an
/// env `@acme/envs.rs` whose dev server builds with it, a loader option `flag` in its config. The server answers with
/// the cache options the bundler got and the pid of the process that loaded the env; every load of the env's code
/// appends its pid and the process's first argument (a preview host's mode: probe, serve) to `loads.txt` in the
/// workspace.
fn rspack_env(h: &Helper, version: &str, flag: &str) {
    h.write("node_modules/@rspack/core/package.json", &json!({ "name": "@rspack/core", "version": version, "main": "index.js" }).to_string());
    h.write(
        "node_modules/@rspack/core/index.js",
        &format!("function rspack(options) {{ return {{ options, hooks: {{ done: {{ tap() {{}} }} }} }}; }}\nrspack.rspackVersion = {version:?};\nmodule.exports = rspack;\n"),
    );
    let dir = "node_modules/@acme/envs.rs";
    h.write(&format!("{dir}/package.json"), &json!({ "name": "@acme/envs.rs", "version": "1.0.0", "main": "dist/index.js" }).to_string());
    h.write(&format!("{dir}/dist/index.js"), "module.exports = require('./env.bit-env.js');\n");
    h.write(&format!("{dir}/dist/mounter.js"), "module.exports = {};\n");
    h.write(&format!("{dir}/dist/docs.js"), "module.exports = {};\n");
    h.write(
        &format!("{dir}/dist/env.bit-env.js"),
        &format!(
            r#"const http = require('http');
const fs = require('fs');
const path = require('path');
fs.appendFileSync(path.join(process.cwd(), 'loads.txt'), process.pid + ' ' + process.argv[2] + '\n');
const show = (k, v) => (v instanceof RegExp ? String(v) : v);
module.exports = {{
  preview: () => () => ({{
    getDevEnvId: () => 'acme.dev/rs',
    getMounter: () => path.join(__dirname, 'mounter.js'),
    getDocsTemplate: () => path.join(__dirname, 'docs.js'),
    getHostDependencies: () => [],
    getDevServer: () => () => {{
      const compiler = require('@rspack/core')({{ module: {{ rules: [{{ test: /\.x$/, loader: 'x-loader', options: {{ flag: {flag:?} }} }}] }} }});
      const body = JSON.stringify({{ pid: process.pid, cache: compiler.options.cache, experiments: compiler.options.experiments || null }}, show);
      return {{
        listen: (port) => new Promise((resolve) => {{
          const server = http.createServer((req, res) => res.end(body));
          server.listen(port, () => resolve(server));
        }}),
      }};
    }},
  }}),
}};
"#
        ),
    );
}

/// What the stand-in rspack env's dev server answers (`rspack_env`), from a start that's running
fn rspack_answer(h: &Helper) -> (Start, Value) {
    let s = start(h);
    let url = s.server_of("my-scope/comp-rs").expect("comp-rs has a preview server");
    s.wait_for(60, "the env's preview server", |s| preview_status(s, &url) == "ready");
    let body = s.request("GET", &url, "").expect("the dev server answers");
    let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    (s, v)
}

/// The processes that loaded the stand-in env as a dev server (`rspack_env`), in the order they loaded it
fn server_loads(h: &Helper) -> Vec<u64> {
    std::fs::read_to_string(h.ws.join("loads.txt")).unwrap_or_default().lines().filter_map(|l| l.strip_suffix(" serve")).filter_map(|p| p.parse().ok()).collect()
}

/// rspack 1.x keeps its persistent cache under `experiments.cache` (its top-level `cache` is a boolean: an object there
/// was a memory cache, and every start built everything again). A warm start reuses the cache only while the config
/// builds the same way: its version follows the config, so a changed loader option starts a fresh one.
#[test]
fn a_dev_servers_rspack_gets_a_persistent_cache_keyed_on_its_config() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    ui_packages(&h);
    rspack_env(&h, "1.7.0", "one");
    add_on_env(&h, "comp-rs", "acme.envs/rs");
    let (s, first) = rspack_answer(&h);
    drop(s);
    assert_eq!(first["cache"], true, "{first}");
    let cache = &first["experiments"]["cache"];
    assert_eq!(cache["type"], "persistent", "{first}");
    let dir = cache["storage"]["directory"].as_str().unwrap_or_default().replace('\\', "/");
    assert!(dir.contains("node_modules/.cache/bitx/rspack/acme.envs_rs") && dir.ends_with("-0"), "{dir}");
    // the workspace's component packages aren't managed (their dist changes without a version change): pnpm's store is
    let managed = cache["snapshot"]["managedPaths"][0].as_str().unwrap_or_default();
    assert!(managed.contains(".pnpm"), "{managed}");
    let version = cache["version"].as_str().unwrap_or_default().to_string();
    assert!(version.starts_with("acme.envs/rs"), "{version}");

    // the same config: the same cache
    let (s, again) = rspack_answer(&h);
    drop(s);
    assert_eq!(again["experiments"]["cache"]["version"], version.as_str(), "{again}");

    // a loader option changed: another version - nothing built the old way is reused
    rspack_env(&h, "1.7.0", "two");
    let (s, changed) = rspack_answer(&h);
    drop(s);
    let other = changed["experiments"]["cache"]["version"].as_str().unwrap_or_default();
    assert!(other.starts_with("acme.envs/rs") && other != version, "{version} → {other}");

    // rspack 2 takes it at the top level; rspack before 1.2 has none, and keeps its config
    rspack_env(&h, "2.0.0", "two");
    let (s, v2) = rspack_answer(&h);
    drop(s);
    assert_eq!(v2["cache"]["type"], "persistent", "{v2}");
    assert!(v2["experiments"].is_null() || v2["experiments"]["cache"].is_null(), "{v2}");
    rspack_env(&h, "1.1.0", "two");
    let (_s, old) = rspack_answer(&h);
    assert!(old["cache"].is_null() && old["experiments"].is_null(), "{old}");
}

/// The servers a start warmed are started by the next one as soon as it begins - loading their env while it compiles
/// and loads the workspace - and the server takes that process: the env's code loads once.
#[test]
fn a_warm_server_starts_with_the_next_start_and_its_env_loads_once() {
    if node_missing() {
        return;
    }
    let h = Helper::new();
    ui_packages(&h);
    rspack_env(&h, "1.7.0", "one");
    add_on_env(&h, "comp-rs", "acme.envs/rs");
    let (s, _) = rspack_answer(&h);
    drop(s);
    let warm = h.ws.join("node_modules/.cache/bitx/preview/warm.json");
    let listed: Value = serde_json::from_slice(&std::fs::read(&warm).expect("the warm servers are kept")).unwrap();
    assert_eq!(listed[0]["id"].as_str().map(|i| i.starts_with("acme.envs/rs")), Some(true), "{listed}");
    let before = server_loads(&h).len();
    let (s, v) = rspack_answer(&h);
    let after = server_loads(&h);
    // one dev server process: the one started with bitx start, which serves - not a second one after the workspace loaded
    assert_eq!(after.len(), before + 1, "{after:?}");
    assert_eq!(v["pid"].as_u64(), after.last().copied(), "{v}");
    drop(s);
}
