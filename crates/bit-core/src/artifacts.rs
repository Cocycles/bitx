//! `bitx artifacts <pattern>` (legacy `bit artifacts`): what the build pipeline recorded for components'
//! versions (compiled files, schema, package tar…) - the builder data of each Version, refreshed from the
//! remote first (a remote build adds it after the snap) - listed by aspect and task, or saved (`out_dir`).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Result};

use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

pub struct Artifact {
    /// the task's aspect (`teambit.compilation/compiler`)
    pub aspect: String,
    pub task: String,
    /// the artifact definition's name (`dist`)
    pub name: String,
    /// (relative path, file hash; None when stored outside the scope)
    pub files: Vec<(String, Option<String>)>,
}

pub struct ComponentArtifacts {
    /// with the version
    pub id: String,
    pub artifacts: Vec<Artifact>,
}

pub struct Filters<'a> {
    pub aspect: Option<&'a str>,
    pub task: Option<&'a str>,
    /// a glob on the files' relative paths
    pub files: Option<&'a str>,
}

/// The matching components' artifacts at their workspace versions; `out_dir`: their files saved there too, a
/// directory per component. Returns (the artifacts, files saved).
pub fn artifacts(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    pattern: &str,
    f: &Filters,
    out_dir: Option<&Path>,
) -> Result<(Vec<ComponentArtifacts>, usize)> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let lane = bitmap.lane_id();
    let files_glob = f
        .files
        .map(|g| globset::Glob::new(g).map(|g| g.compile_matcher()))
        .transpose()?;
    // the versions, refreshed by scope
    let mut versions: Vec<(ComponentId, String)> = Vec::new();
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in &ids {
        let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) else {
            continue;
        };
        let Some(h) = ModelComponent::load(&repo, id)?.and_then(|m| m.resolve(e.version())) else {
            continue;
        };
        if !id.scope.is_empty() {
            by_scope
                .entry(id.scope.clone())
                .or_default()
                .push(h.clone());
        }
        versions.push((id.clone(), h));
    }
    for (scope, hashes) in &by_scope {
        // offline (or not exported yet): what the local scope has
        let _ = crate::import::fetch_objects_into(&repo, remote, scope, lane.as_deref(), hashes);
    }
    let mut out = Vec::new();
    let mut saved = 0;
    for (id, hash) in versions {
        let Some(v) = Version::load(&repo, &hash)? else {
            continue;
        };
        let builder = v.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some("teambit.pipelines/builder"))
            .cloned();
        let mut list = Vec::new();
        for a in builder
            .as_ref()
            .and_then(|b| b["data"]["artifacts"].as_array())
            .into_iter()
            .flatten()
        {
            let aspect = a["task"]["id"].as_str().unwrap_or_default().to_string();
            let task = a["task"]["name"].as_str().unwrap_or_default().to_string();
            if f.aspect.is_some_and(|x| x != aspect) || f.task.is_some_and(|x| x != task) {
                continue;
            }
            let files: Vec<(String, Option<String>)> = a["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| {
                    Some((
                        x["relativePath"].as_str()?.to_string(),
                        x["file"].as_str().map(String::from),
                    ))
                })
                .filter(|(p, _)| files_glob.as_ref().is_none_or(|g| g.is_match(p)))
                .collect();
            if files.is_empty() && files_glob.is_some() {
                continue;
            }
            list.push(Artifact {
                aspect,
                task,
                name: a["name"].as_str().unwrap_or_default().to_string(),
                files,
            });
        }
        let display = format!(
            "{id}@{}",
            ModelComponent::load(&repo, &id)?
                .map(|m| m.display_version(&hash))
                .unwrap_or(hash.clone())
        );
        if let Some(dir) = out_dir {
            // one directory per component (its id without the version, slashes as _)
            let comp_dir = dir.join(id.to_string().replace(['/', '\\'], "_"));
            let missing: Vec<String> = list
                .iter()
                .flat_map(|a| a.files.iter().filter_map(|(_, h)| h.clone()))
                .filter(|h| !repo.has(h))
                .collect();
            if !missing.is_empty() && !id.scope.is_empty() {
                crate::import::fetch_objects_into(
                    &repo,
                    remote,
                    &id.scope,
                    lane.as_deref(),
                    &missing,
                )?;
            }
            for (rel, h) in list.iter().flat_map(|a| a.files.iter()) {
                if rel.split(['/', '\\']).any(|p| p == "..") || Path::new(rel).is_absolute() {
                    bail!("refusing to write artifact \"{rel}\" for {id}: unsafe path");
                }
                let Some(h) = h else { continue };
                let Some(obj) = repo.load(h)? else { continue };
                let path = comp_dir.join(rel);
                if let Some(p) = path.parent() {
                    std::fs::create_dir_all(p)?;
                }
                std::fs::write(&path, &obj.body)?;
                saved += 1;
            }
        }
        out.push(ComponentArtifacts {
            id: display,
            artifacts: list,
        });
    }
    Ok((out, saved))
}
