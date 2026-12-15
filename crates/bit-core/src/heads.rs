//! Local/remote heads of a component and the divergence between them.
//! Mirrors ModelComponent.populateLocalAndRemoteHeads + getDivergeData
//! (scopes/scope/objects/models/model-component.ts, scopes/component/snap-distance/get-diverge-data.ts).

use crate::program::BIT;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use anyhow::Result;
use serde_json::Value;

use crate::hash::sha1_hex;
use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;

pub const DEFAULT_LANE: &str = "main";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LaneId {
    pub scope: String,
    pub name: String,
}

impl LaneId {
    pub fn parse(s: &str) -> Option<Self> {
        let (scope, name) = s.split_once('/')?;
        Some(Self {
            scope: scope.into(),
            name: name.into(),
        })
    }
}

impl std::fmt::Display for LaneId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.scope, self.name)
    }
}

/// The Lane object the workspace is checked out to.
pub struct Lane {
    pub id: LaneId,
    pub hash: String,
    pub is_new: bool,
    pub forked_from: Option<LaneId>,
    pub components: HashMap<ComponentId, String>,
    pub update_dependents: HashMap<ComponentId, String>,
}

impl Lane {
    pub fn load(repo: &Repository, id: &LaneId) -> Result<Option<Self>> {
        let index = repo.read_index()?;
        let Some(item) = index
            .lanes
            .iter()
            .find(|l| l.scope.as_deref() == Some(id.scope.as_str()) && l.name == id.name)
        else {
            return Ok(None);
        };
        let Some(obj) = repo.load(&item.hash)? else {
            return Ok(None);
        };
        let v = obj.json_value()?;
        let is_new = repo
            .scope_json()?
            .and_then(|s| s["lanes"]["new"].as_array().cloned())
            .is_some_and(|a| a.iter().any(|l| l.as_str() == Some(id.name.as_str())));
        let forked_from = match (&v["forkedFrom"]["scope"], &v["forkedFrom"]["name"]) {
            (Value::String(s), Value::String(n)) => Some(LaneId {
                scope: s.clone(),
                name: n.clone(),
            }),
            _ => None,
        };
        let mut components = HashMap::new();
        for c in v["components"].as_array().into_iter().flatten() {
            let cid = ComponentId::new(
                c["id"]["scope"].as_str().unwrap_or_default(),
                c["id"]["name"].as_str().unwrap_or_default(),
            );
            if let Some(h) = c["head"].as_str() {
                components.insert(cid, h.to_string());
            }
        }
        let mut update_dependents = HashMap::new();
        for s in v["updateDependents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
        {
            // `scope/name@hash`: the scope is always there (a dotless one included)
            let Some((id, ver)) = s.rsplit_once('@') else {
                continue;
            };
            let Some((scope, name)) = id.split_once('/') else {
                continue;
            };
            update_dependents.insert(ComponentId::new(scope, name), ver.to_string());
        }
        Ok(Some(Self {
            id: id.clone(),
            hash: item.hash.clone(),
            is_new,
            forked_from,
            components,
            update_dependents,
        }))
    }

    /// `getCompHeadIncludeUpdateDependents`
    pub fn head_of(&self, id: &ComponentId) -> Option<&String> {
        self.components
            .get(id)
            .or_else(|| self.update_dependents.get(id))
    }

    pub fn contains(&self, id: &ComponentId) -> bool {
        self.components.contains_key(id) || self.update_dependents.contains_key(id)
    }
}

/// Cache of `refs/remotes/<scope>/<lane>` files.
pub struct RemoteRefs<'a> {
    repo: &'a Repository,
    cache: Mutex<HashMap<(String, String), HashMap<String, String>>>,
}

impl<'a> RemoteRefs<'a> {
    pub fn new(repo: &'a Repository) -> Self {
        Self {
            repo,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn get(&self, lane: &LaneId, id: &ComponentId) -> Result<Option<String>> {
        let key = (lane.scope.clone(), lane.name.clone());
        let mut cache = self.cache.lock().unwrap();
        if !cache.contains_key(&key) {
            let heads = self.repo.remote_lane_heads(&lane.scope, &lane.name)?;
            cache.insert(
                key.clone(),
                heads
                    .into_iter()
                    .map(|h| (format!("{}/{}", h.scope, h.name), h.head))
                    .collect(),
            );
        }
        Ok(cache[&key].get(&id.to_string()).cloned())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Heads {
    pub on_lane: bool,
    pub head: Option<String>,
    pub lane_head_local: Option<String>,
    pub remote_head: Option<String>,
    pub lane_head_remote: Option<String>,
    pub calculated_remote_on_lane: Option<String>,
}

impl Heads {
    pub fn populate(
        model: &ModelComponent,
        lane: Option<&Lane>,
        refs: &RemoteRefs,
    ) -> Result<Self> {
        let id = model.id();
        let mut h = Heads {
            head: model.head(),
            ..Default::default()
        };
        if let Some(lane) = lane {
            h.on_lane = true;
            h.lane_head_local = lane.head_of(&id).cloned();
        }
        if id.scope.is_empty() {
            return Ok(h); // local only, no remote
        }
        h.remote_head = refs.get(
            &LaneId {
                scope: id.scope.clone(),
                name: DEFAULT_LANE.into(),
            },
            &id,
        )?;
        // no main ref (the Component object came with a lane fetch, which records only the lane's refs) and no
        // version made here: the object is the remote's, so is its head (legacy writes the main ref on every fetch)
        if h.remote_head.is_none() && !has_local_versions(model) {
            h.remote_head = h.head.clone();
        }
        let Some(lane) = lane else { return Ok(h) };
        h.lane_head_remote = if lane.is_new {
            None
        } else {
            refs.get(&lane.id, &id)?
        };
        h.calculated_remote_on_lane = (|| -> Result<Option<String>> {
            if let Some(r) = &h.lane_head_remote {
                return Ok(Some(r.clone()));
            }
            if let (true, Some(fork)) = (lane.is_new, &lane.forked_from) {
                if let Some(r) = refs.get(fork, &id)? {
                    return Ok(Some(r));
                }
                if fork.scope != lane.id.scope {
                    return Ok(None);
                }
            }
            Ok(h.remote_head.clone().or_else(|| h.head.clone()))
        })()?;
        Ok(h)
    }

    /// The divergence baseline for staged/export (`setDivergeData`).
    pub fn target(&self) -> Option<&str> {
        if self.on_lane {
            self.calculated_remote_on_lane.as_deref()
        } else {
            self.remote_head.as_deref()
        }
    }

    /// `getHeadRegardlessOfLane`
    pub fn head_regardless_of_lane(&self) -> Option<&str> {
        self.lane_head_local.as_deref().or(self.head.as_deref())
    }

    /// The local head used as divergence source (`laneHeadLocal` on a lane, else `head`).
    pub fn local(&self) -> Option<&str> {
        if self.on_lane {
            self.lane_head_local.as_deref()
        } else {
            self.head.as_deref()
        }
    }
}

/// One component's parents DAG: VersionHistory first, Version objects as fallback.
pub struct VersionGraph<'a> {
    repo: &'a Repository,
    parents: RefCell<HashMap<String, Vec<String>>>,
    /// edges that aren't parents: a squashed version's previous parents and an unrelated version's head (legacy
    /// follows them only when the parents alone share no snap)
    extra: RefCell<HashMap<String, Vec<String>>>,
    /// the versions the VersionHistory lists (`parents` also caches what was looked up since)
    listed: HashSet<String>,
}

impl<'a> VersionGraph<'a> {
    pub fn load(repo: &'a Repository, id: &ComponentId) -> Result<Self> {
        let mut parents = HashMap::new();
        let mut extra: HashMap<String, Vec<String>> = HashMap::new();
        if let Some(obj) = repo.load(&sha1_hex(format!("{id}:VersionHistory").as_bytes()))? {
            let v = obj.json_value()?;
            for item in v["versions"].as_array().into_iter().flatten() {
                if let Some(h) = item["hash"].as_str() {
                    let ps = item["parents"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|p| p.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    parents.insert(h.to_string(), ps);
                    let mut x: Vec<String> = item["squashed"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_str().map(String::from))
                        .collect();
                    x.extend(item["unrelated"].as_str().map(String::from));
                    if !x.is_empty() {
                        extra.insert(h.to_string(), x);
                    }
                }
            }
        }
        let listed = parents.keys().cloned().collect();
        Ok(Self {
            repo,
            parents: RefCell::new(parents),
            extra: RefCell::new(extra),
            listed,
        })
    }

    /// Whether the component's VersionHistory lists `hash` (its history up to it is local)
    pub fn knows(&self, hash: &str) -> bool {
        self.listed.contains(hash)
    }

    pub fn parents_of(&self, hash: &str) -> Result<Vec<String>> {
        if let Some(p) = self.parents.borrow().get(hash) {
            return Ok(p.clone());
        }
        let v = Version::load(self.repo, hash)?;
        let ps = v.as_ref().map(|v| v.parents()).unwrap_or_default();
        if let Some(v) = &v {
            let mut x: Vec<String> = v.value["squashed"]["previousParents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["hash"].as_str().or(p.as_str()).map(String::from))
                .collect();
            x.extend(
                v.value["unrelated"]["head"]["hash"]
                    .as_str()
                    .or(v.value["unrelated"]["head"].as_str())
                    .map(String::from),
            );
            if !x.is_empty() {
                self.extra.borrow_mut().entry(hash.to_string()).or_insert(x);
            }
        }
        self.parents
            .borrow_mut()
            .insert(hash.to_string(), ps.clone());
        Ok(ps)
    }

    /// `from` and all its ancestors following squashed/unrelated edges too, BFS (newest first).
    pub fn ancestors_full(&self, from: &str) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut queue = VecDeque::from([from.to_string()]);
        while let Some(h) = queue.pop_front() {
            if !seen.insert(h.clone()) {
                continue;
            }
            queue.extend(self.parents_of(&h)?);
            queue.extend(self.extra.borrow().get(&h).cloned().unwrap_or_default());
            out.push(h);
        }
        Ok(out)
    }

    /// The closest snap `a` and `b` share (legacy getDivergeData): by parents, else following squashed/unrelated
    /// edges as well.
    pub fn common(&self, a: &str, b: &str) -> Result<Option<String>> {
        let of_b: HashSet<String> = self.ancestors(b)?.into_iter().collect();
        if let Some(c) = self.ancestors(a)?.into_iter().find(|h| of_b.contains(h)) {
            return Ok(Some(c));
        }
        let of_b: HashSet<String> = self.ancestors_full(b)?.into_iter().collect();
        Ok(self
            .ancestors_full(a)?
            .into_iter()
            .find(|h| of_b.contains(h)))
    }

    /// `from` and all its ancestors, in BFS order (newest first).
    pub fn ancestors(&self, from: &str) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut queue = VecDeque::from([from.to_string()]);
        while let Some(h) = queue.pop_front() {
            if !seen.insert(h.clone()) {
                continue;
            }
            queue.extend(self.parents_of(&h)?);
            out.push(h);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Divergence {
    /// newest first
    pub source_only: Vec<String>,
    pub target_only: Vec<String>,
}

impl Divergence {
    pub fn is_source_ahead(&self) -> bool {
        !self.source_only.is_empty()
    }
    pub fn is_target_ahead(&self) -> bool {
        !self.target_only.is_empty()
    }
    pub fn is_diverged(&self) -> bool {
        self.is_source_ahead() && self.is_target_ahead()
    }
}

/// `getDivergeData(sourceHead, targetHead)`
pub fn diverge(
    graph: &VersionGraph,
    source: Option<&str>,
    target: Option<&str>,
) -> Result<Divergence> {
    match (source, target) {
        (None, None) => Ok(Divergence::default()),
        (Some(s), None) => Ok(Divergence {
            source_only: graph.ancestors(s)?,
            target_only: vec![],
        }),
        (None, Some(t)) => Ok(Divergence {
            source_only: vec![],
            target_only: graph.ancestors(t)?,
        }),
        (Some(s), Some(t)) if s == t => Ok(Divergence::default()),
        (Some(s), Some(t)) => {
            let mut src = graph.ancestors(s)?;
            let mut tgt = graph.ancestors(t)?;
            // no snap in common by parents: the squashed/unrelated edges may connect them - the snaps both reach
            // that way aren't on either side (legacy)
            if !src.iter().any(|h| tgt.contains(h)) {
                let full_t: HashSet<String> = graph.ancestors_full(t)?.into_iter().collect();
                let common: HashSet<String> = graph
                    .ancestors_full(s)?
                    .into_iter()
                    .filter(|h| full_t.contains(h))
                    .collect();
                if !common.is_empty() {
                    src.retain(|h| !common.contains(h));
                    tgt.retain(|h| !common.contains(h));
                }
            }
            let src_set: HashSet<&String> = src.iter().collect();
            let tgt_set: HashSet<&String> = tgt.iter().collect();
            Ok(Divergence {
                source_only: src
                    .iter()
                    .filter(|h| !tgt_set.contains(h))
                    .cloned()
                    .collect(),
                target_only: tgt
                    .iter()
                    .filter(|h| !src_set.contains(h))
                    .cloned()
                    .collect(),
            })
        }
    }
}

/// `diverge` on main for what wasn't exported. Two cases where the local scope can't tell which of the local history
/// the remote has, and all of it would look unexported (to status, export, reset, lane create):
/// - the remote head is a version of unknown ancestry: neither the VersionHistory lists it nor is its Version here (a
///   heads-only fetch that couldn't bring them). The remote has every version but those made here, so only the ones
///   the model's `state` marks local stay source-only. A deliberate leniency: legacy throws `TargetHeadNotFound`
///   there (its fetch never leaves that state), which would block status and every command reading the staged list
///   until the scope is repaired; versions made here are always marked (snap, tag, and every version a lane merge
///   brings into main), so none is hidden.
/// - a source-only version that isn't here at all (no Version object, not in the VersionHistory) and not made here:
///   a remote head merged into the local Component before its Version came (an interrupted fetch). A version made
///   here always has its Version object, so it's the remote's.
pub fn diverge_unexported(
    repo: &Repository,
    graph: &VersionGraph,
    model: &ModelComponent,
    source: Option<&str>,
    target: Option<&str>,
) -> Result<Divergence> {
    let mut d = diverge(graph, source, target)?;
    let target_unknown = target.is_some_and(|t| !graph.knows(t) && !repo.has(t));
    d.source_only
        .retain(|h| made_here(model, h) || (!target_unknown && (graph.knows(h) || repo.has(h))));
    Ok(d)
}

/// The versions besides `head` that a lane merge moving main from `main_head` to `head` brings into main unexported:
/// the lane's own snaps (their Version's `origin.lane`, or a squash or unrelated merge made on it). Main's versions
/// among them came from the remote's main (another workspace's tags or snaps the lane was forked from), exported
/// already. Legacy marks only the head local and finds the rest by divergence from the remote ref; bitx marks them
/// all, for its fallback when that ref's ancestry is unknown ([`diverge_unexported`]).
pub fn merged_into_main(
    repo: &Repository,
    id: &ComponentId,
    head: &str,
    main_head: Option<&str>,
) -> Result<Vec<String>> {
    let brought = diverge(&VersionGraph::load(repo, id)?, Some(head), main_head)?.source_only;
    Ok(brought
        .into_iter()
        .filter(|b| b != head)
        .filter(|b| {
            Version::load(repo, b).ok().flatten().is_some_and(|v| {
                !v.value["origin"]["lane"].is_null()
                    || v.value.get("squashed").is_some_and(|x| !x.is_null())
                    || v.value.get("unrelated").is_some_and(|x| !x.is_null())
            })
        })
        .collect())
}

/// Whether the model's `state` marks `hash` (by its tag, or its hash for a snap) as made in this scope.
fn made_here(model: &ModelComponent, hash: &str) -> bool {
    let state = &model.value["state"]["versions"];
    state[hash]["local"] == true
        || model
            .tag_of(hash)
            .is_some_and(|t| state[&t]["local"] == true)
}

/// Legacy's LocalHeadNotFound: the main head is a version made in this scope (so no remote can have it) and neither
/// the VersionHistory lists it nor its Version object loads - the local scope lost it. A head fetched from a remote
/// without its Version (a heads-only fetch) is fine.
pub fn ensure_local_head(
    repo: &Repository,
    graph: &VersionGraph,
    model: &ModelComponent,
    id: &ComponentId,
) -> Result<()> {
    let Some(head) = model.head() else {
        return Ok(());
    };
    if graph.knows(&head) || repo.has(&head) || !made_here(model, &head) {
        return Ok(());
    }
    anyhow::bail!(
        "error: the local head of \"{id}\" is {head}, which is missing from the VersionHistory object and its Version object cannot be loaded locally.\nthis can happen when a previous import/fetch was interrupted or when the local scope is out of sync.\ntry running \"{BIT} import {id} --objects\"."
    )
}

/// Versions the model's `state` marks as made in this scope (snapped / tagged / merged, not exported yet).
fn has_local_versions(model: &ModelComponent) -> bool {
    model.value["state"]["versions"]
        .as_object()
        .is_some_and(|m| m.values().any(|s| s["local"] == true))
}
