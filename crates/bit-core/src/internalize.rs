//! `bitx internalize [pattern]` (legacy scopes/component/internalize): marks components internal - hidden by default
//! in the UI, still versioned and exported. The mark (`teambit.component/internalize` `{ internal }`) goes into the
//! components' .bitmap config; the next snap or tag records it, and export publishes it.

use anyhow::Result;
use serde_json::json;

use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::{BitMapEntry, Workspace};

pub const ASPECT: &str = "teambit.component/internalize";

/// legacy setByPattern: the components whose .bitmap config changed (`revert`: the mark removed, `internal: false`).
pub fn set_by_pattern(ws: &Workspace, pattern: &str, revert: bool) -> Result<Vec<ComponentId>> {
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let mut changed = Vec::new();
    for id in ids {
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == id)
            .expect("matched entry");
        // legacy BitMap.addComponentConfig: no change when it's already that
        let cfg = json!({ "internal": !revert });
        if entry.value["config"][ASPECT] == cfg {
            continue;
        }
        let Some(obj) = entry.value.as_object_mut() else {
            continue;
        };
        if let Some(c) = obj
            .entry("config")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            c.insert(ASPECT.into(), cfg);
        }
        changed.push(id);
    }
    if !changed.is_empty() {
        ws.write_bitmap(&bitmap)?;
    }
    Ok(changed)
}

/// legacy listInternal: the workspace components marked internal, as `id@version`.
pub fn list(ws: &Workspace) -> Result<Vec<String>> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path).ok();
    Ok(bitmap
        .entries
        .iter()
        .filter(|e| is_internal(repo.as_ref(), e))
        .map(|e| e.id_with_version())
        .collect())
}

/// Whether a workspace component is internal (legacy filter byInternal): its .bitmap config decides, else its head's
/// recorded config.
pub fn is_internal(repo: Option<&Repository>, entry: &BitMapEntry) -> bool {
    match entry.value["config"][ASPECT]["internal"].as_bool() {
        Some(b) => b,
        None => repo.is_some_and(|r| head_is_internal(r, &entry.id())),
    }
}

fn head_is_internal(repo: &Repository, id: &ComponentId) -> bool {
    let Some(m) = ModelComponent::load(repo, id).ok().flatten() else {
        return false;
    };
    let Some(v) = m
        .head()
        .and_then(|h| Version::load(repo, &h).ok().flatten())
    else {
        return false;
    };
    v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|e| ext_id(e).as_deref() == Some(ASPECT) && e["config"]["internal"] == true)
}
