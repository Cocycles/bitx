//! Install against the registries: a package no registry has fails the install (it was once reported as installed:
//! the download step overwrote the resolve's failures), and Bit's registry as the default (legacy's
//! `installFromBitDevRegistry`, default true: an unset or npm default registry is replaced with bit.cloud's, which
//! proxies npm), a custom default registry and an .npmrc's scope routes left as configured.
//!
//! Offline: npm and bit.cloud's registry are `bitx scope serve` npm registries on 127.0.0.1 (`BITX_NPM_REGISTRY_URL`,
//! `BITX_BIT_REGISTRY_URL`), bit.cloud's requiring the user's token (`--require-token`) as it does for a private
//! scope's packages. Each sits behind a `Front` that records the requests it gets, to assert who was asked what;
//! bit.cloud's front proxies npm for what its registry doesn't hold, as bit.cloud's does (marking what it forwards,
//! without the token).

use crate::common;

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

/// The default case: Bit's registry is the default (legacy's `installFromBitDevRegistry`), serving a Bit component's
/// package (its own) and an npm package (proxied from npm) alike. bitx never asks npm itself; the token goes to
/// Bit's registry only (its proxying to npm sends none).
#[test]
fn the_default_installs_bit_and_npm_packages_through_bit_registry() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    let r = c.install(&h, "install @acme/design.button@1.0.0 plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.0.0");
    assert_eq!(installed_version(&h, "plain-pkg"), "1.0.0");
    for part in ["/@acme%2fdesign.button", "/@acme%2fdesign.theme", "/plain-pkg", "/plain-pkg/-/plain-pkg-1.0.0.tgz", "design.button-1.0.0.tgz"] {
        assert!(c.bit_front.asked(part), "{part}: {:?}", c.bit_front.heads());
    }
    assert!(c.bit_front.heads().iter().all(|r| r.contains(&format!("authorization: bearer {TOKEN}"))), "{:?}", c.bit_front.heads());
    let npm = c.npm_front.heads();
    assert!(!npm.is_empty() && npm.iter().all(|r| r.contains(PROXIED) && !r.contains(TOKEN)), "bitx asked npm itself: {npm:?}");
}

/// Without a bit.cloud login, Bit's registry is still the default and serves npm's packages anonymously: no
/// credentials sent.
#[test]
fn the_default_works_anonymously() {
    let h = Helper::new();
    let c = Cloud::anonymous(&h);
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    let r = c.install(&h, "install plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "plain-pkg"), "1.0.0");
    assert!(c.bit_front.asked("/plain-pkg/-/plain-pkg-1.0.0.tgz"), "{:?}", c.bit_front.heads());
    assert!(c.bit_front.heads().iter().all(|r| !r.contains("authorization:")), "{:?}", c.bit_front.heads());
}

/// bit.cloud's registry answers 404 for a private package asked for without a token: an install that got one with no
/// token sent says it's not logged in, and how to log in. With the token sent, a 404 is only a 404.
#[test]
fn a_bit_registry_404_without_a_token_says_not_logged_in() {
    let hint = "not logged in to bit.cloud: its private packages answer 404 - run \"bitx login\", or set BIT_CLOUD_TOKEN";
    let h = Helper::new();
    let c = Cloud::anonymous(&h);
    let r = c.install(&h, "install @acme/design.private@1.0.0");
    assert!(!r.ok && r.out.contains("HTTP 404"), "{}", r.out);
    assert!(r.out.contains(hint), "{}", r.out);
    assert_eq!(r.out.matches(hint).count(), 1, "{}", r.out);

    let h = Helper::new();
    let c = Cloud::new(&h);
    let r = c.install(&h, "install @acme/design.private@1.0.0");
    assert!(!r.ok && r.out.contains("HTTP 404"), "{}", r.out);
    assert!(!r.out.contains("not logged in"), "{}", r.out);
}

/// bitx imports the legacy CLI's config once; a legacy login after that (bitx's own config has no token, nor the
/// environment) is still bitx's token: read from the legacy CLI's config on every use, its file left as it was.
#[test]
fn the_legacy_clis_login_is_the_token_while_bitx_has_none() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    // bitx's and the legacy CLI's global directories under the case's home (no BIT_GLOBALS_DIR: that's one for both)
    let base = if cfg!(windows) { h.root.join("home/AppData/Local") } else { h.root.join("home/Library/Caches") };
    std::fs::create_dir_all(base.join("Bitx/config")).unwrap();
    std::fs::write(base.join("Bitx/config/config.json"), json!({ "user.name": "someone" }).to_string()).unwrap();
    std::fs::create_dir_all(base.join("Bit/config")).unwrap();
    let legacy = json!({ "user.token": TOKEN }).to_string();
    std::fs::write(base.join("Bit/config/config.json"), &legacy).unwrap();
    let mut cmd = h.command("install @acme/design.button@1.0.0");
    cmd.envs([("BITX_NPM_REGISTRY_URL", c.npm_front.url.as_str()), ("BITX_BIT_REGISTRY_URL", c.bit_front.url.as_str()), ("BITX_BIT_CLOUD", "off"), ("BITX_MIN_RELEASE_AGE", "0"), ("BITX_NO_KEYCHAIN", "1")])
        .env_remove("BIT_GLOBALS_DIR")
        .env_remove("BIT_CONFIG_USER_TOKEN");
    let out = cmd.output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{text}");
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.0.0");
    let bit = c.bit_front.heads();
    assert!(!bit.is_empty() && bit.iter().all(|r| r.contains(&format!("authorization: bearer {TOKEN}"))), "{bit:?}");
    assert_eq!(std::fs::read_to_string(base.join("Bit/config/config.json")).unwrap(), legacy, "the legacy CLI's config was written");
    let own: Value = serde_json::from_str(&std::fs::read_to_string(base.join("Bitx/config/config.json")).unwrap()).unwrap();
    assert!(own.get("user.token").is_none(), "the legacy token was copied into bitx's config: {own}");
}

/// npm's registry set explicitly (`registry=https://registry.npmjs.org/` in an .npmrc) is replaced too, as legacy does.
#[test]
fn npms_registry_set_in_an_npmrc_is_replaced_too() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    h.write(".npmrc", "registry=https://registry.npmjs.org/\n");
    let r = c.install(&h, "install plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(c.bit_front.asked("/plain-pkg"), "{:?}", c.bit_front.heads());
}

/// A custom default registry (an Artifactory) is never replaced: every package from it, Bit's registry and npm not
/// asked, and no bit.cloud token sent to it.
#[test]
fn a_custom_default_registry_is_left_alone() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let art = h.extra_npm_registry("artifactory", &[]);
    art.publish(&h, &Package::new("plain-pkg", "2.0.0"));
    art.publish(&h, &Package::new("@acme/design.button", "3.0.0"));
    let art_front = Front::start(Some(&art.url));
    h.write(".npmrc", &format!("registry={}/\n", art_front.url));
    let r = c.install(&h, "install plain-pkg @acme/design.button");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "plain-pkg"), "2.0.0");
    assert_eq!(installed_version(&h, "@acme/design.button"), "3.0.0");
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
    assert!(c.npm_front.heads().is_empty(), "{:?}", c.npm_front.heads());
    assert!(art_front.heads().iter().all(|r| !r.contains(TOKEN)), "{:?}", art_front.heads());
}

/// `installFromBitDevRegistry: false`: npm's registry directly - npm's package from it, a package only Bit's
/// registry has not found; Bit's registry never asked.
#[test]
fn install_from_bit_dev_registry_false_installs_from_npm() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    let jsonc = h.read("workspace.jsonc");
    assert!(jsonc.contains(dr), "{jsonc}");
    h.write("workspace.jsonc", &jsonc.replacen(dr, &format!("{dr}\n    \"installFromBitDevRegistry\": false,"), 1));
    let r = c.install(&h, "install @acme/design.button@1.0.0");
    assert!(!r.ok && r.out.contains("404"), "{}", r.out);
    let r = c.install(&h, "install plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert!(c.npm_front.asked("/plain-pkg/-/plain-pkg-1.0.0.tgz"), "{:?}", c.npm_front.heads());
    assert!(c.npm_front.heads().iter().all(|r| !r.contains(PROXIED) && !r.contains(TOKEN)), "{:?}", c.npm_front.heads());
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
}

/// A scope an .npmrc routes to a registry of its own wins over Bit's default registry.
#[test]
fn an_npmrc_routed_scope_wins_over_bit_registry() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let acme = h.extra_npm_registry("acme-registry", &[]);
    acme.publish(&h, &Package::new("@acme/design.button", "2.0.0"));
    let acme_front = Front::start(Some(&acme.url));
    h.write(".npmrc", &format!("@acme:registry={}/\n", acme_front.url));
    let r = c.install(&h, "install @acme/design.button");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "2.0.0");
    assert!(c.bit_front.heads().is_empty(), "{:?}", c.bit_front.heads());
    assert!(c.npm_front.heads().is_empty(), "{:?}", c.npm_front.heads());
    assert!(acme_front.heads().iter().all(|r| !r.contains(TOKEN)), "the bit.cloud token went to the scope's registry: {:?}", acme_front.heads());
}

/// The token goes to Bit's registry only: not to npm, nor to a scope's own registry.
#[test]
fn the_bit_token_goes_to_bit_registry_only() {
    let h = Helper::new();
    let c = Cloud::new(&h);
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

/// A version only Bit's registry has (npm's latest is older): it installs without an .npmrc, its tarball from Bit's
/// registry with the user's token; a later install from bit.lock on a fresh machine (bit.lock records the version,
/// not the registry) gets it the same way.
#[test]
fn a_version_only_bit_cloud_has_installs_without_an_npmrc() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("@acme/design.gap-tokens", "1.0.0"));
    c.bit.publish(&h, &Package::new("@acme/design.button", "1.1.1").manifest(json!({ "dependencies": { "@acme/design.gap-tokens": "^1.0.0" } })));
    let r = c.install(&h, "install @acme/design.button@1.1.1");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.1.1");
    assert!(c.bit_front.asked("/@acme/design.button/-/design.button-1.1.1.tgz"), "{:?}", c.bit_front.heads());
    // (the dependency npm has, through Bit's registry)
    assert!(c.bit_front.asked("design.gap-tokens-1.0.0.tgz"), "{:?}", c.bit_front.heads());

    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store");
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store.display().to_string())]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.1.1");
}

/// A bit.lock whose integrity is npm's tarball where Bit's registry serves its own repack of the same version (a
/// package published to both; bit.lock written by an install from npm directly): the tarball comes from npm, whose
/// integrity bit.lock records, and the install succeeds without `--accept-registry-integrity`.
#[test]
fn npms_tarball_recorded_in_bit_lock_comes_from_npm() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("@acme/repacked", "1.0.0").file("index.js", "module.exports = 'npm';\n"));
    c.bit.publish(&h, &Package::new("@acme/repacked", "1.0.0").file("index.js", "module.exports = 'bit';\n"));
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    let jsonc = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &jsonc.replacen(dr, &format!("{dr}\n    \"installFromBitDevRegistry\": false,"), 1));
    let r = c.install(&h, "install @acme/repacked@1.0.0");
    assert!(r.ok, "{}", r.out);
    // the default again, on a fresh machine
    let off = "\n    \"installFromBitDevRegistry\": false,";
    h.write("workspace.jsonc", &h.read("workspace.jsonc").replacen(off, "", 1));
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store");
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store.display().to_string())]);
    assert!(r.ok, "{}", r.out);
    assert!(h.read("node_modules/@acme/repacked/index.js").contains("'npm'"));
    assert!(c.bit_front.asked("repacked-1.0.0.tgz"), "{:?}", c.bit_front.heads());
}

/// Bit's default registry unreachable (a network that blocks it): one message naming it as Bit's default, proxying
/// npm, and how to install from npm directly.
#[test]
fn an_unreachable_bit_registry_is_reported_as_the_default() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.npm.publish(&h, &Package::new("plain-pkg", "1.0.0"));
    let r = c.install(&h, "install @acme/design.button@1.0.0 plain-pkg@1.0.0");
    assert!(r.ok, "{}", r.out);
    // bit.lock's packages, on a fresh machine whose network cuts connections to Bit's registry
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_url = format!("http://{}", dead.local_addr().unwrap());
    std::thread::spawn(move || {
        for client in dead.incoming().flatten() {
            let _ = client.shutdown(std::net::Shutdown::Both);
        }
    });
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let store = h.root.join("fresh-store").display().to_string();
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store), ("BITX_BIT_REGISTRY_URL", &dead_url)]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("bitx uses: registry {dead_url}/ (from bit.cloud's registry: Bit's default, proxying npm)")), "{}", r.out);
    assert!(r.out.contains("\"installFromBitDevRegistry\": false"), "{}", r.out);
}

/// bit.cloud's registry answers HTTP 400 for the tarball of a private package the token can't read, and 404 for its
/// metadata: bit.lock's version of it is left out of the install and listed, as a version the registry doesn't have
/// (a 404) is, and the rest installs. A 400 for a package whose metadata bit.cloud serves is no such answer: the
/// install fails, nothing changed.
#[test]
fn a_bit_registry_400_for_a_private_package_leaves_it_out() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    c.bit.publish(&h, &Package::new("@acme/design.private", "1.0.0"));
    let r = c.install(&h, "install @acme/design.button@1.0.0 @acme/design.private@1.0.0");
    assert!(r.ok, "{}", r.out);
    let lock = h.read("bit.lock");
    assert!(lock.contains("@acme/design.private"), "{lock}");
    // a fresh machine (no node_modules, an empty store), the token no longer reads the package
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let private = Front::private(&c.bit.url, &c.npm_front.url, "design.private", true);
    let store = h.root.join("fresh-store").display().to_string();
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store), ("BITX_BIT_REGISTRY_URL", &private.url)]);
    assert!(r.ok, "{}", r.out);
    // (asked once, not retried: its metadata answered 404 - and the install's later steps that want it reuse that
    // answer, still a package not there for this install, rather than asking again or failing on its 400)
    assert_eq!(private.times_asked("design.private-1.0.0.tgz"), 1, "{:?}", private.heads());
    assert!(!private.retried("design.private", "design.private-1.0.0.tgz"), "{:?}", private.heads());
    assert!(r.out.contains("@acme/design.private@1.0.0") && r.out.contains("HTTP 400"), "{}", r.out);
    assert!(r.out.contains("couldn't resolve"), "{}", r.out);
    assert_eq!(installed_version(&h, "@acme/design.button"), "1.0.0");
    assert!(!h.path("node_modules/@acme/design.private").exists());

    // bit.cloud serving the package's metadata but answering 400 for its tarball: not a private package - it fails
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let odd = Front::private(&c.bit.url, &c.npm_front.url, "design.private", false);
    let store = h.root.join("fresh-store-2").display().to_string();
    let r = c.install_with(&h, "install", &[("BITX_STORE", &store), ("BITX_BIT_REGISTRY_URL", &odd.url)]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("HTTP 400"), "{}", r.out);
    // (its metadata served: the 400 gets a 400's retries)
    assert!(odd.retried("design.private", "design.private-1.0.0.tgz"), "the 400 wasn't retried: {:?}", odd.heads());
}

/// `bitx doctor` names Bit's registry as the default and that it gets the bit.cloud token (never the token itself).
#[test]
fn doctor_names_bit_registry_as_the_default() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    let r = c.install(&h, "doctor \"check npm registry config\" --json");
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    let data = &v["examineResult"]["bareResult"]["data"];
    assert_eq!(data["source"], "bit.cloud's registry: Bit's default, proxying npm", "{data}");
    assert_eq!(data["registry"].as_str().unwrap(), format!("{}/", c.bit_front.url), "{data}");
    assert_eq!(data["bitDefault"], true, "{data}");
    assert!(data.to_string().contains("sends Bearer credentials") && !r.out.contains(TOKEN), "{data}");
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

/// A package asked for in several ranges at different depths (ansi-styles ^4 by the workspace, ^3 and ^5 by its
/// dependencies): its packument comes from the registry once per install. The first level's ^4 keeps only the versions
/// it allows; the next level's ^3 needs the whole document again, which the install already has - it used to fetch
/// it a second time, and every resolve pass and integrity lookup its own.
#[test]
fn each_packument_is_fetched_once_per_install() {
    let h = Helper::new();
    let c = Cloud::new(&h);
    for v in ["3.2.1", "4.3.0", "5.2.0"] {
        c.npm.publish(&h, &Package::new("ansi-styles", v));
    }
    c.npm.publish(&h, &Package::new("old-chalk", "1.0.0").manifest(json!({ "dependencies": { "ansi-styles": "^3.2.1" } })));
    c.npm.publish(&h, &Package::new("new-chalk", "1.0.0").manifest(json!({ "dependencies": { "ansi-styles": "^5.0.0" } })));
    let r = c.install(&h, "install ansi-styles@^4.0.0 old-chalk@1.0.0 new-chalk@1.0.0");
    assert!(r.ok, "{}", r.out);
    assert_eq!(installed_version(&h, "ansi-styles"), "4.3.0");
    let lock = h.read("bit.lock");
    for v in ["ansi-styles@3.2.1", "ansi-styles@4.3.0", "ansi-styles@5.2.0"] {
        assert!(lock.contains(&format!("\"{v}\"")), "{v} isn't in bit.lock:\n{lock}");
    }
    // (a packument's request line: `GET <registry path>/<name> HTTP/1.1` - its tarballs' are `<name>/-/…`)
    for name in ["ansi-styles", "old-chalk", "new-chalk"] {
        assert_eq!(c.bit_front.times_asked(&format!("/{name} http/")), 1, "{name}'s packument: {:#?}", c.bit_front.heads());
    }
}

// ---------------------------------------------------------------- npm and bit.cloud's registry, local

/// npm (an empty registry: it 404s every `@acme` package) and bit.cloud's registry (requiring `TOKEN`, holding
/// `@acme/design.button@1.0.0`, which depends on `@acme/design.theme`, and proxying npm for the rest), each behind a
/// recording `Front`, and the case's Bit global config with the user's token.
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
        Self::with_token(h, Some(TOKEN))
    }

    /// No bit.cloud login: Bit's registry serves anonymously.
    fn anonymous(h: &Helper) -> Self {
        Self::with_token(h, None)
    }

    fn with_token(h: &Helper, token: Option<&str>) -> Self {
        // a package store of the case's own: the cases publish the same packages, and one already in a shared store
        // would be installed from it, its registry never asked for the tarball these cases check
        let store = h.root.join("home/.bitx/store");
        if store.is_symlink() {
            // (a directory link on Windows: `unlink` removes it as one)
            unlink(&store);
            assert!(std::fs::symlink_metadata(&store).is_err(), "{} stays", store.display());
        }
        let npm = h.extra_npm_registry("npm", &[]);
        let bit = match token {
            Some(t) => h.extra_npm_registry("bit-registry", &["--require-token", t]),
            None => h.extra_npm_registry("bit-registry", &[]),
        };
        bit.publish(h, &Package::new("@acme/design.theme", "1.0.0"));
        bit.publish(h, &Package::new("@acme/design.button", "1.0.0").manifest(json!({ "dependencies": { "@acme/design.theme": "^1.0.0" } })));
        let globals = h.root.join("home/bit-globals");
        std::fs::create_dir_all(globals.join("config")).unwrap();
        let config = match token {
            Some(t) => json!({ "user.token": t }),
            None => json!({}),
        };
        std::fs::write(globals.join("config/config.json"), config.to_string()).unwrap();
        let npm_front = Front::start(Some(&npm.url));
        let bit_front = Front::proxy(&bit.url, &npm_front.url);
        Cloud { npm, npm_front, bit, bit_front, globals: globals.display().to_string() }
    }

    /// `bit <line>` against these registries (bit.cloud itself stays off: only a loopback stand-in answers)
    fn install(&self, h: &Helper, line: &str) -> Run {
        self.install_with(h, line, &[])
    }

    /// [`Cloud::install`] with more environment variables (a later one wins)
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

/// The header bit.cloud's stand-in adds to what it forwards to npm (and npm's front records): a request npm's front
/// gets without it came from bitx itself.
const PROXIED: &str = "x-proxied-by: bit-registry";

/// A server on a free 127.0.0.1 port in front of a registry: it records each request's head (request line and
/// headers, lowercased) and forwards the request there, relaying the answer - or, as bit.cloud's registry does,
/// forwards what the registry 404s to npm (`proxy`) - or, without an upstream, takes the connection and never answers.
struct Front {
    /// the registry's URL through the front (the same path as the registry's)
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

/// Where a front sends requests: its registry, and for what that 404s, the registry it proxies (same path)
#[derive(Clone)]
struct Upstreams {
    first: Option<String>,
    on_404: Option<String>,
    /// requests for a package whose path has this marker answered by the front itself, as bit.cloud's registry answers
    /// for a private package the token can't read: HTTP 400 for its tarball, and 404 for its metadata (`true`) or
    /// the metadata forwarded (`false`)
    deny: Option<(String, bool)>,
}

impl Front {
    fn start(upstream: Option<&str>) -> Self {
        Self::start_with(upstream, None, 0)
    }

    /// bit.cloud's registry ([`Front::proxy`]) answering for the package whose path has `marker` as for a private
    /// package the token can't read: HTTP 400 for its tarball, 404 for its metadata (`metadata_404`; else the metadata
    /// is served).
    fn private(registry: &str, npm: &str, marker: &str, metadata_404: bool) -> Self {
        Self::start_full(Some(registry), Some(npm), 0, Some((marker.to_lowercase(), metadata_404)))
    }

    /// bit.cloud's registry: `registry`'s packages, the rest from `npm` (forwarded without the user's token).
    fn proxy(registry: &str, npm: &str) -> Self {
        Self::start_with(Some(registry), Some(npm), 0)
    }

    /// A front that answers its first `n` requests with HTTP 503 itself, then forwards like any other.
    fn flaky(upstream: &str, n: usize) -> Self {
        Self::start_with(Some(upstream), None, n)
    }

    fn start_with(upstream: Option<&str>, on_404: Option<&str>, fail_first: usize) -> Self {
        Self::start_full(upstream, on_404, fail_first, None)
    }

    fn start_full(upstream: Option<&str>, on_404: Option<&str>, fail_first: usize, deny: Option<(String, bool)>) -> Self {
        let failures_left = Arc::new(std::sync::atomic::AtomicUsize::new(fail_first));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let split = |u: &str| {
            let rest = u.strip_prefix("http://").unwrap();
            rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), String::new()))
        };
        let path = upstream.map(|u| split(u).1).unwrap_or_default();
        let ups = Upstreams { first: upstream.map(|u| split(u).0), on_404: on_404.map(|u| split(u).0), deny };
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = seen.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (seen, ups, failures_left) = (recorded.clone(), ups.clone(), failures_left.clone());
                std::thread::spawn(move || serve_client(client, &ups, &seen, &failures_left));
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

    /// How many requests' lines have `part` (a path, lowercase).
    fn times_asked(&self, part: &str) -> usize {
        let part = part.to_lowercase();
        self.heads().iter().filter(|h| h.lines().next().is_some_and(|l| l.contains(&part))).count()
    }

    /// Whether a request for `path` was retried: asked again with no request for its package (`package`, a path part)
    /// in between - its packument looked up, say.
    fn retried(&self, package: &str, path: &str) -> bool {
        let (package, path) = (package.to_lowercase(), path.to_lowercase());
        let lines: Vec<String> = self.heads().iter().filter_map(|h| h.lines().next().map(str::to_string)).filter(|l| l.contains(&package)).collect();
        lines.windows(2).any(|w| w[0].contains(&path) && w[1].contains(&path))
    }
}

/// One request sent to `upstream` (`host:port`) on a connection of its own, its whole answer.
fn forward(upstream: &str, lines: &[&str], body: &[u8]) -> Option<Vec<u8>> {
    let mut up = TcpStream::connect(upstream).ok()?;
    let mut lines: Vec<&str> = lines.iter().copied().filter(|l| !l.to_lowercase().starts_with("connection:")).collect();
    lines.push("Connection: close");
    up.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes()).ok()?;
    up.write_all(body).ok()?;
    let mut answer = Vec::new();
    let _ = up.read_to_end(&mut answer);
    Some(answer)
}

/// One client connection: its requests, one after another, each forwarded on a connection of its own.
fn serve_client(mut client: TcpStream, ups: &Upstreams, seen: &Mutex<Vec<String>>, failures_left: &std::sync::atomic::AtomicUsize) {
    use std::sync::atomic::Ordering;
    loop {
        let Some((head, body)) = read_request(&mut client) else { return };
        seen.lock().unwrap().push(head.to_lowercase());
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
        let Some(upstream) = ups.first.as_deref() else {
            // never answered (the client gives up)
            std::thread::sleep(std::time::Duration::from_secs(60));
            return;
        };
        let lines: Vec<&str> = head.split("\r\n").collect();
        let request_line = lines.first().map(|l| l.to_lowercase()).unwrap_or_default();
        if let Some((_, metadata_404)) = ups.deny.as_ref().filter(|(m, _)| request_line.contains(m.as_str())) {
            let tarball = request_line.contains("/-/");
            if tarball || *metadata_404 {
                let status = if tarball { "400 Bad Request" } else { "404 Not Found" };
                let _ = client.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes());
                return;
            }
        }
        let Some(mut answer) = forward(upstream, &lines, &body) else { return };
        // (not the registry's: npm's, as bit.cloud's registry proxies it - without the user's token)
        if let Some(npm) = ups.on_404.as_deref().filter(|_| answer.starts_with(b"HTTP/1.1 404")) {
            let mut proxied: Vec<&str> = lines.iter().copied().filter(|l| !l.to_lowercase().starts_with("authorization:")).collect();
            proxied.push(PROXIED);
            match forward(npm, &proxied, &body) {
                Some(a) => answer = a,
                None => return,
            }
        }
        if client.write_all(&answer).is_err() {
            return;
        }
        // (a client that asked for it - the stand-in for bit.cloud's, proxying - gets the connection closed)
        if head.to_lowercase().contains("\r\nconnection: close") {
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
