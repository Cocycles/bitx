//! The UI's HTTP server: HTTP/1.1 with keep-alive on plain threads, and websocket upgrades handed to the
//! app (GraphQL subscriptions). No async runtime: a local server with a handful of connections.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};

pub struct Request {
    pub method: String,
    /// the path without the query string, percent-decoded
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// the connection's other end (None: unknown - never this machine)
    pub peer: Option<SocketAddr>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Whether the connection came from this machine: its peer address is a loopback one. Unlike the Host and
    /// Origin headers, the client can't choose it.
    pub fn from_this_machine(&self) -> bool {
        self.peer.is_some_and(|p| is_loopback(p.ip()))
    }
}

/// `127.x.x.x`, `::1`, or a loopback IPv4 address seen on an IPv6 socket (`::ffff:127.0.0.1`)
pub fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Response {
        Response { status, content_type: content_type.to_string(), headers: Vec::new(), body: body.into() }
    }
    pub fn json(v: &serde_json::Value) -> Response {
        Response::new(200, "application/json; charset=utf-8", serde_json::to_vec(v).unwrap_or_default())
    }
    pub fn not_found() -> Response {
        Response::new(404, "text/plain; charset=utf-8", "not found")
    }
    pub fn with_header(mut self, k: &str, v: &str) -> Response {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
}

pub trait App: Send + Sync + 'static {
    /// a request served by another local server (a dev server): its port; the request goes there unchanged
    fn proxy(&self, _req: &Request) -> Option<u16> {
        None
    }
    /// a websocket upgrade served by another local server (a dev server's HMR)
    fn ws_proxy(&self, _path: &str) -> Option<u16> {
        None
    }
    fn http(&self, req: &Request) -> Response;
    /// a websocket upgrade on `path`; the call owns the connection until it returns
    fn websocket(&self, path: &str, socket: tungstenite::WebSocket<TcpStream>);
}

/// A port nothing listens on, on any interface: `localhost` may resolve to IPv6 first, so a port another app
/// holds on `::` or `::1` would send the browser there. Each loopback address is probed on its own: std sets
/// SO_REUSEADDR, so a wildcard bind succeeds beside a dev server on `::1` alone (Vite's `localhost`). Only "in
/// use" counts - an address the machine lacks (no IPv6) doesn't make the port busy.
pub fn port_free(p: u16) -> bool {
    ["::", "0.0.0.0", "::1", "127.0.0.1"]
        .iter()
        .all(|a| !matches!(TcpListener::bind((*a, p)), Err(e) if e.kind() == std::io::ErrorKind::AddrInUse))
}

/// Where the UI listens unless `start --host` says otherwise: this machine only. (IPv4: a browser's `localhost`
/// falls back to it from `::1`, and the previews' proxy connects to 127.0.0.1.) A container's published port or
/// another machine needs `--host 0.0.0.0`.
pub const DEFAULT_HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The environment's listen address, for a start without `--host` (a container image's setting)
pub const HOST_ENV: &str = "BITX_START_HOST";
/// `1`: the UI is served behind a proxy (as in a hosted workspace) - it answers to any Host (the proxy's name) and takes
/// changes from its own page through the proxy, whatever machine the connection comes from. Only for a port reachable
/// through an authenticating proxy alone.
pub const BEHIND_PROXY_ENV: &str = "BITX_START_BEHIND_PROXY";

/// The address `start` listens on: `--host`, else BITX_START_HOST (`env`, unset or empty: none), else this machine
/// only. A BITX_START_HOST that isn't an IP address is an error, as a bad `--host` is.
pub fn listen_host(flag: Option<IpAddr>, env: Option<&str>) -> Result<IpAddr> {
    if let Some(h) = flag {
        return Ok(h);
    }
    match env.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.parse().map_err(|_| anyhow!("{HOST_ENV}={v:?} isn't an IP address (e.g. 127.0.0.1, 0.0.0.0 or ::)")),
        None => Ok(DEFAULT_HOST),
    }
}

/// Whether BITX_START_BEHIND_PROXY is on (`env`: its value)
pub fn behind_proxy_of(env: Option<&str>) -> bool {
    env.map(str::trim).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// BITX_START_BEHIND_PROXY, read once
pub fn behind_proxy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| behind_proxy_of(std::env::var(BEHIND_PROXY_ENV).ok().as_deref()))
}

/// The UI's listener on `host`: the port asked for (an error when it's taken), else the first free one from 3000
/// (Bit's UI range). A port is free when nothing listens on it on any interface, whichever `host` is.
pub fn bind(host: IpAddr, port: Option<u16>) -> Result<TcpListener> {
    match port {
        Some(p) if !port_free(p) => Err(anyhow!("port {p} is in use (another app listens on it): pick another with -p, or leave -p out for the first free one")),
        Some(p) => TcpListener::bind((host, p)).map_err(|e| anyhow!("{}: {e}", SocketAddr::new(host, p))),
        None => (3000..3200).filter(|p| port_free(*p)).find_map(|p| TcpListener::bind((host, p)).ok()).ok_or_else(|| anyhow!("no free port in 3000-3199 on {host}")),
    }
}

/// The name in a Host header: without its port and an IPv6 address's brackets, nor a trailing dot (`[::1]:3000` → `::1`)
pub fn host_name(host: &str) -> &str {
    let host = host.trim();
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        // (a bare IPv6 address has more than one colon: no port to take off)
        None if host.matches(':').count() == 1 => host.split(':').next().unwrap_or_default(),
        None => host,
    };
    name.strip_suffix('.').unwrap_or(name)
}

/// Whether a Host header names this machine's loopback: `localhost` or a loopback address, any port
pub fn is_loopback_host(host: &str) -> bool {
    let name = host_name(host);
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok_and(is_loopback)
}

/// The Host names the UI answers to - every request, reads included: a site whose DNS rebinds its name to 127.0.0.1
/// sends its own name, so a browser on this machine can't be made to read the workspace for it. A loopback name
/// always; the address it listens on (`--host` / BITX_START_HOST) - any IP address when that's every interface (an
/// address names no site to rebind); any name with BITX_START_BEHIND_PROXY (the proxy's own name).
#[derive(Clone, Copy, Debug)]
pub struct HostPolicy {
    bound: IpAddr,
    any: bool,
}

impl HostPolicy {
    pub fn new(bound: IpAddr, any: bool) -> HostPolicy {
        HostPolicy { bound, any }
    }
    pub fn allows(&self, host: Option<&str>) -> bool {
        if self.any {
            return true;
        }
        let Some(host) = host else { return false };
        if is_loopback_host(host) {
            return true;
        }
        host_name(host).parse::<IpAddr>().is_ok_and(|ip| ip == self.bound || self.bound.is_unspecified())
    }
}

pub fn serve(listener: TcpListener, app: Arc<dyn App>) -> ! {
    let bound = listener.local_addr().map(|a| a.ip()).unwrap_or(DEFAULT_HOST);
    let hosts = HostPolicy::new(bound, behind_proxy());
    for stream in listener.incoming().flatten() {
        let app = app.clone();
        std::thread::spawn(move || {
            let _ = connection(stream, app, hosts);
        });
    }
    unreachable!("TcpListener::incoming never ends")
}

/// The answer to a request whose Host the UI doesn't answer to
fn wrong_host() -> Response {
    Response::new(403, "text/plain; charset=utf-8", "bitx start answers to localhost, or the address --host gave it")
}

fn connection(stream: TcpStream, app: Arc<dyn App>, hosts: HostPolicy) -> Result<()> {
    stream.set_nodelay(true).ok();
    // a websocket upgrade is read by tungstenite itself: look at the request without consuming it
    if let Some((path, host)) = upgrade_path(&stream) {
        if !hosts.allows(host.as_deref()) {
            let res = wrong_host();
            let mut stream = stream;
            let head = format!("HTTP/1.1 403 Forbidden\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", res.content_type, res.body.len());
            stream.write_all(head.as_bytes())?;
            stream.write_all(&res.body)?;
            return Ok(());
        }
        if let Some(port) = app.ws_proxy(&path) {
            return pipe(stream, port);
        }
        // the client's GraphQL subprotocol is echoed back (a browser drops a socket that doesn't)
        let pick_protocol = |req: &tungstenite::handshake::server::Request, mut res: tungstenite::handshake::server::Response| {
            if let Some(first) = req.headers().get("Sec-WebSocket-Protocol").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(|p| p.trim().to_string()) {
                if let Ok(v) = first.parse() {
                    res.headers_mut().insert("Sec-WebSocket-Protocol", v);
                }
            }
            Ok(res)
        };
        let socket = tungstenite::accept_hdr(stream, pick_protocol).map_err(|e| anyhow!("websocket handshake: {e}"))?;
        app.websocket(&path, socket);
        return Ok(());
    }
    stream.set_read_timeout(Some(Duration::from_secs(120))).ok();
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let Some(req) = read_request(&mut reader)? else { return Ok(()) };
        let close = req.header("connection").is_some_and(|c| c.eq_ignore_ascii_case("close"));
        if !hosts.allows(req.header("Host")) {
            write_response(&mut writer, &req, &wrong_host(), true)?;
            return Ok(());
        }
        if let Some(port) = app.proxy(&req) {
            forward(&mut writer, &req, port)?;
            return Ok(());
        }
        let res = app.http(&req);
        write_response(&mut writer, &req, &res, close)?;
        if close {
            return Ok(());
        }
    }
}

/// `req` to localhost:`port` as it came (the full path), its response streamed back; the connection then closes
fn forward(client: &mut TcpStream, req: &Request, port: u16) -> Result<()> {
    let mut up = match TcpStream::connect(("127.0.0.1", port)) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("the preview server isn't reachable: {e}");
            let head = format!("HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", msg.len());
            client.write_all(head.as_bytes())?;
            client.write_all(msg.as_bytes())?;
            return Ok(());
        }
    };
    let target = if req.query.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, req.query) };
    let mut head = format!("{} {} HTTP/1.1\r\n", req.method, target);
    for (k, v) in &req.headers {
        if !k.eq_ignore_ascii_case("connection") && !k.eq_ignore_ascii_case("keep-alive") {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    head.push_str("Connection: close\r\n\r\n");
    up.write_all(head.as_bytes())?;
    up.write_all(&req.body)?;
    std::io::copy(&mut up, client)?;
    client.flush()?;
    Ok(())
}

/// a websocket connection piped both ways to localhost:`port` (the handshake included: it was only peeked)
fn pipe(client: TcpStream, port: u16) -> Result<()> {
    let up = TcpStream::connect(("127.0.0.1", port))?;
    let (mut c_read, mut u_write) = (client.try_clone()?, up.try_clone()?);
    let t = std::thread::spawn(move || {
        let _ = std::io::copy(&mut c_read, &mut u_write);
        let _ = u_write.shutdown(std::net::Shutdown::Write);
    });
    let (mut u_read, mut c_write) = (up, client);
    let _ = std::io::copy(&mut u_read, &mut c_write);
    let _ = c_write.shutdown(std::net::Shutdown::Write);
    let _ = t.join();
    Ok(())
}

/// A websocket upgrade's path and Host header (None: not an upgrade)
fn upgrade_path(stream: &TcpStream) -> Option<(String, Option<String>)> {
    let mut buf = [0u8; 8192];
    let n = stream.peek(&mut buf).ok()?;
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    req.parse(&buf[..n]).ok()?;
    let upgrade = req.headers.iter().any(|h| h.name.eq_ignore_ascii_case("upgrade") && String::from_utf8_lossy(h.value).eq_ignore_ascii_case("websocket"));
    let host = req.headers.iter().find(|h| h.name.eq_ignore_ascii_case("host")).map(|h| String::from_utf8_lossy(h.value).into_owned());
    upgrade.then(|| (req.path.unwrap_or("/").split('?').next().unwrap_or("/").to_string(), host))
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Result<Option<Request>> {
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(None);
        }
        let blank = line == b"\r\n" || line == b"\n";
        head.extend_from_slice(&line);
        if blank && head.len() > 2 {
            break;
        }
        if head.len() > 64 * 1024 {
            return Err(anyhow!("request head too large"));
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 96];
    let mut parsed = httparse::Request::new(&mut headers);
    parsed.parse(&head).map_err(|e| anyhow!("bad request: {e}"))?;
    let method = parsed.method.unwrap_or("GET").to_string();
    let target = parsed.path.unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: Vec<(String, String)> = parsed.headers.iter().map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).to_string())).collect();
    let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        read_chunked(reader)?
    } else {
        let len = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse::<usize>().ok()).unwrap_or(0);
        if len > MAX_BODY {
            return Err(anyhow!("request body too large ({len} bytes)"));
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body)?;
        body
    };
    let peer = reader.get_ref().peer_addr().ok();
    Ok(Some(Request { method, path: percent_decode(path), query: query.to_string(), headers, body, peer }))
}

/// The largest request body read (an export's objects, a publish's tarball): beyond it the connection is dropped.
const MAX_BODY: usize = 2 << 30;

/// A `Transfer-Encoding: chunked` body (a client streaming an upload, like Node's fetch with a stream body).
fn read_chunked(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(anyhow!("the chunked body ended early"));
        }
        let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("").trim(), 16).map_err(|_| anyhow!("bad chunk size {line:?}"))?;
        if size == 0 {
            // trailers, up to the blank line
            loop {
                let mut t = String::new();
                if reader.read_line(&mut t)? == 0 || t == "\r\n" || t == "\n" {
                    return Ok(body);
                }
            }
        }
        let start = body.len();
        if start + size > MAX_BODY {
            return Err(anyhow!("request body too large"));
        }
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
    }
}

fn write_response(w: &mut TcpStream, req: &Request, res: &Response, close: bool) -> Result<()> {
    let reason = match res.status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n", res.status, res.content_type, res.body.len());
    for (k, v) in &res.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(if close { "Connection: close\r\n\r\n" } else { "Connection: keep-alive\r\n\r\n" });
    w.write_all(head.as_bytes())?;
    if req.method != "HEAD" {
        w.write_all(&res.body)?;
    }
    w.flush()?;
    Ok(())
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `key=value&…` of a query string, decoded
pub fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (percent_decode(k) == key).then(|| percent_decode(&v.replace('+', " ")))
    })
}

pub fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("/a%20b/%E2%9C%93"), "/a b/✓");
        assert_eq!(percent_decode("/50%"), "/50%");
        assert_eq!(query_param("a=1&query=%7B%20x%20%7D&b", "query").as_deref(), Some("{ x }"));
    }

    #[test]
    fn chunked_bodies() {
        let mut input = &b"4\r\nWiki\r\n5;x=y\r\npedia\r\n0\r\n\r\n"[..];
        assert_eq!(read_chunked(&mut input).unwrap(), b"Wikipedia");
    }

    #[test]
    fn the_ui_listens_on_this_machine_by_default() {
        let l = bind(DEFAULT_HOST, None).unwrap();
        assert!(l.local_addr().unwrap().ip().is_loopback(), "UI bound to {:?}", l.local_addr());
        // `--host`: the address asked for
        let l = bind("0.0.0.0".parse().unwrap(), None).unwrap();
        assert!(l.local_addr().unwrap().ip().is_unspecified(), "UI bound to {:?}", l.local_addr());
    }

    fn from(peer: Option<&str>, headers: &[(&str, &str)]) -> bool {
        let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Request { method: "POST".into(), path: "/".into(), query: String::new(), headers, body: Vec::new(), peer: peer.map(|p| p.parse().unwrap()) }.from_this_machine()
    }

    /// This machine is the connection's peer address alone: what the request says of itself doesn't count
    #[test]
    fn from_this_machine_is_the_peer_address() {
        for p in ["127.0.0.1:50000", "127.8.9.10:1", "[::1]:50000", "[::ffff:127.0.0.1]:50000"] {
            assert!(from(Some(p), &[]), "{p}");
        }
        let local = [("Host", "localhost:3000"), ("Origin", "http://localhost:3000"), ("Sec-Fetch-Site", "same-origin"), ("X-Forwarded-For", "127.0.0.1")];
        for p in ["192.168.1.20:50000", "10.0.0.5:1", "[fe80::1]:50000", "[::ffff:192.168.1.20]:50000", "0.0.0.0:1", "[::]:1"] {
            assert!(!from(Some(p), &local), "{p}");
        }
        assert!(!from(None, &local), "an unknown peer");
    }

    /// Other IPv6 spellings that embed 127.x aren't this machine; the mapped loopback in hex is
    #[test]
    fn review_embedded_v4_spellings() {
        for p in ["[::127.0.0.1]:1", "[64:ff9b::7f00:1]:1", "[::ffff:0:7f00:1]:1", "[2002:7f00:1::]:1", "[::ffff:0.0.0.0]:1"] {
            assert!(!from(Some(p), &[]), "{p}");
        }
        assert!(from(Some("[::ffff:7f00:1]:1"), &[]));
    }

    /// A client of `port` on 127.0.0.1, connected within 5 s (None: refused - nothing listens there for IPv4)
    fn client_of(port: u16) -> Option<TcpStream> {
        let s = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_secs(5)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Some(s)
    }

    /// `l`'s next connection within 10 s, blocking again with a 10 s read timeout - a test never waits forever
    fn accept_within(l: &TcpListener) -> TcpStream {
        l.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match l.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(false).unwrap();
                    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                    return s;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("no connection within 10 s: {e}"),
            }
        }
    }

    /// A dual-stack listener sees an IPv4 loopback client as ::ffff:127.0.0.1: still this machine. (Where `::` is
    /// IPv6 only - Windows' default - the IPv4 client is refused: nothing to check.)
    #[test]
    fn review_dual_stack_peer() {
        let Ok(l) = TcpListener::bind("[::]:0") else { return };
        let port = l.local_addr().unwrap().port();
        let Some(mut client) = client_of(port) else { return };
        client.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").unwrap();
        let req = read_request(&mut BufReader::new(accept_within(&l))).unwrap().unwrap();
        assert!(req.from_this_machine(), "{:?}", req.peer);
    }

    #[test]
    fn host_names() {
        for (h, name) in [("localhost:3000", "localhost"), ("[::1]:3000", "::1"), ("[::1]", "::1"), ("::1", "::1"), ("127.0.0.1", "127.0.0.1"), ("example.test.:80", "example.test"), (" LOCALHOST ", "LOCALHOST")] {
            assert_eq!(host_name(h), name, "{h}");
        }
    }

    /// Every request's Host: a loopback name by default (a rebound site's own name gets nothing, reads included); the
    /// address `--host` gave, any IP address on every interface; anything when trusting a proxy
    #[test]
    fn hosts_the_ui_answers_to() {
        let default = HostPolicy::new(DEFAULT_HOST, false);
        for h in ["localhost:3000", "LocalHost", "localhost.:3000", "127.0.0.1:3000", "127.0.0.2", "[::1]:3000", "[::ffff:127.0.0.1]:3000"] {
            assert!(default.allows(Some(h)), "{h}");
        }
        for h in ["evil.test", "evil.test:3000", "localhost.evil.test", "127.0.0.1.nip.io", "192.168.1.20:3000", "0.0.0.0:3000", ""] {
            assert!(!default.allows(Some(h)), "{h}");
        }
        assert!(!default.allows(None), "no Host");
        let lan = HostPolicy::new("192.168.1.20".parse().unwrap(), false);
        assert!(lan.allows(Some("192.168.1.20:3000")) && lan.allows(Some("localhost:3000")));
        assert!(!lan.allows(Some("192.168.1.21:3000")) && !lan.allows(Some("evil.test:3000")));
        let every = HostPolicy::new("0.0.0.0".parse().unwrap(), false);
        assert!(every.allows(Some("192.168.1.20:3000")) && every.allows(Some("[fe80::1]:3000")) && every.allows(Some("localhost")));
        assert!(!every.allows(Some("evil.test:3000")), "a name on every interface");
        let proxy = HostPolicy::new("0.0.0.0".parse().unwrap(), true);
        assert!(proxy.allows(Some("ws-1.example.test")) && proxy.allows(None));
    }

    /// Over a real connection: a request asked as another name gets 403, whatever it asks for
    #[test]
    fn a_request_asked_as_another_name_is_refused() {
        struct Echo;
        impl App for Echo {
            fn http(&self, _: &Request) -> Response {
                Response::new(200, "text/plain", "workspace data")
            }
            fn websocket(&self, _: &str, _: tungstenite::WebSocket<TcpStream>) {}
        }
        let l = bind(DEFAULT_HOST, None).unwrap();
        let port = l.local_addr().unwrap().port();
        let hosts = HostPolicy::new(DEFAULT_HOST, false);
        let ask = |host: &str| {
            let mut s = client_of(port).expect("a connection to the UI");
            s.write_all(format!("GET /graphql HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
            connection(accept_within(&l), Arc::new(Echo), hosts).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let ok = ask(&format!("localhost:{port}"));
        assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("workspace data"), "{ok}");
        let refused = ask(&format!("evil.test:{port}"));
        assert!(refused.starts_with("HTTP/1.1 403") && !refused.contains("workspace data"), "{refused}");
    }

    /// `--host` wins over BITX_START_HOST, which wins over this machine only
    #[test]
    fn listen_host_flag_then_env_then_loopback() {
        let any: IpAddr = "0.0.0.0".parse().unwrap();
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        assert_eq!(listen_host(None, None).unwrap(), DEFAULT_HOST);
        assert_eq!(listen_host(None, Some("")).unwrap(), DEFAULT_HOST);
        assert_eq!(listen_host(None, Some(" 0.0.0.0 ")).unwrap(), any);
        assert_eq!(listen_host(None, Some("::")).unwrap(), "::".parse::<IpAddr>().unwrap());
        assert_eq!(listen_host(Some(lan), Some("0.0.0.0")).unwrap(), lan, "the flag wins");
        assert_eq!(listen_host(Some(DEFAULT_HOST), Some("0.0.0.0")).unwrap(), DEFAULT_HOST, "--host 127.0.0.1 wins too");
        let e = listen_host(None, Some("everywhere")).unwrap_err().to_string();
        assert!(e.contains("BITX_START_HOST") && e.contains("everywhere"), "{e}");
        // a bad env value doesn't matter beside the flag
        assert_eq!(listen_host(Some(lan), Some("everywhere")).unwrap(), lan);
    }

    #[test]
    fn behind_proxy_only_when_set() {
        for v in ["1", "true", " TRUE "] {
            assert!(behind_proxy_of(Some(v)), "{v:?}");
        }
        for v in [None, Some(""), Some("0"), Some("false"), Some("yes please")] {
            assert!(!behind_proxy_of(v), "{v:?}");
        }
    }

    /// The peer as the server sees it, over a real connection
    #[test]
    fn a_loopback_connection_is_from_this_machine() {
        let l = bind(DEFAULT_HOST, None).unwrap();
        let port = l.local_addr().unwrap().port();
        let mut client = client_of(port).expect("a connection to the UI");
        client.write_all(b"POST /api/next/check HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").unwrap();
        let req = read_request(&mut BufReader::new(accept_within(&l))).unwrap().unwrap();
        assert!(req.peer.is_some_and(|p| p.ip().is_loopback()), "{:?}", req.peer);
        assert!(req.from_this_machine());
    }

    #[test]
    fn a_port_held_on_one_loopback_is_busy() {
        for addr in ["::1", "127.0.0.1"] {
            // an OS-picked port, held on that address alone (skipped where the address doesn't exist)
            let Ok(held) = TcpListener::bind((addr, 0)) else { continue };
            let port = held.local_addr().unwrap().port();
            assert!(!port_free(port), "port {port} held on {addr} counted as free");
        }
    }
}
