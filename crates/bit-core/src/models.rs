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
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "$-_!".contains(c))
    };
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
        Self {
            scope: scope.into(),
            name: name.into(),
        }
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
            Some((scope, name)) if !scope.is_empty() && !name.is_empty() => {
                (Self::new(scope, name), version)
            }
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
            return Err(anyhow!(
                "object {} is a {}, not a Component",
                obj.hash,
                obj.kind.as_str()
            ));
        }
        Ok(Self {
            hash: obj.hash.clone(),
            value: obj.json_value()?,
        })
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
        self.tags()
            .into_iter()
            .chain(self.orphaned_tags())
            .find(|(_, h)| h == hash)
            .map(|(t, _)| t)
    }

    /// Version string (tag or snap hash) → Version object hash. `latest` / empty → head.
    pub fn resolve(&self, version: &str) -> Option<String> {
        if version.is_empty() || version == "latest" {
            return self.head().or_else(|| self.latest_tag().map(|(_, h)| h));
        }
        if is_hash(version) {
            return Some(version.to_string());
        }
        self.orphaned_tags()
            .into_iter()
            .chain(self.tags())
            .find(|(t, _)| t == version)
            .map(|(_, h)| h)
    }

    /// Display form: the tag if the hash is tagged, else the hash.
    pub fn display_version(&self, hash: &str) -> String {
        self.tag_of(hash).unwrap_or_else(|| hash.to_string())
    }
}

fn map_pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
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
            return Err(anyhow!(
                "object {} is a {}, not a Version",
                obj.hash,
                obj.kind.as_str()
            ));
        }
        Ok(Self {
            hash: obj.hash.clone(),
            value: obj.json_value()?,
        })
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
        d.as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| d.as_i64())
    }

    /// The env id from the `teambit.envs/envs` extension.
    pub fn env(&self) -> Option<String> {
        let exts = self.value["extensions"].as_array()?;
        let envs = exts
            .iter()
            .find(|e| ext_id(e).as_deref() == Some("teambit.envs/envs"))?;
        envs["data"]["id"]
            .as_str()
            .or_else(|| envs["config"]["env"].as_str())
            .map(String::from)
    }

    /// Component dependencies as `scope/name@version` strings, (runtime, dev).
    pub fn component_dependencies(&self) -> (Vec<String>, Vec<String>) {
        (
            dep_ids(&self.value["dependencies"]),
            dep_ids(&self.value["devDependencies"]),
        )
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
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Bit's component patterns: `teambit.hope/*` (one level), `teambit.hope/**` (any depth), a name or a
/// full id; matched against `scope/name` and the name alone. A `@version` suffix is ignored.
pub fn matches_pattern(id: &ComponentId, pattern: &str) -> bool {
    let p = match pattern.rfind('@').filter(|i| *i > 0) {
        Some(i) => &pattern[..i],
        None => pattern,
    };
    let full = id.to_string();
    if !p.contains(['*', '?', '[']) {
        return p == full || p == id.name;
    }
    match globset::GlobBuilder::new(p).literal_separator(true).build() {
        Ok(g) => {
            let m = g.compile_matcher();
            m.is_match(&full) || m.is_match(&id.name)
        }
        Err(_) => false,
    }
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
        assert!(matches_pattern(
            &id,
            "teambit.hope/actions/action-button@1.0.0"
        ));
        assert!(matches_pattern(
            &ComponentId::new("teambit.hope", "hope"),
            "teambit.hope/*"
        ));
    }
}
