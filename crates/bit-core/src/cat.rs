//! `bitx cat <id>[@version]` (legacy `bit cat`, scopes/component/component/cat): a component's source files and
//! its configuration (env, dependencies by lifecycle) at a version. A workspace component without a version (or
//! at its .bitmap version) is read from the filesystem, as legacy's workspace host loads it; any other version
//! from the local scope (fetched from the component's remote when the scope lacks it).

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

pub struct CatComponent {
    pub id: ComponentId,
    /// the version shown (a tag or a snap hash); None for a new component
    pub version: Option<String>,
    /// (relative path, content), in the Version's order
    pub files: Vec<(String, Vec<u8>)>,
    /// legacy's getConfig: `env`, then `dependencies` / `devDependencies` / `peerDependencies` (package name →
    /// version), each only when there is one
    pub config: serde_json::Map<String, Value>,
}

impl CatComponent {
    /// The file at `path` (relative to the component's root); legacy's error lists the available ones.
    pub fn file(&self, path: &str) -> Result<&(String, Vec<u8>)> {
        let wanted = path.replace('\\', "/");
        self.files
            .iter()
            .find(|(p, _)| *p == wanted)
            .ok_or_else(|| {
                let available: Vec<&str> = self.files.iter().map(|(p, _)| p.as_str()).collect();
                anyhow!(
                    "file \"{path}\" not found in component. available files: {}",
                    available.join(", ")
                )
            })
    }
}

pub fn cat(ws: &Workspace, id_str: &str) -> Result<CatComponent> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path).ok();
    let (wanted, wanted_version) = ComponentId::parse(id_str);
    let entry = crate::show::find_entry(ws, &bitmap.entries, id_str);
    if let Some(entry) = entry.filter(|e| {
        wanted_version.as_deref().is_none_or(|v| v == e.version())
            && ws.root.join(e.root_dir()).is_dir()
    }) {
        let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
        let ignore = WorkspaceIgnore::new(&ws.root, false)?;
        let root_dirs: Vec<String> = bitmap
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .collect();
        let id = entry.id();
        let model = repo
            .as_ref()
            .and_then(|r| ModelComponent::load(r, &id).ok().flatten());
        let b = crate::show::build_from_workspace(
            &ctx,
            &ignore,
            &root_dirs,
            entry,
            repo.as_ref(),
            model.as_ref(),
        )?;
        let mut files = Vec::new();
        for f in &b.files {
            files.push((
                f.relative_path.clone(),
                crate::workspace::files::normalize_eol(std::fs::read(&f.abs)?),
            ));
        }
        let version =
            (!entry.is_new() && !entry.version().is_empty()).then(|| entry.version().to_string());
        return Ok(CatComponent {
            id,
            version,
            files,
            config: config_of(&b.value),
        });
    }

    // the local scope: an id the workspace doesn't have, or another version of one it has
    let repo = repo.ok_or_else(|| anyhow!("no local scope here"))?;
    let in_scope = |c: &ComponentId| ModelComponent::load(&repo, c).ok().flatten().is_some();
    let id = match entry.map(|e| e.id()) {
        Some(id) => id,
        None => match (wanted.scope.is_empty(), wanted.name.split_once('/')) {
            (true, Some((scope, name))) if in_scope(&ComponentId::new(scope, name)) => {
                ComponentId::new(scope, name)
            }
            (true, _) => match ws
                .default_scope()?
                .map(|s| ComponentId::new(&s, &wanted.name))
            {
                Some(c) if in_scope(&c) => c,
                _ => wanted.clone(),
            },
            _ => wanted.clone(),
        },
    };
    let model = ModelComponent::load(&repo, &id)?
        .ok_or_else(|| anyhow!("component \"{id_str}\" was not found"))?;
    let hash = match wanted_version.as_deref() {
        Some(v) => model
            .resolve(v)
            .ok_or_else(|| anyhow!("component \"{id}\" has no version {v}"))?,
        None => model
            .head()
            .ok_or_else(|| anyhow!("component \"{id}\" has no versions"))?,
    };
    // a Version (or its files) the local scope lacks: from the component's remote, as legacy imports it
    crate::checkout::ensure_version(&repo, &crate::remote::Remote::new(), &id, &hash)?;
    let v = Version::load(&repo, &hash)?
        .ok_or_else(|| anyhow!("Version {hash} of {id} isn't in the local scope"))?;
    let mut files = Vec::new();
    for f in v.files() {
        files.push((f.relative_path, repo.load_required(&f.hash)?.body));
    }
    Ok(CatComponent {
        id: id.clone(),
        version: Some(model.tag_of(&hash).unwrap_or(hash)),
        files,
        config: config_of(&v.value),
    })
}

/// legacy's CatCmd.getConfig from a Version: the env (teambit.envs/envs config `env`, else data `id`) and the
/// dependency-resolver's dependencies as a manifest - components by package name - grouped by lifecycle.
fn config_of(version: &Value) -> serde_json::Map<String, Value> {
    let ext = |name: &str| {
        version["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some(name))
    };
    let mut out = serde_json::Map::new();
    if let Some(env) = ext("teambit.envs/envs").and_then(|e| {
        e["config"]["env"]
            .as_str()
            .or_else(|| e["data"]["id"].as_str())
    }) {
        out.insert("env".into(), env.into());
    }
    let mut groups: BTreeMap<&str, serde_json::Map<String, Value>> = BTreeMap::new();
    let deps = ext("teambit.dependencies/dependency-resolver")
        .and_then(|e| e["data"]["dependencies"].as_array().cloned())
        .unwrap_or_default();
    for d in &deps {
        let section = match d["lifecycle"].as_str() {
            Some("dev") => "devDependencies",
            Some("peer") => "peerDependencies",
            _ => "dependencies",
        };
        let name = if d["__type"] == "component" {
            d["packageName"].as_str().or_else(|| d["id"].as_str())
        } else {
            d["id"].as_str()
        };
        let Some(name) = name else { continue };
        let version = d["version"].as_str().unwrap_or_default();
        groups
            .entry(section)
            .or_default()
            .insert(name.to_string(), version.into());
    }
    for section in ["dependencies", "devDependencies", "peerDependencies"] {
        if let Some(m) = groups.remove(section) {
            out.insert(section.into(), Value::Object(m));
        }
    }
    out
}
