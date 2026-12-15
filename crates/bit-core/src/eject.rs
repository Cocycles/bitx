//! `bitx eject <pattern>` (legacy `bit eject`): exported components leave the workspace and come back as
//! packages - untracked from .bitmap (their objects stay in the scope), their files deleted (unless
//! `keep_files`), their packages added to workspace.jsonc's policy and installed (unless `skip_install`).

use anyhow::Result;

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct EjectReport {
    /// (component, its package)
    pub ejected: Vec<(ComponentId, String)>,
    pub not_exported: Vec<ComponentId>,
    /// local changes (without --force)
    pub modified: Vec<ComponentId>,
    /// local versions not exported yet (without --force)
    pub staged: Vec<ComponentId>,
}

/// Which components eject and how, before anything is changed; then `apply`.
pub fn eject(
    ws: &Workspace,
    pattern: &str,
    force: bool,
    keep_files: bool,
    skip_install: bool,
) -> Result<EjectReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let report_st = crate::status::status(ws)?;
    let mut r = EjectReport::default();
    let mut eject: Vec<(ComponentId, String, String)> = Vec::new();
    for id in ids {
        let Some(st) = report_st.components.iter().find(|s| s.id == id) else {
            continue;
        };
        let model = ModelComponent::load(&repo, &id)?;
        // exported: it has a scope and a version the remote has (legacy isExported)
        if st.is_new || id.scope.is_empty() || model.is_none() || st.local_only {
            r.not_exported.push(id);
            continue;
        }
        if !force {
            if st.is_modified() {
                r.modified.push(id);
                continue;
            }
            if report_st.staged.iter().any(|s| s.id == id) {
                r.staged.push(id);
                continue;
            }
        }
        let entry = bitmap
            .entries
            .iter()
            .find(|e| e.id() == id)
            .expect("matched");
        let version = model
            .as_ref()
            .and_then(|m| m.resolve(entry.version()))
            .and_then(|h| Version::load(&repo, &h).ok().flatten());
        let package = version
            .as_ref()
            .and_then(crate::install::recorded_package_name)
            .unwrap_or_else(|| crate::deps::detect::component_package_name(&id));
        eject.push((id, entry.root_dir().to_string(), package));
    }
    if eject.is_empty() {
        return Ok(r);
    }
    // the packages first (the workspace-root component isn't one), added like `bitx install <pkg>`: one that
    // can't be resolved (never published) stops the eject before anything changed
    let packages: Vec<String> = eject
        .iter()
        .filter(|(_, dir, _)| dir != ".")
        .map(|(_, _, p)| p.clone())
        .collect();
    if !skip_install && !packages.is_empty() {
        crate::install::add_to_policy(ws, &packages, false, "^")
            .map_err(|e| e.context("nothing was ejected: the package to install instead"))?;
    }
    // their links in node_modules, then the .bitmap entries
    let nm = ws.root.join("node_modules");
    for (_, _, pkg) in &eject {
        let at = nm.join(pkg);
        if at
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            crate::platform::remove_symlink(&at)?;
        } else if at.is_dir() {
            std::fs::remove_dir_all(&at)?;
        }
    }
    bitmap
        .entries
        .retain(|e| !eject.iter().any(|(id, _, _)| *id == e.id()));
    ws.write_bitmap(&bitmap)?;
    if !keep_files {
        let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
        for (_, dir, _) in eject.iter().filter(|(_, dir, _)| dir != ".") {
            let p = ws.root.join(dir);
            let prefix = format!("{dir}/");
            let nested: Vec<String> = bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .filter(|d| d.starts_with(&prefix))
                .collect();
            if nested.is_empty() {
                if p.is_dir() {
                    std::fs::remove_dir_all(&p)?;
                }
            } else {
                // other components live inside it: only its own files go
                for f in crate::workspace::files::component_files(&ignore, dir, &nested)? {
                    std::fs::remove_file(&f.abs)?;
                }
            }
        }
    }
    r.ejected = eject.into_iter().map(|(id, _, p)| (id, p)).collect();
    Ok(r)
}
