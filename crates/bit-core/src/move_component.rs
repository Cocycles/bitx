//! `bitx move <from> <to>` (legacy `bit move`): a component directory (or a directory of components) moves, and
//! .bitmap's rootDirs and the components' node_modules links follow. Component ids don't change.

use crate::platform::Canonical;
use crate::program::BIT;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

use crate::workspace::Workspace;

pub struct Moved {
    pub id: String,
    pub from: String,
    pub to: String,
    /// its package in node_modules (named like install names it)
    package: String,
}

/// `from`/`to` relative to `cwd`. Moving files the user already moved by hand (only `to` exists) just updates
/// .bitmap, like legacy.
pub fn move_component(ws: &Workspace, cwd: &Path, from: &str, to: &str) -> Result<Vec<Moved>> {
    let rel = |p: &str| -> Result<String> {
        let abs = normalize(&cwd.join(p));
        let r = abs
            .strip_prefix(&ws.root)
            .map_err(|_| anyhow!("\"{p}\" is outside the workspace"))?;
        Ok(r.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string())
    };
    let (from_rel, to_rel) = (rel(from)?, rel(to)?);
    if from_rel.is_empty() || to_rel.is_empty() {
        bail!("can't move the workspace root");
    }
    let (from_abs, to_abs) = (ws.root.join(&from_rel), ws.root.join(&to_rel));
    match (from_abs.exists(), to_abs.exists()) {
        (true, true) => bail!(
            "unable to move because both paths from ({from_rel}) and to ({to_rel}) already exist"
        ),
        (false, false) => bail!("both paths from ({from_rel}) and to ({to_rel}) do not exist"),
        _ => {}
    }
    let mut bitmap = ws.bitmap()?;
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    let prefix = format!("{from_rel}/");
    let mut moved = Vec::new();
    for e in bitmap.entries.iter_mut() {
        let rd = e.root_dir().to_string();
        let new_rd = if rd == from_rel {
            to_rel.clone()
        } else if let Some(rest) = rd.strip_prefix(&prefix) {
            format!("{to_rel}/{rest}")
        } else {
            continue;
        };
        let id = e.id();
        let recorded = crate::models::ModelComponent::load(&repo, &id)
            .ok()
            .flatten()
            .and_then(|m| m.resolve(e.version()))
            .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten());
        let package = recorded
            .as_ref()
            .and_then(crate::install::recorded_package_name)
            .unwrap_or_else(|| crate::deps::detect::component_package_name(&id));
        moved.push(Moved {
            id: id.to_string(),
            from: rd,
            to: new_rd.clone(),
            package,
        });
        e.value["rootDir"] = new_rd.into();
    }
    if moved.is_empty() {
        bail!("no component is in \"{from_rel}\" ({BIT} move moves component directories)");
    }
    if let Some(inside) = bitmap.entries.iter().find(|e| {
        moved.iter().all(|m| m.id != e.id().to_string())
            && to_rel.starts_with(&format!("{}/", e.root_dir()))
    }) {
        bail!(
            "\"{to_rel}\" is inside component {}: components can't be nested",
            inside.id()
        );
    }
    // the forms the components' links may use for the old place (as configured, resolved - /tmp vs /private/tmp)
    let old_forms = |from: &str| -> Vec<PathBuf> {
        let p = ws.root.join(from);
        let mut forms = vec![p.clone()];
        if let Ok(c) = p.canonical() {
            forms.push(c);
        }
        if let Some(rest) = p.to_string_lossy().strip_prefix("/private") {
            forms.push(PathBuf::from(rest));
        }
        forms
    };
    let forms: Vec<Vec<PathBuf>> = moved.iter().map(|m| old_forms(&m.from)).collect();
    if from_abs.exists() {
        if let Some(parent) = to_abs.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&from_abs, &to_abs)?;
    }
    ws.write_bitmap(&bitmap)?;
    // the components' packages are directories of links to their source files: links into the old place follow
    let nm = ws.root.join("node_modules");
    for (m, olds) in moved.iter().zip(&forms) {
        relink(&nm.join(&m.package), olds, &ws.root.join(&m.to));
    }
    Ok(moved)
}

/// Links under `dir` (not its dist or node_modules) that point into the old place (any of its forms) are pointed at
/// the same path under `new`.
fn relink(dir: &Path, olds: &[PathBuf], new: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let Ok(target) = std::fs::read_link(&p) else {
                continue;
            };
            if let Some(rest) = olds.iter().find_map(|o| target.strip_prefix(o).ok()) {
                let _ = crate::platform::remove_symlink(&p);
                let _ = symlink(&new.join(rest), &p);
            }
        } else if meta.is_dir() && !matches!(e.file_name().to_str(), Some("dist" | "node_modules"))
        {
            relink(&p, olds, new);
        }
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::fs::hard_link(target, link).or_else(|_| std::fs::copy(target, link).map(|_| ()))
}

/// `a/./b/../c` → `a/c`, without touching the filesystem (the source may not exist anymore).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
