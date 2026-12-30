//! The files (Source objects) of the component versions Bit's runtime loads from the local scope, there before it
//! starts (`bitx run`, `build`, `env get`).
//!
//! Bit's runtime loads a component from the scope with its Version's files (legacy ModelComponent.toConsumerComponent,
//! which every scope load goes through: ScopeComponentLoader, the aspect loader's `scope.getMany`, legacy
//! `getConsumerComponent`). When the Version is local it fetches nothing, so a Version there without its files fails
//! the command: "failed loading file … The Source object is missing from the local scope". bitx 0.1.0-beta.5 left
//! envs and aspects so (a main head fetched to trace, #214). The versions Bit loads from the scope are those the
//! workspace configures (workspace.jsonc, .bitmap config, component.json: envs and aspects, versioned or their head),
//! the aspects the workspace components' versions record (their env among them), and what those aspects depend on
//! (Bit builds their capsules from the scope). Each that's local without all its files gets them, by hash, from its
//! component's scope (then the lane's scope). A version that isn't local isn't touched: Bit imports it whole.
//! Best effort: a failed fetch is said and the command goes on (deps_cache_guard.js's fetchMissingSources still
//! tries when Bit's runtime hits it).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

/// A local Version that lacks some of its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Lacking {
    pub id: ComponentId,
    /// its display version (the tag, else the hash)
    pub version: String,
    pub hash: String,
    pub missing: Vec<String>,
}

/// Fetch the files the local scope lacks of the versions Bit's runtime will load from it (see the module doc).
/// Never fails the command: what can't be fetched is said on stderr.
/// `BITX_VERSION_SOURCES=off` skips it (Bit's runtime's own fallback still fetches what it finds missing).
pub fn heal(ws: &Workspace) {
    if std::env::var("BITX_VERSION_SOURCES").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off")) || !ws.scope_path.join("objects").is_dir() {
        return;
    }
    let Ok(repo) = Repository::open(&ws.scope_path) else { return };
    let lacking = lacking(ws, &repo);
    if lacking.is_empty() {
        return;
    }
    let lane = ws.bitmap().ok().and_then(|b| b.lane_id());
    let remote = crate::remote::Remote::new();
    for l in fetch(&repo, &remote, &lacking, lane.as_deref()) {
        eprintln!("bitx: {}@{}: {} of its files are missing from the local scope and {} didn't return them ({BIT} import {}@{} --objects)", l.id, l.version, l.missing.len(), l.id.scope, l.id, l.version, BIT = crate::program::BIT);
    }
}

/// The versions Bit's runtime will load from the local scope that are there without all their files.
pub fn lacking(ws: &Workspace, repo: &Repository) -> Vec<Lacking> {
    let mut roots: Vec<(ComponentId, Option<String>, bool)> = Vec::new();
    let config = ws.config().ok().flatten();
    if let Some(c) = &config {
        collect_ids(c, &mut roots);
    }
    if let Ok(bitmap) = ws.bitmap() {
        for e in &bitmap.entries {
            let id = e.id();
            // (the workspace component's own version: Bit reads it as the component's model; its aspects, deep)
            if !id.scope.is_empty() && !e.version().is_empty() {
                roots.push((id, Some(e.version().to_string()), false));
            }
            if let Some(cfg) = e.config() {
                collect_ids(&Value::Object(cfg.clone()), &mut roots);
            }
            if let Some(v) = read_json(&ws.root.join(e.root_dir()).join("component.json")) {
                collect_ids(&v["extensions"], &mut roots);
            }
        }
    }
    walk(repo, roots)
}

/// From `roots` (`id`, its version - None: its head -, whether what it depends on is loaded too): every local Version
/// they reach (their aspects, and an aspect's dependencies) that lacks some of its files.
pub fn walk(repo: &Repository, roots: Vec<(ComponentId, Option<String>, bool)>) -> Vec<Lacking> {
    let mut queue = roots;
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    while let Some((id, version, deep)) = queue.pop() {
        if id.scope.is_empty() || id.name.is_empty() {
            continue;
        }
        let Ok(Some(model)) = ModelComponent::load(repo, &id) else { continue };
        let Some(hash) = model.resolve(version.as_deref().unwrap_or_default()) else { continue };
        // (a Version that isn't local: Bit imports it with its files)
        if !repo.has(&hash) || !seen.insert(format!("{hash}:{deep}")) {
            continue;
        }
        let Ok(Some(ver)) = Version::load(repo, &hash) else { continue };
        if seen.insert(hash.clone()) {
            let missing: Vec<String> = ver.files().into_iter().map(|f| f.hash).filter(|h| !h.is_empty() && !repo.has(h)).collect();
            if !missing.is_empty() {
                out.push(Lacking { id: model.id(), version: model.display_version(&hash), hash: hash.clone(), missing });
            }
        }
        // its aspects (its env among them): Bit loads them from the scope, with what they depend on
        for ext in ver.value["extensions"].as_array().into_iter().flatten() {
            if let Some((id, Some(v))) = versioned_id(&ext["extensionId"]) {
                queue.push((id, Some(v), true));
            }
        }
        if deep {
            for d in ver.value["flattenedDependencies"].as_array().into_iter().flatten() {
                if let Some((id, Some(v))) = versioned_id(d) {
                    queue.push((id, Some(v), true));
                }
            }
        }
    }
    out
}

/// Fetch the missing files of `lacking` by hash: from each component's scope, then (on a lane) the lane's scope.
/// Returns those still lacking files after.
pub fn fetch(repo: &Repository, remote: &crate::remote::Remote, lacking: &[Lacking], lane: Option<&str>) -> Vec<Lacking> {
    let mut by_scope: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for l in lacking {
        eprintln!("bitx: {}@{}: {} of its files missing from the local scope, fetching them from {}", l.id, l.version, l.missing.len(), l.id.scope);
        by_scope.entry(l.id.scope.as_str()).or_default().extend(l.missing.iter().cloned());
    }
    for (scope, hashes) in &by_scope {
        if let Err(e) = crate::import::fetch_objects_into(repo, remote, scope, None, hashes) {
            crate::progress::log(&format!("version sources: fetching {} files from {scope} failed: {e:#}", hashes.len()));
        }
    }
    let still = |ls: &[Lacking]| -> Vec<Lacking> {
        ls.iter()
            .filter_map(|l| {
                let missing: Vec<String> = l.missing.iter().filter(|h| !repo.has(h)).cloned().collect();
                (!missing.is_empty()).then(|| Lacking { missing, ..l.clone() })
            })
            .collect()
    };
    let left = still(lacking);
    let Some(lane_id) = lane.and_then(crate::heads::LaneId::parse) else { return left };
    let hashes: Vec<String> = left.iter().filter(|l| l.id.scope != lane_id.scope).flat_map(|l| l.missing.iter().cloned()).collect();
    if hashes.is_empty() {
        return left;
    }
    if let Err(e) = crate::import::fetch_objects_into(repo, remote, &lane_id.scope, Some(&lane_id.to_string()), &hashes) {
        crate::progress::log(&format!("version sources: fetching {} files from lane {lane_id} failed: {e:#}", hashes.len()));
    }
    still(&left)
}

/// `{scope, name, version}` (a Version's extensionId, a flattened dependency) as an id and its version.
fn versioned_id(v: &Value) -> Option<(ComponentId, Option<String>)> {
    let scope = v["scope"].as_str().filter(|s| !s.is_empty())?;
    let name = v["name"].as_str().filter(|s| !s.is_empty())?;
    Some((ComponentId::new(scope, name), v["version"].as_str().filter(|s| !s.is_empty()).map(String::from)))
}

/// Every component id a config names, as a key or a string value (`<scope>/<name>[@<version>]`), at any depth:
/// aspects and envs (`teambit.envs/envs: {env}`), the variants' too. Not resolved here: an id the local scope has
/// no Component for is skipped by the walk.
fn collect_ids(v: &Value, out: &mut Vec<(ComponentId, Option<String>, bool)>) {
    fn push(s: &str, out: &mut Vec<(ComponentId, Option<String>, bool)>) {
        if let Some((id, version)) = parse_id(s) {
            out.push((id, version, true));
        }
    }
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                push(k, out);
                collect_ids(val, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_ids(x, out)),
        Value::String(s) => push(s, out),
        _ => {}
    }
}

/// `<scope>/<name>[@<version>]` - not a path, a URL, a package name, a pattern.
fn parse_id(s: &str) -> Option<(ComponentId, Option<String>)> {
    let s = s.trim();
    if s.is_empty() || s.len() > 300 || !s.contains('/') || s.starts_with(['@', '.', '/', '!', '$']) || s.contains(|c: char| c.is_whitespace() || matches!(c, ':' | '*' | '{' | '}' | ',' | '\\')) {
        return None;
    }
    let (id, version) = ComponentId::parse_scoped(s);
    (!id.scope.is_empty() && !id.name.is_empty()).then_some((id, version.filter(|v| !v.is_empty())))
}

fn read_json(path: &Path) -> Option<Value> {
    crate::workspace::jsonc::parse(&std::fs::read_to_string(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_id_takes_component_ids_only() {
        assert_eq!(parse_id("bitdev.react/react-env@6.0.29"), Some((ComponentId::new("bitdev.react", "react-env"), Some("6.0.29".into()))));
        assert_eq!(parse_id("acme.x/envs/my-env"), Some((ComponentId::new("acme.x", "envs/my-env"), None)));
        for not in ["@teambit/react", "./src/a", "https://x.y/z", "acme.x/**", "{a,b}/c", "node_modules", "a b/c"] {
            assert_eq!(parse_id(not), None, "{not}");
        }
    }

    #[test]
    fn collect_ids_reads_keys_and_values_at_any_depth() {
        let v = serde_json::json!({
            "acme.x/aspect@1.0.0": {},
            "teambit.workspace/variants": { "{apps/*}": { "teambit.envs/envs": { "env": "acme.x/env@2.0.0" } } }
        });
        let mut out = Vec::new();
        collect_ids(&v, &mut out);
        let ids: Vec<String> = out.iter().map(|(i, v, _)| format!("{i}@{}", v.clone().unwrap_or_default())).collect();
        assert!(ids.contains(&"acme.x/aspect@1.0.0".to_string()), "{ids:?}");
        assert!(ids.contains(&"acme.x/env@2.0.0".to_string()), "{ids:?}");
        assert!(ids.contains(&"teambit.envs/envs@".to_string()), "{ids:?}");
    }
}
