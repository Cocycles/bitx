//! A manifest-mode workspace's units as `bitx status` lists them: each package's (or crate's) manifest version,
//! what kind of unit it is, the size of its public API, who in the workspace uses it, and whether it changed.
//!
//! The kind (library, app, service) is a label read from evidence, with the reason recorded: it changes nothing
//! anywhere else.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::models::ComponentId;
use crate::status::StatusReport;
use crate::workspace::Workspace;

pub const LIBRARY: &str = "library";
pub const APP: &str = "app";
pub const SERVICE: &str = "service";

/// npm packages that make a package a server
const NPM_SERVERS: &[&str] = &[
    "express",
    "fastify",
    "koa",
    "hono",
    "@nestjs/core",
    "@apollo/server",
    "apollo-server",
    "@grpc/grpc-js",
];
/// crates that make a crate a server
const RUST_SERVERS: &[&str] = &["axum", "actix-web", "rocket", "tonic", "warp"];
/// Python distributions that make a project a server
const PYTHON_SERVERS: &[&str] = &[
    "fastapi",
    "flask",
    "django",
    "starlette",
    "litestar",
    "aiohttp",
    "tornado",
    "sanic",
    "grpcio",
    "quart",
    "falcon",
];
/// npm packages that alone make a package a runnable app
const NPM_APPS: &[&str] = &[
    "next",
    "expo",
    "react-native",
    "electron",
    "astro",
    "nuxt",
    "@sveltejs/kit",
];

/// What kind of unit a package or crate is, and why. `kind` is None when nothing says: show `manifest_type` then.
#[derive(Debug, Clone, PartialEq)]
pub struct KindInfo {
    pub kind: Option<&'static str>,
    pub reason: String,
    /// `package` (npm, pnpm, Yarn, Bun), `crate` (Cargo) or `project` (Python)
    pub manifest_type: &'static str,
}

impl KindInfo {
    /// What status shows: the kind, else the manifest type (never a guess).
    pub fn label(&self) -> &'static str {
        self.kind.unwrap_or(self.manifest_type)
    }
}

fn declared(v: Option<&str>) -> Option<&'static str> {
    match v? {
        "library" => Some(LIBRARY),
        "app" => Some(APP),
        "service" => Some(SERVICE),
        _ => None,
    }
}

/// The kind the folder a unit lives in names: `apps/…`, `services/…`, `packages/…`, `libs/…` (any level of `rel`).
fn folder_kind(rel: &str) -> Option<(&'static str, &'static str)> {
    let parts: Vec<&str> = rel.split('/').collect();
    // (the unit's own directory name isn't a folder it lives in)
    parts
        .iter()
        .take(parts.len().saturating_sub(1))
        .rev()
        .find_map(|p| match *p {
            "apps" | "app" => Some((APP, "apps/")),
            "services" | "service" => Some((SERVICE, "services/")),
            "packages" => Some((LIBRARY, "packages/")),
            "libs" | "lib" => Some((LIBRARY, "libs/")),
            _ => None,
        })
}

fn importers_reason(importers: usize) -> String {
    format!(
        "imported by {importers} workspace unit{}",
        if importers == 1 { "" } else { "s" }
    )
}

/// The kind of the unit at `dir` (`rel`: its path in the workspace, `/` separated), with `importers` workspace
/// units depending on it. Precedence: a declaration in its manifest; a server framework (service); a frontend or
/// runnable framework, an npm `bin`, a binary-only crate (app); an entry point other units import (library); the
/// folder it lives in; an entry point alone (library). Nothing: no kind.
pub fn detect_kind(dir: &Path, rel: &str, importers: usize) -> KindInfo {
    if let Ok(src) = std::fs::read_to_string(dir.join("package.json")) {
        let pj: Value = serde_json::from_str(crate::workspace::manifest::strip_bom(&src))
            .unwrap_or(Value::Null);
        // a Vite app: vite and the index.html it serves, at the package's root (a library built with vite has none) -
        // unless its package.json says otherwise
        let has_vite = ["dependencies", "devDependencies"]
            .iter()
            .any(|f| pj[*f].get("vite").is_some());
        if has_vite
            && pj["bit"]["kind"].is_null()
            && dir.join("index.html").is_file()
            && npm_kind(&pj, rel, importers).kind != Some(SERVICE)
        {
            return KindInfo {
                kind: Some(APP),
                reason: "depends on vite, serves index.html".into(),
                manifest_type: "package",
            };
        }
        return npm_kind(&pj, rel, importers);
    }
    // a crate, a Python project, a Java module: its core env's
    if let Some(t) = crate::toolchain::Toolchain::of_dir(dir) {
        return crate::core_envs::of(t).kind(dir, rel, importers);
    }
    KindInfo {
        kind: None,
        reason: "no manifest".into(),
        manifest_type: "package",
    }
}

pub fn npm_kind(pj: &Value, rel: &str, importers: usize) -> KindInfo {
    let info = |kind: Option<&'static str>, reason: String| KindInfo {
        kind,
        reason,
        manifest_type: "package",
    };
    if let Some(k) = declared(pj["bit"]["kind"].as_str()) {
        return info(Some(k), "declared in package.json (bit.kind)".into());
    }
    let deps = |section: &str| -> Vec<String> {
        pj[section]
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let runtime = deps("dependencies");
    let all: Vec<String> = runtime
        .iter()
        .cloned()
        .chain(deps("devDependencies"))
        .collect();
    // a library may develop against a server or a framework, or name one as a peer: what it runs with is its
    // dependencies (an app's bundler and framework CLI are often dev ones)
    if let Some(s) = runtime.iter().find(|d| NPM_SERVERS.contains(&d.as_str())) {
        return info(Some(SERVICE), format!("depends on {s}"));
    }
    let app_framework = all
        .iter()
        .find(|d| NPM_APPS.contains(&d.as_str()) || d.starts_with("@remix-run/"));
    if let Some(f) = app_framework {
        // expo / react-native / next as a dependency of a library would be a peer: dependencies and dev ones here
        return info(Some(APP), format!("depends on {f}"));
    }
    if all.iter().any(|d| d == "@react-router/dev") {
        return info(Some(APP), "depends on @react-router/dev".to_string());
    }
    if runtime.iter().any(|d| d == "react-dom") {
        if let Some(b) = all.iter().find(|d| *d == "vite" || *d == "webpack") {
            return info(Some(APP), format!("depends on react-dom and {b}"));
        }
    }
    if !pj["bin"].is_null() {
        return info(Some(APP), "has a bin".into());
    }
    let entry = ["exports", "main", "module", "types", "typings"]
        .into_iter()
        .find(|k| !pj[*k].is_null());
    if let (Some(_), true) = (entry, importers > 0) {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    if let Some((k, folder)) = folder_kind(rel) {
        return info(Some(k), format!("in {folder}"));
    }
    if let Some(e) = entry {
        return info(Some(LIBRARY), format!("has an entry point ({e})"));
    }
    if importers > 0 {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    info(None, "no signal".into())
}

/// `has_lib` / `has_bin`: src/lib.rs, src/main.rs (or src/bin/) exist.
pub fn cargo_kind(
    toml: &toml::Value,
    rel: &str,
    importers: usize,
    has_lib: bool,
    has_bin: bool,
) -> KindInfo {
    let info = |kind: Option<&'static str>, reason: String| KindInfo {
        kind,
        reason,
        manifest_type: "crate",
    };
    let bit = toml
        .get("package")
        .and_then(|p| p.get("metadata"))
        .and_then(|m| m.get("bit"));
    if let Some(k) = declared(bit.and_then(|b| b.get("kind")).and_then(|k| k.as_str())) {
        return info(
            Some(k),
            "declared in Cargo.toml (package.metadata.bit.kind)".into(),
        );
    }
    let deps: Vec<&str> = toml
        .get("dependencies")
        .and_then(|d| d.as_table())
        .map(|t| t.keys().map(|k| k.as_str()).collect())
        .unwrap_or_default();
    if let Some(s) = deps.iter().find(|d| RUST_SERVERS.contains(d)) {
        return info(Some(SERVICE), format!("depends on {s}"));
    }
    let lib = has_lib || toml.get("lib").is_some();
    let bin = has_bin
        || toml
            .get("bin")
            .and_then(|b| b.as_array())
            .is_some_and(|a| !a.is_empty());
    if bin && !lib {
        return info(Some(APP), "a binary crate (no lib.rs)".into());
    }
    if lib && importers > 0 {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    if let Some((k, folder)) = folder_kind(rel) {
        return info(Some(k), format!("in {folder}"));
    }
    if lib {
        return info(Some(LIBRARY), "a library crate (lib.rs)".into());
    }
    info(None, "no signal".into())
}

/// A Python project's kind. `importable`: it has a package or module to import (not just a script).
pub fn python_kind(v: &toml::Value, rel: &str, importers: usize, importable: bool) -> KindInfo {
    let info = |kind: Option<&'static str>, reason: String| KindInfo {
        kind,
        reason,
        manifest_type: "project",
    };
    if let Some(k) = declared(
        crate::python::bit_settings(v)
            .and_then(|b| b.get("kind"))
            .and_then(|k| k.as_str()),
    ) {
        return info(Some(k), "declared in pyproject.toml (tool.bit.kind)".into());
    }
    // the distributions it depends on: PEP 508 requirements' names, Poetry's keys
    let requirement_name = |r: &str| -> String {
        r.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .replace('_', "-")
    };
    let mut deps: Vec<String> = v
        .get("project")
        .and_then(|p| p.get("dependencies"))
        .and_then(|d| d.as_array())
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .map(requirement_name)
        .collect();
    deps.extend(
        v.get("tool")
            .and_then(|t| t.get("poetry"))
            .and_then(|p| p.get("dependencies"))
            .and_then(|d| d.as_table())
            .into_iter()
            .flatten()
            .map(|(k, _)| k.to_ascii_lowercase().replace('_', "-")),
    );
    if let Some(s) = deps.iter().find(|d| PYTHON_SERVERS.contains(&d.as_str())) {
        return info(Some(SERVICE), format!("depends on {s}"));
    }
    let scripts = v
        .get("project")
        .and_then(|p| p.get("scripts"))
        .or_else(|| v.get("tool")?.get("poetry")?.get("scripts"))
        .and_then(|s| s.as_table())
        .is_some_and(|t| !t.is_empty());
    if importable && importers > 0 {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    if scripts {
        return info(Some(APP), "has scripts (project.scripts)".into());
    }
    if let Some((k, folder)) = folder_kind(rel) {
        return info(Some(k), format!("in {folder}"));
    }
    if importable {
        return info(Some(LIBRARY), "an importable package".into());
    }
    info(None, "no signal".into())
}

/// A Java module's kind.
pub fn java_kind(dir: &Path, rel: &str, importers: usize) -> KindInfo {
    let info = |kind: Option<&'static str>, reason: String| KindInfo {
        kind,
        reason,
        manifest_type: "module",
    };
    if let Some(k) = declared(crate::java::bit_setting(dir, "kind").as_deref()) {
        let file = if dir.join(crate::java::POM).is_file() {
            "pom.xml (bit.kind property)"
        } else {
            "gradle.properties (bit.kind)"
        };
        return info(Some(k), format!("declared in {file}"));
    }
    if let Some((k, why)) = crate::java::kind_signal(dir).filter(|(k, _)| *k == SERVICE) {
        return info(Some(k), why);
    }
    if importers > 0 {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    if let Some((k, why)) = crate::java::kind_signal(dir) {
        return info(Some(k), why);
    }
    if let Some((k, folder)) = folder_kind(rel) {
        return info(Some(k), format!("in {folder}"));
    }
    if dir.join("src/main").is_dir() {
        return info(Some(LIBRARY), "a library module (src/main)".into());
    }
    info(None, "no signal".into())
}

/// A Go module's kind: a main package serving (a server framework, `ListenAndServe`) makes a service, a main package
/// alone an app; importable packages a library.
pub fn go_kind(dir: &Path, rel: &str, importers: usize) -> KindInfo {
    let info = |kind: Option<&'static str>, reason: String| KindInfo {
        kind,
        reason,
        manifest_type: "module",
    };
    if let Some(k) = declared(crate::go::bit_setting(dir, "kind").as_deref()) {
        return info(Some(k), "declared in go.mod (// bit.kind)".into());
    }
    // (the module's files read once)
    let files = crate::go::go_files(dir, false);
    let signal = crate::go::kind_signal_in(dir, &files);
    if let Some((k, why)) = signal.clone().filter(|(k, _)| *k == SERVICE) {
        return info(Some(k), why);
    }
    let importable = !crate::go::packages_in(dir, &files).is_empty();
    if importable && importers > 0 {
        return info(Some(LIBRARY), importers_reason(importers));
    }
    if let Some((k, why)) = signal {
        return info(Some(k), why);
    }
    if let Some((k, folder)) = folder_kind(rel) {
        return info(Some(k), format!("in {folder}"));
    }
    if importable {
        return info(
            Some(LIBRARY),
            "a library module (importable packages)".into(),
        );
    }
    info(None, "no signal".into())
}

/// One unit of a manifest-mode workspace, as `bitx status` lists it.
#[derive(Debug, Clone)]
pub struct Unit {
    pub id: ComponentId,
    pub path: String,
    pub kind: KindInfo,
    /// its manifest version (package.json / Cargo.toml / pyproject.toml)
    pub version: Option<String>,
    /// how many exports its public API has (None: not read - no entry, or it failed)
    pub exports: Option<usize>,
    /// the workspace units depending on it
    pub dependents: usize,
    /// changed since its version: files differ from its last tag, or (never tagged by bitx) from git's HEAD
    pub modified: bool,
    /// the API verdict of a modified unit, when status worked it out (major, minor, review, patch)
    pub api_bump: Option<&'static str>,
    /// a package name Bit Cloud's registry doesn't serve for this unit, and the registry its build publishes to
    pub custom_package: Option<crate::package_naming::CustomPackage>,
    /// deleted from the repo (its directory gone, its last version exported): the next snap or tag records the
    /// removal, and export marks it deleted in its scope
    pub deleted: bool,
    /// back in the repo while its version records its deletion: the next snap or tag recovers it
    pub restored: bool,
    /// not modified itself, but its dependencies (or its env's version) differ from its last tag: the next tag
    /// releases it (legacy status lists it as modified)
    pub dependencies_changed: bool,
}

/// The units view: every unit, and the git branch.
#[derive(Debug, Default)]
pub struct UnitsView {
    pub units: Vec<Unit>,
    pub branch: Option<String>,
    /// bit.lock's packages not on disk for a reason git can't vouch for (path, id): kept, never treated as deleted
    pub missing: Vec<(String, String)>,
}

/// One `git status` of the workspace: the branch, and the paths (relative to the workspace root) that differ from
/// HEAD - modified, staged, deleted or untracked (an untracked directory as `dir/`). None outside a git repository.
fn git_changes(root: &Path) -> Option<(Option<String>, Vec<String>)> {
    // git names paths from the repository's top: the workspace may be a directory inside it
    let top = root.ancestors().find(|d| d.join(".git").exists())?;
    let prefix = root
        .strip_prefix(top)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=normal",
            "--no-renames",
            "--",
            ".",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut branch = None;
    let mut paths = Vec::new();
    for rec in text.split('\0').filter(|r| !r.is_empty()) {
        if let Some(h) = rec.strip_prefix("# branch.head ") {
            branch = (h != "(detached)").then(|| h.to_string());
        } else if let Some(p) = rec.strip_prefix("? ") {
            paths.push(p.to_string());
        } else if rec.starts_with("1 ") {
            // 1 XY sub mH mI mW hH hI path
            if let Some(p) = rec.splitn(9, ' ').nth(8) {
                paths.push(p.to_string());
            }
        } else if rec.starts_with("u ") {
            if let Some(p) = rec.splitn(11, ' ').nth(10) {
                paths.push(p.to_string());
            }
        }
    }
    let paths = paths
        .into_iter()
        .filter_map(|p| p.strip_prefix(prefix.as_str()).map(String::from))
        .collect();
    Some((branch, paths))
}

/// The unit a workspace path belongs to: the deepest unit directory containing it.
fn owner<'a>(path: &str, dirs: &'a [String]) -> Option<&'a String> {
    dirs.iter()
        .filter(|d| d.as_str() == "." || path == d.as_str() || path.starts_with(&format!("{d}/")))
        .max_by_key(|d| if d.as_str() == "." { 0 } else { d.len() + 1 })
}

/// The units of a manifest-mode workspace, from its status (which has each unit's dependencies and changes).
pub fn units(ws: &Workspace, report: &StatusReport) -> anyhow::Result<UnitsView> {
    use rayon::prelude::*;
    let t0 = std::time::Instant::now();
    std::thread::scope(|scope| {
        // git's view of the working tree, while the units are read
        let git = scope.spawn(|| git_changes(&ws.root));
        let bitmap = ws.bitmap()?;
        let entries: Vec<_> = bitmap
            .entries
            .iter()
            .filter(|e| !e.is_workspace_root())
            .collect();
        let by_id: HashMap<ComponentId, &crate::status::ComponentStatus> = report
            .components
            .iter()
            .map(|c| (c.id.clone(), c))
            .collect();
        // dependents: the workspace units depending on each (the dependencies status detected)
        let mut users: HashMap<ComponentId, HashSet<ComponentId>> = HashMap::new();
        for c in &report.components {
            for d in c.fs_component_deps.iter().filter(|d| **d != c.id) {
                users.entry(d.clone()).or_default().insert(c.id.clone());
            }
        }
        let packages =
            std::sync::Arc::new(crate::api::workspace_packages_at(&ws.root, &bitmap.entries));
        let custom: HashMap<ComponentId, crate::package_naming::CustomPackage> =
            crate::package_naming::custom_packages(&ws.root, &bitmap.entries)
                .into_iter()
                .collect();
        let mut units: Vec<Unit> = entries
            .par_iter()
            .map(|e| {
                let id = e.id();
                let dir = ws.root.join(e.root_dir());
                let dependents = users.get(&id).map_or(0, |u| u.len());
                let kind = detect_kind(&dir, e.root_dir(), dependents);
                // syntax only (no TypeScript checker): the exports of its entry points (not for a core env whose API
                // reader is too slow for every status)
                let exports = (dir.is_dir()
                    && dir.join(e.main_file()).is_file()
                    && crate::core_envs::for_dir(&ws.root, &dir).is_none_or(|c| c.api_in_status()))
                .then(|| {
                    let api =
                        crate::api::package_api_in(&id.to_string(), &dir, e.main_file(), &packages);
                    api.items.len() + api.entries.iter().map(|x| x.items.len()).sum::<usize>()
                });
                let version = crate::workspace::manifest_version::read(&ws.root, e.root_dir());
                // (a Go module's manifest version is its newest release tag, which a bitx tag doesn't write: the
                // version bit.lock records when it's newer)
                let version = match crate::core_envs::for_dir(&ws.root, &dir).map(|c| c.toolchain())
                {
                    Some(crate::toolchain::Toolchain::Go) => {
                        let locked = crate::semver::Semver::parse(e.version());
                        match (
                            version.as_deref().and_then(crate::semver::Semver::parse),
                            locked,
                        ) {
                            (Some(m), Some(l)) if l > m => Some(l.to_string()),
                            (None, Some(l)) => Some(l.to_string()),
                            _ => version,
                        }
                    }
                    _ => version,
                };
                let custom_package = custom.get(&id).cloned();
                // (deleted: the version it had, as bit.lock recorded it)
                let deleted = e.is_soft_removed();
                let version = if deleted {
                    Some(e.version().to_string()).filter(|v| !v.is_empty())
                } else {
                    version
                };
                let restored = dir.is_dir()
                    && e.config()
                        .and_then(|c| c.get("teambit.component/remove"))
                        .is_some_and(|r| r["removed"] == false);
                Unit {
                    id,
                    path: e.root_dir().to_string(),
                    kind,
                    version,
                    exports,
                    dependents,
                    modified: false,
                    api_bump: None,
                    custom_package,
                    deleted,
                    restored,
                    dependencies_changed: false,
                }
            })
            .collect();
        let git = git.join().ok().flatten();
        let dirs: Vec<String> = units.iter().map(|u| u.path.clone()).collect();
        let mut git_dirty: HashSet<String> = HashSet::new();
        // (the workspace's own files: a component at the root - a Go module, a Rust crate - isn't changed by them)
        let workspace_file = |p: &str| {
            matches!(p, "workspace.jsonc" | "bit.lock" | ".bitmap") || p.starts_with(".bit/")
        };
        for p in git
            .iter()
            .flat_map(|g| g.1.iter())
            .filter(|p| !workspace_file(p))
        {
            if let Some(d) = owner(p, &dirs) {
                git_dirty.insert(d.clone());
            }
            // an untracked directory (git lists it, not its files): every unit inside it is new
            if p.ends_with('/') {
                git_dirty.extend(
                    dirs.iter()
                        .filter(|d| format!("{d}/").starts_with(p.as_str()))
                        .cloned(),
                );
            }
        }
        for u in units.iter_mut() {
            // tagged by bitx: changed since that version (status compared the files); never tagged: since git's HEAD
            u.modified = match by_id.get(&u.id) {
                _ if u.deleted || u.restored => false,
                Some(s) if !s.is_new => s.has_own_changes(),
                _ => git_dirty.contains(&u.path),
            };
            u.dependencies_changed = !u.modified
                && !u.deleted
                && !u.restored
                && by_id
                    .get(&u.id)
                    .is_some_and(|s| !s.is_new && s.is_dependency_update_only());
            u.api_bump = report
                .api
                .as_ref()
                .and_then(|a| a.get(&u.id))
                .filter(|_| u.modified)
                .map(|c| crate::api::bump(c));
        }
        units.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
        crate::progress::log(&format!(
            "status: {} units at {} ms",
            units.len(),
            t0.elapsed().as_millis()
        ));
        let missing = crate::workspace::manifest::uncertain_gone(
            &ws.root,
            ws.config().ok().flatten().as_ref(),
        );
        Ok(UnitsView {
            units,
            branch: git.and_then(|g| g.0),
            missing,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn npm(pj: Value, rel: &str, importers: usize) -> (Option<&'static str>, String) {
        let k = npm_kind(&pj, rel, importers);
        assert_eq!(k.manifest_type, "package");
        (k.kind, k.reason)
    }

    fn cargo(src: &str, rel: &str, importers: usize, lib: bool, bin: bool) -> KindInfo {
        cargo_kind(&toml::from_str(src).unwrap(), rel, importers, lib, bin)
    }

    #[test]
    fn a_declared_kind_wins_over_every_signal() {
        let pj = json!({ "bit": { "kind": "library" }, "dependencies": { "express": "^4" }, "bin": "cli.js" });
        assert_eq!(
            npm(pj, "apps/api", 0),
            (Some(LIBRARY), "declared in package.json (bit.kind)".into())
        );
        let k = cargo(
            "[package]\nname = \"x\"\n[package.metadata.bit]\nkind = \"service\"\n",
            "crates/x",
            0,
            true,
            false,
        );
        assert_eq!((k.kind, k.manifest_type), (Some(SERVICE), "crate"));
        assert!(k.reason.contains("package.metadata.bit.kind"));
    }

    #[test]
    fn an_unknown_declared_kind_is_ignored() {
        assert_eq!(
            npm(
                json!({ "bit": { "kind": "widget" }, "main": "index.js" }),
                "x",
                0
            )
            .0,
            Some(LIBRARY)
        );
    }

    #[test]
    fn a_server_framework_makes_a_service() {
        for s in NPM_SERVERS {
            assert_eq!(
                npm(json!({ "dependencies": { *s: "1" } }), "packages/x", 3),
                (Some(SERVICE), format!("depends on {s}"))
            );
        }
        // a dev or peer dependency on one doesn't
        assert_eq!(npm(json!({ "devDependencies": { "express": "1" }, "peerDependencies": { "koa": "1" }, "main": "i.js" }), "x", 0).0, Some(LIBRARY));
        for s in RUST_SERVERS {
            let k = cargo(
                &format!("[package]\nname = \"x\"\n[dependencies]\n{s} = \"1\"\n"),
                "x",
                0,
                false,
                true,
            );
            assert_eq!(k.kind, Some(SERVICE));
        }
    }

    #[test]
    fn a_service_wins_over_an_app_framework() {
        assert_eq!(
            npm(
                json!({ "dependencies": { "next": "1", "express": "1" } }),
                "x",
                0
            )
            .0,
            Some(SERVICE)
        );
    }

    #[test]
    fn a_frontend_or_runnable_framework_makes_an_app() {
        for f in [
            "next",
            "expo",
            "react-native",
            "electron",
            "astro",
            "nuxt",
            "@sveltejs/kit",
            "@remix-run/node",
        ] {
            assert_eq!(
                npm(
                    json!({ "dependencies": { f: "1" }, "main": "index.ts" }),
                    "packages/x",
                    2
                )
                .0,
                Some(APP),
                "{f}"
            );
        }
        // electron is usually a dev dependency
        assert_eq!(
            npm(json!({ "devDependencies": { "electron": "1" } }), "x", 0).0,
            Some(APP)
        );
        assert_eq!(
            npm(
                json!({ "dependencies": { "react-dom": "1" }, "devDependencies": { "vite": "1" } }),
                "x",
                0
            ),
            (Some(APP), "depends on react-dom and vite".into())
        );
        // react-dom alone (a component library) isn't one
        assert_eq!(
            npm(
                json!({ "dependencies": { "react-dom": "1" }, "main": "index.ts" }),
                "x",
                0
            )
            .0,
            Some(LIBRARY)
        );
        // nor a peer react-dom with vite to build
        assert_eq!(npm(json!({ "peerDependencies": { "react-dom": "1" }, "devDependencies": { "vite": "1" }, "main": "i.ts" }), "x", 0).0, Some(LIBRARY));
    }

    #[test]
    fn a_bin_or_a_binary_only_crate_is_an_app() {
        assert_eq!(
            npm(
                json!({ "bin": { "acme": "cli.js" }, "main": "index.js" }),
                "packages/cli",
                1
            ),
            (Some(APP), "has a bin".into())
        );
        assert_eq!(
            cargo("[package]\nname = \"x\"\n", "crates/x", 0, false, true).kind,
            Some(APP)
        );
        assert_eq!(
            cargo(
                "[package]\nname = \"x\"\n[[bin]]\nname = \"x\"\npath = \"cli.rs\"\n",
                "x",
                0,
                false,
                false
            )
            .kind,
            Some(APP)
        );
        // a lib with a binary too is a library
        assert_eq!(
            cargo("[package]\nname = \"x\"\n", "x", 0, true, true).kind,
            Some(LIBRARY)
        );
    }

    #[test]
    fn an_entry_point_others_import_is_a_library_even_in_apps() {
        assert_eq!(
            npm(json!({ "main": "src/index.ts" }), "apps/shared", 2),
            (Some(LIBRARY), "imported by 2 workspace units".into())
        );
        assert_eq!(
            cargo("[package]\nname = \"x\"\n", "apps/x", 1, true, false).reason,
            "imported by 1 workspace unit"
        );
    }

    #[test]
    fn the_folder_decides_over_an_entry_point_nobody_imports() {
        assert_eq!(
            npm(json!({ "main": "src/index.ts" }), "apps/storefront", 0),
            (Some(APP), "in apps/".into())
        );
        assert_eq!(
            npm(json!({ "main": "src/index.ts" }), "services/billing", 0),
            (Some(SERVICE), "in services/".into())
        );
        assert_eq!(
            npm(json!({}), "packages/money", 0),
            (Some(LIBRARY), "in packages/".into())
        );
        assert_eq!(npm(json!({}), "libs/money", 0).0, Some(LIBRARY));
        assert_eq!(
            cargo("[package]\nname = \"x\"\n", "services/x", 0, true, false).kind,
            Some(SERVICE)
        );
        // the unit's own directory name isn't a folder it lives in
        assert_eq!(npm(json!({}), "apps", 0).0, None);
    }

    #[test]
    fn an_entry_point_alone_is_a_library() {
        for k in ["exports", "main", "module", "types"] {
            assert_eq!(
                npm(json!({ k: "./index.js" }), "tools/x", 0),
                (Some(LIBRARY), format!("has an entry point ({k})"))
            );
        }
        assert_eq!(
            cargo("[package]\nname = \"x\"\n", "crates/x", 0, true, false).reason,
            "a library crate (lib.rs)"
        );
    }

    #[test]
    fn no_signal_shows_the_manifest_type() {
        let k = npm_kind(&json!({ "name": "x" }), "tools/x", 0);
        assert_eq!((k.kind, k.label()), (None, "package"));
        let k = cargo("[package]\nname = \"x\"\n", "x", 0, false, false);
        assert_eq!((k.kind, k.label()), (None, "crate"));
    }

    #[test]
    fn a_path_belongs_to_its_deepest_unit() {
        let dirs = vec![
            "packages/a".to_string(),
            "packages/a/b".to_string(),
            "packages/ab".to_string(),
        ];
        assert_eq!(
            owner("packages/a/b/x.ts", &dirs).map(|s| s.as_str()),
            Some("packages/a/b")
        );
        assert_eq!(
            owner("packages/a/x.ts", &dirs).map(|s| s.as_str()),
            Some("packages/a")
        );
        assert_eq!(owner("packages/abc/x.ts", &dirs), None);
        assert_eq!(owner("README.md", &dirs), None);
    }
}
