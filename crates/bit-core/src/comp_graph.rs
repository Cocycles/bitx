//! A component's component-dependency graph (legacy GraphIdsFromFsBuilder + ComponentIdGraph.getDependenciesInfo),
//! for `bitx deps get`: workspace components by their current dependencies (what the files import now), the rest by
//! the flattened edges their snap recorded. Edge types: `prod`, `dev`, `peer`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

pub struct DepInfo {
    /// `scope/name@version`
    pub id: String,
    pub depth: usize,
    /// the immediate dependent on the shortest path
    pub parent: String,
    pub kind: String,
}

pub struct DepsGraph {
    pub root: String,
    /// every component in the graph, `scope/name[@version]`
    pub nodes: BTreeSet<String>,
    /// source → [(target, type)], insertion order
    pub edges: BTreeMap<String, Vec<(String, String)>>,
}

fn node_str(n: &Value) -> Option<String> {
    if let Some(s) = n.as_str() {
        return Some(s.to_string());
    }
    let (scope, name) = (n["scope"].as_str().unwrap_or_default(), n["name"].as_str()?);
    let id = if scope.is_empty() { name.to_string() } else { format!("{scope}/{name}") };
    Some(match n["version"].as_str() {
        Some(v) => format!("{id}@{v}"),
        None => id,
    })
}

/// A snapped Version's flattened edges (`flattenedEdgesRef`, else inline `flattenedEdges`).
/// The object is fetched from the component's scope when it isn't local (like legacy's import of the graph).
pub(crate) fn flattened_edges(repo: &Repository, remote: &crate::remote::Remote, id: &ComponentId, v: &Version) -> Result<Vec<(String, String, String)>> {
    let raw: Value = match v.value["flattenedEdgesRef"].as_str() {
        Some(r) => {
            if !repo.has(r) && !id.scope.is_empty() {
                let _ = crate::import::fetch_objects_into(repo, remote, &id.scope, None, &[r.to_string()]);
            }
            match repo.load(r)? {
                Some(o) => serde_json::from_slice(&o.body)?,
                None => return Ok(vec![]),
            }
        }
        None => v.value.get("flattenedEdges").cloned().unwrap_or(Value::Null),
    };
    Ok(raw
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| match e {
            Value::Array(a) if a.len() == 3 => Some((node_str(&a[0])?, node_str(&a[1])?, a[2].as_str()?.to_string())),
            _ => Some((node_str(&e["source"])?, node_str(&e["target"])?, e["type"].as_str()?.to_string())),
        })
        .collect())
}

/// Components' objects for the graph, fetched in batches: their Component objects (when not local), the
/// versions' objects, and the versions' flattened edges.
pub(crate) fn prefetch(repo: &Repository, remote: &crate::remote::Remote, batch: &[(ComponentId, String)]) {
    // (a local Component without the version: an older copy, fetched again)
    let missing_models: Vec<ComponentId> = batch.iter().filter(|(i, v)| ModelComponent::load(repo, i).ok().flatten().and_then(|m| m.resolve(v)).is_none()).map(|(i, _)| i.clone()).collect();
    if !missing_models.is_empty() {
        fetch_models(repo, remote, &missing_models);
    }
    let hashes: Vec<(ComponentId, String)> = batch
        .iter()
        .filter_map(|(i, v)| ModelComponent::load(repo, i).ok().flatten().and_then(|m| m.resolve(v)).map(|h| (i.clone(), h)))
        .filter(|(_, h)| !repo.has(h))
        .collect();
    if !hashes.is_empty() {
        let _ = crate::checkout::prefetch_versions(repo, remote, &hashes);
    }
    let mut refs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (i, v) in batch {
        let Some(h) = ModelComponent::load(repo, i).ok().flatten().and_then(|m| m.resolve(v)) else { continue };
        if let Some(r) = Version::load(repo, &h).ok().flatten().and_then(|ver| ver.value["flattenedEdgesRef"].as_str().map(String::from)) {
            if !repo.has(&r) {
                refs.entry(i.scope.clone()).or_default().push(r);
            }
        }
    }
    // the scopes at once: one after another, an organization's 30 scopes took ~20s
    use rayon::prelude::*;
    let refs: Vec<(String, Vec<String>)> = refs.into_iter().collect();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(refs.len().clamp(1, 12)).build();
    let fetch = || refs.par_iter().for_each(|(scope, rs)| {
        let _ = crate::import::fetch_objects_into(repo, remote, scope, None, rs);
    });
    match pool {
        Ok(p) => p.install(fetch),
        Err(_) => fetch(),
    }
}

/// Components' Component objects from their scopes: as import fetches main's heads (which records them in the
/// scope's index and remote refs), or in read-only mode only the objects, into its temporary store.
fn fetch_models(repo: &Repository, remote: &crate::remote::Remote, ids: &[ComponentId]) {
    if !crate::read_only::on() {
        let _ = crate::import::fetch_main_heads(repo, remote, ids);
        return;
    }
    let mut by_scope: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for id in ids.iter().filter(|i| !i.scope.is_empty()) {
        by_scope.entry(id.scope.as_str()).or_default().push(id.object_hash());
    }
    for (scope, hashes) in by_scope {
        let _ = crate::import::fetch_objects_into(repo, remote, scope, None, &hashes);
    }
}

/// A component's Version at `version` (empty: its head), imported first when it isn't local, like legacy: the
/// Component too when the local one doesn't have the version (an older copy).
fn load_version(repo: &Repository, remote: &crate::remote::Remote, id: &ComponentId, version: &str) -> Result<Option<Version>> {
    let fetch = !id.scope.is_empty();
    if ModelComponent::load(repo, id)?.and_then(|m| m.resolve(version)).is_none() && fetch {
        fetch_models(repo, remote, std::slice::from_ref(id));
    }
    let Some(m) = ModelComponent::load(repo, id)? else { return Ok(None) };
    let Some(h) = m.resolve(version) else { return Ok(None) };
    if Version::load(repo, &h)?.is_none() && fetch {
        let _ = crate::checkout::fetch_version(repo, remote, id, &h);
    }
    Version::load(repo, &h)
}

/// A snapped Version's direct component dependencies as `(scope/name@version, type)`, in legacy's
/// `depsIdsGroupedByType` order: runtime (`prod`), `dev`, `peer`, then the component extensions (`ext`).
pub(crate) fn version_deps(v: &Version) -> Vec<(String, &'static str)> {
    let mut direct: Vec<(String, &'static str)> = Vec::new();
    for (field, kind) in [("dependencies", "prod"), ("devDependencies", "dev"), ("peerDependencies", "peer")] {
        for d in v.value[field].as_array().into_iter().flatten() {
            if let Some(t) = node_str(&d["id"]) {
                direct.push((t, kind));
            }
        }
    }
    for e in v.value["extensions"].as_array().into_iter().flatten() {
        let x = &e["extensionId"];
        if x["name"].is_string() && x["version"].is_string() {
            if let Some(t) = node_str(x) {
                direct.push((t, "ext"));
            }
        }
    }
    direct
}

/// A workspace component's current component dependencies (what its files import now, a workspace dependency at
/// its workspace version) and its extension dependencies (`ext`: a non-core env, and the component aspects its last
/// snap configured), as `(id, version, type)`.
pub(crate) fn workspace_deps(repo: &Repository, remote: &crate::remote::Remote, st: &crate::status::ComponentStatus, ws_ids: &HashMap<ComponentId, String>, ver: &str) -> Result<Vec<(ComponentId, String, &'static str)>> {
    let mut out: Vec<(ComponentId, String, &'static str)> = Vec::new();
    for c in &st.issues.ordered.components {
        let kind = if c.peer_range.is_some() { "peer" } else if c.dev { "dev" } else { "prod" };
        let v = ws_ids.get(&c.id).cloned().unwrap_or_else(|| c.version.clone());
        out.push((c.id.clone(), v, kind));
    }
    // a crate's, a Python project's, a Java module's: from its manifest
    for (d, dev) in &st.manifest_deps {
        if !out.iter().any(|(i, _, _)| i == d) {
            out.push((d.clone(), ws_ids.get(d).cloned().unwrap_or_default(), if *dev { "dev" } else { "prod" }));
        }
    }
    let mut exts: Vec<(ComponentId, String)> = Vec::new();
    if let Some(env) = &st.issues.env {
        // (a workspace env is at its .bitmap version: none while it's new)
        match ComponentId::parse_scoped(env) {
            (cid, _) if ws_ids.contains_key(&cid) => exts.push((cid, String::new())),
            (cid, Some(v)) if !crate::deps::core_aspects::is_core_env(env) => exts.push((cid, v)),
            _ => {}
        }
    }
    if !ver.is_empty() {
        if let Some(v) = load_version(repo, remote, &st.id, ver)? {
            for e in v.value["extensions"].as_array().into_iter().flatten() {
                let x = &e["extensionId"];
                if let (Some(name), Some(ev)) = (x["name"].as_str(), x["version"].as_str()) {
                    let cid = ComponentId::new(x["scope"].as_str().unwrap_or_default(), name);
                    if cid != st.id && !exts.iter().any(|(i, _)| *i == cid) {
                        exts.push((cid, ev.to_string()));
                    }
                }
            }
        }
    }
    for (cid, v) in exts {
        let v = ws_ids.get(&cid).cloned().unwrap_or(v);
        out.push((cid, v, "ext"));
    }
    Ok(out)
}

impl DepsGraph {
    fn add(&mut self, s: &str, t: &str, kind: &str) {
        self.nodes.insert(s.to_string());
        self.nodes.insert(t.to_string());
        let list = self.edges.entry(s.to_string()).or_default();
        if !list.iter().any(|(x, _)| x == t) {
            list.push((t.to_string(), kind.to_string()));
        }
    }

    /// `pattern`'s graph. `from_scope`: the root's snapped graph only.
    pub fn build(ws: &Workspace, remote: &crate::remote::Remote, pattern: &str, from_scope: bool) -> Result<Self> {
        let repo = Repository::open(&ws.scope_path)?;
        let bitmap = ws.bitmap()?;
        let entry = crate::show::find_entry(ws, &bitmap.entries, pattern)
            .or_else(|| bitmap.entries.iter().find(|e| crate::models::matches_pattern(&e.id(), pattern)))
            .ok_or_else(|| anyhow!("no workspace component matches \"{pattern}\""))?;
        let id_ver = |id: &ComponentId, v: &str| if v.is_empty() { id.to_string() } else { format!("{id}@{v}") };
        let root_id = entry.id();
        let mut g = DepsGraph { root: id_ver(&root_id, entry.version()), nodes: BTreeSet::new(), edges: BTreeMap::new() };
        if from_scope {
            let v = load_version(&repo, remote, &root_id, entry.version())?.ok_or_else(|| anyhow!("{} has no snap to read its graph from (drop --scope)", g.root))?;
            for (s, t, k) in flattened_edges(&repo, remote, &root_id, &v)? {
                g.add(&s, &t, &k);
            }
            return Ok(g);
        }
        g.walk(ws, &repo, remote, vec![(root_id, entry.version().to_string())], false)?;
        Ok(g)
    }

    /// The graph of every workspace component (legacy `getGraphIds()` with no ids): their current dependencies,
    /// and what those depend on. `root` is empty.
    pub fn build_workspace(ws: &Workspace, remote: &crate::remote::Remote) -> Result<Self> {
        Self::workspace_graph(ws, remote, false)
    }

    /// The workspace components and their current dependencies, without walking what's outside the workspace
    /// (fetching and reading the graphs those snaps recorded): the edges to outside components are kept, their
    /// own edges aren't. For the views of the workspace components only (`bitx graph` without
    /// `--include-dependencies`).
    pub fn build_workspace_local(ws: &Workspace, remote: &crate::remote::Remote) -> Result<Self> {
        Self::workspace_graph(ws, remote, true)
    }

    fn workspace_graph(ws: &Workspace, remote: &crate::remote::Remote, local_only: bool) -> Result<Self> {
        let repo = Repository::open(&ws.scope_path)?;
        let seeds: Vec<(ComponentId, String)> = ws.bitmap()?.entries.iter().map(|e| (e.id(), e.version().to_string())).collect();
        let mut g = DepsGraph { root: String::new(), nodes: BTreeSet::new(), edges: BTreeMap::new() };
        g.walk(ws, &repo, remote, seeds, local_only)?;
        Ok(g)
    }

    /// Breadth-first from `seeds`: workspace components by their current dependencies (those outside the workspace
    /// that the component's own snap recorded, with what they depend on, from that graph), the rest by the graph
    /// their snap recorded (or, without one, their direct dependencies). Every visited component is a node. `local_only`:
    /// components outside the workspace aren't walked.
    fn walk(&mut self, ws: &Workspace, repo: &Repository, remote: &crate::remote::Remote, seeds: Vec<(ComponentId, String)>, local_only: bool) -> Result<()> {
        let g = self;
        let status = crate::status::status(ws)?;
        let bitmap = ws.bitmap()?;
        let id_ver = |id: &ComponentId, v: &str| if v.is_empty() { id.to_string() } else { format!("{id}@{v}") };
        let ws_ids: HashMap<ComponentId, String> = bitmap.entries.iter().map(|e| (e.id(), e.version().to_string())).collect();
        let ws_keys: HashSet<String> = ws_ids.iter().map(|(i, v)| id_ver(i, v)).collect();
        let mut queue: VecDeque<(ComponentId, String)> = VecDeque::from(seeds);
        let mut done: HashSet<String> = HashSet::new();
        let mut prefetched: HashSet<String> = HashSet::new();
        while let Some((id, ver)) = queue.pop_front() {
            let key = id_ver(&id, &ver);
            if !done.insert(key.clone()) || local_only && !ws_ids.contains_key(&id) {
                continue;
            }
            // the queued components outside the workspace: their objects fetched together, not one by one
            if !ws_ids.contains_key(&id) && !prefetched.contains(&key) {
                let batch: Vec<(ComponentId, String)> = std::iter::once((id.clone(), ver.clone()))
                    .chain(queue.iter().cloned())
                    .filter(|(i, v)| !ws_ids.contains_key(i) && !i.scope.is_empty() && !done.contains(&id_ver(i, v)) || (i == &id && v == &ver))
                    .filter(|(i, v)| prefetched.insert(id_ver(i, v)))
                    .collect();
                prefetch(repo, remote, &batch);
            }
            if ws_ids.contains_key(&id) {
                let Some(st) = status.components.iter().find(|s| s.id == id) else { continue };
                g.nodes.insert(key.clone());
                let deps = workspace_deps(repo, remote, st, &ws_ids, &ver)?;
                // legacy processCompFromWorkspaceWithGraph: a dependency outside the workspace that the graph its last
                // snap recorded has is taken from there with what it depends on (the edges from workspace components
                // left out: their current dependencies count); the others are walked
                let saved = match (ver.is_empty(), local_only) {
                    (false, false) => load_version(repo, remote, &id, &ver)?.map(|v| flattened_edges(repo, remote, &id, &v)).transpose()?.unwrap_or_default(),
                    _ => Vec::new(),
                };
                let in_saved: HashSet<&str> = saved.iter().flat_map(|(s, t, _)| [s.as_str(), t.as_str()]).collect();
                let from_saved: Vec<String> = deps.iter().map(|(cid, v, _)| id_ver(cid, v)).filter(|d| in_saved.contains(d.as_str()) && !ws_keys.contains(d) && !done.contains(d)).collect();
                if !from_saved.is_empty() {
                    let mut out: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
                    for (s, t, k) in &saved {
                        out.entry(s.as_str()).or_default().push((t.as_str(), k.as_str()));
                    }
                    let mut reached: HashSet<&str> = from_saved.iter().map(String::as_str).collect();
                    let mut todo: VecDeque<&str> = from_saved.iter().map(String::as_str).collect();
                    while let Some(n) = todo.pop_front() {
                        for (t, k) in out.get(n).into_iter().flatten() {
                            g.add(n, t, k);
                            // a workspace component reached is walked by its current dependencies, not its recorded
                            // ones (legacy drops its edges from the saved graph before taking the successors)
                            if reached.insert(t) && !ws_keys.contains(*t) {
                                todo.push_back(t);
                            }
                        }
                    }
                    g.nodes.extend(reached.iter().map(|n| n.to_string()));
                    done.extend(from_saved.iter().cloned());
                }
                for (cid, v, kind) in deps {
                    let dep = id_ver(&cid, &v);
                    g.add(&key, &dep, kind);
                    if !from_saved.contains(&dep) {
                        queue.push_back((cid, v));
                    }
                }
            } else if let Some(v) = load_version(repo, remote, &id, &ver)? {
                g.nodes.insert(key.clone());
                // outside the workspace: the graph its snap recorded
                let edges = flattened_edges(repo, remote, &id, &v)?;
                for (s, t, k) in &edges {
                    g.add(s, t, k);
                }
                // legacy uses a recorded graph only when it has edges
                if edges.is_empty() {
                    // no recorded graph (an old snap): its direct dependencies, recursively
                    for (t, kind) in version_deps(&v) {
                        let (cid, cv) = ComponentId::parse(&t);
                        g.add(&key, &t, kind);
                        queue.push_back((cid, cv.unwrap_or_default()));
                    }
                }
            }
        }
        Ok(())
    }

    /// Every dependency reachable from the root: depth and immediate dependent on a shortest path, by depth.
    pub fn dependencies_info(&self) -> Vec<DepInfo> {
        let mut out: Vec<DepInfo> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::from([self.root.as_str()]);
        let mut queue: VecDeque<(&str, usize)> = VecDeque::from([(self.root.as_str(), 0)]);
        while let Some((node, depth)) = queue.pop_front() {
            for (t, k) in self.edges.get(node).into_iter().flatten() {
                if seen.insert(t.as_str()) {
                    out.push(DepInfo { id: t.clone(), depth: depth + 1, parent: node.to_string(), kind: k.clone() });
                    queue.push_back((t.as_str(), depth + 1));
                }
            }
        }
        out
    }
}
