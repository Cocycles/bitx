//! `"lockfile": "pnpm"` (workspace.jsonc `teambit.dependencies/dependency-resolver`): bitx's installer writes the
//! workspace's resolution as pnpm-lock.yaml too (bit.lock stays the source), in the form legacy Bit's install writes it
//! (root components: legacy's settings and overrides, one importer per component with legacy's manifests, the
//! components injected into each env root), so a legacy `bit install` keeps it as is. It reads it on `--frozen`
//! installs, adopts edits made to it (pnpm, Renovate, a legacy install) on the next install, and leaves a lockfile whose
//! versions it ends with byte for byte. Without the setting, an existing pnpm-lock.yaml gets a warning and nothing is
//! written.
//!
//! Offline: a tiny in-process registry (plain HTTP on 127.0.0.1) serves the packages, the workspace's `.npmrc` points
//! at it.

use crate::common;

use common::*;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

const DR: &str = "teambit.dependencies/dependency-resolver";
const WARNING: &str = "pnpm-lock.yaml isn't updated by bitx: set \"lockfile\": \"pnpm\" in workspace.jsonc to keep it in sync, or delete it";

// ---------------------------------------------------------------- mock registry

struct Pkg {
    name: &'static str,
    version: &'static str,
    extra: Value,
}

fn packages() -> Vec<Pkg> {
    vec![
        Pkg {
            name: "pl-dep-b",
            version: "1.0.0",
            extra: json!({}),
        },
        Pkg {
            name: "pl-dep-b",
            version: "1.1.0",
            extra: json!({}),
        },
        Pkg {
            name: "pl-dep-a",
            version: "1.0.0",
            extra: json!({ "dependencies": { "pl-dep-b": "^1.0.0" } }),
        },
        Pkg {
            name: "@pl/peer-user",
            version: "1.0.0",
            extra: json!({ "peerDependencies": { "pl-dep-b": "^1.0.0" } }),
        },
        Pkg {
            name: "pl-major",
            version: "1.0.0",
            extra: json!({ "bin": { "pl-major": "index.js" } }),
        },
        Pkg {
            name: "pl-major",
            version: "2.0.0",
            extra: json!({ "bin": { "pl-major": "index.js" } }),
        },
        Pkg {
            name: "pl-peer-host",
            version: "1.0.0",
            extra: json!({}),
        },
        Pkg {
            name: "pl-peer-host",
            version: "2.0.0",
            extra: json!({}),
        },
        Pkg {
            name: "pl-peer-user",
            version: "1.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": "^1.0.0" } }),
        },
        Pkg {
            name: "pl-peer-user",
            version: "2.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": "^2.0.0" } }),
        },
        Pkg {
            name: "@pl/peer-user-s",
            version: "1.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": "^1.0.0" } }),
        },
        Pkg {
            name: "@pl/peer-user-s",
            version: "2.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": "^2.0.0" } }),
        },
        Pkg {
            name: "@pl/peer-any-s",
            version: "1.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": ">=1.0.0" } }),
        },
        Pkg {
            name: "pl-peer-any",
            version: "1.0.0",
            extra: json!({ "peerDependencies": { "pl-peer-host": ">=1.0.0" } }),
        },
        // the default env's forced dev packages, which every component here (no env configured) asks for
        Pkg {
            name: DEFAULT_ENV_TYPES[0].0,
            version: DEFAULT_ENV_TYPES[0].1,
            extra: json!({ "types": "index.d.ts" }),
        },
        Pkg {
            name: DEFAULT_ENV_TYPES[1].0,
            version: DEFAULT_ENV_TYPES[1].1,
            extra: json!({ "types": "index.d.ts" }),
        },
    ]
}

/// The registry's URL, and each `name@version`'s integrity. Tarballs are packed with `tar`, digests by `openssl`.
fn mock_registry(h: &Helper) -> (String, HashMap<String, String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let dir = h.root.join("registry");
    let mut versions: HashMap<&str, serde_json::Map<String, Value>> = HashMap::new();
    let mut tarballs = HashMap::new();
    let mut integrities = HashMap::new();
    for p in packages() {
        let flat = format!(
            "{}-{}",
            p.name.replace('/', "-").replace('@', ""),
            p.version
        );
        let src = dir.join(&flat).join("package");
        fs::create_dir_all(&src).unwrap();
        let mut manifest = json!({ "name": p.name, "version": p.version, "main": "index.js" });
        for (k, v) in p.extra.as_object().unwrap() {
            manifest[k] = v.clone();
        }
        fs::write(
            src.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            src.join("index.js"),
            format!("module.exports = '{}';\n", p.version),
        )
        .unwrap();
        if p.name.starts_with("@types/") {
            fs::write(src.join("index.d.ts"), "export {};\n").unwrap();
        }
        let tgz = dir.join(format!("{flat}.tgz"));
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&tgz)
            .arg("-C")
            .arg(dir.join(&flat))
            .arg("package")
            .status()
            .unwrap()
            .success());
        let integrity = format!("sha512-{}", digest(&tgz, "-sha512", true));
        let tarball_path = format!(
            "/{}/-/{}-{}.tgz",
            p.name,
            p.name.rsplit('/').next().unwrap(),
            p.version
        );
        manifest["dist"] = json!({ "tarball": format!("{url}{tarball_path}"), "integrity": integrity, "shasum": digest(&tgz, "-sha1", false) });
        integrities.insert(format!("{}@{}", p.name, p.version), integrity);
        versions
            .entry(p.name)
            .or_default()
            .insert(p.version.to_string(), manifest);
        tarballs.insert(tarball_path, fs::read(&tgz).unwrap());
    }
    let mut packuments = HashMap::new();
    for (name, vs) in versions {
        let latest = vs.keys().max().unwrap().clone();
        let mut time = json!({ "created": "2020-01-01T00:00:00.000Z", "modified": "2020-01-01T00:00:00.000Z" });
        for v in vs.keys() {
            time[v] = json!("2020-01-01T00:00:00.000Z");
        }
        let doc = json!({ "name": name, "dist-tags": { "latest": latest }, "versions": vs, "time": time });
        packuments.insert(format!("/{name}"), serde_json::to_vec(&doc).unwrap());
    }
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            loop {
                let mut header = String::new();
                if reader
                    .read_line(&mut header)
                    .map(|n| n == 0)
                    .unwrap_or(true)
                    || header == "\r\n"
                {
                    break;
                }
            }
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .replace("%2f", "/")
                .replace("%2F", "/")
                .replace("%40", "@");
            let (status, body, kind) = match packuments.get(&path).or_else(|| tarballs.get(&path)) {
                Some(b) if path.ends_with(".tgz") => {
                    ("200 OK", b.clone(), "application/octet-stream")
                }
                Some(b) => ("200 OK", b.clone(), "application/json"),
                None => ("404 Not Found", b"{}".to_vec(), "application/json"),
            };
            let mut s = stream;
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        }
    });
    (url, integrities)
}

/// `openssl dgst <alg>` of a file: base64 of the binary digest, else hex.
fn digest(file: &Path, alg: &str, base64: bool) -> String {
    if base64 {
        let b = Command::new(posix_tool("sh"))
            .arg("-c")
            .arg(format!(
                "openssl dgst {alg} -binary '{}' | openssl base64 -A",
                file.display()
            ))
            .output()
            .unwrap();
        assert!(b.status.success());
        return String::from_utf8(b.stdout).unwrap().trim().to_string();
    }
    let out = Command::new(posix_tool("openssl"))
        .args(["dgst", alg, "-binary"])
        .arg(file)
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- workspace

fn workspace_jsonc(h: &Helper) -> Value {
    let src: String = h
        .read("workspace.jsonc")
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let src = strip_block_comments(&src);
    serde_json::from_str(&src).unwrap()
}

fn strip_block_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    out.push_str(rest);
    out
}

fn set_dr(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    v[DR][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// comp1 uses pl-dep-a, @pl/peer-user and comp2; comp2 uses pl-dep-b. The policy declares the packages (pl-dep-b by
/// an alias too); installing from the mock registry.
fn workspace(lockfile_pnpm: bool) -> (Helper, HashMap<String, String>) {
    let h = Helper::new();
    let (url, integrities) = mock_registry(&h);
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "comp2/index.js",
        "const b = require('pl-dep-b');\nmodule.exports = () => b;\n",
    );
    h.write("comp1/index.js", "const a = require('pl-dep-a');\nconst p = require('@pl/peer-user');\nconst c2 = require('@my-scope/comp2');\nmodule.exports = () => a + p + c2();\n");
    h.bit("add comp1");
    h.bit("add comp2");
    set_dr(
        &h,
        "policy",
        json!({ "dependencies": { "pl-dep-a": "^1.0.0", "pl-dep-b": "^1.0.0", "@pl/peer-user": "^1.0.0", "pl-b-alias": "npm:pl-dep-b@1.0.0" } }),
    );
    if lockfile_pnpm {
        set_dr(&h, "lockfile", json!("pnpm"));
    }
    (h, integrities)
}

fn bit_lock(h: &Helper) -> Value {
    let src: String = h
        .read("bit.lock")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&src).unwrap()
}

fn installed_version(h: &Helper, pkg: &str) -> String {
    let v: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{pkg}/package.json"))).unwrap();
    v["version"].as_str().unwrap().to_string()
}

/// The lines of one top-level section of the lockfile (`importers`, `packages`, `snapshots`).
fn section<'a>(lock: &'a str, name: &str) -> Vec<&'a str> {
    lock.lines()
        .skip_while(|l| *l != format!("{name}:"))
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with(' '))
        .collect()
}

/// The top-level keys of a section (`  key:`), unquoted.
fn keys(lock: &str, name: &str) -> Vec<String> {
    section(lock, name)
        .into_iter()
        .filter(|l| {
            l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(':')
                || l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(": {}")
        })
        .map(|l| {
            l.trim()
                .trim_end_matches(": {}")
                .trim_end_matches(':')
                .trim_matches('\'')
                .to_string()
        })
        .collect()
}

// ---------------------------------------------------------------- setting on

#[test]
fn writes_pnpm_lock_as_legacy_writes_it() {
    let (h, _) = workspace(true);
    h.bit("install");
    let lock = h.read("pnpm-lock.yaml");
    // no line of bitx's own: legacy's settings and overrides first
    assert!(
        lock.starts_with("lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  dedupePeers: true\n  excludeLinksFromLockfile: true\n  injectWorkspacePackages: true\n\noverrides:\n  '@teambit/legacy@*': '-'\n  '@teambit/harmony@*': '-'\n\nimporters:\n"),
        "{lock}"
    );
    // an importer per component, the root, and the env root every component is injected into
    let importers = keys(&lock, "importers");
    assert_eq!(&importers[..3], [".", "comp1", "comp2"], "{lock}");
    let env_root = importers
        .iter()
        .find(|i| i.starts_with("node_modules/.bit_roots/"))
        .unwrap_or_else(|| panic!("no env root: {lock}"));
    let section_text = section(&lock, "importers").join("\n");
    // the root: the workspace policy (an alias at its package), a component: its packages, no workspace link
    assert!(section_text.contains("      pl-b-alias:\n        specifier: npm:pl-dep-b@1.0.0\n        version: pl-dep-b@1.0.0"), "{section_text}");
    assert!(
        section_text.contains("      pl-dep-b:\n        specifier: ^1.0.0\n        version: 1.1.0"),
        "{section_text}"
    );
    assert!(!lock.contains("link:"), "{lock}");
    let comp1 = section_text
        .split("\n  comp1:\n")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert!(
        comp1.contains("      pl-dep-a:\n") && !comp1.contains("@my-scope/comp2"),
        "{comp1}"
    );
    // injected: `file:<dir>` in the env root, a directory package, a snapshot with the component's own dependencies
    let root_text = section_text
        .split(&format!("\n  {env_root}:\n"))
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert!(
        root_text.contains(
            "      '@my-scope/comp2':\n        specifier: workspace:*\n        version: file:comp2"
        ),
        "{root_text}"
    );
    assert!(lock.contains("  '@my-scope/comp2@file:comp2':\n    resolution: {directory: comp2, type: directory}\n"), "{lock}");
    let snapshots = keys(&lock, "snapshots");
    let comp1_snap = snapshots
        .iter()
        .find(|k| k.starts_with("@my-scope/comp1@file:comp1"))
        .unwrap_or_else(|| panic!("{snapshots:?}"));
    let snapshots_text = format!("\n{}", section(&lock, "snapshots").join("\n"));
    let snap_text = snapshots_text
        .split(&format!("\n  '{comp1_snap}':\n"))
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap();
    assert!(
        snap_text.contains("      '@my-scope/comp2': file:comp2")
            && snap_text.contains("      pl-dep-a: 1.0.0"),
        "{snap_text}"
    );
    // packages: what bit.lock resolved, with integrities; peers recorded
    assert!(
        lock.contains("  pl-dep-b@1.1.0:\n    resolution: {integrity: sha512-"),
        "{lock}"
    );
    assert!(
        lock.contains("  '@pl/peer-user@1.0.0':\n    resolution: {integrity: sha512-")
            && lock.contains("    peerDependencies:\n      pl-dep-b: ^1.0.0"),
        "{lock}"
    );
    assert!(
        lock.contains("  pl-dep-a@1.0.0:\n    dependencies:\n      pl-dep-b: 1.1.0"),
        "{lock}"
    );
    // the versions match bit.lock's
    assert_eq!(
        bit_lock(&h)["packages"]["roots"]["pl-dep-b"],
        "pl-dep-b@1.1.0"
    );
    // every installed package is a snapshot, at the directory it's installed in
    for dir in fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
    {
        let name = dir.file_name().to_string_lossy().to_string();
        if name == "node_modules" || name.starts_with('.') || name.starts_with("lock") {
            continue;
        }
        let as_key = |k: &String| {
            k.replace('/', "+")
                .replace(")(", "_")
                .replace(['(', ')'], "_")
                .trim_end_matches('_')
                .to_string()
        };
        assert!(
            snapshots.iter().any(|k| as_key(k) == name),
            "{name} isn't a snapshot: {snapshots:?}"
        );
    }
}

#[test]
fn reinstall_leaves_pnpm_lock_as_it_is() {
    let (h, _) = workspace(true);
    h.bit("install");
    let first = h.read("pnpm-lock.yaml");
    let mtime = fs::metadata(h.path("pnpm-lock.yaml"))
        .unwrap()
        .modified()
        .unwrap();
    let out = h.bit("install");
    assert!(!out.contains("pnpm-lock"), "{out}");
    let out = h.bit("install --force");
    assert!(!out.contains("pnpm-lock"), "{out}");
    assert_eq!(h.read("pnpm-lock.yaml"), first);
    assert_eq!(
        fs::metadata(h.path("pnpm-lock.yaml"))
            .unwrap()
            .modified()
            .unwrap(),
        mtime,
        "rewritten with the same content"
    );
}

#[test]
fn turning_the_setting_on_writes_it_on_the_next_install() {
    let (h, _) = workspace(false);
    h.bit("install");
    assert!(!h.path("pnpm-lock.yaml").exists());
    set_dr(&h, "lockfile", json!("pnpm"));
    let out = h.bit("install");
    assert!(h.path("pnpm-lock.yaml").is_file(), "{out}");
}

#[test]
fn a_frozen_install_reads_pnpm_lock() {
    let (h, _) = workspace(true);
    h.bit("install");
    // bit.lock without its packages section: the versions come from pnpm-lock.yaml
    let mut lock = bit_lock(&h);
    lock.as_object_mut().unwrap().remove("packages");
    h.write("bit.lock", &serde_json::to_string_pretty(&lock).unwrap());
    h.remove("node_modules");
    h.bit("install --frozen");
    assert_eq!(installed_version(&h, "pl-dep-b"), "1.1.0");
    assert_eq!(installed_version(&h, "pl-dep-a"), "1.0.0");
}

#[test]
fn a_frozen_install_fails_on_a_stale_pnpm_lock() {
    let (h, _) = workspace(true);
    h.bit("install");
    // a lockfile bitx recorded as its own (node_modules keeps the sha1 of what it wrote), for other manifests
    let lock = h.read("pnpm-lock.yaml");
    let body = lock.replace(
        "      pl-dep-b:\n        specifier: ^1.0.0\n",
        "      pl-dep-b:\n        specifier: ^1.1.0\n",
    );
    assert_ne!(body, lock);
    h.write("pnpm-lock.yaml", &body);
    h.write("node_modules/.bitx-pnpm-lock.sha1", &sha1(&body));
    let out = h.fails("install --frozen --force");
    assert!(out.contains("pnpm-lock.yaml is out of date"), "{out}");
}

fn sha1(s: &str) -> String {
    let f = std::env::temp_dir().join(format!("bitx-e2e-sha1-{}-{}", std::process::id(), s.len()));
    fs::write(&f, s).unwrap();
    let out = Command::new(posix_tool("openssl"))
        .args(["dgst", "-sha1", "-r"])
        .arg(&f)
        .output()
        .unwrap();
    let _ = fs::remove_file(&f);
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[test]
fn an_edit_to_pnpm_lock_is_adopted() {
    let (h, integrities) = workspace(true);
    h.bit("install");
    assert_eq!(installed_version(&h, "pl-dep-b"), "1.1.0");
    // a Renovate-style edit: pl-dep-b moved to another version its range allows, everywhere it's recorded
    let lock = h.read("pnpm-lock.yaml");
    // (1.1.0's entries go: 1.0.0 has its own already, for the alias)
    assert!(lock.contains(&integrities["pl-dep-b@1.0.0"]));
    let edited = drop_entry(
        &drop_entry(&lock, "  pl-dep-b@1.1.0:\n    resolution:"),
        "  pl-dep-b@1.1.0: {}",
    )
    .replace("pl-dep-b@1.1.0", "pl-dep-b@1.0.0")
    .replace("pl-dep-b: 1.1.0", "pl-dep-b: 1.0.0")
    .replace(
        "      pl-dep-b:\n        specifier: ^1.0.0\n        version: 1.1.0",
        "      pl-dep-b:\n        specifier: ^1.0.0\n        version: 1.0.0",
    );
    assert_ne!(edited, lock);
    h.write("pnpm-lock.yaml", &edited);
    let out = h.bit("install");
    assert!(
        out.contains("took the versions edited in pnpm-lock.yaml"),
        "{out}"
    );
    assert_eq!(
        bit_lock(&h)["packages"]["roots"]["pl-dep-b"],
        "pl-dep-b@1.0.0"
    );
    assert_eq!(installed_version(&h, "pl-dep-b"), "1.0.0");
    // the install ended with the edited versions: the file stays as edited, and settled
    let after = h.read("pnpm-lock.yaml");
    assert_eq!(after, edited);
    assert!(!after.contains("pl-dep-b@1.1.0"), "{after}");
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
    assert_eq!(h.read("pnpm-lock.yaml"), after);
}

/// The lockfile without the entry starting with `start` (up to the blank line after it).
fn drop_entry(lock: &str, start: &str) -> String {
    let at = lock
        .find(start)
        .unwrap_or_else(|| panic!("no {start:?} in {lock}"));
    let end = lock[at..].find("\n\n").map_or(lock.len(), |i| at + i + 2);
    format!("{}{}", &lock[..at], &lock[end..])
}

/// A lockfile bitx didn't write (a fresh clone has no record of it, legacy rewrote it in its own words): with no version
/// changed, bit.lock stays as it is and so does pnpm-lock.yaml, byte for byte.
#[test]
fn a_lockfile_with_bitxs_versions_is_kept_as_it_is() {
    let (h, _) = workspace(true);
    h.bit("install");
    let lock = h.read("pnpm-lock.yaml");
    let bit_lock = h.read("bit.lock");
    // another writer's form of the same versions: an entry legacy adds, and no record of bitx's
    let theirs = lock.replace("  pl-dep-a@1.0.0:\n    dependencies:\n      pl-dep-b: 1.1.0\n", "  pl-dep-a@1.0.0:\n    dependencies:\n      pl-dep-b: 1.1.0\n    transitivePeerDependencies:\n      - supports-color\n");
    assert_ne!(theirs, lock);
    h.write("pnpm-lock.yaml", &theirs);
    h.remove("node_modules");
    let out = h.bit("install");
    assert!(!out.contains("took the versions"), "{out}");
    assert_eq!(h.read("bit.lock"), bit_lock);
    assert_eq!(h.read("pnpm-lock.yaml"), theirs);
    assert_eq!(installed_version(&h, "pl-dep-b"), "1.1.0");
    // and it's bitx's now: the next install is up to date
    let out = h.bit("install");
    assert!(out.contains("already up to date"), "{out}");
    assert_eq!(h.read("pnpm-lock.yaml"), theirs);
}

/// Without root components (dependency-resolver `rootComponents` off), the lockfile is pnpm's plain workspace form:
/// workspace components as links.
#[test]
fn without_root_components_components_are_links() {
    let (h, _) = workspace(true);
    set_dr(&h, "rootComponents", json!(false));
    h.bit("install");
    let lock = h.read("pnpm-lock.yaml");
    assert_eq!(
        keys(&lock, "importers"),
        vec![".", "comp1", "comp2"],
        "{lock}"
    );
    let importers = section(&lock, "importers").join("\n");
    assert!(importers.contains("      '@my-scope/comp2':\n        specifier: workspace:*\n        version: link:../comp2"), "{importers}");
}

// ---------------------------------------------------------------- setting off

#[test]
fn without_the_setting_an_existing_pnpm_lock_gets_a_warning() {
    let (h, _) = workspace(false);
    h.bit("install");
    h.write("pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
    let out = h.bit("install");
    assert!(out.contains(WARNING), "{out}");
    assert_eq!(h.read("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n");
}

#[test]
fn without_the_setting_no_pnpm_lock_is_written() {
    let (h, _) = workspace(false);
    let out = h.bit("install");
    assert!(!h.path("pnpm-lock.yaml").exists());
    assert!(!out.contains(WARNING), "{out}");
    assert!(h.path("bit.lock").is_file());
}

/// A manifest-mode pnpm workspace adopted from its own pnpm-lock.yaml: most packages use pl-major 2 (the root's), one
/// pins 1 - it gets its own 1 in its node_modules on the first install (the plan after the adoption places it), as
/// pnpm laid it out
#[test]
fn an_adopted_pnpm_lock_keeps_a_packages_own_major() {
    let h = Helper::new();
    let (url, integrities) = mock_registry(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    for (dir, range) in [("a", "^2.0.0"), ("b", "^2.0.0"), ("old", "^1.0.0")] {
        h.write(&format!("packages/{dir}/package.json"), &json!({ "name": format!("@acme/{dir}"), "version": "1.0.0", "main": "index.js", "dependencies": { "pl-major": range } }).to_string());
        h.write(
            &format!("packages/{dir}/index.js"),
            "module.exports = require('pl-major');\n",
        );
    }
    let i1 = &integrities["pl-major@1.0.0"];
    let i2 = &integrities["pl-major@2.0.0"];
    h.write(
        "pnpm-lock.yaml",
        &format!(
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n\n  packages/a:\n    dependencies:\n      pl-major:\n        specifier: ^2.0.0\n        version: 2.0.0\n\n  packages/b:\n    dependencies:\n      pl-major:\n        specifier: ^2.0.0\n        version: 2.0.0\n\n  packages/old:\n    dependencies:\n      pl-major:\n        specifier: ^1.0.0\n        version: 1.0.0\n\npackages:\n\n  pl-major@1.0.0:\n    resolution: {{integrity: {i1}}}\n\n  pl-major@2.0.0:\n    resolution: {{integrity: {i2}}}\n\nsnapshots:\n\n  pl-major@1.0.0: {{}}\n\n  pl-major@2.0.0: {{}}\n"
        ),
    );
    h.bit("init --manifest");
    h.bit("install");
    let version_from = |dir: &str| -> String {
        let out = std::process::Command::new("node")
            .current_dir(h.ws.join(format!("packages/{dir}")))
            .args(["-p", "require('pl-major/package.json').version"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(version_from("a"), "2.0.0");
    assert_eq!(
        version_from("old"),
        "1.0.0",
        "the package pinning ^1 gets its own 1.0.0"
    );
}

/// pnpm 11 writes the document locking pnpm itself (`packageManagerDependencies`) ahead of the lockfile's own in
/// pnpm-lock.yaml: adopting it keeps the versions the second document locks, not a fresh resolution (pl-dep-b 1.0.0,
/// with 1.1.0 out), and leaves the file as it is.
#[test]
fn an_adopted_pnpm_11_lock_keeps_its_versions() {
    let h = Helper::new();
    let (url, integrities) = mock_registry(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    h.write("packages/a/package.json", &json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "pl-dep-b": "^1.0.0" } }).to_string());
    h.write(
        "packages/a/index.js",
        "module.exports = require('pl-dep-b');\n",
    );
    let ib = &integrities["pl-dep-b@1.0.0"];
    let lock = format!(
        "---\nlockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    configDependencies: {{}}\n    packageManagerDependencies:\n      pnpm:\n        specifier: 12.18.0\n        version: 12.18.0\n\npackages:\n\n  pnpm@12.18.0:\n    resolution: {{integrity: sha512-pnpm}}\n    hasBin: true\n\nsnapshots:\n\n  pnpm@12.18.0: {{}}\n\n---\nlockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n\n  packages/a:\n    dependencies:\n      pl-dep-b:\n        specifier: ^1.0.0\n        version: 1.0.0\n\npackages:\n\n  pl-dep-b@1.0.0:\n    resolution: {{integrity: {ib}}}\n\nsnapshots:\n\n  pl-dep-b@1.0.0: {{}}\n"
    );
    h.write("pnpm-lock.yaml", &lock);
    h.bit("init --manifest");
    h.bit("install");
    let out = std::process::Command::new("node")
        .current_dir(h.ws.join("packages/a"))
        .args(["-p", "require('pl-dep-b/package.json').version"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "1.0.0",
        "the lock's 1.0.0, not a fresh 1.1.0"
    );
    assert_eq!(h.read("pnpm-lock.yaml"), lock);
}

// ---------------------------------------------------------------- tarball URLs and git repositories

/// A local git repository (`file://`) holding the package `git-pkg`, its tags `v1.0.0` and `v1.1.0` (one commit each).
/// Returns its URL and each tag's commit.
fn git_repo(h: &Helper) -> (String, String, String) {
    let dir = h.root.join("git-pkg");
    fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    let mut shas = Vec::new();
    for v in ["1.0.0", "1.1.0"] {
        fs::write(dir.join("package.json"), json!({ "name": "git-pkg", "version": v, "main": "index.js", "dependencies": { "pl-dep-b": "^1.0.0" } }).to_string()).unwrap();
        fs::write(
            dir.join("index.js"),
            format!("module.exports = 'git {v}';\n"),
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            v,
        ]);
        git(&["tag", &format!("v{v}")]);
        shas.push(git(&["rev-parse", "HEAD"]));
    }
    (
        format!("file://{}", dir.display()),
        shas[0].clone(),
        shas[1].clone(),
    )
}

fn require_from(h: &Helper, dir: &str, expr: &str) -> String {
    let out = Command::new("node")
        .current_dir(h.ws.join(dir))
        .args(["-p", expr])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A tarball's URL and a git repository's tag install as pnpm keys them (`name@<url>`, `name@git+<repo>#<commit>`),
/// their own dependencies from the registry; the next install is up to date without asking anything; a new tag is
/// resolved again, and a cold store fetches them from bit.lock alone.
#[test]
fn a_tarball_url_and_a_git_tag_install_and_stay_locked() {
    let h = Helper::new();
    let (url, _) = mock_registry(&h);
    let (repo, v1, v11) = git_repo(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    let tarball = format!("{url}/pl-dep-a/-/pl-dep-a-1.0.0.tgz");
    let manifest = |tag: &str| {
        json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "pl-dep-a": tarball, "git-pkg": format!("git+{repo}#{tag}") } }).to_string()
    };
    h.write("packages/a/package.json", &manifest("v1.0.0"));
    h.write(
        "packages/a/index.js",
        "module.exports = [require('pl-dep-a'), require('git-pkg')];\n",
    );
    h.bit("init --manifest");
    h.bit("install");
    assert_eq!(
        require_from(&h, "packages/a", "require('pl-dep-a/package.json').version"),
        "1.0.0"
    );
    assert_eq!(
        require_from(&h, "packages/a", "require('git-pkg')"),
        "git 1.0.0"
    );
    // their own dependencies, from the registry
    assert_eq!(require_from(&h, "packages/a", "require(require.resolve('pl-dep-b/package.json', { paths: [require.resolve('git-pkg')] })).version"), "1.1.0");
    let lock = bit_lock(&h);
    let git_id = format!("git-pkg@git+{repo}#{v1}");
    assert_eq!(
        lock["packages"]["roots"]["pl-dep-a"],
        format!("pl-dep-a@{tarball}")
    );
    assert_eq!(lock["packages"]["roots"]["git-pkg"], git_id);
    let entry = &lock["packages"]["resolved"][&git_id];
    assert_eq!(entry["version"], "1.0.0", "{entry}");
    assert!(
        entry["specs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == &json!(format!("git+{repo}#v1.0.0"))),
        "{entry}"
    );
    assert!(
        lock["packages"]["resolved"][format!("pl-dep-a@{tarball}")]["integrity"]
            .as_str()
            .unwrap()
            .starts_with("sha512-")
    );

    // up to date: the repository's tags move on, nothing is asked
    let out = h.bit("install");
    assert!(out.contains("up to date"), "{out}");

    // another tag: resolved again
    h.write("packages/a/package.json", &manifest("v1.1.0"));
    h.bit("install");
    assert_eq!(
        require_from(&h, "packages/a", "require('git-pkg')"),
        "git 1.1.0"
    );
    assert_eq!(
        bit_lock(&h)["packages"]["roots"]["git-pkg"],
        format!("git-pkg@git+{repo}#{v11}")
    );

    // a cold store and no node_modules: fetched from what bit.lock records (the repository by its commit)
    h.remove("node_modules");
    let before = h.read("bit.lock");
    let cold = h.root.join("cold-store");
    let r = h.run_with("install", &[("BITX_STORE", cold.to_str().unwrap())]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        require_from(&h, "packages/a", "require('git-pkg')"),
        "git 1.1.0"
    );
    assert_eq!(h.read("bit.lock"), before);
}

/// With `"lockfile": "pnpm"`, pnpm-lock.yaml records them as pnpm does - a tarball's `{integrity, tarball}`, a
/// repository's `{commit, repo, type: git}`, each with its own `version` - and a frozen install reads them back.
#[test]
fn pnpm_lock_records_a_tarball_and_a_git_repository_as_pnpm_does() {
    let (h, _) = workspace(true);
    let (repo, v1, _) = git_repo(&h);
    let url = h
        .read(".npmrc")
        .trim()
        .trim_start_matches("registry=")
        .trim_end_matches('/')
        .to_string();
    let tarball = format!("{url}/pl-dep-a/-/pl-dep-a-1.0.0.tgz");
    set_dr(
        &h,
        "policy",
        json!({ "dependencies": { "pl-dep-a": tarball, "git-pkg": format!("git+{repo}#v1.0.0"), "pl-dep-b": "^1.0.0", "@pl/peer-user": "^1.0.0" } }),
    );
    h.write(
        "comp1/index.js",
        "module.exports = [require('pl-dep-a'), require('git-pkg'), require('@pl/peer-user')];\n",
    );
    h.bit("install");
    let lock = h.read("pnpm-lock.yaml");
    assert!(
        lock.contains(&format!(
            "  pl-dep-a@{tarball}:\n    resolution: {{integrity: sha512-"
        )),
        "{lock}"
    );
    assert!(
        lock.contains(&format!(", tarball: {tarball}}}\n    version: 1.0.0\n")),
        "{lock}"
    );
    assert!(lock.contains(&format!("  git-pkg@git+{repo}#{v1}:\n    resolution: {{commit: {v1}, repo: '{repo}', type: git}}\n    version: 1.0.0\n")) || lock.contains(&format!("  git-pkg@git+{repo}#{v1}:\n    resolution: {{commit: {v1}, repo: {repo}, type: git}}\n    version: 1.0.0\n")), "{lock}");
    h.remove("node_modules");
    h.bit("install --frozen");
    assert_eq!(installed_version(&h, "git-pkg"), "1.0.0");
    assert_eq!(installed_version(&h, "pl-dep-a"), "1.0.0");
}

/// A repo's own pnpm-lock.yaml with a tarball and a git repository (pnpm's own keys and resolutions) is adopted with
/// them: the locked commit is kept, though the tag has moved on since.
#[test]
fn an_adopted_pnpm_lock_keeps_a_tarball_and_a_git_commit() {
    let h = Helper::new();
    let (url, integrities) = mock_registry(&h);
    let (repo, v1, _) = git_repo(&h);
    // the tag the lock resolved is v1.0.0's commit; `main` is at v1.1.0 by now
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    let tarball = format!("{url}/pl-dep-a/-/pl-dep-a-1.0.0.tgz");
    h.write("packages/a/package.json", &json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "pl-dep-a": tarball, "git-pkg": format!("git+{repo}#main") } }).to_string());
    h.write(
        "packages/a/index.js",
        "module.exports = [require('pl-dep-a'), require('git-pkg')];\n",
    );
    let (ia, ib) = (
        &integrities["pl-dep-a@1.0.0"],
        &integrities["pl-dep-b@1.0.0"],
    );
    h.write(
        "pnpm-lock.yaml",
        &format!(
            "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {{}}\n\n  packages/a:\n    dependencies:\n      git-pkg:\n        specifier: git+{repo}#main\n        version: git+{repo}#{v1}\n      pl-dep-a:\n        specifier: {tarball}\n        version: {tarball}\n\npackages:\n\n  git-pkg@git+{repo}#{v1}:\n    resolution: {{commit: {v1}, repo: '{repo}', type: git}}\n    version: 1.0.0\n\n  pl-dep-a@{tarball}:\n    resolution: {{integrity: {ia}, tarball: {tarball}}}\n    version: 1.0.0\n\n  pl-dep-b@1.0.0:\n    resolution: {{integrity: {ib}}}\n\nsnapshots:\n\n  git-pkg@git+{repo}#{v1}:\n    dependencies:\n      pl-dep-b: 1.0.0\n\n  pl-dep-a@{tarball}:\n    dependencies:\n      pl-dep-b: 1.0.0\n\n  pl-dep-b@1.0.0: {{}}\n"
        ),
    );
    h.bit("init --manifest");
    h.bit("install");
    assert_eq!(
        require_from(&h, "packages/a", "require('git-pkg')"),
        "git 1.0.0",
        "the locked commit, not main's"
    );
    assert_eq!(
        require_from(&h, "packages/a", "require('pl-dep-a/package.json').version"),
        "1.0.0"
    );
    let out = h.bit("install");
    assert!(out.contains("up to date"), "{out}");
}

/// A package's own version of a package with a bin (one the root's isn't) gets its command in the package's
/// `node_modules/.bin`, where its scripts find it before the root's - and loses it when it takes the root's version.
#[test]
fn a_packages_own_version_brings_its_own_bin() {
    let h = Helper::new();
    let (url, _) = mock_registry(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    let write = |dir: &str, range: &str| {
        h.write(&format!("packages/{dir}/package.json"), &json!({ "name": format!("@acme/{dir}"), "version": "1.0.0", "main": "index.js", "dependencies": { "pl-major": range } }).to_string());
        h.write(
            &format!("packages/{dir}/index.js"),
            "module.exports = require('pl-major');\n",
        );
    };
    for (dir, range) in [("a", "^2.0.0"), ("b", "^2.0.0"), ("old", "^1.0.0")] {
        write(dir, range);
    }
    h.bit("init --manifest");
    h.bit("install");
    let bin_version = |rel: &str| -> Option<String> {
        let bin = h.ws.join(rel);
        // (Windows: a shim running its script - `exec node "$(dirname "$0")/<script>"` -, not a link to it)
        let script = if cfg!(windows) {
            let text = std::fs::read_to_string(&bin).ok()?;
            bin.parent()?
                .join(text.split("$(dirname \"$0\")/").nth(1)?.split('"').next()?)
        } else {
            bin
        };
        let real = std::fs::canonicalize(script).ok()?;
        let pj = real.parent()?.join("package.json");
        Some(
            serde_json::from_str::<Value>(&std::fs::read_to_string(pj).ok()?).ok()?["version"]
                .as_str()?
                .to_string(),
        )
    };
    assert_eq!(
        bin_version("packages/old/node_modules/.bin/pl-major").as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        bin_version("node_modules/.bin/pl-major").as_deref(),
        Some("2.0.0")
    );
    assert!(
        !h.ws.join("packages/a/node_modules/.bin/pl-major").exists(),
        "the root's version: the root's bin"
    );
    // the root's version now: its own bin goes (left there, it would point at nothing)
    write("old", "^2.0.0");
    h.bit("install");
    assert!(
        std::fs::symlink_metadata(h.ws.join("packages/old/node_modules/.bin/pl-major")).is_err()
    );
}

/// pnpm's per-project peers: a package with its own version of a peer (pl-peer-host 1 beside the root's 2) gets its own
/// version of a package peering on it (pl-peer-user 1), and the root's version of one it shares (pl-peer-any), built
/// against its own version - not the root's, two copies of the peer in one program.
#[test]
fn a_packages_own_peer_version_reaches_what_peers_on_it() {
    let h = Helper::new();
    let (url, _) = mock_registry(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true }).to_string(),
    );
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    for (dir, major) in [("a", "2"), ("b", "2"), ("old", "1")] {
        let deps = json!({ "pl-peer-host": format!("^{major}.0.0"), "pl-peer-user": format!("^{major}.0.0"), "@pl/peer-user-s": format!("^{major}.0.0"), "pl-peer-any": "^1.0.0", "@pl/peer-any-s": "^1.0.0" });
        h.write(&format!("packages/{dir}/package.json"), &json!({ "name": format!("@acme/{dir}"), "version": "1.0.0", "main": "index.js", "dependencies": deps }).to_string());
        h.write(&format!("packages/{dir}/index.js"), "module.exports = [require('pl-peer-host'), require('pl-peer-user'), require('pl-peer-any')];\n");
    }
    h.bit("init --manifest");
    h.bit("install");
    // the host version a package resolves from inside its own (real) directory
    let host_seen_by = |dir: &str, pkg: &str| -> String {
        let real = std::fs::canonicalize(h.ws.join(format!("packages/{dir}/node_modules/{pkg}")))
            .or_else(|_| std::fs::canonicalize(h.ws.join(format!("node_modules/{pkg}"))))
            .unwrap();
        let out = std::process::Command::new("node")
            .current_dir(&real)
            .args(["-p", "require('pl-peer-host/package.json').version"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(
        host_seen_by("old", "pl-peer-user"),
        "1.0.0",
        "its own pl-peer-user 1, against its own host 1"
    );
    assert_eq!(
        host_seen_by("old", "pl-peer-any"),
        "1.0.0",
        "the shared pl-peer-any, against its own host 1"
    );
    assert_eq!(
        host_seen_by("old", "@pl/peer-user-s"),
        "1.0.0",
        "a scoped one too"
    );
    assert_eq!(
        host_seen_by("old", "@pl/peer-any-s"),
        "1.0.0",
        "a scoped shared one, against its own host 1"
    );
    assert_eq!(
        host_seen_by("a", "@pl/peer-any-s"),
        "2.0.0",
        "the root's scoped one stays against the root's host"
    );
    assert_eq!(host_seen_by("a", "pl-peer-user"), "2.0.0");
    assert_eq!(
        host_seen_by("a", "pl-peer-any"),
        "2.0.0",
        "the root's stays against the root's host"
    );
    let out = h.bit("install");
    assert!(out.contains("up to date"), "{out}");
}

/// A single-package app with a second package created next to it: the root package is still a component, and its
/// node_modules is the workspace's - its own dependencies stay linked there (they were unlinked as if they were a
/// component's own versions: a Next.js app lost react when a React component was added)
#[test]
fn the_root_package_keeps_its_links_when_a_second_package_is_added() {
    let h = Helper::new();
    let (url, _) = mock_registry(&h);
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.write(".npmrc", &format!("registry={url}/\n"));
    h.write("package.json", &json!({ "name": "app", "version": "1.0.0", "private": true, "main": "index.js", "scripts": { "build": "node index.js" }, "dependencies": { "pl-major": "1.0.0" } }).to_string());
    h.write("index.js", "module.exports = require('pl-major');\n");
    h.bit("init --manifest");
    h.bit("install");
    // a second package, wanting the other major
    h.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    h.write("packages/b/package.json", &json!({ "name": "@acme/b", "version": "1.0.0", "main": "index.js", "dependencies": { "pl-major": "^2.0.0" } }).to_string());
    h.write(
        "packages/b/index.js",
        "module.exports = require('pl-major');\n",
    );
    let out = h.bit("install");
    let status = h.bit("status");
    assert!(
        status.contains("app"),
        "the root package is still a component: {status}"
    );
    let version_from = |dir: &str| -> String {
        let o = std::process::Command::new("node")
            .current_dir(h.ws.join(dir))
            .args(["-p", "require('pl-major/package.json').version"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    assert_eq!(
        version_from("."),
        "1.0.0",
        "the root's own version, linked at the root: {out}"
    );
    assert!(!status.contains("not installed"), "{status}");
}
