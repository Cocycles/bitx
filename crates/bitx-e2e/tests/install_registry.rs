//! Install against the registries: a package no registry has fails the install (it was once reported as installed:
//! the download step overwrote the resolve's failures), and bitx's fallback to bit.cloud's registry (legacy installs
//! through it by default, `installFromBitDevRegistry`; bitx asks npm first and falls back to bit.cloud's registry for
//! a scoped package npm doesn't have).
//!
//! Offline: npm and bit.cloud's registry are `bitx scope serve` npm registries on 127.0.0.1 (`BITX_NPM_REGISTRY_URL`,
//! `BITX_BIT_REGISTRY_URL`), bit.cloud's requiring the user's token (`--require-token`) as it does for a private
//! scope's packages. Each sits behind a `Front` that records the requests it gets, to assert who was asked what.

mod common;

use common::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// the user's bit.cloud token (`user.token` in Bit's global config)
const TOKEN: &str = "bitx-e2e-bit-token";

#[test]
fn a_package_no_registry_has_fails_the_install() {
    let h = Helper::new();
    let npm = h.extra_npm_registry("npm", &[]);
    let out = h.run_with("install @teambit/bitx-e2e-this-package-does-not-exist", &[("BITX_NPM_REGISTRY_URL", &npm.url), ("BITX_BIT_CLOUD", "off")]);
    assert!(!out.ok && out.out.contains("404"), "{}", out.out);
    assert!(!h.path("node_modules/@teambit/bitx-e2e-this-package-does-not-exist").exists());
}

#[test]
fn a_bit_cloud_package_installs_without_an_npmrc() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let r = c.install(&h, "install @acme/design.button@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.0.0");
    // npm was asked first (and 404d); the scope's other package came from bit.cloud's registry too, npm not asked
    assert!(c.npm_front.asked("/@acme%2fdesign.button"), "{:?}", c.npm_front.heads());
    assert!(c.bit_front.asked("/@acme%2fdesign.theme"), "{:?}", c.bit_front.heads());
    assert!(!c.npm_front.asked("design.theme"), "{:?}", c.npm_front.heads());
}

#[test]
fn the_bit_token_goes_to_bit_clouds_registry_only() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    // npm's package, and a scope an .npmrc routes to a registry of its own
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    let other = h.extra_npm_registry("other-registry", &[]);
    other.publish(&h, &Package::new("@other/util", "1.0.0"));
    let other_front = Front::start(Some(&other.url));
    h.write(".npmrc", &format!("@other:registry={}/\n", other_front.url));
    let r = c.install(&h, "install @acme/design.button@1.0.0 @other/util@1.0.0 plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@other/util"), "1.0.0");
    assert_eq!(installed_version(&h, "plain-pkg"), "1.0.0");
    let bit = c.bit_front.heads();
    assert!(!bit.is_empty() && bit.iter().all(|r| r.contains(&format!("authorization: bearer {TOKEN}"))), "{bit:?}");
    for (registry, heads) in [("npm", c.npm_front.heads()), ("other", other_front.heads())] {
        assert!(!heads.is_empty(), "{registry} wasn't asked");
        assert!(heads.iter().all(|r| !r.contains(TOKEN)), "the bit.cloud token went to {registry}: {heads:?}");
    }
}

#[test]
fn an_unreachable_bit_registry_is_asked_once_per_install() {
    let h = Helper::new();
    let mut c = Cloud::new(&h);
    // bit.cloud's registry takes the connection and never answers
    c.bit_front = Front::start(None);
    // npm's package depending on another package of the same scope, asked one level later
    c.npm.publish(&h, &Package::new("@other/root", "1.0.0").manifest(json!({ "dependencies": { "@acme/design.theme": "1.0.0" } })));
    let started = std::time::Instant::now();
    let r = c.install(&h, "install @acme/design.button@1.0.0 @other/root@1.0.0");
    assert!(!r.ok && r.out.contains("@acme/design.button") && r.out.contains("@acme/design.theme"), "{}", r.out);
    // the first lookup gave up (bounded); the second wasn't sent
    assert_eq!(c.bit_front.heads().len(), 1, "{:?}", c.bit_front.heads());
    assert!(started.elapsed() < std::time::Duration::from_secs(29), "{:?}", started.elapsed());
}

#[test]
fn a_scope_directory_remote_skips_the_fallback() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    h.remote("acme");
    let r = c.install(&h, "install @acme/design.button@1.0.0");
    assert!(!r.ok && r.out.contains("404"), "{}", r.out);
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
}

#[test]
fn a_scope_server_remote_skips_the_fallback() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let server = h.serve_remote("acme");
    h.keep(server);
    let r = c.install(&h, "install @acme/design.button@1.0.0");
    assert!(!r.ok && r.out.contains("404"), "{}", r.out);
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
}

#[test]
fn install_from_bit_dev_registry_false_turns_the_fallback_off() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    let jsonc = h.read("workspace.jsonc");
    assert!(jsonc.contains(dr), "{jsonc}");
    h.write("workspace.jsonc", &jsonc.replacen(dr, &format!("{dr}\n    \"installFromBitDevRegistry\": false,"), 1));
    let r = c.install(&h, "install @acme/design.button@1.0.0");
    assert!(!r.ok && r.out.contains("404"), "{}", r.out);
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
}

#[test]
fn an_npmrc_routed_scope_wins_over_the_fallback() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let acme = h.extra_npm_registry("acme-registry", &[]);
    acme.publish(&h, &Package::new("@acme/design.button", "2.0.0"));
    h.write(".npmrc", &format!("@acme:registry={}/\n", acme.url));
    let r = c.install(&h, "install @acme/design.button");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "2.0.0");
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
    assert!(c.npm_front.heads().is_empty(), "{:?}", c.npm_front.heads());
}

/// A package published to npm and to bit.cloud, whose newer version is only on bit.cloud's registry (npm's latest is
/// older): legacy, installing through bit.cloud's registry, gets it; so does bitx, without an .npmrc - its tarball
/// from bit.cloud's registry with the user's token, the package's npm versions still from npm. A later install from
/// bit.lock on a machine without it in the store (it records the version, not the registry) finds it the same way.
#[test]
fn a_version_only_bit_cloud_has_installs_without_an_npmrc() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("@acme/design.gap-tokens", "1.0.0"));
    c.npm.publish(&h, &Package::new("@acme/design.button", "1.0.7"));
    c.bit.publish(&h, &Package::new("@acme/design.button", "1.1.1").manifest(json!({ "dependencies": { "@acme/design.gap-tokens": "^1.0.0" } })));
    let r = c.install(&h, "install @acme/design.button@1.1.1");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.1.1");
    assert!(c.npm_front.asked("/@acme%2fdesign.button"), "{:?}", c.npm_front.heads());
    assert!(c.bit_front.asked("/@acme/design.button/-/design.button-1.1.1.tgz"), "{:?}", c.bit_front.heads());
    // (the dependency npm has comes from npm)
    assert!(c.npm_front.asked("design.gap-tokens-1.0.0.tgz"), "{:?}", c.npm_front.heads());
    assert!(c.bit_front.heads().iter().all(|r| r.contains(&format!("authorization: bearer {TOKEN}"))), "{:?}", c.bit_front.heads());
    assert!(c.npm_front.heads().iter().all(|r| !r.contains(TOKEN)));

    // a fresh machine: an empty store, no node_modules - the version from bit.lock, its tarball from bit.cloud's
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store");
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store.display().to_string())]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.1.1");
}

/// A registry that fails the first requests it gets (a 503 from an overloaded proxy, as a cold machine's first
/// install of thousands of packages meets): each request is tried again after a pause, and the install succeeds.
#[test]
fn a_registry_that_fails_at_first_is_retried() {
    let h = Helper::new();
    let npm = h.extra_npm_registry("npm", &[]);
    npm.publish(&h, &Package::new("flaky-dep", "1.0.0"));
    npm.publish(&h, &Package::new("flaky-pkg", "1.0.0").manifest(json!({ "dependencies": { "flaky-dep": "^1.0.0" } })));
    let front = Front::flaky(&npm.url, 3);
    let r = h.run_with("install flaky-pkg@1.0.0", &[("BITX_NPM_REGISTRY_URL", &front.url), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0")]);
    assert!(r.ok && h.path("node_modules/flaky-pkg/package.json").exists(), "{}", r.out);
    assert_eq!(installed_version(&h, "flaky-pkg"), "1.0.0");
    // (its dependency next to it, where Node resolves it from)
    let pkg = std::fs::canonicalize(h.path("node_modules/flaky-pkg")).unwrap();
    assert!(pkg.parent().unwrap().join("flaky-dep/package.json").exists(), "{}", pkg.display());
    assert!(front.heads().len() > 3, "{:?}", front.heads());
}

/// Several packages of one scope only bit.cloud's registry has, asked for at once (an env's dependencies, the core
/// templates): every one of them installs. The first to come back from bit.cloud's registry routes the scope there;
/// the others, already asking npm, used to get npm's 404 with the fallback no longer offered for a routed scope -
/// one of them reported missing, or (a dependency's) left out of a cold first install without a word.
#[test]
fn a_scope_found_on_bit_cloud_mid_install_serves_all_its_packages() {
    let h = Helper::new();
    let mut c = Cloud::new(&h);
    let names: Vec<String> = (0..10).map(|i| format!("@acme/part-{i}")).collect();
    for n in &names {
        c.bit.publish(&h, &Package::new(n, "1.0.0"));
    }
    let deps: serde_json::Map<String, Value> = names.iter().map(|n| (n.clone(), json!("^1.0.0"))).collect();
    c.npm.publish(&h, &Package::new("@other/env-like", "1.0.0").manifest(json!({ "dependencies": deps })));
    // npm's 404 for one of them comes late: the others have routed the scope to bit.cloud's registry by then
    c.npm_front = Front::slow_for(&c.npm.url, "part-7", std::time::Duration::from_millis(1500));
    let r = c.install(&h, "install @other/env-like@1.0.0");
    assert!(r.ok && !r.out.contains("couldn't resolve"), "{}", r.out);
    let lock = h.read("bit.lock");
    for n in &names {
        assert!(lock.contains(&format!("\"{n}@1.0.0\"")), "{n} missing from bit.lock:\n{}", r.out);
    }
}

/// A dependency that didn't resolve is reported, and its dependent isn't recorded in bit.lock as complete: once the
/// dependency is published, a plain install gets it (bit.lock's entry, reused as is, used to lack it for good).
#[test]
fn a_dependency_that_did_not_resolve_is_resolved_by_the_next_install() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("@other/env-like", "1.0.0").manifest(json!({ "dependencies": { "@acme/compiler": "2.0.68" } })));
    let r = c.install(&h, "install @other/env-like@1.0.0");
    assert!(r.out.contains("@acme/compiler"), "the missing dependency is reported:\n{}", r.out);
    c.bit.publish(&h, &Package::new("@acme/compiler", "2.0.68"));
    let r = c.install(&h, "install");
    assert!(r.ok, "{}", r.out);
    assert!(h.read("bit.lock").contains("\"@acme/compiler@2.0.68\""), "{}", r.out);
    let env = std::fs::canonicalize(h.path("node_modules/@other/env-like")).unwrap();
    assert!(env.parent().unwrap().parent().unwrap().join("@acme/compiler/package.json").exists(), "{}", env.display());
}

/// A bit.lock whose entry lacks a dependency the package declares (written by an earlier install that lost it):
/// `install --force` resolves that package again and installs the dependency.
#[test]
fn install_force_heals_a_lock_entry_missing_a_dependency() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.bit.publish(&h, &Package::new("@acme/compiler", "2.0.68"));
    c.npm.publish(&h, &Package::new("@other/env-like", "1.0.0").manifest(json!({ "dependencies": { "@acme/compiler": "2.0.68" } })));
    let r = c.install(&h, "install @other/env-like@1.0.0");
    assert!(r.ok, "{}", r.out);
    // the entry as a lossy install wrote it: no @acme/compiler
    let src = h.read("bit.lock");
    let (header, body) = src.split_once('\n').unwrap();
    let mut lock: Value = serde_json::from_str(body).unwrap();
    let resolved = lock["packages"]["resolved"].as_object_mut().unwrap();
    resolved.remove("@acme/compiler@2.0.68");
    resolved["@other/env-like@1.0.0"]["deps"] = json!([]);
    h.write("bit.lock", &format!("{header}\n{}", serde_json::to_string_pretty(&lock).unwrap()));
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let r = c.install(&h, "install --force");
    assert!(r.ok, "{}", r.out);
    assert!(h.read("bit.lock").contains("\"@acme/compiler@2.0.68\""), "{}", r.out);
    let env = std::fs::canonicalize(h.path("node_modules/@other/env-like")).unwrap();
    assert!(env.parent().unwrap().parent().unwrap().join("@acme/compiler/package.json").exists(), "{}", env.display());
}

// ---------------------------------------------------------------- npm and bit.cloud's registry, local

/// npm (an empty registry: it 404s every `@acme` package) and bit.cloud's registry (requiring `TOKEN`, holding
/// `@acme/design.button@1.0.0`, which depends on `@acme/design.theme`), each behind a recording `Front`, and the
/// case's Bit global config with the user's token.
struct Cloud {
    npm: NpmRegistry,
    npm_front: Front,
    /// (kept running: the server stops when dropped)
    bit: NpmRegistry,
    bit_front: Front,
    globals: String,
}

impl Cloud {
    fn new(h: &Helper) -> Self {
        let npm = h.extra_npm_registry("npm", &[]);
        let bit = h.extra_npm_registry("bit-registry", &["--require-token", TOKEN]);
        bit.publish(h, &Package::new("@acme/design.theme", "1.0.0"));
        bit.publish(h, &Package::new("@acme/design.button", "1.0.0").manifest(json!({ "dependencies": { "@acme/design.theme": "^1.0.0" } })));
        let globals = h.root.join("home/bit-globals");
        std::fs::create_dir_all(globals.join("config")).unwrap();
        std::fs::write(globals.join("config/config.json"), json!({ "user.token": TOKEN }).to_string()).unwrap();
        let (npm_front, bit_front) = (Front::start(Some(&npm.url)), Front::start(Some(&bit.url)));
        Cloud { npm, npm_front, bit, bit_front, globals: globals.display().to_string() }
    }

    /// `bit <line>` against these registries (bit.cloud itself stays off: only a loopback stand-in answers)
    fn install(&self, h: &Helper, line: &str) -> Run {
        self.install_with(h, line, &[])
    }

    /// [`Cloud::install`] with more environment variables
    fn install_with(&self, h: &Helper, line: &str, extra: &[(&str, &str)]) -> Run {
        let mut env: Vec<(&str, &str)> = vec![
            ("BITX_NPM_REGISTRY_URL", &self.npm_front.url),
            ("BITX_BIT_REGISTRY_URL", &self.bit_front.url),
            ("BIT_GLOBALS_DIR", &self.globals),
            ("BITX_BIT_CLOUD", "off"),
            ("BITX_MIN_RELEASE_AGE", "0"),
        ];
        env.extend_from_slice(extra);
        h.run_with(line, &env)
    }
}

fn installed_version(h: &Helper, name: &str) -> String {
    let p: Value = serde_json::from_str(&h.read(&format!("node_modules/{name}/package.json"))).unwrap();
    p["version"].as_str().unwrap_or_default().to_string()
}

/// A server on a free 127.0.0.1 port in front of a registry: it records each request's head (request line and
/// headers, lowercased) and forwards the request there, relaying the answer - or, without one, takes the connection
/// and never answers (a registry that stalls).
struct Front {
    /// the registry's URL through the front (the same path as the registry's)
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Front {
    fn start(upstream: Option<&str>) -> Self {
        Self::start_failing(upstream, 0)
    }

    /// A front that answers its first `n` requests with HTTP 503 itself, then forwards like any other.
    fn flaky(upstream: &str, n: usize) -> Self {
        Self::start_failing(Some(upstream), n)
    }

    /// A front that holds its answer to requests whose line has `part` for `delay` (a slow registry response).
    fn slow_for(upstream: &str, part: &str, delay: std::time::Duration) -> Self {
        Self::start_with(Some(upstream), 0, Some((part.to_lowercase(), delay)))
    }

    fn start_failing(upstream: Option<&str>, fail_first: usize) -> Self {
        Self::start_with(upstream, fail_first, None)
    }

    fn start_with(upstream: Option<&str>, fail_first: usize, slow: Option<(String, std::time::Duration)>) -> Self {
        let failures_left = Arc::new(std::sync::atomic::AtomicUsize::new(fail_first));
        let slow = Arc::new(slow);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (upstream_host, path) = match upstream {
            Some(u) => {
                let rest = u.strip_prefix("http://").unwrap();
                let (host, path) = rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), String::new()));
                (Some(host), path)
            }
            None => (None, String::new()),
        };
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = seen.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (seen, upstream, failures_left, slow) = (recorded.clone(), upstream_host.clone(), failures_left.clone(), slow.clone());
                std::thread::spawn(move || serve_client(client, upstream.as_deref(), &seen, &failures_left, slow.as_ref().as_ref()));
            }
        });
        Front { url: format!("http://127.0.0.1:{port}{path}"), seen }
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// Some request's line has `part` (a path, lowercase).
    fn asked(&self, part: &str) -> bool {
        let part = part.to_lowercase();
        self.heads().iter().any(|h| h.lines().next().is_some_and(|l| l.contains(&part)))
    }
}

/// One client connection: its requests, one after another, each forwarded on a connection of its own.
fn serve_client(mut client: TcpStream, upstream: Option<&str>, seen: &Mutex<Vec<String>>, failures_left: &std::sync::atomic::AtomicUsize, slow: Option<&(String, std::time::Duration)>) {
    use std::sync::atomic::Ordering;
    loop {
        let Some((head, body)) = read_request(&mut client) else { return };
        seen.lock().unwrap().push(head.to_lowercase());
        if let Some((part, delay)) = slow {
            if head.lines().next().is_some_and(|l| l.to_lowercase().contains(part.as_str())) {
                std::thread::sleep(*delay);
            }
        }
        let mut left = failures_left.load(Ordering::SeqCst);
        let fail = loop {
            if left == 0 {
                break false;
            }
            match failures_left.compare_exchange(left, left - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break true,
                Err(now) => left = now,
            }
        };
        if fail {
            let _ = client.write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            return;
        }
        let Some(upstream) = upstream else {
            // never answered (the client gives up)
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        };
        let Ok(mut up) = TcpStream::connect(upstream) else { return };
        let mut lines: Vec<&str> = head.split("\r\n").filter(|l| !l.to_lowercase().starts_with("connection:")).collect();
        lines.push("Connection: close");
        let _ = up.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes());
        let _ = up.write_all(&body);
        let mut answer = Vec::new();
        let _ = up.read_to_end(&mut answer);
        if client.write_all(&answer).is_err() {
            return;
        }
    }
}

/// A request's head (without the blank line) and body (`Content-Length` bytes); None when the client closed.
fn read_request(client: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match client.read(&mut byte) {
            Ok(1) => buf.push(byte[0]),
            _ => return None,
        }
    }
    let head = String::from_utf8_lossy(&buf[..buf.len() - 4]).to_string();
    let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
    let mut body = vec![0u8; len];
    client.read_exact(&mut body).ok()?;
    Some((head, body))
}
