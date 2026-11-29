//! Cargo crates as components: until a Rust env exists, their install and compile are Cargo's own
//! (`cargo fetch`, `cargo build -p …`), run once for the whole workspace.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

/// The crate's `[package] name` when `dir` holds a Cargo package.
pub fn crate_name(dir: &Path) -> Option<String> {
    let src = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let v: toml::Value = toml::from_str(&src).ok()?;
    v.get("package")?.get("name")?.as_str().map(String::from)
}

/// Run `cargo <args>` in `root`, output to the terminal (stderr); `Ok(false)` when cargo failed.
pub fn run(root: &Path, args: &[String]) -> Result<bool> {
    let status = Command::new("cargo")
        .args(args)
        .current_dir(root)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .context("running cargo (is the Rust toolchain installed?)")?;
    Ok(status.success())
}

// ---- isolated builds -------------------------------------------------------------------------------

use std::collections::BTreeMap;
use std::path::PathBuf;

/// A crate as a standalone package: its files, a self-contained `Cargo.toml` (workspace inheritance
/// resolved, like `cargo package`), path dependencies on other workspace crates pointing at their own
/// standalone copies (siblings), and the workspace's `Cargo.lock`. This is what an isolated build (CI,
/// Ripple) needs: nothing from the repo root.
pub struct Isolated {
    pub crate_name: String,
    pub dir: PathBuf,
}

/// Standalone copies of `crates` (workspace-relative dirs) and every workspace crate they depend on, under `out`.
pub fn isolate(root: &Path, crates: &[String], out: &Path) -> Result<Vec<Isolated>> {
    let root_manifest: toml::Table = toml::from_str(&std::fs::read_to_string(root.join("Cargo.toml")).context("reading the workspace Cargo.toml")?)?;
    let ws = root_manifest.get("workspace").and_then(|w| w.as_table()).cloned().unwrap_or_default();
    // every workspace member by its directory
    let members: BTreeMap<String, String> = crate::workspace::manifest::discover(root, None)?
        .into_iter()
        .filter(|d| d.source == "cargo")
        .filter_map(|d| crate_name(&root.join(&d.path)).map(|n| (d.path, n)))
        .collect();
    // closure over path dependencies
    let mut todo: Vec<String> = crates.to_vec();
    let mut done: BTreeMap<String, String> = BTreeMap::new();
    while let Some(dir) = todo.pop() {
        if done.contains_key(&dir) {
            continue;
        }
        let name = members.get(&dir).cloned().or_else(|| crate_name(&root.join(&dir))).with_context(|| format!("{dir} is not a Cargo package"))?;
        let manifest: toml::Table = toml::from_str(&std::fs::read_to_string(root.join(&dir).join("Cargo.toml"))?)?;
        for dep_dir in path_deps(&manifest, root, &dir) {
            todo.push(dep_dir);
        }
        done.insert(dir, name);
    }
    std::fs::create_dir_all(out)?;
    let lock = std::fs::read(root.join("Cargo.lock")).ok();
    let mut isolated = Vec::new();
    for (dir, name) in &done {
        let cap = out.join(name);
        // fresh sources every time; the package's own `target/` stays, so rebuilds are incremental
        if let Ok(rd) = std::fs::read_dir(&cap) {
            for e in rd.flatten() {
                if e.file_name() == "target" {
                    continue;
                }
                let p = e.path();
                if p.is_dir() { std::fs::remove_dir_all(&p)? } else { std::fs::remove_file(&p)? }
            }
        }
        copy_package(&root.join(dir), &cap)?;
        let manifest: toml::Table = toml::from_str(&std::fs::read_to_string(root.join(dir).join("Cargo.toml"))?)?;
        let standalone = standalone_manifest(manifest, &ws, root, dir, &done)?;
        std::fs::write(cap.join("Cargo.toml"), toml::to_string_pretty(&standalone)?)?;
        if let Some(l) = &lock {
            std::fs::write(cap.join("Cargo.lock"), l)?;
        }
        isolated.push(Isolated { crate_name: name.clone(), dir: cap });
    }
    Ok(isolated)
}

/// Workspace-relative dirs of the crate's path dependencies.
fn path_deps(manifest: &toml::Table, root: &Path, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for section in dep_sections(manifest) {
        for (_, spec) in section {
            if let Some(p) = spec.get("path").and_then(|p| p.as_str()) {
                if let Some(rel) = normalize(&root.join(dir).join(p), root) {
                    out.push(rel);
                }
            }
        }
    }
    out
}

fn dep_sections(manifest: &toml::Table) -> Vec<&toml::Table> {
    let mut v = Vec::new();
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = manifest.get(key).and_then(|t| t.as_table()) {
            v.push(t);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(|t| t.as_table()) {
        for (_, t) in targets {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = t.get(key).and_then(|t| t.as_table()) {
                    v.push(t);
                }
            }
        }
    }
    v
}

/// `a/b/../c` relative to `root`, when inside it.
fn normalize(p: &Path, root: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_string_lossy().to_string()),
        }
    }
    let abs: PathBuf = parts.iter().collect();
    let abs = if p.is_absolute() { PathBuf::from("/").join(abs) } else { abs };
    abs.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
}

/// Resolve `workspace = true` (package fields and dependencies) and point workspace path deps at their sibling copies.
fn standalone_manifest(mut m: toml::Table, ws: &toml::Table, root: &Path, dir: &str, siblings: &BTreeMap<String, String>) -> Result<toml::Table> {
    let ws_pkg = ws.get("package").and_then(|p| p.as_table()).cloned().unwrap_or_default();
    let ws_deps = ws.get("dependencies").and_then(|p| p.as_table()).cloned().unwrap_or_default();
    if let Some(pkg) = m.get_mut("package").and_then(|p| p.as_table_mut()) {
        let keys: Vec<String> = pkg.keys().cloned().collect();
        for k in keys {
            if pkg[&k].get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                match ws_pkg.get(&k) {
                    Some(v) => {
                        pkg.insert(k, v.clone());
                    }
                    None => anyhow::bail!("{dir}: package.{k} inherits from the workspace, which doesn't set it"),
                }
            }
        }
    }
    let fix_section = |t: &mut toml::Table| -> Result<()> {
        let names: Vec<String> = t.keys().cloned().collect();
        for name in names {
            let spec = t[&name].clone();
            // `dep.workspace = true` (+ extra features / optional)
            if spec.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                let base = ws_deps.get(&name).cloned().with_context(|| format!("{dir}: dependency {name} inherits from the workspace, which doesn't declare it"))?;
                let mut merged = match base {
                    toml::Value::String(v) => {
                        let mut tb = toml::Table::new();
                        tb.insert("version".into(), toml::Value::String(v));
                        tb
                    }
                    toml::Value::Table(tb) => tb,
                    other => anyhow::bail!("{dir}: unexpected workspace dependency {name} = {other}"),
                };
                if let Some(extra) = spec.get("features").and_then(|f| f.as_array()) {
                    let mut feats = merged.get("features").and_then(|f| f.as_array()).cloned().unwrap_or_default();
                    for f in extra {
                        if !feats.contains(f) {
                            feats.push(f.clone());
                        }
                    }
                    merged.insert("features".into(), toml::Value::Array(feats));
                }
                for k in ["optional", "default-features"] {
                    if let Some(v) = spec.get(k) {
                        merged.insert(k.into(), v.clone());
                    }
                }
                t.insert(name.clone(), toml::Value::Table(merged));
            }
            // path deps on workspace crates → the sibling copy
            if let Some(p) = t[&name].get("path").and_then(|p| p.as_str()).map(String::from) {
                if let Some(rel) = normalize(&root.join(dir).join(&p), root) {
                    if let Some(dep_crate) = siblings.get(&rel) {
                        if let Some(tb) = t.get_mut(&name).and_then(|v| v.as_table_mut()) {
                            tb.insert("path".into(), toml::Value::String(format!("../{dep_crate}")));
                        }
                    }
                }
            }
        }
        Ok(())
    };
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = m.get_mut(key).and_then(|t| t.as_table_mut()) {
            fix_section(t)?;
        }
    }
    if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
        for (_, t) in targets.iter_mut() {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = t.get_mut(key).and_then(|t| t.as_table_mut()) {
                    fix_section(t)?;
                }
            }
        }
    }
    // a standalone package is its own workspace root (and keeps the workspace's release profile)
    let mut own = toml::Table::new();
    if let Some(r) = ws.get("resolver") {
        own.insert("resolver".into(), r.clone());
    }
    own.insert("members".into(), toml::Value::Array(vec![]));
    m.insert("workspace".into(), toml::Value::Table(own));
    if let Ok(src) = std::fs::read_to_string(root.join("Cargo.toml")) {
        if let Ok(rt) = toml::from_str::<toml::Table>(&src) {
            if let Some(p) = rt.get("profile") {
                m.insert("profile".into(), p.clone());
            }
        }
    }
    Ok(m)
}

/// The package's own files (no build output).
fn copy_package(src: &Path, dest: &Path) -> Result<()> {
    for entry in ignore::WalkBuilder::new(src).hidden(false).git_ignore(true).build().flatten() {
        let p = entry.path();
        let rel = p.strip_prefix(src).unwrap();
        if rel.as_os_str().is_empty() || rel.starts_with("target") {
            continue;
        }
        let out = dest.join(rel);
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(d) = out.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::copy(p, &out)?;
        }
    }
    Ok(())
}
