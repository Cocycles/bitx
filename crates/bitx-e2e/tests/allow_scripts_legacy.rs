//! Allowing scripts to run in dependencies (e2e/harmony/dependencies/allow-scripts.e2e.ts): by default a
//! dependency's install scripts are blocked; `allowScripts` in workspace.jsonc (or `--allow-scripts` /
//! `--disallow-scripts`, or the `BIT_ALLOW_SCRIPTS` env variable) lets chosen packages build, and explicitly
//! disallowing a package keeps its failing postinstall from breaking the install.
//!
//! Translation notes:
//! - legacy installs `@pnpm.e2e/pre-and-postinstall-scripts-example` and `@pnpm.e2e/failing-postinstall` from
//!   pnpm's registry-mock (Verdaccio, `NpmCiRegistry`); those packages exist only there. Here a tiny in-process
//!   registry (`mock_registry`, plain HTTP on 127.0.0.1) serves stand-ins with the same names and the same
//!   scripts: the first writes `generated-by-preinstall.js` / `generated-by-postinstall.js`, the second's
//!   postinstall exits 1. The workspace's `.npmrc` points at it (legacy: `bit config set registry --local-track`).
//! - `remoteScopeWithDot` and `setPackageManager('teambit.dependencies/pnpm')` (legacy's default) only shape the
//!   package manager / package names; bitx has its own installer.
//! - "should build" is `generated-by-preinstall.js` in the installed package, as in legacy.

use crate::common;

use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const SCRIPTS_PKG: &str = "@pnpm.e2e/pre-and-postinstall-scripts-example";
const FAILING_PKG: &str = "@pnpm.e2e/failing-postinstall";

// ---------------------------------------------------------------- mock registry

/// One package of the mock registry: its name, version, package.json scripts and other files.
struct Pkg {
    name: &'static str,
    version: &'static str,
    scripts: Value,
    files: Vec<(&'static str, &'static str)>,
}

fn registry_packages() -> Vec<Pkg> {
    vec![
        Pkg {
            name: SCRIPTS_PKG,
            version: "1.0.0",
            scripts: json!({
                "preinstall": "node -e \"require('fs').writeFileSync('generated-by-preinstall.js', 'module.exports = function () {}', 'utf8')\"",
                "postinstall": "node -e \"require('fs').writeFileSync('generated-by-postinstall.js', 'module.exports = function () {}', 'utf8')\"",
            }),
            files: vec![],
        },
        Pkg {
            name: FAILING_PKG,
            version: "1.0.0",
            scripts: json!({ "postinstall": "exit 1" }),
            files: vec![],
        },
    ]
}

/// A registry serving `packages` over HTTP on 127.0.0.1 (a thread for the rest of the test process); its URL.
/// Tarballs are packed with `tar`, integrities computed with `openssl`.
fn mock_registry(h: &Helper, packages: Vec<Pkg>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let dir = h.root.join("registry");
    let mut packuments = std::collections::HashMap::new();
    let mut tarballs = std::collections::HashMap::new();
    for p in packages {
        let flat = p.name.replace('/', "-").replace('@', "");
        let src = dir.join(&flat).join("package");
        fs::create_dir_all(&src).unwrap();
        let manifest = json!({ "name": p.name, "version": p.version, "main": "index.js", "scripts": p.scripts });
        fs::write(
            src.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(src.join("index.js"), "module.exports = {};\n").unwrap();
        for (file, content) in &p.files {
            fs::write(src.join(file), content).unwrap();
        }
        let tgz = dir.join(format!("{flat}-{}.tgz", p.version));
        let ok = Command::new("tar")
            .arg("-czf")
            .arg(&tgz)
            .arg("-C")
            .arg(dir.join(&flat))
            .arg("package")
            .status()
            .unwrap();
        assert!(ok.success());
        let bytes = fs::read(&tgz).unwrap();
        let integrity = format!("sha512-{}", digest(&tgz, "-sha512", true));
        let shasum = digest(&tgz, "-sha1", false);
        // the npm layout (`<name>/-/<unscoped name>-<version>.tgz`): bitx builds the URL itself
        let tarball_path = format!(
            "/{}/-/{}-{}.tgz",
            p.name,
            p.name.rsplit('/').next().unwrap(),
            p.version
        );
        let mut version = manifest.clone();
        version["dist"] = json!({ "tarball": format!("{url}{tarball_path}"), "integrity": integrity, "shasum": shasum });
        let packument = json!({
            "name": p.name,
            "dist-tags": { "latest": p.version },
            "versions": { p.version: version },
            "time": { "created": "2020-01-01T00:00:00.000Z", "modified": "2020-01-01T00:00:00.000Z", p.version: "2020-01-01T00:00:00.000Z" },
        });
        packuments.insert(
            format!("/{}", p.name),
            serde_json::to_vec(&packument).unwrap(),
        );
        tarballs.insert(tarball_path, bytes);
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
    url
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

// ---------------------------------------------------------------- workspace.jsonc

fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `workspaceJsonc.addKeyValToDependencyResolver(key, val)`.
fn add_dr_key(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    v[DR][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `setWorkspaceWithRemoteScope()` + `NpmCiRegistry.init()` + `setRegistry()`: a workspace installing from the mock
/// registry.
fn ws_with_registry() -> Helper {
    let h = Helper::with_remote(R);
    let url = mock_registry(&h, registry_packages());
    h.write(".npmrc", &format!("registry={url}/\n"));
    h
}

fn installed(h: &Helper, file: &str) -> bool {
    h.path(&format!("node_modules/{SCRIPTS_PKG}/{file}"))
        .exists()
}

// ---------------------------------------------------------------- by default all scripts are blocked

/// by default all scripts are blocked › should not build the dependency
#[test]
fn by_default_the_dependency_is_not_built() {
    let h = ws_with_registry();
    h.bit(&format!("install {SCRIPTS_PKG}"));
    assert!(installed(&h, "package.json"));
    assert!(!installed(&h, "generated-by-preinstall.js"));
}

// ---------------------------------------------------------------- allowScripts in workspace.jsonc

/// setting allow scripts via workspace.jsonc › should build the dependency that is allowed to run scripts
#[test]
fn allow_scripts_in_workspace_jsonc_builds_the_allowed_dependency() {
    let h = ws_with_registry();
    add_dr_key(
        &h,
        "allowScripts",
        json!({ FAILING_PKG: false, SCRIPTS_PKG: true }),
    );
    // would fail if @pnpm.e2e/failing-postinstall weren't explicitly disallowed
    h.bit(&format!("install {FAILING_PKG} {SCRIPTS_PKG}"));
    assert!(installed(&h, "package.json"));
    assert!(installed(&h, "generated-by-preinstall.js"));
}

// ---------------------------------------------------------------- --allow-scripts / --disallow-scripts

fn allow_scripts_via_flags() -> Helper {
    let h = ws_with_registry();
    h.bit(&format!("install {FAILING_PKG} {SCRIPTS_PKG} --disallow-scripts={FAILING_PKG} --allow-scripts={SCRIPTS_PKG}"));
    h
}

/// setting allow scripts via flags › should have updated the allowScripts setting in workspace.jsonc
#[test]
fn allow_scripts_flags_update_workspace_jsonc() {
    let h = allow_scripts_via_flags();
    assert_eq!(
        workspace_jsonc(&h)[DR]["allowScripts"],
        json!({ FAILING_PKG: false, SCRIPTS_PKG: true })
    );
}

/// setting allow scripts via flags › should build the dependency that is allowed to run scripts
#[test]
fn allow_scripts_flags_build_the_allowed_dependency() {
    let h = allow_scripts_via_flags();
    assert!(installed(&h, "package.json"));
    assert!(installed(&h, "generated-by-preinstall.js"));
}

// ---------------------------------------------------------------- BIT_ALLOW_SCRIPTS

fn allow_scripts_via_env_variable() -> Helper {
    let h = ws_with_registry();
    add_dr_key(
        &h,
        "allowScripts",
        json!({ FAILING_PKG: true, SCRIPTS_PKG: false }),
    );
    let allow = json!({ FAILING_PKG: false, SCRIPTS_PKG: true }).to_string();
    let out = Command::new(bin())
        .current_dir(&h.ws)
        .args(["install", FAILING_PKG, SCRIPTS_PKG])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BIT_ALLOW_SCRIPTS", allow)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "install failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    h
}

/// setting allow scripts via env variable › should not have updated the allowScripts setting in workspace.jsonc
#[test]
fn allow_scripts_env_variable_leaves_workspace_jsonc() {
    let h = allow_scripts_via_env_variable();
    assert_eq!(
        workspace_jsonc(&h)[DR]["allowScripts"],
        json!({ FAILING_PKG: true, SCRIPTS_PKG: false })
    );
}

/// setting allow scripts via env variable › should build the dependency that is allowed to run scripts
#[test]
fn allow_scripts_env_variable_builds_the_allowed_dependency() {
    let h = allow_scripts_via_env_variable();
    assert!(installed(&h, "package.json"));
    assert!(installed(&h, "generated-by-preinstall.js"));
}
