//! `bitx eject-conf <pattern>` (legacy workspace ejectMultipleConfigs): writes each component's config into a
//! component.json in its directory and clears its .bitmap config. The config written is the component's merged
//! config without the workspace variants (legacy getExtensionsFromScopeAndSpecific): .bitmap, an existing
//! component.json, and the config its version recorded.

use std::path::PathBuf;

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use crate::component_json::ComponentJson;
use crate::fs_version::{from_filesystem, WorkspaceContext, ENVS_ASPECT};
use crate::models::{ComponentId, Version};
use crate::repo::Repository;
use crate::workspace::{BitMapEntry, Workspace};

pub struct EjectConfOptions {
    /// `propagate: true` in the file: the workspace variants still apply on top of it
    pub propagate: bool,
    /// replace an existing component.json
    pub override_: bool,
}

/// The component.json files written, relative to the workspace root.
pub fn eject_conf(ws: &Workspace, pattern: &str, opts: &EjectConfOptions) -> Result<Vec<PathBuf>> {
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let mut ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    ctx.exclude_variants = true;
    // every file is computed before anything is written: one existing file fails them all, like legacy
    let mut files: Vec<(PathBuf, ComponentJson)> = Vec::new();
    for id in &ids {
        let entry = bitmap
            .entries
            .iter()
            .find(|e| e.id() == *id)
            .expect("matched entry");
        let dir = ws.root.join(entry.root_dir());
        if ComponentJson::path(&dir).exists() && !opts.override_ {
            bail!(
                "config file at {} already exists. use override in case you want to override it",
                ComponentJson::path(&dir).display()
            );
        }
        files.push((dir, config_file(ws, &ctx, entry, opts.propagate)?));
    }
    let mut written = Vec::new();
    for (dir, file) in &files {
        let path = file.write(dir, true)?;
        written.push(
            path.strip_prefix(&ws.root)
                .map(PathBuf::from)
                .unwrap_or(path),
        );
    }
    for id in &ids {
        if let Some(obj) = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == *id)
            .and_then(|e| e.value.as_object_mut())
        {
            obj.shift_remove("config");
        }
    }
    ws.write_bitmap(&bitmap)?;
    Ok(written)
}

/// The components' existing component.json files written again from their versions' config, local changes left
/// out (legacy's component writer with resetConfig: getComponentConfigVinylFile with excludeLocalChanges).
pub fn rewrite_from_versions(ws: &Workspace, ids: &[ComponentId]) -> Result<()> {
    let bitmap = ws.bitmap()?;
    let mut ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    ctx.exclude_variants = true;
    ctx.exclude_component_json = true;
    for entry in bitmap.entries.iter().filter(|e| ids.contains(&e.id())) {
        let dir = ws.root.join(entry.root_dir());
        if ComponentJson::path(&dir).is_file() {
            config_file(ws, &ctx, entry, false)?.write(&dir, true)?;
        }
    }
    Ok(())
}

/// A component's component.json as eject-conf writes it: its merged config as `ctx` loads it (without the
/// variants), internal fields left out.
fn config_file(
    ws: &Workspace,
    ctx: &WorkspaceContext,
    entry: &BitMapEntry,
    propagate: bool,
) -> Result<ComponentJson> {
    let id = entry.id();
    let repo = Repository::open(&ws.scope_path).ok();
    let model = crate::aspect_cmd::stored_version(repo.as_ref(), &id, entry.version())
        .unwrap_or_else(|| Version {
            hash: String::new(),
            value: json!({ "extensions": [], "files": [] }),
        });
    let (_, issues) = from_filesystem(ctx, entry, &[], &Default::default(), &model)?;
    let mut extensions = Map::new();
    for (name, cfg, version) in &issues.extensions {
        let key = match version {
            // a workspace env is written without its version (legacy removeEnvVersionIfExistsLocally)
            Some(v) if !is_workspace_env(ctx, &issues.extensions, name) => format!("{name}@{v}"),
            _ => name.clone(),
        };
        let mut cfg = if cfg.is_object() {
            cfg.clone()
        } else {
            json!({})
        };
        if let Some(o) = cfg.as_object_mut() {
            o.shift_remove("__specific");
        }
        extensions.insert(key, cfg);
    }
    let scope = if id.scope.is_empty() {
        ws.default_scope()?.unwrap_or_default()
    } else {
        id.scope.clone()
    };
    let mut component_id = json!({ "scope": scope, "name": id.name });
    if !entry.version().is_empty() {
        component_id["version"] = entry.version().into();
    }
    Ok(ComponentJson {
        component_id,
        propagate,
        default_scope: None,
        extensions,
    })
}

/// `name` is the component's env (teambit.envs/envs's `env`) and a workspace component.
fn is_workspace_env(
    ctx: &WorkspaceContext,
    exts: &[(String, Value, Option<String>)],
    name: &str,
) -> bool {
    let env = exts
        .iter()
        .find(|(n, _, _)| n == ENVS_ASPECT)
        .and_then(|(_, c, _)| c["env"].as_str())
        .map(|e| crate::component_json::bare_id(e).to_string());
    env.as_deref() == Some(name) && ctx.components.contains_key(&ctx.parse_id(name).0)
}
