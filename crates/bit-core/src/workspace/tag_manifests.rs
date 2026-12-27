//! What a manifest-mode tag wrote into the manifests (each tagged package's version, the pins on it, Cargo.lock),
//! kept in the scope until the tag is exported, so `bitx reset` (`reset --soft` for a soft tag's) can put the files
//! back. One record per tag: the
//! versions it made (with each package's manifest version before and after) and every file it edited, before and
//! after.
//!
//! A reset of a whole tag puts back each file still as the tag left it. A file edited since, or a reset of part of
//! a tag's packages, gets only the versions back: a package's manifest version that's still the tag's goes back to
//! the one before (with the pins on it, as a tag writes them); one changed since stays, and is reported.

use super::manifest_version;
use super::BitMap;
use crate::models::ComponentId;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

const FILE: &str = "tag-manifests.json";

/// A tagged package, for its record: (component, the Version's hash - none for a soft tag -, its manifest version
/// before the tag, the tag's version)
pub struct Tagged {
    pub id: ComponentId,
    pub hash: String,
    pub from: Option<String>,
    pub to: String,
}

/// The records file after a tag (`soft`: a soft tag, whose versions don't exist yet): its record added when it edited
/// files. A tag making a soft tag real takes over that soft tag's records (its versions get the new hashes: a reset of
/// the tag puts back what the soft tag wrote too - the tag itself writes nothing more). Records of versions no longer
/// staged (exported), and soft entries whose soft tag is gone (released, settled), are dropped. (path, content) to
/// write with the tag; None when nothing changed.
pub fn record(scope_path: &Path, root: &Path, bitmap: &BitMap, written: &manifest_version::Written, tagged: &[Tagged], staged: &HashSet<String>, soft: bool) -> Result<Option<(std::path::PathBuf, String)>> {
    let path = scope_path.join(FILE);
    let loaded = load(&path);
    let mut records = loaded.clone();
    if !soft {
        for r in records.iter_mut() {
            for v in r["versions"].as_array_mut().into_iter().flatten() {
                if v["soft"] != true {
                    continue;
                }
                let Some(t) = tagged.iter().find(|t| same_id(v, &t.id)) else { continue };
                if let Some(o) = v.as_object_mut() {
                    o.shift_remove("soft");
                    o.insert("hash".into(), json!(t.hash));
                }
            }
        }
    }
    let soft_pending = |v: &Value| bitmap.entries.iter().any(|e| same_id(v, &e.id()) && e.next_version().is_some());
    for r in records.iter_mut() {
        if let Some(vs) = r["versions"].as_array_mut() {
            vs.retain(|v| if v["soft"] == true { soft_pending(v) } else { staged.contains(v["hash"].as_str().unwrap_or_default()) });
        }
    }
    records.retain(|r| versions(r).next().is_some());
    if !written.files.is_empty() {
        let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        let mut files = serde_json::Map::new();
        for (p, after) in &written.files {
            let before = written.before.iter().find(|(b, _)| b == p).map(|(_, c)| c.clone()).unwrap_or_default();
            files.insert(rel(p), json!({ "before": before, "after": after }));
        }
        let versions: Vec<Value> = tagged
            .iter()
            .map(|t| {
                let mut v = json!({ "id": { "scope": t.id.scope, "name": t.id.name }, "hash": t.hash, "from": t.from, "to": t.to });
                if soft {
                    v["soft"] = json!(true);
                }
                v
            })
            .collect();
        records.push(json!({ "versions": versions, "files": files }));
    }
    if records == loaded {
        return Ok(None);
    }
    Ok(Some((path, format!("{}\n", crate::json::stringify_indent(&Value::Array(records), 2)?))))
}

/// The staged versions' hashes (`<scope>/staged-snaps`)
pub fn staged(scope_path: &Path) -> HashSet<String> {
    std::fs::read_to_string(scope_path.join("staged-snaps")).unwrap_or_default().lines().map(String::from).collect()
}

fn same_id(v: &Value, id: &ComponentId) -> bool {
    v["id"]["scope"] == id.scope.as_str() && v["id"]["name"] == id.name.as_str()
}

#[derive(Debug, Default)]
pub struct Restored {
    /// files written back (workspace-relative)
    pub files: Vec<String>,
    /// packages whose manifest version was changed since the tag, left as they are: (component, the version there)
    pub kept: Vec<(ComponentId, String)>,
}

/// After a reset of the versions `removed` (their hashes): the manifests back to before the tags that made them.
pub fn restore(scope_path: &Path, root: &Path, bitmap: &BitMap, removed: &HashSet<String>) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] != true && removed.contains(v["hash"].as_str().unwrap_or_default()))
}

/// After `bitx reset --soft` dropped the soft tags of `ids`: the manifests back to before those soft tags.
pub fn restore_soft(scope_path: &Path, root: &Path, bitmap: &BitMap, ids: &[ComponentId]) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] == true && ids.iter().any(|id| same_id(v, id)))
}

/// The manifests back to before the tags of the record entries `undone` matches; those entries leave the records.
fn restore_where(scope_path: &Path, root: &Path, bitmap: &BitMap, undone: &dyn Fn(&Value) -> bool) -> Result<Restored> {
    let path = scope_path.join(FILE);
    let mut records = load(&path);
    let mut out = Restored::default();
    if records.is_empty() {
        return Ok(out);
    }
    let mut written: Vec<String> = Vec::new();
    // the latest tag first: each puts its files back to what the one before it left
    for r in records.iter_mut().rev() {
        let hit = versions(r).filter(|v| undone(v)).count();
        if hit == 0 {
            continue;
        }
        let whole = hit == versions(r).count();
        // the whole tag undone: each file still as it left it goes back as it was
        if whole {
            for (rel, f) in r["files"].as_object().into_iter().flatten() {
                let p = root.join(rel);
                let (Some(before), Some(after)) = (f["before"].as_str(), f["after"].as_str()) else { continue };
                if std::fs::read_to_string(&p).is_ok_and(|now| now == after) {
                    std::fs::write(&p, before)?;
                    written.push(rel.clone());
                }
            }
        }
        // the rest: each reset package's own version, when it's still the tag's
        let mut back: Vec<(ComponentId, String)> = Vec::new();
        for v in versions(r).filter(|v| undone(v)) {
            let (Some(scope), Some(name), Some(to)) = (v["id"]["scope"].as_str(), v["id"]["name"].as_str(), v["to"].as_str()) else { continue };
            let id = ComponentId::new(scope, name);
            let Some(dir) = bitmap.entries.iter().find(|e| e.id() == id).map(|e| e.root_dir().to_string()) else { continue };
            let now = manifest_version::read(root, &dir);
            let from = v["from"].as_str();
            match now.as_deref() {
                Some(n) if n == to => {
                    if let Some(f) = from {
                        back.push((id, f.to_string()));
                    }
                }
                Some(n) if Some(n) != from => out.kept.push((id, n.to_string())),
                _ => {}
            }
        }
        if !back.is_empty() {
            let w = manifest_version::write(root, bitmap, &back)?;
            for (p, content) in &w.files {
                std::fs::write(p, content)?;
                written.push(p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/"));
            }
        }
        // the reset versions leave the record (all of them: the record goes)
        if let Some(vs) = r["versions"].as_array_mut() {
            vs.retain(|v| !undone(v));
        }
    }
    records.retain(|r| versions(r).next().is_some());
    if records.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        std::fs::write(&path, format!("{}\n", crate::json::stringify_indent(&Value::Array(records), 2)?))?;
    }
    written.sort();
    written.dedup();
    out.files = written;
    Ok(out)
}

fn load(path: &Path) -> Vec<Value> {
    crate::repo::read_json_opt(path).ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn versions(r: &Value) -> impl Iterator<Item = &Value> {
    r["versions"].as_array().into_iter().flatten()
}
