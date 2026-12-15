//! Servers a case starts, each on its own free 127.0.0.1 port and stopped when the case ends: `bitx scope serve` on
//! one of the case's bare scopes (a remote over HTTP, as legacy's e2e serves one with `bit start`), and a local npm
//! registry (`bitx scope serve --allow-publish` on a scope of its own: legacy's `NpmCiRegistry`, Verdaccio) that
//! packages are published to - fixtures (`Package`), pnpm's registry-mock packages (`pnpm_e2e`), stand-ins for
//! bit.cloud's packages (`standins`) and the components a tag pipeline publishes. Nothing reaches npmjs or
//! bit.cloud through them: the registry serves only what was published to it.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use super::{bin, json, Helper, Value};

/// A running `bitx scope serve`: killed when dropped.
pub struct ScopeServer {
    child: Child,
    /// `http://127.0.0.1:<port>`
    pub url: String,
    pub dir: PathBuf,
}

impl Drop for ScopeServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Start `bitx scope serve <dir> --port 0` (with `extra` flags) as the case's HOME; its URL is the first line it
/// prints.
pub fn start_scope_server(h: &Helper, dir: &Path, extra: &[&str]) -> ScopeServer {
    let mut child = Command::new(bin())
        .current_dir(dir)
        .args(["scope", "serve", "--port", "0"])
        .args(extra)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_BIT_CLOUD", "off")
        .env_remove("BITX_DEBUG")
        .env(
            "NPM_CONFIG_GLOBALCONFIG",
            h.root.join("home").join(".npm-globalconfig"),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("starting bitx scope serve");
    let mut line = String::new();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    // keep reading what it prints after the URL: a closed pipe would end the server at its next line
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let url = line
        .split_whitespace()
        .find(|w| w.starts_with("http://"))
        .unwrap_or_else(|| panic!("bitx scope serve didn't print its URL: {line:?}"))
        .to_string();
    ScopeServer {
        child,
        url,
        dir: dir.to_path_buf(),
    }
}

impl Helper {
    /// The bare scope `name` (created on first use, as `remote`) served over HTTP and connected to this workspace by
    /// its URL (`bitx remote add <url>`) instead of its directory.
    pub fn serve_remote(&self, name: &str) -> ScopeServer {
        let dir = self.remote(name);
        let server = start_scope_server(self, &dir, &[]);
        self.connect_url(name, &server.url);
        server
    }

    /// Point this workspace's scope.json at `url` as the remote `name` (what `bitx remote add <url>` writes).
    pub fn connect_url(&self, name: &str, url: &str) {
        let p = self.ws.join(".bit").join("scope.json");
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        v["remotes"][name] = Value::String(url.to_string());
        fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    }

    /// A local npm registry for this case (legacy's `NpmCiRegistry`): `scopes` (like `@ci`) routed to it in the
    /// case's `~/.npmrc` with a token, so bitx, npm and pnpm install from it and publish to it.
    pub fn npm_registry(&self, scopes: &[&str]) -> NpmRegistry {
        self.start_npm_registry(scopes, &[])
    }

    /// `npm_registry` in front of npm (`--uplink`): what it doesn't hold redirects to registry.npmjs.org, so a case
    /// routing a whole scope here (`@teambit`, for the stand-ins) still installs that scope's npm packages.
    pub fn npm_registry_over_npm(&self, scopes: &[&str]) -> NpmRegistry {
        self.start_npm_registry(scopes, &["--uplink", "https://registry.npmjs.org"])
    }

    fn start_npm_registry(&self, scopes: &[&str], extra: &[&str]) -> NpmRegistry {
        let reg = self.extra_npm_registry("npm-registry", extra);
        // its token, for npm publish (npm wants one; the registry takes any)
        reg.npmrc_lines(self, &[]);
        for s in scopes {
            reg.route_scope(self, s);
        }
        reg
    }

    /// Another npm registry (`bitx scope serve --allow-publish` on the bare scope `name`, with `extra` flags), not
    /// routed anywhere: a case points bitx at it itself (an .npmrc line, or `BITX_NPM_REGISTRY_URL` /
    /// `BITX_BIT_REGISTRY_URL` to stand in for npm's or bit.cloud's registry).
    pub fn extra_npm_registry(&self, name: &str, extra: &[&str]) -> NpmRegistry {
        let dir = self.root.join(format!("{name}-scope"));
        if !dir.exists() {
            fs::create_dir_all(&dir).unwrap();
            let out = Command::new(bin())
                .current_dir(&dir)
                .args(["init", "--bare", name])
                .env("HOME", self.root.join("home"))
                .env("USERPROFILE", self.root.join("home"))
                .env(
                    "LOCALAPPDATA",
                    self.root.join("home").join("AppData").join("Local"),
                )
                .env("CI", "1")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "bit init --bare {name} failed:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let mut flags = vec!["--allow-publish"];
        flags.extend_from_slice(extra);
        let server = start_scope_server(self, &dir, &flags);
        let url = format!("{}/npm", server.url);
        // (a registry that requires a token is published to with it)
        let token = extra
            .iter()
            .position(|f| *f == "--require-token")
            .and_then(|i| extra.get(i + 1))
            .map(|t| t.to_string());
        NpmRegistry { url, server, token }
    }
}

/// The case's npm registry (see `Helper::npm_registry`).
pub struct NpmRegistry {
    /// `http://127.0.0.1:<port>/npm`: what an .npmrc names
    pub url: String,
    pub server: ScopeServer,
    /// the token it requires (`--require-token`), sent with what the case publishes
    pub token: Option<String>,
}

/// A package to publish: package.json fields over `{name, version, main: index.js}`, and its files (an `index.js`
/// exporting nothing unless given).
/// The default env's (teambit.harmony/node) forced dev packages and the versions its policy sets.
pub const DEFAULT_ENV_TYPES: [(&str, &str); 2] =
    [("@types/jest", "26.0.20"), ("@types/node", "22.10.5")];

pub struct Package {
    pub name: String,
    pub version: String,
    pub manifest: Value,
    pub files: Vec<(String, String)>,
    /// the dist-tag it's published under (`latest` by default)
    pub tag: String,
}

impl Package {
    pub fn new(name: &str, version: &str) -> Self {
        Package {
            name: name.into(),
            version: version.into(),
            manifest: json!({}),
            files: Vec::new(),
            tag: "latest".into(),
        }
    }

    /// package.json fields (merged over the defaults)
    pub fn manifest(mut self, fields: Value) -> Self {
        self.manifest = fields;
        self
    }

    pub fn file(mut self, path: &str, content: &str) -> Self {
        self.files.push((path.into(), content.into()));
        self
    }

    pub fn tag(mut self, tag: &str) -> Self {
        self.tag = tag.into();
        self
    }

    fn package_json(&self) -> Value {
        let mut m = json!({ "name": self.name, "version": self.version, "main": "index.js" });
        for (k, v) in self.manifest.as_object().into_iter().flatten() {
            m[k] = v.clone();
        }
        m
    }
}

impl NpmRegistry {
    /// `@scope:registry=<url>` (and the registry's token) in the case's `~/.npmrc`: bitx, npm and pnpm resolve the
    /// scope's packages from here.
    pub fn route_scope(&self, h: &Helper, scope: &str) {
        // (with its trailing slash: npm matches a registry's token by the URL's directory)
        self.npmrc_lines(h, &[format!("{scope}:registry={}/", self.url)]);
    }

    /// Every package from here (`registry=<url>`): nothing else is reachable then.
    pub fn route_all(&self, h: &Helper) {
        self.npmrc_lines(h, &[format!("registry={}/", self.url)]);
    }

    fn npmrc_lines(&self, h: &Helper, lines: &[String]) {
        let p = h.root.join("home").join(".npmrc");
        let mut src = fs::read_to_string(&p).unwrap_or_default();
        let auth = format!("{}/:_authToken=local", self.url.trim_start_matches("http:"));
        for l in lines.iter().chain(std::iter::once(&auth)) {
            if !src.lines().any(|x| x == l) {
                src.push_str(l);
                src.push('\n');
            }
        }
        fs::write(p, src).unwrap();
    }

    /// Publish `pkg` (what `npm publish` sends: the manifest, its dist-tag and the tarball).
    pub fn publish(&self, h: &Helper, pkg: &Package) {
        let tgz = pack(h, pkg);
        self.publish_tarball(&pkg.package_json(), &tgz, &pkg.tag);
    }

    /// Publish a packed tarball whose package.json is `manifest`.
    pub fn publish_tarball(&self, manifest: &Value, tgz: &[u8], tag: &str) {
        let name = manifest["name"].as_str().unwrap();
        let version = manifest["version"].as_str().unwrap();
        let unscoped = name.rsplit('/').next().unwrap();
        let body = json!({
            "_id": name,
            "name": name,
            "dist-tags": { tag: version },
            "versions": { version: manifest },
            "_attachments": { format!("{unscoped}-{version}.tgz"): { "content_type": "application/octet-stream", "data": base64(tgz), "length": tgz.len() } },
        });
        let (status, text) = http_as(
            &self.url,
            "PUT",
            &format!("/{}", name.replace('/', "%2f")),
            &serde_json::to_vec(&body).unwrap(),
            self.token.as_deref(),
        );
        assert!(
            status == 201,
            "publishing {name}@{version}: HTTP {status} {text}"
        );
    }

    /// Stubs of the default env's forced dev packages (teambit.harmony/node's `@types/jest`, `@types/node`), which
    /// every component with no env configured asks for: a case's registry that every package comes from serves them.
    /// (each with an index.d.ts, as a type library TypeScript loads from node_modules/@types)
    pub fn publish_default_env_types(&self, h: &Helper) {
        for (name, version) in DEFAULT_ENV_TYPES {
            // (once: a case may set its registry up more than once)
            if self
                .packument(name)
                .is_some_and(|p| p["versions"].get(version).is_some())
            {
                continue;
            }
            self.publish(
                h,
                &Package::new(name, version)
                    .manifest(json!({ "types": "index.d.ts" }))
                    .file("index.d.ts", "export {};\n"),
            );
        }
    }

    /// The registry's packument of `name` (None: it doesn't serve the package).
    pub fn packument(&self, name: &str) -> Option<Value> {
        let (status, text) = http_as(
            &self.url,
            "GET",
            &format!("/{name}"),
            b"",
            self.token.as_deref(),
        );
        (status == 200).then(|| serde_json::from_str(&text).unwrap())
    }
}

/// `package/…` of `pkg`, gzipped (the `tar` command, as `npm pack` lays it out).
fn pack(h: &Helper, pkg: &Package) -> Vec<u8> {
    let flat = format!("{}-{}", pkg.name.replace(['/', '@'], "_"), pkg.version);
    let dir = h.root.join("packages").join(&flat);
    let src = dir.join("package");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("package.json"),
        serde_json::to_string_pretty(&pkg.package_json()).unwrap(),
    )
    .unwrap();
    if !pkg.files.iter().any(|(p, _)| p == "index.js") {
        fs::write(src.join("index.js"), "module.exports = {};\n").unwrap();
    }
    for (path, content) in &pkg.files {
        let p = src.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }
    let tgz = dir.join("package.tgz");
    let ok = Command::new("tar")
        .arg("-czf")
        .arg(&tgz)
        .arg("-C")
        .arg(&dir)
        .arg("package")
        .env("COPYFILE_DISABLE", "1")
        .status()
        .unwrap();
    assert!(ok.success(), "packing {}", pkg.name);
    fs::read(tgz).unwrap()
}

/// One HTTP/1.1 request to `base` + `path` (Connection: close): (status, body).
pub fn http(base: &str, method: &str, path: &str, body: &[u8]) -> (u16, String) {
    http_as(base, method, path, body, None)
}

/// `http` with `Authorization: Bearer <token>` when given.
pub fn http_as(
    base: &str,
    method: &str,
    path: &str,
    body: &[u8],
    token: Option<&str>,
) -> (u16, String) {
    let rest = base.strip_prefix("http://").unwrap();
    let (host, prefix) = rest
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    let mut s = TcpStream::connect(host).unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let head = format!("{method} {prefix}{path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// pnpm's registry-mock packages (`@pnpm/registry-mock`'s `@pnpm.e2e/*`, which legacy's `NpmCiRegistry` serves),
/// generated: each version with the dependencies, peers, optional dependencies, scripts and bins registry-mock
/// gives it, its code a stub. `names` are published with every package they depend on.
pub fn pnpm_e2e(names: &[&str]) -> Vec<Package> {
    let mut wanted: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let mut out: Vec<Package> = Vec::new();
    while let Some(name) = wanted.pop() {
        if out.iter().any(|p| p.name == name) {
            continue;
        }
        let versions = pnpm_e2e_versions(&name);
        assert!(
            !versions.is_empty(),
            "{name} isn't one of the generated registry-mock packages"
        );
        for (version, manifest) in versions {
            for field in ["dependencies", "optionalDependencies"] {
                for dep in manifest[field]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(d, _)| d.clone())
                {
                    if dep.starts_with("@pnpm.e2e/") {
                        wanted.push(dep);
                    }
                }
            }
            let mut pkg = Package::new(&name, version).manifest(manifest.clone());
            if name == "@pnpm.e2e/hello-world-js-bin" {
                pkg = pkg.file(
                    "index.js",
                    "#!/usr/bin/env node\nconsole.log('Hello world!')\n",
                );
            }
            if name == "@pnpm.e2e/pre-and-postinstall-scripts-example" {
                pkg = pkg.file("create.js", "'use strict'\nconst fs = require('fs')\n\nfs.writeFileSync(process.argv[2] + '.js', 'module.exports = function () {}\\n', 'utf8')\n");
            }
            out.push(pkg);
        }
    }
    // the highest version is published last: it's `latest` (registry-mock's own dist-tags; a case moves them)
    out
}

/// The versions registry-mock has of `name`, oldest first: (version, package.json fields).
fn pnpm_e2e_versions(name: &str) -> Vec<(&'static str, Value)> {
    let short = name.strip_prefix("@pnpm.e2e/").unwrap_or(name);
    let same = |versions: &[&'static str], fields: Value| {
        versions
            .iter()
            .map(|v| (*v, fields.clone()))
            .collect::<Vec<_>>()
    };
    match short {
        "foo" => same(
            &[
                "1.0.0", "1.1.0", "1.2.0", "1.3.0", "2.0.0", "100.0.0", "100.1.0",
            ],
            json!({}),
        ),
        "bar" => same(&["100.0.0", "100.1.0"], json!({})),
        "peer-a" => same(&["1.0.0", "1.0.1"], json!({})),
        "peer-b" => same(&["1.0.0"], json!({})),
        "peer-c" => same(&["1.0.0", "1.0.1", "2.0.0"], json!({})),
        "dep-of-pkg-with-1-dep" => same(&["100.0.0", "100.1.0", "101.0.0"], json!({})),
        "pkg-with-1-dep" => same(
            &["100.0.0", "100.1.0"],
            json!({ "dependencies": { "@pnpm.e2e/dep-of-pkg-with-1-dep": "^100.0.0" } }),
        ),
        "parent-of-pkg-with-1-dep" => same(
            &["1.0.0"],
            json!({ "dependencies": { "@pnpm.e2e/pkg-with-1-dep": "^100.0.0" } }),
        ),
        "abc" => same(
            &["1.0.0", "2.0.0"],
            json!({
                "dependencies": { "@pnpm.e2e/dep-of-pkg-with-1-dep": "100.0.0" },
                "peerDependencies": { "@pnpm.e2e/peer-a": "^1.0.0", "@pnpm.e2e/peer-b": "^1.0.0", "@pnpm.e2e/peer-c": "^1.0.0" },
            }),
        ),
        "pkg-with-good-optional" => same(
            &["1.0.0"],
            json!({
                "dependencies": { "@pnpm.e2e/dep-of-pkg-with-1-dep": "*", "is-positive": "1.0.0" },
                "optionalDependencies": { "is-positive": "1.0.0" },
            }),
        ),
        "has-binding-gyp" => same(
            &["1.0.0"],
            json!({ "scripts": { "install": "node-gyp rebuild" } }),
        ),
        "failing-postinstall" => same(
            &["1.0.0"],
            json!({ "scripts": { "postinstall": "echo hello && echo world && exit 1" } }),
        ),
        "hello-world-js-bin" => same(
            &["0.0.0", "1.0.0"],
            json!({ "bin": { "hello-world-js-bin": "index.js" } }),
        ),
        "pre-and-postinstall-scripts-example" => same(
            &["1.0.0", "2.0.0"],
            json!({
                "dependencies": { "@pnpm.e2e/hello-world-js-bin": "1.0.0" },
                "scripts": {
                    "prepare": "node create generated-by-prepare",
                    "preinstall": "hello-world-js-bin && node create generated-by-preinstall",
                    "install": "echo Hi",
                    "postinstall": "hello-world-js-bin && node create generated-by-postinstall",
                },
            }),
        ),
        _ => Vec::new(),
    }
}

impl NpmRegistry {
    /// Publish pnpm's registry-mock packages `names` (and what they depend on: `pnpm_e2e`), and route `@pnpm.e2e` here.
    pub fn publish_pnpm_e2e(&self, h: &Helper, names: &[&str]) {
        self.route_scope(h, "@pnpm.e2e");
        for p in pnpm_e2e(names) {
            if self
                .packument(&p.name)
                .is_some_and(|m| m["versions"].get(&p.version).is_some())
            {
                continue;
            }
            self.publish(h, &p);
        }
    }

    /// Move a dist-tag (`addDistTag` of registry-mock): `npm dist-tag add <name>@<version> <tag>`.
    pub fn add_dist_tag(&self, name: &str, version: &str, tag: &str) {
        let (status, text) = http(
            &self.url,
            "PUT",
            &format!("/-/package/{}/dist-tags/{tag}", name.replace('/', "%2f")),
            format!("\"{version}\"").as_bytes(),
        );
        assert!(
            status == 201 || status == 200,
            "dist-tag {name}@{version} {tag}: HTTP {status} {text}"
        );
    }
}
