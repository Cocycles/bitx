//! `bitx lane list | show | current | remove` (legacy scopes/lanes/lanes/lane.cmd.ts): the lanes the local
//! scope has (or a remote scope's), one lane's details, and removing local lanes.

use crate::program::BIT;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use crate::heads::{Lane, LaneId, VersionGraph};
use crate::models::{ComponentId, ModelComponent};
use crate::repo::{read_json_opt, Repository, Transaction};
use crate::workspace::Workspace;

pub struct LaneInfo {
    /// None: main
    pub id: Option<LaneId>,
    /// the local name, when it differs from the remote one
    pub alias: Option<String>,
    pub hash: String,
    /// exported to its scope (false: created locally, not exported yet)
    pub exported: bool,
    pub forked_from: Option<LaneId>,
    pub components: Vec<(ComponentId, String)>,
    pub update_dependents: Vec<(ComponentId, String)>,
    pub readme: Option<(ComponentId, Option<String>)>,
    /// { date (ms), username, email }
    pub log: Value,
    /// every component's lane head is in main's history (computed on request)
    pub merged: Option<bool>,
    /// main's scope in legacy's JSON (the workspace's default scope)
    pub main_scope: String,
}

impl LaneInfo {
    pub fn name(&self) -> String {
        self.id
            .as_ref()
            .map(|l| l.to_string())
            .unwrap_or_else(|| crate::heads::DEFAULT_LANE.to_string())
    }

    /// legacy's serializeLaneData
    pub fn to_json(&self) -> Value {
        let comps = |v: &[(ComponentId, String)]| -> Value {
            v.iter()
                .map(|(id, h)| json!({ "id": id.to_string(), "head": h }))
                .collect()
        };
        json!({
            "name": self.id.as_ref().map(|l| l.name.clone()).unwrap_or_else(|| crate::heads::DEFAULT_LANE.into()),
            "remote": self.id.as_ref().map(|l| l.to_string()),
            "id": match &self.id { Some(l) => json!({ "name": l.name, "scope": l.scope }), None => json!({ "name": crate::heads::DEFAULT_LANE, "scope": self.main_scope }) },
            "alias": self.alias,
            "components": comps(&self.components),
            "updateDependents": comps(&self.update_dependents),
            "isMerged": self.merged,
            "readmeComponent": self.readme.as_ref().map(|(id, h)| json!({ "id": id.to_string(), "head": h })),
            "log": self.log,
            "hash": self.hash,
        })
    }
}

/// The local lanes (main first), and the current one.
pub fn list(ws: &Workspace, merge_data: bool) -> Result<(Vec<LaneInfo>, Option<LaneId>)> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let current = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let mut out = vec![main_lane(ws, &repo)?];
    let index = repo.read_index()?;
    let mut ids: Vec<LaneId> = index
        .lanes
        .iter()
        .filter_map(|l| {
            Some(LaneId {
                scope: l.scope.clone()?,
                name: l.name.clone(),
            })
        })
        .collect();
    ids.sort_by_key(|l| l.to_string());
    for id in ids {
        if let Some(info) = load(&repo, &id)? {
            out.push(info);
        }
    }
    if merge_data {
        for l in out.iter_mut().filter(|l| l.id.is_some()) {
            l.merged = Some(is_merged(&repo, &l.components));
        }
    }
    Ok((out, current))
}

/// One lane by name (`name`, `scope/name`, a local alias, or `main`); None: the current lane.
pub fn get(ws: &Workspace, name: Option<&str>) -> Result<LaneInfo> {
    let repo = Repository::open(&ws.scope_path)?;
    let current = ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    let id = match name {
        None => current,
        Some(n) => resolve(&repo, n)?,
    };
    match id {
        None => main_lane(ws, &repo),
        Some(id) => load(&repo, &id)?.ok_or_else(|| anyhow!("lane {id} isn't in the local scope ({BIT} lane show {id} --remote, or {BIT} lane import {id})")),
    }
}

/// A remote scope's lanes (or the one named).
pub fn list_remote(
    remote: &crate::remote::Remote,
    scope: &str,
    name: Option<&str>,
) -> Result<Vec<LaneInfo>> {
    let ids: Vec<String> = name
        .map(|n| vec![format!("{scope}/{n}")])
        .unwrap_or_default();
    Ok(remote
        .list_lanes(scope, &ids)?
        .into_iter()
        .map(|(id, components)| LaneInfo {
            id: Some(id),
            alias: None,
            hash: String::new(),
            exported: true,
            forked_from: None,
            components,
            update_dependents: vec![],
            readme: None,
            log: Value::Null,
            merged: None,
            main_scope: String::new(),
        })
        .collect())
}

pub struct RemoveReport {
    /// (lane, it was exported: its remote lane stays)
    pub removed: Vec<(LaneId, bool)>,
}

/// Remove local lanes: their Lane and LaneHistory objects, index and tracking entries, remote refs. Not
/// the current lane; a lane with components main doesn't have yet only with `force`.
pub fn remove(ws: &Workspace, names: &[String], force: bool) -> Result<RemoveReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let current = ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    let mut lanes = Vec::new();
    for n in names {
        let id = resolve(&repo, n)?.ok_or_else(|| anyhow!("main can't be removed"))?;
        if current.as_ref() == Some(&id) {
            bail!("lane {id} is checked out: switch to another lane first ({BIT} switch main)");
        }
        let lane =
            Lane::load(&repo, &id)?.ok_or_else(|| anyhow!("lane {id} isn't in the local scope"))?;
        if !force {
            let comps: Vec<(ComponentId, String)> = lane
                .components
                .iter()
                .map(|(c, h)| (c.clone(), h.clone()))
                .collect();
            if !is_merged(&repo, &comps) {
                bail!("lane {id} has changes main doesn't have yet: merge it first, or remove it anyway with --force");
            }
        }
        lanes.push(lane);
    }
    let index_path = repo.path.join("index.json");
    let mut index_v =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    let scope_json_path = repo.path.join("scope.json");
    let mut sj = read_json_opt(&scope_json_path)?.unwrap_or_else(|| json!({}));
    let mut txn = Transaction::new();
    for lane in &lanes {
        let id = &lane.id;
        txn.remove_object(lane.hash.clone());
        let history = crate::hash::sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
        if repo.has(&history) {
            txn.remove_object(history);
        }
        if let Some(l) = index_v["lanes"].as_array_mut() {
            l.retain(|x| {
                !(x["id"]["name"] == id.name.as_str() && x["id"]["scope"] == id.scope.as_str())
            });
        }
        if let Some(t) = sj["lanes"]["tracking"].as_array_mut() {
            t.retain(|x| {
                !(x["remoteLane"] == id.name.as_str() && x["remoteScope"] == id.scope.as_str())
            });
        }
        if let Some(n) = sj["lanes"]["new"].as_array_mut() {
            n.retain(|x| x != id.name.as_str());
        }
    }
    txn.file(index_path, serde_json::to_vec_pretty(&index_v)?);
    txn.file(scope_json_path, serde_json::to_vec_pretty(&sj)?);
    txn.commit(&repo)?;
    for lane in &lanes {
        let _ = std::fs::remove_file(
            repo.path
                .join("refs")
                .join("remotes")
                .join(&lane.id.scope)
                .join(&lane.id.name),
        );
    }
    Ok(RemoveReport {
        removed: lanes.into_iter().map(|l| (l.id, !l.is_new)).collect(),
    })
}

fn main_lane(ws: &Workspace, repo: &Repository) -> Result<LaneInfo> {
    // main's components: the workspace's, at their main heads
    let mut components = Vec::new();
    for e in ws.bitmap()?.entries.iter() {
        let id = e.id();
        if let Some(m) = ModelComponent::load(repo, &id)? {
            if let Some(h) = m.head() {
                // legacy: a tagged head as `id@tag` with the tag as its head
                match m.tag_of(&h) {
                    Some(tag) => components.push((
                        ComponentId::new(&id.scope, &format!("{}@{tag}", id.name)),
                        tag,
                    )),
                    None => components.push((id, h)),
                }
            }
        }
    }
    Ok(LaneInfo {
        id: None,
        alias: None,
        hash: String::new(),
        exported: true,
        forked_from: None,
        components,
        update_dependents: vec![],
        readme: None,
        log: Value::Null,
        merged: None,
        main_scope: repo
            .scope_json()?
            .and_then(|s| s["name"].as_str().map(String::from))
            .unwrap_or_default(),
    })
}

fn load(repo: &Repository, id: &LaneId) -> Result<Option<LaneInfo>> {
    let Some(lane) = Lane::load(repo, id)? else {
        return Ok(None);
    };
    let v = repo.load_required(&lane.hash)?.json_value()?;
    // the Lane object's order (legacy's JSON keeps it)
    let components: Vec<(ComponentId, String)> = v["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some((
                ComponentId::new(
                    c["id"]["scope"].as_str().unwrap_or_default(),
                    c["id"]["name"].as_str()?,
                ),
                c["head"].as_str()?.to_string(),
            ))
        })
        .collect();
    let mut update_dependents: Vec<(ComponentId, String)> =
        lane.update_dependents.into_iter().collect();
    update_dependents.sort_by_key(|(id, _)| id.to_string());
    let readme = v["readmeComponent"]["id"]["name"].as_str().map(|n| {
        (
            ComponentId::new(
                v["readmeComponent"]["id"]["scope"]
                    .as_str()
                    .unwrap_or_default(),
                n,
            ),
            v["readmeComponent"]["head"].as_str().map(String::from),
        )
    });
    // a local name that differs from the lane's (scope.json tracking)
    let alias = repo.scope_json()?.and_then(|sj| {
        sj["lanes"]["tracking"]
            .as_array()?
            .iter()
            .find(|t| t["remoteLane"] == id.name.as_str() && t["remoteScope"] == id.scope.as_str())
            .and_then(|t| t["localLane"].as_str().map(String::from))
    });
    Ok(Some(LaneInfo {
        id: Some(id.clone()),
        alias: alias.filter(|a| *a != id.name),
        hash: lane.hash,
        exported: !lane.is_new,
        forked_from: lane.forked_from,
        components,
        update_dependents,
        readme,
        log: v["log"].clone(),
        merged: None,
        main_scope: String::new(),
    }))
}

/// Every lane head is main's head or in its history.
fn is_merged(repo: &Repository, comps: &[(ComponentId, String)]) -> bool {
    comps.iter().all(|(id, head)| {
        let Some(main) = ModelComponent::load(repo, id)
            .ok()
            .flatten()
            .and_then(|m| m.head())
        else {
            return false;
        };
        if main == *head {
            return true;
        }
        VersionGraph::load(repo, id)
            .and_then(|g| g.ancestors(&main))
            .is_ok_and(|a| a.iter().any(|h| h == head))
    })
}

/// `main` → None; `scope/name`; a local lane's name or alias.
pub fn resolve(repo: &Repository, s: &str) -> Result<Option<LaneId>> {
    if s == crate::heads::DEFAULT_LANE {
        return Ok(None);
    }
    if let Some(id) = LaneId::parse(s) {
        return Ok(Some(id));
    }
    if let Some(sj) = repo.scope_json()? {
        if let Some(t) = sj["lanes"]["tracking"]
            .as_array()
            .and_then(|t| t.iter().find(|t| t["localLane"] == s))
        {
            if let (Some(scope), Some(name)) = (t["remoteScope"].as_str(), t["remoteLane"].as_str())
            {
                return Ok(Some(LaneId {
                    scope: scope.into(),
                    name: name.into(),
                }));
            }
        }
    }
    let index = repo.read_index()?;
    let found: Vec<LaneId> = index
        .lanes
        .iter()
        .filter(|l| l.name == s)
        .filter_map(|l| {
            Some(LaneId {
                scope: l.scope.clone()?,
                name: l.name.clone(),
            })
        })
        .collect();
    match found.as_slice() {
        [one] => Ok(Some(one.clone())),
        [] => bail!("lane \"{s}\" isn't in the local scope: use its full id (scope/{s})"),
        _ => bail!(
            "more than one local lane is named \"{s}\": use the full id ({})",
            found
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}
