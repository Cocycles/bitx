//! What a manifest-mode tag wrote into the manifests (each tagged package's version, the pins on it, Cargo.lock),
//! kept in the scope until the tag is exported, so `bitx reset` (`reset --soft` for a soft tag's) can put the files
//! back. One record per tag: the versions it made (with each package's manifest version before and after) and every
//! file it edited, before and after.
//!
//! A reset of a whole tag puts back each file still exactly as the tag left it. Then each reset package's version
//! goes back, with the pins on it and the lock entries (a no-op in the files already put back, the fix in files
//! edited since): when the manifest still says the tag's version. One changed since stays, and is reported. A
//! record keeps the entries of versions already exported while any of its versions isn't, so a file a tag shares
//! with an exported package is never put back whole.
//!
//! Reads and writes of the records file happen under [`lock`]; the files a reset puts back are handed to the
//! caller, to write in the same transaction as the reset itself.

use super::manifest_version;
use super::BitMap;
use crate::models::ComponentId;
use crate::repo::Repository;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const FILE: &str = "tag-manifests.json";
const LOCK: &str = ".tag-manifests.lock";

/// A tagged package, for its record: (component, the Version's hash - none for a soft tag -, its manifest version
/// before the tag, the tag's version)
pub struct Tagged {
    pub id: ComponentId,
    pub hash: String,
    pub from: Option<String>,
    pub to: String,
}

/// The records file's lock, held from reading the records until the transaction writing them commits (released
/// when dropped). None where the filesystem can't lock.
pub fn lock(scope_path: &Path) -> Option<std::fs::File> {
    let path = scope_path.join(LOCK);
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).ok()?;
    crate::diag::lock::flock(&f, &path, "the tag records' lock", None, || {}).ok()?.then_some(f)
}

/// The versions not on their remote yet - main's and the current lane's (`export::staged`) - what a reset can still
/// undo. None when they can't be listed (nothing is pruned then).
pub fn staged_versions(repo: &Repository, bitmap: &BitMap) -> Option<HashSet<String>> {
    let mut out: HashSet<String> = crate::export::staged(repo, bitmap, None).ok()?.into_iter().flat_map(|s| s.versions).collect();
    if let Some(l) = bitmap.lane_id().and_then(|l| crate::heads::LaneId::parse(&l)) {
        if let Some(lane) = crate::heads::Lane::load(repo, &l).ok().flatten() {
            out.extend(crate::export::staged(repo, bitmap, Some(&lane)).ok()?.into_iter().flat_map(|s| s.versions));
        }
    }
    Some(out)
}

/// The records file after a tag (`soft`: a soft tag, whose versions don't exist yet): its record added when it edited
/// files. A tag making a soft tag real takes over that soft tag's records (its versions get the new hashes: a reset of
/// the tag puts back what the soft tag wrote too - the tag itself writes nothing more). A record goes once none of its
/// versions can be reset any more: none is in `staged` (the versions not exported, see [`staged_versions`]; None:
/// nothing pruned) and no soft tag of it is pending. (path, content) to write with the tag; None when nothing changed.
pub fn record(scope_path: &Path, root: &Path, bitmap: &BitMap, written: &manifest_version::Written, tagged: &[Tagged], staged: Option<&HashSet<String>>, soft: bool) -> Result<Option<(PathBuf, String)>> {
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
    if let Some(staged) = staged {
        let new: HashSet<&str> = tagged.iter().map(|t| t.hash.as_str()).filter(|h| !h.is_empty()).collect();
        let soft_pending = |v: &Value| bitmap.entries.iter().any(|e| same_id(v, &e.id()) && e.next_version().is_some());
        records.retain(|r| {
            versions(r).any(|v| {
                let h = v["hash"].as_str().unwrap_or_default();
                if v["soft"] == true { soft_pending(v) } else { staged.contains(h) || new.contains(h) }
            })
        });
    }
    if !written.files.is_empty() {
        let mut files = serde_json::Map::new();
        for (p, after) in &written.files {
            let before = written.before.iter().find(|(b, _)| b == p).map(|(_, c)| c.clone()).unwrap_or_default();
            files.insert(rel(root, p), json!({ "before": before, "after": after }));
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
    Ok(Some((path, render(&records)?)))
}

#[derive(Debug, Default)]
pub struct Restored {
    /// files put back (workspace-relative)
    pub files: Vec<String>,
    /// packages whose manifest version was changed since the tag, left as they are: (component, the version there)
    pub kept: Vec<(ComponentId, String)>,
    /// what to write, in the reset's transaction: the files put back, and the records file
    pub writes: Vec<(PathBuf, String)>,
}

/// For a reset of the versions `removed` (their hashes): the manifests as before the tags that made them.
pub fn restore(scope_path: &Path, root: &Path, bitmap: &BitMap, removed: &HashSet<String>) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] != true && removed.contains(v["hash"].as_str().unwrap_or_default()))
}

/// For `bitx reset --soft` dropping the soft tags of `ids`: the manifests as before those soft tags.
pub fn restore_soft(scope_path: &Path, root: &Path, bitmap: &BitMap, ids: &[ComponentId]) -> Result<Restored> {
    restore_where(scope_path, root, bitmap, &|v: &Value| v["soft"] == true && ids.iter().any(|id| same_id(v, id)))
}

/// The manifests as before the tags of the record entries `undone` matches (those entries leave the records):
/// computed in memory, nothing written.
fn restore_where(scope_path: &Path, root: &Path, bitmap: &BitMap, undone: &dyn Fn(&Value) -> bool) -> Result<Restored> {
    let path = scope_path.join(FILE);
    let mut records = load(&path);
    let mut out = Restored::default();
    if records.is_empty() {
        return Ok(out);
    }
    // the files as put back so far (each record starts from what the later ones left)
    let mut overlay: BTreeMap<PathBuf, String> = BTreeMap::new();
    let current = |overlay: &BTreeMap<PathBuf, String>, p: &Path| overlay.get(p).cloned().or_else(|| std::fs::read_to_string(p).ok());
    // each package's manifest version as put back so far (read from its manifest at first)
    let mut versions_now: HashMap<ComponentId, Option<String>> = HashMap::new();
    let mut touched = false;
    // the latest tag first: each puts its files back to what the one before it left
    for r in records.iter_mut().rev() {
        let hit = versions(r).filter(|v| undone(v)).count();
        if hit == 0 {
            continue;
        }
        touched = true;
        // each reset package: back to its version before when its manifest still says the tag's (or already says
        // the one before: its pins and lock entries may not)
        let mut back: Vec<(ComponentId, String)> = Vec::new();
        for v in versions(r).filter(|v| undone(v)) {
            let (Some(scope), Some(name), Some(to)) = (v["id"]["scope"].as_str(), v["id"]["name"].as_str(), v["to"].as_str()) else { continue };
            let id = ComponentId::new(scope, name);
            let Some(dir) = bitmap.entries.iter().find(|e| e.id() == id).map(|e| e.root_dir().to_string()) else { continue };
            let now = versions_now.entry(id.clone()).or_insert_with(|| manifest_version::read(root, &dir)).clone();
            let Some(from) = v["from"].as_str() else { continue };
            match now.as_deref() {
                Some(n) if n == to || n == from => {
                    if from != to {
                        back.push((id.clone(), from.to_string()));
                    }
                    versions_now.insert(id, Some(from.to_string()));
                }
                Some(n) => out.kept.push((id, n.to_string())),
                None => {}
            }
        }
        // the whole tag undone: each file still exactly as it left it goes back as it was
        if hit == versions(r).count() {
            for (relp, f) in r["files"].as_object().into_iter().flatten() {
                let p = root.join(relp);
                let (Some(before), Some(after)) = (f["before"].as_str(), f["after"].as_str()) else { continue };
                if current(&overlay, &p).is_some_and(|now| now == after) {
                    overlay.insert(p, before.to_string());
                }
            }
        }
        if !back.is_empty() {
            let w = manifest_version::write_over(root, bitmap, &back, &overlay)?;
            for (p, content) in w.files {
                overlay.insert(p, content);
            }
        }
        if let Some(vs) = r["versions"].as_array_mut() {
            vs.retain(|v| !undone(v));
        }
    }
    if !touched {
        return Ok(out);
    }
    for (p, content) in overlay {
        if std::fs::read_to_string(&p).ok().as_deref() != Some(content.as_str()) {
            out.files.push(rel(root, &p));
            out.writes.push((p, content));
        }
    }
    records.retain(|r| versions(r).next().is_some());
    out.writes.push((path, render(&records)?));
    out.files.sort();
    Ok(out)
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

fn render(records: &[Value]) -> Result<String> {
    Ok(format!("{}\n", crate::json::stringify_indent(&Value::Array(records.to_vec()), 2)?))
}

fn same_id(v: &Value, id: &ComponentId) -> bool {
    v["id"]["scope"] == id.scope.as_str() && v["id"]["name"] == id.name.as_str()
}

fn load(path: &Path) -> Vec<Value> {
    crate::repo::read_json_opt(path).ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn versions(r: &Value) -> impl Iterator<Item = &Value> {
    r["versions"].as_array().into_iter().flatten()
}
