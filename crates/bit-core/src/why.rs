//! `bitx why <package>`: every installed version of a package, who brings it in (components and the
//! chain of packages between them), whether it's the workspace's one peer version, and its conflicts.
//! Reads the graph `bitx install` saved (no planning, instant).

use crate::program::BIT;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::install::{parse_node_id, GRAPH_FILE};
use crate::workspace::Workspace;

#[derive(Debug)]
pub struct VersionUse {
    pub version: String,
    /// node ids of this version (several when peers differ)
    pub ids: Vec<String>,
    pub at_root: bool,
    /// packages that depend on it directly
    pub dependents: usize,
    /// component → shortest chain of packages from the component to this version (excluding both ends)
    pub components: Vec<(String, Vec<String>)>,
}

#[derive(Debug)]
pub struct Why {
    pub name: String,
    pub versions: Vec<VersionUse>,
    /// the workspace's one version when it's a peer (or @types)
    pub peer: Option<String>,
    /// (who, range) the workspace version doesn't satisfy
    pub conflicts: Vec<(String, String)>,
}

pub fn why(ws: &Workspace, name: &str) -> Result<Why> {
    let path = ws.root.join("node_modules").join(GRAPH_FILE);
    let graph: Value = serde_json::from_slice(
        &std::fs::read(&path).map_err(|_| anyhow!("no installed graph yet: run {BIT} install"))?,
    )?;
    let nodes = graph["nodes"].as_object().cloned().unwrap_or_default();
    let base_name =
        |id: &str| parse_node_id(crate::install::peers::split_node_id(id).0).map(|(n, v)| (n, v));
    // reverse edges and component importers
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, deps) in &nodes {
        for d in deps
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
        {
            parents.entry(d).or_default().push(id.as_str());
        }
    }
    let mut users: HashMap<String, Vec<String>> = HashMap::new();
    for (comp, direct) in graph["importers"].as_object().into_iter().flatten() {
        for d in direct
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
        {
            users.entry(d.to_string()).or_default().push(comp.clone());
        }
    }
    let root = graph["roots"][name].as_str().map(String::from);

    let mut by_version: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in nodes.keys() {
        if let Some((n, v)) = base_name(id) {
            if n == name {
                by_version.entry(v).or_default().push(id.clone());
            }
        }
    }
    let mut versions = Vec::new();
    for (version, ids) in by_version {
        let dependents: HashSet<&str> = ids
            .iter()
            .flat_map(|id| parents.get(id.as_str()).into_iter().flatten().copied())
            .collect();
        // breadth-first up the graph: the first time a component imports a node on the way, its chain is shortest
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<(String, Vec<String>)> =
            ids.iter().map(|id| (id.clone(), vec![])).collect();
        while let Some((node, chain)) = queue.pop_front() {
            if !seen.insert(node.clone()) {
                continue;
            }
            for comp in users.get(&node).into_iter().flatten() {
                found.entry(comp.clone()).or_insert_with(|| chain.clone());
            }
            for p in parents.get(node.as_str()).into_iter().flatten() {
                let mut c = vec![p.to_string()];
                c.extend(chain.iter().cloned());
                queue.push_back((p.to_string(), c));
            }
        }
        let mut components: Vec<(String, Vec<String>)> = found.into_iter().collect();
        components.sort_by(|a, b| a.1.len().cmp(&b.1.len()).then(a.0.cmp(&b.0)));
        let at_root = root.as_ref().is_some_and(|r| ids.contains(r));
        versions.push(VersionUse {
            version,
            ids,
            at_root,
            dependents: dependents.len(),
            components,
        });
    }
    let peer = graph["peers"][name].as_str().map(String::from);
    let conflicts = graph["peerConflicts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["name"] == name)
        .flat_map(|c| {
            c["unsatisfied"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|u| Some((u[0].as_str()?.to_string(), u[1].as_str()?.to_string())))
        })
        .collect();
    Ok(Why {
        name: name.to_string(),
        versions,
        peer,
        conflicts,
    })
}
