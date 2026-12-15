//! Installs behind the registry npm is configured for (a workspace behind an Artifactory registry, on a network that
//! cuts direct connections to npm's): bitx reads npm's configuration wherever npm reads it - the environment, the
//! project's .npmrc, the user's, the global one, npm's builtin one - with `${VAR}`s expanded, the registry's
//! credentials (`_authToken`, `_auth`), proxies, CA certificates and network concurrency, and never goes to npm's own
//! registry past it, whatever a lockfile recorded.
//!
//! Offline: the registries are `bitx scope serve` npm registries on 127.0.0.1, each behind a recording `Front`; npm's
//! registry (`BITX_NPM_REGISTRY_URL`) is a server that cuts every connection and counts them.

use crate::common;

use common::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DR: &str = "\"teambit.dependencies/dependency-resolver\": {";

/// npm's registry cut off: every install of a case runs with it.
fn env<'a>(dead: &'a Dead, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut e = vec![
        ("BITX_NPM_REGISTRY_URL", dead.url.as_str()),
        ("BITX_BIT_CLOUD", "off"),
        ("BITX_MIN_RELEASE_AGE", "0"),
    ];
    e.extend_from_slice(extra);
    e
}

fn installed_version(h: &Helper, name: &str) -> String {
    let p: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{name}/package.json"))).unwrap();
    p["version"].as_str().unwrap_or_default().to_string()
}

/// Every source npm reads, each over the ones below it: the environment, the project's .npmrc, the user's, the
/// global one (its path from `NPM_CONFIG_GLOBALCONFIG`), npm's builtin one (next to the `npm` on PATH).
#[test]
fn the_registry_comes_from_each_npm_config_source_in_npms_precedence() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    for i in 0..5 {
        art.publish(&h, &Package::new(&format!("cfg-pkg-{i}"), "1.0.0"));
    }
    // environment, project, user, global, builtin
    let fronts: Vec<Front> = (0..5).map(|_| Front::start(&art.url)).collect();
    let line = |i: usize| format!("registry={}/\n", fronts[i].url);
    h.write(".npmrc", &line(1));
    std::fs::write(h.root.join("home/.npmrc"), line(2)).unwrap();
    let global = h.root.join("global-npmrc");
    std::fs::write(&global, line(3)).unwrap();
    let global_s = global.display().to_string();
    // npm's builtin config: in npm's directory, found from the `npm` on PATH (a link to its bin/npm-cli.js)
    let fake = h.root.join("fake-node");
    let npm_dir = fake.join("lib/node_modules/npm");
    std::fs::create_dir_all(npm_dir.join("bin")).unwrap();
    std::fs::create_dir_all(fake.join("bin")).unwrap();
    std::fs::write(npm_dir.join("bin/npm-cli.js"), "#!/usr/bin/env node\n").unwrap();
    make_executable(&npm_dir.join("bin/npm-cli.js"));
    std::fs::write(npm_dir.join("npmrc"), line(4)).unwrap();
    symlink(
        "../lib/node_modules/npm/bin/npm-cli.js",
        fake.join("bin/npm"),
    )
    .unwrap();
    let path = std::env::join_paths(std::iter::once(fake.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let path = path.to_string_lossy().to_string();
    let env_url = format!("{}/", fronts[0].url);

    let steps = if cfg!(unix) { 5 } else { 4 };
    for i in 0..steps {
        let pkg = format!("cfg-pkg-{i}");
        let mut extra: Vec<(&str, &str)> =
            vec![("NPM_CONFIG_GLOBALCONFIG", &global_s), ("PATH", &path)];
        if i == 0 {
            extra.push(("NPM_CONFIG_REGISTRY", &env_url));
        }
        if i == 4 {
            extra.retain(|(k, _)| *k != "NPM_CONFIG_GLOBALCONFIG");
        }
        let r = h.run_with(&format!("install {pkg}@1.0.0"), &env(&dead, &extra));
        assert!(r.ok, "step {i}: {}", r.out);
        assert_eq!(installed_version(&h, &pkg), "1.0.0");
        for (j, f) in fronts.iter().enumerate() {
            assert_eq!(
                f.asked(&format!("/{pkg}")),
                i == j,
                "step {i}: front {j} {:?}",
                f.heads()
            );
        }
        // the source used, out of the way of the next one
        match i {
            1 => h.remove(".npmrc"),
            2 => std::fs::remove_file(h.root.join("home/.npmrc")).unwrap(),
            _ => {}
        }
    }
    assert_eq!(dead.connections(), 0, "npm's registry was contacted");
}

/// `${VAR}` in an .npmrc: the token the registry requires, from the environment - with the metadata and the
/// tarballs. Unset, it's never sent as written.
#[test]
fn a_token_from_an_environment_variable_goes_to_its_registry() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &["--require-token", "s3cret-token"]);
    art.publish(&h, &Package::new("tok-dep", "1.0.0"));
    art.publish(
        &h,
        &Package::new("tok-pkg", "1.0.0")
            .manifest(json!({ "dependencies": { "tok-dep": "^1.0.0" } })),
    );
    let front = Front::start(&art.url);
    h.write(
        ".npmrc",
        &format!(
            "registry={}/\n{}:_authToken=${{ART_TOKEN}}\n",
            front.url,
            front.nerf()
        ),
    );
    let unset = h.run_with("install tok-pkg@1.0.0", &env(&dead, &[]));
    assert!(!unset.ok, "{}", unset.out);
    assert!(
        front.heads().iter().all(|r| !r.contains("authorization")),
        "{:?}",
        front.heads()
    );
    let r = h.run_with(
        "install tok-pkg@1.0.0",
        &env(&dead, &[("ART_TOKEN", "s3cret-token")]),
    );
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "tok-pkg"), "1.0.0");
    assert!(
        front.asked("/tok-dep/-/tok-dep-1.0.0.tgz"),
        "{:?}",
        front.heads()
    );
    let sent: Vec<String> = front
        .heads()
        .into_iter()
        .filter(|r| r.contains("authorization"))
        .collect();
    assert!(
        !sent.is_empty()
            && sent
                .iter()
                .all(|r| r.contains("authorization: bearer s3cret-token")),
        "{sent:?}"
    );
    assert!(!r.out.contains("s3cret-token"), "{}", r.out);
    assert_eq!(dead.connections(), 0);
}

/// An Artifactory's older "set me up" lines in the user's .npmrc: `_auth` (base64 user:password) and `always-auth`,
/// unscoped, next to the registry - Basic auth with every request to it.
#[test]
fn unscoped_auth_basic_credentials_go_to_the_registry() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    art.publish(&h, &Package::new("basic-pkg", "1.0.0"));
    let front = Front::start(&art.url);
    // base64("deployer:pa55word")
    let b64 = "ZGVwbG95ZXI6cGE1NXdvcmQ=";
    std::fs::write(
        h.root.join("home/.npmrc"),
        format!(
            "registry = {}/\n_auth = {b64}\nalways-auth = true\nemail = deployer@example.com\n",
            front.url
        ),
    )
    .unwrap();
    let r = h.run_with("install basic-pkg@1.0.0", &env(&dead, &[]));
    assert!(r.ok, "{}", r.out);
    let heads = front.heads();
    assert!(
        !heads.is_empty()
            && heads
                .iter()
                .all(|r| r.contains(&format!("authorization: basic {}", b64.to_lowercase()))),
        "{heads:?}"
    );
    assert_eq!(dead.connections(), 0);
}

/// The same unscoped `_auth` + `always-auth` next to `registry=`, from each source npm reads - the global config
/// (`NPM_CONFIG_GLOBALCONFIG`), the user's, the project's, the environment (`npm_config__auth`) - with a registry
/// that answers 401 to anything without them: metadata and every tarball carry them, and a scope's registry on
/// another host never sees them.
#[test]
fn unscoped_basic_auth_from_every_source_reaches_the_tarballs() {
    // base64("deployer:pa55word")
    let b64 = "ZGVwbG95ZXI6cGE1NXdvcmQ=";
    for source in ["global", "user", "project", "environment"] {
        let h = Helper::new();
        let dead = Dead::start();
        let art = h.extra_npm_registry("art", &[]);
        let other = h.extra_npm_registry("other", &[]);
        // tarballs no other case or run has: the package store is shared (linked from the real ~/.bitx), and GNU tar
        // packs the same files in the same second byte for byte - a stored integrity is never downloaded again
        let nonce = format!(
            "module.exports = '{source} {:?}';\n",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
        );
        art.publish(
            &h,
            &Package::new("ba-dep", "1.0.0").file("index.js", &nonce),
        );
        art.publish(
            &h,
            &Package::new("ba-pkg", "1.0.0")
                .file("index.js", &nonce)
                .manifest(json!({ "dependencies": { "ba-dep": "^1.0.0" } })),
        );
        other.publish(
            &h,
            &Package::new("@other/lib", "1.0.0").file("index.js", &nonce),
        );
        let front = Front::requiring(&art.url, &format!("Basic {b64}"));
        let other_front = Front::start(&other.url);
        let lines = format!(
            "registry={}/\n_auth={b64}\nalways-auth=true\n@other:registry={}/\n",
            front.url, other_front.url
        );
        let global = h.root.join("global-npmrc");
        let (global_s, registry) = (global.display().to_string(), format!("{}/", front.url));
        let other_registry = format!("{}/", other_front.url);
        let mut extra: Vec<(&str, &str)> = Vec::new();
        match source {
            "global" => {
                std::fs::write(&global, &lines).unwrap();
                extra.push(("NPM_CONFIG_GLOBALCONFIG", &global_s));
            }
            "user" => std::fs::write(h.root.join("home/.npmrc"), &lines).unwrap(),
            "project" => h.write(".npmrc", &lines),
            _ => extra.extend([
                ("npm_config_registry", registry.as_str()),
                ("npm_config__auth", b64),
                ("npm_config_always_auth", "true"),
                ("npm_config_@other:registry", other_registry.as_str()),
            ]),
        }
        let r = h.run_with("install ba-pkg@1.0.0 @other/lib@1.0.0", &env(&dead, &extra));
        assert!(r.ok, "{source}: {}", r.out);
        assert_eq!(installed_version(&h, "ba-pkg"), "1.0.0", "{source}");
        assert_eq!(installed_version(&h, "@other/lib"), "1.0.0", "{source}");
        for tgz in ["/ba-pkg/-/ba-pkg-1.0.0.tgz", "/ba-dep/-/ba-dep-1.0.0.tgz"] {
            assert!(front.asked(tgz), "{source}: {tgz} {:?}", front.heads());
        }
        let heads = front.heads();
        assert!(
            heads
                .iter()
                .all(|r| r.contains(&format!("authorization: basic {}", b64.to_lowercase()))),
            "{source}: {heads:?}"
        );
        assert!(
            other_front.asked("/@other/lib/-/lib-1.0.0.tgz"),
            "{source}: {:?}",
            other_front.heads()
        );
        assert!(
            other_front
                .heads()
                .iter()
                .all(|r| !r.contains("authorization")),
            "{source}: {:?}",
            other_front.heads()
        );
        assert!(!r.out.contains(b64), "{source}: {}", r.out);
        assert_eq!(dead.connections(), 0, "{source}");
    }
}

/// A scope's registry (and its token) next to the default one, each from a different source: each package from its
/// registry, the scope's token to the scope's registry only.
#[test]
fn a_scoped_registry_and_its_token() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    let corp = h.extra_npm_registry("corp", &["--require-token", "corp-token"]);
    art.publish(&h, &Package::new("plain-lib", "1.0.0"));
    corp.publish(&h, &Package::new("@corp/lib", "2.0.0"));
    let (art_front, corp_front) = (Front::start(&art.url), Front::start(&corp.url));
    h.write(
        ".npmrc",
        &format!(
            "@corp:registry={}/\n{}:_authToken=corp-token\n",
            corp_front.url,
            corp_front.nerf()
        ),
    );
    let art_url = format!("{}/", art_front.url);
    let r = h.run_with(
        "install @corp/lib@2.0.0 plain-lib@1.0.0",
        &env(&dead, &[("npm_config_registry", &art_url)]),
    );
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@corp/lib"), "2.0.0");
    assert_eq!(installed_version(&h, "plain-lib"), "1.0.0");
    assert!(
        corp_front.asked("/@corp/lib/-/lib-2.0.0.tgz"),
        "{:?}",
        corp_front.heads()
    );
    assert!(
        art_front.asked("/plain-lib") && !art_front.asked("corp"),
        "{:?}",
        art_front.heads()
    );
    assert!(art_front.heads().iter().all(|r| !r.contains("corp-token")));
    assert_eq!(dead.connections(), 0);
}

/// A pnpm-lock.yaml whose resolutions record npm's tarball URLs (written behind npm, or by a tool that records
/// them), installed on a machine whose npm config names another registry: every tarball from that registry - npm's
/// is never contacted. The lockfiles bitx writes name no registry.
#[test]
fn a_lockfile_recorded_with_npms_urls_installs_from_the_configured_registry() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    art.publish(&h, &Package::new("lock-dep", "1.0.0"));
    art.publish(
        &h,
        &Package::new("lock-pkg", "1.0.0")
            .manifest(json!({ "dependencies": { "lock-dep": "^1.0.0" } })),
    );
    art.publish_default_env_types(&h);
    let front = Front::start(&art.url);
    let jsonc = h.read("workspace.jsonc");
    assert!(jsonc.contains(DR), "{jsonc}");
    h.write(
        "workspace.jsonc",
        &jsonc.replacen(DR, &format!("{DR}\n    \"lockfile\": \"pnpm\","), 1),
    );
    h.write(".npmrc", &format!("registry={}/\n", front.url));
    h.write(
        "comp1/index.js",
        "const p = require('lock-pkg');\nmodule.exports = () => p;\n",
    );
    h.bit("add comp1");
    let r = h.run_with("install lock-pkg@1.0.0", &env(&dead, &[]));
    assert!(r.ok, "{}", r.out);
    assert!(h.path("pnpm-lock.yaml").exists(), "{}", r.out);
    let lock = h.read("pnpm-lock.yaml");
    assert!(
        lock.contains("lock-dep@1.0.0")
            && !lock.contains("127.0.0.1")
            && !lock.contains("tarball:"),
        "{lock}"
    );
    assert!(!h.read("bit.lock").contains("127.0.0.1"));

    // npm's tarball URLs in every resolution (npm's registry here: the server that cuts connections)
    let mut current = String::new();
    let rewritten: Vec<String> = lock
        .lines()
        .map(|l| {
            if l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(':') {
                current = l.trim().trim_end_matches(':').trim_matches('\'').to_string();
            }
            match l.strip_prefix("    resolution: {integrity: ").and_then(|r| r.strip_suffix('}')) {
                Some(integrity) => {
                    let (name, ver) = current.rsplit_once('@').unwrap();
                    format!("    resolution: {{integrity: {integrity}, tarball: {}/{name}/-/{name}-{ver}.tgz}}", dead.url)
                }
                None => l.to_string(),
            }
        })
        .collect();
    let rewritten = rewritten.join("\n") + "\n";
    assert!(
        rewritten.contains(&format!(
            "tarball: {}/lock-dep/-/lock-dep-1.0.0.tgz",
            dead.url
        )),
        "{rewritten}"
    );
    h.write("pnpm-lock.yaml", &rewritten);
    // bit.lock without its packages: the versions come from pnpm-lock.yaml; a fresh machine: empty store and node_modules
    let src = h.read("bit.lock");
    let (header, body) = src.split_once('\n').unwrap();
    let mut bit_lock: Value = serde_json::from_str(body).unwrap();
    bit_lock.as_object_mut().unwrap().remove("packages");
    h.write(
        "bit.lock",
        &format!(
            "{header}\n{}",
            serde_json::to_string_pretty(&bit_lock).unwrap()
        ),
    );
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store").display().to_string();
    let r = h.run_with("install --frozen", &env(&dead, &[("BITX_STORE", &store)]));
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "lock-pkg"), "1.0.0");
    assert!(
        front.asked("/lock-dep/-/lock-dep-1.0.0.tgz"),
        "{:?}",
        front.heads()
    );
    assert_eq!(dead.connections(), 0, "npm's registry was contacted");
}

/// pnpm's `network-concurrency` in an .npmrc: never more requests at once; without it, more (16 tarballs at once).
#[test]
fn network_concurrency_is_honored() {
    let run = |setting: Option<&str>| -> usize {
        let h = Helper::new();
        let dead = Dead::start();
        let art = h.extra_npm_registry("art", &[]);
        let mut deps = serde_json::Map::new();
        for i in 0..10 {
            art.publish(&h, &Package::new(&format!("conc-{i}"), "1.0.0"));
            deps.insert(format!("conc-{i}"), json!("1.0.0"));
        }
        art.publish(
            &h,
            &Package::new("conc-root", "1.0.0").manifest(json!({ "dependencies": deps })),
        );
        let front = Front::with_delay(&art.url, Duration::from_millis(250));
        h.write(
            ".npmrc",
            &format!("registry={}/\n{}", front.url, setting.unwrap_or("")),
        );
        let r = h.run_with("install conc-root@1.0.0", &env(&dead, &[]));
        assert!(r.ok, "{}", r.out);
        front.max_in_flight()
    };
    let limited = run(Some("network-concurrency=2\n"));
    assert!((1..=2).contains(&limited), "{limited} requests at once");
    let default = run(None);
    assert!(default > 2, "{default} requests at once by default");
}

/// Every download cut off at npm's registry (a network that blocks it; no npm config found): one message naming the
/// host, the package count and the registry bitx used with its source - not a line per package - after a second,
/// slower pass, in bounded time.
#[test]
fn connections_cut_at_one_host_are_reported_once() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    for n in ["cut-b", "cut-c", "cut-d"] {
        art.publish(&h, &Package::new(n, "1.0.0"));
    }
    art.publish(
        &h,
        &Package::new("cut-a", "1.0.0").manifest(
            json!({ "dependencies": { "cut-b": "1.0.0", "cut-c": "1.0.0", "cut-d": "1.0.0" } }),
        ),
    );
    let front = Front::start(&art.url);
    let art_url = format!("{}/", front.url);
    let r = h.run_with(
        "install cut-a@1.0.0",
        &env(&dead, &[("NPM_CONFIG_REGISTRY", &art_url)]),
    );
    assert!(r.ok, "{}", r.out);
    // the same workspace where npm's config isn't there: bit.lock's packages from npm's registry, which cuts them
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store").display().to_string();
    let started = std::time::Instant::now();
    let r = h.run_with("install", &env(&dead, &[("BITX_STORE", &store)]));
    assert!(!r.ok, "{}", r.out);
    let host = dead.url.trim_start_matches("http://");
    assert!(
        r.out.contains(&format!(
            "couldn't reach {host} (4 packages): connections are being cut"
        )),
        "{}",
        r.out
    );
    assert!(
        r.out.contains(&format!(
            "bitx uses: registry {}/ (from npm's default)",
            dead.url
        )),
        "{}",
        r.out
    );
    assert!(r.out.contains("first error: "), "{}", r.out);
    assert!(
        r.out.lines().filter(|l| l.contains("@1.0.0: http")).count() <= 1,
        "a line per package:\n{}",
        r.out
    );
    // the first pass and a second, slower one
    assert!(dead.connections() >= 8, "{}", dead.connections());
    assert!(
        started.elapsed() < Duration::from_secs(90),
        "{:?}",
        started.elapsed()
    );
}

/// A proxy from the environment (`HTTPS_PROXY`, which npm uses for every registry URL) and from an .npmrc
/// (`https-proxy`): requests go through it (a loopback CONNECT proxy); `noproxy` exempts a host.
#[test]
fn proxies_from_the_environment_and_npm_config() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    for n in ["proxy-a", "proxy-b", "proxy-c"] {
        art.publish(&h, &Package::new(n, "1.0.0"));
    }
    let art_host = art
        .url
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    h.write(".npmrc", &format!("registry={}/\n", art.url));
    let env_proxy = Proxy::start();
    let r = h.run_with(
        "install proxy-a@1.0.0",
        &env(&dead, &[("HTTPS_PROXY", &env_proxy.url)]),
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        env_proxy
            .seen()
            .iter()
            .any(|l| l == &format!("CONNECT {art_host} HTTP/1.1")),
        "{:?}",
        env_proxy.seen()
    );

    let npmrc_proxy = Proxy::start();
    h.write(
        ".npmrc",
        &format!("registry={}/\nhttps-proxy={}\n", art.url, npmrc_proxy.url),
    );
    let unused = Proxy::start();
    let r = h.run_with(
        "install proxy-b@1.0.0",
        &env(&dead, &[("HTTPS_PROXY", &unused.url)]),
    );
    assert!(r.ok, "{}", r.out);
    // (the environment's proxy still serves bitx's other requests - the advisory lookup - not the registry's)
    let to_registry = |p: &Proxy| {
        p.seen()
            .into_iter()
            .filter(|l| l.contains(&art_host))
            .count()
    };
    assert!(
        to_registry(&npmrc_proxy) > 0 && to_registry(&unused) == 0,
        "{:?} / {:?}",
        npmrc_proxy.seen(),
        unused.seen()
    );

    let before = to_registry(&npmrc_proxy);
    h.write(
        ".npmrc",
        &format!(
            "registry={}/\nhttps-proxy={}\nnoproxy=127.0.0.1\n",
            art.url, npmrc_proxy.url
        ),
    );
    let r = h.run_with("install proxy-c@1.0.0", &env(&dead, &[]));
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        to_registry(&npmrc_proxy),
        before,
        "{:?}",
        npmrc_proxy.seen()
    );
    assert_eq!(dead.connections(), 0);
}

/// A registry whose certificate a private CA signed: refused as untrusted, trusted with npm's `cafile` (added to
/// the system's CAs) or `NODE_EXTRA_CA_CERTS`, and taken unverified with `strict-ssl=false`.
#[test]
fn a_private_ca_from_cafile() {
    let h = Helper::new();
    let dead = Dead::start();
    let art = h.extra_npm_registry("art", &[]);
    for n in ["tls-a", "tls-b", "tls-c"] {
        art.publish(&h, &Package::new(n, "1.0.0"));
    }
    let Some(tls) = TlsFront::start(&h.root.join("tls"), &art.url) else {
        eprintln!("skipped: openssl isn't available to make the certificates");
        return;
    };
    h.write(".npmrc", &format!("registry={}/\n", tls.url));
    let r = h.run_with("install tls-a@1.0.0", &env(&dead, &[]));
    assert!(!r.ok, "{}", r.out);
    h.write(
        ".npmrc",
        &format!("registry={}/\ncafile={}\n", tls.url, tls.ca.display()),
    );
    let r = h.run_with("install tls-a@1.0.0", &env(&dead, &[]));
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "tls-a"), "1.0.0");
    h.write(".npmrc", &format!("registry={}/\n", tls.url));
    let ca = tls.ca.display().to_string();
    let r = h.run_with(
        "install tls-b@1.0.0",
        &env(&dead, &[("NODE_EXTRA_CA_CERTS", &ca)]),
    );
    assert!(r.ok, "{}", r.out);
    h.write(
        ".npmrc",
        &format!("registry={}/\nstrict-ssl=false\n", tls.url),
    );
    let r = h.run_with("install tls-c@1.0.0", &env(&dead, &[]));
    assert!(r.ok, "{}", r.out);
    assert_eq!(dead.connections(), 0);
}

/// `bitx doctor` names the registry installs use and where it's set, and the credentials' kind - never them.
#[test]
fn doctor_shows_the_registry_and_its_source() {
    let h = Helper::new();
    h.write(".npmrc", "registry=https://art.example.com/artifactory/api/npm/npm-virtual/\n//art.example.com/artifactory/api/npm/npm-virtual/:_authToken=${DOCTOR_TOKEN}\n");
    let r = h.run_with(
        "doctor \"check npm registry config\" --json",
        &[("DOCTOR_TOKEN", "doctor-secret")],
    );
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    let res = &v["examineResult"];
    assert_eq!(res["bareResult"]["valid"], true, "{res}");
    assert_eq!(
        res["bareResult"]["data"]["registry"],
        "https://art.example.com/artifactory/api/npm/npm-virtual/"
    );
    assert!(
        res["bareResult"]["data"]["source"]
            .as_str()
            .unwrap()
            .starts_with("project config"),
        "{res}"
    );
    assert!(
        res.to_string().contains("sends Bearer credentials") && !r.out.contains("doctor-secret"),
        "{res}"
    );
    // the variable unset: the diagnosis fails, naming it
    let r = h.run_with("doctor \"check npm registry config\" --json", &[]);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    assert_eq!(
        v["examineResult"]["bareResult"]["valid"], false,
        "{}",
        r.out
    );
    assert!(
        v["examineResult"]["formattedSymptoms"]
            .as_str()
            .unwrap()
            .contains("${DOCTOR_TOKEN}"),
        "{}",
        r.out
    );
}

// ---------------------------------------------------------------- loopback servers

/// A server on a free 127.0.0.1 port in front of a registry: it records each request's head (lowercased) and
/// forwards it there - optionally holding each answer for a while, counting the requests in flight.
struct Front {
    /// the registry's URL through the front (the registry's path)
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    max: Arc<AtomicUsize>,
}

impl Front {
    fn start(upstream: &str) -> Self {
        Self::start_with(upstream, None, None)
    }

    fn with_delay(upstream: &str, delay: Duration) -> Self {
        Self::start_with(upstream, Some(delay), None)
    }

    /// A registry that requires `authorization` (the header's value, as an Artifactory requiring Basic auth does):
    /// a request without it gets 401 and isn't forwarded.
    fn requiring(upstream: &str, authorization: &str) -> Self {
        Self::start_with(
            upstream,
            None,
            Some(format!("authorization: {}", authorization.to_lowercase())),
        )
    }

    fn start_with(upstream: &str, delay: Option<Duration>, required: Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let rest = upstream.strip_prefix("http://").unwrap();
        let (host, path) = rest
            .split_once('/')
            .map(|(h, p)| (h.to_string(), format!("/{p}")))
            .unwrap_or((rest.to_string(), String::new()));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (max, now) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (recorded, max2) = (seen.clone(), max.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (seen, host, max, now, required) = (
                    recorded.clone(),
                    host.clone(),
                    max2.clone(),
                    now.clone(),
                    required.clone(),
                );
                std::thread::spawn(move || {
                    let mut client = client;
                    while let Some((head, body)) = read_request(&mut client) {
                        let lower = head.to_lowercase();
                        seen.lock().unwrap().push(lower.clone());
                        if required
                            .as_ref()
                            .is_some_and(|r| !lower.lines().any(|l| l.trim() == r))
                        {
                            let denied = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"art\"\r\nContent-Length: 0\r\n\r\n";
                            if client.write_all(denied.as_bytes()).is_err() {
                                return;
                            }
                            continue;
                        }
                        let n = now.fetch_add(1, Ordering::SeqCst) + 1;
                        max.fetch_max(n, Ordering::SeqCst);
                        if let Some(d) = delay {
                            std::thread::sleep(d);
                        }
                        let answer = forward(&host, &head, &body);
                        now.fetch_sub(1, Ordering::SeqCst);
                        if answer.is_empty() || client.write_all(&answer).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Front {
            url: format!("http://127.0.0.1:{port}{path}"),
            seen,
            max,
        }
    }

    /// `//127.0.0.1:<port>/<path>/`: the key npm's config names the registry's credentials by
    fn nerf(&self) -> String {
        format!("{}/", self.url.trim_start_matches("http:"))
    }

    fn heads(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    /// Some request's line has `part` (lowercase).
    fn asked(&self, part: &str) -> bool {
        let part = part.to_lowercase();
        self.heads()
            .iter()
            .any(|h| h.lines().next().is_some_and(|l| l.contains(&part)))
    }

    fn max_in_flight(&self) -> usize {
        self.max.load(Ordering::SeqCst)
    }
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

/// npm's registry on a network that blocks it: every connection accepted and cut at once, counted.
struct Dead {
    url: String,
    count: Arc<AtomicUsize>,
}

impl Dead {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                c.fetch_add(1, Ordering::SeqCst);
                let _ = client.shutdown(std::net::Shutdown::Both);
            }
        });
        Dead {
            url: format!("http://127.0.0.1:{port}"),
            count,
        }
    }

    fn connections(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

/// A loopback HTTP proxy: `CONNECT host:port` tunnels, each request line recorded.
struct Proxy {
    url: String,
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
                    let line = head.lines().next().unwrap_or("").to_string();
                    s.lock().unwrap().push(line.clone());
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
            seen,
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// An HTTPS front for a registry, its certificate (for 127.0.0.1) signed by a CA of its own: `ca` is the CA's
/// certificate. None without openssl to make them.
struct TlsFront {
    url: String,
    ca: PathBuf,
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
                "/CN=bitx-e2e-ca",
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
        let rest = upstream.strip_prefix("http://").unwrap();
        let (host, path) = rest
            .split_once('/')
            .map(|(h, p)| (h.to_string(), format!("/{p}")))
            .unwrap_or((rest.to_string(), String::new()));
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
            url: format!("https://127.0.0.1:{port}{path}"),
            ca: dir.join("ca.pem"),
        })
    }
}
