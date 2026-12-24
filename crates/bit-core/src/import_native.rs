//! Importing a crate or a Python project into a workspace whose own tools must then build it: the manifest it builds
//! with outside its repository (a crate's, from its version's graph), the workspace components it depends on brought
//! along as source (no registry serves them yet), and the component registered where the workspace's tool looks
//! (Cargo's `[workspace] members`, uv's `[tool.uv.workspace] members`). npm packages are untouched: their imports
//! are installed as packages.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::import::{ImportOptions, Imported};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::Workspace;

/// The `schemaVersion` of bitx's own dependency graphs (a crate's, a Python or Java project's), not Bit's.
const BITX_GRAPH_SCHEMA: &str = "bitx/1";

thread_local! {
    /// an import of components brought along by another import (their dependencies are that import's)
    static ALONG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// After `results` were written: their workspace dependencies imported too (recursively, through `import`), each
/// crate's manifest written as it builds here, and each crate and Python project registered with its tool. What was
/// changed besides the components' own files, for the import's report.
pub fn after_import(ws: &Workspace, remote: &Remote, repo: &Repository, results: &mut Vec<Imported>, opts: &ImportOptions) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    if opts.objects_only || opts.track_only || results.is_empty() {
        return Ok(notes);
    }
    // each written component's version and bitx graph (crates carry their manifest in it), read once for all of them
    // side by side: an npm component's graph is Bit's own, often large, and read for nothing three times one
    // component after the other was a tenth of an import
    let graph_of = |r: &Imported| -> Option<(Version, serde_json::Value)> {
        let model = ModelComponent::load(repo, &r.id).ok()??;
        let hash = model.resolve(&r.version).unwrap_or_else(|| r.version.clone());
        let v = Version::load(repo, &hash).ok()??;
        let o = v.value["dependenciesGraphRef"].as_str().and_then(|g| repo.load(g).ok().flatten())?;
        // (not bitx's schema anywhere in it: not a bitx graph, no need to parse it)
        if !o.body.windows(BITX_GRAPH_SCHEMA.len()).any(|w| w == BITX_GRAPH_SCHEMA.as_bytes()) {
            return None;
        }
        let g = o.json_value().ok()?;
        (g["schemaVersion"] == BITX_GRAPH_SCHEMA).then_some((v, g))
    };
    // a Python project or a Java module imported into a workspace that didn't take its language yet: it does now
    // (else the component is there but its toolchain never sees it - no build, no `bitx run`)
    for r in results.iter() {
        if let Some(t) = crate::toolchain::Toolchain::of_dir(&ws.root.join(&r.root_dir)).filter(|t| *t != crate::toolchain::Toolchain::Cargo) {
            if crate::toolchain::enable(&ws.root, t)? {
                notes.push(format!("the workspace takes {} components now (`languages` in workspace.jsonc)", t.language()));
            }
        }
    }
    let graphs_of = |rs: &[Imported]| -> Vec<Option<(Version, serde_json::Value)>> {
        use rayon::prelude::*;
        rs.par_iter().map(graph_of).collect()
    };
    let mut graphs = graphs_of(results);
    // the workspace components their graphs name that the workspace doesn't have: imported along, as source (not
    // again for those: brought along by an import above)
    // (a sign checks out everything its versions build with itself)
    let along = ALONG.with(|a| a.get()) || opts.as_in_repository;
    let tracked: BTreeSet<ComponentId> = ws.bitmap()?.entries.iter().map(|e| e.id()).collect();
    let mut missing: Vec<String> = Vec::new();
    for (r, graph) in results.iter().zip(&graphs).filter(|_| !along) {
        let Some((_, g)) = graph else { continue };
        // (only those it needs here: its dependencies and its own dev ones - not every component its graph names
        // through others' tests or optional extras: one airflow provider isn't all 137 projects)
        let needed = crate::core_envs::for_dir(&ws.root, &ws.root.join(&r.root_dir)).and_then(|env| env.needed_packages(std::slice::from_ref(g), true));
        for (pkg, node) in g["packages"].as_object().into_iter().flatten() {
            if needed.as_ref().is_some_and(|n| !n.contains(pkg)) {
                continue;
            }
            let Some(c) = node["component"].as_str().filter(|c| c.contains('@')) else { continue };
            let (cid, _) = ComponentId::parse(c);
            if !tracked.iter().any(|t| t.name == cid.name && (cid.scope.is_empty() || t.scope == cid.scope)) && !missing.iter().any(|m| m == c) {
                missing.push(c.to_string());
            }
        }
    }
    if !missing.is_empty() {
        // (their own dependencies are in the walk above already: the nested import doesn't look again - with their
        // dev dependencies it would bring every project their tests use)
        ALONG.with(|a| a.set(true));
        let more = crate::import::import(ws, remote, &missing, &ImportOptions { objects_only: false, ..Default::default() });
        ALONG.with(|a| a.set(false));
        let more = more?;
        notes.push(format!("imported what they build with: {}", more.iter().map(|m| m.id.to_string()).collect::<Vec<_>>().join(", ")));
        graphs.extend(graphs_of(&more));
        results.extend(more);
    }
    // each crate's dir by its crate name, every tracked crate's (to point path dependencies at)
    let bitmap = ws.bitmap()?;
    let crate_dirs: Vec<(String, String)> = bitmap
        .entries
        .iter()
        .filter_map(|e| crate::cargo::crate_name(&ws.root.join(e.root_dir())).map(|n| (n, e.root_dir().to_string())))
        .collect();
    let mut cargo_members: Vec<String> = Vec::new();
    let mut python_members: Vec<String> = Vec::new();
    for (r, graph) in results.iter().zip(&graphs) {
        let dir = ws.root.join(&r.root_dir);
        if let Some((v, g)) = graph {
            if let Some(manifest) = g["manifests"]["Cargo.toml"].as_str() {
                let model = ModelComponent::load(repo, &r.id)?;
                let tag = model.as_ref().and_then(|m| m.tag_of(&v.hash)).filter(|t| crate::semver::Semver::parse(t).is_some());
                let here = crate_manifest_here(manifest, &r.root_dir, tag.as_deref(), &crate_dirs);
                // (the component's own Cargo.toml, checked out, saying the same: kept as written - the graph's copy
                // is re-serialized, and writing it would read the crate modified)
                let file = dir.join("Cargo.toml");
                let parse = |s: &str| toml::from_str::<toml::Table>(s).ok();
                let same = fs::read_to_string(&file).ok().and_then(|own| parse(&own)).is_some_and(|own| Some(own) == parse(&here));
                if !same {
                    fs::write(&file, here)?;
                }
                cargo_members.push(r.root_dir.clone());
                continue;
            }
        }
        // a crate whose version records no graph (snapped by an older bitx, or without a Cargo.lock): its own
        // Cargo.toml, as it is
        if crate::toolchain::Toolchain::of_dir(&dir) == Some(crate::toolchain::Toolchain::Cargo) {
            cargo_members.push(r.root_dir.clone());
            continue;
        }
        if crate::python::is_project(&dir) {
            python_members.push(r.root_dir.clone());
        }
    }
    if !cargo_members.is_empty() {
        if let Some(n) = register_members(&ws.root.join("Cargo.toml"), "[workspace]", &cargo_members, "[workspace]\nresolver = \"2\"\nmembers = []\n")? {
            notes.push(n);
        }
    }
    // Java modules: their parent poms brought along from the root build their graphs recorded, then each module
    // registered with the workspace's build (an aggregator pom made when it has none)
    let mut java_modules: Vec<(String, String)> = Vec::new();
    for (r, graph) in results.iter().zip(&graphs) {
        let Some((_, g)) = graph else { continue };
        let Some((files, _)) = crate::java::graph_layout(g) else { continue };
        let original = g["root"].as_str().and_then(|root| g["packages"][root]["dir"].as_str()).unwrap_or_default().to_string();
        // (at the path it has in its own repository - a sign's layout, under the root build it recorded: as it is)
        if opts.as_in_repository {
            continue;
        }
        if crate::core_envs::normalize(&r.root_dir) == original {
            for f in crate::java::bring_root_in_place(&ws.root, &files)? {
                notes.push(format!("wrote {f} (from the build {} was in)", r.id));
            }
            java_modules.push((r.root_dir.clone(), r.id.scope.clone()));
            continue;
        }
        if let Some(n) = crate::java::bring_parent(&ws.root, &r.root_dir, &original, &files)? {
            notes.push(format!("wrote {n}"));
        }
        java_modules.push((r.root_dir.clone(), r.id.scope.clone()));
    }
    if let Some((_, scope)) = java_modules.first() {
        let ws_name = ws.root.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| "workspace".into());
        if crate::core_templates::ensure_java_root(&ws.root, scope, &ws_name)? {
            notes.push("created pom.xml, a Maven build of the Java modules".into());
        }
        for (dir, _) in &java_modules {
            if let Some(n) = crate::core_templates::register(&ws.root, crate::toolchain::Toolchain::Java, dir)? {
                notes.push(n);
            }
        }
    }
    if !python_members.is_empty() && crate::python::uv_workspace(&ws.root).is_some() {
        if let Some(n) = register_members(&ws.root.join(crate::python::PYPROJECT), "[tool.uv.workspace]", &python_members, "")? {
            notes.push(n);
        }
    }
    Ok(notes)
}

/// A crate's recorded manifest as it builds at `dir` here: its version back (a vendored crate's stays upstream's),
/// and each path dependency pointed at that crate's folder in this workspace.
fn crate_manifest_here(manifest: &str, dir: &str, tag: Option<&str>, crate_dirs: &[(String, String)]) -> String {
    let Ok(mut m) = toml::from_str::<toml::Table>(manifest) else { return manifest.to_string() };
    let recorded = m.clone();
    if let (Some(t), Some(pkg)) = (tag, m.get_mut("package").and_then(|p| p.as_table_mut())) {
        if !pkg.contains_key("version") {
            pkg.insert("version".into(), toml::Value::String(t.to_string()));
        }
    }
    let point = |t: &mut toml::Table| {
        for (key, spec) in t.iter_mut() {
            let Some(spec) = spec.as_table_mut() else { continue };
            if !spec.contains_key("path") {
                continue;
            }
            let krate = spec.get("package").and_then(|p| p.as_str()).unwrap_or(key).to_string();
            if let Some((_, target)) = crate_dirs.iter().find(|(n, _)| *n == krate) {
                spec.insert("path".into(), toml::Value::String(relative(dir, target)));
            }
        }
    };
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
            point(t);
        }
    }
    if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
        for (_, t) in targets.iter_mut() {
            for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = t.get_mut(k).and_then(|t| t.as_table_mut()) {
                    point(t);
                }
            }
        }
    }
    // (nothing to change: the recorded file as it is - re-serializing reorders it, and the component reads modified)
    if m == recorded {
        return manifest.to_string();
    }
    toml::to_string(&m).unwrap_or_else(|_| manifest.to_string())
}

/// `to` from `from`, both workspace-relative directories.
fn relative(from: &str, to: &str) -> String {
    let f: Vec<&str> = from.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), f.len() - common).collect();
    parts.extend(t[common..].iter().map(|s| s.to_string()));
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// `dirs` added to the `members` list of the `section` table in `file`, as text (the file's formatting and comments
/// kept): into its `members = [ … ]`, else a `members` line under the section; the file written from `fresh` when
/// absent (an empty `fresh`: left alone). None when nothing changed; else what was done.
pub(crate) fn register_members(file: &Path, section: &str, dirs: &[String], fresh: &str) -> Result<Option<String>> {
    let src = match fs::read_to_string(file) {
        Ok(s) => s,
        Err(_) if !fresh.is_empty() => fresh.to_string(),
        Err(_) => return Ok(None),
    };
    let listed: Vec<String> = toml::from_str::<toml::Table>(&src)
        .ok()
        .and_then(|t| {
            let mut v: &toml::Value = &toml::Value::Table(t);
            for k in section.trim_matches(['[', ']']).split('.') {
                v = v.get(k)?;
            }
            v.get("members").and_then(|m| m.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        })
        .unwrap_or_default();
    // (a glob member covering it: `crates/*`)
    let covered = |d: &str| listed.iter().any(|m| m == d || m.strip_suffix("/*").is_some_and(|b| d.rsplit_once('/').is_some_and(|(p, _)| p == b)));
    let new: Vec<&String> = dirs.iter().filter(|d| !covered(d)).collect();
    if new.is_empty() {
        if src != fs::read_to_string(file).unwrap_or_default() {
            fs::write(file, &src)?;
        }
        return Ok(None);
    }
    let quoted: Vec<String> = new.iter().map(|d| format!("\"{d}\"")).collect();
    let Some(at) = src.find(section) else { return Ok(Some(format!("{} has no {section}: add {} to its members", file.display(), quoted.join(", ")))) };
    let after = &src[at + section.len()..];
    let end = after.find("\n[").map(|i| at + section.len() + i).unwrap_or(src.len());
    let table = &src[at..end];
    let out = if let Some(m) = table.find("members") {
        let open = at + m + table[m..].find('[').unwrap_or(0) + 1;
        let close = at + m + table[m..].find(']').unwrap_or(table.len() - m);
        let inner = src[open..close].trim();
        let joined = if inner.is_empty() { quoted.join(", ") } else { format!("{}, {}", inner.trim_end_matches(','), quoted.join(", ")) };
        format!("{}{}{}", &src[..open], joined, &src[close..])
    } else {
        let line_end = at + src[at..].find('\n').unwrap_or(src.len() - at);
        format!("{}\nmembers = [{}]{}", &src[..line_end], quoted.join(", "), &src[line_end..])
    };
    fs::write(file, out)?;
    Ok(Some(format!("added {} to {}'s members", quoted.join(", "), file.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crate_manifest_needing_nothing_stays_as_recorded() {
        let src = "[package]\nname = \"cli\"\nversion = \"0.1.1\"\nedition = \"2021\"\n\n[dependencies]\n";
        assert_eq!(crate_manifest_here(src, "s/cli", Some("0.1.1"), &[]), src);
        // a path dependency re-pointed: rewritten
        let dep = "[package]\nname = \"cli\"\nversion = \"0.1.1\"\n\n[dependencies]\ncore = { path = \"../core\" }\n";
        let out = crate_manifest_here(dep, "s/cli", None, &[("core".into(), "t/core".into())]);
        assert!(out.contains("path = \"../../t/core\""), "{out}");
    }
}
