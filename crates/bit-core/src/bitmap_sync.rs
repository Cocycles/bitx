//! `bitmapAutoSync` (legacy's `Workspace.reconcileBitmapWithScopeIfNeeded`): with
//! `"teambit.workspace/workspace": { "bitmapAutoSync": true }`, the first bit command after git HEAD moved (a
//! `git pull` bringing in what `bitx ci merge --no-bitmap-commit` released without committing `.bitmap`) brings
//! `.bitmap` to the scope's main heads: each component's latest head fetched, an outdated entry moved to it, and a
//! new component that CI tagged meanwhile promoted to its scope and version. The synced HEAD is recorded in the
//! local scope's `last-pull-sync` (the sentinel), so later commands at the same HEAD skip all of it.
//!
//! Skipped on a lane, outside git, and in manifest mode. A failed fetch leaves the sentinel where it was: the next
//! command tries again.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Value};

use crate::models::{ComponentId, ModelComponent};
use crate::object::ObjectType;
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::{Workspace, BITMAP, WORKSPACE_JSONC};

const SENTINEL: &str = "last-pull-sync";

/// The sync when it's due, for the workspace around `start`: the number of `.bitmap` entries it moved (None when
/// it didn't run). A fetch failure is logged and isn't an error (the command goes on; legacy warns in its log).
pub fn reconcile_if_needed(start: &Path, remote: &Remote) -> Result<Option<usize>> {
    // cheap checks first: this runs before every command, and almost always stops here
    let Some(root) = workspace_root(start) else {
        return Ok(None);
    };
    if !auto_sync_enabled(&root) || !root.join(".git").exists() || !root.join(BITMAP).is_file() {
        return Ok(None);
    }
    let ws = Workspace::find(&root)?;
    let sentinel = sentinel_path(&ws);
    let synced = std::fs::read_to_string(&sentinel)
        .ok()
        .map(|s| s.trim().to_string());
    let Some(head) = git_head(&ws.root) else {
        return Ok(None);
    };
    if synced.as_deref() == Some(head.as_str()) {
        return Ok(None);
    }
    let mut bitmap = ws.bitmap()?;
    if bitmap.lane_id().is_some() {
        return Ok(None);
    }

    // every entry by an id with a scope: a new component (`bit add` on a branch, tagged by CI) by its defaultScope
    let lookup: Vec<(usize, ComponentId)> = bitmap
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_available_on_current_lane() && !e.local_only())
        .map(|(i, e)| (i, e.id()))
        .filter(|(_, id)| !id.scope.is_empty())
        .collect();
    let repo = Repository::open(&ws.scope_path)?;
    let ids: Vec<ComponentId> = lookup.iter().map(|(_, id)| id.clone()).collect();
    if let Err(e) = fetch_latest(&repo, remote, &ids) {
        crate::progress::log(&format!("bitmapAutoSync: failed to fetch latest scope objects: {e:#}. Continuing with the cached state. The next bit command will re-attempt the sync."));
        return Ok(None);
    }

    let mut moved = 0;
    for (i, id) in &lookup {
        let Some(model) = ModelComponent::load(&repo, id)? else {
            continue;
        };
        let Some(head) = model.head() else { continue };
        let version = model.display_version(&head);
        let entry = &mut bitmap.entries[*i];
        if entry.version() == version {
            continue;
        }
        if let Some(o) = entry.value.as_object_mut() {
            o.insert("version".into(), json!(version));
            if o.get("scope")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                o.insert("scope".into(), json!(id.scope));
                o.shift_remove("defaultScope");
            }
        }
        moved += 1;
    }
    if moved > 0 {
        ws.write_bitmap(&bitmap)?;
    }
    std::fs::write(&sentinel, &head)?;
    Ok(Some(moved))
}

/// The nearest directory up from `start` holding `workspace.jsonc` or `.bitmap` (`Workspace::find`'s rule, without
/// its side effects).
fn workspace_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| d.join(WORKSPACE_JSONC).is_file() || d.join(BITMAP).is_file())
        .map(Path::to_path_buf)
}

fn auto_sync_enabled(root: &Path) -> bool {
    let Ok(src) = std::fs::read_to_string(root.join(WORKSPACE_JSONC)) else {
        return false;
    };
    crate::workspace::jsonc::parse(&src)
        .is_ok_and(|c| c["teambit.workspace/workspace"]["bitmapAutoSync"] == true)
}

/// The sentinel lives in the local scope (`.bit/last-pull-sync`, or `.git/bit/…`), out of git's way.
fn sentinel_path(ws: &Workspace) -> PathBuf {
    ws.scope_path.join(SENTINEL)
}

/// git's HEAD commit: read from `.git` directly in the common layout (no process), else `git rev-parse HEAD`
/// (packed refs, worktrees). None when it can't be resolved (no commit yet).
fn git_head(root: &Path) -> Option<String> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        if let Ok(head) = std::fs::read_to_string(dot_git.join("HEAD")) {
            let head = head.trim();
            match head.strip_prefix("ref: ") {
                None if crate::hash::is_hash(head) => return Some(head.to_string()),
                Some(r) => {
                    if let Ok(sha) = std::fs::read_to_string(dot_git.join(r)) {
                        let sha = sha.trim();
                        if crate::hash::is_hash(sha) {
                            return Some(sha.to_string());
                        }
                    }
                }
                None => {}
            }
        }
    }
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && crate::hash::is_hash(&sha)).then_some(sha)
}

/// Each component's latest main head from its scope - components the scope doesn't have skipped - written into the
/// local scope with its index entry and remote main ref, then the dependencies the heads need.
fn fetch_latest(repo: &Repository, remote: &Remote, ids: &[ComponentId]) -> Result<()> {
    let mut by_scope: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for id in ids {
        by_scope
            .entry(id.scope.as_str())
            .or_default()
            .push(id.to_string());
    }
    let by_hash: HashMap<String, &ComponentId> =
        ids.iter().map(|id| (id.object_hash(), id)).collect();
    let mut heads: Vec<(ComponentId, String)> = Vec::new();
    for (scope, names) in by_scope {
        let opts = json!({
            "type": "component",
            "withoutDependencies": true,
            "includeArtifacts": false,
            "allowExternal": false,
            "includeVersionHistory": true,
            "ignoreMissingHead": true,
        });
        let fetched = remote.fetch(scope, &names, opts)?;
        for f in fetched
            .iter()
            .filter(|f| f.object.kind == ObjectType::Component)
        {
            let Some(id) = by_hash.get(&f.hash) else {
                continue;
            };
            if let Some(h) = f
                .object
                .json_value()
                .ok()
                .and_then(|v| v["head"].as_str().map(String::from))
            {
                heads.push(((*id).clone(), h));
            }
        }
        crate::import::write_objects(repo, &fetched)?;
    }
    for (id, head) in &heads {
        if let Some(model) = ModelComponent::load(repo, id)? {
            crate::import::update_index(repo, id, &model.hash)?;
        }
        crate::import::update_remote_ref(repo, id, head)?;
    }
    let missing = crate::import::fetch_dependencies(repo, remote, &heads)?;
    if !missing.is_empty() {
        anyhow::bail!(
            "dependencies not found on their scopes: {}",
            missing.join(", ")
        );
    }
    Ok(())
}
