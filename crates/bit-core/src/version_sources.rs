//! The files (Source objects) of the env and aspect versions Bit's runtime loads from the local scope, there before it
//! starts (`bitx run`, `build`, `env get`).
//!
//! Bit's runtime loads a component from the scope with its Version's files (legacy ModelComponent.toConsumerComponent,
//! which every scope load goes through: ScopeComponentLoader, the aspect loader's `scope.getMany`, legacy
//! `getConsumerComponent`). When the Version is local it fetches nothing, so a Version there without its files fails
//! the command: "failed loading file … The Source object is missing from the local scope". bitx 0.1.0-beta.5 left
//! envs and aspects so (a main head fetched to trace, #214).
//!
//! Checked here: the envs and aspects the workspace configures (workspace.jsonc, .bitmap config, component.json;
//! versioned, else their head) and the env each workspace component's version records. Each that's local without all
//! its files gets them, by hash, from its component's scope (then the lane's scope). A version that isn't local isn't
//! touched: Bit imports it whole. Anything deeper (an aspect's dependencies) is left to deps_cache_guard.js's
//! fetchMissingSources, which fetches what Bit's runtime finds missing as it loads it.
//!
//! It runs before every run, so it's cached (`<scope>/cache/bitx-version-sources.json`):
//! - a stamp of what decides the set checked (.bitmap, workspace.jsonc, the components' component.json, the Component
//!   objects of the ids configured without a version). It's taken only when every file was there. A match skips the
//!   check, unless an object that wasn't local then (a Version Bit would have imported) is local now.
//! - the env each workspace component version records (`id@version` names one Version forever), so a changed .bitmap
//!   loads only the components that changed.
//! - the Versions found with all their files (objects are content-addressed: files there stay there).
//!
//! Best effort: a failed fetch is said and the command goes on. `BITX_VERSION_SOURCES=off` skips it; `=check` says
//! what's missing and fetches and writes nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::{BitMap, Workspace};

/// Bumped when what's checked changes: an older stamp no longer matches.
const STAMP_FORMAT: &str = "bitx-version-sources/1";

/// A local Version that lacks some of its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Lacking {
    pub id: ComponentId,
    /// its display version (the tag, else the hash)
    pub version: String,
    pub hash: String,
    pub missing: Vec<String>,
}

/// What a check found, and what the next one can reuse.
#[derive(Debug, Default)]
pub struct Checked {
    pub lacking: Vec<Lacking>,
    /// objects (Components, Versions) that weren't local: one that is next time invalidates the stamp
    pub absent: BTreeSet<String>,
    /// workspace component `id@version` → the env its version records (`id@version`, empty: none)
    pub env_of: BTreeMap<String, String>,
    /// Versions found with all their files
    pub complete: BTreeSet<String>,
    /// `id@tag` → its Version's hash (a tag names one Version forever): a Component isn't read to resolve it again
    pub resolved: BTreeMap<String, String>,
    /// local Components that lack a version asked for (object hash → [`object_stat`]): one that changed (gained the
    /// tag) invalidates the stamp
    pub watch: BTreeMap<String, String>,
    /// how many Component and Version objects it read
    pub loads: usize,
}

/// What the last check left (see the module doc).
#[derive(Debug, Default)]
pub struct Cache {
    pub key: String,
    pub absent: BTreeSet<String>,
    pub env_of: BTreeMap<String, String>,
    pub complete: BTreeSet<String>,
    pub resolved: BTreeMap<String, String>,
    pub watch: BTreeMap<String, String>,
    /// Version hash → when (unix seconds) its scope last didn't return its files: not asked again for a day
    pub failed: BTreeMap<String, u64>,
}

/// How long a Version whose files its scope didn't return isn't asked for them again.
const FAILED_BACKOFF_SECS: u64 = 24 * 60 * 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Cache {
    /// Whether its stamp still holds for the workspace's `key`: nothing that was absent is local now, and no Component
    /// that lacked a version asked for has changed.
    pub fn holds(&self, key: &str, repo: &Repository) -> bool {
        !self.key.is_empty() && self.key == key && !self.absent.iter().any(|h| repo.has(h)) && self.watch.iter().all(|(h, stat)| object_stat(repo, h) == *stat)
    }

    fn path(ws: &Workspace) -> PathBuf {
        ws.scope_path.join("cache").join("bitx-version-sources.json")
    }

    fn read(ws: &Workspace) -> Self {
        let Some(v) = std::fs::read(Self::path(ws)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Self::default() };
        let set = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
        let map = |k: &str| v[k].as_object().into_iter().flatten().filter_map(|(k, e)| Some((k.clone(), e.as_str()?.to_string()))).collect();
        Self {
            key: v["key"].as_str().unwrap_or_default().to_string(),
            absent: set("absent"),
            complete: set("complete"),
            env_of: map("envOf"),
            resolved: map("resolved"),
            watch: map("watch"),
            failed: v["failed"].as_object().into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), t.as_u64()?))).collect(),
        }
    }

    fn write(&self, ws: &Workspace) {
        let p = Self::path(ws);
        let v = json!({ "key": self.key, "absent": self.absent, "complete": self.complete, "envOf": self.env_of, "resolved": self.resolved, "watch": self.watch, "failed": self.failed });
        let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
        if p.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&tmp, v.to_string()).is_ok() && std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The workspace's inputs to the check: its stamp (see the module doc), the envs and aspects it configures, and its
/// components (`id`, version).
pub struct Inputs {
    pub key: String,
    pub configured: Vec<(ComponentId, Option<String>)>,
    pub components: Vec<(ComponentId, String)>,
}

pub fn inputs(ws: &Workspace, repo: &Repository) -> Inputs {
    let mut stamp: Vec<u8> = STAMP_FORMAT.as_bytes().to_vec();
    let mut configured: Vec<(ComponentId, Option<String>)> = Vec::new();
    let add = |what: &[u8], stamp: &mut Vec<u8>| {
        stamp.extend_from_slice(&(what.len() as u64).to_le_bytes());
        stamp.extend_from_slice(what);
    };
    let jsonc = std::fs::read(ws.root.join(crate::workspace::WORKSPACE_JSONC)).unwrap_or_default();
    add(&jsonc, &mut stamp);
    if let Some(c) = ws.config().ok().flatten() {
        collect_ids(&c, &mut configured);
    }
    // (.bitmap as it is - the components' own config is in it; a manifest-mode workspace's from its manifests)
    let bitmap_path = ws.root.join(crate::workspace::BITMAP);
    let bitmap = match std::fs::read(&bitmap_path) {
        Ok(bytes) => {
            add(&bytes, &mut stamp);
            BitMap::load(&bitmap_path).unwrap_or_default()
        }
        Err(_) => {
            let b = ws.bitmap().unwrap_or_default();
            for e in &b.entries {
                add(e.value.to_string().as_bytes(), &mut stamp);
            }
            b
        }
    };
    let mut components = Vec::new();
    for e in &bitmap.entries {
        let id = e.id();
        if !id.scope.is_empty() && !e.version().is_empty() {
            components.push((id, e.version().to_string()));
        }
        if let Some(cfg) = e.config() {
            for (k, v) in cfg {
                if let Some(parsed) = parse_id(k) {
                    configured.push(parsed);
                }
                collect_ids(v, &mut configured);
            }
        }
        let cj = ws.root.join(e.root_dir()).join("component.json");
        if let Ok(bytes) = std::fs::read(&cj) {
            add(e.root_dir().as_bytes(), &mut stamp);
            add(&bytes, &mut stamp);
            if let Some(v) = std::str::from_utf8(&bytes).ok().and_then(|s| crate::workspace::jsonc::parse(s).ok()) {
                collect_ids(&v["extensions"], &mut configured);
            }
        }
    }
    configured.sort_by(|a, b| (a.0.to_string(), &a.1).cmp(&(b.0.to_string(), &b.1)));
    configured.dedup();
    // an id configured without a version is checked at its head, which moves with its Component object
    for (id, version) in &configured {
        if version.is_none() {
            add(format!("{id} {}", object_stat(repo, &id.object_hash())).as_bytes(), &mut stamp);
        }
    }
    Inputs { key: crate::hash::sha1_hex(&stamp), configured, components }
}

/// An object file's modification time and size (`0 0` when it isn't there): a Component object is rewritten in place
/// when it changes (gains a tag, moves its head).
fn object_stat(repo: &Repository, hash: &str) -> String {
    let meta = std::fs::metadata(repo.object_path(hash)).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{mtime} {}", meta.map(|m| m.len()).unwrap_or(0))
}

/// Fetch the files the local scope lacks of the env and aspect versions Bit's runtime will load from it (see the
/// module doc). Never fails the command: what can't be fetched is said on stderr, once a day.
pub fn heal(ws: &Workspace) {
    let mode = std::env::var("BITX_VERSION_SOURCES").unwrap_or_default().trim().to_ascii_lowercase();
    if mode == "off" || !ws.scope_path.join("objects").is_dir() {
        return;
    }
    let check_only = mode == "check";
    let t0 = std::time::Instant::now();
    let Ok(repo) = Repository::open(&ws.scope_path) else { return };
    let inputs = inputs(ws, &repo);
    let cache = Cache::read(ws);
    if !check_only && cache.holds(&inputs.key, &repo) {
        crate::progress::log(&format!("version sources: unchanged since every file was there ({:?})", t0.elapsed()));
        return;
    }
    let checked = check(&repo, &inputs, &cache);
    crate::progress::log(&format!("version sources: {} versions lacking files, {} objects read ({:?})", checked.lacking.len(), checked.loads, t0.elapsed()));
    if check_only {
        for l in &checked.lacking {
            eprintln!("bitx: {}@{}: {} of its files are missing from the local scope", l.id, l.version, l.missing.len());
        }
        return;
    }
    // (a version whose scope didn't return its files lately isn't asked again: a round trip and a warning on every
    // command otherwise)
    let now = now_secs();
    let mut failed: BTreeMap<String, u64> = cache.failed.into_iter().filter(|(_, t)| now.saturating_sub(*t) < FAILED_BACKOFF_SECS).collect();
    let (wait, ask): (Vec<Lacking>, Vec<Lacking>) = checked.lacking.iter().cloned().partition(|l| failed.contains_key(&l.hash));
    for l in &wait {
        crate::progress::log(&format!("version sources: {}@{} lacks {} files; its scope didn't return them in the last day, not asked again", l.id, l.version, l.missing.len()));
    }
    let mut left = Vec::new();
    if !ask.is_empty() {
        let lane = BitMap::load(&ws.root.join(crate::workspace::BITMAP)).ok().and_then(|b| b.lane_id());
        let remote = ws.remote();
        left = fetch(&repo, &remote, &ask, lane.as_deref());
        for l in &left {
            eprintln!("bitx: {}@{}: {} of its files are missing from the local scope and {} didn't return them ({BIT} import {}@{} --objects)", l.id, l.version, l.missing.len(), l.id.scope, l.id, l.version, BIT = crate::program::BIT);
            failed.insert(l.hash.clone(), now);
        }
    }
    let mut complete = checked.complete;
    for l in ask.iter().filter(|l| !left.iter().any(|x| x.hash == l.hash)) {
        complete.insert(l.hash.clone());
        failed.remove(&l.hash);
    }
    // (the stamp only when every file is there: otherwise the next run checks again - cheaply, from the cache)
    let key = if left.is_empty() && wait.is_empty() { inputs.key } else { String::new() };
    Cache { key, absent: checked.absent, env_of: checked.env_of, complete, resolved: checked.resolved, watch: checked.watch, failed }.write(ws);
}

/// The configured envs and aspects, and the env each workspace component's version records, that are local without
/// all their files. `cache`: what an earlier check found (the components' envs, tags resolved, the Versions complete
/// then). Each Component and Version is read once at most; every id once.
pub fn check(repo: &Repository, inputs: &Inputs, cache: &Cache) -> Checked {
    let mut out = Checked::default();
    let mut loads = 0usize;
    // (each Component loaded once: an aspect's can be megabytes, and many components share an env)
    let mut models: HashMap<ComponentId, Option<Rc<ModelComponent>>> = HashMap::new();
    let mut model = |id: &ComponentId, loads: &mut usize| -> Option<Rc<ModelComponent>> {
        models
            .entry(id.clone())
            .or_insert_with(|| {
                *loads += 1;
                ModelComponent::load(repo, id).ok().flatten().map(Rc::new)
            })
            .clone()
    };
    let mut roots: Vec<(ComponentId, Option<String>)> = Vec::new();
    let mut queued: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    let mut push = |roots: &mut Vec<(ComponentId, Option<String>)>, id: ComponentId, version: Option<String>| {
        if !id.scope.is_empty() && !id.name.is_empty() && queued.insert((id.to_string(), version.clone())) {
            roots.push((id, version));
        }
    };
    for (id, version) in &inputs.configured {
        push(&mut roots, id.clone(), version.clone());
    }
    for (id, version) in &inputs.components {
        let key = format!("{id}@{version}");
        if let Some(env) = cache.env_of.get(&key) {
            if !env.is_empty() {
                let (eid, ev) = ComponentId::parse_scoped(env);
                push(&mut roots, eid, ev);
            }
            out.env_of.insert(key, env.clone());
            continue;
        }
        let Some(m) = model(id, &mut loads) else {
            out.absent.insert(id.object_hash());
            continue;
        };
        // (a tag its Component doesn't have yet: the stamp is good until the Component changes)
        let Some(hash) = m.resolve(version) else {
            out.watch.insert(m.hash.clone(), object_stat(repo, &m.hash));
            continue;
        };
        loads += 1;
        let Ok(Some(ver)) = Version::load(repo, &hash) else {
            out.absent.insert(hash);
            continue;
        };
        let env = recorded_env(&ver);
        out.env_of.insert(key, env.as_ref().map(|(i, v)| format!("{i}@{v}")).unwrap_or_default());
        if let Some((eid, ev)) = env {
            push(&mut roots, eid, Some(ev));
        }
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (id, version) in roots {
        let key = version.as_ref().map(|v| format!("{id}@{v}"));
        // the Version's hash: a snap's is its version; a tag's resolved before, else by its Component (a head always)
        let (hash, display) = match (&version, key.as_ref().and_then(|k| cache.resolved.get(k))) {
            (Some(v), _) if crate::hash::is_hash(v) => (v.clone(), v.clone()),
            (Some(v), Some(h)) => (h.clone(), v.clone()),
            _ => {
                let Some(m) = model(&id, &mut loads) else {
                    out.absent.insert(id.object_hash());
                    continue;
                };
                let Some(h) = m.resolve(version.as_deref().unwrap_or_default()) else {
                    out.watch.insert(m.hash.clone(), object_stat(repo, &m.hash));
                    continue;
                };
                (h.clone(), m.display_version(&h))
            }
        };
        if let (Some(k), Some(v)) = (&key, &version) {
            if !crate::hash::is_hash(v) {
                out.resolved.insert(k.clone(), hash.clone());
            }
        }
        if !seen.insert(hash.clone()) {
            continue;
        }
        if cache.complete.contains(&hash) {
            out.complete.insert(hash);
            continue;
        }
        // (a Version that isn't local: Bit imports it with its files)
        loads += 1;
        let Ok(Some(ver)) = Version::load(repo, &hash) else {
            out.absent.insert(hash);
            continue;
        };
        let missing: Vec<String> = ver.files().into_iter().map(|f| f.hash).filter(|h| !h.is_empty() && !repo.has(h)).collect();
        if missing.is_empty() {
            out.complete.insert(hash);
        } else {
            out.lacking.push(Lacking { id: id.clone(), version: display, hash, missing });
        }
    }
    out.loads = loads;
    out
}

/// The env a Version records (its `teambit.envs/envs` data), at the version its aspects list it.
fn recorded_env(ver: &Version) -> Option<(ComponentId, String)> {
    let env = ver.env()?;
    let (id, version) = ComponentId::parse_scoped(&env);
    if id.scope.is_empty() {
        return None;
    }
    if let Some(v) = version.filter(|v| !v.is_empty()) {
        return Some((id, v));
    }
    ver.value["extensions"].as_array()?.iter().find_map(|e| match versioned_id(&e["extensionId"]) {
        Some((i, Some(v))) if i == id => Some((i, v)),
        _ => None,
    })
}

/// Fetch the missing files of `lacking` by hash: from each component's scope, then (on a lane) the lane's scope.
/// Returns those still lacking files after.
pub fn fetch(repo: &Repository, remote: &crate::remote::Remote, lacking: &[Lacking], lane: Option<&str>) -> Vec<Lacking> {
    let mut by_scope: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    // (offline - BITX_BIT_CLOUD=off - a scope on a server isn't asked; a scope directory still is)
    let offline = |scope: &str| crate::cloud_gate::bit_cloud_off() && remote.endpoint_of(scope).is_some();
    for l in lacking {
        if offline(&l.id.scope) {
            crate::progress::log(&format!("version sources: {}@{} lacks {} files; offline, {} isn't asked", l.id, l.version, l.missing.len(), l.id.scope));
            continue;
        }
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
    let Some(lane_id) = lane.and_then(crate::heads::LaneId::parse).filter(|l| !offline(&l.scope)) else { return left };
    let hashes: Vec<String> = left.iter().filter(|l| l.id.scope != lane_id.scope).flat_map(|l| l.missing.iter().cloned()).collect();
    if hashes.is_empty() {
        return left;
    }
    if let Err(e) = crate::import::fetch_objects_into(repo, remote, &lane_id.scope, Some(&lane_id.to_string()), &hashes) {
        crate::progress::log(&format!("version sources: fetching {} files from lane {lane_id} failed: {e:#}", hashes.len()));
    }
    still(&left)
}

/// `{scope, name, version}` (a Version's extensionId) as an id and its version.
fn versioned_id(v: &Value) -> Option<(ComponentId, Option<String>)> {
    let scope = v["scope"].as_str().filter(|s| !s.is_empty())?;
    let name = v["name"].as_str().filter(|s| !s.is_empty())?;
    Some((ComponentId::new(scope, name), v["version"].as_str().filter(|s| !s.is_empty()).map(String::from)))
}

/// Every component id a config names, as a key or a string value (`<scope>/<name>[@<version>]`), at any depth:
/// aspects and envs (`teambit.envs/envs: {env}`), the variants' too. Not resolved here: an id the local scope has
/// no Component for is skipped.
fn collect_ids(v: &Value, out: &mut Vec<(ComponentId, Option<String>)>) {
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                if let Some(parsed) = parse_id(k) {
                    out.push(parsed);
                }
                collect_ids(val, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_ids(x, out)),
        Value::String(s) => {
            if let Some(parsed) = parse_id(s) {
                out.push(parsed);
            }
        }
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
        let ids: Vec<String> = out.iter().map(|(i, v)| format!("{i}@{}", v.clone().unwrap_or_default())).collect();
        assert!(ids.contains(&"acme.x/aspect@1.0.0".to_string()), "{ids:?}");
        assert!(ids.contains(&"acme.x/env@2.0.0".to_string()), "{ids:?}");
        assert!(ids.contains(&"teambit.envs/envs@".to_string()), "{ids:?}");
    }

    use crate::object::{ObjectType, RawObject};

    /// A workspace of `n` components (each a Component with `tags` versions) on one env whose Component has
    /// `env_tags` versions (megabytes, as a long-lived aspect's), configured in workspace.jsonc. Returns it, its
    /// repository and the env version's Source hashes.
    fn synthetic(n: usize, tags: usize, env_tags: usize) -> (tempdir::Dir, Workspace, Repository, Vec<String>) {
        let dir = tempdir::Dir::new();
        let root = dir.0.clone();
        let scope_path = root.join(".bit");
        std::fs::create_dir_all(scope_path.join("objects")).unwrap();
        let repo = Repository::open(&scope_path).unwrap();
        let component = |id: &ComponentId, tags: usize, head: &str| {
            let mut versions = serde_json::Map::new();
            for t in 0..tags {
                versions.insert(format!("0.0.{t}"), Value::String(crate::hash::sha1_hex(format!("{id}{t}").as_bytes())));
            }
            versions.insert(format!("0.0.{tags}"), Value::String(head.to_string()));
            let v = json!({ "name": id.name, "scope": id.scope, "versions": versions, "head": head, "lang": "javascript" });
            repo.write(&RawObject::json(ObjectType::Component, id.object_hash(), &v).unwrap()).unwrap();
        };
        let env = ComponentId::new("acme.envs", "env");
        let mut files = Vec::new();
        let mut file_refs = Vec::new();
        for i in 0..3 {
            let src = RawObject::source(format!("export const env{i} = {i};\n").into_bytes());
            repo.write(&src).unwrap();
            file_refs.push(json!({ "file": src.hash, "relativePath": format!("env-{i}.ts"), "name": format!("env-{i}.ts"), "test": false }));
            files.push(src.hash.clone());
        }
        let env_version = crate::hash::sha1_hex(b"env-version");
        repo.write(&RawObject::json(ObjectType::Version, env_version.clone(), &json!({ "files": file_refs, "extensions": [] })).unwrap()).unwrap();
        component(&env, env_tags, &env_version);
        let mut bitmap = serde_json::Map::new();
        for i in 0..n {
            let id = ComponentId::new("acme.app", format!("comp-{i}"));
            let hash = crate::hash::sha1_hex(format!("{id}-head").as_bytes());
            let ext = json!([{ "name": "teambit.envs/envs", "config": {}, "data": { "id": "acme.envs/env" } }, { "extensionId": { "scope": "acme.envs", "name": "env", "version": format!("0.0.{env_tags}") }, "config": {}, "data": {} }]);
            repo.write(&RawObject::json(ObjectType::Version, hash.clone(), &json!({ "files": [], "extensions": ext })).unwrap()).unwrap();
            component(&id, tags, &hash);
            bitmap.insert(id.name.clone(), json!({ "name": id.name, "scope": id.scope, "version": format!("0.0.{tags}"), "mainFile": "index.ts", "rootDir": format!("comps/{i}") }));
        }
        bitmap.insert("$schema-version".into(), json!("17.0.0"));
        std::fs::write(root.join(".bitmap"), Value::Object(bitmap).to_string()).unwrap();
        std::fs::write(root.join("workspace.jsonc"), json!({ "teambit.workspace/workspace": { "defaultScope": "acme.app" }, "teambit.workspace/variants": { "comps": { "teambit.envs/envs": { "env": format!("acme.envs/env@0.0.{env_tags}") } } } }).to_string()).unwrap();
        (dir, Workspace { root, scope_path, caller_dir: None }, repo, files)
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!("bitx-version-sources-{}-{}", std::process::id(), crate::hash::sha1_hex(uuid::Uuid::new_v4().as_bytes())));
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    /// The env configured and the env the components record are found lacking a deleted file; with the last check's
    /// cache, the components' Components aren't read again (their envs are remembered) and a complete Version isn't
    /// either.
    #[test]
    fn finds_the_env_lacking_a_file_and_reuses_what_it_learned() {
        let (_d, ws, repo, files) = synthetic(20, 5, 5);
        let inputs = inputs(&ws, &repo);
        let first = check(&repo, &inputs, &Cache::default());
        assert!(first.lacking.is_empty(), "{:?}", first.lacking);
        assert_eq!(first.env_of.len(), 20);
        assert!(first.env_of.values().all(|e| e == "acme.envs/env@0.0.5"), "{:?}", first.env_of);
        std::fs::remove_file(repo.object_path(&files[1])).unwrap();
        let again = check(&repo, &inputs, &Cache::default());
        assert_eq!(again.lacking.len(), 1, "{:?}", again.lacking);
        assert_eq!(again.lacking[0].missing, vec![files[1].clone()]);
        assert_eq!(again.lacking[0].version, "0.0.5");
        // (the components' Components gone: their envs come from the cache)
        for i in 0..20 {
            std::fs::remove_file(repo.object_path(&ComponentId::new("acme.app", format!("comp-{i}")).object_hash())).unwrap();
        }
        let cache = Cache { env_of: first.env_of.clone(), ..Default::default() };
        let cached = check(&repo, &inputs, &cache);
        assert_eq!(cached.lacking.len(), 1, "{:?}", cached.lacking);
        // (the env's Component once, its Version once - not one per component - and a look for each of the three core
        // aspects workspace.jsonc names)
        assert_eq!(cached.loads, 5, "{cached:?}");
        // and with its tag resolved before and its Version known complete, only those looks
        let all = Cache { env_of: first.env_of.clone(), resolved: first.resolved.clone(), complete: first.complete.clone(), ..Default::default() };
        assert_eq!(check(&repo, &inputs, &all).loads, 3);
        // (only the core aspects workspace.jsonc names, which no scope has)
        let core: BTreeSet<String> = ["teambit.workspace/workspace", "teambit.workspace/variants", "teambit.envs/envs"].iter().map(|s| ComponentId::parse_scoped(s).0.object_hash()).collect();
        assert_eq!(cached.absent, core);
    }

    /// A tag configured that its local Component doesn't have yet: the stamp holds until that Component changes (gains
    /// the tag), then the check runs again.
    #[test]
    fn the_stamp_waits_for_a_tag_its_component_lacks() {
        let (_d, ws, repo, _) = synthetic(2, 2, 2);
        std::fs::create_dir_all(ws.root.join("comps/0")).unwrap();
        std::fs::write(ws.root.join("comps/0/component.json"), r#"{ "extensions": { "acme.envs/env@9.9.9": {} } }"#).unwrap();
        let i = inputs(&ws, &repo);
        let env = ComponentId::new("acme.envs", "env");
        let checked = check(&repo, &i, &Cache::default());
        assert!(checked.watch.contains_key(&env.object_hash()), "{checked:?}");
        let cache = Cache { key: i.key.clone(), absent: checked.absent, watch: checked.watch, ..Default::default() };
        assert!(cache.holds(&i.key, &repo));
        // the env's Component rewritten with the tag (an import of it)
        let path = repo.object_path(&env.object_hash());
        let mut m = ModelComponent::load(&repo, &env).unwrap().unwrap().value;
        m["versions"]["9.9.9"] = Value::String(crate::hash::sha1_hex(b"env-version"));
        std::fs::remove_file(&path).unwrap();
        repo.write(&RawObject::json(ObjectType::Component, env.object_hash(), &m).unwrap()).unwrap();
        assert!(!cache.holds(&i.key, &repo));
    }

    /// The stamp changes with what decides the set checked: .bitmap, workspace.jsonc, a component.json.
    #[test]
    fn the_stamp_follows_the_workspace_config() {
        let (_d, ws, repo, _) = synthetic(3, 2, 2);
        let k0 = inputs(&ws, &repo).key;
        assert_eq!(inputs(&ws, &repo).key, k0);
        std::fs::create_dir_all(ws.root.join("comps/1")).unwrap();
        std::fs::write(ws.root.join("comps/1/component.json"), r#"{ "extensions": { "acme.aspects/a@1.0.0": {} } }"#).unwrap();
        let k1 = inputs(&ws, &repo);
        assert_ne!(k1.key, k0);
        assert!(k1.configured.contains(&(ComponentId::new("acme.aspects", "a"), Some("1.0.0".into()))), "{:?}", k1.configured);
        std::fs::write(ws.root.join("workspace.jsonc"), "{}").unwrap();
        assert_ne!(inputs(&ws, &repo).key, k1.key);
    }

    fn timed<T>(f: impl FnOnce() -> T) -> (T, std::time::Duration) {
        let t = std::time::Instant::now();
        let v = f();
        (v, t.elapsed())
    }

    /// Timings on a large synthetic workspace (`cargo test -p bit-core --release --lib version_sources::tests::bench
    /// -- --ignored --nocapture`): 600 components of 500 versions each, on an env of 20,000 versions.
    #[test]
    #[ignore]
    fn bench_synthetic() {
        let (_d, ws, repo, _) = synthetic(600, 500, 20_000);
        bench(&ws, &repo);
    }

    /// The same timings on a real workspace, read-only (`BITX_BENCH_WS=<dir>`): nothing is fetched or written.
    #[test]
    #[ignore]
    fn bench_workspace() {
        let Some(dir) = std::env::var_os("BITX_BENCH_WS") else { return };
        let root = PathBuf::from(dir);
        let scope_path = crate::workspace::scope_path_for(&root);
        // (Repository::open writes only to finish an interrupted commit: none here)
        assert!(scope_path.join("objects").is_dir() && !scope_path.join("journal.json").exists(), "{}", scope_path.display());
        let ws = Workspace { root, scope_path: scope_path.clone(), caller_dir: None };
        let repo = Repository::open(&scope_path).unwrap();
        bench(&ws, &repo);
    }

    fn bench(ws: &Workspace, repo: &Repository) {
        let (inputs1, t_inputs) = timed(|| inputs(ws, repo));
        let (first, t_cold) = timed(|| check(repo, &inputs1, &Cache::default()));
        let cache = Cache { key: inputs1.key.clone(), absent: first.absent.clone(), env_of: first.env_of.clone(), complete: first.complete.clone(), resolved: first.resolved.clone(), watch: first.watch.clone(), ..Default::default() };
        let (second, t_warm) = timed(|| check(repo, &inputs1, &cache));
        let (hit, t_hit) = timed(|| {
            let i = inputs(ws, repo);
            cache.holds(&i.key, repo)
        });
        eprintln!(
            "{} components, {} configured ids, {} env/aspect versions checked, {} lacking, {} absent\n  inputs (the stamp): {t_inputs:?}\n  check, no cache: {t_cold:?}, {} objects read\n  check from the cache (.bitmap changed): {t_warm:?}, {} objects read\n  stamp hit (every run when nothing changed): {t_hit:?} (hit: {hit})",
            inputs1.components.len(),
            inputs1.configured.len(),
            first.complete.len() + first.lacking.len(),
            first.lacking.len(),
            first.absent.len(),
            first.loads,
            second.loads,
        );
        assert_eq!(second.lacking.len(), first.lacking.len());
        for l in &first.lacking {
            eprintln!("  lacking: {}@{} ({} files)", l.id, l.version, l.missing.len());
        }
    }
}
