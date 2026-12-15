//! Cascades of a lane's hidden updateDependents made here and not exported yet (`<scope>/staged-cascades.json`):
//! a fetch keeps them (the remote doesn't know them yet) and a reset of the snap that made them undoes them.

use anyhow::Result;
use serde_json::{json, Value};

use crate::repo::Repository;

const FILE: &str = "staged-cascades.json";

fn load(repo: &Repository) -> Vec<Value> {
    std::fs::read(repo.path.join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn save(repo: &Repository, entries: &[Value]) -> Result<()> {
    let path = repo.path.join(FILE);
    if entries.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    std::fs::write(path, serde_json::to_vec_pretty(entries)?)?;
    Ok(())
}

/// Records the cascade snaps a snap made: (component id, new hash, the hidden head it replaced), made because of
/// the snaps `by`.
pub fn record(
    repo: &Repository,
    cascades: &[(String, String, String)],
    by: &[String],
) -> Result<()> {
    if cascades.is_empty() {
        return Ok(());
    }
    let mut entries = load(repo);
    for (id, hash, previous) in cascades {
        entries.push(json!({ "id": id, "hash": hash, "previous": previous, "by": by }));
    }
    save(repo, &entries)
}

/// Whether `hash` is a cascade snap made here that isn't exported yet.
pub fn is_local(repo: &Repository, hash: &str) -> bool {
    load(repo).iter().any(|e| e["hash"] == hash)
}

/// After an export: nothing is local any more.
pub fn clear(repo: &Repository) {
    let _ = std::fs::remove_file(repo.path.join(FILE));
}

/// A reset removed the snaps `removed`: the cascades they made are undone - each component back to the hidden head
/// it had before the earliest of them. The (id, head) pairs to restore.
pub fn undo(repo: &Repository, removed: &[String]) -> Result<Vec<(String, String)>> {
    let entries = load(repo);
    let (gone, kept): (Vec<Value>, Vec<Value>) = entries.into_iter().partition(|e| {
        e["by"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|b| b.as_str().is_some_and(|b| removed.iter().any(|r| r == b)))
    });
    let mut restore: Vec<(String, String)> = Vec::new();
    // the earliest undone cascade of a component holds the head from before them all
    for e in &gone {
        let (Some(id), Some(prev)) = (e["id"].as_str(), e["previous"].as_str()) else {
            continue;
        };
        if !restore.iter().any(|(i, _)| i == id) {
            restore.push((id.to_string(), prev.to_string()));
        }
    }
    save(repo, &kept)?;
    Ok(restore)
}
