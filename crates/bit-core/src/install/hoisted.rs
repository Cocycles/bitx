//! `nodeLinker: "hoisted"` (workspace.jsonc's dependency-resolver config, as legacy/pnpm read it): a flat,
//! npm-style node_modules of real directories - no `.pnpm` virtual store, no symlinked packages - for tools that
//! don't follow pnpm's symlinks (React Native's Metro, packagers that zip node_modules).
//!
//! The same plan as the isolated layout (resolved nodes, their dependency edges, the root versions) is placed the
//! way npm and pnpm's hoisted linker place it: each package at the root `node_modules` when the root is free or
//! already has that version, else nested under its dependent (`<dependent>/node_modules/<dep>`), so every package
//! resolves exactly the versions its plan gave it. Files are hard-linked from the store.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::registry::Store;
use super::{link_bins, link_tree, parse_node_id};

/// Whether workspace.jsonc asks for the hoisted layout.
pub fn enabled(cfg: Option<&Value>) -> bool {
    cfg.is_some_and(|c| {
        c["teambit.dependencies/dependency-resolver"]["nodeLinker"].as_str() == Some("hoisted")
    })
}

/// `name@version` without a peer suffix (the hoisted layout has one copy of a version, whatever its peers).
fn base(node: &str) -> &str {
    node.split('(').next().unwrap_or(node)
}

/// The installed version at `dir` (its package.json), if any.
fn installed_version(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

/// A node_modules directory and what it holds: name → `name@version`.
type Placed = HashMap<PathBuf, HashMap<String, String>>;

/// Lay the plan out hoisted under `nm`. `roots`: name → the node the root gets; `skip`: names that are linked
/// otherwise (workspace components). Returns where each `name@version` was placed (one version can land in several
/// directories), for the steps after linking (install scripts).
#[allow(clippy::too_many_arguments)]
pub fn link(
    nm: &Path,
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    roots: &BTreeMap<String, String>,
    versions: &BTreeMap<(String, String), String>,
    store: &Store,
    aliases: &HashMap<(String, String), String>,
    foreign: &HashSet<String>,
    skip: &HashSet<String>,
) -> Result<BTreeMap<String, Vec<PathBuf>>> {
    // a node by its base id: the first one wins (a peer variant of the same version is the same files)
    let mut by_base: BTreeMap<&str, &String> = BTreeMap::new();
    for n in nodes
        .iter()
        .filter(|n| edges.contains_key(*n))
        .chain(nodes.iter())
    {
        by_base.entry(base(n)).or_insert(n);
    }
    // the node whose dependency edges the plan records: the id itself, else one of the same version (a root's vote
    // can name a peer variant the graph keys differently)
    let keyed = |n: &str| -> String {
        if edges.contains_key(n) {
            n.to_string()
        } else {
            by_base
                .get(base(n))
                .map(|k| (*k).clone())
                .unwrap_or_else(|| n.to_string())
        }
    };
    let mut placed: Placed = HashMap::new();
    // workspace components hold their root names: a registry package of the same name nests under its dependent
    for name in skip {
        placed
            .entry(nm.to_path_buf())
            .or_default()
            .insert(name.clone(), format!("workspace:{name}"));
    }
    // (node, the directory its package is in)
    let mut queue: VecDeque<(String, PathBuf)> = VecDeque::new();
    for (name, node) in roots {
        if skip.contains(name) || foreign.contains(base(node)) {
            continue;
        }
        placed
            .entry(nm.to_path_buf())
            .or_default()
            .insert(name.clone(), base(node).to_string());
        queue.push_back((keyed(node), nm.join(name)));
    }
    // a package is laid out once per location
    let mut done: HashSet<PathBuf> = HashSet::new();
    let mut placements: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    while let Some((node, dir)) = queue.pop_front() {
        if !done.insert(dir.clone()) {
            continue;
        }
        let Some((name, ver)) = parse_node_id(&node) else {
            continue;
        };
        place(store, versions, &name, &ver, &dir)?;
        placements
            .entry(base(&node).to_string())
            .or_default()
            .push(dir.clone());
        if dir.parent() == Some(nm)
            || dir.parent().and_then(|p| p.parent()) == Some(nm) && name.starts_with('@')
        {
            link_bins(nm, &name)?;
        }
        for dep in edges.get(&node).into_iter().flatten() {
            let dep_base = base(dep);
            if foreign.contains(dep_base) {
                continue;
            }
            let Some((dep_name, _)) = parse_node_id(dep) else {
                continue;
            };
            // an alias: the dependent requires it under that name
            let link_name = aliases
                .get(&(base(&node).to_string(), dep.clone()))
                .or_else(|| aliases.get(&(node.clone(), dep.clone())))
                .or_else(|| aliases.get(&(base(&node).to_string(), dep_base.to_string())))
                .cloned()
                .unwrap_or(dep_name.clone());
            if skip.contains(&link_name) && !nodes.contains(dep) {
                continue;
            }
            let dep_node = keyed(dep);
            // what Node would find from this package: its own node_modules, then each ancestor's
            let mut found: Option<(PathBuf, String)> = None;
            for lookup in node_modules_chain(&dir, nm) {
                if let Some(v) = placed.get(&lookup).and_then(|m| m.get(&link_name)) {
                    found = Some((lookup, v.clone()));
                    break;
                }
            }
            let target_nm = match found {
                Some((_, v)) if v == dep_base => continue,
                // another version is visible from here: this one nests under the dependent
                Some(_) => dir.join("node_modules"),
                // nothing visible: hoisted to the root
                None => nm.to_path_buf(),
            };
            placed
                .entry(target_nm.clone())
                .or_default()
                .insert(link_name.clone(), dep_base.to_string());
            queue.push_back((dep_node, target_nm.join(&link_name)));
        }
    }
    remove_unplaced(nm, &placed, skip)?;
    Ok(placements)
}

/// The node_modules directories Node looks in from a package at `dir`, nearest first, up to `nm`.
fn node_modules_chain(dir: &Path, nm: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if !d.starts_with(nm) {
            break;
        }
        if d.file_name().is_some_and(|n| n == "node_modules") {
            out.push(d.to_path_buf());
        } else {
            out.push(d.join("node_modules"));
        }
        if d == nm {
            break;
        }
        cur = d.parent();
    }
    out.dedup();
    out
}

/// The package's files at `dir`, hard-linked from the store; a symlink (the isolated layout's) or another version
/// there is replaced.
pub(crate) fn place(
    store: &Store,
    versions: &BTreeMap<(String, String), String>,
    name: &str,
    ver: &str,
    dir: &Path,
) -> Result<()> {
    if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        crate::platform::remove_symlink(dir)?;
    } else if dir.exists() {
        if installed_version(dir).as_deref() == Some(ver) {
            return Ok(());
        }
        fs::remove_dir_all(dir)?;
    }
    let Some(integrity) = versions.get(&(name.to_string(), ver.to_string())) else {
        return Ok(());
    };
    let src = store.path_for(integrity)?;
    if !src.join(".complete").exists() {
        return Ok(());
    }
    link_tree(&src, dir)
}

/// Packages a previous hoisted install left at the root that this plan doesn't have (real directories with a
/// package.json; links - workspace components, Bit's runtime - and dot-directories are another step's).
fn remove_unplaced(nm: &Path, placed: &Placed, skip: &HashSet<String>) -> Result<()> {
    let at_root = placed.get(nm).cloned().unwrap_or_default();
    let Ok(rd) = fs::read_dir(nm) else {
        return Ok(());
    };
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with('.') {
            continue;
        }
        if n.starts_with('@') {
            for s in fs::read_dir(e.path()).into_iter().flatten().flatten() {
                candidates.push((format!("{n}/{}", s.file_name().to_string_lossy()), s.path()));
            }
        } else {
            candidates.push((n, e.path()));
        }
    }
    for (name, path) in candidates {
        let real_dir = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        if real_dir
            && path.join("package.json").exists()
            && !at_root.contains_key(&name)
            && !skip.contains(&name)
        {
            fs::remove_dir_all(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_walks_up_to_the_root() {
        let nm = Path::new("/w/node_modules");
        let chain = node_modules_chain(&nm.join("a").join("node_modules").join("b"), nm);
        assert_eq!(
            chain,
            vec![
                nm.join("a/node_modules/b/node_modules"),
                nm.join("a/node_modules"),
                nm.to_path_buf()
            ]
        );
        assert_eq!(
            node_modules_chain(&nm.join("a"), nm),
            vec![nm.join("a/node_modules"), nm.to_path_buf()]
        );
        assert_eq!(base("react-dom@19.0.0(react@19.0.0)"), "react-dom@19.0.0");
    }
}
