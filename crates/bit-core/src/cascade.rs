//! Cascades of a lane's hidden updateDependents made here and not exported yet (`<scope>/staged-cascades.json`):
//! a fetch keeps them (the remote doesn't know them yet) and a reset of the snap that made them undoes them.
//! Each entry names its lane (`lane`: `scope/name`); an entry an older bitx wrote has none and counts as any lane's.

use std::collections::HashMap;

use anyhow::Result;
use serde_json::{json, Value};

use crate::heads::LaneId;
use crate::repo::Repository;

const FILE: &str = "staged-cascades.json";

fn load(repo: &Repository) -> Vec<Value> {
    std::fs::read(repo.path.join(FILE)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_array().cloned()).unwrap_or_default()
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

/// Whether `e` is an entry of `lane` (one without a lane, written by an older bitx, is any lane's).
fn of_lane(e: &Value, lane: &LaneId) -> bool {
    e["lane"].as_str().is_none_or(|l| l == lane.to_string())
}

/// The entries of `lane` (in the order they were made) and the others, kept as they are.
fn split(repo: &Repository, lane: &LaneId) -> (Vec<Value>, Vec<Value>) {
    load(repo).into_iter().partition(|e| of_lane(e, lane))
}

fn is_standalone(e: &Value) -> bool {
    e["by"].as_array().is_none_or(|b| b.is_empty())
}

/// Records the cascade snaps a snap made on `lane`: (component id, new hash, the hidden head it replaced), made because
/// of the snaps `by` - none: hidden snaps a merge made on its own (`lane merge main` merging a hidden updateDependent).
pub fn record(repo: &Repository, lane: &LaneId, cascades: &[(String, String, String)], by: &[String]) -> Result<()> {
    if cascades.is_empty() {
        return Ok(());
    }
    let mut entries = load(repo);
    for (id, hash, previous) in cascades {
        entries.push(json!({ "lane": lane.to_string(), "id": id, "hash": hash, "previous": previous, "by": by }));
    }
    save(repo, &entries)
}

/// The snaps `hashes` weren't made after all (recorded before they were written, and the write failed): forgotten.
pub fn forget(repo: &Repository, hashes: &[String]) {
    let entries = load(repo);
    let kept: Vec<Value> = entries.iter().filter(|e| !hashes.iter().any(|h| e["hash"] == h.as_str())).cloned().collect();
    if kept.len() != entries.len() {
        let _ = save(repo, &kept);
    }
}

/// A reset on `lane` removed the snaps `removed`: the cascades they made are undone, and the hidden snaps a merge made
/// on its own of `matches` components (legacy's reset includes the lane's hidden updateDependents) - all of them, or
/// with `head_only` only one that is still the component's hidden head (`hidden_heads`: id -> head), i.e. its last
/// snap. Each component goes back to the hidden head it had before the earliest undone entry. Returns (id, head to
/// restore, whether a merge's own snap is among the undone ones).
pub fn undo_reset(repo: &Repository, lane: &LaneId, removed: &[String], head_only: bool, matches: &dyn Fn(&str) -> bool, hidden_heads: &HashMap<String, String>) -> Result<Vec<(String, String, bool)>> {
    let (mine, others) = split(repo, lane);
    let by_removed = |e: &Value| e["by"].as_array().into_iter().flatten().any(|b| b.as_str().is_some_and(|b| removed.iter().any(|r| r == b)));
    let standalone_undone = |e: &Value| {
        is_standalone(e) && e["id"].as_str().is_some_and(matches) && (!head_only || e["id"].as_str().and_then(|i| hidden_heads.get(i)).is_some_and(|h| e["hash"] == h.as_str()))
    };
    let (gone, kept): (Vec<Value>, Vec<Value>) = mine.into_iter().partition(|e| by_removed(e) || standalone_undone(e));
    let mut restore: Vec<(String, String, bool)> = Vec::new();
    // the earliest undone entry of a component holds the head from before them all
    for e in &gone {
        let (Some(id), Some(prev)) = (e["id"].as_str(), e["previous"].as_str()) else { continue };
        let standalone = is_standalone(e);
        match restore.iter_mut().find(|(i, ..)| i == id) {
            Some(r) => r.2 |= standalone,
            None => restore.push((id.to_string(), prev.to_string(), standalone)),
        }
    }
    if !gone.is_empty() {
        save(repo, &[others, kept].concat())?;
    }
    Ok(restore)
}

/// The lane went back (`lane merge-abort`): its recorded snaps no longer among its hidden heads (`scope/name@hash`)
/// are dropped.
pub fn keep_only(repo: &Repository, lane: &LaneId, hidden_heads: &[String]) -> Result<()> {
    let (mine, others) = split(repo, lane);
    let n = mine.len();
    let kept: Vec<Value> = mine.into_iter().filter(|e| hidden_heads.iter().any(|u| u.rsplit_once('@').is_some_and(|(id, h)| e["id"] == id && e["hash"] == h))).collect();
    if kept.len() != n {
        save(repo, &[others, kept].concat())?;
    }
    Ok(())
}

/// Whether `lane` has hidden snaps a merge made on its own (see `undo_reset`) of `matches` components.
pub fn has_standalone(repo: &Repository, lane: &LaneId, matches: &dyn Fn(&str) -> bool) -> bool {
    split(repo, lane).0.iter().any(|e| is_standalone(e) && e["id"].as_str().is_some_and(matches))
}

/// Whether `hash` is a cascade snap made here that isn't exported yet.
pub fn is_local(repo: &Repository, hash: &str) -> bool {
    load(repo).iter().any(|e| e["hash"] == hash)
}

/// After an export of `lane` (None: main): its entries aren't local any more - the other lanes' stay. (Entries without
/// a lane go with any export, as before they had one.)
pub fn clear(repo: &Repository, lane: Option<&LaneId>) {
    let kept: Vec<Value> = load(repo).into_iter().filter(|e| e["lane"].as_str().is_some() && lane.is_none_or(|l| !of_lane(e, l))).collect();
    let _ = save(repo, &kept);
}
