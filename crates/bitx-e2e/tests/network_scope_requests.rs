//! Scope requests behind a corporate network: export and import reach a scope server through the proxy Bit's config
//! names (`bit config set proxy`, credentials in its URL sent to the proxy and never printed), straight past it for a
//! `proxy.no_proxy` host, and over HTTPS to a server whose certificate a private CA signed when `network.cafile`
//! trusts that CA (or `network.strict-ssl` is false) - legacy's settings for its scope requests.
//!
//! Offline: the scope server is `bitx scope serve` on 127.0.0.1, the proxy a loopback CONNECT proxy that records what
//! it's asked, the HTTPS server a TLS front for the scope server.

use crate::common;

use common::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// a dotless scope: a configured remote, never bit.cloud
const R: &str = "corp-remote";

/// A loopback HTTP proxy: `CONNECT host:port` tunnels, each request's head recorded.
struct Proxy {
    url: String,
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Proxy {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let s = seen.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let s = s.clone();
                std::thread::spawn(move || {
                    let mut client = client;
                    let Some((head, _)) = read_request(&mut client) else {
                        return;
                    };
                    s.lock().unwrap().push(head.clone());
                    let line = head.lines().next().unwrap_or("");
                    let Some(target) = line
                        .strip_prefix("CONNECT ")
                        .and_then(|r| r.split(' ').next())
                    else {
                        let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        return;
                    };
                    let Ok(up) = TcpStream::connect(target) else {
                        return;
                    };
                    if client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .is_err()
                    {
                        return;
                    }
                    let (mut c2, mut u2) = (client.try_clone().unwrap(), up.try_clone().unwrap());
                    let t = std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c2, &mut u2);
                        let _ = u2.shutdown(std::net::Shutdown::Write);
                    });
                    let (mut up, mut client) = (up, client);
                    let _ = std::io::copy(&mut up, &mut client);
                    let _ = client.shutdown(std::net::Shutdown::Write);
                    let _ = t.join();
                });
            }
        });
        Proxy {
            url: format!("http://127.0.0.1:{port}"),
            port,
            seen,
        }
    }

    /// The tunnels asked for to `host_port`.
    fn connects_to(&self, host_port: &str) -> usize {
        let want = format!("CONNECT {host_port} HTTP/1.1");
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.lines().next() == Some(want.as_str()))
            .count()
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// `http://127.0.0.1:1234` → `127.0.0.1:1234`
fn host_port(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, r)| r)
        .trim_end_matches('/')
        .to_string()
}

/// A request's head (without the blank line) and body (`Content-Length` bytes); None when the client closed.
fn read_request(client: &mut impl Read) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match client.read(&mut byte) {
            Ok(1) => buf.push(byte[0]),
            _ => return None,
        }
    }
    let head = String::from_utf8_lossy(&buf[..buf.len() - 4]).to_string();
    let len = head
        .lines()
        .find_map(|l| {
            l.to_lowercase()
                .strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    client.read_exact(&mut body).ok()?;
    Some((head, body))
}

/// One request to `host` on a connection of its own; its whole answer (empty when it couldn't be sent).
fn forward(host: &str, head: &str, body: &[u8]) -> Vec<u8> {
    let Ok(mut up) = TcpStream::connect(host) else {
        return Vec::new();
    };
    let mut lines: Vec<&str> = head
        .split("\r\n")
        .filter(|l| !l.to_lowercase().starts_with("connection:"))
        .collect();
    lines.push("Connection: close");
    let _ = up.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes());
    let _ = up.write_all(body);
    let mut answer = Vec::new();
    let _ = up.read_to_end(&mut answer);
    answer
}

/// An HTTPS front for a scope server, its certificate (for 127.0.0.1) signed by a CA of its own: `ca` is the CA's
/// certificate. None without openssl to make them.
struct TlsFront {
    url: String,
    ca: std::path::PathBuf,
}

impl TlsFront {
    fn start(dir: &Path, upstream: &str) -> Option<Self> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("ext"),
            "subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n",
        )
        .unwrap();
        let steps: [&[&str]; 3] = [
            &[
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                "ca.key",
                "-out",
                "ca.pem",
                "-days",
                "2",
                "-subj",
                "/CN=bitx-e2e-scope-ca",
            ],
            &[
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                "srv.key",
                "-out",
                "srv.csr",
                "-subj",
                "/CN=127.0.0.1",
            ],
            &[
                "x509",
                "-req",
                "-in",
                "srv.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-out",
                "srv.pem",
                "-days",
                "2",
                "-extfile",
                "ext",
            ],
        ];
        for args in steps {
            let ok = std::process::Command::new("openssl")
                .current_dir(dir)
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok {
                return None;
            }
        }
        let certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_file_iter(dir.join("srv.pem"))
                .ok()?
                .flatten()
                .collect();
        let key = PrivateKeyDer::from_pem_file(dir.join("srv.key")).ok()?;
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .ok()?;
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = host_port(upstream);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (config, host) = (config.clone(), host.clone());
                std::thread::spawn(move || {
                    let Ok(conn) = rustls::ServerConnection::new(config) else {
                        return;
                    };
                    let mut tls = rustls::StreamOwned::new(conn, client);
                    while let Some((head, body)) = read_request(&mut tls) {
                        let answer = forward(&host, &head, &body);
                        if answer.is_empty() || tls.write_all(&answer).is_err() {
                            return;
                        }
                        let _ = tls.flush();
                    }
                });
            }
        });
        Some(TlsFront {
            url: format!("https://127.0.0.1:{port}"),
            ca: dir.join("ca.pem"),
        })
    }
}

/// A component exported to the served scope `R`, and a second workspace to import it into, connected to `url`.
fn exported(h: &Helper) -> ScopeServer {
    let server = h.serve_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    server
}

#[test]
fn export_and_import_go_through_the_proxy_bit_config_names() {
    let h = Helper::new_with_scope(R);
    let server = exported(&h);
    let target = host_port(&server.url);
    let proxy = Proxy::start();
    // credentials in the URL, percent-encoded as legacy's (pnpm's) proxy URL takes them
    h.bit(&format!(
        "config set proxy http://corp-user:s3cr%40t@127.0.0.1:{}",
        proxy.port
    ));
    let out = h.bit("export");
    assert!(
        proxy.connects_to(&target) > 0,
        "the export didn't go through the proxy: {:?}",
        proxy.heads()
    );
    // the proxy got the credentials, decoded (`Basic base64("corp-user:s3cr@t")`)
    assert!(
        proxy
            .heads()
            .iter()
            .any(|h| h.contains("Proxy-Authorization: Basic Y29ycC11c2VyOnMzY3JAdA==")),
        "{:?}",
        proxy.heads()
    );
    assert!(
        !out.contains("s3cr"),
        "the proxy's password printed:\n{out}"
    );

    let before = proxy.connects_to(&target);
    let w = h.another_workspace("ws2", R);
    w.connect_url(R, &server.url);
    let out = w.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(w.bitmap()["comp1"]["version"], "0.0.1");
    assert!(
        proxy.connects_to(&target) > before,
        "the import didn't go through the proxy: {:?}",
        proxy.heads()
    );
    assert!(!out.contains("s3cr"), "{out}");
    let doctor = w.run("doctor");
    assert!(!doctor.out.contains("s3cr"), "{}", doctor.out);
}

#[test]
fn a_no_proxy_host_goes_straight_to_the_scope() {
    let h = Helper::new_with_scope(R);
    let server = exported(&h);
    let target = host_port(&server.url);
    let proxy = Proxy::start();
    h.bit(&format!("config set proxy {}", proxy.url));
    // another port of the host: still proxied
    h.bit("config set proxy.no_proxy 127.0.0.1:1,localhost");
    h.bit("export");
    assert!(proxy.connects_to(&target) > 0, "{:?}", proxy.heads());

    // the scope server's host and port: straight to it
    h.bit(&format!(
        "config set proxy.no_proxy example.invalid,{target}"
    ));
    let before = proxy.connects_to(&target);
    let w = h.another_workspace("ws2", R);
    w.connect_url(R, &server.url);
    w.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(w.bitmap()["comp1"]["version"], "0.0.1");
    assert_eq!(
        proxy.connects_to(&target),
        before,
        "a no_proxy host went through the proxy: {:?}",
        proxy.heads()
    );

    // the host alone, any port
    h.bit("config set proxy.no_proxy 127.0.0.1");
    let w3 = h.another_workspace("ws3", R);
    w3.connect_url(R, &server.url);
    w3.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(proxy.connects_to(&target), before, "{:?}", proxy.heads());
}

#[test]
fn an_https_scope_with_a_private_ca_is_trusted_from_network_cafile() {
    let h = Helper::new_with_scope(R);
    let server = exported(&h);
    h.bit("export");
    let Some(tls) = TlsFront::start(&h.root.join("tls"), &server.url) else {
        eprintln!("skipped: no openssl to make the certificates");
        return;
    };

    // the CA isn't trusted: refused
    let w = h.another_workspace("ws2", R);
    w.connect_url(R, &tls.url);
    let r = w.run(&format!("import {R}/comp1 -x"));
    assert!(
        !r.ok,
        "a certificate no trusted CA signed was taken:\n{}",
        r.out
    );

    // network.cafile: trusted, through the proxy too
    let proxy = Proxy::start();
    h.bit(&format!("config set proxy {}", proxy.url));
    h.bit(&format!("config set network.cafile {}", tls.ca.display()));
    w.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(w.bitmap()["comp1"]["version"], "0.0.1");
    assert!(
        proxy.connects_to(&host_port(&tls.url)) > 0,
        "{:?}",
        proxy.heads()
    );
    h.bit("config del proxy");

    // proxy.cafile (legacy's other key) does the same
    h.bit("config del network.cafile");
    h.bit(&format!("config set proxy.cafile {}", tls.ca.display()));
    let w3 = h.another_workspace("ws3", R);
    w3.connect_url(R, &tls.url);
    w3.bit(&format!("import {R}/comp1 -x"));
    h.bit("config del proxy.cafile");

    // strict-ssl false: taken unverified
    h.bit("config set network.strict-ssl false");
    let w4 = h.another_workspace("ws4", R);
    w4.connect_url(R, &tls.url);
    w4.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(w4.bitmap()["comp1"]["version"], "0.0.1");
}

/// A proxy written without a scheme (`user:password@host:port`, which ureq takes) - in Bit's config and in
/// `HTTPS_PROXY` - carries its credentials to the proxy, and never into doctor's output, its report or bitx.log.
#[test]
fn a_schemeless_proxy_url_s_password_is_never_shown() {
    const BIT_PASSWORD: &str = "planted-proxy-pass-1111";
    const ENV_PASSWORD: &str = "planted-env-proxy-pass-2222";
    let h = Helper::new_with_scope(R);
    let server = exported(&h);
    let proxy = Proxy::start();
    h.bit(&format!(
        "config set proxy corp-user:{BIT_PASSWORD}@127.0.0.1:{}",
        proxy.port
    ));
    let mut outputs = vec![h.bit("export")];
    assert!(
        proxy.connects_to(&host_port(&server.url)) > 0,
        "{:?}",
        proxy.heads()
    );
    assert!(
        proxy
            .heads()
            .iter()
            .any(|h| h.contains("Proxy-Authorization: Basic")),
        "{:?}",
        proxy.heads()
    );
    let doctor = h.run("doctor");
    assert!(
        doctor.out.contains("***@127.0.0.1"),
        "doctor doesn't list the proxy:\n{}",
        doctor.out
    );
    outputs.push(doctor.out);
    outputs.push(h.run("doctor --report report-bit.tar.gz").out);
    // the environment's, with Bit's config setting none
    h.bit("config del proxy");
    let env_proxy = format!("env-user:{ENV_PASSWORD}@127.0.0.1:{}", proxy.port);
    outputs.push(
        h.run_with("doctor", &[("HTTPS_PROXY", env_proxy.as_str())])
            .out,
    );
    outputs.push(
        h.run_with(
            "doctor --report report-env.tar.gz",
            &[("HTTPS_PROXY", env_proxy.as_str())],
        )
        .out,
    );

    let mut all = outputs.join("\n");
    for (i, report) in ["report-bit.tar.gz", "report-env.tar.gz"]
        .iter()
        .enumerate()
    {
        let dir = h.root.join(format!("report-{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        let x = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(h.path(report))
            .arg("-C")
            .arg(&dir)
            .output()
            .unwrap();
        assert!(x.status.success(), "{}", String::from_utf8_lossy(&x.stderr));
        for e in std::fs::read_dir(dir.join("bitx-report"))
            .unwrap()
            .flatten()
        {
            all.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
        }
    }
    assert!(
        all.contains("***@127.0.0.1"),
        "the report doesn't list the proxy:\n{all}"
    );
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    for secret in [BIT_PASSWORD, ENV_PASSWORD] {
        assert!(
            !all.contains(secret),
            "doctor or its report has {secret}:\n{all}"
        );
        assert!(!log.contains(secret), "bitx.log has {secret}:\n{log}");
    }
}
