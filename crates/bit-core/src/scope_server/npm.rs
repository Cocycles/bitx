//! `bitx scope serve`'s npm registry API, under `/npm`: the scope's components as packages - each built version's
//! tarball the build pipeline stored with it (`scope_registry`, the same answer bitx's installer reads from a
//! `file://` remote) - and, when the server allows publishing, packages `npm publish` sent, kept in the scope
//! directory under `npm-packages/`. Plain npm, pnpm, yarn and bitx install from it with `registry=<url>/npm` (or a
//! scope's `@acme:registry=<url>/npm`).
//!
//! A package it doesn't hold is not found - or, with an uplink (`--uplink https://registry.npmjs.org`), redirected
//! there, so the registry can stand in front of npm and serve its own packages over npm's.
//!
//! Routes (a package name may be scoped; npm sends `@acme%2fpkg`, decoded before routing):
//! - `GET /npm/<name>`: the packument (`versions`, `dist-tags`, each version's `dist.tarball` and `dist.integrity`)
//! - `GET /npm/<name>/<version|tag>`: one version's manifest
//! - `GET /npm/<name>/-/<file>.tgz`: a tarball
//! - `GET /npm/-/package/<name>/dist-tags`, `GET /npm/-/ping`
//! - `PUT /npm/<name>` (`npm publish`), `PUT /npm/-/package/<name>/dist-tags/<tag>` (`npm dist-tag add`) and
//!   `PUT /npm/-/user/…` (`npm adduser` / `npm login`): only with publishing on

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha512};

use crate::install::scope_registry::ScopePackages;
use crate::ui::server::{Request, Response};

/// Where published packages live in the scope directory: `npm-packages/<name>/packument.json` and
/// `npm-packages/<name>/<version>.tgz`.
const PUBLISHED_DIR: &str = "npm-packages";

pub struct NpmApi {
    pub scope: String,
    pub dir: PathBuf,
    /// `npm publish` accepted (`--allow-publish`); otherwise the registry is read-only
    pub allow_publish: bool,
    /// a registry the packages this one doesn't hold are redirected to (`--uplink`), like a caching registry in
    /// front of npm; None: they're not found
    pub uplink: Option<String>,
    /// serializes publishes (a packument is read, merged and written)
    publish_lock: std::sync::Mutex<()>,
}

impl NpmApi {
    pub fn new(scope: &str, dir: &Path, allow_publish: bool, uplink: Option<String>) -> Self {
        let uplink = uplink.map(|u| u.trim_end_matches('/').to_string());
        Self {
            scope: scope.to_string(),
            dir: dir.to_path_buf(),
            allow_publish,
            uplink,
            publish_lock: std::sync::Mutex::new(()),
        }
    }

    /// A request under `/npm` (`rest`: the path after it); `base`: the registry's own URL, for tarball links.
    pub fn handle(&self, req: &Request, rest: &str, base: &str) -> Response {
        let segments: Vec<&str> = rest
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let result = match (req.method.as_str(), segments.as_slice()) {
            ("GET" | "HEAD", ["-", "ping"]) => Ok(Response::json(&json!({}))),
            ("GET" | "HEAD", ["-", "package", name @ ..]) if name.last() == Some(&"dist-tags") => {
                let name = name[..name.len() - 1].join("/");
                self.packument(&name, base)
                    .map(|p| p.map_or_else(not_found, |p| Response::json(&p["dist-tags"])))
            }
            ("PUT", ["-", "user", ..]) => Ok(self.add_user(req)),
            ("PUT", ["-", "package", rest @ ..])
                if rest.len() >= 3 && rest[rest.len() - 2] == "dist-tags" =>
            {
                let name = rest[..rest.len() - 2].join("/");
                self.set_dist_tag(&name, rest[rest.len() - 1], &req.body)
            }
            ("PUT", _) => match split_name(&segments) {
                Some((name, [])) => self.publish(&name, &req.body),
                _ => Ok(error(400, "a publish is PUT /npm/<package name>")),
            },
            ("GET" | "HEAD", _) => match split_name(&segments) {
                Some((name, [])) => self
                    .packument(&name, base)
                    .map(|p| p.map_or_else(|| self.elsewhere(rest), |p| Response::json(&p))),
                Some((name, ["-", file])) => self.tarball(&name, file).map(|r| {
                    if r.status == 404 {
                        self.elsewhere(rest)
                    } else {
                        r
                    }
                }),
                Some((name, [version])) => self.manifest(&name, version, base).map(|r| {
                    if r.status == 404 {
                        self.elsewhere(rest)
                    } else {
                        r
                    }
                }),
                _ => Ok(not_found()),
            },
            _ => Ok(error(405, "method not allowed")),
        };
        result.unwrap_or_else(|e| error(500, &format!("{e:#}")))
    }

    /// What this registry doesn't hold: redirected to the uplink (the same path there), else not found.
    fn elsewhere(&self, rest: &str) -> Response {
        match &self.uplink {
            Some(u) => Response::new(302, "text/plain; charset=utf-8", "")
                .with_header("Location", &format!("{u}{rest}")),
            None => not_found(),
        }
    }

    /// The package's packument: the scope component's built versions, then the published ones over them.
    fn packument(&self, name: &str, base: &str) -> Result<Option<Value>> {
        let mut meta = match ScopePackages::of_scope(&self.scope, &self.dir).packument(name)? {
            Some(p) => (*p).clone(),
            None => json!({ "name": name, "versions": {}, "dist-tags": {} }),
        };
        let published = self.published(name)?;
        if published.is_none() && meta["versions"].as_object().is_none_or(|v| v.is_empty()) {
            return Ok(None);
        }
        if let Some(p) = published {
            for (v, manifest) in p["versions"].as_object().into_iter().flatten() {
                meta["versions"][v] = manifest.clone();
            }
            for (tag, v) in p["dist-tags"].as_object().into_iter().flatten() {
                meta["dist-tags"][tag] = v.clone();
            }
            if let Some(t) = p.get("time") {
                meta["time"] = t.clone();
            }
        }
        meta["_id"] = json!(name);
        let unscoped = name.rsplit('/').next().unwrap_or(name);
        if let Some(versions) = meta["versions"].as_object_mut() {
            for (v, manifest) in versions.iter_mut() {
                manifest["dist"]["tarball"] = json!(format!("{base}/{name}/-/{unscoped}-{v}.tgz"));
            }
        }
        Ok(Some(meta))
    }

    fn manifest(&self, name: &str, version: &str, base: &str) -> Result<Response> {
        let Some(meta) = self.packument(name, base)? else {
            return Ok(not_found());
        };
        let v = meta["dist-tags"][version].as_str().unwrap_or(version);
        Ok(match meta["versions"].get(v) {
            Some(m) => Response::json(m),
            None => not_found(),
        })
    }

    fn tarball(&self, name: &str, file: &str) -> Result<Response> {
        let unscoped = name.rsplit('/').next().unwrap_or(name);
        let Some(version) = file
            .strip_prefix(&format!("{unscoped}-"))
            .and_then(|f| f.strip_suffix(".tgz"))
        else {
            return Ok(not_found());
        };
        let published = self.published_dir(name).join(format!("{version}.tgz"));
        if let Ok(bytes) = std::fs::read(&published) {
            return Ok(Response::new(200, "application/octet-stream", bytes));
        }
        match ScopePackages::of_scope(&self.scope, &self.dir).tarball(name, version) {
            Ok(Some(packed)) => Ok(Response::new(200, "application/octet-stream", packed.bytes)),
            Ok(None) => Ok(not_found()),
            Err(e) => Ok(error(404, &format!("{e:#}"))),
        }
    }

    /// `npm publish`'s body: the package's metadata with the new version, its dist-tags and the tarball (base64 in
    /// `_attachments`). A version already there is refused, as npm's registry does.
    fn publish(&self, name: &str, body: &[u8]) -> Result<Response> {
        if !self.allow_publish {
            return Ok(error(403, crate::cmds!("this registry is read-only: start it with `{BIT} scope serve --allow-publish` to accept npm publish")));
        }
        let doc: Value = serde_json::from_slice(body).context("the publish body isn't JSON")?;
        if doc["name"].as_str().is_some_and(|n| n != name) {
            return Ok(error(
                400,
                &format!(
                    "the package's name ({}) isn't the one in the URL ({name})",
                    doc["name"]
                ),
            ));
        }
        let _guard = self.publish_lock.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.published_dir(name);
        let mut stored = self.published(name)?.unwrap_or_else(
            || json!({ "name": name, "versions": {}, "dist-tags": {}, "time": {} }),
        );
        let owned = ScopePackages::of_scope(&self.scope, &self.dir).packument(name)?;
        let attachments = doc["_attachments"].as_object().cloned().unwrap_or_default();
        let versions = doc["versions"].as_object().cloned().unwrap_or_default();
        if versions.is_empty() {
            // (npm's unpublish and deprecate also PUT the packument: not supported)
            return Ok(error(400, "nothing to publish: the body has no versions"));
        }
        let now = crate::export::iso_now();
        for (version, manifest) in &versions {
            if stored["versions"].get(version).is_some()
                || owned
                    .as_ref()
                    .is_some_and(|o| o["versions"].get(version).is_some())
            {
                return Ok(error(
                    403,
                    &format!(
                        "cannot publish over the previously published version {name}@{version}"
                    ),
                ));
            }
            let unscoped = name.rsplit('/').next().unwrap_or(name);
            let attachment = attachments
                .get(&format!("{unscoped}-{version}.tgz"))
                .or_else(|| attachments.get(&format!("{name}-{version}.tgz")))
                .or_else(|| attachments.values().next())
                .ok_or_else(|| anyhow!("{name}@{version}: the publish body has no tarball"))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(attachment["data"].as_str().unwrap_or_default())
                .context("the tarball isn't base64")?;
            let integrity = format!(
                "sha512-{}",
                base64::engine::general_purpose::STANDARD.encode(Sha512::digest(&bytes))
            );
            if let Some(claimed) = manifest["dist"]["integrity"]
                .as_str()
                .filter(|c| c.starts_with("sha512-"))
            {
                if claimed != integrity {
                    bail!("{name}@{version}: the tarball doesn't match its dist.integrity");
                }
            }
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join(format!("{version}.tgz")), &bytes)?;
            let mut manifest = manifest.clone();
            manifest["dist"]["integrity"] = json!(integrity);
            manifest["dist"]["shasum"] = json!(crate::hash::sha1_hex(&bytes));
            stored["versions"][version] = manifest;
            stored["time"][version] = json!(now);
        }
        for (tag, v) in doc["dist-tags"].as_object().into_iter().flatten() {
            stored["dist-tags"][tag] = v.clone();
        }
        std::fs::write(
            dir.join("packument.json"),
            serde_json::to_vec_pretty(&stored)?,
        )?;
        crate::progress::log(&format!(
            "scope serve: published {name}@{}",
            versions.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
        Ok(Response::new(
            201,
            "application/json; charset=utf-8",
            serde_json::to_vec(&json!({ "ok": true, "id": name }))?,
        ))
    }

    /// `npm dist-tag add <name>@<version> <tag>`: the body is the version, a JSON string. Only for a published
    /// package (a scope component's tags are its own).
    fn set_dist_tag(&self, name: &str, tag: &str, body: &[u8]) -> Result<Response> {
        if !self.allow_publish {
            return Ok(error(403, "this registry is read-only"));
        }
        let version: String =
            serde_json::from_slice(body).context("the dist-tag body isn't a JSON string")?;
        let _guard = self.publish_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(mut stored) = self.published(name)? else {
            return Ok(not_found());
        };
        if stored["versions"].get(&version).is_none() {
            return Ok(error(
                404,
                &format!("{name}@{version} isn't published here"),
            ));
        }
        stored["dist-tags"][tag] = json!(version);
        std::fs::write(
            self.published_dir(name).join("packument.json"),
            serde_json::to_vec_pretty(&stored)?,
        )?;
        Ok(Response::new(
            201,
            "application/json; charset=utf-8",
            serde_json::to_vec(&json!({ "ok": true }))?,
        ))
    }

    /// `npm adduser` / `npm login` against a publishing registry: any user is welcome (no auth in this server).
    fn add_user(&self, req: &Request) -> Response {
        if !self.allow_publish {
            return error(403, "this registry is read-only");
        }
        let user = serde_json::from_slice::<Value>(&req.body)
            .ok()
            .and_then(|v| v["name"].as_str().map(String::from))
            .unwrap_or_else(|| "anonymous".into());
        Response::new(
            201,
            "application/json; charset=utf-8",
            serde_json::to_vec(
                &json!({ "ok": true, "id": format!("org.couchdb.user:{user}"), "token": "local" }),
            )
            .unwrap_or_default(),
        )
    }

    fn published_dir(&self, name: &str) -> PathBuf {
        self.dir.join(PUBLISHED_DIR).join(name)
    }

    fn published(&self, name: &str) -> Result<Option<Value>> {
        // (a name can't climb out of the published packages' directory)
        if name
            .split('/')
            .any(|s| s == ".." || s == "." || s.is_empty())
        {
            return Ok(None);
        }
        match std::fs::read(self.published_dir(name).join("packument.json")) {
            Ok(b) => Ok(Some(
                serde_json::from_slice(&b)
                    .with_context(|| format!("{}'s stored packument", name))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// `@scope/name/rest…` or `name/rest…` → (package name, rest); None for an invalid name.
fn split_name<'a>(segments: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    let (name, rest) = match segments.first()? {
        s if s.starts_with('@') => (format!("{}/{}", s, segments.get(1)?), &segments[2..]),
        s => (s.to_string(), &segments[1..]),
    };
    let valid = name
        .split('/')
        .all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains('\\'));
    valid.then_some((name, rest))
}

fn not_found() -> Response {
    error(404, "not found")
}

fn error(status: u16, message: &str) -> Response {
    let mut m = Map::new();
    m.insert("error".into(), json!(message));
    Response::new(
        status,
        "application/json; charset=utf-8",
        serde_json::to_vec(&Value::Object(m)).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_from_paths() {
        assert_eq!(
            split_name(&["@acme", "pkg"]),
            Some(("@acme/pkg".to_string(), &[][..]))
        );
        assert_eq!(
            split_name(&["pkg", "-", "pkg-1.0.0.tgz"]),
            Some(("pkg".to_string(), &["-", "pkg-1.0.0.tgz"][..]))
        );
        assert_eq!(split_name(&["@acme"]), None);
        assert_eq!(split_name(&[".."]), None);
    }
}
