//! Finding an env's packages on disk: a package at a version in node_modules (pnpm's layout), Node's resolution of a
//! package from a directory, and an env package's main file. Used by compile, install, the env runtimes and the
//! quality and test tasks.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::platform::Canonical;

/// `node_modules/.pnpm/<pkg>@<version>[_peers]/node_modules/<pkg>`, or the root link when it is that version.
pub(crate) fn find_package_version(nm: &Path, pkg: &str, version: &str) -> Option<PathBuf> {
    let root = nm.join(pkg);
    if version.is_empty() || package_version(&root).as_deref() == Some(version) {
        if root.join("package.json").exists() {
            return root.canonical().ok();
        }
    }
    let prefix = format!("{}@{version}", pkg.replace('/', "+"));
    let mut found: Vec<PathBuf> = fs::read_dir(nm.join(".pnpm"))
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n == prefix || n.starts_with(&format!("{prefix}_")) || n.starts_with(&format!("{prefix}("))
        })
        .map(|e| e.path().join("node_modules").join(pkg))
        .filter(|p| p.join("package.json").exists())
        .collect();
    found.sort();
    found.into_iter().next().and_then(|p| p.canonical().ok())
}

fn package_version(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

/// Node resolution of a package directory from `from` (walking up node_modules from its real path, as Node does: a
/// linked package finds its dependencies beside it in the store, not under the link).
pub(crate) fn resolve_package(from: &Path, pkg: &str) -> Option<PathBuf> {
    let real = from.canonical().unwrap_or_else(|_| from.to_path_buf());
    for dir in real.ancestors() {
        let cand = dir.join("node_modules").join(pkg);
        if cand.join("package.json").exists() {
            return Some(cand.canonical().unwrap_or(cand));
        }
    }
    None
}

pub(crate) fn env_main_file(dir: &Path) -> Option<PathBuf> {
    let find = |d: &Path| -> Option<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(d).ok()?.flatten().map(|e| e.path()).collect();
        files.sort();
        files.into_iter().find(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            (n.ends_with(".bit-env.js") || n.ends_with(".bit-env.mjs") || n.ends_with(".env.js")) && !n.ends_with(".map")
        })
    };
    // compiled, else a plain-JS env whose own env compiles nothing (it runs from its source, as legacy loads it)
    find(&dir.join("dist")).or_else(|| find(dir))
}
