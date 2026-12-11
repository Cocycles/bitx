//! Tarballs come from where the packument's `dist.tarball` says, as pnpm (and so legacy) downloads them: a
//! registry that lays tarballs out its own way (an Artifactory's `-/@scope/name-1.0.0.tgz`, another path prefix,
//! another host) installs with one tarball request per package, no guess at the standard path first. A version only
//! an integrity is recorded for (bit.lock without a `tarball`) tries the standard path first, then the packument's
//! dist.tarball. The registry's token goes only where it's configured for: never to another host.
//!
//! Offline: the registries are small servers on 127.0.0.1 written here, each recording the requests it gets.

use crate::common;

use common::*;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

const TOKEN: &str = "dist-tarball-e2e-token";

/// What a server answers for a path
#[derive(Clone)]
enum Answer {
    Body(&'static str, Vec<u8>),
    NotFound,
    /// takes the connection, never answers
    Hang,
}

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    routes: Arc<Mutex<HashMap<String, Answer>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let routes: Arc<Mutex<HashMap<String, Answer>>> = Arc::default();
        let (s, r) = (seen.clone(), routes.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (s, r) = (s.clone(), r.clone());
                std::thread::spawn(move || serve(client, &s, &r));
            }
        });
        Server { url, seen, routes }
    }

    fn route(&self, path: &str, answer: Answer) {
        self.routes.lock().unwrap().insert(path.to_lowercase(), answer);
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// The requests for exactly `path` (lowercase, `%2f` as `/`)
    fn asked(&self, path: &str) -> Vec<String> {
        let path = path.to_lowercase();
        self.heads().into_iter().filter(|h| h.lines().next().and_then(|l| l.split(' ').nth(1)).is_some_and(|p| p == path)).collect()
    }

    fn tarball_gets(&self) -> usize {
        self.heads().iter().filter(|h| h.lines().next().is_some_and(|l| l.contains(".tgz"))).count()
    }
}

fn serve(mut client: TcpStream, seen: &Mutex<Vec<String>>, routes: &Mutex<HashMap<String, Answer>>) {
    loop {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            match client.read(&mut byte) {
                Ok(1) => buf.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&buf).to_lowercase().replace("%2f", "/");
        seen.lock().unwrap().push(head.clone());
        let path = head.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("").to_string();
        let answer = routes.lock().unwrap().get(&path).cloned().unwrap_or(Answer::NotFound);
        let written = match answer {
            Answer::Body(ty, body) => client
                .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: {ty}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes())
                .and_then(|_| client.write_all(&body)),
            Answer::NotFound => client.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}"),
            Answer::Hang => {
                std::thread::sleep(std::time::Duration::from_secs(600));
                return;
            }
        };
        if written.is_err() {
            return;
        }
    }
}

/// A package's tarball (`package/` with its package.json, unique content) and its sha512 integrity
fn pack(dir: &Path, name: &str, version: &str, deps: serde_json::Value) -> (Vec<u8>, String) {
    let flat = format!("{}-{version}", name.replace(['/', '@'], "_"));
    let d = dir.join(&flat);
    std::fs::create_dir_all(d.join("package")).unwrap();
    let pj = json!({ "name": name, "version": version, "main": "index.js", "dependencies": deps });
    std::fs::write(d.join("package/package.json"), pj.to_string()).unwrap();
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    std::fs::write(d.join("package/index.js"), format!("module.exports = {nonce};\n")).unwrap();
    let tgz = d.join("p.tgz");
    assert!(Command::new("tar").arg("-czf").arg(&tgz).arg("-C").arg(&d).arg("package").env("COPYFILE_DISABLE", "1").status().unwrap().success());
    let out = Command::new("sh").arg("-c").arg(format!("openssl dgst -sha512 -binary '{}' | openssl base64 -A", tgz.display())).output().unwrap();
    assert!(out.status.success());
    (std::fs::read(&tgz).unwrap(), format!("sha512-{}", String::from_utf8_lossy(&out.stdout).trim()))
}

/// A registry at `reg` (`{server}/npm`) serving `dt-a@1.0.0` (depending on `@acme/dt-b`) and `@acme/dt-b@1.0.0`,
/// their packuments' dist.tarball at `tarballs` (`[dt-a's, dt-b's]`: full URLs on `holder` or elsewhere), the
/// standard paths answering `standard`. Returns the tarball paths on their servers.
struct Setup {
    a_path: String,
    b_path: String,
}

fn publish(h: &Helper, reg: &Server, holder: &Server, a_path: &str, b_path: &str, standard: Answer) -> Setup {
    let (a_tgz, a_int) = pack(&h.root.join("pkgs"), "dt-a", "1.0.0", json!({ "@acme/dt-b": "^1.0.0" }));
    let (b_tgz, b_int) = pack(&h.root.join("pkgs"), "@acme/dt-b", "1.0.0", json!({}));
    let packument = |name: &str, tarball: String, integrity: &str, deps: serde_json::Value| {
        json!({
            "name": name,
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": { "name": name, "version": "1.0.0", "dependencies": deps, "dist": { "tarball": tarball, "integrity": integrity } } },
        })
        .to_string()
        .into_bytes()
    };
    reg.route("/npm/dt-a", Answer::Body("application/json", packument("dt-a", format!("{}{a_path}", holder.url), &a_int, json!({ "@acme/dt-b": "^1.0.0" }))));
    reg.route("/npm/@acme/dt-b", Answer::Body("application/json", packument("@acme/dt-b", format!("{}{b_path}", holder.url), &b_int, json!({}))));
    holder.route(a_path, Answer::Body("application/octet-stream", a_tgz));
    holder.route(b_path, Answer::Body("application/octet-stream", b_tgz));
    reg.route("/npm/dt-a/-/dt-a-1.0.0.tgz", standard.clone());
    reg.route("/npm/@acme/dt-b/-/dt-b-1.0.0.tgz", standard);
    // the registry and its token (npm's nerf-dart key: this host and path only)
    let host = reg.url.trim_start_matches("http:");
    h.write(".npmrc", &format!("registry={}/npm/\n{host}/npm/:_authToken={TOKEN}\n", reg.url));
    Setup { a_path: a_path.into(), b_path: b_path.into() }
}

/// `bitx <line>` against the stand-ins, with a store of the case's own
fn install(h: &Helper, line: &str) -> Run {
    let store = h.root.join("store");
    h.run_with(line, &[("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_STORE", store.to_str().unwrap())])
}

fn installed(h: &Helper, name: &str) -> bool {
    h.path(&format!("node_modules/{name}/package.json")).is_file()
}

/// The packuments point dist.tarball at a non-standard path on the same host (dt-a under a prefix of its own,
/// @acme/dt-b at Artifactory's scoped `-/@acme/dt-b-1.0.0.tgz`); the standard path never answers. One tarball GET
/// per package, from dist.tarball, with the registry's token (same host); the standard path never asked.
#[test]
fn dist_tarball_on_the_same_host_is_downloaded_directly() {
    let h = Helper::new();
    let reg = Server::start();
    let s = publish(&h, &reg, &reg, "/npm/files/dt-a/1.0.0/dt-a.tgz", "/npm/-/@acme/dt-b-1.0.0.tgz", Answer::Hang);
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "dt-a") && installed(&h, "@acme/dt-b"), "{}", r.out);
    for p in [&s.a_path, &s.b_path] {
        let got = reg.asked(p);
        assert_eq!(got.len(), 1, "{p}: {:?}", reg.heads());
        assert!(got[0].contains(&format!("authorization: bearer {TOKEN}")), "{got:?}");
    }
    assert_eq!(reg.tarball_gets(), 2, "{:?}", reg.heads());
    // bit.lock records where (pnpm records non-standard tarball URLs)
    let lock = h.read("bit.lock");
    for p in [&s.a_path, &s.b_path] {
        assert!(lock.contains(&format!("\"tarball\":\"{}{p}\"", reg.url)), "{lock}");
    }

    // a fresh machine from bit.lock alone: the recorded tarball, no guess at the standard path
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let before = reg.heads().len();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "dt-a") && installed(&h, "@acme/dt-b"), "{}", r.out);
    let after: Vec<String> = reg.heads()[before..].to_vec();
    let tgz: Vec<&String> = after.iter().filter(|h| h.contains(".tgz")).collect();
    assert_eq!(tgz.len(), 2, "{after:?}");
    assert!(tgz.iter().all(|h| !h.contains("/-/dt-a-") && !h.contains("/dt-b/-/")), "{after:?}");
}

/// dist.tarball on another host (a CDN): downloaded from there, without the registry's token.
#[test]
fn dist_tarball_on_another_host_gets_no_token() {
    let h = Helper::new();
    let reg = Server::start();
    let cdn = Server::start();
    let s = publish(&h, &reg, &cdn, "/cdn/dt-a-1.0.0.tgz", "/cdn/-/@acme/dt-b-1.0.0.tgz", Answer::Hang);
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "dt-a") && installed(&h, "@acme/dt-b"), "{}", r.out);
    assert_eq!(cdn.asked(&s.a_path).len(), 1, "{:?}", cdn.heads());
    assert_eq!(cdn.asked(&s.b_path).len(), 1, "{:?}", cdn.heads());
    assert!(cdn.heads().iter().all(|h| !h.contains("authorization:")), "the registry's token went to another host: {:?}", cdn.heads());
    assert_eq!(reg.tarball_gets(), 0, "{:?}", reg.heads());
    // (the packuments did get it: the registry's own host)
    assert!(reg.asked("/npm/dt-a").iter().all(|h| h.contains(&format!("authorization: bearer {TOKEN}"))), "{:?}", reg.heads());
}

/// bit.lock recording only the integrity (an older bitx's, or one written against the standard layout): the standard
/// path first, as pnpm does, then - it 404s - the packument's dist.tarball, on whatever host.
#[test]
fn an_integrity_only_lock_tries_the_standard_path_then_dist_tarball() {
    let h = Helper::new();
    let reg = Server::start();
    let cdn = Server::start();
    let s = publish(&h, &reg, &cdn, "/cdn/dt-a-1.0.0.tgz", "/cdn/-/@acme/dt-b-1.0.0.tgz", Answer::NotFound);
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    // the lock as one recorded without tarballs
    let mut lock = h.read("bit.lock");
    for p in [&s.a_path, &s.b_path] {
        let recorded = format!(",\"tarball\":\"{}{p}\"", cdn.url);
        assert!(lock.contains(&recorded), "{lock}");
        lock = lock.replace(&recorded, "");
    }
    assert!(!lock.contains("tarball"), "{lock}");
    h.write("bit.lock", &lock);
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let (reg_before, cdn_before) = (reg.heads().len(), cdn.heads().len());
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "dt-a") && installed(&h, "@acme/dt-b"), "{}", r.out);
    let reg_after: Vec<String> = reg.heads()[reg_before..].to_vec();
    let cdn_after: Vec<String> = cdn.heads()[cdn_before..].to_vec();
    for standard in ["/npm/dt-a/-/dt-a-1.0.0.tgz", "/npm/@acme/dt-b/-/dt-b-1.0.0.tgz"] {
        assert_eq!(reg_after.iter().filter(|h| h.starts_with(&format!("get {standard} "))).count(), 1, "{reg_after:?}");
    }
    for p in [&s.a_path, &s.b_path] {
        assert_eq!(cdn_after.iter().filter(|h| h.starts_with(&format!("get {p} "))).count(), 1, "{cdn_after:?}");
    }
    assert!(cdn_after.iter().all(|h| !h.contains("authorization:")), "{cdn_after:?}");
}
