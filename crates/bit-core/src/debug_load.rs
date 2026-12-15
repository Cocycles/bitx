//! `bit debug-load <id>` (legacy scopes/workspace/workspace/debug-load.cmd.ts): load a workspace component and explain
//! how it loaded - the load stages with their timings, the config sources each of its extensions came from (and the one
//! that won the merge), its env and the source that set it, and its issues.
//!
//! bitx's stages are its own (no component cache, so nothing is a cache hit); the sources are legacy's
//! ExtensionsOrigin names, in the merge's precedence order: BitmapFile, ConfigMerge, ComponentJsonFile, ModelSpecific,
//! WorkspaceVariants, ModelNonSpecific.

use std::time::Instant;

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use crate::fs_version::{from_filesystem, WorkspaceContext};
use crate::models::{ext_id, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::Workspace;

const ENVS_ASPECT: &str = "teambit.envs/envs";

pub struct ExtensionSource {
    pub extension_id: String,
    pub winner: Option<&'static str>,
    pub also_in: Vec<&'static str>,
}

pub struct DebugLoad {
    pub id: String,
    /// `{ name, attributes, durationMs, children }`
    pub trace: Value,
    pub extension_sources: Vec<ExtensionSource>,
    pub env_id: Option<String>,
    pub env_origin: Option<&'static str>,
    /// (type, data)
    pub issues: Vec<(&'static str, Vec<String>)>,
}

fn span(name: &str, attributes: Value, start: Instant, children: Vec<Value>) -> Value {
    let ms = (start.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    json!({ "name": name, "attributes": attributes, "durationMs": ms, "children": children })
}

fn bare(id: &str) -> &str {
    // a scoped package-like id (`@scope/name@1.0.0`) keeps its leading `@`
    match id.get(1..).and_then(|rest| rest.find('@')) {
        Some(i) => &id[..i + 1],
        None => id,
    }
}

/// Each config source's extensions, in precedence order: (origin, [(extension id, config)]).
fn sources(
    ctx: &WorkspaceContext,
    ws: &Workspace,
    entry: &crate::workspace::BitMapEntry,
    model: Option<&Version>,
) -> Result<Vec<(&'static str, Vec<(String, Value)>)>> {
    let id = entry.id();
    let map_list = |m: &Map<String, Value>| {
        m.iter()
            .filter(|(k, _)| !crate::fs_version::VARIANT_INTERNAL_FIELDS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<Vec<_>>()
    };
    let mut out: Vec<(&'static str, Vec<(String, Value)>)> = Vec::new();
    if let Some(c) = entry.config() {
        out.push(("BitmapFile", map_list(c)));
    }
    if let Some(Ok(mc)) = ctx.merge_configs.get(&id) {
        out.push(("ConfigMerge", map_list(mc)));
    }
    let component_json =
        crate::component_json::ComponentJson::load(&ws.root.join(entry.root_dir()))?;
    if let Some(cj) = &component_json {
        out.push(("ComponentJsonFile", map_list(&cj.extensions)));
    }
    let model_exts: Vec<&Value> = model
        .and_then(|m| m.value["extensions"].as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let model_list = |specific: bool| -> Vec<(String, Value)> {
        model_exts
            .iter()
            .filter(|e| (e["config"]["__specific"] == true) == specific)
            .filter_map(|e| ext_id(e).map(|i| (i, e["config"].clone())))
            .collect()
    };
    out.push(("ModelSpecific", model_list(true)));
    // the variants, most specific first, down to one that stops propagating; none when component.json stops it
    let mut variants: Vec<(String, Value)> = Vec::new();
    let mut propagate = component_json.as_ref().is_none_or(|c| c.propagate);
    if propagate {
        for v in ctx
            .matching_variants(&id, entry.root_dir())
            .into_iter()
            .rev()
        {
            variants.extend(map_list(v));
            if v.get("propagate") == Some(&Value::Bool(false)) {
                propagate = false;
                break;
            }
        }
    }
    out.push(("WorkspaceVariants", variants));
    if propagate {
        out.push(("ModelNonSpecific", model_list(false)));
    }
    Ok(out)
}

/// `bit debug-load <pattern>`.
pub fn debug_load(ws: &Workspace, pattern: &str) -> Result<DebugLoad> {
    let total = Instant::now();
    let t = Instant::now();
    let bitmap = ws.bitmap()?;
    let Some(entry) = crate::show::find_entry(ws, &bitmap.entries, pattern) else {
        bail!("unable to find \"{pattern}\" in the workspace. debug-load works on workspace components only");
    };
    let id = entry.id();
    let bitmap_span = span(
        "bitmap",
        json!({ "components": bitmap.entries.len() }),
        t,
        vec![],
    );

    let t = Instant::now();
    let repo = Repository::open(&ws.scope_path)?;
    let model = (!entry.version().is_empty())
        .then(|| {
            ModelComponent::load(&repo, &id)
                .ok()
                .flatten()
                .and_then(|m| m.resolve(entry.version()))
                .and_then(|h| Version::load(&repo, &h).ok().flatten())
        })
        .flatten();
    let scope_span = span(
        "scope.version",
        json!({ "version": entry.version(), "found": model.is_some() }),
        t,
        vec![],
    );

    let t = Instant::now();
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
    let empty = Version {
        hash: String::new(),
        value: json!({ "extensions": [], "files": [] }),
    };
    let (_, merged) = from_filesystem(
        &ctx,
        entry,
        &[],
        &Default::default(),
        model.as_ref().unwrap_or(&empty),
    )?;
    let origins = sources(&ctx, ws, entry, model.as_ref())?;
    let merge_span = span(
        "extensions.merge",
        json!({ "extensions": merged.extensions.len() }),
        t,
        vec![],
    );

    let t = Instant::now();
    let status = crate::status::status(ws)?;
    let st = status.components.iter().find(|s| s.id == id);
    let status_span = span(
        "status.load",
        json!({ "files": "read", "dependencies": "detected" }),
        t,
        vec![],
    );
    let get_span = span(
        "workspace.get",
        json!({ "id": id.to_string(), "componentsCache": "none" }),
        total,
        vec![bitmap_span, scope_span, merge_span, status_span],
    );

    let extension_sources = merged
        .extensions
        .iter()
        .map(|(name, _, version)| {
            let ext = match version {
                Some(v) if !v.is_empty() => format!("{name}@{v}"),
                _ => name.clone(),
            };
            let found: Vec<&'static str> = origins
                .iter()
                .filter(|(_, list)| list.iter().any(|(k, _)| bare(k) == bare(&ext)))
                .map(|(o, _)| *o)
                .collect();
            ExtensionSource {
                extension_id: ext,
                winner: found.first().copied(),
                also_in: found.iter().skip(1).copied().collect(),
            }
        })
        .collect();
    let env_id = crate::compile::component_envs(ws)?
        .into_iter()
        .find(|(i, _, _)| *i == id)
        .and_then(|(_, _, e)| e)
        .map(|(e, v)| if v.is_empty() { e } else { format!("{e}@{v}") });
    // the first source (in precedence order) that sets the env: as teambit.envs/envs's `env`, or as its own entry
    let env_origin = env_id.as_deref().and_then(|env| {
        origins
            .iter()
            .find(|(_, list)| {
                list.iter().any(|(k, cfg)| {
                    (k == ENVS_ASPECT && cfg["env"].as_str().is_some_and(|e| bare(e) == bare(env)))
                        || bare(k) == bare(env)
                })
            })
            .map(|(o, _)| *o)
    });
    let issues = st.map(|s| s.issue_list()).unwrap_or_default();
    let trace = span(
        "debug-load",
        json!({ "id": entry.id_with_version() }),
        total,
        vec![get_span],
    );
    Ok(DebugLoad {
        id: entry.id_with_version(),
        trace,
        extension_sources,
        env_id,
        env_origin,
        issues,
    })
}

#[cfg(test)]
mod tests {
    use super::bare;

    #[test]
    fn bare_drops_the_version_only() {
        assert_eq!(bare("teambit.react/react@1.0.0"), "teambit.react/react");
        assert_eq!(bare("teambit.react/react"), "teambit.react/react");
        assert_eq!(bare("@scope/pkg@1.0.0"), "@scope/pkg");
    }
}
