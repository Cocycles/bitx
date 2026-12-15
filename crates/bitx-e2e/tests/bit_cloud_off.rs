//! `BITX_BIT_CLOUD=off`: the everyday commands (init, add, status, install, snap, tag, show) of a workspace that needs
//! nothing from a bit.cloud scope send no request to bit.cloud. They run with every HTTP request sent through a recording proxy (`HTTPS_PROXY`, which bitx's HTTP clients and
//! npm's config both take): it tunnels other hosts and refuses bit.cloud's, recording what was asked. None of the
//! commands asks bit.cloud, nor even tries (bitx logs a request its last guard refuses).

use crate::common;

use common::*;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// A proxy on loopback: the hosts asked (CONNECT targets, absolute-URI requests' hosts); bit.cloud's refused, the
/// others tunneled.
pub(crate) fn recording_proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let record = record.clone();
            std::thread::spawn(move || serve(conn, record));
        }
    });
    (port, seen)
}

fn serve(conn: TcpStream, record: Arc<Mutex<Vec<String>>>) {
    let mut reader = BufReader::new(conn.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).map_or(true, |n| n == 0) || l == "\r\n" {
            break;
        }
    }
    let mut parts = first.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let authority = if method == "CONNECT" {
        target.to_string()
    } else {
        target
            .split("://")
            .nth(1)
            .unwrap_or(target)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    record.lock().unwrap().push(host.clone());
    let mut out = conn;
    if host == "bit.cloud" || host.ends_with(".bit.cloud") || method != "CONNECT" {
        let _ = out
            .write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        return;
    }
    let Ok(upstream) = TcpStream::connect(&authority) else {
        let _ = out.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        );
        return;
    };
    let _ = out.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
    let (mut a, mut b) = (upstream.try_clone().unwrap(), out.try_clone().unwrap());
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut reader, &mut a);
    });
    let mut up = upstream;
    let _ = std::io::copy(&mut up, &mut b);
}

fn proxy_env(port: u16) -> Vec<(String, String)> {
    let url = format!("http://127.0.0.1:{port}");
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
    ]
    .iter()
    .map(|k| (k.to_string(), url.clone()))
    .collect()
}

#[test]
fn everyday_commands_never_ask_bit_cloud_when_it_is_off() {
    let h = Helper::new();
    let (port, seen) = recording_proxy();
    let env = proxy_env(port);
    let log = h.root.join("home/.bitx/logs/bitx.log");
    let log_from = std::fs::metadata(&log)
        .map(|m| m.len() as usize)
        .unwrap_or(0);
    let run = |dir: &std::path::Path, line: &str| {
        let out = h
            .command(line)
            .current_dir(dir)
            .env("BITX_BIT_CLOUD", "off")
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "bitx {line} failed:\n{text}");
        text
    };
    // a fresh workspace's init
    let fresh = h.root.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    run(&fresh, "init --bitmap --default-scope my-scope");
    h.write(
        "comp1/index.js",
        "const isPositive = require('is-positive');\nmodule.exports = () => isPositive(1);\n",
    );
    for line in [
        "add comp1",
        "status",
        "install",
        "snap -m first",
        "tag -m release",
        "show comp1",
        "status",
    ] {
        run(&h.ws, line);
    }
    let asked = seen.lock().unwrap().clone();
    assert!(
        !asked
            .iter()
            .any(|h| h == "bit.cloud" || h.ends_with(".bit.cloud")),
        "bit.cloud was asked through the proxy: {asked:?}"
    );
    // nor did any path try (bitx's last guard logs what it refuses)
    let all = std::fs::read_to_string(&log).unwrap_or_default();
    let ours = all.get(log_from..).unwrap_or(&all);
    let refused: Vec<&str> = ours
        .lines()
        .filter(|l| l.contains("bit.cloud is off (BITX_BIT_CLOUD=off): refused"))
        .collect();
    assert!(refused.is_empty(), "paths tried bit.cloud: {refused:#?}");
}

/// The check above can fail: with bit.cloud on, `add`'s remote-collision warning asks bit.cloud for the scope, and
/// the proxy sees it.
#[test]
fn the_proxy_sees_a_bit_cloud_request_when_it_is_on() {
    let h = Helper::new();
    let (port, seen) = recording_proxy();
    h.write("comp1/index.js", "module.exports = 1;\n");
    let out = h
        .command("add comp1")
        .env_remove("BITX_BIT_CLOUD")
        .envs(proxy_env(port))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let asked = seen.lock().unwrap().clone();
    assert!(
        asked.iter().any(|h| h.ends_with("bit.cloud")),
        "no bit.cloud request seen: {asked:?}"
    );
}

/// With bit.cloud off, a request some path still builds to it is refused before it's sent, and logged: an npmrc that
/// routes a scope to bit.cloud's registry.
#[test]
fn a_registry_route_to_bit_cloud_is_refused_when_it_is_off() {
    let h = Helper::new();
    let (port, seen) = recording_proxy();
    h.write(
        ".npmrc",
        "@teambit:registry=https://node-registry.bit.cloud/\n",
    );
    h.write(
        "comp1/index.js",
        "const x = require('@teambit/legacy-bit-id');\nmodule.exports = x;\n",
    );
    h.bit("add comp1");
    let out = h
        .command("install")
        .env("BITX_BIT_CLOUD", "off")
        .envs(proxy_env(port))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let asked = seen.lock().unwrap().clone();
    assert!(
        !asked.iter().any(|h| h.ends_with("bit.cloud")),
        "bit.cloud was asked: {asked:?}\n{text}"
    );
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(
        log.contains(
            "bit.cloud is off (BITX_BIT_CLOUD=off): refused GET https://node-registry.bit.cloud/"
        ),
        "{text}\n{log}"
    );
}

/// Bit's `registry` set to a company's registry (not bit.cloud's): with bit.cloud off its requests still go - only
/// bit.cloud's own registry hosts are refused.
#[test]
fn a_company_registry_bit_is_set_to_isnt_refused_when_bit_cloud_is_off() {
    let h = Helper::new();
    let (port, seen) = recording_proxy();
    h.bit("config set registry https://npm.corp.example.test");
    h.write(".npmrc", "registry=https://npm.corp.example.test/\n");
    h.write(
        "comp1/index.js",
        "module.exports = require('is-positive');\n",
    );
    h.bit("add comp1");
    let out = h
        .command("install")
        .env("BITX_BIT_CLOUD", "off")
        .envs(proxy_env(port))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // (the host doesn't exist: the install fails reaching it - through the proxy, not refused before it's sent)
    let asked = seen.lock().unwrap().clone();
    assert!(
        asked.iter().any(|h| h == "npm.corp.example.test"),
        "the company registry wasn't asked: {asked:?}\n{text}"
    );
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    assert!(
        !log.contains("bit.cloud is off (BITX_BIT_CLOUD=off): refused"),
        "{log}"
    );
    assert!(!text.contains("bit.cloud is off"), "{text}");
}

/// Bit's `registry` alone set to a company's registry (no npmrc `registry=`): with bit.cloud off it's still the default
/// registry, as legacy has it - an install asks it, not npm's.
#[test]
fn bits_registry_set_to_a_company_host_stays_the_default_when_bit_cloud_is_off() {
    let h = Helper::new();
    let (port, seen) = recording_proxy();
    h.bit("config set registry https://npm.corp.example.test");
    h.write(
        "comp1/index.js",
        "module.exports = require('is-positive');\n",
    );
    h.bit("add comp1");
    let out = h
        .command("install")
        .env("BITX_BIT_CLOUD", "off")
        .envs(proxy_env(port))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let asked = seen.lock().unwrap().clone();
    assert!(
        asked.iter().any(|h| h == "npm.corp.example.test"),
        "Bit's registry wasn't asked: {asked:?}\n{text}"
    );
    assert!(
        !asked.iter().any(|h| h == "registry.npmjs.org"),
        "npm's registry was asked instead: {asked:?}\n{text}"
    );
    assert!(
        !asked.iter().any(|h| h.ends_with("bit.cloud")),
        "bit.cloud was asked: {asked:?}"
    );
}
