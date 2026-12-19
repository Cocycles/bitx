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
    // each written component's version and bitx graph (crates carry their manifest in it)
    let graph_of = |r: &Imported| -> Option<(Version, serde_json::Value)> {
        let model = ModelComponent::load(repo, &r.id).ok()??;
        let hash = model.resolve(&r.version).unwrap_or_else(|| r.version.clone());
        let v = Version::load(repo, &hash).ok()??;
        let g = v.value["dependenciesGraphRef"].as_str().and_then(|g| repo.load(g).ok().flatten()).and_then(|o| o.json_value().ok())?;
        (g["schemaVersion"] == "bitx/1").then_some((v, g))
    };
    // the workspace components their graphs name that the workspace doesn't have: imported along, as source (not
    // again for those: brought along by an import above)
    // (a sign checks out everything its versions build with itself)
    let along = ALONG.with(|a| a.get()) || opts.as_in_repository;
    let tracked: BTreeSet<ComponentId> = ws.bitmap()?.entries.iter().map(|e| e.id()).collect();
    let mut missing: Vec<String> = Vec::new();
    for r in results.iter().filter(|_| !along) {
        let Some((_, g)) = graph_of(r) else { continue };
        // (only those it needs here: its dependencies and its own dev ones - not every component its graph names
        // through others' tests or optional extras: one airflow provider isn't all 137 projects)
        let needed = crate::core_envs::for_dir(&ws.root, &ws.root.join(&r.root_dir)).and_then(|env| env.needed_packages(std::slice::from_ref(&g), true));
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
        results.extend(more);
    }
    // every tracked crate, to point path dependencies at
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let crates = WorkspaceCrates::new(&ws.root, &root_dirs);
    let mut cargo_members: Vec<String> = Vec::new();
    let mut python_members: Vec<String> = Vec::new();
    for r in results.iter() {
        let dir = ws.root.join(&r.root_dir);
        if let Some((v, _)) = graph_of(r) {
            if let Some(manifest) = ModelComponent::load(repo, &r.id)?.and_then(|m| crate_manifest_as_imported(repo, &m, &v, &r.root_dir, &crates)) {
                fs::write(dir.join("Cargo.toml"), manifest)?;
                cargo_members.push(r.root_dir.clone());
                continue;
            }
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
    for r in results.iter() {
        let Some((_, g)) = graph_of(r) else { continue };
        let Some((files, _)) = crate::java::graph_layout(&g) else { continue };
        let original = g["root"].as_str().and_then(|root| g["packages"][root]["dir"].as_str()).unwrap_or_default().to_string();
        // (at the path it has in its own repository - a sign's layout, under the root build it recorded: as it is)
        if opts.as_in_repository || crate::core_envs::normalize(&r.root_dir) == original {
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
fn crate_manifest_here(manifest: &str, dir: &str, version: &str, crate_dirs: &[(String, String)]) -> String {
    let Ok(mut m) = toml::from_str::<toml::Table>(manifest) else { return manifest.to_string() };
    if let Some(pkg) = m.get_mut("package").and_then(|p| p.as_table_mut()) {
        if !pkg.contains_key("version") {
            pkg.insert("version".into(), toml::Value::String(version.to_string()));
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
    for t in crate::cargo::dep_sections_mut(&mut m) {
        point(t);
    }
    toml::to_string(&m).unwrap_or_else(|_| manifest.to_string())
}

/// The workspace's crates by crate name → their directory, read once when first asked (each one's Cargo.toml): what
/// an imported crate's path dependencies point at.
pub struct WorkspaceCrates<'a> {
    root: &'a Path,
    dirs: &'a [String],
    names: std::sync::OnceLock<Vec<(String, String)>>,
}

impl<'a> WorkspaceCrates<'a> {
    pub fn new(root: &'a Path, dirs: &'a [String]) -> Self {
        Self { root, dirs, names: Default::default() }
    }

    fn get(&self) -> &[(String, String)] {
        self.names.get_or_init(|| self.dirs.iter().filter_map(|d| crate::cargo::crate_name(&self.root.join(d)).map(|n| (n, d.clone()))).collect())
    }
}

/// The Cargo.toml an import writes for the crate at `root_dir` from its `version`, when the version recorded one: its
/// recorded manifest at its version (the tag's, a snap's `0.0.0-<hash>`), path dependencies at the workspace's
/// crates. Status compares an imported crate's Cargo.toml with it too: the file the version stores isn't this one.
pub fn crate_manifest_as_imported(repo: &Repository, model: &ModelComponent, version: &Version, root_dir: &str, crates: &WorkspaceCrates) -> Option<String> {
    let g = version.value["dependenciesGraphRef"].as_str().and_then(|g| repo.load(g).ok().flatten()).and_then(|o| o.json_value().ok())?;
    if g["schemaVersion"] != "bitx/1" {
        return None;
    }
    let manifest = g["manifests"]["Cargo.toml"].as_str()?;
    let at = model.tag_of(&version.hash).filter(|t| crate::semver::Semver::parse(t).is_some()).unwrap_or_else(|| crate::config_merge::snap_to_semver(&version.hash));
    Some(crate_manifest_here(manifest, root_dir, &at, crates.get()))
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
