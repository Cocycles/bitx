//! `bitx stash save | load | list` (legacy `bit stash`): modified components' changes put aside and the
//! components reset, then brought back. Legacy's format, so either tool loads the other's stashes: per
//! component a Version (the workspace's files, its current version as the parent) in the local scope, outside
//! the component's history; `.bit/stash/stash-<n>.json` lists them. Loading merges each stashed version with
//! the workspace's changes since (none, usually: the files are just written).

use std::path::PathBuf;
use crate::program::BIT;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::checkout::{CheckoutReport, Strategy, To};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::repo::Repository;
use crate::workspace::files::{component_files, normalize_eol, WorkspaceIgnore};
use crate::workspace::Workspace;

const PREFIX: &str = "stash";

pub struct StashInfo {
    /// `stash-<n>`
    pub id: String,
    pub message: Option<String>,
    pub components: Vec<ComponentId>,
}

fn stash_dir(ws: &Workspace) -> PathBuf {
    ws.scope_path.join("stash")
}

/// The stash files, oldest first (by their number).
fn stash_files(ws: &Workspace) -> Vec<(u64, PathBuf)> {
    let mut out: Vec<(u64, PathBuf)> = std::fs::read_dir(stash_dir(ws))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let n = name.strip_prefix(&format!("{PREFIX}-"))?.strip_suffix(".json")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    out.sort();
    out
}

fn comp_id(v: &Value) -> ComponentId {
    ComponentId::new(v["scope"].as_str().unwrap_or_default(), v["name"].as_str().unwrap_or_default())
}

pub fn list(ws: &Workspace) -> Result<Vec<StashInfo>> {
    stash_files(ws)
        .into_iter()
        .map(|(n, p)| {
            let d: Value = serde_json::from_slice(&std::fs::read(&p)?).with_context(|| p.display().to_string())?;
            Ok(StashInfo {
                id: format!("{PREFIX}-{n}"),
                message: d["metadata"]["message"].as_str().map(String::from),
                components: d["stashCompsData"].as_array().into_iter().flatten().map(|c| comp_id(&c["id"])).collect(),
            })
        })
        .collect()
}

/// Stash the modified components (matching `pattern`), then reset them; `include_new`: the new ones too, removed from
/// the workspace (legacy's `--include-new`). Returns the stashed components.
pub fn save(ws: &Workspace, remote: &crate::remote::Remote, pattern: Option<&str>, message: Option<&str>, include_new: bool) -> Result<Vec<ComponentId>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let report = crate::status::status(ws)?;
    let selected: Option<Vec<ComponentId>> = pattern.map(|p| crate::deprecation::matching(ws, &bitmap.entries, p)).transpose()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let who = crate::global_config::Identity::load(&ws.root);
    let date = bitx_time::now_ms();
    let mut stashed = Vec::new();
    let mut comps_data = Vec::new();
    let mut objects: Vec<RawObject> = Vec::new();
    let mut targets = Vec::new();
    for st in report.components.iter().filter(|st| !st.is_new && st.is_modified()) {
        if selected.as_ref().is_some_and(|s| !s.contains(&st.id)) {
            continue;
        }
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == st.id) else { continue };
        let Some((data, parent)) = stash_modified(ws, &repo, &ignore, &root_dirs, entry, message, &who, &date, &mut objects)? else { continue };
        comps_data.push(data);
        targets.push((st.id.clone(), parent.clone(), parent));
        stashed.push(st.id.clone());
    }
    // new components (--include-new): the Version a snap would write, without a parent
    let mut new_ids = Vec::new();
    if include_new {
        let ctx = crate::fs_version::WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
        for st in report.components.iter().filter(|st| st.is_new && !st.locally_removed) {
            if selected.as_ref().is_some_and(|s| !s.contains(&st.id)) {
                continue;
            }
            let Some(entry) = bitmap.entries.iter().find(|e| e.id() == st.id) else { continue };
            let b = crate::show::build_from_workspace(&ctx, &ignore, &root_dirs, entry, Some(&repo), None)?;
            let mut files = Vec::new();
            for f in &b.files {
                let src = RawObject::source(normalize_eol(std::fs::read(&f.abs)?));
                let name = f.relative_path.rsplit('/').next().unwrap_or(&f.relative_path).to_string();
                files.push(json!({ "file": src.hash, "relativePath": f.relative_path, "name": name, "test": false }));
                objects.push(src);
            }
            let mut v = b.value;
            v["files"] = Value::Array(files);
            v["parents"] = json!([]);
            let mut log = json!({ "message": message.unwrap_or_default(), "date": date });
            if let Some(u) = &who.username {
                log["username"] = u.clone().into();
            }
            if let Some(e) = &who.email {
                log["email"] = e.clone().into();
            }
            v["log"] = log;
            let hash = crate::hash::random_hash();
            objects.push(RawObject::json_unchecked(ObjectType::Version, hash.clone(), &v)?);
            comps_data.push(json!({ "id": { "scope": st.id.scope, "name": st.id.name }, "hash": hash, "bitmapEntry": entry.value, "isNew": true }));
            new_ids.push(st.id.clone());
        }
    }
    if stashed.is_empty() && new_ids.is_empty() {
        return Ok(stashed);
    }
    write_stash(ws, &repo, &objects, message, comps_data)?;
    // the stashed components back at their versions
    if !targets.is_empty() {
        crate::checkout::write_versions_keeping_bitmap(ws, remote, &targets, To::Reset, Strategy::None)?;
    }
    // the new ones out of the workspace (legacy removeLocallyByIds): files and .bitmap entries
    if !new_ids.is_empty() {
        let opts = crate::remove::RemoveOptions { patterns: new_ids.iter().map(|i| i.to_string()).collect(), force: true, track: false, keep_files: false };
        let plan = crate::remove::plan(ws, &opts)?;
        crate::remove::apply(ws, &plan, &opts)?;
    }
    stashed.extend(new_ids);
    Ok(stashed)
}

/// One modified component stashed: its workspace files in a Version whose parent is the version it's at (the base a
/// load merges from), the objects added to `objects`. Returns its `stashCompsData` entry and that parent; None when
/// the local scope lacks its version.
#[allow(clippy::too_many_arguments)]
fn stash_modified(
    ws: &Workspace,
    repo: &Repository,
    ignore: &WorkspaceIgnore,
    root_dirs: &[String],
    entry: &crate::workspace::BitMapEntry,
    message: Option<&str>,
    who: &crate::global_config::Identity,
    date: &str,
    objects: &mut Vec<RawObject>,
) -> Result<Option<(Value, String)>> {
    let id = entry.id();
    let Some(model) = ModelComponent::load(repo, &id)? else { return Ok(None) };
    let Some(parent) = model.resolve(entry.version()) else { return Ok(None) };
    let Some(base) = Version::load(repo, &parent)? else { return Ok(None) };
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
    let old_test: std::collections::HashMap<&str, bool> =
        base.value["files"].as_array().into_iter().flatten().filter_map(|f| Some((f["relativePath"].as_str()?, f["test"].as_bool().unwrap_or(false)))).collect();
    let mut files = Vec::new();
    // (a component whose directory was deleted stashes no files)
    let on_disk = if ws.root.join(entry.root_dir()).is_dir() { component_files(ignore, entry.root_dir(), &nested)? } else { Vec::new() };
    for f in on_disk {
        let src = RawObject::source(normalize_eol(std::fs::read(&f.abs)?));
        let name = f.relative_path.rsplit('/').next().unwrap_or(&f.relative_path).to_string();
        files.push(json!({ "file": src.hash, "relativePath": f.relative_path, "name": name, "test": old_test.get(f.relative_path.as_str()).copied().unwrap_or(false) }));
        objects.push(src);
    }
    let mut v = base.value.clone();
    v["files"] = Value::Array(files);
    v["mainFile"] = entry.main_file().into();
    v["parents"] = json!([parent]);
    let mut log = json!({ "message": message.unwrap_or_default(), "date": date });
    if let Some(u) = &who.username {
        log["username"] = u.clone().into();
    }
    if let Some(e) = &who.email {
        log["email"] = e.clone().into();
    }
    v["log"] = log;
    let hash = crate::hash::random_hash();
    objects.push(RawObject::json_unchecked(ObjectType::Version, hash.clone(), &v)?);
    Ok(Some((json!({ "id": { "scope": id.scope, "name": id.name }, "hash": hash, "bitmapEntry": entry.value, "isNew": false }), parent)))
}

/// Write the stash's objects and its `stash-<n>.json` (legacy's format); returns `stash-<n>`.
fn write_stash(ws: &Workspace, repo: &Repository, objects: &[RawObject], message: Option<&str>, comps_data: Vec<Value>) -> Result<String> {
    for o in objects {
        repo.write(o)?;
    }
    let n = stash_files(ws).last().map(|(n, _)| n + 1).unwrap_or(1);
    let mut metadata = json!({});
    if let Some(m) = message {
        metadata["message"] = m.into();
    }
    let dir = stash_dir(ws);
    std::fs::create_dir_all(&dir)?;
    // indented by 4, as legacy writes it
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b"    "));
    serde::Serialize::serialize(&json!({ "metadata": metadata, "stashCompsData": comps_data }), &mut ser)?;
    std::fs::write(dir.join(format!("{PREFIX}-{n}.json")), out)?;
    Ok(format!("{PREFIX}-{n}"))
}

/// Stash these (modified) components as `stash save` does, leaving the workspace as it is: the safety stash `switch`
/// and `checkout` take before they touch unsnapped changes. Returns `stash-<n>`; None when none could be stashed.
pub fn save_keeping_workspace(ws: &Workspace, ids: &[ComponentId], message: &str) -> Result<Option<String>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let who = crate::global_config::Identity::load(&ws.root);
    let date = bitx_time::now_ms();
    let mut objects = Vec::new();
    let mut comps_data = Vec::new();
    for entry in bitmap.entries.iter().filter(|e| ids.contains(&e.id()) && !e.is_new()) {
        if let Some((data, _)) = stash_modified(ws, &repo, &ignore, &root_dirs, entry, Some(message), &who, &date, &mut objects)? {
            comps_data.push(data);
        }
    }
    if comps_data.is_empty() {
        return Ok(None);
    }
    write_stash(ws, &repo, &objects, Some(message), comps_data).map(Some)
}

/// Bring back a stash exactly, without merging: each component's files become the stashed ones (files it doesn't
/// have go) and its .bitmap entry the stashed one (version, config), then the stash is dropped. `switch -` restores
/// the safety stash of the switch it undoes this way. Returns the components restored.
pub fn restore_exact(ws: &Workspace, stash_id: &str) -> Result<Vec<ComponentId>> {
    let path = stash_dir(ws).join(format!("{}.json", stash_id.trim_end_matches(".json")));
    let d: Value = serde_json::from_slice(&std::fs::read(&path).with_context(|| format!("no stash {stash_id} ({BIT} stash list)"))?).with_context(|| path.display().to_string())?;
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut restored = Vec::new();
    let mut new_comps = Vec::new();
    for c in d["stashCompsData"].as_array().into_iter().flatten() {
        if c["isNew"].as_bool() == Some(true) {
            new_comps.push(c);
            continue;
        }
        let id = comp_id(&c["id"]);
        let Some(hash) = c["hash"].as_str() else { continue };
        let stashed = Version::load(&repo, hash)?.with_context(|| format!("the stashed version of {id} is missing from the local scope"))?;
        let entry = crate::workspace::BitMapEntry { key: id.name.clone(), value: c["bitmapEntry"].clone() };
        let dir = ws.root.join(entry.root_dir());
        let prefix = format!("{}/", entry.root_dir());
        let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
        let wanted: std::collections::HashSet<String> = stashed.files().iter().map(|f| f.relative_path.clone()).collect();
        if dir.is_dir() {
            for f in component_files(&ignore, entry.root_dir(), &nested)? {
                if !wanted.contains(&f.relative_path) {
                    std::fs::remove_file(&f.abs)?;
                }
            }
        }
        for f in stashed.files() {
            let p = dir.join(&f.relative_path);
            let body = repo.load_required(&f.hash)?.body;
            if std::fs::read(&p).ok().as_deref() == Some(body.as_slice()) {
                continue;
            }
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&p, body)?;
        }
        match bitmap.entries.iter_mut().find(|e| e.id() == id) {
            Some(e) => e.value = entry.value.clone(),
            None => bitmap.entries.push(entry),
        }
        restored.push(id);
    }
    ws.write_bitmap(&bitmap)?;
    restore_new(ws, &repo, &new_comps)?;
    restored.extend(new_comps.iter().map(|c| comp_id(&c["id"])));
    std::fs::remove_file(&path)?;
    Ok(restored)
}

/// Bring back a stash (`stash_id`, else the latest), then drop it.
pub fn load(ws: &Workspace, remote: &crate::remote::Remote, stash_id: Option<&str>, strategy: Strategy) -> Result<CheckoutReport> {
    let files = stash_files(ws);
    let path = match stash_id {
        Some(id) => {
            let p = stash_dir(ws).join(format!("{}.json", id.trim_end_matches(".json")));
            if !p.is_file() {
                bail!("no stash {id} ({BIT} stash list)");
            }
            p
        }
        None => match files.last() {
            Some((_, p)) => p.clone(),
            None => bail!("no stashed components found"),
        },
    };
    let d: Value = serde_json::from_slice(&std::fs::read(&path)?).with_context(|| path.display().to_string())?;
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let mut targets = Vec::new();
    let mut new_comps = Vec::new();
    for c in d["stashCompsData"].as_array().into_iter().flatten() {
        if c["isNew"].as_bool() == Some(true) {
            new_comps.push(c);
            continue;
        }
        let id = comp_id(&c["id"]);
        let Some(hash) = c["hash"].as_str() else { continue };
        let stashed = Version::load(&repo, hash)?.with_context(|| format!("the stashed version of {id} is missing from the local scope"))?;
        // merged from the version it was stashed from (its parent), like legacy's three-way merge
        let from = stashed.value["parents"].as_array().and_then(|p| p.first()).and_then(|p| p.as_str()).map(String::from);
        let from = from.or_else(|| {
            let e = bitmap.entries.iter().find(|e| e.id() == id)?;
            ModelComponent::load(&repo, &id).ok().flatten()?.resolve(e.version())
        });
        let Some(from) = from else { continue };
        targets.push((id, from, hash.to_string()));
    }
    let report = crate::checkout::write_versions_keeping_bitmap(ws, remote, &targets, To::Head, strategy)?;
    restore_new(ws, &repo, &new_comps)?;
    std::fs::remove_file(&path)?;
    Ok(report)
}

/// New components a stash removed from the workspace: their files written back to their rootDir and their
/// .bitmap entries restored as they were.
fn restore_new(ws: &Workspace, repo: &Repository, comps: &[&Value]) -> Result<()> {
    if comps.is_empty() {
        return Ok(());
    }
    let mut bitmap = ws.bitmap()?;
    for c in comps {
        let id = comp_id(&c["id"]);
        let hash = c["hash"].as_str().unwrap_or_default();
        let v = Version::load(repo, hash)?.with_context(|| format!("the stashed version of {id} is missing from the local scope"))?;
        let entry = crate::workspace::BitMapEntry { key: id.name.clone(), value: c["bitmapEntry"].clone() };
        let dir = ws.root.join(entry.root_dir());
        for f in v.files() {
            let path = dir.join(&f.relative_path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, repo.load_required(&f.hash)?.body)?;
        }
        if !bitmap.entries.iter().any(|e| e.id() == id) {
            bitmap.entries.push(entry);
        }
    }
    ws.write_bitmap(&bitmap)
}
