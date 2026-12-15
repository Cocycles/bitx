//! `bit dependents <id>` (legacy scopes/dependencies/dependencies/dependents.ts): the components that depend on a
//! component, directly or not, from two graphs:
//! - the scope graph (`DependencyGraph.loadLatest`): every tagged version of every component in the local scope, by
//!   the dependencies it recorded;
//! - the workspace graph: every component's latest version in the local scope (a workspace component's current
//!   dependencies instead, as it may be modified), plus every workspace component.
//!
//! Each dependent comes with its depth, the immediate dependency on a shortest path and the edge's type.

use std::collections::{HashMap, VecDeque};

use anyhow::{bail, Result};

use crate::comp_graph::{version_deps, workspace_deps};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::semver::Semver;
use crate::workspace::Workspace;

/// One dependent (legacy `DependenciesInfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct DependentInfo {
    /// `scope/name@version`
    pub id: String,
    pub depth: usize,
    /// the dependency it reaches the component through (the component itself at depth 1)
    pub parent: String,
    /// the edge type: `prod`, `dev`, `peer` or `ext`
    pub kind: &'static str,
}

pub struct DependentsReport {
    /// the component, with the version it was looked up at
    pub id: String,
    pub scope_dependents: Vec<DependentInfo>,
    pub workspace_dependents: Vec<DependentInfo>,
}

/// A directed graph of `scope/name[@version]` ids; an edge goes from a dependent to its dependency. Setting an edge
/// twice keeps the last type, like graphlib.
#[derive(Default)]
struct Graph {
    /// node → its index in insertion order (legacy reports same-depth dependents in that order)
    nodes: HashMap<String, usize>,
    order: Vec<String>,
    /// dependency → [(dependent, type)]
    in_edges: HashMap<String, Vec<(String, &'static str)>>,
}

impl Graph {
    fn node(&mut self, id: &str) {
        if !self.nodes.contains_key(id) {
            self.nodes.insert(id.to_string(), self.order.len());
            self.order.push(id.to_string());
        }
    }

    fn edge(&mut self, from: &str, to: &str, kind: &'static str) {
        self.node(from);
        self.node(to);
        let list = self.in_edges.entry(to.to_string()).or_default();
        match list.iter_mut().find(|(d, _)| d == from) {
            Some(e) => e.1 = kind,
            None => list.push((from.to_string(), kind)),
        }
    }

    /// The node an id is looked up at: as given when it has a version, else its highest version in the graph.
    fn resolve(&self, id: &str) -> Result<String> {
        if id.contains('@') {
            return Ok(id.to_string());
        }
        let prefix = format!("{id}@");
        let versions: Vec<&str> = self
            .order
            .iter()
            .filter_map(|n| n.strip_prefix(&prefix))
            .collect();
        let latest = versions
            .iter()
            .filter_map(|v| Semver::parse(v).map(|s| (s, *v)))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, v)| v)
            .or(versions.first().copied());
        match latest {
            Some(v) => Ok(format!("{id}@{v}")),
            None => bail!("failed finding {id} in the graph"),
        }
    }

    /// Every node that reaches `id`, breadth-first over the incoming edges: depth, the node it was reached from and
    /// the edge's type, by depth (then by insertion order).
    fn dependents_of(&self, id: &str) -> Vec<DependentInfo> {
        let mut out: Vec<DependentInfo> = Vec::new();
        let mut seen: HashMap<&str, ()> = HashMap::from([(id, ())]);
        let mut queue: VecDeque<(&str, usize)> = VecDeque::from([(id, 0)]);
        while let Some((node, depth)) = queue.pop_front() {
            for (dependent, kind) in self.in_edges.get(node).into_iter().flatten() {
                if seen.insert(dependent.as_str(), ()).is_none() {
                    out.push(DependentInfo {
                        id: dependent.clone(),
                        depth: depth + 1,
                        parent: node.to_string(),
                        kind,
                    });
                    queue.push_back((dependent.as_str(), depth + 1));
                }
            }
        }
        out.sort_by_key(|d| {
            (
                d.depth,
                self.nodes.get(&d.id).copied().unwrap_or(usize::MAX),
            )
        });
        out
    }
}

fn with_version(id: &ComponentId, v: &str) -> String {
    if v.is_empty() {
        id.to_string()
    } else {
        format!("{id}@{v}")
    }
}

/// The local scope's components (index.json), each with its model.
fn scope_components(repo: &Repository) -> Result<Vec<ModelComponent>> {
    let mut out = Vec::new();
    for item in repo
        .read_index()?
        .components
        .iter()
        .filter(|c| !c.is_symlink)
    {
        let id = ComponentId::new(item.scope.clone().unwrap_or_default(), item.name.clone());
        if let Some(m) = ModelComponent::load(repo, &id)? {
            out.push(m);
        }
    }
    Ok(out)
}

/// A version's direct dependencies as edges from `from`.
fn add_version_edges(g: &mut Graph, from: &str, v: &Version) {
    g.node(from);
    for (to, kind) in version_deps(v) {
        g.edge(from, &to, kind);
    }
}

/// `bit dependents <id>`.
pub fn dependents(ws: &Workspace, pattern: &str) -> Result<DependentsReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let remote = crate::remote::Remote::new();
    let bitmap = ws.bitmap()?;
    let entry = crate::show::find_entry(ws, &bitmap.entries, pattern);
    if let Some(e) = entry {
        // legacy: a component that was never exported (no scope in .bitmap) has nothing in the scope
        if e.scope().is_empty() {
            bail!("{pattern} is a new component, there is no data about it in the scope");
        }
    }
    let wanted = match entry {
        Some(e) => e.id_with_version(),
        None => {
            let (id, v) = ComponentId::parse(pattern);
            with_version(&id, v.as_deref().unwrap_or_default())
        }
    };
    let models = scope_components(&repo)?;

    // the scope graph: every tag of every component
    let mut scope_graph = Graph::default();
    for m in &models {
        for (tag, hash) in m.tags().into_iter().chain(m.orphaned_tags()) {
            if let Some(v) = Version::load(&repo, &hash)? {
                add_version_edges(&mut scope_graph, &with_version(&m.id(), &tag), &v);
            }
        }
    }

    // the workspace graph: each component's latest version, a workspace component by its current dependencies
    let status = crate::status::status(ws)?;
    let ws_ids: HashMap<ComponentId, String> = bitmap
        .entries
        .iter()
        .map(|e| (e.id(), e.version().to_string()))
        .collect();
    let mut ws_graph = Graph::default();
    let add_workspace_component =
        |g: &mut Graph, st: &crate::status::ComponentStatus, ver: &str| -> Result<()> {
            let from = with_version(&st.id, ver);
            g.node(&from);
            for (cid, v, kind) in workspace_deps(&repo, &remote, st, &ws_ids, ver)? {
                g.edge(&from, &with_version(&cid, &v), kind);
            }
            Ok(())
        };
    for m in &models {
        let id = m.id();
        let Some(head) = m.head() else { continue };
        let latest = m.display_version(&head);
        // only tagged heads (legacy iterates the tags and keeps the one equal to the head)
        if m.tag_of(&head).is_none() {
            continue;
        }
        match status
            .components
            .iter()
            .find(|s| s.id == id && ws_ids.get(&id).map(String::as_str) == Some(latest.as_str()))
        {
            Some(st) => add_workspace_component(&mut ws_graph, st, &latest)?,
            None => {
                if let Some(v) = Version::load(&repo, &head)? {
                    add_version_edges(&mut ws_graph, &with_version(&id, &latest), &v);
                }
            }
        }
    }
    for st in &status.components {
        let Some(ver) = ws_ids.get(&st.id) else {
            continue;
        };
        add_workspace_component(&mut ws_graph, st, ver)?;
    }

    let scope_id = scope_graph.resolve(&wanted)?;
    let scope_dependents = scope_graph.dependents_of(&scope_id);
    let ws_id = ws_graph.resolve(&wanted)?;
    let workspace_dependents = ws_graph.dependents_of(&ws_id);
    Ok(DependentsReport {
        id: ws_id,
        scope_dependents,
        workspace_dependents,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &str, &'static str)]) -> Graph {
        let mut g = Graph::default();
        for (a, b, k) in edges {
            g.edge(a, b, k);
        }
        g
    }

    #[test]
    fn dependents_are_found_through_incoming_edges_by_depth() {
        let g = graph(&[
            ("s/a@1", "s/b@1", "prod"),
            ("s/b@1", "s/c@1", "dev"),
            ("s/d@1", "s/c@1", "prod"),
        ]);
        let d = g.dependents_of("s/c@1");
        let rows: Vec<(&str, usize, &str, &str)> = d
            .iter()
            .map(|d| (d.id.as_str(), d.depth, d.parent.as_str(), d.kind))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("s/b@1", 1, "s/c@1", "dev"),
                ("s/d@1", 1, "s/c@1", "prod"),
                ("s/a@1", 2, "s/b@1", "prod")
            ]
        );
    }

    #[test]
    fn an_edge_set_twice_keeps_the_last_type() {
        let g = graph(&[("s/a@1", "s/b@1", "dev"), ("s/a@1", "s/b@1", "ext")]);
        assert_eq!(g.dependents_of("s/b@1")[0].kind, "ext");
    }

    #[test]
    fn an_id_without_a_version_resolves_to_its_highest_version() {
        let g = graph(&[
            ("s/a@1.0.0", "s/b@0.0.2", "prod"),
            ("s/a@0.0.9", "s/b@0.0.10", "prod"),
        ]);
        assert_eq!(g.resolve("s/b").unwrap(), "s/b@0.0.10");
        assert_eq!(g.resolve("s/b@0.0.2").unwrap(), "s/b@0.0.2");
        assert_eq!(
            g.resolve("s/x").unwrap_err().to_string(),
            "failed finding s/x in the graph"
        );
    }
}
