//! `bitx import`: fetch components from their remote scopes and write them into the workspace.
//! Mirrors legacy `bit import <id>` (scopes/scope/importer): objects into the local scope, files into
//! `defaultDirectory`, an entry in .bitmap, and the remote head in refs/remotes.

use std::collections::{BTreeMap, HashMap};
use crate::program::BIT;
use std::fs;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::error::{conflict, invalid_input, not_found, precondition_failed};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::object::ObjectType;
use crate::remote::{RawFetched, Remote};
use crate::repo::Repository;
use crate::workspace::bitmap::BitMapEntry;
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
pub struct Imported {
    pub id: ComponentId,
    pub version: String,
    pub root_dir: String,
    pub files: usize,
    pub latest: bool,
    pub objects: usize,
    /// the version imported records the component's deletion (bitx delete, exported)
    pub deleted: bool,
    /// `--merge`: files merged with conflicts (resolved by the strategy; `manual` leaves markers)
    pub conflicts: Vec<String>,
}

#[derive(Default)]
pub struct ImportOptions {
    /// a directory per component (`scope/name`, no version), over `path` (legacy writeToPathPerId)
    pub path_per_id: HashMap<String, String>,
    /// an occupied default directory (files in it, or another component's) → the next free `<dir>_N`
    pub write_to_empty_dir: bool,
    /// only the .bitmap entries: the files are already in place, nothing is written or checked
    pub track_only: bool,
    /// on a lane: the imported components become part of the lane, at the version imported (legacy --save-in-lane)
    pub save_in_lane: bool,
    /// directory override (single component)
    pub path: Option<String>,
    /// only fetch objects, don't write files/.bitmap
    pub objects_only: bool,
    /// patterns also match deprecated components
    pub include_deprecated: bool,
    /// write over a workspace component's local changes, a different local component with the same id, or an
    /// untracked non-empty directory (legacy's --override); without it, import refuses
    pub override_local: bool,
    /// a workspace component with local changes moves to the imported version with them merged in, conflicts
    /// resolved by the strategy (legacy's --merge[=manual|ours|theirs]); other components import as usual
    pub merge: Option<crate::checkout::Strategy>,
    /// collects the ids (asked without a version) the remote doesn't have (legacy missingIds: listed, not an
    /// error); None: such an id fails the import
    pub missing: Option<std::cell::RefCell<Vec<String>>>,
    /// the components are laid out as they are in their repository, under the root build their graphs recorded (a
    /// sign): their builds aren't joined to this workspace's
    pub as_in_repository: bool,
    /// a lane-only component asked at its snap is written though it has no main head (sign's checkout of a lane's
    /// seeders); a workspace's import of one refuses it, as legacy does
    pub lane_snaps: bool,
}

/// Patterns → the matching ids from each scope's component list (legacy's getRemoteCompIdsByWildcards, where `*`
/// is `.*`: `scope/*` takes nested names too); other ids as they are.
pub fn expand_patterns(remote: &Remote, ids: &[String], include_deprecated: bool) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in ids {
        if !raw.contains(['*', '?', '[', '{']) {
            out.push(raw.clone());
            continue;
        }
        let Some((scope, rest)) = raw.split_once('/') else {
            return Err(invalid_input(format!("a pattern needs the scope before the wildcards, like owner.scope/**, got \"{raw}\"")));
        };
        let listed = remote.list(scope, Some(rest))?;
        // every `*` crosses `/` (a lone one becomes `**`)
        let any_depth = {
            let mut out = String::new();
            let mut chars = raw.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '*' {
                    while chars.peek() == Some(&'*') {
                        chars.next();
                    }
                    out.push_str("**");
                } else {
                    out.push(c);
                }
            }
            out
        };
        let matched: Vec<String> = listed
            .into_iter()
            .filter(|(id, deprecated)| (include_deprecated || !deprecated) && crate::models::matches_pattern(id, &any_depth))
            .map(|(id, _)| id.to_string())
            .collect();
        // nothing matching: nothing to import (legacy succeeds)
        if matched.is_empty() {
            crate::progress::log(&format!("import: no components in {scope} match \"{raw}\""));
        }
        out.extend(matched);
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|i| seen.insert(i.clone()));
    Ok(out)
}

/// An owner's scopes on bit.cloud (legacy listScopesByOwner: `listScopes` by owner, 100 at a time).
pub fn owner_scopes(owner: &str) -> Result<Vec<String>> {
    const LIMIT: usize = 100;
    let q = "query listScopes($owners: [String!]!, $limit: Int!, $offset: Int!) { listScopes(filters: { owners: $owners }, limit: $limit, offset: $offset) { id } }";
    let mut out = Vec::new();
    loop {
        let d = crate::impact::symphony(q, serde_json::json!({ "owners": [owner], "limit": LIMIT, "offset": out.len() }))?;
        let page: Vec<String> = d["listScopes"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str().map(String::from)).collect();
        let more = page.len() >= LIMIT;
        out.extend(page);
        if !more {
            return Ok(out);
        }
    }
}

/// Every component of an owner's scopes (`--owner`), scope by scope like legacy: a scope that can't be
/// listed is skipped and returned with why, the rest import. (ids, scopes listed, failed scopes)
pub fn owner_ids(remote: &Remote, owner: &str, include_deprecated: bool) -> Result<(Vec<String>, usize, Vec<(String, String)>)> {
    let scopes = owner_scopes(owner)?;
    if scopes.is_empty() {
        return Err(not_found(format!("no scopes found for owner \"{owner}\"")));
    }
    let mut ids = Vec::new();
    let mut failed = Vec::new();
    for scope in &scopes {
        match remote.list(scope, Some("**")) {
            Ok(listed) => ids.extend(listed.into_iter().filter(|(_, deprecated)| include_deprecated || !deprecated).map(|(id, _)| id.to_string())),
            Err(e) => failed.push((scope.clone(), format!("{e:#}").lines().next().unwrap_or_default().to_string())),
        }
    }
    if ids.is_empty() {
        bail!("failed to import any components from owner \"{owner}\"");
    }
    Ok((ids, scopes.len(), failed))
}

/// What an import changed besides the components' files (a crate added to Cargo.toml's members…), for its report:
/// `take_notes` empties it.
static IMPORT_NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn take_notes() -> Vec<String> {
    std::mem::take(&mut *IMPORT_NOTES.lock().unwrap())
}

/// A child worktree's import: the additions its parent's Lane object would have got, recorded in the child's state
/// dir instead (`crate::worktree::LANE_ADDS`, the latest head per component).
fn record_lane_adds(state_dir: &std::path::Path, adds: &[(ComponentId, String)]) -> Result<()> {
    let path = state_dir.join(crate::worktree::LANE_ADDS);
    let mut all: Vec<Value> = crate::repo::read_json_opt(&path)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    for (id, head) in adds {
        let id = id.to_string();
        all.retain(|e| e["id"].as_str() != Some(id.as_str()));
        all.push(json!({ "id": id, "head": head }));
    }
    fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&all)?))?;
    Ok(())
}

pub fn import(ws: &Workspace, remote: &Remote, ids: &[String], opts: &ImportOptions) -> Result<Vec<Imported>> {
    let repo = Repository::open(&ws.scope_path)?;
    let config = ws.config()?;
    let default_dir = config
        .as_ref()
        .and_then(|c| c["teambit.workspace/workspace"]["defaultDirectory"].as_str().map(String::from))
        .unwrap_or_else(|| "{scope}/{name}".into());

    let ids = &expand_patterns(remote, ids, opts.include_deprecated)?;
    // on a lane: a component the lane has comes at its lane head (fetched as on the lane when it's exported)
    let bitmap_lane = ws.bitmap()?.lane.clone();
    let bitmap_lane_id = ws.bitmap()?.lane_id().and_then(|l| crate::heads::LaneId::parse(&l));
    let ws_lane: Option<crate::heads::Lane> = match &bitmap_lane_id {
        Some(l) => crate::heads::Lane::load(&repo, l)?,
        None => None,
    };
    // the lane .bitmap says was exported, even when its Lane object isn't local (a .bitmap from git, a scope that lost
    // it): its components' snaps live in the lane's scope, not their own (onLanesOnly) - fetched without the lane they
    // aren't found, and the workspace has no recorded dependencies to install (legacy's importCurrentObjects fetches
    // with the .bitmap's lane)
    let exported_bitmap_lane = bitmap_lane_id.as_ref().filter(|_| bitmap_lane.as_ref().is_some_and(|l| l["exported"] == true)).map(|l| l.to_string());
    let mut fetch_lane_id: Option<String> = ws_lane.as_ref().filter(|l| !l.is_new).map(|l| l.id.to_string()).or_else(|| ws_lane.is_none().then(|| exported_bitmap_lane.clone()).flatten());
    // a local lane not exported yet whose id the remote has (another workspace exported it): its components come at
    // the remote lane's heads (legacy)
    let mut remote_lane_heads: HashMap<ComponentId, String> = HashMap::new();
    if let Some(l) = ws_lane.as_ref().filter(|l| l.is_new) {
        if let Ok(lanes) = remote.list_lanes(&l.id.scope, &[l.id.to_string()]) {
            if let Some((_, comps)) = lanes.into_iter().find(|(id, _)| id.name == l.id.name) {
                remote_lane_heads = comps.into_iter().collect();
                fetch_lane_id = Some(l.id.to_string());
            }
        }
    }
    // group by scope: fetch requests per remote scope
    let mut by_scope: BTreeMap<String, Vec<(ComponentId, Option<String>)>> = BTreeMap::new();
    for raw in ids {
        // a package name (legacy imports by it): Bit's default naming - `@owner/scope.name.path` is
        // `owner.scope/name/path`; a scope directory remote's `@scope/name.path` is `scope/name/path`
        let from_package = raw.strip_prefix('@').and_then(|rest| {
            let (pkg, version) = match rest.rsplit_once('@') {
                Some((p, v)) => (p, Some(v)),
                None => (rest, None),
            };
            let (owner, tail) = pkg.split_once('/')?;
            let id = if remote.is_configured_remote(owner) {
                format!("{owner}/{}", tail.replace('.', "/"))
            } else {
                let (scope, name) = tail.split_once('.')?;
                format!("{owner}.{scope}/{}", name.replace('.', "/"))
            };
            Some(match version {
                Some(v) => format!("{id}@{v}"),
                None => id,
            })
        });
        let raw = from_package.as_ref().unwrap_or(raw);
        let (mut id, version) = ComponentId::parse(raw);
        // a scope without a dot (a scope directory remote, like `my-scope`) is known by its remote entry
        if id.scope.is_empty() {
            if let Some((scope, name)) = id.name.split_once('/').filter(|(s, _)| remote.is_configured_remote(s)) {
                id = ComponentId::new(scope, name);
            }
        }
        if id.scope.is_empty() {
            return Err(invalid_input(format!("\"{raw}\" has no scope; use the full id, e.g. owner.scope/{}", id.name)));
        }
        by_scope.entry(id.scope.clone()).or_default().push((id, version));
    }

    // import doesn't write over local work - checked before anything is fetched or written: a component with local
    // changes, a new component with the same id, or one the workspace created and never exported (two unrelated
    // histories under one id)
    if !opts.objects_only && !opts.override_local {
        let bitmap_before = ws.bitmap()?;
        let in_workspace: HashMap<ComponentId, bool> = bitmap_before.entries.iter().map(|e| (e.id(), e.is_new())).collect();
        let wanted: Vec<&ComponentId> = by_scope.values().flatten().map(|(id, _)| id).filter(|id| in_workspace.contains_key(*id)).collect();
        if !wanted.is_empty() {
            let changed: std::collections::HashSet<ComponentId> = crate::status::status(ws)?.components.into_iter().filter(|c| c.is_modified()).map(|c| c.id).collect();
            for id in wanted {
                let never_exported = ModelComponent::load(&repo, id)?.is_some_and(|m| {
                    m.value["remotes"].as_array().is_none_or(|a| a.is_empty())
                        && m.value["state"]["versions"].as_object().is_some_and(|v| !v.is_empty() && v.values().all(|s| s["local"] == true))
                });
                if in_workspace[id] {
                    return Err(conflict(format!("unable to import {id}: the workspace has a new component with this id (not exported). use --override to replace it")));
                }
                if never_exported {
                    return Err(conflict(format!("unable to import {id}: the workspace has its own, never exported component with this id. use --override to replace it")));
                }
                if changed.contains(id) && opts.merge.is_none() {
                    return Err(precondition_failed(format!("unable to import {id}: it has local changes. snap or tag them first, or use --override to discard them")));
                }
            }
        }
    }

    // on a lane, a component the lane has keeps its main head as it is locally: fetching the lane's history isn't an
    // update from main (legacy: `bit import` on a diverged lane leaves main's new snaps on the remote)
    let lane_main_heads: Vec<(ComponentId, String)> = match &ws_lane {
        Some(l) if !l.is_new => by_scope
            .values()
            .flatten()
            .filter(|(id, _)| l.components.contains_key(id))
            .filter_map(|(id, _)| ModelComponent::load(&repo, id).ok().flatten().and_then(|m| m.head()).map(|h| (id.clone(), h)))
            .collect(),
        _ => Vec::new(),
    };
    // every scope's components fetched up front from their own scopes, concurrently (requests of up to 50 ids), then
    // written. On a lane, what a component's own scope doesn't have - an onLanesOnly snap lives only in the lane's
    // scope (legacy's ObjectFetcher groupByLanes) - is asked from the lane's scope after; with no local Lane object
    // (the .bitmap's exported lane), for every id.
    let lane_scope: Option<String> = fetch_lane_id.as_deref().and_then(crate::heads::LaneId::parse).map(|l| l.scope);
    let on_lane = |id: &ComponentId| match &ws_lane {
        Some(l) => l.components.contains_key(id) || l.update_dependents.contains_key(id),
        None => remote_lane_heads.contains_key(id) || exported_bitmap_lane.is_some(),
    };
    let id_str = |id: &ComponentId, v: &Option<String>| match v {
        Some(v) => format!("{id}@{v}"),
        None => id.to_string(),
    };
    let requests: Vec<(String, Vec<String>)> = by_scope
        .iter()
        .flat_map(|(scope, comps)| {
            let ids: Vec<String> = comps.iter().map(|(id, v)| id_str(id, v)).collect();
            ids.chunks(50).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()
        })
        .collect();
    // (scope asked, ids, whether it's the lane's scope answering for the components of others)
    let fetch_all = |requests: &[(String, Vec<String>)], from_lane_scope: bool| -> Result<Vec<(String, Vec<RawFetched>)>> {
        use rayon::prelude::*;
        let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build()?;
        pool.install(|| {
            requests
                .par_iter()
                .map(|(scope, chunk)| {
                    let mut opts = json!({
                        "type": "component",
                        "withoutDependencies": true,
                        "includeArtifacts": false,
                        "allowExternal": from_lane_scope,
                        "includeVersionHistory": true,
                        "ignoreMissingHead": true,
                    });
                    if let Some(l) = &fetch_lane_id {
                        opts["laneId"] = l.clone().into();
                    }
                    match remote.fetch(scope, chunk, opts) {
                        Ok(f) => Ok((scope.clone(), f)),
                        // (a lane's scope that can't answer for them: the components stay as their own scopes left them)
                        Err(_) if from_lane_scope => Ok((scope.clone(), Vec::new())),
                        Err(e) => Err(e),
                    }
                })
                .collect::<Result<_>>()
        })
    };
    let took = std::time::Instant::now();
    let fetched_by_scope = fetch_all(&requests, false)?;
    let fetch_took = took.elapsed();
    let mut objects_of: HashMap<String, usize> = HashMap::new();
    // each component's head as the remote has it (the merged local model's head may be a local, unexported tag)
    let mut remote_head: HashMap<String, String> = HashMap::new();
    // the components their own scope returned: only those get main's remote ref
    let mut from_own_scope: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (scope, fetched) in &fetched_by_scope {
        *objects_of.entry(scope.clone()).or_default() += fetched.len();
        for f in fetched.iter().filter(|f| f.object.kind == ObjectType::Component) {
            from_own_scope.insert(f.hash.clone());
            if let Some(h) = f.object.json_value().ok().and_then(|v| v["head"].as_str().map(String::from)) {
                remote_head.insert(f.hash.clone(), h);
            }
        }
        write_objects(&repo, fetched)?;
    }
    crate::progress::log(&format!(
        "import: {} objects in {} requests fetched in {fetch_took:?}, written in {:?}",
        objects_of.values().sum::<usize>(),
        requests.len(),
        took.elapsed() - fetch_took
    ));
    if let Some(ls) = &lane_scope {
        let have = |id: &ComponentId, v: &Option<String>| {
            ModelComponent::load(&repo, id).ok().flatten().is_some_and(|m| match v {
                Some(v) => m.resolve(v).is_some_and(|h| repo.has(&h)),
                // (on the lane: its lane head; else main's head or latest tag)
                None => ws_lane.as_ref().and_then(|l| l.components.get(id).cloned()).or_else(|| remote_lane_heads.get(id).cloned()).or_else(|| m.head()).or_else(|| m.latest_tag().map(|(_, h)| h)).is_some_and(|h| repo.has(&h)),
            })
        };
        let missing: Vec<(String, Vec<String>)> = by_scope
            .iter()
            .filter(|(scope, _)| *scope != ls)
            .flat_map(|(scope, comps)| comps.iter().filter(|(id, v)| on_lane(id) && !have(id, v)).map(move |(id, v)| (scope.clone(), id_str(id, v))))
            .fold(Vec::new(), |mut acc: Vec<(String, Vec<String>)>, (scope, id)| {
                match acc.last_mut() {
                    Some((s, ids)) if *s == scope && ids.len() < 50 => ids.push(id),
                    _ => acc.push((scope, vec![id])),
                }
                acc
            });
        if !missing.is_empty() {
            let asked: Vec<(String, Vec<String>)> = missing.iter().map(|(_, ids)| (ls.clone(), ids.clone())).collect();
            for ((scope, _), (_, fetched)) in missing.iter().zip(fetch_all(&asked, true)?) {
                *objects_of.entry(scope.clone()).or_default() += fetched.len();
                // the exporter's copy of another scope's component: its versions and Versions, never its head (legacy
                // merges a non-origin Component without touching the head; its tags go to orphanedVersions)
                write_objects_non_origin(&repo, &fetched)?;
            }
        }
    }
    for (id, head) in &lane_main_heads {
        if let Some(m) = ModelComponent::load(&repo, id)? {
            if m.head().as_ref() != Some(head) {
                let mut v = m.value.clone();
                v["head"] = head.clone().into();
                let mut txn = crate::repo::Transaction::new();
                txn.replace_object(crate::object::RawObject::json(ObjectType::Component, m.hash.clone(), &v)?);
                txn.commit(&repo)?;
            }
        }
    }

    let mut results = Vec::new();
    // the Versions written to the workspace (workspace.jsonc's policy follows them, below)
    let mut written: Vec<Version> = Vec::new();
    // --merge: (workspace component, the version imported) merged after the rest is written
    let mut merges: Vec<(ComponentId, String)> = Vec::new();
    // --save-in-lane: components added to the current lane
    let mut lane_adds: Vec<(ComponentId, String)> = Vec::new();
    // the default dirs of the components this run writes new, made unique and non-nested as one batch (legacy's
    // fixDirsIfEqual + fixDirsIfNested over all the component writers): with "bar" and "bar/foo" both imported,
    // "bar" moves to "bar_1" whichever is written first
    // (parents whose nested components sit inside them as in their own repository: never moved off for them)
    let mut source_nested: std::collections::HashSet<ComponentId> = std::collections::HashSet::new();
    let batch_dirs: HashMap<ComponentId, String> = if opts.objects_only {
        HashMap::new()
    } else {
        let bitmap = ws.bitmap()?;
        let existing: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
        let mut planned: Vec<(ComponentId, String)> = Vec::new();
        for (id, _) in by_scope.values().flatten() {
            let asked = opts.path_per_id.get(&ComponentId::new(&id.scope, &id.name).to_string()).or(opts.path.as_ref());
            let tracked = bitmap.entries.iter().any(|e| e.id() == ComponentId::new(&id.scope, &id.name));
            if asked.is_none() && !tracked && !planned.iter().any(|(p, _)| p == id) {
                planned.push((id.clone(), component_dir(&default_dir, id)));
            }
        }
        let orig = planned.clone();
        resolve_dirs(&mut planned, &existing);
        keep_source_nesting(&repo, &by_scope, &orig, &mut planned, &existing, &mut source_nested);
        planned.into_iter().collect()
    };
    // the components' files, index entries and remote refs, written after the loop all at once ([`PendingWrites`]):
    // one component after the other, an import spent most of its time waiting on the file system
    let mut pending = PendingWrites { ws, repo: &repo, list: Vec::new(), index: Vec::new(), refs: Vec::new() };
    // .bitmap as the loop leaves it (each component added is written, and kept here: read again for each component,
    // with workspace.jsonc, it was most of placing them)
    let mut bitmap_now = ws.bitmap()?;
    // (what the workspace tracked before this import: the rest is new here, placed by the import)
    let tracked_before: std::collections::BTreeSet<ComponentId> = bitmap_now.entries.iter().map(|e| e.id()).collect();
    let took = std::time::Instant::now();
    for (scope, comps) in by_scope {
        // counted once per scope (on its first component), so totals add up
        let mut object_count = objects_of.get(&scope).copied().unwrap_or(0);

        for (id, version) in comps {
            let Some(model) = ModelComponent::load(&repo, &id)? else {
                match &opts.missing {
                    Some(missing) if version.is_none() => {
                        missing.borrow_mut().push(id.to_string());
                        continue;
                    }
                    _ => bail!("{scope} didn't return the component {id}"),
                }
            };
            let lane_head = ws_lane.as_ref().and_then(|l| l.components.get(&id).cloned()).or_else(|| remote_lane_heads.get(&id).cloned());
            // (a lane-only component asked at its snap - what `bitx sign --lane` checks out - has no main head: the
            // snap asked is the one written, main's ref left alone)
            let asked_snap = version.as_deref().filter(|v| crate::hash::is_hash(v)).and_then(|v| model.resolve(v)).filter(|_| opts.lane_snaps && lane_head.is_none() && model.head().is_none() && model.latest_tag().is_none());
            let Some(head) = lane_head.clone().or_else(|| model.head()).or_else(|| model.latest_tag().map(|(_, h)| h)).or_else(|| asked_snap.clone()) else {
                // fetching main heads (checkout, switch): a lane-only component has none, that's fine
                if opts.objects_only {
                    continue;
                }
                bail!("{id} has no versions");
            };
            pending.index.push((id.clone(), model.hash.clone()));
            match (&lane_head, &ws_lane) {
                // the lane's own head: main's remote ref stays as the remote has it
                (Some(_), Some(_)) => {
                    if let Some(h) = remote_head.get(&model.hash) {
                        pending.refs.push((id.clone(), h.clone()));
                    }
                }
                // (a component only the lane's scope returned: main's ref stays as it was)
                _ if !from_own_scope.contains(&model.hash) && lane_scope.is_some() => {}
                _ if asked_snap.is_some() => {}
                _ => pending.refs.push((id.clone(), remote_head.get(&model.hash).unwrap_or(&head).clone())),
            }

            let version_str = version.clone().unwrap_or_else(|| model.display_version(&head));
            let version_hash = model.resolve(&version_str).ok_or_else(|| not_found(format!("{id} has no version {version_str}")))?;
            let latest = version_hash == head;
            // on a lane that has the component, a snap asked by hash must be in the lane's history (legacy): another
            // lane's snap is refused, and one the remote doesn't have is reported missing - nothing written either way
            // (objects only - `bitx import` fetching the remote lane's heads - writes nothing to check)
            if let (Some(lh), Some(_), false) = (&lane_head, &ws_lane, opts.objects_only) {
                if version.as_deref().is_some_and(crate::hash::is_hash) && version_hash != *lh {
                    // (main's history counts too: a main version isn't another lane's snap)
                    let graph = crate::heads::VersionGraph::load(&repo, &id);
                    let in_history = graph.as_ref().is_ok_and(|g| {
                        let has = |head: &str| g.ancestors(head).is_ok_and(|a| a.iter().any(|h| *h == version_hash));
                        has(lh) || model.head().is_some_and(|m| m == version_hash || has(&m))
                    });
                    if !in_history {
                        if !repo.has(&version_hash) {
                            eprintln!(" · {id}@{version_str} is missing: the remote doesn't have it (nothing imported for it)");
                            continue;
                        }
                        bail!("unable to import {id}@{version_str}: the snap isn't in the history of the current lane (it belongs to another lane). switch to that lane, or merge it");
                    }
                }
            }
            // a version the remote doesn't have: reported missing, the rest imported (legacy's missingIds; exit 0)
            let Some(ver) = Version::load(&repo, &version_hash)? else {
                if version.is_some() {
                    eprintln!(" · {id}@{version_str} is missing: {scope} doesn't have it (nothing imported for it)");
                    continue;
                }
                bail!("{scope} didn't return {id}@{version_str}");
            };

            let objects = std::mem::take(&mut object_count);
            // the workspace's version and the remote's head each moved on (diverged): nothing is written - the
            // histories merge first (legacy's ComponentsPendingMerge)
            if !opts.objects_only && !opts.override_local && version.is_none() && lane_head.is_none() {
                if let (Some(entry), Some(theirs)) = (bitmap_now.entries.iter().find(|e| e.id() == id).cloned(), remote_head.get(&model.hash)) {
                    if let Some(ours) = model.resolve(entry.version()).filter(|o| o != theirs) {
                        let graph = crate::heads::VersionGraph::load(&repo, &id)?;
                        let ours_has_theirs = graph.ancestors(&ours).is_ok_and(|a| a.iter().any(|h| h == theirs));
                        let theirs_has_ours = graph.ancestors(theirs).is_ok_and(|a| a.iter().any(|h| h == &ours));
                        if !ours_has_theirs && !theirs_has_ours {
                            bail!(
                                "{id} has diverged: the workspace and the remote each have snaps the other doesn't (pending merge).\n  \
                                 merge them with {BIT} merge {id} (or {BIT} lane merge), or drop the local snaps with {BIT} reset {id}"
                            );
                        }
                    }
                }
            }
            if opts.objects_only {
                results.push(Imported { id, version: version_str, root_dir: String::new(), files: 0, latest, objects, deleted: is_deleted(&ver), conflicts: Vec::new() });
                continue;
            }
            let existing_root_dir = bitmap_now.entries.iter().find(|e| e.id() == id).map(|e| e.root_dir().to_string());
            // --merge: a workspace component is merged into the imported version (all of them at once, below)
            if let (Some(_), Some(dir)) = (opts.merge, &existing_root_dir) {
                merges.push((id.clone(), version_hash.clone()));
                results.push(Imported { id, version: version_str, root_dir: dir.clone(), files: 0, latest, objects, deleted: is_deleted(&ver), conflicts: Vec::new() });
                continue;
            }
            let asked_path = opts.path_per_id.get(&ComponentId::new(&id.scope, &id.name).to_string()).or(opts.path.as_ref());
            let root_dir = match (asked_path, existing_root_dir.clone()) {
                // `--path .` (or `./`, ``): the workspace root
                (Some(p), _) => match p.trim_start_matches("./").trim_end_matches('/') {
                    "" | "." => crate::workspace::files::WORKSPACE_ROOT_DIR.to_string(),
                    p => p.to_string(),
                },
                (None, Some(d)) => d,
                (None, None) => {
                    let existing: Vec<String> = bitmap_now.entries.iter().map(|e| e.root_dir().to_string()).collect();
                    let dir = component_dir(&default_dir, &id);
                    if let Some(bad) = dir.split('{').nth(1).and_then(|r| r.split('}').next()) {
                        bail!("defaultDirectory \"{default_dir}\" has an unknown placeholder {{{bad}}} (known: {{name}}, {{scope}}, {{scopeId}}, {{owner}})");
                    }
                    let dir = batch_dirs.get(&id).cloned().unwrap_or(dir);
                    let mut planned = vec![(id.clone(), dir)];
                    if !source_nested.contains(&id) {
                        resolve_dirs(&mut planned, &existing);
                    }
                    let dir = planned.remove(0).1;
                    // --write-to-empty-dir: `<dir>_1`, `<dir>_2`… until one is empty (or absent) and no component's
                    let occupied = |d: &str| existing.iter().any(|e| e == d) || pending.has_dir(d) || fs::read_dir(ws.root.join(d)).is_ok_and(|mut x| x.next().is_some());
                    if opts.write_to_empty_dir && occupied(&dir) {
                        (1..).map(|n| format!("{dir}_{n}")).find(|d| !occupied(d)).expect("a free directory")
                    } else {
                        dir
                    }
                }
            };
            let root = crate::workspace::files::WORKSPACE_ROOT_DIR;
            // a package root (a single-package repo's own package, tracked at ".") re-imported onto itself: an
            // ordinary component update, not a workspace-root write - every other write at the root stays guarded
            let own_package_root = root_dir == root
                && existing_root_dir.as_deref() == Some(root)
                && bitmap_now.entries.iter().any(|e| e.is_package_root() && e.id() == ComponentId::new(&id.scope, &id.name));
            if (root_dir == root || existing_root_dir.as_deref() == Some(root)) && !own_package_root {
                check_workspace_root_write(ws, &repo, &id, &ver, &root_dir, existing_root_dir.as_deref(), asked_path.map(String::as_str), opts.override_local)?;
            }
            // a directory no component tracks, with files in it (or files this import writes there): not written over
            // (legacy)
            else if !opts.override_local && !opts.track_only && existing_root_dir.is_none() {
                let abs = ws.root.join(&root_dir);
                if pending.has_dir(&root_dir) || fs::read_dir(&abs).is_ok_and(|mut d| d.next().is_some()) {
                    bail!("unable to import {id} into {root_dir}: the directory isn't empty. use --path to choose another, or --override to write over it");
                }
            }
            let files = if opts.track_only {
                0
            } else {
                // (every path checked now, as the write did: nothing of a version naming a file outside is written)
                let files = files_that_land(ws, &repo, &ver, &root_dir);
                check_contained_paths(files.iter().map(|f| f.relative_path.as_str()))?;
                let n = files.len();
                let before = bitmap_now.entries.iter().find(|e| e.id() == id).cloned();
                pending.list.push(PendingFiles { id: id.clone(), root_dir: root_dir.clone(), files, before });
                n
            };
            add_bitmap_entry(&mut bitmap_now, &id, &version_str, ver.main_file().unwrap_or("index.ts"), &root_dir);
            ws.write_bitmap(&bitmap_now)?;
            // (a manifest-mode workspace's map is made from its manifests: as they now read)
            if ws.is_manifest_mode() {
                bitmap_now = ws.bitmap()?;
            }
            let deleted = version_deleted(&repo, remote, &model, &ver);
            written.push(Version { hash: ver.hash.clone(), value: ver.value.clone() });
            if opts.save_in_lane && ws_lane.as_ref().is_some_and(|l| !l.contains(&id)) {
                lane_adds.push((id.clone(), version_hash.clone()));
            }
            results.push(Imported { id, version: version_str, root_dir, files, latest, objects, deleted, conflicts: Vec::new() });
        }
    }
    let (planned_took, queued) = (took.elapsed(), pending.list.iter().map(|p| p.files.len()).sum::<usize>());
    pending.flush()?;
    crate::progress::log(&format!("import: {} components placed in {planned_took:?}, their {queued} files written in {:?}", results.len(), took.elapsed() - planned_took));
    if let (Some(strategy), false) = (opts.merge, merges.is_empty()) {
        let report = crate::checkout::merge_versions(ws, remote, &merges, strategy)?;
        for c in report.checked {
            if let Some(r) = results.iter_mut().find(|r| r.id == c.id) {
                r.files = c.written;
                r.conflicts = c.conflicts;
            }
        }
    }
    // crates and Python projects: built here by their own tools (their manifest as it builds outside its repository,
    // what they depend on brought along, registered as members)
    let took = std::time::Instant::now();
    let native = crate::import_native::after_import(ws, remote, &repo, &mut results, &tracked_before, opts)?;
    IMPORT_NOTES.lock().unwrap().extend(native);
    if !written.is_empty() {
        update_policy_after_import(ws, &written)?;
    }
    crate::progress::log(&format!("import: native projects and workspace.jsonc's policy in {:?}", took.elapsed()));
    // a child worktree: the Lane is its parent's - the additions are recorded in the child's state, and its `.bitmap`
    // entries reach the parent's lane through apply and the parent's next snap (crate::worktree::LANE_ADDS)
    if let (Some(_), false, true) = (&ws_lane, lane_adds.is_empty(), repo.path != repo.shared) {
        record_lane_adds(&repo.path, &lane_adds)?;
    } else if let (Some(l), false) = (&ws_lane, lane_adds.is_empty()) {
        let mut txn = crate::repo::Transaction::new();
        txn.replace_object(crate::checkout::lane_object_with(&repo, l, &lane_adds)?);
        txn.commit(&repo)?;
    }
    Ok(results)
}

/// workspace.jsonc's dependency policy after components are written (legacy's component writer, -x or not): an
/// imported component's own package leaves the policy (it's a workspace component now, legacy
/// removeFromWorkspaceConfig), and the policy follows the versions the components depend on
/// (updateDepsInWorkspaceConfig: a higher range updated, a newer exact version a conflict).
/// The written components' own packages out of workspace.jsonc's policy (they're workspace components now).
pub(crate) fn remove_packages_from_policy(ws: &Workspace, written: &[Version]) -> Result<()> {
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let Ok(src) = fs::read_to_string(&path) else { return Ok(()) };
    let out = without_packages(&src, written)?;
    if out != src {
        fs::write(&path, out)?;
    }
    Ok(())
}

fn without_packages(src: &str, written: &[Version]) -> Result<String> {
    let mut src = src.to_string();
    let packages: Vec<String> = written
        .iter()
        .filter_map(|v| {
            v.value["extensions"].as_array()?.iter().find(|e| crate::models::ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT)).and_then(|e| e["data"]["packageName"].as_str().map(String::from))
        })
        .collect();
    for pkg in &packages {
        for field in ["dependencies", "peerDependencies", "devDependencies"] {
            src = crate::workspace::jsonc::remove_key(&src, &[crate::fs_version::DEP_RESOLVER_ASPECT, "policy", field, pkg])?.0;
        }
    }
    Ok(src)
}

fn update_policy_after_import(ws: &Workspace, written: &[Version]) -> Result<()> {
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let Ok(mut src) = fs::read_to_string(&path) else { return Ok(()) };
    let before = src.clone();
    src = without_packages(&src, written)?;
    let cfg = crate::workspace::jsonc::parse(&src)?;
    let mut update = crate::config_merge::checkout_policy_update(&cfg, written, false, false);
    if !update.updates.is_empty() || !update.conflicts.is_empty() {
        src = crate::config_merge::apply_workspace_policy(&src, &mut update);
        if let Some(e) = &update.conflict_write_error {
            eprintln!("{e}");
        }
    }
    if src != before {
        fs::write(&path, src)?;
    }
    Ok(())
}

/// Whether the Version `hash` records its component's deletion (false when the scope doesn't have it).
pub(crate) fn head_is_deleted(repo: &Repository, hash: &str) -> bool {
    Version::load(repo, hash).ok().flatten().is_some_and(|v| is_deleted(&v))
}

/// Whether the Version `hash` records its component's deletion: None when the local scope can't say (the Version
/// isn't here, or can't be read) - for a guard that must not let an unknown through.
pub fn deleted_state(repo: &Repository, hash: &str) -> Option<bool> {
    Version::load(repo, hash).ok().flatten().map(|v| is_deleted(&v))
}

/// Whether the imported version is deleted: it records the deletion, or the head's deletion covers it (`delete
/// --range` / `--snaps`, legacy getRemoveInfo). The head's Version is fetched when the local scope lacks it.
fn version_deleted(repo: &Repository, remote: &Remote, model: &ModelComponent, ver: &Version) -> bool {
    if is_deleted(ver) {
        return true;
    }
    let Some(head) = model.head().filter(|h| *h != ver.hash) else { return false };
    let id = ComponentId::new(model.value["scope"].as_str().unwrap_or_default(), model.value["name"].as_str().unwrap_or_default());
    if !repo.has(&head) && !id.scope.is_empty() {
        let _ = crate::checkout::fetch_version(repo, remote, &id, &head);
    }
    let Some(cfg) = Version::load(repo, &head).ok().flatten().and_then(|h| {
        h.value["extensions"].as_array().and_then(|a| a.iter().find(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove")).map(|e| e["config"].clone()))
    }) else {
        return false;
    };
    match model.tag_of(&ver.hash) {
        Some(t) => cfg["range"].as_str().and_then(crate::install::range::Range::parse).zip(crate::semver::Semver::parse(&t)).is_some_and(|(r, t)| r.satisfies(&t)),
        None => cfg["snaps"].as_array().is_some_and(|s| s.iter().any(|x| x.as_str() == Some(ver.hash.as_str()))),
    }
}

/// Whether a Version records its component's deletion (`teambit.component/remove` removed: true).
pub(crate) fn is_deleted(v: &Version) -> bool {
    v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"] == true)
}

/// Write fetched objects as received. A Component that already exists locally is merged:
/// remote tags and head are added, local-only state is kept.
pub(crate) fn write_objects(repo: &Repository, fetched: &[RawFetched]) -> Result<()> {
    write_objects_from(repo, fetched, true)
}

/// Objects another scope returned for a component (a lane's scope serving the exporter's copy): written as
/// `write_objects` does, except a Component, which never moves the local head - its tags the local one doesn't have
/// become orphaned versions, and one new here is written without a head (legacy ModelComponentMerger with
/// isIncomingFromOrigin false). Its snaps are their Version objects, written as fetched.
pub(crate) fn write_objects_non_origin(repo: &Repository, fetched: &[RawFetched]) -> Result<()> {
    let (components, rest): (Vec<&RawFetched>, Vec<&RawFetched>) = fetched.iter().partition(|f| f.object.kind == ObjectType::Component);
    let rest: Vec<RawFetched> = rest.into_iter().map(|f| RawFetched { hash: f.hash.clone(), compressed: f.compressed.clone(), object: f.object.clone() }).collect();
    write_objects_from(repo, &rest, true)?;
    // (each read-modify-write of a Component under the scope's write lock: another bitx command's commit can't land
    // between the read and the write)
    let _writing = crate::scope_write::lock(&repo.path)?;
    for f in components {
        let _guard = component_writes();
        let incoming = f.object.json_value()?;
        let existing = repo.load(&f.hash)?.map(|o| o.json_value()).transpose()?;
        let merged = merge_non_origin(existing.as_ref(), &incoming);
        let obj = crate::object::RawObject::json(ObjectType::Component, f.hash.clone(), &merged)?;
        repo.write_pointer_object(&f.hash, &obj.compress()?)?;
    }
    Ok(())
}

/// A non-origin Component merged into the local one (or none): head untouched (none for a new one), incoming tags
/// not in `versions` added to `orphanedVersions`.
fn merge_non_origin(local: Option<&Value>, incoming: &Value) -> Value {
    let mut out = match local {
        Some(l) => l.clone(),
        None => {
            let mut v = incoming.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("head");
                o.insert("versions".into(), json!({}));
                o.insert("orphanedVersions".into(), json!({}));
                o.remove("state");
            }
            v
        }
    };
    let versions: std::collections::HashSet<String> = out["versions"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    let mut orphaned = out["orphanedVersions"].as_object().cloned().unwrap_or_default();
    for key in ["versions", "orphanedVersions"] {
        for (k, v) in incoming[key].as_object().into_iter().flatten() {
            if !versions.contains(k) {
                orphaned.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    out["orphanedVersions"] = Value::Object(orphaned);
    out
}

/// `write_objects`; `own_scope`: fetched from the components' own scope (not a dependent's copy), whose Component
/// is authoritative - a local one with an unrelated history (the component deleted and created again there) keeps
/// its versions as orphaned (legacy).
///
/// The objects that point at others (Components, Lanes) are written after the rest, in the order received; the rest
/// (Versions, files, histories: each its own file, independent of the others) side by side - one after the other,
/// an import of a few thousand objects spent most of its time waiting on the file system. Copies of one object
/// (two scopes' answers) are still written in turn.
pub(crate) fn write_objects_from(repo: &Repository, fetched: &[RawFetched], own_scope: bool) -> Result<()> {
    use rayon::prelude::*;
    let (pointers, content): (Vec<&RawFetched>, Vec<&RawFetched>) = fetched.iter().partition(|f| matches!(f.object.kind, ObjectType::Component | ObjectType::Lane | ObjectType::LaneHistory));
    let (histories, content): (Vec<&RawFetched>, Vec<&RawFetched>) = content.into_iter().partition(|f| f.object.kind == ObjectType::VersionHistory);
    let mut copies: HashMap<&str, Vec<&RawFetched>> = HashMap::new();
    for f in content {
        copies.entry(f.hash.as_str()).or_default().push(f);
    }
    copies.into_par_iter().try_for_each(|(_, same)| same.into_iter().try_for_each(|f| write_content_object(repo, f)))?;
    // (the histories merged and the pointers read, merged and written under the scope's write lock, taken once after
    // the lock-free content writes above)
    let _writing = if pointers.is_empty() && histories.is_empty() { None } else { crate::scope_write::lock(&repo.path)? };
    write_version_histories(repo, &histories)?;
    for f in pointers {
        if f.object.kind == ObjectType::Component {
            let _guard = component_writes();
            match repo.load(&f.hash)? {
                Some(existing) => {
                    let merged = merge_component(&existing.json_value()?, &f.object.json_value()?, own_scope);
                    let obj = crate::object::RawObject::json(ObjectType::Component, f.hash.clone(), &merged)?;
                    // renamed over the old one: the object is never missing, not even for a moment
                    repo.write_pointer_object(&f.hash, &obj.compress()?)?;
                }
                None => repo.write_pointer_object(&f.hash, &f.compressed)?,
            }
            continue;
        }
        // a Lane or a LaneHistory: as fetched
        repo.write_pointer_object(&f.hash, &f.compressed)?;
    }
    Ok(())
}

/// A fetched object that points at no other (not a Component or a Lane): a VersionHistory merged, a Version unless
/// the local one is newer, anything else when the scope lacks it.
fn write_content_object(repo: &Repository, f: &RawFetched) -> Result<()> {
    match f.object.kind {
        ObjectType::VersionHistory => write_version_history(repo, f),
        ObjectType::Version => write_version(repo, f),
        _ if !repo.has(&f.hash) => repo.write_compressed(&f.hash, &f.compressed),
        _ => Ok(()),
    }
}

/// A fetched Version written over the local copy unless the local one is newer (legacy
/// ObjectsWritable.mergeVersionObject). A Version is mutable: a remote build (Ripple, `sign`) records its builder
/// data, `buildStatus` and a `modified` entry on the same hash after the snap was exported, and an import must bring
/// that - skipping a Version the scope already has left the local one pending, without its build.
pub(crate) fn write_version(repo: &Repository, f: &RawFetched) -> Result<()> {
    let Some(local) = repo.read_compressed(&f.hash)? else {
        return repo.write_compressed(&f.hash, &f.compressed);
    };
    if local == f.compressed {
        return Ok(());
    }
    let local_modified = repo.load(&f.hash)?.and_then(|o| o.json_value().ok()).as_ref().and_then(version_last_modified);
    let fetched_modified = f.object.json_value().ok().as_ref().and_then(version_last_modified);
    if let (Some(l), Some(r)) = (local_modified, fetched_modified) {
        if l > r {
            return Ok(());
        }
    }
    repo.write_compressed(&f.hash, &f.compressed)
}

/// A Version's last modification (legacy Version.lastModified): the date of its last `modified` entry, else its
/// log's date - epoch milliseconds.
pub(crate) fn version_last_modified(v: &Value) -> Option<i64> {
    let date = |d: &Value| d.as_str().and_then(|s| s.parse().ok()).or_else(|| d.as_i64());
    match v["modified"].as_array().and_then(|m| m.last()) {
        Some(last) => date(&last["date"]),
        None => date(&v["log"]["date"]),
    }
}

/// One read-modify-write of a Component object at a time in this process. Fetches run on several threads at once
/// (`switch --fetch` fetches the lane and main's heads in parallel, a bulk fetch writes each batch as it lands) and
/// may bring the same Component from two scopes: each merge must start from the other's result. Removing the old
/// object before writing the merged one also left a moment where the other thread found none and wrote its copy
/// as it came - which the merge then didn't replace, losing the tags only the local copy had (a lane switch then
/// stayed on main's version).
fn component_writes() -> std::sync::MutexGuard<'static, ()> {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WRITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A fetched VersionHistory merged into the local one (legacy ObjectsWritable.mergeVersionHistory →
/// VersionHistory.merge): the incoming versions, plus those only the local copy lists. A component's history on
/// main and on a lane in another scope come from different scopes and neither copy has the other's snaps:
/// overwriting one with the other loses half the graph, and divergence falls back to walking Version objects.
pub(crate) fn write_version_history(repo: &Repository, f: &RawFetched) -> Result<()> {
    // (across processes: a snap's commit re-reads and merges histories under the same lock - taken before the
    // in-process stripe, the order write_version_histories takes them in)
    let _writing = crate::scope_write::lock(&repo.path)?;
    merge_version_history(repo, f)
}

/// [`write_version_history`] for many histories: the scope's write lock taken once, on this thread, and the merges
/// side by side under it. (One lock per history serialized a bulk fetch's threads on it.)
pub(crate) fn write_version_histories(repo: &Repository, fetched: &[&RawFetched]) -> Result<()> {
    if fetched.is_empty() {
        return Ok(());
    }
    let _writing = crate::scope_write::lock(&repo.path)?;
    // (the workers don't take the lock: this process holds it, and the stripes keep them apart. Plain scoped threads,
    // not rayon: a rayon worker waiting inside the loop could steal another task that takes the lock, and wait for
    // this thread, which waits for it)
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(fetched.len().div_ceil(16)).max(1);
    if threads == 1 {
        return fetched.iter().try_for_each(|f| merge_version_history(repo, f));
    }
    let chunk = fetched.len().div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = fetched.chunks(chunk).map(|part| s.spawn(move || part.iter().try_for_each(|f| merge_version_history(repo, f)))).collect();
        handles.into_iter().try_for_each(|h| h.join().unwrap_or_else(|_| Err(anyhow!("a VersionHistory merge panicked"))))
    })
}

/// The merge itself; the caller holds the scope's write lock (or this process does, for its workers).
fn merge_version_history(repo: &Repository, f: &RawFetched) -> Result<()> {
    // (one read-modify-write of a history at a time: parallel fetches may bring the same component's history from two
    // scopes - a lock per first hex digit of its hash, so different histories are written side by side)
    static MERGING: [std::sync::Mutex<()>; 16] = [const { std::sync::Mutex::new(()) }; 16];
    let stripe = f.hash.as_bytes().first().and_then(|b| (*b as char).to_digit(16)).unwrap_or(0) as usize;
    let _guard = MERGING[stripe].lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut local) = repo.load(&f.hash)?.and_then(|o| o.json_value().ok()) else {
        return repo.write_pointer_object(&f.hash, &f.compressed);
    };
    let incoming = f.object.json_value()?;
    let mut versions: Vec<Value> = incoming["versions"].as_array().cloned().unwrap_or_default();
    let known: std::collections::HashSet<String> = versions.iter().filter_map(|v| v["hash"].as_str().map(String::from)).collect();
    let local_only: Vec<Value> = local["versions"].as_array().into_iter().flatten().filter(|v| !v["hash"].as_str().is_some_and(|h| known.contains(h))).cloned().collect();
    if local_only.is_empty() {
        return repo.write_pointer_object(&f.hash, &f.compressed);
    }
    versions.extend(local_only);
    local["versions"] = Value::Array(versions);
    let merged = crate::object::RawObject::json(ObjectType::VersionHistory, f.hash.clone(), &local)?;
    repo.write_pointer_object(&f.hash, &merged.compress()?)
}

/// The flattened dependencies of `comps` (component, Version hash) that the local scope lacks, fetched into it (with
/// their index entries): from each dependency's own scope, else from a dependent's scope - which keeps a copy of
/// what its components depend on (legacy's fallback, after a scope lost a component). Returns the dependencies
/// found nowhere (`scope/name@version`).
pub fn fetch_dependencies(repo: &Repository, remote: &Remote, comps: &[(ComponentId, String)]) -> Result<Vec<String>> {
    // (dependency, version) → the scopes of the components depending on it
    let mut wanted: BTreeMap<(ComponentId, String), Vec<String>> = BTreeMap::new();
    for (id, hash) in comps {
        let Some(v) = Version::load(repo, hash)? else { continue };
        let flattened: Vec<(String, String, String)> = v.value["flattenedDependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| Some((d["scope"].as_str()?.to_string(), d["name"].as_str()?.to_string(), d["version"].as_str()?.to_string())))
            .collect();
        // where a copy may be: the component's scope, then the scopes of its other dependencies (the dependency's own
        // dependents among them - a scope keeps what its components depend on)
        let mut chain: Vec<String> = vec![id.scope.clone()];
        for (scope, _, _) in &flattened {
            if !chain.contains(scope) {
                chain.push(scope.clone());
            }
        }
        for (scope, name, ver) in &flattened {
            let dep = ComponentId::new(scope, name);
            let have = ModelComponent::load(repo, &dep)?.and_then(|m| m.resolve(ver)).is_some_and(|h| repo.has(&h));
            if !have {
                let dependents = wanted.entry((dep, ver.clone())).or_default();
                for s in chain.iter().filter(|s| *s != scope) {
                    if !dependents.contains(s) {
                        dependents.push(s.clone());
                    }
                }
            }
        }
    }
    if wanted.is_empty() {
        return Ok(vec![]);
    }
    let opts = json!({ "type": "component", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true, "includeVersionHistory": true });
    let found = |repo: &Repository, dep: &ComponentId, ver: &str| ModelComponent::load(repo, dep).ok().flatten().and_then(|m| m.resolve(ver)).is_some_and(|h| repo.has(&h));
    let store = |repo: &Repository, fetched: &[RawFetched], own_scope: bool| -> Result<()> {
        write_objects_from(repo, fetched, own_scope)?;
        for f in fetched.iter().filter(|f| f.object.kind == ObjectType::Component) {
            if let Ok(v) = f.object.json_value() {
                if let (Some(scope), Some(name)) = (v["scope"].as_str(), v["name"].as_str()) {
                    update_index(repo, &ComponentId::new(scope, name), &f.hash)?;
                }
            }
        }
        Ok(())
    };
    // 1. from the dependents' scopes, which hold what their components were snapped with (legacy imports a
    //    component with its dependencies from its own scope)
    for ((dep, ver), dependents) in &wanted {
        let id = format!("{dep}@{ver}");
        for scope in dependents.iter().filter(|s| **s != dep.scope) {
            if found(repo, dep, ver) {
                break;
            }
            if let Ok(fetched) = remote.fetch(scope, std::slice::from_ref(&id), opts.clone()) {
                store(repo, &fetched, false)?;
            }
        }
    }
    // 2. what no dependent had: from each dependency's own scope
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (dep, ver) in wanted.keys().filter(|(d, v)| !found(repo, d, v)) {
        by_scope.entry(dep.scope.clone()).or_default().push(format!("{dep}@{ver}"));
    }
    for (scope, ids) in &by_scope {
        if let Ok(fetched) = remote.fetch(scope, ids, opts.clone()) {
            store(repo, &fetched, true)?;
        }
    }
    Ok(wanted.keys().filter(|(d, v)| !found(repo, d, v)).map(|(d, v)| format!("{d}@{v}")).collect())
}

/// Remote versions/orphaned tags win where they don't conflict; the remote head becomes the head unless
/// the local component has local (unexported) versions.
fn merge_component(local: &Value, remote: &Value, authoritative: bool) -> Value {
    let mut out = merge_component_maps(local, remote, authoritative);
    drop_orphans_that_are_versions(&mut out);
    out
}

/// A tag is either a version or an orphaned version, never both (legacy's model-component validation refuses to
/// persist such an object: "exists in orphanedVersions but it exists also in versions"). A version wins.
pub(crate) fn drop_orphans_that_are_versions(component: &mut Value) {
    let versions: std::collections::HashSet<String> = component["versions"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    if let Some(orphaned) = component.get_mut("orphanedVersions").and_then(|o| o.as_object_mut()) {
        orphaned.retain(|k, _| !versions.contains(k));
    }
}

/// Whether a Component has a tag in both `versions` and `orphanedVersions`.
pub(crate) fn has_orphans_that_are_versions(component: &Value) -> bool {
    let Some(orphaned) = component["orphanedVersions"].as_object() else { return false };
    component["versions"].as_object().is_some_and(|versions| orphaned.keys().any(|k| versions.contains_key(k)))
}

/// Marks the scope's index as scanned by `repair_orphaned_version_overlaps`: its mtime and size when it was clean.
const COMPONENTS_VALIDATED: &str = "cache/components-validated";

/// Rewrites, in place, the scope's Component objects that have a tag in both `versions` and `orphanedVersions`
/// (written by bitx before merges dropped the overlap; legacy's runtime refuses to persist them). Each original is
/// kept under `<scope>/tmp/repaired-components/` first. Idempotent: returns how many were repaired.
/// A one-time migration in effect: every Component bitx writes is written without the overlap (`RawObject::json`), so
/// the scan runs again only once index.json changed since the last clean one (a fetch can bring an object as it is).
pub fn repair_orphaned_version_overlaps(repo: &Repository) -> Result<usize> {
    use rayon::prelude::*;
    let index_key = || -> Option<String> {
        let m = fs::metadata(repo.index_path()).ok()?;
        let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
        Some(format!("v1 {mtime} {}", m.len()))
    };
    let marker = repo.path.join(COMPONENTS_VALIDATED);
    let key = index_key();
    if key.is_some() && fs::read_to_string(&marker).ok() == key {
        return Ok(0);
    }
    let index = repo.read_index()?;
    let mut hashes: Vec<&str> = index.components.iter().filter(|c| !c.is_symlink).map(|c| c.hash.as_str()).collect();
    hashes.sort_unstable();
    hashes.dedup();
    let affected: Vec<(String, Vec<u8>, Value)> = hashes
        .par_iter()
        .filter_map(|h| {
            let compressed = repo.read_compressed(h).ok()??;
            let obj = crate::object::RawObject::decompress(&compressed).ok()?;
            if obj.kind != ObjectType::Component {
                return None;
            }
            let v = obj.json_value().ok()?;
            has_orphans_that_are_versions(&v).then(|| (h.to_string(), compressed, v))
        })
        .collect();
    let mark_clean = || {
        if let Some(k) = index_key() {
            let _ = fs::create_dir_all(marker.parent().unwrap()).and_then(|_| fs::write(&marker, k));
        }
    };
    if affected.is_empty() {
        mark_clean();
        return Ok(0);
    }
    let backup = repo.path.join("tmp").join("repaired-components");
    fs::create_dir_all(&backup)?;
    let mut txn = crate::repo::Transaction::new();
    for (hash, compressed, v) in &affected {
        let saved = backup.join(hash);
        // (a backup from an earlier repair is the original: never overwritten)
        if !saved.exists() {
            fs::write(&saved, compressed)?;
        }
        // (RawObject::json drops the overlap)
        txn.replace_object(crate::object::RawObject::json(ObjectType::Component, hash.clone(), v)?);
    }
    txn.commit(repo)?;
    mark_clean();
    Ok(affected.len())
}

fn merge_component_maps(local: &Value, remote: &Value, authoritative: bool) -> Value {
    let mut out = local.clone();
    // the component's own scope has an unrelated history (no tag in common, none of ours unexported): it was created
    // again - ours become orphaned versions, its versions and head are the component's
    let has_local_versions = local["state"]["versions"].as_object().is_some_and(|m| m.values().any(|s| s["local"] == true));
    // (a dependent's cached copy with an unrelated history: its versions are orphaned here, ours stay)
    if let (false, Some(lv), Some(rv)) = (authoritative, local["versions"].as_object(), remote["versions"].as_object()) {
        if !lv.is_empty() && !rv.is_empty() && !lv.keys().any(|k| rv.contains_key(k)) {
            let mut orphaned = local["orphanedVersions"].as_object().cloned().unwrap_or_default();
            for (k, v) in rv {
                orphaned.entry(k.clone()).or_insert_with(|| v.clone());
            }
            out["orphanedVersions"] = Value::Object(orphaned);
            return out;
        }
    }
    if let (true, false, Some(lv), Some(rv)) = (authoritative, has_local_versions, local["versions"].as_object(), remote["versions"].as_object()) {
        if !lv.is_empty() && !rv.is_empty() && !lv.keys().any(|k| rv.contains_key(k)) {
            let mut orphaned = local["orphanedVersions"].as_object().cloned().unwrap_or_default();
            for (k, v) in lv {
                orphaned.entry(k.clone()).or_insert_with(|| v.clone());
            }
            out["orphanedVersions"] = Value::Object(orphaned);
            out["versions"] = remote["versions"].clone();
            if let Some(h) = remote.get("head") {
                out["head"] = h.clone();
            }
            return out;
        }
    }
    for key in ["versions", "orphanedVersions"] {
        if let Some(r) = remote[key].as_object() {
            let entry = out.as_object_mut().unwrap().entry(key).or_insert_with(|| json!({}));
            if let Some(m) = entry.as_object_mut() {
                for (k, v) in r {
                    m.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
    let has_local = local["state"]["versions"].as_object().is_some_and(|m| m.values().any(|s| s["local"] == true));
    if !has_local {
        if let Some(h) = remote.get("head") {
            out["head"] = h.clone();
        }
    }
    out
}

pub(crate) fn update_index(repo: &Repository, id: &ComponentId, hash: &str) -> Result<()> {
    update_index_many(repo, &[(id.clone(), hash.to_string())])
}

/// [`update_index`] for several components (component, its Component object's hash), index.json written once: as
/// one call each, in order, would leave it.
pub(crate) fn update_index_many(repo: &Repository, entries: &[(ComponentId, String)]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let _writing = crate::scope_write::lock(&repo.path)?;
    let path = repo.index_path();
    let mut v = crate::repo::read_json_opt(&path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if v.is_array() {
        v = json!({ "components": v, "lanes": [] });
    }
    let comps = v["components"].as_array_mut().ok_or_else(|| anyhow!("index.json is malformed"))?;
    replace_id_entries(comps, entries, |id, hash| json!({ "id": { "scope": id.scope, "name": id.name }, "isSymlink": false, "hash": hash }));
    // (renamed into place: a reader never sees it half written)
    repo.write_pointer_file(&path, format!("{}\n", crate::json::stringify_indent(&v, 2)?).as_bytes())?;
    Ok(())
}

/// The entries of `items` (`{ id: { scope, name }, … }`) for the components of `entries` dropped, and each of those
/// appended (`make`), the last one of a component that's there twice: as dropping and appending them one at a time.
fn replace_id_entries(items: &mut Vec<Value>, entries: &[(ComponentId, String)], make: impl Fn(&ComponentId, &str) -> Value) {
    let last: HashMap<(&str, &str), usize> = entries.iter().enumerate().map(|(i, (id, _))| ((id.scope.as_str(), id.name.as_str()), i)).collect();
    items.retain(|c| !matches!((c["id"]["scope"].as_str(), c["id"]["name"].as_str()), (Some(s), Some(n)) if last.contains_key(&(s, n))));
    items.extend(entries.iter().enumerate().filter(|(i, (id, _))| last[&(id.scope.as_str(), id.name.as_str())] == *i).map(|(_, (id, h))| make(id, h)));
}

pub(crate) fn update_remote_ref(repo: &Repository, id: &ComponentId, head: &str) -> Result<()> {
    update_lane_ref(repo, &id.scope, "main", id, head)
}

/// [`update_remote_ref`] for several components (component, head), each remote scope's ref written once.
pub(crate) fn update_remote_refs(repo: &Repository, entries: &[(ComponentId, String)]) -> Result<()> {
    let mut by_scope: BTreeMap<&str, Vec<(ComponentId, String)>> = BTreeMap::new();
    for (id, head) in entries {
        by_scope.entry(id.scope.as_str()).or_default().push((id.clone(), head.clone()));
    }
    for (scope, entries) in by_scope {
        update_lane_refs(repo, scope, "main", &entries)?;
    }
    Ok(())
}

pub(crate) fn update_lane_ref(repo: &Repository, remote_scope: &str, lane: &str, id: &ComponentId, head: &str) -> Result<()> {
    update_lane_refs(repo, remote_scope, lane, &[(id.clone(), head.to_string())])
}

fn update_lane_refs(repo: &Repository, remote_scope: &str, lane: &str, entries: &[(ComponentId, String)]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let _writing = crate::scope_write::lock(&repo.path)?;
    let path = repo.shared.join("refs").join("remotes").join(remote_scope).join(lane);
    let mut items = crate::repo::read_json_opt(&path)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    replace_id_entries(&mut items, entries, |id, head| json!({ "id": { "scope": id.scope, "name": id.name }, "head": head }));
    fs::create_dir_all(path.parent().unwrap())?;
    repo.write_pointer_file(&path, crate::json::stringify_indent(&Value::Array(items), 2)?.as_bytes())?;
    Ok(())
}

fn increment_path(p: &str, all: &[String]) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("{p}_{n}");
        if !all.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// The folder a component's version recorded it in, in its own repository: its bitx graph's root package's `dir` (a
/// Java module's). None without one.
fn recorded_dir(repo: &Repository, id: &ComponentId, version: &Option<String>) -> Option<String> {
    let model = ModelComponent::load(repo, id).ok()??;
    let hash = match version {
        Some(v) => model.resolve(v)?,
        None => model.head().or_else(|| model.latest_tag().map(|(_, h)| h))?,
    };
    let v = Version::load(repo, &hash).ok()??;
    let g = repo.load(v.value["dependenciesGraphRef"].as_str()?).ok()??.json_value().ok()?;
    if g["schemaVersion"] != "bitx/1" {
        return None;
    }
    let root = g["root"].as_str()?;
    g["packages"][root]["dir"].as_str().map(|d| crate::core_envs::normalize(d))
}

/// After [`resolve_dirs`]: a parent moved off its folder (`moshi` → `moshi_1`) only because components nested in it
/// take folders inside (`moshi/japicmp`) gets its folder back when its own repository had them so - each nested one at
/// the same path under the parent's folder there as here (a Gradle project and its subprojects): the import lays them
/// out as their build has them, and their project paths and settings match it. Such parents and their nested ones go
/// into `kept`: placed where planned, never moved off each other.
fn keep_source_nesting(repo: &Repository, by_scope: &BTreeMap<String, Vec<(ComponentId, Option<String>)>>, orig: &[(ComponentId, String)], planned: &mut [(ComponentId, String)], existing: &[String], kept: &mut std::collections::HashSet<ComponentId>) {
    let version_of = |id: &ComponentId| by_scope.values().flatten().find(|(i, _)| i == id).map(|(_, v)| v.clone()).unwrap_or(None);
    let mut recorded: HashMap<ComponentId, Option<String>> = HashMap::new();
    let mut rec = |id: &ComponentId| recorded.entry(id.clone()).or_insert_with(|| recorded_dir(repo, id, &version_of(id))).clone();
    for i in 0..planned.len() {
        let (id, o) = &orig[i];
        if planned[i].1 == *o || existing.iter().any(|e| e == o || e.starts_with(&format!("{o}/"))) {
            continue;
        }
        let children: Vec<usize> = (0..orig.len()).filter(|&j| j != i && orig[j].1.starts_with(&format!("{o}/"))).collect();
        if children.is_empty() || children.iter().any(|&j| planned[j].1 != orig[j].1) {
            continue;
        }
        let Some(parent_src) = rec(id) else { continue };
        let nested_as_there = children.iter().all(|&j| {
            let rest = &orig[j].1[o.len() + 1..];
            let want = if parent_src == "." { rest.to_string() } else { format!("{parent_src}/{rest}") };
            rec(&orig[j].0).is_some_and(|d| d == want)
        });
        // (and only to a folder no other component of this import has: else the legacy rule's)
        if nested_as_there && !(0..planned.len()).any(|j| j != i && planned[j].1 == *o) {
            planned[i].1 = o.clone();
            kept.insert(id.clone());
            // (and the nested ones stay inside it, written after it or before)
            kept.extend(children.iter().map(|&j| orig[j].0.clone()));
        }
    }
}

/// component-writer's fixDirsIfEqual + fixDirsIfNested: make the planned dirs of a batch unique and
/// non-nested, without moving components already in .bitmap.
pub fn resolve_dirs(planned: &mut [(ComponentId, String)], existing: &[String]) {
    // equal dirs: prefix with the owner, else increment
    let mut all: Vec<String> = planned.iter().map(|(_, d)| d.clone()).collect();
    let dups: std::collections::BTreeSet<String> =
        all.iter().filter(|d| all.iter().filter(|x| x == d).count() > 1).cloned().collect();
    for dup in dups {
        for (id, dir) in planned.iter_mut().filter(|(_, d)| *d == dup) {
            let owner = id.scope.split_once('.').map(|(o, _)| o).unwrap_or("");
            let prefixed = format!("{owner}/{dup}");
            *dir = if !owner.is_empty() && !dup.starts_with(owner) && !all.contains(&prefixed) {
                prefixed
            } else {
                increment_path(dir, &all)
            };
            all.push(dir.clone());
        }
    }
    // a dir that is a parent of another planned dir moves to "<dir>_N"
    let all_dirs: Vec<String> = planned.iter().map(|(_, d)| d.clone()).collect();
    let parents: Vec<usize> = (0..planned.len())
        .filter(|&i| all_dirs.iter().any(|d| d.starts_with(&format!("{}/", planned[i].1))))
        .collect();
    let mut all_paths: Vec<String> = existing.to_vec();
    all_paths.extend(parents.iter().map(|&i| planned[i].1.clone()));
    for i in parents {
        if existing.contains(&planned[i].1) {
            continue;
        }
        let new = increment_path(&planned[i].1, &all_paths);
        planned[i].1 = new;
    }
    // a planned dir that is a parent of an existing rootDir moves too
    for (_, dir) in planned.iter_mut() {
        if existing.iter().any(|d| d.starts_with(&format!("{dir}/"))) && !existing.contains(dir) {
            *dir = increment_path(dir, &all_paths);
        }
    }
    // a planned dir inside an existing rootDir: move the base of the planned path
    for (_, dir) in planned.iter_mut() {
        if let Some(parent) = existing.iter().find(|d| dir.starts_with(&format!("{d}/"))).cloned() {
            let new_base = increment_path(&parent, &all_paths);
            *dir = dir.replacen(&parent, &new_base, 1);
        }
    }
}

/// `defaultDirectory` placeholders: {name}, {scopeId}, {scope} (name part), {owner}.
pub fn component_dir(template: &str, id: &ComponentId) -> String {
    let (owner, scope_name) = id.scope.split_once('.').unwrap_or(("", id.scope.as_str()));
    let dir = template.replace("{name}", &id.name).replace("{scopeId}", &id.scope).replace("{scope}", scope_name).replace("{owner}", owner);
    // always inside the workspace: an empty placeholder (no scope, no owner) leaves no leading or doubled `/`
    dir.split('/').filter(|s| !s.is_empty() && *s != "." && *s != "..").collect::<Vec<_>>().join("/")
}

/// Whether a Version is of a workspace-root component: the marker its versions carry (`isRoot` aspect data).
pub(crate) fn is_workspace_root_version(v: &Version) -> bool {
    v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some(crate::snap::WORKSPACE_ROOT_ASPECT) && e["data"]["isRoot"] == true)
}

/// The files of `ver` a write to `root_dir` lands: never the versioned `.bitmap` (the live map isn't written from
/// a copy, and one in a sub-directory makes a broken nested workspace); at the workspace root, none a nested
/// component owns.
fn files_that_land(ws: &Workspace, repo: &Repository, ver: &Version, root_dir: &str) -> Vec<crate::models::VersionFile> {
    let nested: Vec<String> = if root_dir == crate::workspace::files::WORKSPACE_ROOT_DIR {
        ws.bitmap().map(|b| b.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| d != crate::workspace::files::WORKSPACE_ROOT_DIR && !d.is_empty()).collect()).unwrap_or_default()
    } else {
        Vec::new()
    };
    // (never its build members' files: theirs, a version an older bitx tagged recorded them too)
    crate::workspace::files::without_members_files(repo, ver.files()).into_iter().filter(|f| f.relative_path != ".bitmap" && !nested.iter().any(|d| f.relative_path.starts_with(&format!("{d}/")))).collect()
}

/// Legacy's guards for a write at the workspace root: only a workspace-root component goes there, and stays there;
/// no write goes through a symbolic link (not even with --override); and the user's own files there aren't
/// overwritten without --override (the workspace.jsonc `bit init` just generated is, while nothing is tracked).
#[allow(clippy::too_many_arguments)]
fn check_workspace_root_write(ws: &Workspace, repo: &Repository, id: &ComponentId, ver: &Version, root_dir: &str, existing: Option<&str>, path: Option<&str>, override_local: bool) -> Result<()> {
    let root = crate::workspace::files::WORKSPACE_ROOT_DIR;
    if !is_workspace_root_version(ver) {
        bail!("unable to import \"{id}\" to the workspace root, it is not a workspace-root component. use --path to write it to a directory");
    }
    if existing == Some(root) && root_dir != root {
        bail!(
            "unable to write \"{id}\" to \"{}\", it is tracked at the workspace root, which is the workspace itself.\nrun \"bit remove {}\" first if the workspace should stop tracking its root",
            path.unwrap_or(root_dir),
            ComponentId::new(&id.scope, &id.name)
        );
    }
    let landing = files_that_land(ws, repo, ver, root);
    let mut in_the_way: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for f in &landing {
        let segs: Vec<&str> = f.relative_path.split('/').collect();
        for i in 1..=segs.len() {
            in_the_way.insert(segs[..i].join("/"));
        }
    }
    for p in &in_the_way {
        if fs::symlink_metadata(ws.root.join(p)).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!("unable to write \"{id}\" to the workspace root, \"{p}\" is a symbolic link and the files would be written through it");
        }
    }
    // already tracked there and written in place: no conflict check (legacy shouldSkipDirConflictCheck)
    if override_local || existing == Some(root) {
        return Ok(());
    }
    let fresh = ws.bitmap()?.entries.is_empty();
    let mut overwrites = Vec::new();
    for f in &landing {
        if fresh && f.relative_path == "workspace.jsonc" {
            continue;
        }
        let abs = ws.root.join(&f.relative_path);
        let Ok(meta) = fs::symlink_metadata(&abs) else { continue };
        let same = meta.is_file() && repo.load(&f.hash).ok().flatten().is_some_and(|src| fs::read(&abs).is_ok_and(|b| b == src.body));
        if !same {
            overwrites.push(f.relative_path.clone());
        }
    }
    if !overwrites.is_empty() {
        let rest = if overwrites.len() > 10 { format!(" and {} more", overwrites.len() - 10) } else { String::new() };
        let shown: Vec<&str> = overwrites.iter().take(10).map(String::as_str).collect();
        bail!("unable to import \"{id}\" to the workspace root, it would overwrite {}{rest}.\nuse --override to overwrite them", shown.join(", "));
    }
    Ok(())
}

pub(crate) fn write_files(ws: &Workspace, repo: &Repository, ver: &Version, root_dir: &str) -> Result<usize> {
    let files = files_that_land(ws, repo, ver, root_dir);
    // (a Version is a scope's data: none of its files is written outside the component's folder - every path is
    // checked before any is written)
    check_contained_paths(files.iter().map(|f| f.relative_path.as_str()))?;
    write_version_files(ws, repo, root_dir, &files)?;
    Ok(files.len())
}

/// `files` (checked by [`check_contained_paths`]) written into `root_dir`.
fn write_version_files(ws: &Workspace, repo: &Repository, root_dir: &str, files: &[crate::models::VersionFile]) -> Result<()> {
    let base = ws.root.join(root_dir);
    for f in files {
        let src = repo.load_required(&f.hash).with_context(|| format!("file {} of the component", f.relative_path))?;
        let path = base.join(&f.relative_path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, &src.body)?;
    }
    Ok(())
}

/// A component's files [`import`] writes after deciding where every component goes (paths checked already).
struct PendingFiles {
    id: ComponentId,
    root_dir: String,
    files: Vec<crate::models::VersionFile>,
    /// its .bitmap entry before the import (None: a component new to the workspace) - put back when its files
    /// can't be written
    before: Option<BitMapEntry>,
}

/// What [`import`] has queued for the components it placed - their files, index.json entries and main's remote refs:
/// written when it's done, or when a later component stops it (those before it are tracked already, and stay as an
/// import that stopped there left them).
struct PendingWrites<'a> {
    ws: &'a Workspace,
    repo: &'a Repository,
    list: Vec<PendingFiles>,
    /// (component, its Component object's hash)
    index: Vec<(ComponentId, String)>,
    /// (component, main's head on its scope)
    refs: Vec<(ComponentId, String)>,
}

impl PendingWrites<'_> {
    /// Whether this import writes a component's files into `dir`.
    fn has_dir(&self, dir: &str) -> bool {
        self.list.iter().any(|p| p.root_dir == dir)
    }

    /// Everything queued written (the index and refs even when files fail: as before, they were written first).
    fn flush(&mut self) -> Result<()> {
        let files = write_pending_files(self.ws, self.repo, std::mem::take(&mut self.list));
        update_index_many(self.repo, &std::mem::take(&mut self.index))?;
        update_remote_refs(self.repo, &std::mem::take(&mut self.refs))?;
        files
    }
}

impl Drop for PendingWrites<'_> {
    fn drop(&mut self) {
        // (the import is failing already: its own error is the one reported)
        let _ = self.flush();
    }
}

/// The queued components' files, side by side. Components whose folders are the same or nested (a version imported
/// over another, a component inside another's folder) are written one after the other, in the order queued, so the
/// last one's files win as before. A component whose files can't be written gets its .bitmap entry from before the
/// import back (none for a new one), and the first such error is returned.
fn write_pending_files(ws: &Workspace, repo: &Repository, pending: Vec<PendingFiles>) -> Result<()> {
    use rayon::prelude::*;
    if pending.is_empty() {
        return Ok(());
    }
    let groups = nested_dir_groups(pending.iter().map(|p| p.root_dir.as_str()));
    let failed: Vec<(usize, anyhow::Error)> = groups
        .into_par_iter()
        .flat_map_iter(|group| {
            let alone = group.len() == 1;
            group.into_iter().filter_map(|i| {
                let p = &pending[i];
                // (a component alone in its folder: its files side by side too - each a path of its own)
                let written = if alone {
                    p.files.par_iter().try_for_each(|f| write_version_files(ws, repo, &p.root_dir, std::slice::from_ref(f)))
                } else {
                    write_version_files(ws, repo, &p.root_dir, &p.files)
                };
                written.with_context(|| format!("writing {} into {}", p.id, p.root_dir)).err().map(|e| (i, e))
            })
            .collect::<Vec<_>>()
        })
        .collect();
    let Some(first) = failed.iter().map(|(i, _)| *i).min() else { return Ok(()) };
    let mut bitmap = ws.bitmap()?;
    for (i, _) in &failed {
        let p = &pending[*i];
        bitmap.entries.retain(|e| e.id() != p.id);
        if let Some(before) = &p.before {
            bitmap.entries.push(before.clone());
        }
    }
    ws.write_bitmap(&bitmap)?;
    Err(failed.into_iter().find(|(i, _)| *i == first).map(|(_, e)| e).expect("the first failure"))
}

/// The indexes of `dirs` grouped by the outermost of them each is in (itself, when none): the workspace root holds
/// every other, a folder holds its sub-folders. Each group in the order given.
fn nested_dir_groups<'a>(dirs: impl Iterator<Item = &'a str>) -> Vec<Vec<usize>> {
    let dirs: Vec<String> = dirs.map(|d| d.replace('\\', "/").trim_matches('/').to_string()).collect();
    let all: std::collections::HashSet<&str> = dirs.iter().map(String::as_str).collect();
    let root = crate::workspace::files::WORKSPACE_ROOT_DIR;
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_of: HashMap<&str, usize> = HashMap::new();
    for (i, dir) in dirs.iter().enumerate() {
        let outer = if all.contains(root) || all.contains("") {
            root
        } else {
            // (dir is in `all` itself: one is always found)
            dir.char_indices().filter(|(_, c)| *c == '/').map(|(n, _)| &dir[..n]).chain([dir.as_str()]).find(|p| all.contains(p)).unwrap_or(dir)
        };
        let g = *group_of.entry(outer).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
    }
    groups
}

/// Every one of a version's file paths stays inside the component's folder: relative, no `..`, no root, no drive
/// (a `:` elsewhere is a file name's on Unix; on Windows, never).
fn check_contained_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<()> {
    for rel in paths {
        let p = rel.replace('\\', "/");
        let drive = p.as_bytes().get(1) == Some(&b':') || (cfg!(windows) && p.contains(':'));
        let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
        if p.starts_with('/') || drive || parts.is_empty() || parts.contains(&"..") {
            bail!("the component's version names a file outside its folder: \"{rel}\" (a file's path must be relative, without \"..\", a root or a drive) - nothing was written");
        }
    }
    Ok(())
}

/// `bitmap`'s entry of a component imported into `root_dir` (in place of one it had).
fn add_bitmap_entry(bitmap: &mut crate::workspace::bitmap::BitMap, id: &ComponentId, version: &str, main_file: &str, root_dir: &str) {
    bitmap.entries.retain(|e| e.id() != *id);
    bitmap.entries.push(BitMapEntry {
        key: id.name.clone(),
        value: json!({
            "name": id.name,
            "scope": id.scope,
            "version": version,
            "mainFile": main_file,
            "rootDir": root_dir,
        }),
    });
}

#[derive(Debug, Clone)]
pub struct LaneImported {
    pub lane: crate::heads::LaneId,
    pub components: Vec<Imported>,
    pub objects: usize,
    pub fetch_ms: u128,
    pub write_ms: u128,
    /// objects not needed to work in the workspace, to fetch in the background (lean mode)
    pub pending: Vec<String>,
}

/// `bitx lane import <scope/lane>`: fetch the lane and its components (at their lane heads) from the lane's
/// scope, write them into the workspace and switch the workspace to the lane.
pub fn import_lane(ws: &Workspace, remote: &Remote, lane_id: &str, full: bool) -> Result<LaneImported> {
    use rayon::prelude::*;
    let lane = crate::heads::LaneId::parse(lane_id).ok_or_else(|| anyhow!("a lane id is \"scope/name\", got \"{lane_id}\""))?;
    let repo = Repository::open(&ws.scope_path)?;
    let default_dir = ws
        .config()?
        .and_then(|c| c["teambit.workspace/workspace"]["defaultDirectory"].as_str().map(String::from))
        .unwrap_or_else(|| "{scope}/{name}".into());

    let t0 = std::time::Instant::now();
    let FetchedLane { hash: lane_hash, components: lane_comps, objects: object_count, pending, .. } = fetch_lane(&repo, remote, &lane, full, true)?;
    let fetch_ms = t0.elapsed().as_millis();
    let t1 = std::time::Instant::now();
    // components deleted on the lane stay out of the workspace (legacy); the scope indexes them all (below)
    let comps: Vec<(ComponentId, String)> = lane_comps.iter().filter(|(_, h)| !head_is_deleted(&repo, h)).cloned().collect();

    // 3. files, in parallel, into collision-free dirs
    let bitmap_now = ws.bitmap()?;
    let existing: Vec<String> = bitmap_now.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut planned: Vec<(ComponentId, String)> = comps
        .iter()
        .map(|(id, _)| {
            let dir = bitmap_now.entries.iter().find(|e| e.id() == *id).map(|e| e.root_dir().to_string());
            (id.clone(), dir.unwrap_or_else(|| component_dir(&default_dir, id)))
        })
        .collect();
    resolve_dirs(&mut planned, &existing);
    let dirs: HashMap<ComponentId, String> = planned.into_iter().collect();
    let results: Vec<Imported> = comps
        .par_iter()
        .map(|(id, head)| -> Result<Imported> {
            let model = ModelComponent::load(&repo, id)?.ok_or_else(|| anyhow!("{} didn't return {id}", lane.scope))?;
            let ver = Version::load(&repo, head)?.ok_or_else(|| anyhow!("{} didn't return {id}@{head}", lane.scope))?;
            let root_dir = dirs[id].clone();
            let files = write_files(ws, &repo, &ver, &root_dir)?;
            Ok(Imported {
                id: id.clone(),
                version: model.display_version(head),
                root_dir,
                files,
                latest: true,
                objects: 0,
                deleted: is_deleted(&ver),
                conflicts: Vec::new(),
            })
        })
        .collect::<Result<_>>()?;

    // 4. bookkeeping: the lane in the scope (index, remote refs, tracking), then .bitmap with the lane
    // (every component of the lane, deleted ones included, as switch and clone register it: their Component objects
    // are in the scope now, and legacy's scope index lists every Component object the scope holds)
    register_lane(&repo, &lane, &lane_hash, &lane_comps)?;
    {
        let mut bitmap = ws.bitmap()?;
        for r in &results {
            let ver = Version::load(&repo, &comps.iter().find(|(id, _)| *id == r.id).unwrap().1)?.unwrap();
            bitmap.entries.retain(|e| e.id() != r.id);
            bitmap.entries.push(BitMapEntry {
                key: r.id.name.clone(),
                value: json!({
                    "name": r.id.name,
                    "scope": r.id.scope,
                    "version": r.version,
                    "mainFile": ver.main_file().unwrap_or("index.ts"),
                    "rootDir": r.root_dir,
                    "onLanesOnly": true,
                    "isAvailableOnCurrentLane": true,
                }),
            });
        }
        bitmap.lane = Some(json!({ "id": { "name": lane.name, "scope": lane.scope }, "exported": true }));
        ws.write_bitmap(&bitmap)?;
    }
    let write_ms = t1.elapsed().as_millis();
    Ok(LaneImported { lane, components: results, objects: object_count, fetch_ms, write_ms, pending })
}

/// Record a fetched lane in the local scope: its Components and the Lane in index.json, the remote lane's
/// heads in refs/remotes, and the tracking entry in scope.json (legacy keeps lanes.current as is).
pub fn register_lane(repo: &Repository, lane: &crate::heads::LaneId, lane_hash: &str, comps: &[(ComponentId, String)]) -> Result<()> {
    // (index.json, the ref and scope.json each read and written under the scope's write lock)
    let _writing = crate::scope_write::lock(&repo.path)?;
    {
        let path = repo.index_path();
        let mut v = crate::repo::read_json_opt(&path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
        let comps_arr = v["components"].as_array_mut().ok_or_else(|| anyhow!("index.json is malformed"))?;
        for (id, _) in comps {
            comps_arr.retain(|c| !(c["id"]["scope"].as_str() == Some(id.scope.as_str()) && c["id"]["name"].as_str() == Some(id.name.as_str())));
            comps_arr.push(json!({ "id": { "scope": id.scope, "name": id.name }, "isSymlink": false, "hash": id.object_hash() }));
        }
        let lanes_arr = v["lanes"].as_array_mut().ok_or_else(|| anyhow!("index.json is malformed"))?;
        lanes_arr.retain(|l| !(l["id"]["scope"].as_str() == Some(lane.scope.as_str()) && l["id"]["name"].as_str() == Some(lane.name.as_str())));
        lanes_arr.push(json!({ "id": { "name": lane.name, "scope": lane.scope }, "hash": lane_hash }));
        repo.write_pointer_file(&path, format!("{}\n", crate::json::stringify_indent(&v, 2)?).as_bytes())?;
    }
    {
        let path = repo.shared.join("refs").join("remotes").join(&lane.scope).join(&lane.name);
        let items: Vec<Value> =
            comps.iter().map(|(id, head)| json!({ "id": { "scope": id.scope, "name": id.name }, "head": head })).collect();
        fs::create_dir_all(path.parent().unwrap())?;
        repo.write_pointer_file(&path, crate::json::stringify_indent(&Value::Array(items), 2)?.as_bytes())?;
    }
    {
        let path = repo.scope_json_path();
        let mut v = crate::repo::read_json_opt(&path)?.unwrap_or_else(|| json!({}));
        // legacy keeps lanes.current as is; the active lane lives in .bitmap
        let tracking = v["lanes"]["tracking"].as_array().cloned().unwrap_or_default();
        let mut tracking: Vec<Value> = tracking.into_iter().filter(|t| t["localLane"] != lane.name.as_str()).collect();
        tracking.push(json!({ "localLane": lane.name, "remoteLane": lane.name, "remoteScope": lane.scope }));
        v["lanes"]["tracking"] = Value::Array(tracking);
        repo.write_pointer_file(&path, crate::json::stringify_indent(&v, 4)?.as_bytes())?;
    }
    Ok(())
}

/// A remote lane fetched into the local scope (its Components, head Versions and their files).
pub struct FetchedLane {
    pub value: Value,
    pub hash: String,
    /// (component, head on the remote lane), deleted components (`isDeleted`) included
    pub components: Vec<(ComponentId, String)>,
    pub objects: usize,
    /// objects not needed to work in the workspace, to fetch in the background (lean mode)
    pub pending: Vec<String>,
}

/// Fetch `lane` from its scope: the Lane object, then (full) everything each head references, or (lean)
/// only the Components, head Versions and their files. `write_lane: false` leaves an existing local Lane
/// object as is.
pub fn fetch_lane(repo: &Repository, remote: &Remote, lane: &crate::heads::LaneId, full: bool, write_lane: bool) -> Result<FetchedLane> {
    use rayon::prelude::*;
    // 1. the Lane object (and its history)
    crate::progress::phase("fetching the lane", 0);
    let lane_objs = remote.fetch(&lane.scope, &[lane.to_string()], json!({ "type": "lane", "includeLaneHistory": true }))?;
    let lane_obj = lane_objs
        .iter()
        .find(|o| o.object.kind == ObjectType::Lane)
        .ok_or_else(|| not_found(format!("lane {lane} was not found on {}", lane.scope)))?;
    let lane_hash = lane_obj.hash.clone();
    let lane_value = lane_obj.object.json_value()?;
    // legacy keeps the Lane but not its LaneHistory
    let lane_only: Vec<RawFetched> = lane_objs.iter().filter(|o| o.object.kind != ObjectType::LaneHistory).map(|o| RawFetched {
        hash: o.hash.clone(),
        compressed: o.compressed.clone(),
        object: o.object.clone(),
    }).collect();
    // a checkout keeps the local Lane (it may have local snaps) and merges the remote one into it
    if write_lane || crate::heads::Lane::load(repo, lane)?.is_none() {
        write_objects(repo, &lane_only)?;
    }

    // (a deleted component's entry - `isDeleted`, as Bit marks every deletion snapped on a lane - is part of the lane:
    // its head records the deletion, which checkout, import and merge apply; legacy Lane.toComponentIds keeps it)
    let mut comps: Vec<(ComponentId, String)> = lane_value["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?);
            Some((id, c["head"].as_str()?.to_string()))
        })
        .collect();

    crate::progress::phase("fetching components", 0);
    // 2. objects. full: the legacy "component" fetch (everything each version references).
    //    lean (default): only what the workspace needs now - Components, head Versions and their files -
    //    fetched by hash; the rest (histories, edges, dependency graphs) is returned as `pending`.
    let batch: usize = std::env::var("BITX_FETCH_BATCH").ok().and_then(|v| v.parse().ok()).unwrap_or(if full { 10 } else { 100 });
    let concurrency: usize = std::env::var("BITX_FETCH_CONCURRENCY").ok().and_then(|v| v.parse().ok()).unwrap_or(24);
    // network-bound: a dedicated pool sized for concurrent requests, not CPU count
    let pool = rayon::ThreadPoolBuilder::new().num_threads(concurrency.max(1)).build()?;
    let fetch_hashes = |hashes: &[String]| -> Result<Vec<RawFetched>> {
        let batches: Vec<&[String]> = hashes.chunks(batch.max(1)).collect();
        let got: Vec<Vec<RawFetched>> = pool.install(|| {
            batches
                .par_iter()
                .map(|ids| {
                    remote.fetch(
                        &lane.scope,
                        ids,
                        json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true, "laneId": lane.to_string() }),
                    )
                })
                .collect::<Result<_>>()
        })?;
        Ok(got.into_iter().flatten().collect())
    };
    let write_all = |objs: &[RawFetched]| -> Result<()> {
        // non-Component objects in parallel; Components need a merge with any local copy
        let (components_objs, others): (Vec<&RawFetched>, Vec<&RawFetched>) =
            objs.iter().partition(|f| f.object.kind == ObjectType::Component);
        let (histories, others): (Vec<&RawFetched>, Vec<&RawFetched>) = others.into_iter().partition(|f| f.object.kind == ObjectType::VersionHistory);
        others.par_iter().try_for_each(|f| -> Result<()> {
            if f.object.kind == ObjectType::Version {
                write_version(&repo, f)?;
            } else if !repo.has(&f.hash) {
                repo.write_compressed(&f.hash, &f.compressed)?;
            }
            Ok(())
        })?;
        // (the histories under the scope's write lock, taken once for the batch)
        write_version_histories(&repo, &histories)?;
        for f in components_objs {
            write_objects(&repo, std::slice::from_ref(f))?;
        }
        Ok(())
    };

    let mut object_count = lane_only.len();
    // the lane's hidden updateDependents (Ripple's cascade snaps): their Components and Versions come too, so the
    // lane's whole state is local (legacy fetches them from the lane's scope)
    let hidden: Vec<String> = lane_value["updateDependents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str()?.rsplit_once('@').map(|(id, h)| (id.to_string(), h.to_string())))
        .flat_map(|(id, h)| {
            let cid = id.split_once('/').map(|(s, n)| ComponentId::new(s, n));
            let mut v = Vec::new();
            if let Some(c) = cid.filter(|c| !repo.has(&c.object_hash())) {
                v.push(c.object_hash());
            }
            if !repo.has(&h) {
                v.push(h);
            }
            v
        })
        .collect();
    if !hidden.is_empty() {
        let got = fetch_hashes(&hidden)?;
        object_count += got.len();
        write_all(&got)?;
    }
    // and their files: they're never checked out, and Bit's runtime loads a lane's updateDependents from the scope
    // with their files, fetching nothing for a Version that's here ("The Source object is missing")
    let mut hidden_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for h in lane_value["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str()?.rsplit_once('@').map(|(_, h)| h.to_string())) {
        if let Ok(Some(ver)) = Version::load(&repo, &h) {
            hidden_files.extend(ver.files().into_iter().map(|f| f.hash).filter(|f| !f.is_empty() && !repo.has(f)));
        }
    }
    // (best effort: the lane's own components don't need them, and Bit's runtime fetches them if it loads one)
    if !hidden_files.is_empty() {
        let n = hidden_files.len();
        match fetch_hashes(&hidden_files.into_iter().collect::<Vec<_>>()) {
            Ok(got) => {
                object_count += got.len();
                write_all(&got)?;
                if got.len() < n {
                    crate::progress::log(&format!("lane fetch: {} didn't return {} of the {n} files of lane {lane}'s updateDependents", lane.scope, n - got.len()));
                }
            }
            // (bitx.log only: stderr is a failure to what parses a command's output - Bit Cloud's `import --json`)
            Err(e) => crate::progress::log(&format!("lane fetch: fetching the files of lane {lane}'s updateDependents failed: {e:#}")),
        }
    }
    let deleted: Vec<ComponentId> = lane_value["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["isDeleted"] == true)
        .filter_map(|c| Some(ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?)))
        .collect();
    let mut pending: Vec<String> = Vec::new();
    if full {
        let batches: Vec<Vec<String>> =
            comps.chunks(batch.max(1)).map(|b| b.iter().map(|(id, head)| format!("{id}@{head}")).collect()).collect();
        let fetched: Vec<Vec<RawFetched>> = pool.install(|| {
            batches
                .par_iter()
                .map(|ids| {
                    remote.fetch(
                        &lane.scope,
                        ids,
                        json!({
                            "type": "component",
                            "withoutDependencies": true,
                            "includeArtifacts": false,
                            "allowExternal": true,
                            "laneId": lane.to_string(),
                            "includeVersionHistory": true,
                            "ignoreMissingHead": true,
                        }),
                    )
                })
                .collect::<Result<_>>()
        })?;
        let all: Vec<RawFetched> = fetched.into_iter().flatten().collect();
        object_count += all.len();
        write_all(&all)?;
    } else {
        // Components + head Versions
        let mut first: Vec<String> = Vec::new();
        // what the local scope already has at these heads isn't asked again (switching back to a lane that
        // didn't change costs one request: the Lane)
        for (id, head) in &comps {
            if !repo.has(head) || !repo.has(&id.object_hash()) {
                first.push(id.object_hash());
                if !repo.has(head) {
                    first.push(head.clone());
                }
            }
        }
        let got = fetch_hashes(&first)?;
        object_count += got.len();
        write_all(&got)?;
        crate::progress::phase("fetching files", 0);
        // the files those Versions reference, plus what to complete later
        let mut files: Vec<String> = Vec::new();
        let mut later: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (id, head) in &comps {
            let ver = match Version::load(&repo, head)? {
                Some(v) => v,
                None if deleted.contains(id) => continue,
                None => bail!("{} didn't return {id}@{head}", lane.scope),
            };
            for f in ver.files() {
                if !repo.has(&f.hash) {
                    files.push(f.hash);
                }
            }
            later.insert(crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes()));
            for key in ["flattenedEdgesRef", "dependenciesGraphRef", "flattenedDependenciesRef"] {
                if let Some(h) = ver.value[key].as_str() {
                    later.insert(h.to_string());
                }
            }
        }
        // ScopeMeta is fully determined by the scope name; the server doesn't serve it by hash
        let meta = crate::object::RawObject::json(ObjectType::ScopeMeta, crate::hash::sha1_hex(lane.scope.as_bytes()), &json!({ "name": lane.scope }))?;
        repo.write(&meta)?;
        files.sort();
        files.dedup();
        let got = fetch_hashes(&files)?;
        object_count += got.len();
        write_all(&got)?;
        pending = later.into_iter().filter(|h| !repo.has(h)).collect();
    }
    // a deleted entry whose head the remote didn't serve: left out, as before (nothing of it goes into a workspace,
    // and with its head missing it can't be told from a live one)
    comps.retain(|(id, head)| {
        let unserved = deleted.contains(id) && !repo.has(head);
        if unserved {
            crate::progress::debug(&format!("fetch_lane: {} didn't return {id}@{head} (deleted on the lane): left out", lane.scope));
        }
        !unserved
    });
    Ok(FetchedLane { value: lane_value, hash: lane_hash, components: comps, objects: object_count, pending })
}

/// The main heads of `ids` (their Component objects, merged into the local ones), fetched from their scopes in parallel
/// batches - and a head that moved to a version the local scope lacks, its Version and VersionHistory - then written
/// ([`write_heads`]): index.json and refs/remotes/<scope>/main once, the Components after. A component without
/// versions on main (lane-only) is fine. Scopes that fail are reported after the others are recorded; a component
/// whose moved head couldn't be traced is left as it was.
/// Each batch asks its scope directly (the importer's cached pointers can be stale), hedged: a scope slow to answer
/// has the importer asked too, whose heads are taken only when each is the one the local scope knows or after it
/// (`verified_importer_heads`). The progress line names the scope waited on longest.
pub fn fetch_main_heads(repo: &Repository, remote: &Remote, ids: &[ComponentId]) -> Result<()> {
    use rayon::prelude::*;
    // only the Component objects (their heads), by hash: not every version's history
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in ids.iter().filter(|i| !i.scope.is_empty()) {
        by_scope.entry(id.scope.clone()).or_default().push(id.object_hash());
    }
    let jobs: Vec<(String, Vec<String>)> =
        // small batches answer faster, in parallel - at most 8 requests per scope, so large scopes don't flood it
        by_scope.into_iter().flat_map(|(scope, ids)| ids.chunks(ids.len().div_ceil(8).max(20)).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()).collect();
    let by_hash: HashMap<String, &ComponentId> = ids.iter().map(|i| (i.object_hash(), i)).collect();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(32).build()?;
    // the requests not answered yet (job → scope, since when), for the progress line
    let pending: std::sync::Mutex<HashMap<usize, (String, std::time::Instant)>> = Default::default();
    let base = crate::progress::snapshot().0.unwrap_or_else(|| "fetching main's heads".to_string());
    let results: Vec<(String, Result<Vec<RawFetched>>)> = std::thread::scope(|sc| {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (pending, base) = (&pending, &base);
        sc.spawn(move || {
            let mut shown = false;
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(std::time::Duration::from_millis(500)) {
                let oldest = pending.lock().unwrap().values().min_by_key(|(_, since)| *since).map(|(s, since)| (s.clone(), since.elapsed()));
                if let Some(line) = oldest.and_then(|(scope, waited)| waiting_line(base, &scope, waited)) {
                    crate::progress::update(line);
                    shown = true;
                }
            }
            // (unless another phase started meanwhile)
            if shown && crate::progress::snapshot().0.is_some_and(|p| p.starts_with(&format!("{base} · waiting on "))) {
                crate::progress::update(base.clone());
            }
        });
        let results = pool.install(|| {
            jobs.par_iter()
                .enumerate()
                .map(|(i, (scope, chunk))| {
                    pending.lock().unwrap().insert(i, (scope.clone(), std::time::Instant::now()));
                    // Component objects are pointers, always the scope's (the importer's answer would be asked again)
                    let opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
                    let r = if remote.is_file_remote(scope) {
                        remote.fetch(scope, chunk, opts)
                    } else {
                        // with each component's VersionHistory from the importer: how its head is checked
                        let histories: Vec<String> = chunk.iter().filter_map(|h| by_hash.get(h)).map(|id| crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes())).collect();
                        remote.fetch_direct_hedged(scope, chunk, &histories, opts, |objs| verified_importer_heads(repo, scope, chunk, &by_hash, objs))
                    };
                    pending.lock().unwrap().remove(&i);
                    (scope.clone(), r)
                })
                .collect()
        });
        drop(stop);
        results
    });
    let mut first_err = None;
    // each fetched component's head as its remote has it (the merged local model's head may be a local snap: a
    // diverged component keeps its local head, and its remote ref must stay the remote's)
    let mut remote_heads: HashMap<String, String> = HashMap::new();
    // the Components are written last (below), once what their heads need is here
    let mut fetched: Vec<RawFetched> = Vec::new();
    for (scope, r) in results {
        match r {
            Ok(objs) => {
                for f in objs.iter().filter(|f| f.object.kind == ObjectType::Component) {
                    let model = ModelComponent { hash: f.hash.clone(), value: f.object.json_value()? };
                    if let Some(h) = model.head().or_else(|| model.latest_tag().map(|(_, h)| h)) {
                        remote_heads.insert(f.hash.clone(), h);
                    }
                }
                fetched.extend(objs);
            }
            Err(e) => {
                first_err.get_or_insert_with(|| e.context(format!("fetching from {scope}")));
            }
        }
    }
    // a head that moved to a version the local scope doesn't have: its Version and VersionHistory first (legacy's
    // fetch always brings them). A ref - or a merged Component's head - at a version of unknown ancestry has the
    // local history look unexported to status, export and reset. One whose fetch failed is left as it was: neither
    // its Component nor its ref is written. A head whose Version is here without its files (fetched as history: `log`,
    // a merge's compare) is fetched as one that moved too: it becomes the head, and Bit's runtime loads a head's
    // files with its Version
    let moved: Vec<(&ComponentId, String)> =
        ids.iter().filter_map(|id| remote_heads.get(&id.object_hash()).filter(|h| !crate::checkout::has_version_and_files(repo, h)).map(|h| (id, h.clone()))).collect();
    let (moved_objs, mut failed, mut moved_err) = fetch_moved_heads(repo, remote, &moved);
    // (a head whose Version is here and whose files its scope didn't return isn't a failed fetch: its history is
    // local, and a command that doesn't read its files goes on - logged, and Bit's runtime asks again if it loads it)
    let bare: std::collections::HashSet<String> = moved.iter().filter(|(_, h)| repo.has(h)).map(|(id, _)| id.object_hash()).collect();
    let (lacking_files, still_failed): (Vec<ComponentId>, Vec<ComponentId>) = failed.into_iter().partition(|id| bare.contains(&id.object_hash()));
    failed = still_failed;
    if !lacking_files.is_empty() {
        let why = moved_err.as_ref().map(|e| format!("{e:#}")).unwrap_or_default();
        // (bitx.log only: stderr is a failure to what parses a command's output - Bit Cloud's `import --json`)
        crate::progress::log(&format!("main heads: the files of the main head of {} didn't come ({why})", lacking_files.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")));
        if failed.is_empty() {
            moved_err = None;
        }
    }
    if let Some(e) = moved_err {
        first_err.get_or_insert(e);
    }
    let skipped: std::collections::HashSet<String> = failed.iter().map(|id| id.object_hash()).collect();
    fetched.retain(|f| !skipped.contains(&f.hash));
    fetched.extend(moved_objs);
    let mut entries: Vec<(ComponentId, String, Option<String>)> = Vec::new();
    for id in ids {
        let hash = id.object_hash();
        if skipped.contains(&hash) || !(repo.has(&hash) || fetched.iter().any(|f| f.hash == hash)) {
            continue;
        }
        let head = remote_heads.get(&hash).cloned();
        entries.push((id.clone(), hash, head));
    }
    write_heads(repo, &fetched, &entries)?;
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Fetched heads written in an order no interruption can turn into a remote history that looks local: every object
/// but the Components (Versions, VersionHistory, files), then index.json and the remote main refs (`entries`), then
/// the Components merged in. Stopped before the refs, nothing points at the new objects; before the Components, the
/// refs are ahead of the local heads - behind, never staged.
fn write_heads(repo: &Repository, objs: &[RawFetched], entries: &[(ComponentId, String, Option<String>)]) -> Result<()> {
    let (components, rest): (Vec<&RawFetched>, Vec<&RawFetched>) = objs.iter().partition(|f| f.object.kind == ObjectType::Component);
    let clone = |v: Vec<&RawFetched>| -> Vec<RawFetched> { v.into_iter().map(|f| RawFetched { hash: f.hash.clone(), compressed: f.compressed.clone(), object: f.object.clone() }).collect() };
    write_objects(repo, &clone(rest))?;
    write_index_and_main_refs(repo, entries)?;
    write_objects(repo, &clone(components))
}

/// The head Versions and VersionHistory objects of `moved` (component, its remote head: a version the local scope
/// doesn't have) - what divergence needs, by hash - and the heads' files, straight from their scopes in parallel
/// batches. Returns what came, the components whose head still can't be traced (its Version didn't come, or neither
/// its VersionHistory nor its parents are here) or whose head's files didn't all come, and the first error.
/// A head's Version is never returned without its files: Bit's runtime loads a component's files with its Version and
/// fetches nothing when the Version is local ("The Source object is missing from the local scope"). A component moved
/// to its remote head that way - an env `env set` resolved to its latest - failed every `bitx run` loading it.
fn fetch_moved_heads(repo: &Repository, remote: &Remote, moved: &[(&ComponentId, String)]) -> (Vec<RawFetched>, Vec<ComponentId>, Option<anyhow::Error>) {
    use rayon::prelude::*;
    if moved.is_empty() {
        return (Vec::new(), Vec::new(), None);
    }
    let opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false });
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, head) in moved {
        let hashes = by_scope.entry(id.scope.clone()).or_default();
        hashes.push(head.clone());
        hashes.push(crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes()));
    }
    let jobs: Vec<(String, Vec<String>)> = by_scope.into_iter().flat_map(|(scope, hashes)| hashes.chunks(100).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()).collect();
    let results: Vec<Result<Vec<RawFetched>>> = jobs.par_iter().map(|(scope, chunk)| remote.fetch_direct(scope, chunk, opts.clone()).with_context(|| format!("fetching from {scope}"))).collect();
    let mut objs = Vec::new();
    let mut first_err = None;
    for r in results {
        match r {
            Ok(o) => objs.extend(o.into_iter().filter(|f| matches!(f.object.kind, ObjectType::Version | ObjectType::VersionHistory))),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let untraced = |objs: &[RawFetched]| -> Vec<(&ComponentId, String)> { moved.iter().filter(|(id, head)| !head_traced(repo, objs, id, head)).map(|(id, h)| (*id, h.clone())).collect() };
    // a scope with no VersionHistory stored, or one that doesn't list the head yet (legacy builds it only for a
    // component fetch with includeVersionHistory - getAndPopulateVersionHistory): asked again as components at their
    // heads, for the Version and that history (and the head's files, which come along)
    let again = untraced(&objs);
    if !again.is_empty() {
        let opts = json!({ "type": "component", "includeVersionHistory": true, "ignoreMissingHead": true, "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false });
        let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, head) in &again {
            by_scope.entry(id.scope.clone()).or_default().push(format!("{id}@{head}"));
        }
        let jobs: Vec<(String, Vec<String>)> = by_scope.into_iter().flat_map(|(scope, ids)| ids.chunks(50).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()).collect();
        let results: Vec<Result<Vec<RawFetched>>> = jobs.par_iter().map(|(scope, chunk)| remote.fetch_direct(scope, chunk, opts.clone()).with_context(|| format!("fetching from {scope}"))).collect();
        for r in results {
            match r {
                Ok(o) => {
                    for f in o.into_iter().filter(|f| matches!(f.object.kind, ObjectType::Version | ObjectType::VersionHistory | ObjectType::Source)) {
                        objs.retain(|x| x.hash != f.hash);
                        objs.push(f);
                    }
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
    }
    let without_files = fetch_head_files(repo, remote, moved, &mut objs, &mut first_err);
    // (a head whose files didn't come no longer has its Version here: it's reported for its files, not its history)
    let mut failed: Vec<ComponentId> = untraced(&objs).into_iter().map(|(id, _)| id.clone()).filter(|id| !without_files.contains(id)).collect();
    // (every request here is for these heads: a request that failed while a later one traced them all doesn't count)
    if failed.is_empty() && without_files.is_empty() {
        first_err = None;
    }
    if first_err.is_none() && !failed.is_empty() {
        first_err = Some(anyhow!("{} didn't return the history of {}", failed[0].scope, failed.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")));
    }
    if first_err.is_none() && !without_files.is_empty() {
        first_err = Some(anyhow!("{} didn't return the files of {}", without_files[0].scope, without_files.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")));
    }
    for id in without_files {
        if !failed.contains(&id) {
            failed.push(id);
        }
    }
    (objs, failed, first_err)
}

/// The files of the moved heads whose Version came (in `objs`), fetched by hash from the components' scopes into
/// `objs`. A head whose files didn't all come has its Version taken out of `objs` (it isn't written: a Version
/// without its files is what Bit's runtime can't load); those components are returned. A failed request is kept in
/// `first_err`.
fn fetch_head_files(repo: &Repository, remote: &Remote, moved: &[(&ComponentId, String)], objs: &mut Vec<RawFetched>, first_err: &mut Option<anyhow::Error>) -> Vec<ComponentId> {
    use rayon::prelude::*;
    let head_files = |objs: &[RawFetched], head: &str| -> Option<Vec<String>> {
        let v = objs.iter().find(|f| f.hash == head && f.object.kind == ObjectType::Version)?.object.json_value().ok()?;
        Some(Version { hash: head.to_string(), value: v }.files().into_iter().map(|f| f.hash).filter(|h| !h.is_empty()).collect())
    };
    let have = |objs: &[RawFetched], h: &str| repo.has(h) || objs.iter().any(|f| f.hash == h);
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, head) in moved {
        for h in head_files(objs, head).unwrap_or_default() {
            if !have(objs, &h) {
                let hashes = by_scope.entry(id.scope.clone()).or_default();
                if !hashes.contains(&h) {
                    hashes.push(h);
                }
            }
        }
    }
    if !by_scope.is_empty() {
        let opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false });
        let jobs: Vec<(String, Vec<String>)> = by_scope.into_iter().flat_map(|(scope, hashes)| hashes.chunks(100).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()).collect();
        let results: Vec<Result<Vec<RawFetched>>> = jobs.par_iter().map(|(scope, chunk)| remote.fetch_direct(scope, chunk, opts.clone()).with_context(|| format!("fetching from {scope}"))).collect();
        for r in results {
            match r {
                Ok(o) => {
                    for f in o.into_iter().filter(|f| f.object.kind == ObjectType::Source) {
                        if !objs.iter().any(|x| x.hash == f.hash) {
                            objs.push(f);
                        }
                    }
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
    }
    let mut without = Vec::new();
    for (id, head) in moved {
        let Some(files) = head_files(objs, head) else { continue };
        if files.iter().any(|h| !have(objs, h)) {
            objs.retain(|f| f.hash != *head);
            without.push((*id).clone());
        }
    }
    without
}

/// Whether `head` (a moved main head of `id`) can be traced back to what the local scope knows, through what was
/// fetched (`objs`: its Version, the scope's VersionHistory) and the local VersionHistory and Versions: every path
/// from it reaches a version the local scope has, or a root.
fn head_traced(repo: &Repository, objs: &[RawFetched], id: &ComponentId, head: &str) -> bool {
    let vh_hash = crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let fetched_history: HashMap<String, Vec<String>> = objs
        .iter()
        .find(|f| f.hash == vh_hash)
        .and_then(|f| f.object.json_value().ok())
        .map(|v| {
            v["versions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| Some((i["hash"].as_str()?.to_string(), i["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect())))
                .collect()
        })
        .unwrap_or_default();
    let Ok(local) = crate::heads::VersionGraph::load(repo, id) else { return false };
    let fetched_parents = |h: &str| -> Option<Vec<String>> {
        let v = objs.iter().find(|f| f.hash == h && f.object.kind == ObjectType::Version)?.object.json_value().ok()?;
        Some(v["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect())
    };
    // the head's own Version must have come: it's what the ref will point at
    if fetched_parents(head).is_none() && !repo.has(head) {
        return false;
    }
    let mut stack = vec![head.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(h) = stack.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        if h != head && (local.knows(&h) || repo.has(&h)) {
            continue;
        }
        match fetched_history.get(&h).cloned().or_else(|| fetched_parents(&h)) {
            Some(ps) => stack.extend(ps),
            None => return false,
        }
    }
    true
}

/// index.json entries and refs/remotes/<scope>/main heads for `entries` (component, its Component object's hash, its
/// head as its remote has it - None: the ref is left as it is), written once each.
fn write_index_and_main_refs(repo: &Repository, entries: &[(ComponentId, String, Option<String>)]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let _writing = crate::scope_write::lock(&repo.path)?;
    let path = repo.index_path();
    let mut index = crate::repo::read_json_opt(&path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if index.is_array() {
        index = json!({ "components": index, "lanes": [] });
    }
    let mut refs: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    {
        let comps = index["components"].as_array_mut().ok_or_else(|| anyhow!("index.json is malformed"))?;
        for (id, hash, head) in entries {
            comps.retain(|c| !(c["id"]["scope"].as_str() == Some(id.scope.as_str()) && c["id"]["name"].as_str() == Some(id.name.as_str())));
            comps.push(json!({ "id": { "scope": id.scope, "name": id.name }, "isSymlink": false, "hash": hash }));
            if let Some(head) = head {
                refs.entry(id.scope.clone()).or_default().push(json!({ "id": { "scope": id.scope, "name": id.name }, "head": head }));
            }
        }
    }
    // (renamed into place: a lane fetched on another thread reads index.json meanwhile)
    repo.write_pointer_file(&path, format!("{}\n", crate::json::stringify_indent(&index, 2)?).as_bytes())?;
    for (scope, heads) in refs {
        let path = repo.shared.join("refs").join("remotes").join(&scope).join("main");
        let mut items = crate::repo::read_json_opt(&path)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        items.retain(|c| !heads.iter().any(|h| h["id"] == c["id"]));
        items.extend(heads);
        fs::create_dir_all(path.parent().unwrap())?;
        repo.write_pointer_file(&path, crate::json::stringify_indent(&Value::Array(items), 2)?.as_bytes())?;
    }
    Ok(())
}

/// What [`refresh_main_heads`] did.
#[derive(Debug, Default)]
pub struct HeadsRefresh {
    /// the components whose head moved on their remote (their objects written, their remote ref moved)
    pub updated: Vec<ComponentId>,
    /// the fetch requests sent
    pub requests: usize,
    /// what couldn't be refreshed - a scope (denied, unknown) or a component (deleted there) - with why; the rest was
    pub failed: Vec<(String, String)>,
    /// hosts that couldn't be connected to (offline, blackholed): the requests still to send to them were dropped,
    /// never retried scope by scope - the other hosts' went on. Said once
    pub unreachable: Option<String>,
}

/// Legacy's `importCurrentObjects` for main's components (importer importWithoutDeps with
/// `fetchHeadIfLocalIsBehind`): each component is asked for as `id@<the head its remote ref has>` with
/// `returnNothingIfGivenVersionExists` - the scope answers nothing when that's still its head - or bare when there's
/// no ref (or its Version isn't here). Only what comes back is written: the Component merged, its head Version, files
/// and VersionHistory, index.json, and the remote ref - the fetched Component's head, never a local snap. Every
/// scope's requests (up to 50 ids each) run in parallel, straight to the scopes (not the importer: its pointers can be
/// stale). Best effort, chunk by chunk: a request refused (one component deleted there) is asked again id by id, a
/// scope that's denied, unknown or slow is reported and the others go on, and a host that can't be connected to has
/// its remaining requests dropped (the other hosts' go on). A scope that doesn't take the delta ([`delta_unsupported`]) gets main's heads ([`fetch_main_heads`]:
/// Component objects, then each moved head's Version and history).
pub fn refresh_main_heads(repo: &Repository, remote: &Remote, ids: &[ComponentId]) -> HeadsRefresh {
    write_main_head_deltas(repo, remote, fetch_main_head_deltas(repo, remote, ids))
}

/// [`refresh_main_heads`]' requests, nothing written (it reads the remote refs and objects only): what came back,
/// for [`write_main_head_deltas`] - so the requests can run on a thread beside work that writes the scope (install's
/// packages), and the writes after it.
pub struct HeadDeltas {
    ids: Vec<ComponentId>,
    report: HeadsRefresh,
    objs: Vec<RawFetched>,
    no_delta: std::collections::BTreeSet<String>,
    known_refs: HashMap<String, HashMap<String, String>>,
}

/// The requests of [`refresh_main_heads`], nothing written.
pub fn fetch_main_head_deltas(repo: &Repository, remote: &Remote, ids: &[ComponentId]) -> HeadDeltas {
    use rayon::prelude::*;
    let mut report = HeadsRefresh::default();
    let empty = |report: HeadsRefresh, known_refs| HeadDeltas { ids: ids.to_vec(), report, objs: Vec::new(), no_delta: Default::default(), known_refs };
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut known_refs: HashMap<String, HashMap<String, String>> = HashMap::new();
    for id in ids.iter().filter(|i| !i.scope.is_empty()) {
        let refs = known_refs.entry(id.scope.clone()).or_insert_with(|| repo.remote_lane_heads(&id.scope, "main").unwrap_or_default().into_iter().map(|h| (format!("{}/{}", h.scope, h.name), h.head)).collect());
        let bare = id.to_string();
        // (the ref's Version must be here: legacy asks bare when "remote-ref exists … but the object is missing")
        let wanted = match refs.get(&bare).filter(|h| !h.is_empty() && repo.has(h)) {
            Some(h) => format!("{bare}@{h}"),
            None => bare,
        };
        by_scope.entry(id.scope.clone()).or_default().push(wanted);
    }
    let jobs: Vec<(String, Vec<String>)> = by_scope.iter().flat_map(|(scope, w)| w.chunks(50).map(|c| (scope.clone(), c.to_vec())).collect::<Vec<_>>()).collect();
    if jobs.is_empty() {
        return empty(report, known_refs);
    }
    let delta_opts = json!({ "type": "component", "returnNothingIfGivenVersionExists": true, "includeVersionHistory": true, "ignoreMissingHead": true, "withoutDependencies": true, "includeArtifacts": false, "allowExternal": false });
    let requests = std::sync::atomic::AtomicUsize::new(0);
    // hosts that couldn't be connected to (no DNS, no route, refused, connect timeout): the remaining requests to
    // that host are dropped - never a slow answer or another scope's error, which are that request's alone
    let down: std::sync::Mutex<BTreeMap<String, String>> = Default::default();
    let failed: std::sync::Mutex<Vec<(String, String)>> = Default::default();
    let no_delta: std::sync::Mutex<std::collections::BTreeSet<String>> = Default::default();
    let host_down = |scope: &str| remote.endpoint_of(scope).is_some_and(|h| down.lock().unwrap().contains_key(&h));
    let ask = |scope: &str, chunk: &[String]| -> Option<Result<Vec<RawFetched>>> {
        if host_down(scope) {
            return None;
        }
        requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let r = remote.fetch_direct(scope, chunk, delta_opts.clone());
        if let Err(e) = &r {
            if let Some(host) = remote.unreachable_host(scope, e) {
                down.lock().unwrap().entry(host).or_insert_with(|| format!("{scope}: {}", first_line(e)));
                return None;
            }
        }
        Some(r)
    };
    // (a request per job at once, up to 48: an unchanged component costs a round trip of nothing, so the slowest scope
    // is the wait - not rounds of them)
    let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(jobs.len().clamp(1, 48)).build() else { return empty(report, known_refs) };
    let fetched: Vec<Vec<RawFetched>> = pool.install(|| {
        jobs.par_iter()
            .map(|(scope, chunk)| -> Vec<RawFetched> {
                match ask(scope, chunk) {
                    None => Vec::new(),
                    Some(Ok(objs)) => objs,
                    Some(Err(e)) if delta_unsupported(&e) => {
                        no_delta.lock().unwrap().insert(scope.clone());
                        Vec::new()
                    }
                    // the scope itself refused (denied, not found), or its answer was slow or broken (a timeout,
                    // a dropped connection): its other requests would be too - asking id by id only multiplies it
                    Some(Err(e)) if chunk.len() == 1 || scope_refused(&e) || crate::remote::is_unreachable(&e) => {
                        failed.lock().unwrap().push((if chunk.len() == 1 { chunk[0].split('@').next().unwrap_or_default().to_string() } else { scope.clone() }, first_line(&e)));
                        Vec::new()
                    }
                    // one component spoiling the request (deleted there): the others asked one by one
                    Some(Err(_)) => chunk
                        .par_iter()
                        .flat_map_iter(|one| match ask(scope, std::slice::from_ref(one)) {
                            Some(Ok(objs)) => objs,
                            Some(Err(e)) => {
                                failed.lock().unwrap().push((one.split('@').next().unwrap_or_default().to_string(), first_line(&e)));
                                Vec::new()
                            }
                            None => Vec::new(),
                        })
                        .collect(),
                }
            })
            .collect()
    });
    report.requests = requests.into_inner();
    let down = down.into_inner().unwrap();
    report.unreachable = (!down.is_empty()).then(|| down.values().cloned().collect::<Vec<_>>().join("; "));
    report.failed = failed.into_inner().unwrap();
    let objs: Vec<RawFetched> = fetched.into_iter().flatten().collect();
    HeadDeltas { ids: ids.to_vec(), report, objs, no_delta: no_delta.into_inner().unwrap(), known_refs }
}

/// What [`fetch_main_head_deltas`] brought, written ([`write_heads`]): the head Versions, files and histories, index.json
/// and the remote refs (each the fetched Component's head), then the Components merged in. A scope that didn't take
/// the delta is refreshed here ([`fetch_main_heads`]).
pub fn write_main_head_deltas(repo: &Repository, remote: &Remote, deltas: HeadDeltas) -> HeadsRefresh {
    let HeadDeltas { ids, mut report, objs, no_delta, known_refs } = deltas;
    // a scope that doesn't take the delta: main's heads ([`fetch_main_heads`], which brings each moved head's Version
    // and history too)
    for scope in &no_delta {
        let scope_ids: Vec<ComponentId> = ids.iter().filter(|i| i.scope == *scope).cloned().collect();
        let before = known_refs.get(scope).cloned().unwrap_or_default();
        crate::progress::log(&format!("head refresh: {scope} doesn't take a delta request: its heads instead"));
        report.requests += 1;
        if let Err(e) = fetch_main_heads(repo, remote, &scope_ids) {
            report.failed.push((scope.clone(), first_line(&e)));
        }
        let after: HashMap<String, String> = repo.remote_lane_heads(scope, "main").unwrap_or_default().into_iter().map(|h| (format!("{}/{}", h.scope, h.name), h.head)).collect();
        report.updated.extend(scope_ids.into_iter().filter(|i| after.get(&i.to_string()).is_some_and(|h| before.get(&i.to_string()) != Some(h))));
    }
    if objs.is_empty() {
        report.updated.sort();
        return report;
    }
    // each fetched component's head as its remote has it (the merged local model's head may be a local snap: its
    // remote ref must stay the remote's)
    let mut remote_heads: HashMap<String, String> = HashMap::new();
    for f in objs.iter().filter(|f| f.object.kind == ObjectType::Component) {
        let Ok(value) = f.object.json_value() else { continue };
        let fetched = ModelComponent { hash: f.hash.clone(), value };
        if let Some(h) = fetched.head().or_else(|| fetched.latest_tag().map(|(_, h)| h)) {
            remote_heads.insert(f.hash.clone(), h);
        }
    }
    let mut entries: Vec<(ComponentId, String, Option<String>)> = Vec::new();
    for id in &ids {
        let hash = id.object_hash();
        if let Some(head) = remote_heads.get(&hash) {
            report.updated.push(id.clone());
            entries.push((id.clone(), hash, Some(head.clone())));
        }
    }
    report.updated.sort();
    if let Err(e) = write_heads(repo, &objs, &entries) {
        report.failed.push(("the local scope".into(), format!("{e:#}")));
    }
    report
}

/// An error's first line (its chain joined), for a one-line report.
fn first_line(e: &anyhow::Error) -> String {
    format!("{e:#}").lines().next().unwrap_or_default().to_string()
}

/// A scope refusing the request as a whole - no access, not found, unknown - rather than one of its components.
fn scope_refused(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}").to_lowercase();
    m.contains("permission denied") || m.contains("don't have access") || m.contains("resolving scope") || m.contains("remote scope") || m.contains("was not found on bit.cloud") || m.contains("is not a bit scope")
}

/// A scope that doesn't understand the delta request (a server before fetchSchema 0.0.3 that rejects the option or
/// the `component-delta` type).
fn delta_unsupported(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}").to_lowercase();
    m.contains("returnnothingifgivenversionexists") || m.contains("component-delta") || m.contains("fetchschema") || (m.contains("fetch") && (m.contains("not supported") || m.contains("unknown type") || m.contains("unsupported")))
}

/// The progress line while a scope is slow to answer (`fetching main's heads · waiting on teambit.hope · 42s`): none
/// for the first seconds, when every scope is still expected.
fn waiting_line(base: &str, scope: &str, waited: std::time::Duration) -> Option<String> {
    (waited.as_secs() >= 3).then(|| format!("{base} · waiting on {scope} · {}s", waited.as_secs()))
}

/// The importer's answer to a hedged request for the Component objects `chunk` (of `scope`), when it can be taken:
/// every one is there, under its own id, with a head that is the one the local scope knows (its remote main ref,
/// else the local head) or descends from it - through the importer's VersionHistory of it, the local one, and the
/// local Versions. Anything else (a stale head, a history it can't be traced through, a component the local scope
/// doesn't know) is a reason, and the scope's own answer is waited for. Only the Components are returned (the
/// importer's histories aren't written).
fn verified_importer_heads(repo: &Repository, scope: &str, chunk: &[String], by_hash: &HashMap<String, &ComponentId>, objs: Vec<RawFetched>) -> std::result::Result<Vec<RawFetched>, String> {
    crate::remote::check_integrity(&objs).map_err(|e| format!("{e:#}"))?;
    let remote_refs: HashMap<String, String> = repo.remote_lane_heads(scope, "main").map_err(|e| format!("{e:#}"))?.into_iter().map(|h| (format!("{}/{}", h.scope, h.name), h.head)).collect();
    let history = |obj: Option<&crate::object::RawObject>| -> HashMap<String, Vec<String>> {
        let v = obj.and_then(|o| o.json_value().ok()).unwrap_or(Value::Null);
        v["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| Some((item["hash"].as_str()?.to_string(), item["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect())))
            .collect()
    };
    for hash in chunk {
        let id = by_hash.get(hash).ok_or_else(|| format!("{hash} wasn't asked for"))?;
        let f = objs.iter().find(|f| f.hash == *hash && f.object.kind == ObjectType::Component).ok_or_else(|| format!("it doesn't have {id}"))?;
        let fetched = ModelComponent { hash: f.hash.clone(), value: f.object.json_value().map_err(|e| format!("{e:#}"))? };
        if fetched.id().object_hash() != *hash {
            return Err(format!("its {hash} is {}", fetched.id()));
        }
        let head = fetched.head().or_else(|| fetched.latest_tag().map(|(_, h)| h)).ok_or_else(|| format!("its {id} has no head"))?;
        let local = ModelComponent::load(repo, id).map_err(|e| format!("{e:#}"))?;
        let known = remote_refs.get(&id.to_string()).cloned().or_else(|| local.and_then(|m| m.head())).ok_or_else(|| format!("the local scope doesn't know {id}"))?;
        let vh_hash = crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
        let theirs = history(objs.iter().find(|f| f.hash == vh_hash).map(|f| &f.object));
        let ours = history(repo.load(&vh_hash).ok().flatten().as_ref());
        let parents = |h: &str| -> Option<Vec<String>> { theirs.get(h).or_else(|| ours.get(h)).cloned().or_else(|| Version::load(repo, h).ok().flatten().map(|v| v.parents())) };
        match descends_from(&head, &known, parents) {
            Some(true) => {}
            Some(false) => return Err(format!("its {id} head {head} is behind or beside {known}, the one known here")),
            None => return Err(format!("its {id} head {head} can't be traced to {known}, the one known here")),
        }
    }
    Ok(objs.into_iter().filter(|f| f.object.kind == ObjectType::Component && chunk.contains(&f.hash)).collect())
}

/// Whether `head` is `known` or descends from it, walking `parents` (None: a snap whose parents aren't known). None
/// when the walk can't tell: it met an unknown snap without finding `known`.
fn descends_from(head: &str, known: &str, parents: impl Fn(&str) -> Option<Vec<String>>) -> Option<bool> {
    let mut seen = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::from([head.to_string()]);
    let mut gap = false;
    while let Some(h) = queue.pop_front() {
        if h == known {
            return Some(true);
        }
        if !seen.insert(h.clone()) {
            continue;
        }
        if seen.len() > 100_000 {
            return None;
        }
        match parents(&h) {
            Some(ps) => queue.extend(ps),
            None => gap = true,
        }
    }
    if gap { None } else { Some(false) }
}

/// Objects by hash from many scopes at once: `wanted` maps (scope, lane) to the hashes to ask it for. Every scope's
/// batches (of 100) go through one bounded pool, so a command comparing hundreds of components across dozens of
/// scopes waits for a few parallel rounds, not one request per component. Best effort: a failing batch is logged
/// and skipped (the caller's own per-component fetch reports it). Returns the objects written.
pub fn fetch_objects_bulk(repo: &Repository, remote: &Remote, wanted: &BTreeMap<(String, Option<String>), Vec<String>>) -> usize {
    use rayon::prelude::*;
    let jobs: Vec<(&str, Option<&str>, &[String])> = wanted
        .iter()
        .filter(|((scope, _), _)| !scope.is_empty())
        .flat_map(|((scope, lane), hashes)| hashes.chunks(100).map(move |c| (scope.as_str(), lane.as_deref(), c)))
        .collect();
    if jobs.is_empty() {
        return 0;
    }
    let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(16).build() else { return 0 };
    pool.install(|| {
        jobs.par_iter()
            .map(|(scope, lane, chunk)| {
                let mut opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
                if let Some(l) = lane {
                    opts["laneId"] = (*l).into();
                }
                match remote.fetch(scope, chunk, opts).and_then(|got| write_objects(repo, &got).map(|_| got.len())) {
                    Ok(n) => n,
                    Err(e) => {
                        crate::progress::log(&format!("bulk fetch from {scope}: {e:#}"));
                        0
                    }
                }
            })
            .sum()
    })
}

/// Fetch objects by hash from a scope into the local scope (the background completion of a lean import, the
/// Versions `bitx artifacts` reads): a Version the scope has is replaced by a newer remote one ([`write_version`]).
pub fn fetch_objects_into(repo: &Repository, remote: &Remote, scope: &str, lane: Option<&str>, hashes: &[String]) -> Result<usize> {
    use rayon::prelude::*;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(16).build()?;
    let batches: Vec<&[String]> = hashes.chunks(50).collect();
    let mut opts = json!({ "type": "object", "withoutDependencies": true, "includeArtifacts": false, "allowExternal": true });
    if let Some(l) = lane {
        opts["laneId"] = l.into();
    }
    // (the batches that came are written even when another failed: its error is returned after)
    let results: Vec<Result<Vec<RawFetched>>> = pool.install(|| batches.par_iter().map(|ids| remote.fetch(scope, ids, opts.clone())).collect());
    let mut first_err = None;
    let mut got: Vec<Vec<RawFetched>> = Vec::new();
    for r in results {
        match r {
            Ok(objs) => got.push(objs),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let mut n = 0;
    for f in got.iter().flatten() {
        // (a Component written only when absent, checked under the lock: a merge on another thread isn't overwritten)
        let _guard = (f.object.kind == ObjectType::Component).then(component_writes);
        if f.object.kind == ObjectType::VersionHistory {
            write_version_history(repo, f)?;
        } else if f.object.kind == ObjectType::Version {
            write_version(repo, f)?;
        } else if !repo.has(&f.hash) {
            repo.write_compressed(&f.hash, &f.compressed)?;
        }
        n += 1;
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(n),
    }
}

/// A Version without a recorded build: no `buildStatus`, or `pending` (legacy BuildStatus.Pending).
pub(crate) fn version_unbuilt(v: &Value) -> bool {
    v["buildStatus"].as_str().is_none_or(|s| s == "pending")
}

/// A Version the remote may have built (again) since it was fetched: anything but `succeed` or `skipped` - pending,
/// failed, or none at all (legacy Sources.get with `versionShouldBeBuilt`).
pub(crate) fn version_not_built_ok(v: &Value) -> bool {
    !matches!(v["buildStatus"].as_str(), Some("succeed" | "skipped"))
}

/// The Versions among `hashes` the local scope has without a successful build (pending, failed, none), asked again
/// from `scope` (legacy's importer with `reFetchUnBuiltVersion`: such a Version may have been built on the remote
/// since - Ripple's sign). The remote's copy replaces the local one when it's newer by its `modified` log
/// ([`write_version`]), so a merge, a squash or an export afterwards starts from the signed Version, never from the
/// stale local copy. Only for versions the remote has (exported ones); a failure to ask leaves the local copies as
/// they are.
pub(crate) fn refetch_unbuilt(repo: &Repository, remote: &Remote, scope: &str, lane: Option<&str>, hashes: &[String]) -> usize {
    let mut unbuilt: Vec<String> = hashes.iter().filter(|h| Version::load(repo, h).ok().flatten().is_some_and(|v| version_not_built_ok(&v.value))).cloned().collect();
    unbuilt.sort();
    unbuilt.dedup();
    if unbuilt.is_empty() {
        return 0;
    }
    match fetch_objects_into(repo, remote, scope, lane, &unbuilt) {
        Ok(n) => n,
        Err(e) => {
            crate::progress::log(&format!("re-fetching {} unbuilt versions from {scope}: {e:#}", unbuilt.len()));
            0
        }
    }
}

/// `import <ids> --dependents [--dependents-via <id>]` (legacy): the components on the dependency paths from the
/// workspace's components down to `targets` (through `via` when given), each at the version its dependent uses -
/// read from the local scope (fetch the workspace components' dependencies first). The targets included; the
/// workspace components themselves not.
pub fn dependents_chain(ws: &Workspace, targets: &[ComponentId], via: Option<&ComponentId>) -> Result<Vec<String>> {
    let repo = Repository::open(&ws.scope_path)?;
    // the graph: (id, version hash) nodes and their component dependencies
    let deps_of = |hash: &str| -> Vec<(ComponentId, String)> {
        let Ok(Some(v)) = Version::load(&repo, hash) else { return Vec::new() };
        ["dependencies", "devDependencies"]
            .iter()
            .flat_map(|k| v.value[*k].as_array().cloned().unwrap_or_default())
            .filter_map(|d| {
                let id = ComponentId::new(d["id"]["scope"].as_str()?, d["id"]["name"].as_str()?);
                let ver = d["id"]["version"].as_str()?.to_string();
                let hash = ModelComponent::load(&repo, &id).ok().flatten().and_then(|m| m.resolve(&ver)).unwrap_or(ver);
                Some((id, hash))
            })
            .collect()
    };
    let starts: Vec<(ComponentId, String)> = ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.version().is_empty())
        .filter_map(|e| ModelComponent::load(&repo, &e.id()).ok().flatten().and_then(|m| m.resolve(e.version())).map(|h| (e.id(), h)))
        .collect();
    let ws_ids: std::collections::HashSet<ComponentId> = starts.iter().map(|(i, _)| i.clone()).collect();
    // the nodes reachable from `from` that reach one of `to` (memoized DFS), with the version they're reached at
    fn on_paths(
        node: &(ComponentId, String),
        to: &[ComponentId],
        deps_of: &dyn Fn(&str) -> Vec<(ComponentId, String)>,
        memo: &mut HashMap<(ComponentId, String), bool>,
        out: &mut BTreeMap<ComponentId, String>,
    ) -> bool {
        if let Some(r) = memo.get(node) {
            return *r;
        }
        memo.insert(node.clone(), false);
        let mut reaches = to.contains(&node.0);
        if !reaches {
            for d in deps_of(&node.1) {
                if on_paths(&d, to, deps_of, memo, out) {
                    reaches = true;
                }
            }
        }
        if reaches {
            out.entry(node.0.clone()).or_insert_with(|| node.1.clone());
        }
        memo.insert(node.clone(), reaches);
        reaches
    }
    let mut found: BTreeMap<ComponentId, String> = BTreeMap::new();
    match via {
        None => {
            let mut memo = HashMap::new();
            for s in &starts {
                on_paths(s, targets, &deps_of, &mut memo, &mut found);
            }
        }
        Some(via) => {
            // workspace → via, then via → the targets (only from the via versions reached)
            let mut to_via = BTreeMap::new();
            let mut memo = HashMap::new();
            for s in &starts {
                on_paths(s, std::slice::from_ref(via), &deps_of, &mut memo, &mut to_via);
            }
            if let Some(vh) = to_via.get(via).cloned() {
                let mut memo = HashMap::new();
                let mut below = BTreeMap::new();
                if on_paths(&(via.clone(), vh), targets, &deps_of, &mut memo, &mut below) {
                    found.extend(to_via);
                    found.extend(below);
                }
            }
        }
    }
    let repo_ref = &repo;
    Ok(found
        .into_iter()
        .filter(|(id, _)| !ws_ids.contains(id))
        .map(|(id, hash)| {
            let ver = ModelComponent::load(repo_ref, &id).ok().flatten().map(|m| m.display_version(&hash)).unwrap_or(hash);
            format!("{id}@{ver}")
        })
        .collect())
}

/// The history behind `head` the local scope is missing (legacy collectLogs' import with collectParents): the
/// component's VersionHistory and the snaps it lacks, from the lane's scope when on a lane, then from the component's
/// own scope (a lean lane scope doesn't keep main's history). How many objects came in.
/// `import --all-history`'s repair: the local Versions of `id` whose file objects are corrupted (unreadable, like an
/// emptied file) get those objects again from the component's scope. The number repaired.
pub fn repair_corrupted_files(repo: &Repository, remote: &Remote, id: &ComponentId) -> Result<usize> {
    let Some(model) = ModelComponent::load(repo, id)? else { return Ok(0) };
    let history_hash = crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let mut versions: Vec<String> = model.head().into_iter().collect();
    versions.extend(model.value["versions"].as_object().into_iter().flat_map(|v| v.values()).filter_map(|h| h.as_str().map(String::from)));
    if let Some(vh) = repo.load(&history_hash).ok().flatten().and_then(|o| o.json_value().ok()) {
        versions.extend(vh["versions"].as_array().into_iter().flatten().filter_map(|x| x["hash"].as_str().map(String::from)));
    }
    versions.sort();
    versions.dedup();
    let mut corrupted: Vec<String> = versions
        .iter()
        .filter_map(|h| Version::load(repo, h).ok().flatten())
        .flat_map(|v| v.files().into_iter().map(|f| f.hash))
        .filter(|h| repo.has(h) && repo.load(h).is_err())
        .collect();
    corrupted.sort();
    corrupted.dedup();
    if corrupted.is_empty() || id.scope.is_empty() {
        return Ok(0);
    }
    for h in &corrupted {
        fs::remove_file(repo.object_path(h))?;
    }
    fetch_objects_into(repo, remote, &id.scope, None, &corrupted)?;
    Ok(corrupted.iter().filter(|h| repo.has(h)).count())
}

pub fn fetch_missing_history(repo: &Repository, remote: &Remote, id: &ComponentId, head: &str, lane: Option<&crate::heads::LaneId>) -> Result<usize> {
    let missing = |repo: &Repository| -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![head.to_string()];
        while let Some(h) = stack.pop() {
            if !seen.insert(h.clone()) {
                continue;
            }
            match Version::load(repo, &h).ok().flatten() {
                Some(v) => stack.extend(v.parents()),
                None => out.push(h),
            }
        }
        out
    };
    let mut sources: Vec<(String, Option<String>)> = Vec::new();
    if let Some(l) = lane {
        sources.push((l.scope.clone(), Some(l.to_string())));
    }
    if !id.scope.is_empty() && !sources.iter().any(|(s, l)| *s == id.scope && l.is_none()) {
        sources.push((id.scope.clone(), None));
    }
    let history_hash = crate::hash::sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let mut fetched = 0;
    for (scope, lane_str) in sources {
        let mut wanted = missing(repo);
        if wanted.is_empty() {
            break;
        }
        // the VersionHistory lists every version: what it has that the local scope lacks comes in one round
        let _ = fetch_objects_into(repo, remote, &scope, lane_str.as_deref(), std::slice::from_ref(&history_hash));
        if let Some(vh) = repo.load(&history_hash).ok().flatten().and_then(|o| o.json_value().ok()) {
            for v in vh["versions"].as_array().into_iter().flatten() {
                if let Some(h) = v["hash"].as_str() {
                    if !repo.has(h) && !wanted.iter().any(|w| w == h) {
                        wanted.push(h.to_string());
                    }
                }
            }
        }
        // (and generation by generation for what the history doesn't list)
        for _ in 0..64 {
            if wanted.is_empty() {
                break;
            }
            let before = wanted.len();
            fetched += fetch_objects_into(repo, remote, &scope, lane_str.as_deref(), &wanted).unwrap_or(0);
            wanted = missing(repo);
            if wanted.len() >= before && wanted.iter().all(|w| !repo.has(w)) {
                // nothing new from this scope
                let still: Vec<String> = wanted.iter().filter(|w| !repo.has(w)).cloned().collect();
                if still.len() >= before {
                    break;
                }
            }
        }
    }
    Ok(fetched)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_versions_files_never_land_outside_the_component() {
        assert!(check_contained_paths(["index.ts", "src/a.ts", "./lib/b.ts", "docs/ab:c.txt"].iter().copied()).is_ok() || cfg!(windows));
        for bad in ["../escaped.ts", "src/../../escaped.ts", "/etc/passwd", "C:\\x", "c:/x", "..\\x", "src\\..\\..\\x", "", "."] {
            let e = check_contained_paths(["index.ts", bad]).unwrap_err();
            assert!(e.to_string().contains("outside its folder"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_non_origin_component_never_moves_the_head() {
        let local = json!({ "head": "b", "versions": { "0.0.2": "b" }, "orphanedVersions": {} });
        let stale = json!({ "head": "a", "versions": { "0.0.1": "a", "0.0.2": "b" } });
        let merged = merge_non_origin(Some(&local), &stale);
        assert_eq!(merged["head"], "b");
        assert_eq!(merged["versions"], json!({ "0.0.2": "b" }));
        assert_eq!(merged["orphanedVersions"], json!({ "0.0.1": "a" }));
        // new here: no head, its tags orphaned
        let fresh = merge_non_origin(None, &stale);
        assert!(fresh.get("head").is_none(), "{fresh}");
        assert_eq!(fresh["versions"], json!({}));
        assert_eq!(fresh["orphanedVersions"], json!({ "0.0.1": "a", "0.0.2": "b" }));
    }

    #[test]
    fn an_importer_head_is_taken_only_at_or_after_the_known_one() {
        // a <- b <- c, and d beside b (a <- d); "x" has parents nobody knows
        let graph: HashMap<&str, Vec<&str>> = HashMap::from([("a", vec![]), ("b", vec!["a"]), ("c", vec!["b"]), ("d", vec!["a"])]);
        let parents = |h: &str| graph.get(h).map(|ps| ps.iter().map(|p| p.to_string()).collect());
        assert_eq!(descends_from("b", "b", parents), Some(true), "the same head");
        assert_eq!(descends_from("c", "b", parents), Some(true), "after it");
        assert_eq!(descends_from("a", "b", parents), Some(false), "behind it (stale)");
        assert_eq!(descends_from("d", "b", parents), Some(false), "beside it");
        assert_eq!(descends_from("x", "b", parents), None, "a history that can't be traced");
    }

    #[test]
    fn the_progress_line_names_the_scope_waited_on() {
        let base = "fetching main's heads of 40 components";
        assert_eq!(waiting_line(base, "org.slow", std::time::Duration::from_millis(1500)), None, "not in the first seconds");
        assert_eq!(waiting_line(base, "org.slow", std::time::Duration::from_secs(42)).as_deref(), Some("fetching main's heads of 40 components · waiting on org.slow · 42s"));
    }

    fn overlapping() -> Value {
        json!({ "scope": "org.scope", "name": "button", "versions": { "1.0.0": "aa", "1.0.1": "bb" }, "orphanedVersions": { "1.0.1": "bb", "0.9.0": "cc" } })
    }

    fn fetched_version(hash: &str, v: &Value) -> RawFetched {
        let object = crate::object::RawObject::json(ObjectType::Version, hash.to_string(), v).unwrap();
        RawFetched { hash: hash.to_string(), compressed: object.compress().unwrap(), object }
    }

    fn build_status(repo: &Repository, hash: &str) -> Value {
        repo.load(hash).unwrap().unwrap().json_value().unwrap()["buildStatus"].clone()
    }

    #[test]
    fn a_fetched_version_replaces_the_local_one_unless_the_local_one_is_newer() {
        let dir = std::env::temp_dir().join(format!("bitx-version-merge-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::at(dir.clone());
        let hash = "1".repeat(40);
        let snapped = json!({ "log": { "date": "1000" }, "buildStatus": "pending", "modified": [] });
        let built = json!({ "log": { "date": "1000" }, "buildStatus": "succeed", "modified": [{ "date": "2000", "message": "sign. buildStatus: succeed" }] });
        let rebuilt = json!({ "log": { "date": "1000" }, "buildStatus": "failed", "modified": [{ "date": "2000" }, { "date": "3000" }] });

        // absent: written
        write_version(&repo, &fetched_version(&hash, &snapped)).unwrap();
        assert_eq!(build_status(&repo, &hash), "pending");
        // the remote built it after the snap: its copy is newer
        write_version(&repo, &fetched_version(&hash, &built)).unwrap();
        assert_eq!(build_status(&repo, &hash), "succeed");
        // a copy older than the local one (a scope that didn't get the later build) leaves the local one
        write_version(&repo, &fetched_version(&hash, &rebuilt)).unwrap();
        write_version(&repo, &fetched_version(&hash, &built)).unwrap();
        assert_eq!(build_status(&repo, &hash), "failed");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_versions_last_modification_is_its_last_modified_entry_else_its_log_date() {
        assert_eq!(version_last_modified(&json!({ "log": { "date": "1000" } })), Some(1000));
        assert_eq!(version_last_modified(&json!({ "log": { "date": "1000" }, "modified": [] })), Some(1000));
        assert_eq!(version_last_modified(&json!({ "log": { "date": "1000" }, "modified": [{ "date": "2000" }, { "date": "3000" }] })), Some(3000));
        assert_eq!(version_last_modified(&json!({})), None);
    }

    #[test]
    fn a_version_is_never_also_orphaned() {
        let mut v = overlapping();
        assert!(has_orphans_that_are_versions(&v));
        drop_orphans_that_are_versions(&mut v);
        assert!(!has_orphans_that_are_versions(&v));
        assert_eq!(v["versions"], json!({ "1.0.0": "aa", "1.0.1": "bb" }));
        assert_eq!(v["orphanedVersions"], json!({ "0.9.0": "cc" }));
    }

    #[test]
    fn merging_drops_orphans_that_became_versions() {
        let local = json!({ "scope": "org.scope", "name": "button", "versions": { "1.0.0": "aa" }, "orphanedVersions": { "1.0.1": "bb" }, "head": "aa" });
        let remote = json!({ "scope": "org.scope", "name": "button", "versions": { "1.0.0": "aa", "1.0.1": "bb" }, "head": "bb" });
        let merged = merge_component(&local, &remote, true);
        assert_eq!(merged["versions"]["1.0.1"], "bb");
        assert!(!has_orphans_that_are_versions(&merged));
    }

    #[test]
    fn component_objects_are_written_without_the_overlap() {
        let obj = crate::object::RawObject::json(ObjectType::Component, "0".repeat(40), &overlapping()).unwrap();
        assert!(!has_orphans_that_are_versions(&obj.json_value().unwrap()));
    }

    #[test]
    fn repairs_affected_component_objects_once_and_keeps_the_original() {
        let dir = std::env::temp_dir().join(format!("bitx-repair-orphans-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::at(dir.clone());
        let id = ComponentId::new("org.scope", "button");
        let hash = id.object_hash();
        // written raw, as an older bitx did
        let bad = crate::object::RawObject::new(ObjectType::Component, hash.clone(), crate::json::stringify(&overlapping()).unwrap());
        repo.write(&bad).unwrap();
        update_index(&repo, &id, &hash).unwrap();
        assert_eq!(repair_orphaned_version_overlaps(&repo).unwrap(), 1);
        let fixed = ModelComponent::load(&repo, &id).unwrap().unwrap();
        assert!(!has_orphans_that_are_versions(&fixed.value));
        assert_eq!(fixed.value["versions"], overlapping()["versions"]);
        let saved = crate::object::RawObject::decompress(&fs::read(dir.join("tmp/repaired-components").join(&hash)).unwrap()).unwrap();
        assert!(has_orphans_that_are_versions(&saved.json_value().unwrap()));
        // idempotent
        assert_eq!(repair_orphaned_version_overlaps(&repo).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn components_in_the_same_or_nested_folders_are_written_in_turn() {
        assert_eq!(nested_dir_groups(["org/a", "org/b", "org/a/c", "x", "org/b"].into_iter()), vec![vec![0, 2], vec![1, 4], vec![3]]);
        // (a folder named like another's prefix isn't inside it)
        assert_eq!(nested_dir_groups(["org/a", "org/ab"].into_iter()), vec![vec![0], vec![1]]);
        // the workspace root holds every other
        assert_eq!(nested_dir_groups(["org/a", ".", "x"].into_iter()), vec![vec![0, 1, 2]]);
        assert!(nested_dir_groups(std::iter::empty()).is_empty());
    }

    #[test]
    fn index_and_ref_entries_written_at_once_are_as_written_one_at_a_time() {
        let dir = std::env::temp_dir().join(format!("bitx-index-batch-{}", uuid::Uuid::new_v4().simple()));
        let (one, many) = (dir.join("one"), dir.join("many"));
        for d in [&one, &many] {
            fs::create_dir_all(d).unwrap();
        }
        let (r1, r2) = (Repository::at(one.clone()), Repository::at(many.clone()));
        let (a, b, c) = (ComponentId::new("org.s1", "a"), ComponentId::new("org.s1", "b"), ComponentId::new("org.s2", "c"));
        // a component already there, one twice in the batch, one of another scope
        for r in [&r1, &r2] {
            update_index(r, &b, "old").unwrap();
            update_remote_ref(r, &b, "old").unwrap();
        }
        let batch = vec![(a.clone(), "1".to_string()), (b.clone(), "2".to_string()), (c.clone(), "3".to_string()), (a.clone(), "4".to_string())];
        for (id, h) in &batch {
            update_index(&r1, id, h).unwrap();
            update_remote_ref(&r1, id, h).unwrap();
        }
        update_index_many(&r2, &batch).unwrap();
        update_remote_refs(&r2, &batch).unwrap();
        for rel in ["index.json", "refs/remotes/org.s1/main", "refs/remotes/org.s2/main"] {
            assert_eq!(fs::read_to_string(one.join(rel)).unwrap(), fs::read_to_string(many.join(rel)).unwrap(), "{rel}");
        }
        // nothing to write: nothing written
        let empty = Repository::at(dir.join("empty"));
        update_index_many(&empty, &[]).unwrap();
        update_remote_refs(&empty, &[]).unwrap();
        assert!(!empty.path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetched_objects_written_side_by_side_are_all_there_and_copies_of_one_keep_their_order() {
        let dir = std::env::temp_dir().join(format!("bitx-write-parallel-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("objects")).unwrap();
        let repo = Repository::at(dir.clone());
        let mut fetched: Vec<RawFetched> = (0..300).map(|i| fetched_version(&format!("{i:040x}"), &json!({ "log": { "date": i.to_string() } }))).collect();
        // two copies of one Version: the remote's later build, then an older copy (which leaves it)
        let twice = "f".repeat(40);
        fetched.push(fetched_version(&twice, &json!({ "log": { "date": "1000" }, "buildStatus": "succeed", "modified": [{ "date": "2000" }] })));
        fetched.push(fetched_version(&twice, &json!({ "log": { "date": "1000" }, "buildStatus": "pending", "modified": [] })));
        // a Component pointing at them
        let id = ComponentId::new("org.scope", "button");
        let comp = crate::object::RawObject::json(ObjectType::Component, id.object_hash(), &json!({ "scope": "org.scope", "name": "button", "versions": { "1.0.0": twice }, "head": twice })).unwrap();
        fetched.insert(0, RawFetched { hash: id.object_hash(), compressed: comp.compress().unwrap(), object: comp });
        write_objects(&repo, &fetched).unwrap();
        assert!((0..300).all(|i| repo.has(&format!("{i:040x}"))));
        assert_eq!(build_status(&repo, &twice), "succeed");
        assert_eq!(repo.load(&id.object_hash()).unwrap().unwrap().json_value().unwrap()["head"], json!(twice));
        let _ = fs::remove_dir_all(&dir);
    }
}
