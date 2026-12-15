//! A bare scope (a `file://` remote) as a package registry for its components, the way bit.cloud's registry serves
//! its scopes' components: install asks it before any npm registry. A package name a scope's component owns (its
//! recorded package name, else the default naming) is answered from the scope's objects alone: each built version -
//! a tag as its semver, a snap as `0.0.0-<hash>` - is the package tarball the build pipeline stored with it
//! (`local_build::PACK_ARTIFACT`, what `tag --build` and Ripple store), served byte for byte, its metadata read from
//! the tarball's own package.json. A version that wasn't built isn't offered, and a package a scope owns never falls
//! through to npm or bit.cloud. Nothing here talks to a network and nothing is built: this is the serving half (a
//! scope server can answer the same way).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, Result};
use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha512};

use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;

/// The package names the workspace's (and the global) file remotes serve, and their metadata read in this run.
pub struct ScopePackages {
    /// the scopes served: the workspace's (and the global) file remotes, or a fixed list (a scope server's own scope)
    source: Source,
    /// package name → the component that owns it; built on the first lookup
    names: OnceLock<HashMap<String, ScopeComponent>>,
    /// package name → its packument (built versions only)
    packuments: Mutex<HashMap<String, Arc<Value>>>,
}

enum Source {
    /// the file remotes of the workspace at this root
    Workspace(PathBuf),
    /// these scopes: (name, dir)
    Scopes(Vec<(String, PathBuf)>),
}

struct ScopeComponent {
    dir: PathBuf,
    scope: String,
    id: ComponentId,
}

pub struct Packed {
    pub integrity: String,
    pub bytes: Vec<u8>,
}

impl ScopePackages {
    pub fn new(ws_root: &Path) -> Self {
        Self {
            source: Source::Workspace(ws_root.to_path_buf()),
            names: OnceLock::new(),
            packuments: Mutex::new(HashMap::new()),
        }
    }

    /// The packages of one scope directory, named `scope` (`bitx scope serve`'s npm registry).
    pub fn of_scope(scope: &str, dir: &Path) -> Self {
        Self {
            source: Source::Scopes(vec![(scope.to_string(), dir.to_path_buf())]),
            names: OnceLock::new(),
            packuments: Mutex::new(HashMap::new()),
        }
    }

    /// Every package name the scopes serve.
    pub fn names_served(&self) -> Vec<String> {
        let mut out: Vec<String> = self.names().keys().cloned().collect();
        out.sort();
        out
    }

    fn names(&self) -> &HashMap<String, ScopeComponent> {
        self.names.get_or_init(|| {
            let mut out = HashMap::new();
            let mut remotes: Vec<(String, PathBuf)> = match &self.source {
                Source::Workspace(root) => {
                    crate::file_remote::remotes_at(root).into_iter().collect()
                }
                Source::Scopes(list) => list.clone(),
            };
            remotes.sort();
            for (scope, dir) in remotes {
                // (a remote that isn't a readable scope serves nothing)
                let Ok(repo) = Repository::open(&dir) else {
                    continue;
                };
                for id in index_ids(&dir) {
                    let Some(model) = ModelComponent::load(&repo, &id).ok().flatten() else {
                        continue;
                    };
                    let head = model.head().or_else(|| model.latest_tag().map(|(_, h)| h));
                    let version = head.and_then(|h| Version::load(&repo, &h).ok().flatten());
                    let name = version
                        .as_ref()
                        .and_then(super::recorded_package_name)
                        .unwrap_or_else(|| crate::deps::detect::component_package_name(&id));
                    out.entry(name).or_insert(ScopeComponent {
                        dir: dir.clone(),
                        scope: scope.clone(),
                        id,
                    });
                }
            }
            out
        })
    }

    /// Whether a file remote's component owns the package `name`.
    pub fn owns(&self, name: &str) -> bool {
        self.names().contains_key(name)
    }

    /// The package's registry metadata (a packument: `versions` with their `dist.integrity`, `dist-tags`): its built
    /// versions. None when no file remote owns the name.
    pub fn packument(&self, name: &str) -> Result<Option<Arc<Value>>> {
        let Some(c) = self.names().get(name) else {
            return Ok(None);
        };
        if let Some(p) = self.packuments.lock().unwrap().get(name) {
            return Ok(Some(p.clone()));
        }
        let repo = Repository::open(&c.dir)?;
        let model = ModelComponent::load(&repo, &c.id)?
            .ok_or_else(|| anyhow!("{} is no longer in {}", c.id, url(&c.dir)))?;
        let mut versions = Map::new();
        let mut built_tags = Vec::new();
        for (version, hash) in package_versions(&repo, &c.dir, &model) {
            let Some(v) = Version::load(&repo, &hash)? else {
                continue;
            };
            let Some(tgz) = crate::local_build::stored_tarball(&repo, &v)? else {
                continue;
            };
            let mut entry = crate::local_build::tarball_manifest(&tgz)
                .unwrap_or_else(|| json!({ "name": name, "version": version }));
            entry["dist"] = json!({ "integrity": integrity_of(&tgz) });
            if !version.starts_with("0.0.0-") {
                built_tags.push(version.clone());
            }
            versions.insert(version, entry);
        }
        // npm's `latest`: the highest built tag, else the head when it's a built snap
        let latest = built_tags
            .iter()
            .filter_map(|t| crate::semver::Semver::parse(t).map(|s| (s, t)))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, t)| t.clone())
            .or_else(|| {
                model
                    .head()
                    .map(|h| format!("0.0.0-{h}"))
                    .filter(|v| versions.contains_key(v))
            });
        let mut meta = json!({ "name": name, "versions": versions, "dist-tags": {} });
        if let Some(l) = latest {
            meta["dist-tags"]["latest"] = json!(l);
        }
        let meta = Arc::new(meta);
        self.packuments
            .lock()
            .unwrap()
            .insert(name.to_string(), meta.clone());
        Ok(Some(meta))
    }

    /// The integrity of `name@version`'s tarball. None when no file remote owns the name; an error when that version
    /// wasn't built.
    pub fn integrity(&self, name: &str, version: &str) -> Result<Option<String>> {
        let Some(meta) = self.packument(name)? else {
            return Ok(None);
        };
        match meta["versions"][version]["dist"]["integrity"].as_str() {
            Some(i) => Ok(Some(i.to_string())),
            None => Err(anyhow!(self.not_built(name, version).unwrap_or_default())),
        }
    }

    /// `name@version`'s tarball, as the scope stores it. None when no file remote owns the name; an error when that
    /// version wasn't built.
    pub fn tarball(&self, name: &str, version: &str) -> Result<Option<Packed>> {
        let Some(c) = self.names().get(name) else {
            return Ok(None);
        };
        let repo = Repository::open(&c.dir)?;
        let model = ModelComponent::load(&repo, &c.id)?
            .ok_or_else(|| anyhow!("{} is no longer in {}", c.id, url(&c.dir)))?;
        let bytes = match version_hash(&repo, &model, version)
            .map(|h| Version::load(&repo, &h))
            .transpose()?
            .flatten()
        {
            Some(v) => crate::local_build::stored_tarball(&repo, &v)?,
            None => None,
        };
        let bytes =
            bytes.ok_or_else(|| anyhow!(self.not_built(name, version).unwrap_or_default()))?;
        Ok(Some(Packed {
            integrity: integrity_of(&bytes),
            bytes,
        }))
    }

    /// Why `name@spec` (a version or a range) of a package a file remote owns can't be installed: that version isn't
    /// built, or no built version satisfies it. None when no file remote owns the name.
    pub fn not_built(&self, name: &str, spec: &str) -> Option<String> {
        let c = self.names().get(name)?;
        let exists = Repository::open(&c.dir)
            .ok()
            .and_then(|repo| {
                ModelComponent::load(&repo, &c.id)
                    .ok()
                    .flatten()
                    .and_then(|m| version_hash(&repo, &m, spec))
            })
            .is_some();
        Some(if exists {
            format!(
                "{name}@{spec} is in scope {} ({}) but wasn't built: tag it with --build",
                c.scope,
                url(&c.dir)
            )
        } else {
            format!("{name}@{spec}: no built version of {} in scope {} ({}) satisfies it (versions are installable once built: tag with --build)", c.id, c.scope, url(&c.dir))
        })
    }
}

fn url(dir: &Path) -> String {
    format!("file://{}", dir.display())
}

fn integrity_of(bytes: &[u8]) -> String {
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes))
    )
}

/// The component ids in a scope's index.json.
fn index_ids(dir: &Path) -> Vec<ComponentId> {
    let index: Value = std::fs::read_to_string(dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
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

/// A package version back to its Version hash: a tag, or a snap's `0.0.0-<hash>`.
fn version_hash(repo: &Repository, model: &ModelComponent, version: &str) -> Option<String> {
    if let Some(hash) = version
        .strip_prefix("0.0.0-")
        .filter(|h| crate::hash::is_hash(h))
    {
        return repo.has(hash).then(|| hash.to_string());
    }
    model
        .tags()
        .into_iter()
        .chain(model.orphaned_tags())
        .find(|(t, _)| t == version)
        .map(|(_, h)| h)
}

/// Every version the scope has of a component, as (package version, Version hash): its tags, and the snaps (untagged
/// versions) on main's history and on the scope's lanes, walked from their heads.
fn package_versions(
    repo: &Repository,
    dir: &Path,
    model: &ModelComponent,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = model
        .tags()
        .into_iter()
        .filter(|(_, h)| !h.is_empty())
        .collect();
    let tagged: HashSet<String> = out.iter().map(|(_, h)| h.clone()).collect();
    let mut stack: Vec<String> = model.head().into_iter().collect();
    if let Ok(lanes) = crate::file_remote::list_lanes(dir, &[]) {
        let id = model.id();
        stack.extend(
            lanes
                .into_iter()
                .flat_map(|(_, comps)| comps)
                .filter(|(c, _)| *c == id)
                .map(|(_, h)| h),
        );
    }
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(h) = stack.pop() {
        // (a long history is bounded: the newest snaps are the ones installs ask for)
        if seen.len() >= 2000 || !seen.insert(h.clone()) {
            continue;
        }
        let Some(v) = Version::load(repo, &h).ok().flatten() else {
            continue;
        };
        if !tagged.contains(&h) {
            out.push((format!("0.0.0-{h}"), h.clone()));
        }
        stack.extend(v.parents());
    }
    out
}
