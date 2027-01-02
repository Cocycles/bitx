//! Typed read access to Component (ModelComponent), Version and Lane objects.
//! The JSON `Value` is kept as the source of truth so unknown fields round-trip untouched.

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::hash::{is_hash, sha1_hex};
use crate::object::{ObjectType, RawObject};
use crate::repo::Repository;
use crate::semver::Semver;

/// `owner.scope/name` (scope may be empty for never-exported components).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComponentId {
    pub scope: String,
    pub name: String,
}

/// legacy isValidScopeName: `[$-_!a-z0-9]+`, with one optional `.` in the middle (`owner.scope`)
pub fn is_valid_scope_name(s: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "$-_!".contains(c));
    match s.split_once('.') {
        Some((a, b)) => ok(a) && ok(b),
        None => s.len() >= 2 && ok(s),
    }
}

/// legacy InvalidScopeName
pub fn ensure_valid_scope_name(s: &str) -> anyhow::Result<()> {
    if !is_valid_scope_name(s) {
        anyhow::bail!("\"{s}\" is invalid, component scope names can only contain alphanumeric, lowercase characters, and the following [\"-\", \"_\", \"$\", \"!\"]");
    }
    Ok(())
}

impl ComponentId {
    pub fn new(scope: impl Into<String>, name: impl Into<String>) -> Self {
        Self { scope: scope.into(), name: name.into() }
    }

    /// Parses `scope/name[@version]`; the scope is everything before the first `/` when it contains a dot.
    pub fn parse(s: &str) -> (Self, Option<String>) {
        let (id, version) = match s.rsplit_once('@') {
            Some((id, v)) if !id.is_empty() => (id, Some(v.to_string())),
            _ => (s, None),
        };
        match id.split_once('/') {
            Some((scope, name)) if scope.contains('.') => (Self::new(scope, name), version),
            _ => (Self::new("", id), version),
        }
    }

    /// Parses `scope/name[@version]` where the scope is known to be there (lane objects, lane history, remote
    /// listings): everything before the first `/`, dotted or not (legacy's default remote names have no dot).
    pub fn parse_scoped(s: &str) -> (Self, Option<String>) {
        let (id, version) = match s.rsplit_once('@') {
            Some((id, v)) if !id.is_empty() => (id, Some(v.to_string())),
            _ => (s, None),
        };
        match id.split_once('/') {
            Some((scope, name)) if !scope.is_empty() && !name.is_empty() => (Self::new(scope, name), version),
            _ => (Self::new("", id), version),
        }
    }

    /// The Component object's hash: sha1 of `scope/name` (just `name` without a scope).
    pub fn object_hash(&self) -> String {
        sha1_hex(self.to_string().as_bytes())
    }
}

impl std::fmt::Display for ComponentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.scope.is_empty() {
            write!(f, "{}", self.name)
        } else {
            write!(f, "{}/{}", self.scope, self.name)
        }
    }
}

pub struct ModelComponent {
    pub hash: String,
    pub value: Value,
}

impl ModelComponent {
    pub fn from_raw(obj: &RawObject) -> Result<Self> {
        if obj.kind != ObjectType::Component {
            return Err(anyhow!("object {} is a {}, not a Component", obj.hash, obj.kind.as_str()));
        }
        Ok(Self { hash: obj.hash.clone(), value: obj.json_value()? })
    }

    pub fn load(repo: &Repository, id: &ComponentId) -> Result<Option<Self>> {
        match repo.load(&id.object_hash())? {
            Some(o) => Ok(Some(Self::from_raw(&o)?)),
            None => Ok(None),
        }
    }

    pub fn id(&self) -> ComponentId {
        ComponentId::new(self.str("scope"), self.str("name"))
    }

    fn str(&self, key: &str) -> String {
        self.value[key].as_str().unwrap_or_default().to_string()
    }

    pub fn head(&self) -> Option<String> {
        self.value["head"].as_str().map(String::from)
    }

    pub fn deprecated(&self) -> bool {
        self.value["deprecated"].as_bool().unwrap_or(false)
    }

    /// `versions` tag → hash, in stored order.
    pub fn tags(&self) -> Vec<(String, String)> {
        map_pairs(&self.value["versions"])
    }

    pub fn orphaned_tags(&self) -> Vec<(String, String)> {
        map_pairs(&self.value["orphanedVersions"])
    }

    pub fn latest_tag(&self) -> Option<(String, String)> {
        self.tags()
            .into_iter()
            .filter_map(|(t, h)| Semver::parse(&t).map(|s| (s, t, h)))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, t, h)| (t, h))
    }

    /// The tag pointing at `hash`, if any.
    pub fn tag_of(&self, hash: &str) -> Option<String> {
        self.tags().into_iter().chain(self.orphaned_tags()).find(|(_, h)| h == hash).map(|(t, _)| t)
    }

    /// Version string (tag or snap hash) → Version object hash. `latest` / empty → head.
    pub fn resolve(&self, version: &str) -> Option<String> {
        if version.is_empty() || version == "latest" {
            return self.head().or_else(|| self.latest_tag().map(|(_, h)| h));
        }
        if is_hash(version) {
            return Some(version.to_string());
        }
        self.orphaned_tags().into_iter().chain(self.tags()).find(|(t, _)| t == version).map(|(_, h)| h)
    }

    /// Display form: the tag if the hash is tagged, else the hash.
    pub fn display_version(&self, hash: &str) -> String {
        self.tag_of(hash).unwrap_or_else(|| hash.to_string())
    }
}

/// A Component's `detachedHeads` (legacy objects/models/detach-heads.ts): `heads`, every detached head, the
/// current one included; `deleted`; `current`, the detached head the workspace is on, until the next regular
/// version. Reads the `{current, history}` shape older bitx wrote too (`history`: the heads before `current`).
#[derive(Default, Debug, PartialEq)]
pub struct DetachedHeads {
    pub heads: Vec<String>,
    pub deleted: Vec<String>,
    pub current: Option<String>,
}

impl DetachedHeads {
    /// From a Component object (`DetachedHeads.fromObject`).
    pub fn of(component: &Value) -> Self {
        let d = &component["detachedHeads"];
        let strs = |v: &Value| v.as_array().map(|a| a.iter().filter_map(|h| h.as_str().map(String::from)).collect::<Vec<_>>()).unwrap_or_default();
        let current = d["current"].as_str().map(String::from);
        let mut heads = strs(&d["heads"]);
        // (older bitx: `history`, then `current`)
        if d.get("heads").is_none() {
            for h in strs(&d["history"]).into_iter().chain(current.clone()) {
                if !heads.contains(&h) {
                    heads.push(h);
                }
            }
        }
        Self { heads, deleted: strs(&d["deleted"]), current }
    }

    /// `setHead`: `head` is the current detached head.
    pub fn set_head(&mut self, head: &str) {
        self.current = Some(head.to_string());
        self.heads.push(head.to_string());
    }

    /// `removeLocalHeads` (reset): the reset versions leave `heads`, and `current` when it's one of them.
    pub fn remove_local_heads(&mut self, removed: &std::collections::BTreeSet<String>) {
        self.heads.retain(|h| !removed.contains(h));
        if self.current.as_ref().is_some_and(|c| removed.contains(c)) {
            self.current = None;
        }
    }

    /// Writes it into `component` as legacy's `toObject` does: `{heads, deleted, current}`, the empty ones left out,
    /// and no `detachedHeads` at all when all are empty.
    pub fn write_to(&self, component: &mut Value) {
        let mut m = serde_json::Map::new();
        if !self.heads.is_empty() {
            m.insert("heads".into(), self.heads.clone().into());
        }
        if !self.deleted.is_empty() {
            m.insert("deleted".into(), self.deleted.clone().into());
        }
        if let Some(c) = &self.current {
            m.insert("current".into(), c.clone().into());
        }
        let Some(o) = component.as_object_mut() else { return };
        if m.is_empty() {
            o.shift_remove("detachedHeads");
        } else {
            o.insert("detachedHeads".into(), Value::Object(m));
        }
    }
}

fn map_pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
        .unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct VersionFile {
    pub relative_path: String,
    pub hash: String,
    pub name: String,
    pub test: bool,
}

pub struct Version {
    pub hash: String,
    pub value: Value,
}

impl Version {
    pub fn from_raw(obj: &RawObject) -> Result<Self> {
        if obj.kind != ObjectType::Version {
            return Err(anyhow!("object {} is a {}, not a Version", obj.hash, obj.kind.as_str()));
        }
        Ok(Self { hash: obj.hash.clone(), value: obj.json_value()? })
    }

    pub fn load(repo: &Repository, hash: &str) -> Result<Option<Self>> {
        match repo.load(hash)? {
            Some(o) => Ok(Some(Self::from_raw(&o)?)),
            None => Ok(None),
        }
    }

    pub fn files(&self) -> Vec<VersionFile> {
        self.value["files"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|f| VersionFile {
                        relative_path: f["relativePath"].as_str().unwrap_or_default().to_string(),
                        hash: f["file"].as_str().unwrap_or_default().to_string(),
                        name: f["name"].as_str().unwrap_or_default().to_string(),
                        test: f["test"].as_bool().unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn main_file(&self) -> Option<&str> {
        self.value["mainFile"].as_str()
    }

    /// The objects holding its dependency graph (`flattenedEdgesRef`, `dependenciesGraphRef`): Bit's runtime reads
    /// them to know the version is complete locally, and imports the version from its scope when they're missing.
    pub fn graph_refs(&self) -> Vec<String> {
        ["flattenedEdgesRef", "dependenciesGraphRef"].iter().filter_map(|k| self.value[*k].as_str().map(String::from)).collect()
    }

    pub fn parents(&self) -> Vec<String> {
        str_array(&self.value["parents"])
    }

    pub fn message(&self) -> &str {
        self.value["log"]["message"].as_str().unwrap_or_default()
    }

    pub fn author(&self) -> String {
        let log = &self.value["log"];
        match (log["username"].as_str(), log["email"].as_str()) {
            (Some(u), Some(e)) => format!("{u} <{e}>"),
            (Some(u), None) => u.to_string(),
            (None, Some(e)) => format!("<{e}>"),
            _ => String::new(),
        }
    }

    /// Epoch milliseconds (stored as a string).
    pub fn date_ms(&self) -> Option<i64> {
        let d = &self.value["log"]["date"];
        d.as_str().and_then(|s| s.parse().ok()).or_else(|| d.as_i64())
    }

    /// The env id from the `teambit.envs/envs` extension.
    pub fn env(&self) -> Option<String> {
        let exts = self.value["extensions"].as_array()?;
        let envs = exts.iter().find(|e| ext_id(e).as_deref() == Some("teambit.envs/envs"))?;
        envs["data"]["id"].as_str().or_else(|| envs["config"]["env"].as_str()).map(String::from)
    }

    /// Component dependencies as `scope/name@version` strings, (runtime, dev).
    pub fn component_dependencies(&self) -> (Vec<String>, Vec<String>) {
        (dep_ids(&self.value["dependencies"]), dep_ids(&self.value["devDependencies"]))
    }

    pub fn package_dependencies(&self) -> Vec<(String, String, &'static str)> {
        let mut out = Vec::new();
        for (key, kind) in [
            ("packageDependencies", "runtime"),
            ("devPackageDependencies", "dev"),
            ("peerPackageDependencies", "peer"),
        ] {
            for (k, v) in map_pairs(&self.value[key]) {
                out.push((k, v, kind));
            }
        }
        out
    }
}

pub fn ext_id(ext: &Value) -> Option<String> {
    if let Some(name) = ext["name"].as_str() {
        return Some(name.to_string());
    }
    let id = &ext["extensionId"];
    let name = id["name"].as_str()?;
    Some(match id["scope"].as_str() {
        Some(s) if !s.is_empty() => format!("{s}/{name}"),
        _ => name.to_string(),
    })
}

/// The component ids a Version records without a version where Bit requires one (legacy's validateVersionInstance,
/// which bit.cloud runs when it persists an export): its dependencies and dev dependencies, its inline flattened
/// dependencies and every component aspect (`extensionId`, e.g. a custom env). Each as `<field> <id>`; empty when the
/// Version is valid in this respect. bit.cloud fails such a Version only after it queued the export - holding the
/// scope's export queue - so a snap never writes one and an export never sends one.
pub fn unversioned_component_ids(v: &Value) -> Vec<String> {
    let id_of = |id: &Value| match id["scope"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => format!("{s}/{}", id["name"].as_str().unwrap_or_default()),
        None => id["name"].as_str().unwrap_or_default().to_string(),
    };
    let lacks = |id: &Value| id["version"].as_str().is_none_or(str::is_empty);
    let mut out = Vec::new();
    for (key, field) in [("dependencies", "dependency"), ("devDependencies", "dev dependency")] {
        for d in v[key].as_array().into_iter().flatten().filter(|d| lacks(&d["id"])) {
            out.push(format!("{field} {}", id_of(&d["id"])));
        }
    }
    for d in v["flattenedDependencies"].as_array().into_iter().flatten().filter(|d| lacks(d)) {
        out.push(format!("flattened dependency {}", id_of(d)));
    }
    for x in v["extensions"].as_array().into_iter().flatten().filter_map(|e| e.get("extensionId").filter(|x| x.is_object())).filter(|x| lacks(x)) {
        out.push(format!("aspect {}", id_of(x)));
    }
    out
}

fn dep_ids(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|d| {
                    let id = &d["id"];
                    let base = match id["scope"].as_str() {
                        Some(s) => format!("{s}/{}", id["name"].as_str().unwrap_or_default()),
                        None => id["name"].as_str().unwrap_or_default().to_string(),
                    };
                    match id["version"].as_str() {
                        Some(ver) => format!("{base}@{ver}"),
                        None => base,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn str_array(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Bit's component patterns (`crate::pattern`): ids, names and globs (`teambit.hope/*` one level,
/// `teambit.hope/**` any depth) matched against `scope/name` and the name alone, a `@version` suffix ignored;
/// comma-separated lists (`{a,b}` braces keep their commas), `!` exclusions and ` AND `, as `bitx pattern`
/// reads them. `$` state filters need the workspace (`deprecation::filter_ids`) and match nothing here.
pub fn matches_pattern(id: &ComponentId, pattern: &str) -> bool {
    crate::pattern::Pattern::parse(pattern).matches(id)
}

/// Whether the Version `hash` records its component's deletion (false when the scope doesn't have it).
pub(crate) fn head_is_deleted(repo: &Repository, hash: &str) -> bool {
    Version::load(repo, hash).ok().flatten().is_some_and(|v| is_deleted(&v))
}

/// Whether the Version `hash` records its component's deletion: None when the local scope can't say (the Version
/// isn't here, or can't be read) - for a guard that must not let an unknown through.
pub fn deleted_state(repo: &Repository, hash: &str) -> Option<bool> {
    Version::load(repo, hash).ok().flatten().map(|v| is_deleted(&v))
}

/// Whether a Version records its component's deletion (`teambit.component/remove` removed: true).
pub(crate) fn is_deleted(v: &Version) -> bool {
    v.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.component/remove") && e["config"]["removed"] == true)
}

/// A tag is either a version or an orphaned version, never both (legacy's model-component validation refuses to
/// persist such an object: "exists in orphanedVersions but it exists also in versions"). A version wins.
pub(crate) fn drop_orphans_that_are_versions(component: &mut Value) {
    let versions: std::collections::HashSet<String> = component["versions"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    if let Some(orphaned) = component.get_mut("orphanedVersions").and_then(|o| o.as_object_mut()) {
        orphaned.retain(|k, _| !versions.contains(k));
    }
}

/// Whether a Component has a tag in both `versions` and `orphanedVersions`.
pub(crate) fn has_orphans_that_are_versions(component: &Value) -> bool {
    let Some(orphaned) = component["orphanedVersions"].as_object() else { return false };
    component["versions"].as_object().is_some_and(|versions| orphaned.keys().any(|k| versions.contains_key(k)))
}

/// The component's VersionHistory object (hash, value), a new empty one when missing.
pub(crate) fn load_version_history(repo: &Repository, id: &ComponentId) -> Result<(String, Value)> {
    let hash = sha1_hex(format!("{id}:VersionHistory").as_bytes());
    let vh = match repo.load(&hash)? {
        Some(o) => o.json_value()?,
        None => serde_json::json!({ "name": id.name, "scope": id.scope, "versions": [], "graphCompleteRefs": [] }),
    };
    Ok((hash, vh))
}

/// A Version into a VersionHistory (legacy addFromVersionsObjects): `{hash, parents, unrelated?, squashed?}`,
/// an existing item's parents refreshed (a squash or merge rewrites them).
pub(crate) fn add_to_version_history(vh: &mut Value, hash: &str, version: &Value) -> Result<()> {
    let list = vh["versions"].as_array_mut().ok_or_else(|| anyhow!("malformed VersionHistory of {hash}"))?;
    let mut item = serde_json::Map::new();
    item.insert("hash".into(), serde_json::json!(hash));
    item.insert("parents".into(), version["parents"].clone());
    if let Some(h) = version["unrelated"].get("head").filter(|x| !x.is_null()) {
        item.insert("unrelated".into(), h.clone());
    }
    if let Some(p) = version["squashed"].get("previousParents").filter(|x| !x.is_null()) {
        item.insert("squashed".into(), p.clone());
    }
    match list.iter_mut().find(|x| x["hash"] == hash) {
        Some(x) => *x = Value::Object(item),
        None => list.push(Value::Object(item)),
    }
    Ok(())
}

/// The flattened dependencies of a Version (legacy loadFlattenedDependencies): `flattenedDependencies`, else the
/// object `flattenedDependenciesRef` points to.
pub(crate) fn flattened_deps(repo: &Repository, v: &Version) -> Result<Vec<(ComponentId, Option<String>)>> {
    let mut vals: Vec<Value> = v.value["flattenedDependencies"].as_array().cloned().unwrap_or_default();
    if let Some(r) = v.value["flattenedDependenciesRef"].as_str() {
        if let Some(o) = repo.load(r)? {
            vals = serde_json::from_slice(&o.body)?;
        }
    }
    Ok(vals
        .iter()
        .filter_map(|d| match d.as_str() {
            Some(s) => {
                let (id, ver) = ComponentId::parse_scoped(s);
                Some((id, ver))
            }
            None => Some((ComponentId::new(d["scope"].as_str()?, d["name"].as_str()?), d["version"].as_str().map(String::from))),
        })
        .collect())
}

pub(crate) const CURRENT_VERSION_SCHEMA: &str = "2.0.0";

/// A Version's env as `id@version` (the envs aspect's id, the version its extension entry pins).
pub(crate) fn env_of(v: &Value) -> Option<String> {
    env_of_extensions(v["extensions"].as_array()?)
}

pub(crate) fn env_of_extensions(exts: &[Value]) -> Option<String> {
    let id = exts.iter().find(|e| ext_id(e).as_deref() == Some("teambit.envs/envs"))?["data"]["id"].as_str()?.to_string();
    let ver = exts.iter().find_map(|e| {
        let x = &e["extensionId"];
        (x.is_object() && format!("{}/{}", x["scope"].as_str().unwrap_or_default(), x["name"].as_str().unwrap_or_default()) == id).then(|| x["version"].as_str().map(String::from)).flatten()
    });
    Some(match ver {
        Some(v) => format!("{id}@{v}"),
        None => id,
    })
}

/// A workspace component main has snaps for that the current lane doesn't (legacy's pending updates from main)
#[derive(Debug, Clone)]
pub struct PendingUpdate {
    pub id: ComponentId,
    /// snaps on main only
    pub main_ahead: usize,
    /// snaps on the lane only (> 0: diverged)
    pub lane_ahead: usize,
    /// the snaps on main only, and on the lane only (legacy's divergeData snapsOnTargetOnly / snapsOnSourceOnly)
    pub main_snaps: Vec<String>,
    pub lane_snaps: Vec<String>,
    /// the last snap both have, when diverged
    pub common: Option<String>,
    /// why the histories couldn't be compared
    pub error: Option<String>,
}

#[cfg(test)]
mod pattern_tests {
    use super::*;
    #[test]
    fn bit_patterns() {
        let id = ComponentId::new("teambit.hope", "actions/action-button");
        assert!(!matches_pattern(&id, "teambit.hope/*"));
        assert!(matches_pattern(&id, "teambit.hope/**"));
        assert!(matches_pattern(&id, "teambit.hope/actions/*"));
        assert!(matches_pattern(&id, "actions/*"));
        assert!(matches_pattern(&id, "actions/action-button"));
        assert!(matches_pattern(&id, "teambit.hope/actions/action-button@1.0.0"));
        assert!(matches_pattern(&ComponentId::new("teambit.hope", "hope"), "teambit.hope/*"));
    }

    #[test]
    fn multi_term_patterns() {
        let id = ComponentId::new("acme.design", "actions/action-button");
        let other = ComponentId::new("acme.web", "pages/home");
        // A list matches any of its terms.
        assert!(matches_pattern(&id, "acme.web/pages/home, acme.design/actions/action-button"));
        assert!(matches_pattern(&other, "acme.web/pages/home, acme.design/actions/action-button"));
        assert!(!matches_pattern(&ComponentId::new("acme.design", "ui/card"), "acme.web/**,acme.design/actions/*"));
        // `!` terms exclude, alone or after includes.
        assert!(!matches_pattern(&id, "**, !acme.design/actions/action-button"));
        assert!(matches_pattern(&other, "**, !acme.design/actions/action-button"));
        assert!(!matches_pattern(&id, "!acme.design/**"));
        assert!(matches_pattern(&other, "!acme.design/**"));
        // AND narrows a term; braces keep their commas.
        assert!(matches_pattern(&id, "acme.design/** AND actions/*"));
        assert!(!matches_pattern(&other, "acme.web/** AND actions/*"));
        assert!(matches_pattern(&id, "acme.design/{actions,ui}/**"));
        assert!(!matches_pattern(&other, "acme.design/{actions,ui}/**"));
        // State filters need the workspace.
        assert!(!matches_pattern(&id, "$modified"));
    }
}

#[cfg(test)]
mod unversioned_ids_tests {
    use super::*;
    use serde_json::json;

    /// what legacy's validateVersionInstance refuses ("… does not have a version"): a component aspect (a custom env
    /// configured without its version), a dependency, a flattened dependency; core aspects (`name` only) are fine
    #[test]
    fn component_ids_without_a_version_are_found() {
        let ok = json!({
            "dependencies": [{ "id": { "scope": "org.s", "name": "b", "version": "1.0.0" } }],
            "devDependencies": [],
            "flattenedDependencies": [{ "scope": "org.s", "name": "b", "version": "1.0.0" }, { "scope": "org.envs", "name": "my-env", "version": "2.0.0" }],
            "extensions": [{ "name": "teambit.envs/envs", "config": { "env": "org.envs/my-env" }, "data": {} }, { "extensionId": { "scope": "org.envs", "name": "my-env", "version": "2.0.0" }, "config": {}, "data": {} }],
        });
        assert!(unversioned_component_ids(&ok).is_empty());
        let bad = json!({
            "dependencies": [{ "id": { "scope": "org.s", "name": "b" } }],
            "devDependencies": [{ "id": { "scope": "org.s", "name": "c", "version": "" } }],
            "flattenedDependencies": [{ "scope": "org.s", "name": "b" }],
            "extensions": [{ "extensionId": { "scope": "org.envs", "name": "my-env", "version": null }, "config": {}, "data": {} }],
        });
        assert_eq!(unversioned_component_ids(&bad), ["dependency org.s/b", "dev dependency org.s/c", "flattened dependency org.s/b", "aspect org.envs/my-env"]);
    }
}

#[cfg(test)]
mod detached_heads_tests {
    use super::*;
    use serde_json::json;

    /// legacy's toObject: `{heads, deleted, current}`, `heads` with the current one, empty ones left out
    #[test]
    fn writes_legacy_shape() {
        let mut c = json!({ "name": "a", "head": "h" });
        let mut d = DetachedHeads::of(&c);
        d.set_head("x1");
        d.set_head("x2");
        d.write_to(&mut c);
        assert_eq!(serde_json::to_string(&c["detachedHeads"]).unwrap(), r#"{"heads":["x1","x2"],"current":"x2"}"#);
        let mut d = DetachedHeads::of(&c);
        d.current = None;
        d.write_to(&mut c);
        assert_eq!(c["detachedHeads"], json!({ "heads": ["x1", "x2"] }));
        let mut d = DetachedHeads::of(&c);
        d.remove_local_heads(&["x1".to_string(), "x2".to_string()].into());
        d.write_to(&mut c);
        assert!(c.get("detachedHeads").is_none(), "{c}");
    }

    /// older bitx wrote `{current, history}`: `history` and `current` are the heads
    #[test]
    fn reads_older_bitx_shape() {
        let c = json!({ "detachedHeads": { "current": "x2", "history": ["x1"] } });
        assert_eq!(DetachedHeads::of(&c), DetachedHeads { heads: vec!["x1".into(), "x2".into()], deleted: vec![], current: Some("x2".into()) });
        let c = json!({ "detachedHeads": { "heads": ["x1", "x2"], "deleted": ["x0"], "current": "x2" } });
        assert_eq!(DetachedHeads::of(&c), DetachedHeads { heads: vec!["x1".into(), "x2".into()], deleted: vec!["x0".into()], current: Some("x2".into()) });
    }
}
