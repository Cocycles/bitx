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
    Unauthorized,
    /// 302 to the URL
    Redirect(String),
    /// takes the connection, never answers
    Hang,
    /// reads the request, then closes the connection without an answer (a host this machine can't reach, observed)
    Drop,
    /// an empty answer with this status (a 503 from an overloaded registry)
    Status(u16),
}

struct Server {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    routes: Arc<Mutex<HashMap<String, Answer>>>,
    /// a header line (lowercase) every request must carry, else HTTP 401
    require: Arc<Mutex<Option<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let routes: Arc<Mutex<HashMap<String, Answer>>> = Arc::default();
        let require: Arc<Mutex<Option<String>>> = Arc::default();
        let (s, r, q) = (seen.clone(), routes.clone(), require.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (s, r, q) = (s.clone(), r.clone(), q.clone());
                std::thread::spawn(move || serve(client, &s, &r, &q));
            }
        });
        Server {
            url,
            seen,
            routes,
            require,
        }
    }

    fn route(&self, path: &str, answer: Answer) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_lowercase(), answer);
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// The requests for exactly `path` (lowercase, `%2f` as `/`)
    fn asked(&self, path: &str) -> Vec<String> {
        let path = path.to_lowercase();
        self.heads()
            .into_iter()
            .filter(|h| {
                h.lines()
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .is_some_and(|p| p == path)
            })
            .collect()
    }

    fn tarball_gets(&self) -> usize {
        self.heads()
            .iter()
            .filter(|h| h.lines().next().is_some_and(|l| l.contains(".tgz")))
            .count()
    }
}

fn serve(
    mut client: TcpStream,
    seen: &Mutex<Vec<String>>,
    routes: &Mutex<HashMap<String, Answer>>,
    require: &Mutex<Option<String>>,
) {
    loop {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            match client.read(&mut byte) {
                Ok(1) => buf.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&buf)
            .to_lowercase()
            .replace("%2f", "/");
        seen.lock().unwrap().push(head.clone());
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .unwrap_or("")
            .to_string();
        let allowed = require
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|h| head.contains(h.as_str()));
        let answer = if allowed {
            routes
                .lock()
                .unwrap()
                .get(&path)
                .cloned()
                .unwrap_or(Answer::NotFound)
        } else {
            Answer::Unauthorized
        };
        let written = match answer {
            Answer::Body(ty, body) => client
                .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: {ty}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes())
                .and_then(|_| client.write_all(&body)),
            Answer::Redirect(to) => client.write_all(format!("HTTP/1.1 302 Found\r\nlocation: {to}\r\ncontent-length: 0\r\n\r\n").as_bytes()),
            Answer::Unauthorized => client.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}"),
            Answer::NotFound => client.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: 2\r\n\r\n{}"),
            Answer::Hang => {
                std::thread::sleep(std::time::Duration::from_secs(600));
                return;
            }
            Answer::Drop => return,
            Answer::Status(code) => client.write_all(format!("HTTP/1.1 {code} Status\r\ncontent-length: 0\r\n\r\n").as_bytes()),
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
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::fs::write(
        d.join("package/index.js"),
        format!("module.exports = {nonce};\n"),
    )
    .unwrap();
    let tgz = d.join("p.tgz");
    assert!(Command::new("tar")
        .arg("-czf")
        .arg(&tgz)
        .arg("-C")
        .arg(&d)
        .arg("package")
        .env("COPYFILE_DISABLE", "1")
        .status()
        .unwrap()
        .success());
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "openssl dgst -sha512 -binary '{}' | openssl base64 -A",
            tgz.display()
        ))
        .output()
        .unwrap();
    assert!(out.status.success());
    (
        std::fs::read(&tgz).unwrap(),
        format!("sha512-{}", String::from_utf8_lossy(&out.stdout).trim()),
    )
}

/// A registry at `reg` (`{server}/npm`) serving `dt-a@1.0.0` (depending on `@acme/dt-b`) and `@acme/dt-b@1.0.0`,
/// their packuments' dist.tarball at `tarballs` (`[dt-a's, dt-b's]`: full URLs on `holder` or elsewhere), the
/// standard paths answering `standard`. Returns the tarball paths on their servers.
struct Setup {
    a_path: String,
    b_path: String,
    a_tgz: Answer,
    b_tgz: Answer,
}

fn publish(
    h: &Helper,
    reg: &Server,
    holder: &Server,
    a_path: &str,
    b_path: &str,
    standard: Answer,
) -> Setup {
    let s = publish_at(
        h,
        reg,
        "/npm",
        |p| format!("{}{p}", holder.url),
        a_path,
        b_path,
        standard,
    );
    holder.route(a_path, s.a_tgz.clone());
    holder.route(b_path, s.b_tgz.clone());
    // the registry and its token (npm's nerf-dart key: this host and path only)
    let host = reg.url.trim_start_matches("http:");
    h.write(
        ".npmrc",
        &format!(
            "registry={}/npm/\n{host}/npm/:_authToken={TOKEN}\n",
            reg.url
        ),
    );
    s
}

/// The two packages on `reg` under `prefix`, their dist.tarball `url_of(path)`; the tarballs to serve where those are.
fn publish_at(
    h: &Helper,
    reg: &Server,
    prefix: &str,
    url_of: impl Fn(&str) -> String,
    a_path: &str,
    b_path: &str,
    standard: Answer,
) -> Setup {
    let (a_tgz, a_int) = pack(
        &h.root.join("pkgs"),
        "dt-a",
        "1.0.0",
        json!({ "@acme/dt-b": "^1.0.0" }),
    );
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
    reg.route(
        &format!("{prefix}/dt-a"),
        Answer::Body(
            "application/json",
            packument(
                "dt-a",
                url_of(a_path),
                &a_int,
                json!({ "@acme/dt-b": "^1.0.0" }),
            ),
        ),
    );
    reg.route(
        &format!("{prefix}/@acme/dt-b"),
        Answer::Body(
            "application/json",
            packument("@acme/dt-b", url_of(b_path), &b_int, json!({})),
        ),
    );
    reg.route(&format!("{prefix}/dt-a/-/dt-a-1.0.0.tgz"), standard.clone());
    reg.route(&format!("{prefix}/@acme/dt-b/-/dt-b-1.0.0.tgz"), standard);
    Setup {
        a_path: a_path.into(),
        b_path: b_path.into(),
        a_tgz: Answer::Body("application/octet-stream", a_tgz),
        b_tgz: Answer::Body("application/octet-stream", b_tgz),
    }
}

/// `bitx <line>` against the stand-ins, with a store of the case's own
fn install(h: &Helper, line: &str) -> Run {
    let store = h.root.join("store");
    h.run_with(
        line,
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
            ("BITX_STORE", store.to_str().unwrap()),
        ],
    )
}

fn installed(h: &Helper, name: &str) -> bool {
    h.path(&format!("node_modules/{name}/package.json"))
        .is_file()
}

/// The packuments point dist.tarball at a non-standard path on the same host (dt-a under a prefix of its own,
/// @acme/dt-b at Artifactory's scoped `-/@acme/dt-b-1.0.0.tgz`); the standard path never answers. One tarball GET
/// per package, from dist.tarball, with the registry's token (same host); the standard path never asked.
#[test]
fn dist_tarball_on_the_same_host_is_downloaded_directly() {
    let h = Helper::new();
    let reg = Server::start();
    let s = publish(
        &h,
        &reg,
        &reg,
        "/npm/files/dt-a/1.0.0/dt-a.tgz",
        "/npm/-/@acme/dt-b-1.0.0.tgz",
        Answer::Hang,
    );
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    for p in [&s.a_path, &s.b_path] {
        let got = reg.asked(p);
        assert_eq!(got.len(), 1, "{p}: {:?}", reg.heads());
        assert!(
            got[0].contains(&format!("authorization: bearer {TOKEN}")),
            "{got:?}"
        );
    }
    assert_eq!(reg.tarball_gets(), 2, "{:?}", reg.heads());
    // bit.lock records where (pnpm records non-standard tarball URLs)
    let lock = h.read("bit.lock");
    for p in [&s.a_path, &s.b_path] {
        assert!(
            lock.contains(&format!("\"tarball\":\"{}{p}\"", reg.url)),
            "{lock}"
        );
    }

    // a fresh machine from bit.lock alone: the recorded tarball, no guess at the standard path
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let before = reg.heads().len();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    let after: Vec<String> = reg.heads()[before..].to_vec();
    let tgz: Vec<&String> = after.iter().filter(|h| h.contains(".tgz")).collect();
    assert_eq!(tgz.len(), 2, "{after:?}");
    assert!(
        tgz.iter()
            .all(|h| !h.contains("/-/dt-a-") && !h.contains("/dt-b/-/")),
        "{after:?}"
    );
}

/// dist.tarball on another host (a CDN): downloaded from there, without the registry's token.
#[test]
fn dist_tarball_on_another_host_gets_no_token() {
    let h = Helper::new();
    let reg = Server::start();
    let cdn = Server::start();
    let s = publish(
        &h,
        &reg,
        &cdn,
        "/cdn/dt-a-1.0.0.tgz",
        "/cdn/-/@acme/dt-b-1.0.0.tgz",
        Answer::Hang,
    );
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    assert_eq!(cdn.asked(&s.a_path).len(), 1, "{:?}", cdn.heads());
    assert_eq!(cdn.asked(&s.b_path).len(), 1, "{:?}", cdn.heads());
    assert!(
        cdn.heads().iter().all(|h| !h.contains("authorization:")),
        "the registry's token went to another host: {:?}",
        cdn.heads()
    );
    assert_eq!(reg.tarball_gets(), 0, "{:?}", reg.heads());
    // (the packuments did get it: the registry's own host)
    assert!(
        reg.asked("/npm/dt-a")
            .iter()
            .all(|h| h.contains(&format!("authorization: bearer {TOKEN}"))),
        "{:?}",
        reg.heads()
    );
}

/// bit.lock recording only the integrity (an older bitx's, or one written against the standard layout): the standard
/// path first, as pnpm does, then - it 404s - the packument's dist.tarball, on whatever host.
#[test]
fn an_integrity_only_lock_tries_the_standard_path_then_dist_tarball() {
    let h = Helper::new();
    let reg = Server::start();
    let cdn = Server::start();
    let s = publish(
        &h,
        &reg,
        &cdn,
        "/cdn/dt-a-1.0.0.tgz",
        "/cdn/-/@acme/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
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
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    let reg_after: Vec<String> = reg.heads()[reg_before..].to_vec();
    let cdn_after: Vec<String> = cdn.heads()[cdn_before..].to_vec();
    for standard in [
        "/npm/dt-a/-/dt-a-1.0.0.tgz",
        "/npm/@acme/dt-b/-/dt-b-1.0.0.tgz",
    ] {
        assert_eq!(
            reg_after
                .iter()
                .filter(|h| h.starts_with(&format!("get {standard} ")))
                .count(),
            1,
            "{reg_after:?}"
        );
    }
    for p in [&s.a_path, &s.b_path] {
        assert_eq!(
            cdn_after
                .iter()
                .filter(|h| h.starts_with(&format!("get {p} ")))
                .count(),
            1,
            "{cdn_after:?}"
        );
    }
    assert!(
        cdn_after.iter().all(|h| !h.contains("authorization:")),
        "{cdn_after:?}"
    );
}

/// Bit's registry as the default (a loopback stand-in) with the user's bit.cloud token; the cases' own store
fn install_bit_default(h: &Helper, bit_registry: &str, line: &str) -> Run {
    let globals = h.root.join("home/bit-globals");
    std::fs::create_dir_all(globals.join("config")).unwrap();
    std::fs::write(
        globals.join("config/config.json"),
        json!({ "user.token": TOKEN }).to_string(),
    )
    .unwrap();
    let store = h.root.join("store");
    h.run_with(
        line,
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
            ("BITX_STORE", store.to_str().unwrap()),
            ("BITX_BIT_REGISTRY_URL", bit_registry),
            ("BITX_NPM_REGISTRY_URL", bit_registry),
            ("BIT_GLOBALS_DIR", globals.to_str().unwrap()),
        ],
    )
}

/// A tarball URL that starts with Bit's registry but is another host's - `http://127.0.0.1:<bit>@127.0.0.1:<other>/`
/// (userinfo), in a packument's dist.tarball and in a bit.lock `tarball` (both writable by whoever publishes a package
/// or opens a pull request) - never gets the bit.cloud token.
#[test]
fn a_lookalike_tarball_url_never_gets_the_bit_token() {
    let h = Helper::new();
    let bit = Server::start();
    let evil = Server::start();
    let evil_authority = evil.url.trim_start_matches("http://").to_string();
    let lookalike = |p: &str| format!("{}@{evil_authority}{p}", bit.url);
    let s = publish_at(
        &h,
        &bit,
        "",
        lookalike,
        "/x/dt-a-1.0.0.tgz",
        "/x/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    evil.route(&s.a_path, s.a_tgz.clone());
    evil.route(&s.b_path, s.b_tgz.clone());
    let _ = install_bit_default(&h, &bit.url, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    // (the packuments got it: Bit's registry itself)
    assert!(
        bit.asked("/dt-a")
            .iter()
            .all(|h| h.contains(&format!("authorization: bearer {}", TOKEN.to_lowercase())))
            && !bit.asked("/dt-a").is_empty(),
        "{:?}",
        bit.heads()
    );
    // (the lookalike host was asked: the URL is one the HTTP client follows, so the case would catch a leak)
    assert!(
        !evil.asked(&s.a_path).is_empty(),
        "{:?} / {:?}",
        evil.heads(),
        bit.heads()
    );
    assert!(
        evil.heads()
            .iter()
            .all(|h| !h.contains(&TOKEN.to_lowercase())),
        "the bit.cloud token went to another host: {:?}",
        evil.heads()
    );

    // bit.lock recording the lookalike (a pull request's): the same
    let h = Helper::new();
    let s = publish_at(
        &h,
        &bit,
        "",
        |p| format!("{}{p}", bit.url),
        "/y/dt-a-1.0.0.tgz",
        "/y/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    bit.route(&s.a_path, s.a_tgz.clone());
    bit.route(&s.b_path, s.b_tgz.clone());
    evil.route("/z/dt-b-1.0.0.tgz", s.b_tgz.clone());
    let r = install_bit_default(&h, &bit.url, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    let lock = h.read("bit.lock");
    let recorded = format!("\"tarball\":\"{}{}\"", bit.url, s.b_path);
    assert!(lock.contains(&recorded), "{lock}");
    h.write(
        "bit.lock",
        &lock.replace(
            &recorded,
            &format!("\"tarball\":\"{}\"", lookalike("/z/dt-b-1.0.0.tgz")),
        ),
    );
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let evil_before = evil.heads().len();
    let _ = install_bit_default(&h, &bit.url, "install");
    let after = evil.heads()[evil_before..].to_vec();
    assert!(
        after
            .iter()
            .any(|x| x.starts_with("get /z/dt-b-1.0.0.tgz ")),
        "{after:?}"
    );
    assert!(
        after.iter().all(|h| !h.contains(&TOKEN.to_lowercase())),
        "the bit.cloud token went to another host: {after:?}"
    );
}

/// A tarball on the registry's host that redirects to another host: the redirect is followed without the registry's
/// token (the HTTP client drops it across hosts).
#[test]
fn a_redirect_to_another_host_carries_no_token() {
    let h = Helper::new();
    let reg = Server::start();
    let cdn = Server::start();
    // the packuments say the registry's own host (`/r/...`), which redirects to the CDN
    let s = publish_at(
        &h,
        &reg,
        "/npm",
        |p| format!("{}/r{p}", reg.url),
        "/cdn/dt-a-1.0.0.tgz",
        "/cdn/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    cdn.route(&s.a_path, s.a_tgz.clone());
    cdn.route(&s.b_path, s.b_tgz.clone());
    reg.route(
        &format!("/r{}", s.a_path),
        Answer::Redirect(format!("{}{}", cdn.url, s.a_path)),
    );
    reg.route(
        &format!("/r{}", s.b_path),
        Answer::Redirect(format!("{}{}", cdn.url, s.b_path)),
    );
    // a token for the registry's whole host (so the `/r/...` request carries it)
    let host = reg.url.trim_start_matches("http:");
    h.write(
        ".npmrc",
        &format!("registry={}/npm/\n{host}/:_authToken={TOKEN}\n", reg.url),
    );
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    let to_reg = reg.asked(&format!("/r{}", s.a_path));
    assert!(
        to_reg.len() == 1
            && to_reg[0].contains(&format!("authorization: bearer {}", TOKEN.to_lowercase())),
        "{:?}",
        reg.heads()
    );
    assert_eq!(cdn.asked(&s.a_path).len(), 1, "{:?}", cdn.heads());
    assert!(
        cdn.heads().iter().all(|h| !h.contains("authorization:")),
        "the registry's token followed the redirect: {:?}",
        cdn.heads()
    );
}

/// A tarball bit.lock records that the registry no longer serves there: the packument's dist.tarball serves it, and
/// bit.lock is rewritten to say so - the next fresh install asks no dead URL first.
#[test]
fn a_recorded_tarball_that_moved_is_rewritten_in_the_lock() {
    let h = Helper::new();
    let reg = Server::start();
    let s = publish(
        &h,
        &reg,
        &reg,
        "/npm/old/dt-a-1.0.0.tgz",
        "/npm/old/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(h.read("bit.lock").contains("/npm/old/dt-b-1.0.0.tgz"));
    // the registry moves dt-b's tarball: the old URL 404s, the packument says where it is now
    let moved = "/npm/new/dt-b-1.0.0.tgz";
    reg.route(moved, s.b_tgz.clone());
    reg.route(&s.b_path, Answer::NotFound);
    let pk = reg
        .routes
        .lock()
        .unwrap()
        .get("/npm/@acme/dt-b")
        .cloned()
        .unwrap();
    let Answer::Body(ty, body) = pk else { panic!() };
    let body = String::from_utf8(body).unwrap().replace(&s.b_path, moved);
    reg.route("/npm/@acme/dt-b", Answer::Body(ty, body.into_bytes()));
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    let lock = h.read("bit.lock");
    assert!(
        lock.contains(&format!("\"tarball\":\"{}{moved}\"", reg.url)) && !lock.contains(&s.b_path),
        "{lock}"
    );
    // next fresh install: straight to the new URL
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let before = reg.heads().len();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    let after = reg.heads()[before..].to_vec();
    assert!(after.iter().all(|x| !x.contains(&s.b_path)), "{after:?}");
    assert_eq!(
        after
            .iter()
            .filter(|x| x.starts_with(&format!("get {moved} ")))
            .count(),
        1,
        "{after:?}"
    );
}

/// A registry configured with `user:pass@` in its URL that requires them, its packuments' dist.tarball without them
/// (a registry builds them from the Host header): the tarballs get its Basic credential, nothing is recorded in
/// bit.lock (the standard path), and a fresh install from bit.lock works the same.
#[test]
fn a_registry_url_with_userinfo_authenticates_its_tarballs() {
    let h = Helper::new();
    let reg = Server::start();
    // (`b64("user:p@ss")`, the password percent-encoded in the URL)
    *reg.require.lock().unwrap() = Some("authorization: basic dxnlcjpwqhnz".into());
    let s = publish_at(
        &h,
        &reg,
        "/npm",
        |p| format!("{}{p}", reg.url),
        "/npm/dt-a/-/dt-a-1.0.0.tgz",
        "/npm/@acme/dt-b/-/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    reg.route(&s.a_path, s.a_tgz.clone());
    reg.route(&s.b_path, s.b_tgz.clone());
    let with_userinfo = reg.url.replacen("http://", "http://user:p%40ss@", 1);
    h.write(".npmrc", &format!("registry={with_userinfo}/npm/\n"));
    let r = install(&h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    assert!(
        !h.read("bit.lock").contains("tarball"),
        "{}",
        h.read("bit.lock")
    );
    // (every tarball request carried it)
    assert!(
        reg.heads()
            .iter()
            .filter(|x| x.contains(".tgz"))
            .all(|x| x.contains("authorization: basic dxnlcjpwqhnz")),
        "{:?}",
        reg.heads()
    );
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    std::fs::remove_dir_all(h.root.join("store")).unwrap();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    assert!(
        !h.read("bit.lock").contains("tarball"),
        "{}",
        h.read("bit.lock")
    );
}

/// bit.lock with every `name@version`'s entry given `tarball` (`pins`: name → URL), or its `tarball` and `integrity`
/// removed (`None`). bit.lock is `#` comment lines, then JSON.
fn pin_lock(lock: &str, pins: &[(&str, Option<&str>)], drop_integrity: bool) -> String {
    let (head, body): (Vec<&str>, Vec<&str>) = lock.lines().partition(|l| l.starts_with('#'));
    let mut v: Value = serde_json::from_str(&body.join("\n")).unwrap();
    let mut n = 0;
    for (id, p) in v["packages"]["resolved"].as_object_mut().unwrap() {
        for (name, url) in pins {
            if id.starts_with(&format!("{name}@1.0.0")) {
                match url {
                    Some(u) => p["tarball"] = (*u).into(),
                    None => {
                        p.as_object_mut().unwrap().remove("tarball");
                    }
                }
                if drop_integrity {
                    p.as_object_mut().unwrap().remove("integrity");
                }
                n += 1;
            }
        }
    }
    assert_eq!(n, pins.len(), "{lock}");
    if drop_integrity {
        for (name, _) in pins {
            v["packages"]["integrity"]
                .as_object_mut()
                .map(|o| o.remove(&format!("{name}@1.0.0")));
        }
    }
    format!(
        "{}\n{}\n",
        head.join("\n"),
        serde_json::to_string_pretty(&v).unwrap()
    )
}

/// The registry serving dt-a and @acme/dt-b at their standard paths, installed once: bit.lock records no tarball.
fn standard_install(h: &Helper, reg: &Server) -> (Setup, String) {
    let s = publish(
        h,
        reg,
        reg,
        "/npm/dt-a/-/dt-a-1.0.0.tgz",
        "/npm/@acme/dt-b/-/dt-b-1.0.0.tgz",
        Answer::NotFound,
    );
    let r = install(h, "install dt-a@1.0.0 @acme/dt-b@1.0.0");
    assert!(r.ok, "{}", r.out);
    let lock = h.read("bit.lock");
    assert!(!lock.contains("tarball"), "{lock}");
    (s, lock)
}

fn fresh(h: &Helper) {
    let _ = std::fs::remove_dir_all(h.path("node_modules"));
    let _ = std::fs::remove_dir_all(h.root.join("store"));
}

/// The case's bitx log (`~/.bitx/logs/bitx.log`): the requests that failed below HTTP are logged there
fn bitx_log(h: &Helper) -> String {
    std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default()
}

const PINNED_TOKEN: &str = "pinned-host-e2e-token";

/// The registry's token for its `/npm/` path, and `PINNED_TOKEN` for the pinned server's whole host
fn npmrc_with_pinned(h: &Helper, reg: &Server, pinned: &Server) {
    let host = reg.url.trim_start_matches("http:");
    let pinned_host = pinned.url.trim_start_matches("http:");
    h.write(".npmrc", &format!("registry={}/npm/\n{host}/npm/:_authToken={TOKEN}\n{pinned_host}/:_authToken={PINNED_TOKEN}\n", reg.url));
}

/// A tarball recorded on a host this machine can't reach - a company registry off its network: a name that doesn't
/// resolve, a host that drops every connection - with the same package and version on the configured registry:
/// installed from the registry, checked against the recorded integrity, as legacy's install does when it resolves the
/// version again (its lockfile entry then records no tarball, and bit.lock records none either). Each dropped pin is
/// reported. The pinned host gets its own token, never the registry's; the registry gets only its own. A registry
/// serving other bytes under the name and version is never installed in the pinned tarball's place, even when asked to
/// accept the registry's integrity.
#[test]
fn a_recorded_tarball_on_an_unreachable_host_installs_from_the_registry() {
    let h = Helper::new();
    let reg = Server::start();
    let pinned = Server::start();
    let (s, clean) = standard_install(&h, &reg);
    // dt-a on a name that doesn't resolve (RFC 2606's `.invalid`), dt-b on a host that drops the connection
    let pinned_a =
        "http://pinned-registry.invalid/artifactory/api/npm/group/dt-a-1.0.0.tgz".to_string();
    let pinned_b_path = "/artifactory/api/npm/group/dt-b-1.0.0.tgz";
    let pinned_b = format!("{}{pinned_b_path}", pinned.url);
    pinned.route(pinned_b_path, Answer::Drop);
    let pins = [
        ("dt-a", Some(pinned_a.as_str())),
        ("@acme/dt-b", Some(pinned_b.as_str())),
    ];
    h.write("bit.lock", &pin_lock(&clean, &pins, false));
    npmrc_with_pinned(&h, &reg, &pinned);
    fresh(&h);
    let before = reg.heads().len();
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(
        installed(&h, "dt-a") && installed(&h, "@acme/dt-b"),
        "{}",
        r.out
    );
    // the pinned hosts were tried first: the name lookup (logged), the dropping host (with its own token only)
    assert!(
        bitx_log(&h).contains("pinned-registry.invalid"),
        "{}",
        bitx_log(&h)
    );
    let to_pinned = pinned.asked(pinned_b_path);
    assert!(!to_pinned.is_empty(), "{:?}", pinned.heads());
    assert!(
        to_pinned
            .iter()
            .all(|x| x.contains(&format!("authorization: bearer {PINNED_TOKEN}"))),
        "{to_pinned:?}"
    );
    assert!(
        pinned.heads().iter().all(|x| !x.contains(TOKEN)),
        "the registry's token went to the pinned host: {:?}",
        pinned.heads()
    );
    let after: Vec<String> = reg.heads()[before..].to_vec();
    for p in [&s.a_path, &s.b_path] {
        let got: Vec<&String> = after
            .iter()
            .filter(|x| x.starts_with(&format!("get {p} ")))
            .collect();
        assert_eq!(got.len(), 1, "{p}: {after:?}");
        assert!(
            got[0].contains(&format!("authorization: bearer {TOKEN}")),
            "{got:?}"
        );
    }
    assert!(
        after.iter().all(|x| !x.contains(PINNED_TOKEN)),
        "the pinned host's token went to the registry: {after:?}"
    );
    // reported, each pin named
    assert!(
        r.out.contains("dropped 2 tarball pins")
            && r.out.contains(&pinned_a)
            && r.out.contains(&pinned_b),
        "{}",
        r.out
    );
    // bit.lock as legacy's lockfile after resolving again: the registry's standard path, so no tarball recorded
    let lock = h.read("bit.lock");
    assert!(!lock.contains("tarball"), "{lock}");

    // the registry serving another tarball under dt-b's name and version (its packument saying so too): not installed
    // in the pinned one's place - not even with --accept-registry-integrity - and nothing changes
    let (other, other_int) = pack(&h.root.join("other"), "@acme/dt-b", "1.0.0", json!({}));
    reg.route(&s.b_path, Answer::Body("application/octet-stream", other));
    let pk = reg
        .routes
        .lock()
        .unwrap()
        .get("/npm/@acme/dt-b")
        .cloned()
        .unwrap();
    let Answer::Body(ty, body) = pk else { panic!() };
    let mut pkv: Value = serde_json::from_slice(&body).unwrap();
    pkv["versions"]["1.0.0"]["dist"]["integrity"] = other_int.into();
    reg.route(
        "/npm/@acme/dt-b",
        Answer::Body(ty, pkv.to_string().into_bytes()),
    );
    h.write("bit.lock", &pin_lock(&lock, &pins, false));
    let pinned_lock = h.read("bit.lock");
    fresh(&h);
    for line in ["install", "install --accept-registry-integrity"] {
        let r = install(&h, line);
        assert!(!r.ok, "{line}: {}", r.out);
        assert!(r.out.contains("integrity"), "{line}: {}", r.out);
        assert!(!installed(&h, "@acme/dt-b"), "{line}: {}", r.out);
        assert_eq!(h.read("bit.lock"), pinned_lock, "{line}");
    }
}

/// A private package pinned to a host that can't be reached, which the registry doesn't have: the install fails on
/// the unreachable host, as it does without the registry - never "couldn't resolve" with the package left out.
#[test]
fn a_pinned_package_the_registry_lacks_fails_on_the_unreachable_host() {
    let h = Helper::new();
    let reg = Server::start();
    let pinned = Server::start();
    let (s, clean) = standard_install(&h, &reg);
    let pinned_b_path = "/artifactory/api/npm/group/dt-b-1.0.0.tgz";
    pinned.route(pinned_b_path, Answer::Drop);
    let pinned_b = format!("{}{pinned_b_path}", pinned.url);
    h.write(
        "bit.lock",
        &pin_lock(&clean, &[("@acme/dt-b", Some(pinned_b.as_str()))], false),
    );
    npmrc_with_pinned(&h, &reg, &pinned);
    // (the registry never had it: a private package of the company registry)
    reg.route("/npm/@acme/dt-b", Answer::NotFound);
    reg.route(&s.b_path, Answer::NotFound);
    let locked = h.read("bit.lock");
    fresh(&h);
    let r = install(&h, "install");
    assert!(!r.ok, "{}", r.out);
    assert!(!installed(&h, "@acme/dt-b"), "{}", r.out);
    assert!(
        r.out.contains("couldn't be fetched") && !r.out.contains("couldn't resolve"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains(&format!(
            "couldn't reach {}",
            pinned.url.trim_start_matches("http://")
        )),
        "{}",
        r.out
    );
    assert_eq!(h.read("bit.lock"), locked);
    assert!(
        !pinned.asked(pinned_b_path).is_empty(),
        "{:?}",
        pinned.heads()
    );
}

/// A pinned host that refuses the request (401): its credentials are the fix - no fallback to the registry, bit.lock
/// keeps the pin, and the failure names the host. One that says the tarball is gone (404): the registry's, checked
/// against the recorded integrity, and the pin reported as dropped.
#[test]
fn a_pinned_host_refusing_fails_and_one_without_the_tarball_falls_back() {
    let h = Helper::new();
    let reg = Server::start();
    let pinned = Server::start();
    let (s, clean) = standard_install(&h, &reg);
    let pinned_b_path = "/artifactory/api/npm/group/dt-b-1.0.0.tgz";
    let pinned_b = format!("{}{pinned_b_path}", pinned.url);
    pinned.route(pinned_b_path, Answer::Unauthorized);
    h.write(
        "bit.lock",
        &pin_lock(&clean, &[("@acme/dt-b", Some(pinned_b.as_str()))], false),
    );
    npmrc_with_pinned(&h, &reg, &pinned);
    let locked = h.read("bit.lock");
    fresh(&h);
    let before = reg.heads().len();
    let r = install(&h, "install");
    assert!(!r.ok, "{}", r.out);
    let pinned_host = pinned.url.trim_start_matches("http://");
    assert!(
        r.out
            .contains(&format!("{pinned_host} refused the request"))
            && r.out.contains(".npmrc"),
        "{}",
        r.out
    );
    assert_eq!(h.read("bit.lock"), locked);
    assert!(
        reg.heads()[before..]
            .iter()
            .all(|x| !x.starts_with(&format!("get {} ", s.b_path))),
        "{:?}",
        reg.heads()
    );
    assert!(
        pinned.heads().iter().all(|x| !x.contains(TOKEN)),
        "{:?}",
        pinned.heads()
    );

    // the same pin answering 404: the registry's tarball, the pin dropped and reported
    pinned.route(pinned_b_path, Answer::NotFound);
    fresh(&h);
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "@acme/dt-b"), "{}", r.out);
    assert!(
        r.out.contains("dropped 1 tarball pin")
            && r.out.contains(&pinned_b)
            && r.out.contains("HTTP 404"),
        "{}",
        r.out
    );
    assert!(
        !h.read("bit.lock").contains("tarball"),
        "{}",
        h.read("bit.lock")
    );
}

/// A pinned entry bit.lock records without an integrity: the registry's integrity is looked up, and the stale pin
/// beside it goes - bit.lock records the registry's tarball (none for its standard path), and the drop is reported.
#[test]
fn a_pin_without_an_integrity_is_dropped_with_the_registry_integrity() {
    let h = Helper::new();
    let reg = Server::start();
    let pinned = Server::start();
    let (s, clean) = standard_install(&h, &reg);
    let pinned_b = format!("{}/artifactory/api/npm/group/dt-b-1.0.0.tgz", pinned.url);
    h.write(
        "bit.lock",
        &pin_lock(&clean, &[("@acme/dt-b", Some(pinned_b.as_str()))], true),
    );
    npmrc_with_pinned(&h, &reg, &pinned);
    fresh(&h);
    let r = install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(installed(&h, "@acme/dt-b"), "{}", r.out);
    let lock = h.read("bit.lock");
    assert!(
        !lock.contains("tarball") && !lock.contains(&pinned_b),
        "{lock}"
    );
    assert!(
        r.out.contains("dropped 1 tarball pin") && r.out.contains(&pinned_b),
        "{}",
        r.out
    );
    assert!(reg.asked(&s.b_path).len() >= 1, "{:?}", reg.heads());
}

/// The registry standing in for a pinned tarball, failing other than "not found": the install fails with the registry's
/// failure - never a package the registries "couldn't find", left out. A pinned host answering 404 and a registry
/// answering 503 (after its retries): fails. Both answering 404: left out as not found, with a word on the credentials
/// an Artifactory-style registry answers 404 without. A pinned host that can't be reached and a registry refusing the
/// request (401): the summary's headline says the registry refused it, not that connections are being cut.
#[test]
fn the_registry_standing_in_fails_with_its_own_failure() {
    let h = Helper::new();
    let reg = Server::start();
    let pinned = Server::start();
    let (s, clean) = standard_install(&h, &reg);
    let pinned_b_path = "/artifactory/api/npm/group/dt-b-1.0.0.tgz";
    let pinned_b = format!("{}{pinned_b_path}", pinned.url);
    let pinned_host = pinned.url.trim_start_matches("http://").to_string();
    h.write(
        "bit.lock",
        &pin_lock(&clean, &[("@acme/dt-b", Some(pinned_b.as_str()))], false),
    );
    npmrc_with_pinned(&h, &reg, &pinned);
    let locked = h.read("bit.lock");

    // pinned 404, registry 503
    pinned.route(pinned_b_path, Answer::NotFound);
    reg.route(&s.b_path, Answer::Status(503));
    fresh(&h);
    let r = install(&h, "install");
    assert!(!r.ok, "{}", r.out);
    assert!(
        !installed(&h, "@acme/dt-b") && !r.out.contains("couldn't resolve"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("HTTP 503") && r.out.contains("which its host no longer serves"),
        "{}",
        r.out
    );
    assert_eq!(h.read("bit.lock"), locked);

    // both 404: not found on either, the credentials hint named for the pinned host
    reg.route(&s.b_path, Answer::NotFound);
    fresh(&h);
    let r = install(&h, "install");
    assert!(!installed(&h, "@acme/dt-b"), "{}", r.out);
    assert!(
        r.out
            .contains(&format!("may be missing credentials for {pinned_host}")),
        "{}",
        r.out
    );

    // the pinned host dropping connections, the registry refusing (401): the headline says so
    pinned.route(pinned_b_path, Answer::Drop);
    reg.route(&s.b_path, Answer::Unauthorized);
    h.write("bit.lock", &locked);
    fresh(&h);
    let r = install(&h, "install");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains(&format!("couldn't reach {pinned_host}"))
            && r.out
                .contains("refused the request in its place (it answered 401"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("connections are being cut"), "{}", r.out);
}
