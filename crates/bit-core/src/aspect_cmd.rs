//! `bitx aspect set | unset | update` (legacy scopes/harmony/aspect): a component's specific aspect config, written
//! to its component.json when it has one, else to its .bitmap entry; the next snap or tag records it.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::component_json::{remove_component_config, set_component_config};
use crate::fs_version::{from_filesystem, WorkspaceContext};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::{BitMapEntry, Workspace};

/// legacy setAspectsToComponents: the components the pattern matches, each with the aspect's config set
/// (merged into the existing one with `merge`).
pub fn set(
    ws: &Workspace,
    pattern: &str,
    aspect: &str,
    config: Value,
    merge: bool,
) -> Result<Vec<ComponentId>> {
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching_any(ws, &bitmap.entries, pattern)?;
    for id in &ids {
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == *id)
            .expect("matched entry");
        set_component_config(&ws.root, entry, aspect, config.clone(), merge)?;
    }
    ws.write_bitmap(&bitmap)?;
    Ok(ids)
}

/// legacy unsetAspectsFromComponents: the matching components that have the aspect (in their merged config) get
/// it removed - from their component.json / .bitmap config, else marked removed (`"-"`) there.
pub fn unset(ws: &Workspace, pattern: &str, aspect: &str) -> Result<Vec<ComponentId>> {
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching_any(ws, &bitmap.entries, pattern)?;
    let aspects = merged_aspects(ws, &bitmap.entries, &ids)?;
    let bare = crate::component_json::bare_id(aspect);
    let mut updated = Vec::new();
    for (id, list) in ids.iter().zip(aspects) {
        let Some(found) = list.iter().find(|(n, _, _)| n == bare) else {
            continue;
        };
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == *id)
            .expect("matched entry");
        remove_component_config(&ws.root, entry, &string_id(found), true)?;
        updated.push(id.clone());
    }
    ws.write_bitmap(&bitmap)?;
    Ok(updated)
}

pub struct UpdateReport {
    /// `id@version` of the components moved to the new version
    pub updated: Vec<String>,
    pub already_up_to_date: Vec<String>,
}

/// legacy updateAspectsToComponents: every component (or the pattern's) using the aspect moves to `aspect`'s version
/// - the one given (`id@version`), else its latest on its remote.
pub fn update(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    aspect: &str,
    pattern: Option<&str>,
) -> Result<UpdateReport> {
    let mut bitmap = ws.bitmap()?;
    // (an aspect is a full id: a dotless scope, like a scope directory's, is its first segment)
    let (aspect_id, version) = match ComponentId::parse(aspect) {
        (id, _) if id.scope.is_empty() => ComponentId::parse_scoped(aspect),
        parsed => parsed,
    };
    let version = match version {
        Some(v) => v,
        None => latest_on_remote(ws, remote, &aspect_id).ok_or_else(|| {
            anyhow!("unable to find {aspect} in the remote. if this is a local aspect, please provide a version with your aspect ({aspect}) to update to")
        })?,
    };
    let ids = match pattern {
        Some(p) => crate::deprecation::matching(ws, &bitmap.entries, p)?,
        None => bitmap.entries.iter().map(BitMapEntry::id).collect(),
    };
    let aspects = merged_aspects(ws, &bitmap.entries, &ids)?;
    let bare = aspect_id.to_string();
    let mut r = UpdateReport {
        updated: vec![],
        already_up_to_date: vec![],
    };
    for (id, list) in ids.iter().zip(aspects) {
        let Some(found) = list.iter().find(|(n, _, _)| *n == bare) else {
            continue;
        };
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == *id)
            .expect("listed entry");
        let id_with_version = if entry.version().is_empty() {
            id.to_string()
        } else {
            format!("{id}@{}", entry.version())
        };
        if found.2.as_deref() == Some(version.as_str()) {
            r.already_up_to_date.push(id_with_version);
            continue;
        }
        // (not marked removed when it isn't there: the merge drops the other version's entry anyway)
        remove_component_config(&ws.root, entry, &string_id(found), false)?;
        let mut config = if found.1.is_object() {
            found.1.clone()
        } else {
            json!({})
        };
        if let Some(o) = config.as_object_mut() {
            o.shift_remove("__specific");
        }
        set_component_config(&ws.root, entry, &format!("{bare}@{version}"), config, false)?;
        r.updated.push(id_with_version);
    }
    ws.write_bitmap(&bitmap)?;
    Ok(r)
}

/// `bit use <aspect>` (legacy WorkspaceAspectsLoader.use): configure an aspect at workspace.jsonc's root (`{}`), so
/// the workspace loads it. A workspace component is added without a version; any other aspect is fetched from its
/// remote and added at its version (the one asked for, else its latest). An id already configured as is fails, like
/// legacy's ExtensionAlreadyConfigured. Returns the id added.
pub fn use_aspect(ws: &Workspace, remote: &crate::remote::Remote, aspect: &str) -> Result<String> {
    let bitmap = ws.bitmap()?;
    let to_add = match crate::show::find_entry(ws, &bitmap.entries, aspect) {
        Some(e) => e.id().to_string(),
        None => {
            let (id, version) = match ComponentId::parse(aspect) {
                (id, _) if id.scope.is_empty() => ComponentId::parse_scoped(aspect),
                parsed => parsed,
            };
            let version = match version {
                Some(v) => {
                    // the aspect's objects, like legacy's import of it
                    if let Ok(repo) = Repository::open(&ws.scope_path) {
                        let _ = crate::import::fetch_main_heads(
                            &repo,
                            remote,
                            std::slice::from_ref(&id),
                        );
                    }
                    v
                }
                None => latest_on_remote(ws, remote, &id).ok_or_else(|| {
                    anyhow!("unable to find {aspect} in the workspace or on its remote")
                })?,
            };
            format!("{id}@{version}")
        }
    };
    let path = ws.root.join("workspace.jsonc");
    let src = std::fs::read_to_string(&path).map_err(|e| {
        anyhow!(
            "use() unable to get the workspace config ({}: {e})",
            path.display()
        )
    })?;
    if crate::workspace::jsonc::parse(&src)?.get(&to_add).is_some() {
        bail!("the extension {to_add} is already configured in the config file");
    }
    std::fs::write(
        &path,
        crate::workspace::jsonc::set_value_pretty(&src, &[to_add.as_str()], &json!({}))?,
    )?;
    Ok(to_add)
}

/// An aspect's id as legacy's `stringId`: with its version when it has one.
fn string_id((name, _, version): &(String, Value, Option<String>)) -> String {
    match version {
        Some(v) if !v.is_empty() => format!("{name}@{v}"),
        _ => name.clone(),
    }
}

/// Each component's merged aspects as the workspace loads them: (id, config, version).
fn merged_aspects(
    ws: &Workspace,
    entries: &[BitMapEntry],
    ids: &[ComponentId],
) -> Result<Vec<Vec<(String, Value, Option<String>)>>> {
    let repo = Repository::open(&ws.scope_path).ok();
    let ctx = WorkspaceContext::new(&ws.root, entries, ws.config()?.as_ref());
    let empty = Version {
        hash: String::new(),
        value: json!({ "extensions": [], "files": [] }),
    };
    ids.iter()
        .map(|id| {
            let entry = entries
                .iter()
                .find(|e| e.id() == *id)
                .ok_or_else(|| anyhow!("{id} isn't in the workspace"))?;
            let model = stored_version(repo.as_ref(), id, entry.version());
            let (_, issues) = from_filesystem(
                &ctx,
                entry,
                &[],
                &Default::default(),
                model.as_ref().unwrap_or(&empty),
            )?;
            Ok(issues.extensions)
        })
        .collect()
}

pub(crate) fn stored_version(
    repo: Option<&Repository>,
    id: &ComponentId,
    version: &str,
) -> Option<Version> {
    if version.is_empty() {
        return None;
    }
    let repo = repo?;
    let model = ModelComponent::load(repo, id).ok().flatten()?;
    Version::load(repo, &model.resolve(version)?).ok().flatten()
}

/// The aspect's latest version on its remote scope (its head's tag, else the head).
fn latest_on_remote(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    id: &ComponentId,
) -> Option<String> {
    if id.scope.is_empty() {
        return None;
    }
    let repo = Repository::open(&ws.scope_path).ok()?;
    crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(id)).ok()?;
    let m = ModelComponent::load(&repo, id).ok().flatten()?;
    let head = m.head()?;
    Some(m.tag_of(&head).unwrap_or(head))
}

/// `bitx aspect set`'s config argument: a JSON object (legacy JSON.parse).
pub fn parse_config(config: Option<&str>) -> Result<Value> {
    match config {
        None => Ok(json!({})),
        Some(s) => {
            serde_json::from_str(s).map_err(|e| anyhow!("the config \"{s}\" isn't valid JSON: {e}"))
        }
    }
}
