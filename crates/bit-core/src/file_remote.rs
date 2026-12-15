//! A scope directory as a remote (`"remotes": { "<scope>": "file://<dir>" }` in the workspace's scope.json, like
//! legacy's file remotes): fetch and list answered from the directory's objects - what a scope server answers -
//! for self-hosted and offline setups and for tests. Exporting to one is `export`'s `Target::File`.

use crate::platform::Canonical;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::hash::sha1_hex;
use crate::models::{ComponentId, ModelComponent};
use crate::object::RawObject;
use crate::remote::RawFetched;
use crate::repo::Repository;

/// The current workspace's file remotes: scope → directory.
pub fn remotes() -> HashMap<String, PathBuf> {
    match std::env::current_dir() {
        Ok(d) => remotes_at(&d),
        Err(_) => file_urls(&global_remotes()),
    }
}

/// The file remotes of the workspace at (or above) `dir`, over the global ones: scope → directory.
pub fn remotes_at(dir: &Path) -> HashMap<String, PathBuf> {
    // the global remotes (`bitx remote add <url> -g`), then the workspace's own over them
    let mut out: HashMap<String, PathBuf> = file_urls(&global_remotes());
    if let Some(v) = local_scope_json(dir) {
        out.extend(file_urls(&v["remotes"]));
    }
    out
}

/// The scope.json whose remotes apply at `dir`: the workspace's local scope's, else - in a bare scope (`bitx sign`,
/// a scope server's directory) - the scope's own.
fn local_scope_json(dir: &Path) -> Option<Value> {
    let path = match crate::workspace::Workspace::find(dir) {
        Ok(ws) => ws.scope_path.join("scope.json"),
        Err(_) if crate::sign::is_bare_scope(dir) => dir.join("scope.json"),
        Err(_) => return None,
    };
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn file_urls(v: &Value) -> HashMap<String, PathBuf> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(scope, url)| {
            Some((
                scope.clone(),
                PathBuf::from(url.as_str()?.strip_prefix("file://")?),
            ))
        })
        .collect()
}

/// the global remotes file (legacy's format): `<global config dir>/global-remotes.json`, `{ name: url }`
pub fn global_remotes_path() -> PathBuf {
    crate::remote::GlobalConfig::config_dir().join("global-remotes.json")
}

pub fn global_remotes() -> Value {
    std::fs::read_to_string(global_remotes_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()))
}

/// The current workspace's scope servers (`http://` / `https://` remotes, a self-hosted scope or `bitx scope
/// serve`): scope → URL. Over the global ones, like `remotes`.
pub fn http_remotes() -> HashMap<String, String> {
    let mut out = http_urls(&global_remotes());
    let Ok(cwd) = std::env::current_dir() else {
        return out;
    };
    if let Some(v) = local_scope_json(&cwd) {
        out.extend(http_urls(&v["remotes"]));
    }
    out
}

fn http_urls(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(scope, url)| {
            let url = url.as_str()?;
            (url.starts_with("http://") || url.starts_with("https://"))
                .then(|| (scope.clone(), url.trim_end_matches('/').to_string()))
        })
        .collect()
}

/// A remote's name and url from the url a user gives: a scope directory (`file://…` or a path) is named by its
/// scope.json, a scope server (`http://…`) by its answer to `{ scope { name } }`. bit.cloud's scopes are known by
/// name - they need no remote entry.
pub fn resolve_url(url: &str) -> Result<(String, String)> {
    let path = PathBuf::from(url.strip_prefix("file://").unwrap_or(url));
    if url.starts_with("http://") || url.starts_with("https://") {
        let url = url.trim_end_matches('/');
        return Ok((scope_server_name(url)?, url.to_string()));
    }
    if url.contains("://") && !url.starts_with("file://") {
        anyhow::bail!("\"{url}\": a remote is a scope directory (file://…) or a scope server (http://…); bit.cloud scopes are reached by their name, without a remote entry");
    }
    let path = path
        .canonical()
        .with_context(|| format!("{} doesn't exist", path.display()))?;
    let v: Value = serde_json::from_str(
        &std::fs::read_to_string(path.join("scope.json"))
            .with_context(|| format!("{} is not a bit scope (no scope.json)", path.display()))?,
    )?;
    let name = v["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{} has no scope name in its scope.json", path.display()))?;
    Ok((name.to_string(), format!("file://{}", path.display())))
}

/// A scope server's name, from its GraphQL (`{ scope { name } }`, legacy's describeScope).
fn scope_server_name(url: &str) -> Result<String> {
    let agent: crate::platform::HttpAgent = crate::platform::http_agent("scope", |c| {
        c.timeout_global(Some(std::time::Duration::from_secs(30)))
            .http_status_as_error(false)
    });
    let mut resp = agent
        .post(&format!("{url}/graphql"))
        .header("content-type", "application/json")
        .send_json(serde_json::json!({ "query": "{ scope { name } }" }))
        .with_context(|| format!("connecting to the scope server at {url}"))?;
    let status = resp.status().as_u16();
    let v: Value = resp
        .body_mut()
        .read_json()
        .with_context(|| format!("{url} didn't answer as a scope server (HTTP {status})"))?;
    v["data"]["scope"]["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(String::from)
        .ok_or_else(|| anyhow::anyhow!("{url} didn't answer as a scope server: {v}"))
}

/// Adds (or replaces) the remote `name` in a scope's scope.json.
pub fn add_remote(scope_path: &Path, name: &str, url: &str) -> Result<()> {
    edit_scope_remotes(&scope_path.join("scope.json"), |r| {
        r.insert(name.to_string(), Value::String(url.to_string()));
    })
}

pub fn edit_scope_remotes(
    path: &Path,
    f: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> Result<()> {
    let mut v: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !v["remotes"].is_object() {
        v["remotes"] = serde_json::json!({});
    }
    f(v["remotes"].as_object_mut().expect("remotes"));
    std::fs::write(path, crate::json::stringify_indent(&v, 2)?)?;
    Ok(())
}

/// A scope server's fetch (`{ids, fetchOptions}`): `component` (each id's Component, the asked or head Version - a
/// lane's head with `laneId` - its files, and with `includeVersionHistory` its VersionHistory), `object` (objects by
/// hash) and `lane` (the Lane, with `includeLaneHistory` its LaneHistory).
pub fn fetch(dir: &Path, scope: &str, ids: &[String], options: &Value) -> Result<Vec<RawFetched>> {
    let repo = Repository::open(dir)
        .with_context(|| format!("{} (the remote {scope}) is not a bit scope", dir.display()))?;
    let mut out: Vec<RawFetched> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |hash: &str, out: &mut Vec<RawFetched>| -> Result<bool> {
        if !seen.insert(hash.to_string()) {
            return Ok(true);
        }
        let Some(compressed) = repo.read_compressed(hash)? else {
            return Ok(false);
        };
        let object = RawObject::decompress(&compressed)
            .with_context(|| format!("object {hash} in {}", dir.display()))?;
        out.push(RawFetched {
            hash: hash.to_string(),
            compressed,
            object,
        });
        Ok(true)
    };
    let index: Value = std::fs::read_to_string(dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let lane_hash = |id: &str| -> Option<String> {
        let (lane_scope, name) = id.split_once('/')?;
        index["lanes"]
            .as_array()?
            .iter()
            .find(|l| l["id"]["scope"] == lane_scope && l["id"]["name"] == name)
            .and_then(|l| l["hash"].as_str().map(String::from))
    };
    match options["type"].as_str().unwrap_or("component") {
        "object" => {
            for h in ids {
                // a Version comes with what it references (its files and graph objects), as with components
                if push(h, &mut out)? {
                    // (only a Version is JSON to read: a file's Source is sent as it is)
                    if let Some(v) = repo
                        .load(h)?
                        .filter(|o| o.kind == crate::object::ObjectType::Version)
                        .map(|o| o.json_value())
                        .transpose()?
                    {
                        for r in version_refs(&v) {
                            push(&r, &mut out)?;
                        }
                    }
                }
            }
        }
        "lane" => {
            for id in ids {
                let Some(h) = lane_hash(id) else {
                    anyhow::bail!("lane {id} was not found in {scope}")
                };
                push(&h, &mut out)?;
                if options["includeLaneHistory"] == true {
                    push(&sha1_hex(format!("{h}:LaneHistory").as_bytes()), &mut out)?;
                }
            }
        }
        _ => {
            // a lane's heads, when asked for the components as they are on it
            let lane_heads: HashMap<String, String> = options["laneId"]
                .as_str()
                .and_then(lane_hash)
                .and_then(|h| repo.load_json(&h).ok().flatten())
                .map(|(_, l)| {
                    l["components"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| {
                            Some((
                                format!(
                                    "{}/{}",
                                    c["id"]["scope"].as_str()?,
                                    c["id"]["name"].as_str()?
                                ),
                                c["head"].as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            for raw in ids {
                // `scope/name@version`: this remote's scope is known, so a scope without a dot parses right
                let (id_str, version) = match raw.rsplit_once('@') {
                    Some((i, v)) if !i.is_empty() => (i, v),
                    _ => (raw.as_str(), ""),
                };
                let id = match id_str.strip_prefix(&format!("{scope}/")) {
                    Some(name) => ComponentId::new(scope, name),
                    None => ComponentId::parse(id_str).0,
                };
                let Some(model) = ModelComponent::load(&repo, &id)? else {
                    if options["ignoreMissingHead"] == true {
                        continue;
                    }
                    anyhow::bail!("component {id} was not found in {scope}");
                };
                // a delta request (legacy's fetchHeadIfLocalIsBehind: `returnNothingIfGivenVersionExists`, or the
                // older `component-delta` type) names the head the client knows: nothing comes back when it's still
                // the head (legacy pushComponentObjects' collectParentsUntil), else the component as at its head
                let delta = options["returnNothingIfGivenVersionExists"] == true
                    || options["type"] == "component-delta";
                let version = if delta {
                    let current = lane_heads
                        .get(&id.to_string())
                        .cloned()
                        .or_else(|| model.resolve(""));
                    if current.as_deref().is_some_and(|c| c == version) {
                        continue;
                    }
                    ""
                } else {
                    version
                };
                push(&id.object_hash(), &mut out)?;
                let head = match lane_heads.get(&id.to_string()) {
                    Some(h) if version.is_empty() => Some(h.clone()),
                    _ => model.resolve(version),
                };
                if let Some(h) = &head {
                    if push(h, &mut out)? {
                        if let Some((_, v)) = repo.load_json(h)? {
                            for r in version_refs(&v) {
                                push(&r, &mut out)?;
                            }
                        }
                    }
                }
                if options["includeVersionHistory"] == true {
                    // (legacy getAndPopulateVersionHistory: a scope without one, or one that doesn't list the head
                    // yet, answers with it built from the Versions)
                    match head
                        .as_deref()
                        .map(|h| populated_history(&repo, &id, h))
                        .transpose()?
                        .flatten()
                    {
                        Some(vh) if !out.iter().any(|f| f.hash == vh.hash) => {
                            out.push(RawFetched {
                                hash: vh.hash.clone(),
                                compressed: vh.compress()?,
                                object: vh,
                            })
                        }
                        Some(_) => {}
                        None => {
                            push(
                                &sha1_hex(format!("{id}:VersionHistory").as_bytes()),
                                &mut out,
                            )?;
                        }
                    }
                }
            }
        }
    }
    crate::progress::log(&format!(
        "fetch {scope} (file://{}): {} ids → {} objects",
        dir.display(),
        ids.len(),
        out.len()
    ));
    Ok(out)
}

/// The component's VersionHistory with `head` and its ancestors added from their Version objects, when the stored one
/// (or none) doesn't list `head` - None when it does (it's sent as stored). Not saved.
fn populated_history(repo: &Repository, id: &ComponentId, head: &str) -> Result<Option<RawObject>> {
    let (hash, mut vh) = crate::export::load_version_history(repo, id)?;
    let listed = |vh: &Value, h: &str| {
        vh["versions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["hash"] == h))
    };
    if listed(&vh, head) {
        return Ok(None);
    }
    let mut stack = vec![head.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(h) = stack.pop() {
        if !seen.insert(h.clone()) || listed(&vh, &h) {
            continue;
        }
        let Some((_, v)) = repo.load_json(&h)? else {
            continue;
        };
        crate::export::add_to_version_history(&mut vh, &h, &v)?;
        stack.extend(
            v["parents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(String::from)),
        );
    }
    Ok(Some(RawObject::json(
        crate::object::ObjectType::VersionHistory,
        hash,
        &vh,
    )?))
}

/// What a Version references: its files' sources and its graph objects (a scope server sends them with it).
fn version_refs(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["file"].as_str().map(String::from))
        .collect();
    out.extend(
        [
            "flattenedEdgesRef",
            "dependenciesGraphRef",
            "flattenedDependenciesRef",
        ]
        .iter()
        .filter_map(|k| v[*k].as_str().map(String::from)),
    );
    out
}

/// The scope's components (`bitx import scope/**`), from its index.json: deleted ones (their head records the
/// removal) left out, deprecation from the head version. Each with its latest version: the highest tag, else the
/// head snap (legacy's `ModelComponent.latest()`).
pub fn list(dir: &Path) -> Result<Vec<(ComponentId, bool, String)>> {
    // a bare scope nothing was exported to yet has no index: no components
    if !dir.join("index.json").exists() && dir.join("scope.json").exists() {
        return Ok(Vec::new());
    }
    let src = std::fs::read_to_string(dir.join("index.json"))
        .with_context(|| format!("{} has no index.json", dir.display()))?;
    let v: Value = serde_json::from_str(&src)?;
    let repo = Repository::open(dir)?;
    let mut out = Vec::new();
    for c in v["components"].as_array().into_iter().flatten() {
        let (Some(scope), Some(name)) = (c["id"]["scope"].as_str(), c["id"]["name"].as_str())
        else {
            continue;
        };
        let id = ComponentId::new(scope, name);
        let Some(model) = ModelComponent::load(&repo, &id)? else {
            continue;
        };
        // a component only on lanes has no main head: not listed for main
        let Some(head) = model.head() else { continue };
        let Some((_, version)) = repo.load_json(&head)? else {
            continue;
        };
        let ext = |name: &str| {
            version["extensions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| crate::models::ext_id(e).as_deref() == Some(name))
                .cloned()
        };
        if ext("teambit.component/remove").is_some_and(|e| e["config"]["removed"] == true) {
            continue;
        }
        let deprecated =
            ext("teambit.component/deprecation").is_some_and(|e| e["config"]["deprecate"] == true);
        let latest = model.latest_tag().map(|(t, _)| t).unwrap_or(head);
        out.push((id, deprecated, latest));
    }
    Ok(out)
}

/// The scope's lanes (all, or those `ids` names as `scope/name`), each with its components' heads, from index.json
/// and the Lane objects.
pub fn list_lanes(
    dir: &Path,
    ids: &[String],
) -> Result<Vec<(crate::heads::LaneId, Vec<(ComponentId, String)>)>> {
    // a bare scope nothing was exported to yet has no index: no lanes
    if !dir.join("index.json").exists() && dir.join("scope.json").exists() {
        return Ok(Vec::new());
    }
    let src = std::fs::read_to_string(dir.join("index.json"))
        .with_context(|| format!("{} has no index.json", dir.display()))?;
    let v: Value = serde_json::from_str(&src)?;
    let repo = Repository::open(dir)?;
    let mut out = Vec::new();
    for l in v["lanes"].as_array().into_iter().flatten() {
        let (Some(scope), Some(name), Some(hash)) = (
            l["id"]["scope"].as_str(),
            l["id"]["name"].as_str(),
            l["hash"].as_str(),
        ) else {
            continue;
        };
        if !ids.is_empty()
            && !ids
                .iter()
                .any(|i| *i == format!("{scope}/{name}") || i == name)
        {
            continue;
        }
        let comps = repo
            .load_json(hash)?
            .map(|(_, lane)| {
                lane["components"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        Some((
                            ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?),
                            c["head"].as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push((
            crate::heads::LaneId {
                scope: scope.to_string(),
                name: name.to_string(),
            },
            comps,
        ));
    }
    Ok(out)
}

/// Drop a lane from a scope directory's index and move its Lane object to the scope's trash (legacy's remote lane
/// removal, Lanes.removeLanes → moveObjectsToTrash: `<scope>/trash/<xx>/<rest>`; its LaneHistory, Versions and files
/// stay). With the Lane object gone, a later export of a lane under that hash starts the lane over - its heads
/// aren't checked against the removed lane's, nor are the removed lane's components kept on it - as on legacy's
/// scope, where that's how a lane re-created by `bit ci pr` (or restored on bit.cloud) comes back. A lane the scope
/// doesn't have is LaneNotFound; one not fully merged into main is refused unless `force`.
pub fn delete_lane(dir: &Path, lane: &crate::heads::LaneId, force: bool) -> Result<()> {
    let path = dir.join("index.json");
    let src = std::fs::read_to_string(&path)
        .with_context(|| format!("{} has no index.json", dir.display()))?;
    let mut v: Value = serde_json::from_str(&src)?;
    let has = |l: &Value| l["id"]["name"].as_str() == Some(lane.name.as_str());
    if !v["lanes"].as_array().is_some_and(|ls| ls.iter().any(has)) {
        anyhow::bail!("lane \"{lane}\" was not found in scope \"{}\"", lane.scope);
    }
    if !force && !is_fully_merged(&Repository::open(dir)?, lane)? {
        anyhow::bail!("unable to remove {} lane, it is not fully merged. to disregard this error, please use --force flag", lane.name);
    }
    let hashes: Vec<String> = v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| has(l))
        .filter_map(|l| l["hash"].as_str().map(String::from))
        .collect();
    if let Some(lanes) = v["lanes"].as_array_mut() {
        lanes.retain(|l| !has(l));
    }
    std::fs::write(
        &path,
        format!("{}\n", crate::json::stringify_indent(&v, 2)?),
    )?;
    let repo = Repository::open(dir)?;
    for h in hashes.iter().filter(|h| crate::hash::is_hash(h)) {
        let from = repo.object_path(h);
        if !from.is_file() {
            continue;
        }
        let to = dir.join("trash").join(&h[..2]).join(&h[2..]);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&from, &to)
            .with_context(|| format!("moving lane {lane}'s object to {}", to.display()))?;
    }
    Ok(())
}

/// Every component of the lane has its lane head in main's history (legacy Lane.isFullyMerged).
fn is_fully_merged(repo: &Repository, lane: &crate::heads::LaneId) -> Result<bool> {
    let Some(l) = crate::heads::Lane::load(repo, lane)? else {
        return Ok(true);
    };
    for (id, head) in &l.components {
        let Some(main_head) = ModelComponent::load(repo, id)?.and_then(|m| m.head()) else {
            return Ok(false);
        };
        if !crate::heads::VersionGraph::load(repo, id)?
            .ancestors(&main_head)?
            .iter()
            .any(|h| h == head)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What `delete --hard` did on a scope directory.
#[derive(Debug, Default)]
pub struct HardDeleted {
    pub removed: Vec<ComponentId>,
    /// not in the scope
    pub missing: Vec<ComponentId>,
    /// kept: other components of the scope depend on it (any version), without `force` (legacy's dependentBits)
    pub dependents: Vec<(ComponentId, Vec<ComponentId>)>,
}

/// Remove components from a scope directory for good (legacy `bit delete --hard` on a remote: removeMany): out of
/// index.json, their Component and VersionHistory objects gone (the Versions and files stay, unreferenced). A
/// component other components of the scope depend on is kept unless `force`.
pub fn delete_components(dir: &Path, ids: &[ComponentId], force: bool) -> Result<HardDeleted> {
    let path = dir.join("index.json");
    let src = std::fs::read_to_string(&path)
        .with_context(|| format!("{} has no index.json", dir.display()))?;
    let mut index: Value = serde_json::from_str(&src)?;
    let repo = Repository::open(dir)?;
    let mut out = HardDeleted::default();
    let (found, missing): (Vec<&ComponentId>, Vec<&ComponentId>) = ids
        .iter()
        .partition(|id| ModelComponent::load(&repo, id).ok().flatten().is_some());
    out.missing = missing.into_iter().cloned().collect();
    if !force && !found.is_empty() {
        let in_scope: Vec<ComponentId> = list_ids(&index);
        for id in &found {
            let users: Vec<ComponentId> = in_scope
                .iter()
                .filter(|c| !found.contains(c) && depends_on(&repo, c, id))
                .cloned()
                .collect();
            if !users.is_empty() {
                out.dependents.push(((*id).clone(), users));
            }
        }
    }
    let removed: Vec<ComponentId> = found
        .into_iter()
        .filter(|id| !out.dependents.iter().any(|(d, _)| d == *id))
        .cloned()
        .collect();
    for id in &removed {
        for hash in [
            id.object_hash(),
            sha1_hex(format!("{id}:VersionHistory").as_bytes()),
        ] {
            let p = repo.object_path(&hash);
            if p.is_file() {
                std::fs::remove_file(p)?;
            }
        }
    }
    if let Some(comps) = index["components"].as_array_mut() {
        comps.retain(|c| {
            !removed.iter().any(|id| {
                c["id"]["scope"].as_str() == Some(id.scope.as_str())
                    && c["id"]["name"].as_str() == Some(id.name.as_str())
            })
        });
    }
    std::fs::write(
        &path,
        format!("{}\n", crate::json::stringify_indent(&index, 2)?),
    )?;
    out.removed = removed;
    Ok(out)
}

fn list_ids(index: &Value) -> Vec<ComponentId> {
    index["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(ComponentId::new(
                c["id"]["scope"].as_str()?,
                c["id"]["name"].as_str()?,
            ))
        })
        .collect()
}

/// Whether any version of `user` the scope has depends on `dep` (runtime or dev).
fn depends_on(repo: &Repository, user: &ComponentId, dep: &ComponentId) -> bool {
    let Some(model) = ModelComponent::load(repo, user).ok().flatten() else {
        return false;
    };
    let mut hashes: Vec<String> = model.value["versions"]
        .as_object()
        .into_iter()
        .flat_map(|v| v.values())
        .filter_map(|h| h.as_str().map(String::from))
        .collect();
    hashes.extend(model.head());
    let dep_str = dep.to_string();
    hashes
        .iter()
        .filter_map(|h| crate::models::Version::load(repo, h).ok().flatten())
        .any(|v| {
            let (runtime, dev) = v.component_dependencies();
            runtime
                .iter()
                .chain(dev.iter())
                .any(|d| d.split('@').next() == Some(dep_str.as_str()))
        })
}
