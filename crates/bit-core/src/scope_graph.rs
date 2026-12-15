//! `bitx graph <org.scope>` and `bitx graph <org>`: a remote scope's components and the dependencies between them
//! (and the other scopes they use), or an org's scopes and the dependencies between those - read only. Each
//! component's head Version on main is fetched into a temporary object store, removed afterwards: nothing is
//! written to a remote, to the workspace, or to its local scope.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};

use crate::models::{ComponentId, ModelComponent, Version};
use crate::remote::Remote;
use crate::repo::Repository;

/// A remote graph: a scope's components, or an org's scopes.
#[derive(Debug, Default)]
pub struct RemoteGraph {
    /// the scope's or the org's name
    pub name: String,
    /// node → what to say about it: a component (`scope/name`) → its head's version; a scope → its component count
    pub nodes: BTreeMap<String, String>,
    /// (source, target, type) between nodes, one per pair (an org's: `prod` when any component edge is, else the
    /// first type seen)
    pub edges: Vec<(String, String, String)>,
    /// (source, target, type) from a node to what it uses outside the graph: a component (`scope/name`) of another
    /// scope for a scope, a scope outside the org for an org
    pub outside_edges: Vec<(String, String, String)>,
    /// an org's scopes that couldn't be read, and why
    pub failed: Vec<(String, String)>,
}

/// A temporary object store, removed when dropped.
struct TempStore(std::path::PathBuf);

impl TempStore {
    fn new() -> Result<(Self, Repository)> {
        let dir = std::env::temp_dir().join(format!(
            "bitx-graph-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(dir.join("objects"))?;
        let repo = Repository::open(&dir)?;
        Ok((Self(dir), repo))
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One component of a scope at its head on main: its version (the tag, else the snap's short hash) and its direct
/// dependencies, without versions (`prod`, `dev`, `peer`, `ext`: an env or aspect).
struct Head {
    id: ComponentId,
    version: String,
    deps: Vec<(ComponentId, &'static str)>,
}

/// The scope's components at their heads on main, fetched into `repo` (the Component objects, then the head
/// Versions, one batch each).
fn read_scope(repo: &Repository, remote: &Remote, scope: &str) -> Result<Vec<Head>> {
    let ids: Vec<ComponentId> = remote
        .list(scope, None)
        .with_context(|| format!("listing {scope}"))?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    crate::import::fetch_main_heads(repo, remote, &ids)?;
    let mut heads = Vec::new();
    for id in ids {
        let Some(m) = ModelComponent::load(repo, &id)? else {
            continue;
        };
        let Some(hash) = m.head() else { continue };
        heads.push((id, m, hash));
    }
    let missing: Vec<String> = heads
        .iter()
        .filter(|(_, _, h)| !repo.has(h))
        .map(|(_, _, h)| h.clone())
        .collect();
    if !missing.is_empty() {
        crate::import::fetch_objects_into(repo, remote, scope, None, &missing)?;
    }
    let mut out = Vec::new();
    for (id, m, hash) in heads {
        let Some(v) = Version::load(repo, &hash)? else {
            continue;
        };
        let mut deps: Vec<(ComponentId, &'static str)> = Vec::new();
        for (t, kind) in crate::comp_graph::version_deps(&v) {
            let (dep, _) = ComponentId::parse(&t);
            if dep != id && !dep.scope.is_empty() && !deps.iter().any(|(d, _)| *d == dep) {
                deps.push((dep, kind));
            }
        }
        let version = m
            .tag_of(&hash)
            .unwrap_or_else(|| hash[..hash.len().min(9)].to_string());
        out.push(Head { id, version, deps });
    }
    out.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
    Ok(out)
}

/// `scope`'s components and the dependencies between them; what they use in other scopes in `outside_edges`.
pub fn scope_graph(remote: &Remote, scope: &str) -> Result<RemoteGraph> {
    let (_store, repo) = TempStore::new()?;
    let heads = read_scope(&repo, remote, scope)?;
    let mut g = RemoteGraph {
        name: scope.to_string(),
        ..Default::default()
    };
    for h in &heads {
        g.nodes.insert(h.id.to_string(), h.version.clone());
    }
    for h in &heads {
        let source = h.id.to_string();
        for (dep, kind) in &h.deps {
            let target = dep.to_string();
            if g.nodes.contains_key(&target) {
                g.edges.push((source.clone(), target, kind.to_string()));
            } else {
                g.outside_edges
                    .push((source.clone(), target, kind.to_string()));
            }
        }
    }
    Ok(g)
}

/// The org's scopes, as bit.cloud lists them (an owner's scopes).
fn org_scopes(org: &str) -> Result<Vec<String>> {
    let api = crate::remote::GlobalConfig::load().symphony_url();
    if crate::remote::bit_cloud_off() && !crate::ripple::is_loopback(&api) {
        bail!("bit.cloud is off (BITX_BIT_CLOUD=off), and an org's scopes are listed there");
    }
    let mut scopes = crate::import::owner_scopes(org)
        .with_context(|| format!("listing the scopes of org \"{org}\""))?;
    scopes.sort();
    scopes.dedup();
    Ok(scopes)
}

/// `org`'s scopes and the dependencies between them (a scope depends on another when one of its components uses one
/// of the other's); the scopes outside the org they use in `outside_edges`. A scope that can't be read is left out, in
/// `failed`.
pub fn org_graph(remote: &Remote, org: &str) -> Result<RemoteGraph> {
    let scopes = org_scopes(org)?;
    if scopes.is_empty() {
        bail!("bit.cloud has no org \"{org}\" (or none of its scopes is visible to you)");
    }
    let (_store, repo) = TempStore::new()?;
    let mut g = RemoteGraph {
        name: org.to_string(),
        ..Default::default()
    };
    let (mut edges, mut outside): (
        BTreeMap<(String, String), String>,
        BTreeMap<(String, String), String>,
    ) = Default::default();
    let mut read: Vec<(String, Vec<Head>)> = Vec::new();
    for scope in &scopes {
        match read_scope(&repo, remote, scope) {
            Ok(heads) => {
                g.nodes.insert(
                    scope.clone(),
                    format!(
                        "{} component{}",
                        heads.len(),
                        if heads.len() == 1 { "" } else { "s" }
                    ),
                );
                read.push((scope.clone(), heads));
            }
            Err(e) => g.failed.push((
                scope.clone(),
                format!("{e:#}")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            )),
        }
    }
    for (scope, heads) in &read {
        for h in heads {
            for (dep, kind) in &h.deps {
                if dep.scope == *scope {
                    continue;
                }
                // (a scope of the org that failed to read is neither a node nor outside it)
                let into = if g.nodes.contains_key(&dep.scope) {
                    &mut edges
                } else if !scopes.contains(&dep.scope) {
                    &mut outside
                } else {
                    continue;
                };
                let e = into
                    .entry((scope.clone(), dep.scope.clone()))
                    .or_insert_with(|| kind.to_string());
                if *kind == "prod" {
                    *e = "prod".into();
                }
            }
        }
    }
    g.edges = edges.into_iter().map(|((s, t), k)| (s, t, k)).collect();
    g.outside_edges = outside.into_iter().map(|((s, t), k)| (s, t, k)).collect();
    Ok(g)
}
