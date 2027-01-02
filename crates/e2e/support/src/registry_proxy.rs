//! The suite's caching registry proxy: every case's installs reach bit.cloud's registry and npm's through it
//! (`BITX_BIT_REGISTRY_URL` = `<proxy>/bit`, `BITX_NPM_REGISTRY_URL` = `<proxy>/npm`), and each URL goes upstream at most
//! once per suite run - a run of a few test files asked bit.cloud for the same packuments hundreds of times, a fresh
//! HOME per case.
//!
//! One proxy per test process (started on first use), all of them sharing one cache directory: `BITX_E2E_REGISTRY_CACHE`
//! (scripts/e2e.sh makes a fresh one per run - a CI shard's, its own), else `<target>/tmp/e2e-registry-cache`, whose
//! entries count for an hour. A response is kept with its status and content type: 2xx and the registry's definitive
//! answers (404, 401, 403, 410); a transient one (5xx, 429, no answer) is passed on, not kept. A URL being fetched is
//! locked (`<key>.lock`): another process asking for it waits for the body instead of fetching it too. Every request
//! the cases make is logged in `requests.log` there, every one sent upstream in `upstream.log`, a response that
//! didn't go out whole in `errors.log` (scripts/e2e.sh prints those).
//!
//! The registries' own URLs in what the proxy serves (packuments' `dist.tarball`) are rewritten to the proxy's, so
//! tarballs come through it too, and a lockfile records them as it would the registry's (its standard path).
//!
//! `BITX_E2E_REGISTRY_PROXY=off` runs the suite without it; a case that needs the real registries calls
//! `Helper::real_registry`.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// (path prefix, upstream)
const UPSTREAMS: [(&str, &str); 2] = [("/bit", "https://node-registry.bit.cloud"), ("/npm", "https://registry.npmjs.org")];

/// How long a cached entry counts without `BITX_E2E_REGISTRY_CACHE` (a run's worth: `cargo test` on its own)
const DEFAULT_CACHE_FOR: Duration = Duration::from_secs(3600);

/// The running proxy's base URL (`http://127.0.0.1:<port>`), started on first use - None when turned off
/// (`BITX_E2E_REGISTRY_PROXY=off`).
pub fn registry_proxy() -> Option<&'static str> {
    static PROXY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    PROXY
        .get_or_init(|| {
            if std::env::var("BITX_E2E_REGISTRY_PROXY").is_ok_and(|v| v == "off" || v == "0") {
                return None;
            }
            let (dir, fresh_for) = match std::env::var_os("BITX_E2E_REGISTRY_CACHE").filter(|d| !d.is_empty()) {
                Some(d) => (PathBuf::from(d), None),
                None => (target_tmpdir().join("e2e-registry-cache"), Some(DEFAULT_CACHE_FOR)),
            };
            fs::create_dir_all(&dir).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let proxy = std::sync::Arc::new(Proxy { dir, fresh_for, base: base.clone(), agent: agent() });
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let p = proxy.clone();
                    std::thread::spawn(move || {
                        let _ = p.serve(stream);
                    });
                }
            });
            Some(base)
        })
        .as_deref()
}

/// `<target>/tmp`, cargo's `CARGO_TARGET_TMPDIR` (which only a test target sees, not this library): from the running
/// test binary, `<target>/<profile>/deps/<binary>`; the system's temp directory for a binary run from elsewhere.
fn target_tmpdir() -> PathBuf {
    let exe = std::env::current_exe().ok();
    let in_deps = exe.as_deref().and_then(Path::parent).filter(|d| d.file_name().is_some_and(|n| n == "deps"));
    match in_deps.and_then(|d| d.parent()).and_then(Path::parent) {
        Some(target) => target.join("tmp"),
        None => std::env::temp_dir(),
    }
}

/// The registry variables a case's bitx gets: npm's through the proxy always, bit.cloud's too unless bit.cloud is off
/// for it (`bit_cloud_off`: a loopback stand-in for bit.cloud's registry would be its default registry then, where the
/// case expects npm's).
pub fn proxy_env(bit_cloud_off: bool) -> Vec<(&'static str, String)> {
    let Some(p) = registry_proxy() else { return Vec::new() };
    let mut env = vec![("BITX_NPM_REGISTRY_URL", format!("{p}/npm"))];
    if !bit_cloud_off {
        env.push(("BITX_BIT_REGISTRY_URL", format!("{p}/bit")));
    }
    env
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(300))).user_agent("bitx-e2e-registry-proxy").build().new_agent()
}

struct Proxy {
    dir: PathBuf,
    fresh_for: Option<Duration>,
    base: String,
    agent: ureq::Agent,
}

/// A response as kept: status, content type, body
struct Cached {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

impl Proxy {
    fn serve(&self, mut stream: TcpStream) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        // (a connection that sent no request - a reachability check connecting and closing: dropped, no answer and
        // nothing in errors.log)
        if line.trim().is_empty() {
            return Ok(());
        }
        let mut accept = String::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.trim().eq_ignore_ascii_case("accept") {
                    accept = v.trim().to_string();
                }
            }
        }
        let mut parts = line.split_whitespace();
        let (method, path) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let upstream = UPSTREAMS.iter().find_map(|(prefix, up)| path.strip_prefix(prefix).filter(|r| r.starts_with('/')).map(|r| (*prefix, *up, r)));
        let r = match (method, upstream) {
            ("GET" | "HEAD", Some((_, up, rest))) => self.get(&format!("{up}{rest}"), &accept).map(|c| self.rewritten(c)),
            (_, None) => Ok(Cached { status: 404, content_type: "text/plain".into(), body: format!("not a proxied registry path: {path}").into_bytes() }),
            _ => Ok(Cached { status: 405, content_type: "text/plain".into(), body: format!("the e2e registry proxy only reads ({method} {path})").into_bytes() }),
        };
        let c = r.unwrap_or_else(|e| Cached { status: 502, content_type: "text/plain".into(), body: format!("e2e registry proxy: {e}").into_bytes() });
        let sent = Self::respond(&mut stream, &mut reader, &c, method != "HEAD");
        // (a response that didn't go out whole: the case's bitx saw it cut - "Peer disconnected" - and e2e.sh prints
        // these after the run)
        if let Err(e) = &sent {
            self.log("errors.log", path, &format!("{} of {} bytes: {e} ({:?}, os error {:?})", c.status, c.body.len(), e.kind(), e.raw_os_error()));
        }
        sent
    }

    /// Sends `c`, then closes the connection gracefully. On loaded Windows runners the cases' bitx saw packuments cut
    /// part-way ("Peer disconnected"), as did a local run under memory pressure; against both suspects: the body goes
    /// in pieces, not one multi-MB send, and the socket goes only after our side is shut and the client's is read to
    /// its end - Windows resets a connection closed with bytes unread, and a reset throws away what the client hadn't
    /// read yet.
    fn respond(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>, c: &Cached, body: bool) -> std::io::Result<()> {
        let head = format!("HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", c.status, c.content_type, c.body.len());
        stream.write_all(head.as_bytes())?;
        if body {
            for piece in c.body.chunks(64 * 1024) {
                stream.write_all(piece)?;
            }
        }
        stream.flush()?;
        // (the body is out: a client that already closed its side is no failure)
        let _ = stream.shutdown(std::net::Shutdown::Write);
        // (until the client closes its side - it does once it has the whole body - or the read timeout)
        let mut rest = [0u8; 4096];
        while matches!(reader.read(&mut rest), Ok(n) if n > 0) {}
        Ok(())
    }

    /// A JSON body with the upstream registries' URLs pointing at the proxy (this process's: the cache keeps the
    /// registry's own)
    fn rewritten(&self, mut c: Cached) -> Cached {
        if c.content_type.contains("json") {
            let mut text = String::from_utf8_lossy(&c.body).into_owned();
            for (prefix, up) in UPSTREAMS {
                text = text.replace(&format!("{up}/"), &format!("{}{prefix}/", self.base));
            }
            c.body = text.into_bytes();
        }
        c
    }

    /// `url` (asked with `accept`) from the cache, else from upstream - kept when it's an answer that stays
    fn get(&self, url: &str, accept: &str) -> Result<Cached, String> {
        let key = sha1_smol::Sha1::from(format!("{url}\n{accept}")).digest().to_string();
        let (meta, body, lock) = (self.dir.join(format!("{key}.meta")), self.dir.join(format!("{key}.body")), self.dir.join(format!("{key}.lock")));
        let started = std::time::Instant::now();
        self.log("requests.log", url, accept);
        loop {
            if let Some(c) = self.cached(&meta, &body) {
                return Ok(c);
            }
            // (the lock's holder fetches; the rest wait for what it keeps - or, when it keeps nothing, take the lock)
            match fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
                Ok(_) => {
                    let r = self.fetch(url, accept, &meta, &body);
                    let _ = fs::remove_file(&lock);
                    return r;
                }
                Err(_) => {
                    // (a holder that died: its lock goes after five minutes)
                    let stale = fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(300));
                    if stale {
                        let _ = fs::remove_file(&lock);
                    }
                    if started.elapsed() > Duration::from_secs(600) {
                        return Err(format!("{url}: still being fetched by another process after 10 minutes"));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    /// A line in the log `name`: one write, so the processes sharing it don't interleave theirs
    fn log(&self, name: &str, url: &str, accept: &str) {
        let _ = fs::OpenOptions::new().create(true).append(true).open(self.dir.join(name)).and_then(|mut f| f.write_all(format!("{url}\t{accept}\n").as_bytes()));
    }

    fn cached(&self, meta: &Path, body: &Path) -> Option<Cached> {
        let m = fs::metadata(meta).ok()?;
        if let Some(limit) = self.fresh_for {
            if m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_none_or(|age| age > limit) {
                return None;
            }
        }
        let text = fs::read_to_string(meta).ok()?;
        let (status, content_type) = text.split_once('\n')?;
        Some(Cached { status: status.parse().ok()?, content_type: content_type.trim().to_string(), body: fs::read(body).ok()? })
    }

    fn fetch(&self, url: &str, accept: &str, meta: &Path, body: &Path) -> Result<Cached, String> {
        let mut req = self.agent.get(url);
        if !accept.is_empty() {
            req = req.header("accept", accept);
        }
        self.log("upstream.log", url, accept);
        let mut resp = req.call().map_err(|e| format!("{url}: {e}"))?;
        let status = resp.status().as_u16();
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_string();
        let mut bytes = Vec::new();
        resp.body_mut().with_config().limit(1024 * 1024 * 1024).reader().read_to_end(&mut bytes).map_err(|e| format!("{url}: {e}"))?;
        let c = Cached { status, content_type, body: bytes };
        if (200..300).contains(&status) || matches!(status, 401 | 403 | 404 | 410) {
            // (the body first, its meta last: an entry is whole once its meta is there)
            let unique = format!("{}.{:?}", std::process::id(), std::thread::current().id()).replace(|c: char| !c.is_ascii_alphanumeric() && c != '.', "");
            let (tb, tm) = (body.with_extension(format!("body.{unique}")), meta.with_extension(format!("meta.{unique}")));
            if fs::write(&tb, &c.body).and_then(|_| fs::rename(&tb, body)).and_then(|_| fs::write(&tm, format!("{status}\n{}", c.content_type))).and_then(|_| fs::rename(&tm, meta)).is_err() {
                let _ = fs::remove_file(&tb);
                let _ = fs::remove_file(&tm);
            }
        }
        Ok(c)
    }
}

/// The proxy for a shell, to develop against without asking the registries again for every try: prints its URL and
/// serves until killed. `cargo test -p bitx-e2e --release -- --ignored --exact common::registry_proxy::serve --nocapture`,
/// then `BITX_BIT_REGISTRY_URL=<url>/bit BITX_NPM_REGISTRY_URL=<url>/npm bitx install`.
#[test]
#[ignore = "a tool: serves until killed"]
fn serve() {
    let url = registry_proxy().expect("BITX_E2E_REGISTRY_PROXY is off");
    println!("{url}");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
