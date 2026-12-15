//! A dependency built by node-gyp (e2e/harmony/dependencies/node-gyp.e2e.ts): a package with a `binding.gyp` (and
//! no install script) allowed by `allowScripts` is built by `node-gyp rebuild` during install, with the node-gyp
//! Bit supplies - the PATH the install runs with has every directory holding a `node-gyp` removed.
//!
//! Translation notes:
//! - legacy installs `@pnpm.e2e/has-binding-gyp` from pnpm's registry-mock (Verdaccio, `NpmCiRegistry`); the package
//!   exists only there. Here a tiny in-process registry (`mock_registry`, plain HTTP on 127.0.0.1) serves a stand-in
//!   with the same name: a `binding.gyp` whose action writes `generated.js`, so the file exists only if node-gyp ran.
//!   The workspace's `.npmrc` points at it (legacy: `bit config set registry --local-track`).
//! - `pnpm-workspace.yaml`'s `storeDir` (a store of its own, so the build isn't restored from a side-effects cache)
//!   is written as legacy does.
//! - `remoteScopeWithDot` and `setPackageManager('teambit.dependencies/pnpm')` only shape the package manager /
//!   package names; bitx has its own installer.

use crate::common;

use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const GYP_PKG: &str = "@pnpm.e2e/has-binding-gyp";

const BINDING_GYP: &str = r#"{
  "targets": [
    {
      "target_name": "generate",
      "type": "none",
      "actions": [
        {
          "action_name": "generate",
          "inputs": [],
          "outputs": ["generated.js"],
          "action": ["node", "-e", "require('fs').writeFileSync('generated.js', 'module.exports = {}')"]
        }
      ]
    }
  ]
}
"#;

// ---------------------------------------------------------------- mock registry

/// One package of the mock registry: its name, version, package.json scripts and other files.
struct Pkg {
    name: &'static str,
    version: &'static str,
    scripts: Value,
    files: Vec<(&'static str, &'static str)>,
}

fn registry_packages() -> Vec<Pkg> {
    vec![Pkg {
        name: GYP_PKG,
        version: "1.0.0",
        scripts: json!({}),
        files: vec![("binding.gyp", BINDING_GYP)],
    }]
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

/// `pathWithoutNodeGyp()`: this process's PATH minus every directory with a `node-gyp` in it.
fn path_without_node_gyp() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // (the platform's separator: ';' on Windows)
    std::env::join_paths(std::env::split_paths(&path).filter(|dir| {
        !["node-gyp", "node-gyp.cmd"]
            .iter()
            .any(|bin| dir.join(bin).exists())
    }))
    .unwrap()
}

// ---------------------------------------------------------------- a dependency built by node-gyp

/// a dependency built by node-gyp › should run its install script through node-gyp
#[test]
fn dependency_is_built_through_node_gyp() {
    let h = ws_with_registry();
    h.write(
        "pnpm-workspace.yaml",
        &format!("storeDir: {}\n", h.path(".pnpm-store").display()),
    );
    add_dr_key(&h, "allowScripts", json!({ GYP_PKG: true }));
    let out = Command::new(bin())
        .current_dir(&h.ws)
        .args(["install", GYP_PKG])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("PATH", path_without_node_gyp())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // needs a C++ toolchain node-gyp can use: a machine without one (a Windows image whose Visual Studio the bundled
    // node-gyp doesn't know) can't build the package, whatever installs it - skipped there, failing on anything else
    if !out.status.success() && text.contains("Could not find any Visual Studio installation") {
        eprintln!("skipped: no C++ toolchain node-gyp can use on this machine");
        return;
    }
    assert!(out.status.success(), "install failed:\n{text}");
    // written by the gyp action in binding.gyp: only if `node-gyp rebuild` was found and ran (relative to the action's
    // directory: the package with make, its build/ with MSBuild on Windows)
    let generated = |dir: &str| {
        h.path(&format!("node_modules/{GYP_PKG}/{dir}generated.js"))
            .exists()
    };
    assert!(generated("") || (cfg!(windows) && generated("build/")));
}
