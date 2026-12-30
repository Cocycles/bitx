//! `bitx reset`: undo local snaps that weren't exported (legacy `bit reset`). The components go back to
//! where the remote has them: on a lane the lane's heads move back (a component new on the lane leaves it);
//! on main the Component drops its local versions and its head moves back. A component that was never
//! exported goes back to new: its Component object is removed and its .bitmap config restored from
//! staged-config. Files aren't touched, and the reset Version objects stay (like legacy) - except, in manifest
//! mode, the versions a reset tag wrote into the manifests, which go back (see `workspace::tag_manifests`).

use std::collections::BTreeSet;
use crate::program::BIT;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::heads::{Lane, LaneId};
use crate::models::ComponentId;
use crate::object::{ObjectType, RawObject};
use crate::repo::{read_json_opt, Repository, Transaction};
use crate::workspace::Workspace;

#[derive(Default)]
pub struct ResetReport {
    /// (component, its local head before, where it is now: `None` = new again), as tags where tagged
    pub reset: Vec<(ComponentId, String, Option<String>)>,
    /// manifest mode: the manifest files put back to before the reset tags wrote their versions into them, and the
    /// packages whose manifest version was changed since (left as is)
    pub manifests: crate::workspace::tag_manifests::Restored,
}

/// Reset `patterns` (ids, names or Bit patterns: `scope/*`, `scope/**`), or every component with local snaps when `all`.
/// `head_only` undoes just the latest local snap of each.
/// `bitx reset --soft` (legacy's): what `bitx tag --soft` recorded is dropped (.bitmap `nextVersion`), for the
/// matching components or all. Returns the components it was dropped from, and (manifest mode) the manifests put back
/// to before those soft tags wrote their versions into them.
pub fn reset_soft(ws: &Workspace, patterns: &[String]) -> Result<(Vec<ComponentId>, crate::workspace::tag_manifests::Restored)> {
    refuse_only_excludes(patterns)?;
    let mut bitmap = ws.bitmap()?;
    let mut out = Vec::new();
    for e in bitmap.entries.iter_mut() {
        let id = e.id();
        if !patterns.is_empty() && !patterns.iter().any(|p| crate::models::matches_pattern(&id, p)) {
            continue;
        }
        if e.value.as_object_mut().and_then(|o| o.shift_remove("nextVersion")).is_some_and(|v| !v.is_null()) {
            out.push(id);
        }
    }
    let mut manifests = crate::workspace::tag_manifests::Restored::default();
    if !out.is_empty() {
        if ws.is_manifest_mode() {
            // bit.lock, the manifests put back and their records: one transaction, under the records' lock
            let _records_lock = crate::workspace::tag_manifests::lock(&ws.scope_path);
            manifests = crate::workspace::tag_manifests::restore_soft(&ws.scope_path, &ws.root, &bitmap, &out)?;
            let mut txn = Transaction::new();
            for (path, content) in ws.bitmap_files(&bitmap)? {
                txn.file(path, content);
            }
            for (path, content) in std::mem::take(&mut manifests.writes) {
                txn.file(path, content);
            }
            txn.commit(&Repository::open(&ws.scope_path)?)?;
        } else {
            ws.write_bitmap(&bitmap)?;
        }
    }
    Ok((out, manifests))
}

/// `bitx reset --never-exported` (legacy's): every component of the current lane that was never exported
/// (.bitmap `scope: ""`) and has local snaps goes back to new. Exported components keep their local snaps.
/// (Legacy clears the .bitmap version and means to delete the Component object, but it deletes the object
/// at the hash of the bare name, not of `defaultScope/name` where the object is, so it stays; bitx removes it
/// like any reset of a never-exported component.)
pub fn reset_never_exported(ws: &Workspace, force: bool) -> Result<ResetReport> {
    let bitmap = ws.bitmap()?;
    let ids: Vec<String> = bitmap
        .entries
        .iter()
        .filter(|e| e.scope().is_empty() && !e.version().is_empty() && e.is_available_on_current_lane())
        .map(|e| e.id().to_string())
        .collect();
    if ids.is_empty() {
        return Ok(ResetReport::default());
    }
    reset_with(ws, &ids, false, false, force)
}

/// Exclusions alone (`!scope/x`) would reset every other component (legacy resets them): refused.
fn refuse_only_excludes(patterns: &[String]) -> Result<()> {
    patterns.iter().try_for_each(|p| crate::pattern::Pattern::parse(p).refuse_only_excludes())
}

pub fn reset(ws: &Workspace, patterns: &[String], all: bool, head_only: bool) -> Result<ResetReport> {
    reset_with(ws, patterns, all, head_only, false)
}

/// `force`: reset even when a local version of another component, staying, depends on a version being dropped.
pub fn reset_with(ws: &Workspace, patterns: &[String], all: bool, head_only: bool, force: bool) -> Result<ResetReport> {
    if patterns.is_empty() && !all {
        bail!("specify the components to reset, or --all for every component with local snaps");
    }
    refuse_only_excludes(patterns)?;
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let lane = match &lane_id {
        Some(l) => Some(Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?),
        None => None,
    };
    let matches = |id: &ComponentId| {
        all || patterns.iter().any(|p| crate::models::matches_pattern(id, p))
    };
    let staged: Vec<_> = crate::export::staged(&repo, &bitmap, lane.as_ref())?.into_iter().filter(|s| matches(&s.id)).collect();
    // the lane's hidden updateDependents a merge snapped on its own (`lane merge main`) are reset too
    let matches_str = |s: &str| matches(&ComponentId::parse_scoped(s).0);
    let hidden_local = lane_id.as_ref().is_some_and(|l| crate::cascade::has_standalone(&repo, l, &matches_str));
    if staged.is_empty() && !hidden_local {
        bail!("nothing to reset: no matching component has local snaps");
    }
    // a component staying staged that depends on a version being dropped would point at nothing (legacy refuses)
    if !force {
        let dropping: std::collections::HashMap<&ComponentId, (&crate::export::Staged, BTreeSet<&String>)> = staged
            .iter()
            .map(|st| (&st.id, (st, if head_only { BTreeSet::from([&st.head]) } else { st.versions.iter().collect() })))
            .collect();
        for other in crate::export::staged(&repo, &bitmap, lane.as_ref())?.iter().filter(|o| !dropping.contains_key(&o.id)) {
            for vh in &other.versions {
                let Some(v) = crate::models::Version::load(&repo, vh)? else { continue };
                for d in ["dependencies", "devDependencies"].iter().flat_map(|k| v.value[*k].as_array().cloned().unwrap_or_default()) {
                    let dep = ComponentId::new(d["id"]["scope"].as_str().unwrap_or(""), d["id"]["name"].as_str().unwrap_or(""));
                    let Some((st, dropped)) = dropping.get(&dep) else { continue };
                    let Some(ver) = d["id"]["version"].as_str() else { continue };
                    if st.model.resolve(ver).is_some_and(|h| dropped.contains(&h)) {
                        bail!("unable to reset {dep}: {} has a local version depending on {dep}@{ver}. reset it too, or use --force", other.id);
                    }
                }
            }
        }
    }

    let staged_config = staged_config(&repo, lane_id.as_ref());
    let mut txn = Transaction::new();
    let mut report = ResetReport::default();
    let mut lane_v = match &lane {
        Some(l) => Some(repo.load_required(&l.hash)?.json_value()?),
        None => None,
    };
    let index_path = repo.path.join("index.json");
    let mut index_v = read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    let mut index_changed = false;
    for st in &staged {
        // where it goes: one snap back, or the remote's head (none: the component was never exported here)
        // a detached snap (snap --detach-head) is on top of the version the workspace had: back to that
        let detached_from = st.model.value["detachedHeads"]["current"].as_str().filter(|d| st.versions.iter().any(|v| v == d)).map(String::from).and_then(|d| {
            let mut at = Some(d);
            while let Some(h) = at.clone().filter(|h| st.versions.contains(h)) {
                at = crate::models::Version::load(&repo, &h).ok().flatten().and_then(|v| v.parents().into_iter().next());
            }
            at
        });
        let new_head = if let Some(d) = detached_from.clone() {
            Some(d)
        } else if head_only && st.versions.len() > 1 {
            crate::models::Version::load(&repo, &st.head)?.and_then(|v| v.parents().into_iter().next())
        } else {
            // the version the reset snaps were made on (legacy): back along first parents past them - the remote's
            // head when they're on top of it, the fork point when the histories diverged
            let mut at = Some(st.head.clone());
            while let Some(h) = at.clone().filter(|h| st.versions.contains(h)) {
                at = crate::models::Version::load(&repo, &h)?.and_then(|v| v.parents().into_iter().next());
            }
            at.or_else(|| st.target.clone())
        };
        // on a new lane, an exported component left without a head (its snaps came from the lane it merged): legacy
        // refuses - the component would turn new while its id exists on the remote
        if new_head.is_none() && lane.as_ref().is_some_and(|l| l.is_new) && bitmap.entries.iter().any(|e| e.id() == st.id && !e.scope().is_empty()) {
            bail!(
                "fatal: unable to find a new head for \"{}\".\nin case you're on a new lane that merged another lane, please either remove the component ({BIT} remove) or remove the lane",
                st.id
            );
        }
        let removed: BTreeSet<String> = if head_only { BTreeSet::from([st.head.clone()]) } else { st.versions.iter().cloned().collect() };
        // nothing left once the reset versions go (no remote, no other tag): the component leaves the scope (legacy)
        let tags_left = st.model.value["versions"].as_object().is_some_and(|t| t.values().any(|h| !h.as_str().is_some_and(|h| removed.contains(h))));
        let never_exported = new_head.is_none() && st.model.value["remotes"].as_array().is_none_or(|r| r.is_empty()) && !tags_left;
        match (&mut lane_v, never_exported) {
            (Some(lv), _) => {
                // the lane keeps it at its remote lane head; a component the remote lane doesn't have leaves it
                let lane_head = if head_only && st.versions.len() > 1 { new_head.clone() } else { st.lane_remote.clone() };
                if let Some(comps) = lv["components"].as_array_mut() {
                    match &lane_head {
                        Some(h) => {
                            for c in comps.iter_mut().filter(|c| same_id(c, &st.id)) {
                                c["head"] = h.clone().into();
                            }
                        }
                        None => comps.retain(|c| !same_id(c, &st.id)),
                    }
                }
            }
            (None, false) => {
                let mut comp = st.model.value.clone();
                // state.versions is keyed by the version's name: a tag's name, or a snap's hash
                let removed_tags: Vec<String> = comp["versions"].as_object().map(|t| t.iter().filter(|(_, h)| h.as_str().is_some_and(|h| removed.contains(h))).map(|(k, _)| k.clone()).collect()).unwrap_or_default();
                if let Some(tags) = comp["versions"].as_object_mut() {
                    tags.retain(|_, h| !h.as_str().is_some_and(|h| removed.contains(h)));
                }
                if let Some(state) = comp["state"]["versions"].as_object_mut() {
                    for h in removed.iter().chain(removed_tags.iter()) {
                        state.shift_remove(h);
                    }
                }
                // a detached snap reset (snap --detach-head): the head never moved, the detached head goes
                // (legacy removeLocalHeads: the reset versions leave the detached heads)
                let mut heads = crate::models::DetachedHeads::of(&comp);
                let detached = heads.current.as_ref().is_some_and(|d| removed.contains(d));
                heads.remove_local_heads(&removed);
                heads.write_to(&mut comp);
                match &new_head {
                    _ if detached && comp["head"].as_str().is_some_and(|h| !removed.contains(h)) => {}
                    Some(h) => comp["head"] = h.clone().into(),
                    None => {
                        comp.as_object_mut().map(|o| o.shift_remove("head"));
                    }
                }
                txn.replace_object(RawObject::json(ObjectType::Component, st.model.hash.clone(), &comp)?);
            }
            (None, true) => {}
        }
        if never_exported {
            txn.remove_object(st.model.hash.clone());
            if let Some(items) = index_v["components"].as_array_mut() {
                items.retain(|i| i["hash"] != st.model.hash.as_str());
                index_changed = true;
            }
        }
        // a component the reset snaps deleted from the workspace (delete --lane, then snap): its entry from before them
        // comes back (legacy restores the staged componentMapObject)
        if let (Some(h), false) = (&new_head, bitmap.entries.iter().any(|e| e.id() == st.id)) {
            let deleted = |s: &&Value| s["config"].get("teambit.component/remove").is_some() || s["componentMapObject"]["config"].get("teambit.component/remove").is_some();
            if let Some(map_obj) = staged_config.iter().filter(|s| same_id(s, &st.id)).filter(deleted).find_map(|s| s["componentMapObject"].as_object()) {
                let mut value = serde_json::Map::new();
                value.insert("name".into(), st.id.name.clone().into());
                value.insert("scope".into(), st.id.scope.clone().into());
                value.insert("version".into(), st.model.tag_of(h).unwrap_or_else(|| h.clone()).into());
                for (k, v) in map_obj {
                    // (the staged copy fills in the default)
                    if k != "isAvailableOnCurrentLane" || v != true {
                        value.insert(k.clone(), v.clone());
                    }
                }
                bitmap.entries.push(crate::workspace::bitmap::BitMapEntry { key: st.id.name.clone(), value: Value::Object(value) });
            }
        }
        // .bitmap: the version it's at now (a tag's name for tags), or new again with the config it had
        for e in bitmap.entries.iter_mut().filter(|e| e.id() == st.id) {
            let v = new_head.as_ref().map(|h| st.model.tag_of(h).unwrap_or_else(|| h.clone())).unwrap_or_default();
            e.value["version"] = v.into();
            if new_head.is_none() {
                // the config each snap started from, merged oldest first (a later snap's config wins); an env a later
                // snap replaced goes with it (legacy keeps the latest env)
                // (`config`: the component's config at the latest snap; componentMapObject: its entry before the first)
                let saved: Vec<&serde_json::Map<String, Value>> = staged_config
                    .iter()
                    .filter(|s| same_id(s, &st.id))
                    .flat_map(|s| [s["componentMapObject"]["config"].as_object(), s["config"].as_object()])
                    .flatten()
                    .collect();
                if !saved.is_empty() {
                    let mut cfg = serde_json::Map::new();
                    let mut envs: Vec<String> = Vec::new();
                    for c in &saved {
                        if let Some(env) = c.get("teambit.envs/envs").and_then(|v| v["env"].as_str()) {
                            envs.push(env.to_string());
                        }
                        for (k, v) in c.iter() {
                            cfg.insert(k.clone(), v.clone());
                        }
                    }
                    if let Some(last) = envs.last().cloned() {
                        cfg.retain(|k, _| !envs.iter().any(|e| e == k.split('@').next().unwrap_or(k)) || k.split('@').next() == Some(last.as_str()));
                    }
                    e.value["config"] = Value::Object(cfg);
                }
            }
        }
        report.reset.push((st.id.clone(), st.model.display_version(&st.head), new_head.map(|h| st.model.display_version(&h))));
    }
    // the cascades the reset snaps made: undone, each hidden updateDependent back to its head from before them
    // (and the hidden snaps a merge made on its own: all of them, or with --head the ones still a hidden head - the
    // component's last snap)
    if let (Some(lv), Some(lid)) = (lane_v.as_mut(), lane_id.as_ref()) {
        let removed_all: Vec<String> = staged.iter().flat_map(|st| if head_only { vec![st.head.clone()] } else { st.versions.clone() }).collect();
        let split = |u: &Value| u.as_str().and_then(|x| x.rsplit_once('@')).map(|(i, h)| (i.to_string(), h.to_string()));
        let hidden_heads: std::collections::HashMap<String, String> = lv["updateDependents"].as_array().into_iter().flatten().filter_map(split).collect();
        let restore = crate::cascade::undo_reset(&repo, lid, &removed_all, head_only, &matches_str, &hidden_heads)?;
        if let Some(ud) = lv.get_mut("updateDependents").and_then(|u| u.as_array_mut()) {
            for u in ud.iter_mut() {
                let Some((id, now)) = split(u) else { continue };
                if let Some((_, prev, standalone)) = restore.iter().find(|(i, ..)| *i == id) {
                    if *standalone {
                        report.reset.push((ComponentId::parse_scoped(&id).0, now.clone(), Some(prev.clone())));
                    }
                    *u = Value::from(format!("{id}@{prev}"));
                }
            }
        }
    }
    if let (Some(l), Some(lv)) = (&lane, lane_v) {
        txn.replace_object(RawObject::json(ObjectType::Lane, l.hash.clone(), &lv)?);
        if let Some(history) = history_without_reset_snaps(&repo, l, &staged, head_only)? {
            txn.replace_object(history);
        }
    }
    if index_changed {
        txn.file(index_path, format!("{}\n", crate::json::stringify_indent(&index_v, 2)?));
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    // manifest mode: the versions the reset tags wrote into the manifests go back (edits since stay), in the same
    // transaction - under the records' lock until it commits
    let _records_lock = ws.is_manifest_mode().then(|| crate::workspace::tag_manifests::lock(&ws.scope_path));
    if ws.is_manifest_mode() {
        let removed: std::collections::HashSet<String> = staged.iter().flat_map(|st| if head_only { vec![st.head.clone()] } else { st.versions.clone() }).collect();
        report.manifests = crate::workspace::tag_manifests::restore(&ws.scope_path, &ws.root, &bitmap, &removed)?;
        for (path, content) in std::mem::take(&mut report.manifests.writes) {
            txn.file(path, content);
        }
    }
    txn.commit(&repo)?;
    // a merge in progress on a reset component is dropped with its local snaps (legacy): it's just modified now
    let mut unmerged = crate::unmerged::Unmerged::load(&repo)?;
    let mut dropped = false;
    for (id, _, _) in &report.reset {
        dropped |= unmerged.remove(id);
    }
    if dropped {
        unmerged.write(&repo)?;
    }
    Ok(report)
}

/// `{ "id": { "scope", "name" } }` entries (lane components, staged-config) matching `id`.
/// The lane's LaneHistory without the entries of the snaps being reset (keyed by their batchId; legacy
/// reset-component.ts). None: nothing to remove.
fn history_without_reset_snaps(repo: &Repository, lane: &Lane, staged: &[crate::export::Staged], head_only: bool) -> Result<Option<RawObject>> {
    let hist_hash = crate::hash::sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
    let Some(mut history) = repo.load(&hist_hash)?.map(|o| o.json_value()).transpose()? else { return Ok(None) };
    let removed = staged.iter().flat_map(|st| if head_only { vec![st.head.clone()] } else { st.versions.clone() });
    let mut batch_ids = BTreeSet::new();
    for h in removed {
        if let Some(b) = crate::models::Version::load(repo, &h)?.and_then(|v| v.value["batchId"].as_str().map(String::from)) {
            batch_ids.insert(b);
        }
    }
    let Some(entries) = history["history"].as_object_mut() else { return Ok(None) };
    let before = entries.len();
    entries.retain(|k, _| !batch_ids.contains(k));
    if entries.len() == before {
        return Ok(None);
    }
    Ok(Some(RawObject::json(ObjectType::LaneHistory, hist_hash, &history)?))
}

fn same_id(v: &Value, id: &ComponentId) -> bool {
    v["id"]["scope"] == id.scope.as_str() && v["id"]["name"] == id.name.as_str()
}

/// The staged-config entries of the current lane (or main): each snapped component's .bitmap entry from
/// before its snap.
fn staged_config(repo: &Repository, lane: Option<&LaneId>) -> Vec<Value> {
    let path = match lane {
        Some(l) => repo.path.join("staged-config").join(&l.scope).join(format!("{}.json", l.name)),
        None => repo.path.join("staged-config").join("main.json"),
    };
    read_json_opt(&path).ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}
