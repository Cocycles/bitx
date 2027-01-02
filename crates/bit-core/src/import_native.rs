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
pub fn after_import(ws: &Workspace, remote: &Remote, repo: &Repository, results: &mut Vec<Imported>, tracked_before: &BTreeSet<ComponentId>, opts: &ImportOptions) -> Result<Vec<String>> {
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
    // what a component needs here that the workspace doesn't have (`id@version`), and whether its Version's recorded
    // dependencies named it (else its graph): from its graph - only those it needs here, its dependencies and, with
    // `with_dev`, its own dev ones, not every component its graph names through others' tests or optional extras (one
    // airflow provider isn't all 137 projects) - or, for a crate whose version has no graph (cargo couldn't resolve it
    // at the tag: offline, an unreachable git dependency, a timeout), the component dependencies its Version records,
    // dev ones included
    let wanted = |r: &Imported, graph: &Option<(Version, serde_json::Value)>, with_dev: bool, out: &mut Vec<(String, bool)>| {
        let mut add = |c: String, recorded: bool| {
            let (cid, _) = ComponentId::parse(&c);
            // (a scope without an owner - `remote/core` - parses as part of the name: compared whole too)
            let bare = c.split('@').next().unwrap_or(&c).to_string();
            let here = |t: &ComponentId| (t.name == cid.name && (cid.scope.is_empty() || t.scope == cid.scope)) || t.to_string() == bare;
            if bare != r.id.to_string() && !tracked.iter().any(here) && !out.iter().any(|(m, _)| *m == c) {
                out.push((c, recorded));
            }
        };
        match graph {
            Some((_, g)) => {
                let needed = crate::core_envs::for_dir(&ws.root, &ws.root.join(&r.root_dir)).and_then(|env| env.needed_packages(std::slice::from_ref(g), with_dev));
                for (pkg, node) in g["packages"].as_object().into_iter().flatten() {
                    if needed.as_ref().is_some_and(|n| !n.contains(pkg)) {
                        continue;
                    }
                    if let Some(c) = node["component"].as_str().filter(|c| c.contains('@')) {
                        add(c.to_string(), false);
                    }
                }
            }
            None if crate::toolchain::Toolchain::of_dir(&ws.root.join(&r.root_dir)) == Some(crate::toolchain::Toolchain::Cargo) => {
                let Some(v) = ModelComponent::load(repo, &r.id).ok().flatten().and_then(|m| m.resolve(&r.version)).and_then(|h| Version::load(repo, &h).ok().flatten()) else { return };
                // (its dev dependencies too, whichever crate it is: Cargo resolves every workspace member's
                // dev-dependencies, so a crate brought along needs its own as much as one asked for)
                for d in ["dependencies", "devDependencies"].iter().flat_map(|f| v.value[*f].as_array().cloned().unwrap_or_default()) {
                    let id = &d["id"];
                    let (Some(name), Some(version)) = (id["name"].as_str(), id["version"].as_str()) else { continue };
                    add(format!("{}@{version}", ComponentId::new(id["scope"].as_str().unwrap_or_default(), name)), true);
                }
            }
            None => {}
        }
    };
    let mut missing: Vec<(String, bool)> = Vec::new();
    for (r, graph) in results.iter().zip(&graphs).filter(|_| !along) {
        wanted(r, graph, true, &mut missing);
    }
    // to a fixed point: a graph's walk is whole (its components' own dependencies are in it: not walked again - with
    // their dev dependencies it would bring every project their tests use); a component brought for a recorded
    // dependency has what it needs brought in turn - from its graph when it has one (a crate tagged with a graph
    // before its dependent was tagged without), else from its own recorded dependencies
    let mut requested: BTreeSet<String> = BTreeSet::new();
    let mut rounds = 0;
    while !missing.is_empty() && rounds < 64 {
        rounds += 1;
        requested.extend(missing.iter().map(|(c, _)| c.clone()));
        let (from_graphs, from_records): (Vec<String>, Vec<String>) = {
            let (g, r): (Vec<_>, Vec<_>) = missing.iter().partition(|(_, recorded)| !recorded);
            (g.into_iter().map(|(c, _)| c.clone()).collect(), r.into_iter().map(|(c, _)| c.clone()).collect())
        };
        let import_along = |ids: &[String]| -> Result<Vec<Imported>> {
            ALONG.with(|a| a.set(true));
            let more = crate::import::import(ws, remote, ids, &ImportOptions { objects_only: false, lane_snaps: opts.lane_snaps, ..Default::default() });
            ALONG.with(|a| a.set(false));
            more
        };
        let mut more: Vec<Imported> = if from_graphs.is_empty() { Vec::new() } else { import_along(&from_graphs)? };
        let graph_brought = more.len();
        // (a recorded dependency that can't be had - a lane's snap, a version never exported - is said, not the
        // import's failure: the others still come)
        if !from_records.is_empty() {
            match import_along(&from_records) {
                Ok(m) => more.extend(m),
                Err(_) => {
                    for id in &from_records {
                        match import_along(std::slice::from_ref(id)) {
                            Ok(m) => more.extend(m),
                            Err(e) => notes.push(format!("couldn't import {id}, a dependency a crate's version records (its version has no dependency graph): {}", format!("{e:#}").lines().next().unwrap_or_default())),
                        }
                    }
                }
            }
        }
        if !more.is_empty() {
            notes.push(format!("imported what they build with: {}", more.iter().map(|m| m.id.to_string()).collect::<Vec<_>>().join(", ")));
        }
        let more_graphs = graphs_of(&more);
        let brought: BTreeSet<String> = results.iter().chain(more.iter()).map(|r| r.id.to_string()).collect();
        let mut next: Vec<(String, bool)> = Vec::new();
        // (those a graph's walk brought: theirs are in that walk already)
        for (r, graph) in more.iter().zip(&more_graphs).skip(graph_brought) {
            wanted(r, graph, false, &mut next);
        }
        next.retain(|(c, _)| !brought.contains(c.split('@').next().unwrap_or(c)) && !requested.contains(c));
        graphs.extend(more_graphs);
        results.extend(more);
        missing = next;
    }
    // crates: each with its own Cargo.toml as exported, placed where the crates depending on it have it, and what it
    // inherits from its workspace supplied by this workspace's root Cargo.toml (an import brought along by another
    // leaves that to the outer one, which places them all together)
    let mut cargo_members: Vec<String> = Vec::new();
    if !ALONG.with(|a| a.get()) {
        // (a component the import was told where to write stays there)
        let explicit = |id: &ComponentId| opts.path.is_some() || opts.path_per_id.contains_key(&ComponentId::new(&id.scope, &id.name).to_string());
        cargo_members = crates_here(ws, repo, results, &graphs, tracked_before, &explicit, &mut notes)?;
    }
    let mut python_members: Vec<String> = Vec::new();
    for r in results.iter() {
        if crate::python::is_project(&ws.root.join(&r.root_dir)) && crate::toolchain::Toolchain::of_dir(&ws.root.join(&r.root_dir)) != Some(crate::toolchain::Toolchain::Cargo) {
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
    // Gradle projects: (folder here, folder in their build), and their builds' root files
    let mut gradle_projects: Vec<(String, String)> = Vec::new();
    let mut gradle_files: Vec<(String, String)> = Vec::new();
    // Maven modules whose parent pom is a component here too: under its folder, as they were under it in their
    // repository (their parent resolves to that component's pom, never to a copy of it from their graphs)
    let under_parent = if opts.as_in_repository { Vec::new() } else { modules_under_parent_components(ws, repo, results, &graphs, tracked_before, opts, &mut notes)? };
    for (r, graph) in results.iter().zip(&graphs) {
        let Some((_, g)) = graph else { continue };
        let Some((files, _)) = crate::java::graph_layout(g) else { continue };
        let original = g["root"].as_str().and_then(|root| g["packages"][root]["dir"].as_str()).unwrap_or_default().to_string();
        // (at the path it has in its own repository - a sign's layout, under the root build it recorded: as it is)
        if opts.as_in_repository {
            continue;
        }
        if under_parent.contains(&r.id) {
            if !java_modules.iter().any(|(d, _)| *d == r.root_dir) {
                java_modules.push((r.root_dir.clone(), r.id.scope.clone()));
            }
            continue;
        }
        if crate::java::is_gradle_layout(&files) && !gradle_projects.iter().any(|(d, _)| *d == r.root_dir) {
            gradle_projects.push((r.root_dir.clone(), crate::core_envs::normalize(&original)));
            for f in files {
                if !gradle_files.iter().any(|(k, _)| *k == f.0) {
                    gradle_files.push(f);
                }
            }
            continue;
        }
        if crate::core_envs::normalize(&r.root_dir) == original {
            for f in crate::java::bring_root_in_place(&ws.root, &files)? {
                notes.push(format!("wrote {f} (from the build {} was in)", r.id));
            }
            java_modules.push((r.root_dir.clone(), r.id.scope.clone()));
            continue;
        }
        // (the parent pom where the module's own pom has it, so the module stays as exported; else next to it, the
        // module's relativePath pointed there)
        let taken: Vec<String> = ws.bitmap()?.entries.iter().map(|e| e.root_dir().to_string()).collect();
        match crate::java::bring_parent_in_place(&ws.root, &r.root_dir, &original, &files, &taken) {
            Some(written) => {
                for f in written {
                    notes.push(format!("wrote {f} (the parent pom {} inherits from)", r.id));
                }
            }
            None => {
                if let Some(n) = crate::java::bring_parent(&ws.root, &r.root_dir, &original, &files)? {
                    notes.push(format!("wrote {n}"));
                }
            }
        }
        java_modules.push((r.root_dir.clone(), r.id.scope.clone()));
    }
    if !gradle_projects.is_empty() {
        let (written, warnings) = crate::java::bring_gradle_build(&ws.root, &gradle_files, &gradle_projects)?;
        for f in written {
            notes.push(format!("wrote {f} (from the Gradle build the imported projects were in)"));
        }
        notes.extend(warnings);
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
    // Python projects: members of the workspace's uv workspace - one made, as a Cargo workspace or a Maven build is,
    // when a project resolves others through it (`[tool.uv.sources] x = { workspace = true }`: uv refuses to build it
    // outside one). Not a project that is a uv workspace root itself (a repository's virtual root): uv has no nested
    // workspaces.
    // (an import brought along by another leaves this to the outer one, which has them all: the test tooling is
    // chosen from every member at once - the latest tagged one's pins, not the first imported's)
    if ALONG.with(|a| a.get()) {
        return Ok(notes);
    }
    let (python_members, roots): (Vec<String>, Vec<String>) = python_members.into_iter().partition(|d| crate::python::uv_workspace(&ws.root.join(d)).is_none());
    let pyproject = ws.root.join(crate::python::PYPROJECT);
    if !python_members.is_empty() && !pyproject.exists() && python_members.iter().any(|d| crate::python::uses_workspace_sources(&ws.root.join(d))) {
        fs::write(&pyproject, "[tool.uv.workspace]\nmembers = []\n")?;
        notes.push("created pyproject.toml, a uv workspace of the Python projects".into());
    }
    if crate::python::uv_workspace(&ws.root).is_some() {
        if !python_members.is_empty() {
            if let Some(n) = register_members(&pyproject, "[tool.uv.workspace]", &python_members, "")? {
                notes.push(n);
            }
        }
        // the members' test tooling, which their repository's root held (pytest in its `dev` group) and `uv sync`
        // installs here from this root: an imported root's dependency groups, else what the members' versions
        // recorded of them (their dev edges)
        let tooling = test_tooling(ws, results, &graphs, &roots, &python_members);
        if let Some(n) = merge_dependency_groups(&pyproject, &tooling)? {
            notes.push(n);
        }
    }
    Ok(notes)
}

/// The dependency groups a uv workspace root here takes for imported Python projects (group → requirements): the
/// groups of the imported repository roots at `roots`, then their members' recorded dev dependencies (a member's tag
/// records its root's groups as its own: `name==version`, at what it was tested with) - never a requirement on a
/// workspace project (a root's group naming one of its members: no source here resolves it).
fn test_tooling(ws: &Workspace, results: &[Imported], graphs: &[Option<(Version, serde_json::Value)>], roots: &[String], members: &[String]) -> Vec<(String, Vec<toml::Value>)> {
    let name_of = |req: &str| crate::python::normalize_name(req.trim().split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).next().unwrap_or(""));
    // the workspace projects: the imported ones, and those a root resolves through its workspace
    let mut projects: BTreeSet<String> = BTreeSet::new();
    for d in roots.iter().chain(members) {
        let Some(v) = crate::python::read_pyproject(&ws.root.join(d)) else { continue };
        projects.extend(crate::python::project_name(&v).map(|n| crate::python::normalize_name(&n)));
        let sources = v.get("tool").and_then(|t| t.get("uv")).and_then(|u| u.get("sources")).and_then(|s| s.as_table());
        projects.extend(sources.into_iter().flatten().filter(|(_, s)| s.get("workspace").and_then(|w| w.as_bool()) == Some(true)).map(|(n, _)| crate::python::normalize_name(n)));
    }
    let mut out: Vec<(String, Vec<toml::Value>)> = Vec::new();
    let add = |out: &mut Vec<(String, Vec<toml::Value>)>, group: &str, req: toml::Value| {
        if req.as_str().is_some_and(|r| projects.contains(&name_of(r))) {
            return;
        }
        match out.iter_mut().find(|(g, _)| g == group) {
            Some((_, list)) => list.push(req),
            None => out.push((group.to_string(), vec![req])),
        }
    };
    for d in roots {
        let Some(v) = crate::python::read_pyproject(&ws.root.join(d)) else { continue };
        for (group, list) in v.get("dependency-groups").and_then(|g| g.as_table()).into_iter().flatten() {
            for req in list.as_array().into_iter().flatten() {
                add(&mut out, group, req.clone());
            }
        }
    }
    // what the members' versions recorded, by requirement name: one member's pins of it - the most recently tagged
    // member's (CI tags only what changed: an older member's pins may be its root's before a change), else the highest
    // version - never several members' together (their pins may conflict). One member's several pins of a name are
    // uv's forks (a version for some Pythons each, with their markers): all of them. Not a name an imported root's
    // groups have: the root's.
    let from_roots: BTreeSet<String> = out.iter().flat_map(|(_, l)| l.iter().filter_map(|r| r.as_str()).map(name_of)).collect();
    type Pins = (i64, Vec<u64>, Vec<(String, toml::Value)>);
    let mut by_name: std::collections::BTreeMap<String, Pins> = std::collections::BTreeMap::new();
    for (r, graph) in results.iter().zip(graphs) {
        if !members.contains(&r.root_dir) {
            continue;
        }
        let Some((v, g)) = graph else { continue };
        let Some(root) = g["root"].as_str() else { continue };
        // (when it was tagged: its log's date, epoch milliseconds)
        let d = &v.value["log"]["date"];
        let date = d.as_str().and_then(|s| s.parse().ok()).or_else(|| d.as_i64()).unwrap_or(0);
        let mut own: std::collections::BTreeMap<String, (Vec<u64>, Vec<(String, toml::Value)>)> = std::collections::BTreeMap::new();
        for e in g["packages"][root]["dependencies"].as_array().into_iter().flatten().filter(|e| e["kind"] == "dev") {
            let Some(id) = e["id"].as_str() else { continue };
            if g["packages"][id].get("component").is_some() {
                continue;
            }
            let Some((name, version)) = id.strip_prefix("pkg:pypi/").and_then(|x| x.rsplit_once('@')) else { continue };
            let key = crate::python::normalize_name(name);
            if from_roots.contains(&key) || projects.contains(&key) {
                continue;
            }
            let extras: Vec<&str> = e["extras"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
            let extras = if extras.is_empty() { String::new() } else { format!("[{}]", extras.join(",")) };
            let marker = e["markers"].as_str().map(|m| format!(" ; {m}")).unwrap_or_default();
            let req = (e["group"].as_str().unwrap_or("dev").to_string(), toml::Value::String(format!("{name}{extras}=={version}{marker}")));
            let entry = own.entry(key).or_default();
            entry.0 = entry.0.clone().max(version_key(version));
            if !entry.1.contains(&req) {
                entry.1.push(req);
            }
        }
        for (key, (top, reqs)) in own {
            let better = by_name.get(&key).is_none_or(|(d, t, _)| (date, &top) > (*d, t));
            if better {
                by_name.insert(key, (date, top, reqs));
            }
        }
    }
    for (_, (_, _, reqs)) in by_name {
        for (group, req) in reqs {
            add(&mut out, &group, req);
        }
    }
    out
}

/// A version's numbers (`9.2.0rc1` → 9, 2, 0): which of two pins is higher.
fn version_key(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)).collect()
}

/// `groups` merged into the `[dependency-groups]` of the pyproject.toml at `file`: each requirement whose package no
/// group of the file names yet (a root's `test = ["pytest<9"]`: no pytest added to `dev`), a table entry (`{
/// include-group = … }`) unless the same. Written into the file's text - its arrays appended to, a group or the table
/// added - never the document rewritten (its comments and order are its author's); an edit that can't be made so is
/// said instead, with what to add. What was done, for the import's report.
fn merge_dependency_groups(file: &Path, groups: &[(String, Vec<toml::Value>)]) -> Result<Option<String>> {
    let name_of = |req: &toml::Value| req.as_str().map(|r| crate::python::normalize_name(r.trim().split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))).next().unwrap_or("")));
    let Ok(src) = fs::read_to_string(file) else { return Ok(None) };
    let Ok(doc) = toml::from_str::<toml::Table>(&src) else { return Ok(None) };
    let have = doc.get("dependency-groups").and_then(|g| g.as_table()).cloned().unwrap_or_default();
    // (every package any group names: by name across the file)
    let named: BTreeSet<String> = have.values().filter_map(|l| l.as_array()).flatten().filter_map(name_of).collect();
    let mut adds: Vec<(String, Vec<toml::Value>)> = Vec::new();
    for (group, reqs) in groups {
        let list: Vec<toml::Value> = have.get(group).and_then(|l| l.as_array()).cloned().unwrap_or_default();
        let new: Vec<toml::Value> = reqs.iter().filter(|r| !list.contains(r) && !name_of(r).is_some_and(|n| named.contains(&n))).fold(Vec::new(), |mut acc, r| {
            if !acc.contains(r) {
                acc.push(r.clone());
            }
            acc
        });
        if !new.is_empty() {
            adds.push((group.clone(), new));
        }
    }
    if adds.is_empty() {
        return Ok(None);
    }
    let shown = |reqs: &[toml::Value]| reqs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", ");
    let said: Vec<String> = adds.iter().map(|(g, reqs)| format!("{g} = [{}]", shown(reqs))).collect();
    // each edit verified as it's made: the whole document reads as the file's, its groups with the additions so far -
    // no other string or value changed
    let mut expected = doc.clone();
    let mut groups_t = have.clone();
    let mut text = Some(src.clone());
    for (g, reqs) in &adds {
        let mut list = groups_t.get(g).and_then(|l| l.as_array()).cloned().unwrap_or_default();
        list.extend(reqs.iter().cloned());
        groups_t.insert(g.clone(), toml::Value::Array(list));
        expected.insert("dependency-groups".into(), toml::Value::Table(groups_t.clone()));
        text = text.and_then(|t| append_to_group(&t, g, reqs)).filter(|t| toml::from_str::<toml::Table>(t).ok().as_ref() == Some(&expected));
    }
    match text {
        Some(t) => {
            fs::write(file, t)?;
            Ok(Some(format!("added the Python projects' test tooling to pyproject.toml's [dependency-groups]: {}", said.join("; "))))
        }
        None => Ok(Some(format!("{}: add the Python projects' test tooling to its [dependency-groups] (`bitx install` installs it from there): {}", file.display(), said.join("; ")))),
    }
}

/// `src` (a pyproject.toml's text) with `reqs` appended to its `[dependency-groups]` array `group`, as text
/// (`crate::toml_text`: strings, comments and line endings read as TOML reads them): in the array where it is (one line
/// or several), else a `group = [...]` line under the table's header, else the table added at the end. None where it
/// can't be found as text (a dotted key, an inline table): the caller says what to add.
fn append_to_group(src: &str, group: &str, reqs: &[toml::Value]) -> Option<String> {
    use crate::toml_text::{append_to_array, array_span, code_end, key_line, line_ending};
    let items: Vec<String> = reqs.iter().map(|r| r.to_string()).collect();
    // a header line (`[ dependency-groups ]  # ours` too); an array of tables' (`[[tool.uv.index]]`) ends a body too
    let header_of = |line: &str| -> Option<String> {
        let t = line[..code_end(line)].trim();
        if t.starts_with("[[") {
            return Some(t.to_string());
        }
        (t.starts_with('[') && t.ends_with(']')).then(|| t[1..t.len() - 1].split('.').map(str::trim).collect::<Vec<_>>().join("."))
    };
    let group_key = if group.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') { group.to_string() } else { toml::Value::String(group.to_string()).to_string() };
    // the table's header and where its body ends: the next header
    let (mut pos, mut body, mut end) = (0, None, src.len());
    for line in src.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        match (body, header_of(line)) {
            (None, Some(h)) if h == "dependency-groups" => body = Some(pos),
            (Some(_), Some(_)) => {
                end = start;
                break;
            }
            _ => {}
        }
    }
    let Some(body) = body else {
        // (the table defined another way - inline, dotted keys: a header would define it twice)
        if toml::from_str::<toml::Table>(src).ok().is_some_and(|t| t.contains_key("dependency-groups")) {
            return None;
        }
        let nl = line_ending(src);
        return Some(format!("{}{nl}{nl}[dependency-groups]{nl}{group_key} = [{}]{nl}", src.trim_end(), items.join(", ")));
    };
    match key_line(src, body, end, group) {
        Some(at) => {
            let (open, close) = array_span(src, at)?;
            append_to_array(src, open, close, &items)
        }
        None => {
            // (in the header line's ending; a header ending the file gets one)
            let nl = if src[..body].ends_with("\r\n") {
                "\r\n"
            } else if src[..body].ends_with('\n') {
                "\n"
            } else {
                line_ending(src)
            };
            let eof = if src[..body].ends_with('\n') { "" } else { nl };
            Some(format!("{}{eof}{group_key} = [{}]{nl}{}", &src[..body], items.join(", "), &src[body..]))
        }
    }
}

/// The imported Maven modules whose parent pom is a component of this workspace (imported with them, or before):
/// each one this import placed moved under that component's folder, where it was under its parent in its repository
/// ([`crate::java::place_under_parent_component`]) - its pom as exported, its `../pom.xml` the parent component's own.
/// Not one the workspace had already or the import was told where to write, nor into a folder another component or
/// file holds. The modules so placed (those already there too).
fn modules_under_parent_components(ws: &Workspace, repo: &Repository, results: &mut [Imported], graphs: &[Option<(Version, serde_json::Value)>], tracked_before: &BTreeSet<ComponentId>, opts: &ImportOptions, notes: &mut Vec<String>) -> Result<Vec<ComponentId>> {
    let explicit = |id: &ComponentId| opts.path.is_some() || opts.path_per_id.contains_key(&ComponentId::new(&id.scope, &id.name).to_string());
    let mut placed: Vec<ComponentId> = Vec::new();
    for i in 0..results.len() {
        if placed.contains(&results[i].id) {
            continue;
        }
        let Some((_, g)) = graphs.get(i).and_then(|g| g.as_ref()) else { continue };
        let Some((files, _)) = crate::java::graph_layout(g) else { continue };
        if crate::java::is_gradle_layout(&files) {
            continue;
        }
        let original = g["root"].as_str().and_then(|root| g["packages"][root]["dir"].as_str()).unwrap_or_default().to_string();
        let mut bitmap = ws.bitmap()?;
        let components: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
        let old = results[i].root_dir.clone();
        let Some((parent, expected)) = crate::java::place_under_parent_component(&ws.root, &old, &original, &files, &components) else { continue };
        if crate::core_envs::normalize(&old) == expected {
            placed.push(results[i].id.clone());
            continue;
        }
        let id = results[i].id.clone();
        if tracked_before.contains(&id) || explicit(&id) {
            continue;
        }
        // (never a folder holding other components, nor one another component - but its parent - or a file takes:
        // said, its parent pom then the copy its graph recorded)
        let not_placed = |why: String| format!("{id} stays at {old}, not under its parent pom's component ({parent}): {why} - its parent pom is a copy from its graph, a build at the components' versions may not resolve it");
        if let Some(e) = bitmap.entries.iter().find(|e| e.root_dir().starts_with(&format!("{old}/"))) {
            notes.push(not_placed(format!("{} is inside its folder", e.id())));
            continue;
        }
        let clash = bitmap.entries.iter().filter(|e| e.root_dir() != old && e.root_dir() != crate::workspace::files::WORKSPACE_ROOT_DIR).find(|e| {
            let r = crate::core_envs::normalize(e.root_dir());
            r == expected || r.starts_with(&format!("{expected}/")) || (r != parent && expected.starts_with(&format!("{r}/")) && r.starts_with(&format!("{parent}/")))
        });
        if let Some(e) = clash {
            notes.push(not_placed(format!("{expected} is {}'s", e.id())));
            continue;
        }
        if fs::symlink_metadata(ws.root.join(&expected)).is_ok() {
            // (taken by the copy of the module the parent's version recorded - an older bitx tagged its modules'
            // files with it - which this import just wrote: the module's own goes there instead)
            if !parents_copy_of(ws, repo, &bitmap, &parent, &expected, tracked_before) {
                notes.push(not_placed(format!("{expected} is taken")));
                continue;
            }
            fs::remove_dir_all(ws.root.join(&expected))?;
        }
        if let Some(d) = ws.root.join(&expected).parent() {
            fs::create_dir_all(d)?;
        }
        fs::rename(ws.root.join(&old), ws.root.join(&expected))?;
        // (the folder it leaves, when nothing else is in it)
        if let Some(d) = ws.root.join(&old).parent().filter(|p| *p != ws.root) {
            let _ = fs::remove_dir(d);
        }
        if let Some(e) = bitmap.entries.iter_mut().find(|e| e.id() == id) {
            e.value["rootDir"] = serde_json::Value::String(expected.clone());
        }
        ws.write_bitmap(&bitmap)?;
        notes.push(format!("placed {id} at {expected}, under its parent pom's component ({parent})"));
        for r in results.iter_mut().filter(|r| r.id == id) {
            r.root_dir = expected.clone();
        }
        placed.push(id);
    }
    Ok(placed)
}

/// Whether `target` (a folder inside the component at `parent`) holds only files of that component's version, the
/// component new here (this import wrote them): a module's copy its parent's version recorded.
fn parents_copy_of(ws: &Workspace, repo: &Repository, bitmap: &crate::workspace::BitMap, parent: &str, target: &str, tracked_before: &BTreeSet<ComponentId>) -> bool {
    let Some(e) = bitmap.entries.iter().find(|e| crate::core_envs::normalize(e.root_dir()) == parent) else { return false };
    if tracked_before.contains(&e.id()) {
        return false;
    }
    let Some(model) = ModelComponent::load(repo, &e.id()).ok().flatten() else { return false };
    let Some(v) = model.resolve(e.version()).and_then(|h| Version::load(repo, &h).ok().flatten()) else { return false };
    let recorded: BTreeSet<String> = v.files().into_iter().map(|f| f.relative_path).collect();
    let Some(under) = target.strip_prefix(&format!("{parent}/")) else { return false };
    let mut found = false;
    for f in ignore::WalkBuilder::new(ws.root.join(target)).hidden(false).git_ignore(false).build().flatten().filter(|f| f.file_type().is_some_and(|t| t.is_file())) {
        let Ok(rel) = f.path().strip_prefix(ws.root.join(target)) else { return false };
        if !recorded.contains(&format!("{under}/{}", rel.to_string_lossy().replace('\\', "/"))) {
            return false;
        }
        found = true;
    }
    found
}

/// The imported crates (`results` that are Cargo packages) made to build here with their own Cargo.toml as exported
/// - what the component's version holds, never the manifest its graph resolved (that reads modified, and a snap of it
/// would export a manifest its repository doesn't have):
/// - a crate new here moved to where another's relative path dependency has it (`grep-searcher`'s
///   `path = "../matcher"`), when nothing is there;
/// - what a crate inherits from its workspace (`edition.workspace = true`, `serde = { workspace = true }`,
///   `[lints] workspace = true`) supplied by this workspace's root Cargo.toml, from its version's graph;
/// - only what can't build as it is rewritten, said so: a path dependency pointing nowhere here, a root crate's own
///   `[workspace]` tables (a second workspace root), an inherited value this workspace sets otherwise.
///
/// The crates' directories, for the workspace's members.
fn crates_here(ws: &Workspace, repo: &Repository, results: &mut [Imported], graphs: &[Option<(Version, serde_json::Value)>], tracked_before: &BTreeSet<ComponentId>, explicit: &dyn Fn(&ComponentId) -> bool, notes: &mut Vec<String>) -> Result<Vec<String>> {
    let is_crate = |r: &Imported| crate::cargo::crate_name(&ws.root.join(&r.root_dir)).is_some() && crate::cargo::is_package(&ws.root.join(&r.root_dir));
    // (each once: a component both asked for and brought along by another is in the results twice)
    let mut crates: Vec<usize> = Vec::new();
    for i in (0..results.len()).filter(|&i| is_crate(&results[i])) {
        if !crates.iter().any(|&c| results[c].id == results[i].id) {
            crates.push(i);
        }
    }
    if crates.is_empty() {
        return Ok(Vec::new());
    }
    let own_of = |dir: &str| -> Option<toml::Table> { toml::from_str(&fs::read_to_string(ws.root.join(dir).join("Cargo.toml")).ok()?).ok() };
    let name_of = |dir: &str| crate::cargo::crate_name(&ws.root.join(dir));
    // the crates this import relocated or rewrote, to mark (crate::cargo::IMPORTED_CRATE)
    let mut mark: Vec<ComponentId> = Vec::new();
    // 1. placement: a crate new here goes where a relative path dependency on it points
    for _ in 0..=crates.len() {
        let mut moved = false;
        for &x in &crates {
            let x_dir = results[x].root_dir.clone();
            let Some(own) = own_of(&x_dir) else { continue };
            for (krate, path) in path_deps(&own) {
                let Some(&d) = crates.iter().find(|&&d| d != x && name_of(&results[d].root_dir).as_deref() == Some(krate.as_str())) else { continue };
                let Some(expected) = join_relative(&x_dir, &path) else { continue };
                let old = results[d].root_dir.clone();
                // (only one this import placed; never into the crate depending on it, nor the workspace root)
                if expected == old || tracked_before.contains(&results[d].id) || explicit(&results[d].id) || expected.is_empty() || expected.starts_with(&format!("{x_dir}/")) {
                    continue;
                }
                let mut bitmap = ws.bitmap()?;
                // (never a folder holding other components)
                if bitmap.entries.iter().any(|e| e.root_dir().starts_with(&format!("{old}/"))) {
                    continue;
                }
                let clash = bitmap.entries.iter().filter(|e| e.root_dir() != old && e.root_dir() != crate::workspace::files::WORKSPACE_ROOT_DIR).any(|e| {
                    let r = e.root_dir();
                    r == expected || expected.starts_with(&format!("{r}/")) || r.starts_with(&format!("{expected}/"))
                });
                if clash || fs::symlink_metadata(ws.root.join(&expected)).is_ok() {
                    continue;
                }
                if let Some(parent) = ws.root.join(&expected).parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(ws.root.join(&old), ws.root.join(&expected))?;
                // (the folder it leaves, when nothing else is in it)
                if let Some(parent) = ws.root.join(&old).parent().filter(|p| *p != ws.root) {
                    let _ = fs::remove_dir(parent);
                }
                if let Some(e) = bitmap.entries.iter_mut().find(|e| e.id() == results[d].id) {
                    e.value["rootDir"] = serde_json::Value::String(expected.clone());
                }
                ws.write_bitmap(&bitmap)?;
                notes.push(format!("placed {} at {expected}, where {}'s Cargo.toml has it", results[d].id, results[x].id));
                results[d].root_dir = expected;
                if !mark.contains(&results[d].id) {
                    mark.push(results[d].id.clone());
                }
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    // every tracked crate's dir by its crate name (to point at)
    let bitmap = ws.bitmap()?;
    let crate_dirs: Vec<(String, String)> = bitmap.entries.iter().filter_map(|e| name_of(e.root_dir()).map(|n| (n, e.root_dir().to_string()))).collect();
    let dir_of = |krate: &str| crate_dirs.iter().find(|(n, _)| n == krate).map(|(_, d)| d.clone());
    // a crate's own `[package] version` here (none when it inherits it)
    let version_here = |dir: &str| own_of(dir).and_then(|m| m.get("package")?.get("version")?.as_str().map(String::from));
    // 2. what each inherits, supplied by the root; what can't build as it is, rewritten
    let root_file = ws.root.join("Cargo.toml");
    let root_src = fs::read_to_string(&root_file).unwrap_or_else(|_| "[workspace]\nresolver = \"2\"\nmembers = []\n".to_string());
    let root_tbl: toml::Table = toml::from_str(&root_src).unwrap_or_default();
    let root_ws = root_tbl.get("workspace").and_then(|w| w.as_table()).cloned().unwrap_or_default();
    // (section → key → value) to add to the root
    let mut supply: Vec<(&'static str, String, toml::Value)> = Vec::new();
    let has = |supply: &[(&'static str, String, toml::Value)], section: &str, key: &str| -> Option<toml::Value> {
        supply.iter().find(|(s, k, _)| *s == section && k == key).map(|(_, _, v)| v.clone()).or_else(|| root_ws.get(section.strip_prefix("workspace.").unwrap_or(section)).and_then(|t| t.get(key)).cloned())
    };
    let mut members = Vec::new();
    for &x in &crates {
        let r = &results[x];
        members.push(r.root_dir.clone());
        let file = ws.root.join(&r.root_dir).join("Cargo.toml");
        let Ok(text) = fs::read_to_string(&file) else { continue };
        let Some(own) = own_of(&r.root_dir) else { continue };
        let resolved: Option<toml::Table> = graphs.get(x).and_then(|g| g.as_ref()).and_then(|(_, g)| g["manifests"]["Cargo.toml"].as_str()).and_then(|m| toml::from_str(m).ok());
        let tag = graphs.get(x).and_then(|g| g.as_ref()).and_then(|(v, _)| ModelComponent::load(repo, &r.id).ok().flatten().and_then(|m| m.tag_of(&v.hash))).filter(|t| crate::semver::Semver::parse(t).is_some());
        let mut wanted: Vec<(&'static str, String, toml::Value)> = Vec::new();
        let mut unsupplied: Vec<String> = Vec::new();
        let inherits = |v: &toml::Value| v.get("workspace").and_then(|w| w.as_bool()) == Some(true);
        for (k, _) in own.get("package").and_then(|p| p.as_table()).into_iter().flatten().filter(|(_, v)| inherits(v)) {
            let want = if k == "version" { tag.clone().map(toml::Value::String) } else { resolved.as_ref().and_then(|m| m.get("package")?.get(k).cloned()) };
            match want {
                Some(w) => wanted.push(("workspace.package", k.clone(), w)),
                None => unsupplied.push(format!("{k}.workspace")),
            }
        }
        for (section, key, spec) in dep_specs(&own).into_iter().filter(|(_, _, s)| inherits(s)) {
            let Some(resolved_spec) = resolved.as_ref().and_then(|m| dep_spec_at(m, &section, &key)) else {
                unsupplied.push(format!("{key}.workspace"));
                continue;
            };
            match workspace_dependency(&resolved_spec, &spec, &key, &dir_of, &version_here) {
                Some(w) => wanted.push(("workspace.dependencies", key.clone(), w)),
                None => unsupplied.push(format!("{key}.workspace")),
            }
        }
        if own.get("lints").is_some_and(inherits) {
            match resolved.as_ref().and_then(|m| m.get("lints").cloned()) {
                Some(l) => {
                    for (tool, t) in l.as_table().into_iter().flatten() {
                        wanted.push(("workspace.lints", tool.clone(), t.clone()));
                    }
                }
                None => unsupplied.push("lints.workspace".into()),
            }
        }
        let conflicts: Vec<String> = wanted.iter().filter(|(s, k, v)| has(&supply, s, k).is_some_and(|e| e != *v)).map(|(s, k, _)| format!("[{s}] {k}")).collect();
        if !conflicts.is_empty() || !unsupplied.is_empty() {
            // (what it inherits can't come from this workspace's root as its repository had it: the manifest its graph
            // resolved, as it builds anywhere)
            if let Some(manifest) = graphs.get(x).and_then(|g| g.as_ref()).and_then(|(_, g)| g["manifests"]["Cargo.toml"].as_str()) {
                let mut here = crate_manifest_here(manifest, &r.root_dir, tag.as_deref(), &crate_dirs);
                if let Ok(mut m) = toml::from_str::<toml::Table>(&here) {
                    if m.remove("workspace").is_some() {
                        here = toml::to_string(&m).unwrap_or(here);
                    }
                }
                fs::write(&file, here)?;
                let why = if conflicts.is_empty() { format!("its workspace's {} aren't recorded", unsupplied.join(", ")) } else { format!("this workspace sets {} otherwise", conflicts.join(", ")) };
                notes.push(format!("wrote {}/Cargo.toml with what it inherits resolved: {why}", r.root_dir));
            }
            continue;
        }
        for w in wanted {
            if has(&supply, w.0, &w.1).is_none() {
                supply.push(w);
            }
        }
        // a root crate's own workspace (this one is the crate's now), a path dependency pointing where its crate
        // isn't: what status and snap derive the same way (cargo::built_here)
        let (here, rewrote) = crate::cargo::built_here(&text, &r.root_dir, &crate_dirs);
        if !rewrote.is_empty() {
            fs::write(&file, &here)?;
            notes.push(format!("{}/Cargo.toml: rewrote {} to build here", r.root_dir, rewrote.join(", ")));
            if !mark.contains(&r.id) {
                mark.push(r.id.clone());
            }
        }
    }
    // the crates relocated or rewritten marked so (in .bitmap, or bit.lock: committed with the workspace) - what lets
    // status and snap read a Cargo.toml built here as the recorded one; never a crate of the repository's own the import
    // left as it is (a newer version of it, imported where it is)
    if !mark.is_empty() {
        let mut bitmap = ws.bitmap()?;
        let mut marked = false;
        for e in bitmap.entries.iter_mut().filter(|e| mark.contains(&e.id())) {
            if !crate::cargo::is_imported_crate(&e.value) {
                if let Some(o) = e.value.as_object_mut() {
                    o.insert(crate::cargo::IMPORTED_CRATE.into(), serde_json::Value::Bool(true));
                    marked = true;
                }
            }
        }
        if marked {
            ws.write_bitmap(&bitmap)?;
        }
    }
    if !supply.is_empty() {
        let mut out = root_src.clone();
        for section in ["workspace.package", "workspace.dependencies", "workspace.lints"] {
            let entries: Vec<(String, toml::Value)> = supply.iter().filter(|(s, _, _)| *s == section).map(|(_, k, v)| (k.clone(), v.clone())).collect();
            if !entries.is_empty() {
                out = with_table_entries(&out, section, &entries);
            }
        }
        fs::write(&root_file, out)?;
        let keys: Vec<String> = supply.iter().map(|(s, k, _)| format!("{}.{k}", s.trim_start_matches("workspace."))).collect();
        notes.push(format!("Cargo.toml: added what the imported crates inherit from their workspace ({})", keys.join(", ")));
    }
    // 3. the `[patch]` redirects their repository's root had onto crates tracked here (Tokio's `[patch.crates-io]`:
    // crates depending on one another by version), pointed at those crates' folders here - so the crates build with
    // one another, as they did there, and their component dependencies read as recorded
    let depended: BTreeSet<String> = crates
        .iter()
        .filter_map(|&x| own_of(&results[x].root_dir))
        .flat_map(|own| dep_specs(&own).into_iter().map(|(_, key, spec)| spec.get("package").and_then(|p| p.as_str()).map(String::from).unwrap_or(key)))
        .collect();
    let mut patches: Vec<(String, String, toml::Value)> = Vec::new();
    for &x in &crates {
        let Some(cfg) = graphs.get(x).and_then(|g| g.as_ref()).and_then(|(_, g)| g["workspace"]["Cargo.toml"].as_str()).and_then(|c| toml::from_str::<toml::Table>(c).ok()) else { continue };
        for (source, entries) in cfg.get("patch").and_then(|p| p.as_table()).into_iter().flatten() {
            for (key, spec) in entries.as_table().into_iter().flatten() {
                if spec.get("path").is_none() {
                    continue;
                }
                let krate = spec.get("package").and_then(|p| p.as_str()).unwrap_or(key);
                let Some(dir) = dir_of(krate).filter(|_| depended.contains(krate)) else { continue };
                if patches.iter().any(|(s, k, _)| s == source && k == key) {
                    continue;
                }
                let mut here = toml::Table::new();
                here.insert("path".into(), toml::Value::String(dir));
                if krate != key {
                    here.insert("package".into(), toml::Value::String(krate.to_string()));
                }
                patches.push((source.clone(), key.clone(), toml::Value::Table(here)));
            }
        }
    }
    if !patches.is_empty() {
        let src = fs::read_to_string(&root_file).unwrap_or_else(|_| root_src.clone());
        let existing: toml::Table = toml::from_str(&src).unwrap_or_default();
        // (a source this root patches already, however its URL is written there: its key here)
        let key_here = |source: &str| -> String {
            let canonical = crate::core_envs::cargo_source_key(source);
            existing.get("patch").and_then(|p| p.as_table()).and_then(|p| p.keys().find(|k| crate::core_envs::cargo_source_key(k) == canonical).cloned()).unwrap_or_else(|| source.to_string())
        };
        let set = |source: &str, key: &str| existing.get("patch").and_then(|p| p.get(source)).and_then(|t| t.get(key)).cloned();
        let mut out = src.clone();
        let mut added: Vec<String> = Vec::new();
        let sources: BTreeSet<&String> = patches.iter().map(|(s, _, _)| s).collect();
        for recorded in sources {
            let source = &key_here(recorded);
            let mut entries: Vec<(String, toml::Value)> = Vec::new();
            for (_, key, v) in patches.iter().filter(|(s, _, _)| s == recorded) {
                match set(source, key) {
                    None => entries.push((key.clone(), v.clone())),
                    Some(e) if e != *v => notes.push(format!("Cargo.toml: kept its [patch.{source}] {key} (the imported crates' repository patched it to the crate tracked here, {})", v.get("path").and_then(|p| p.as_str()).unwrap_or_default())),
                    Some(_) => {}
                }
            }
            if entries.is_empty() {
                continue;
            }
            match with_patch_entries(&out, source, &entries) {
                Some(text) => {
                    added.extend(entries.iter().map(|(k, _)| format!("{source}.{k}")));
                    out = text;
                }
                None => {
                    let wanted: Vec<String> = entries.iter().map(|(k, v)| format!("{k} = {v}")).collect();
                    notes.push(format!("Cargo.toml: left as it is - add to its [patch.\"{source}\"] what the imported crates' repository patched: {}", wanted.join("; ")));
                }
            }
        }
        if !added.is_empty() {
            fs::write(&root_file, out)?;
            notes.push(format!("Cargo.toml: patched the imported crates' dependencies on one another to their folders here, as their repository did ({})", added.join(", ")));
        }
    }
    Ok(members)
}

/// `[patch.<source>]` entries added to a root Cargo.toml as text, the rest of the file byte for byte (its comments, its
/// order): under the source's table header where there is one (`[patch.crates-io]`, `[patch."https://…"]`, however
/// spaced or commented), else in a new table at the end. None when that can't be done as text - the source's table
/// defined another way (dotted keys, an inline table) - or the result doesn't read back as the file with exactly these
/// entries added.
fn with_patch_entries(src: &str, source: &str, entries: &[(String, toml::Value)]) -> Option<String> {
    let bare = |k: &str| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let quote = |k: &str| if bare(k) { k.to_string() } else { toml::Value::String(k.to_string()).to_string() };
    // (the file's own line ending: a CRLF file stays CRLF)
    let eol = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: String = entries.iter().map(|(k, v)| format!("{} = {v}{eol}", quote(k))).collect();
    let header = format!("[patch.{}]", quote(source));
    // a line that is the source's table header, as TOML reads it
    let is_header = |line: &str| {
        let t = line.trim_start();
        t.starts_with('[')
            && !t.starts_with("[[")
            && toml::from_str::<toml::Table>(line).ok().is_some_and(|d| d.len() == 1 && d.get("patch").and_then(|p| p.as_table()).is_some_and(|p| p.len() == 1 && p.get(source).is_some_and(|t| t.as_table().is_some_and(|t| t.is_empty()))))
    };
    // (a line inside a multi-line string is text, never a header)
    let in_string = lines_in_multiline_string(src);
    let mut at = None;
    let mut pos = 0;
    for (n, line) in src.split_inclusive('\n').enumerate() {
        pos += line.len();
        if !in_string.get(n).copied().unwrap_or(false) && is_header(line) {
            at = Some(pos);
            break;
        }
    }
    let before: toml::Table = toml::from_str(src).ok()?;
    let text = match at {
        Some(i) => {
            let sep = if src[..i].ends_with('\n') { "" } else { eol };
            format!("{}{sep}{lines}{}", &src[..i], &src[i..])
        }
        // (the table there another way: a header would define it twice)
        None if before.get("patch").and_then(|p| p.get(source)).is_some() => return None,
        None => {
            let sep = if src.is_empty() || src.ends_with('\n') { "" } else { eol };
            format!("{src}{sep}{eol}{header}{eol}{lines}")
        }
    };
    // read back: the file as it was, with exactly these entries added
    let mut after: toml::Table = toml::from_str(&text).ok()?;
    let patch = after.get_mut("patch")?.as_table_mut()?;
    let table = patch.get_mut(source)?.as_table_mut()?;
    for (k, v) in entries {
        if table.remove(k).as_ref() != Some(v) {
            return None;
        }
    }
    if at.is_none() && table.is_empty() {
        patch.remove(source);
        if patch.is_empty() {
            after.remove("patch");
        }
    }
    (after == before).then_some(text)
}

/// For each line of a TOML document (as `split_inclusive('\n')` cuts it), whether it starts inside a multi-line string
/// (`"""…"""`, `'''…'''`): the strings and comments before it read as TOML reads them.
fn lines_in_multiline_string(src: &str) -> Vec<bool> {
    #[derive(Clone, Copy, PartialEq)]
    enum In {
        Toml,
        Basic,
        Literal,
    }
    let mut state = In::Toml;
    let mut out = Vec::new();
    for line in src.split_inclusive('\n') {
        out.push(state != In::Toml);
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let three = |q: u8| b.len() >= i + 3 && b[i] == q && b[i + 1] == q && b[i + 2] == q;
            match state {
                In::Toml => match b[i] {
                    b'#' => break,
                    b'"' if three(b'"') => {
                        state = In::Basic;
                        i += 3;
                        continue;
                    }
                    b'\'' if three(b'\'') => {
                        state = In::Literal;
                        i += 3;
                        continue;
                    }
                    q @ (b'"' | b'\'') => {
                        // a one-line string: to its closing quote (a basic one's escapes skipped)
                        i += 1;
                        while i < b.len() && b[i] != q && b[i] != b'\n' {
                            i += if q == b'"' && b[i] == b'\\' { 2 } else { 1 };
                        }
                    }
                    _ => {}
                },
                In::Basic if b[i] == b'\\' => {
                    i += 2;
                    continue;
                }
                In::Basic if three(b'"') => {
                    state = In::Toml;
                    i += 3;
                    continue;
                }
                In::Literal if three(b'\'') => {
                    state = In::Toml;
                    i += 3;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
    }
    out
}

/// A manifest's dependency tables: (section - `dependencies`, `target.<cfg>.dev-dependencies` - key, spec).
pub(crate) fn dep_specs(m: &toml::Table) -> Vec<(String, String, toml::Value)> {
    let mut out = Vec::new();
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        for (key, spec) in m.get(k).and_then(|t| t.as_table()).into_iter().flatten() {
            out.push((k.to_string(), key.clone(), spec.clone()));
        }
    }
    for (cfg, t) in m.get("target").and_then(|t| t.as_table()).into_iter().flatten() {
        for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (key, spec) in t.get(k).and_then(|t| t.as_table()).into_iter().flatten() {
                out.push((format!("target.{cfg}.{k}"), key.clone(), spec.clone()));
            }
        }
    }
    out
}

/// The dependency `key` in `section` (as [`dep_specs`] names it) of a manifest.
fn dep_spec_at(m: &toml::Table, section: &str, key: &str) -> Option<toml::Value> {
    match section.strip_prefix("target.") {
        Some(rest) => {
            let (cfg, k) = rest.rsplit_once('.')?;
            m.get("target")?.get(cfg)?.get(k)?.get(key).cloned()
        }
        None => m.get(section)?.get(key).cloned(),
    }
}

/// A manifest's path dependencies: (the crate's name, its path).
pub(crate) fn path_deps(m: &toml::Table) -> Vec<(String, String)> {
    dep_specs(m).into_iter().filter_map(|(_, key, spec)| Some((spec.get("package").and_then(|p| p.as_str()).unwrap_or(&key).to_string(), spec.get("path")?.as_str()?.to_string()))).collect()
}

/// The `[workspace.dependencies]` entry a crate inheriting `key` (its own spec `own`) needs, from the spec its graph
/// resolved: without what the crate adds itself (its features, `optional`), a path at that crate's folder here (and
/// the version its Cargo.toml there has), an exact pin (`=1.2.0`, what a version's graph records) as the requirement
/// it was. None: a path dependency on a crate
/// this workspace doesn't have.
fn workspace_dependency(resolved: &toml::Value, own: &toml::Value, key: &str, dir_of: &dyn Fn(&str) -> Option<String>, version_of: &dyn Fn(&str) -> Option<String>) -> Option<toml::Value> {
    let Some(t) = resolved.as_table() else { return Some(resolved.clone()) };
    let mut t = t.clone();
    t.remove("optional");
    let own_features: Vec<&toml::Value> = own.get("features").and_then(|f| f.as_array()).into_iter().flatten().collect();
    if let Some(f) = t.get_mut("features").and_then(|f| f.as_array_mut()) {
        f.retain(|x| !own_features.contains(&x));
        if f.is_empty() {
            t.remove("features");
        }
    }
    if t.contains_key("path") {
        let krate = t.get("package").and_then(|p| p.as_str()).unwrap_or(key).to_string();
        let dir = dir_of(&krate)?;
        // (the version it requires: the one that crate's own Cargo.toml here says - the graph's pin is the crate's Bit
        // version, which a workspace not writing versions into its manifests doesn't have there)
        match version_of(&dir) {
            Some(v) => t.insert("version".into(), toml::Value::String(v)),
            None => t.remove("version"),
        };
        t.insert("path".into(), toml::Value::String(dir));
    } else if let Some(v) = t.get("version").and_then(|v| v.as_str()).and_then(|v| v.strip_prefix('=')).map(String::from) {
        t.insert("version".into(), toml::Value::String(v));
    }
    Some(toml::Value::Table(t))
}

/// `rel` (a manifest's relative path) from the workspace-relative `base`, workspace-relative. None when it leaves the
/// workspace.
pub(crate) fn join_relative(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// A TOML text with `entries` added to its `[section]` table (made at the end when it has none), as text.
fn with_table_entries(src: &str, section: &str, entries: &[(String, toml::Value)]) -> String {
    let bare = |k: &str| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let lines: String = entries
        .iter()
        .map(|(k, v)| {
            let key = if bare(k) { k.clone() } else { toml::Value::String(k.clone()).to_string() };
            format!("{key} = {v}\n")
        })
        .collect();
    let header = format!("[{section}]");
    // a header line as TOML reads it: `[ workspace.package ]  # shared`
    let header_of = |line: &str| -> Option<String> {
        let t = line.trim();
        if !t.starts_with('[') || t.starts_with("[[") {
            return None;
        }
        let end = t.find(']')?;
        Some(format!("[{}]", t[1..end].split('.').map(|p| p.trim()).collect::<Vec<_>>().join(".")))
    };
    let mut at = None;
    let mut pos = 0;
    for line in src.split_inclusive('\n') {
        pos += line.len();
        if header_of(line).as_deref() == Some(header.as_str()) {
            at = Some(pos);
            break;
        }
    }
    let parsed = |s: &str| toml::from_str::<toml::Table>(s).ok();
    // the section already there another way (`package.edition = ...` under `[workspace]`, an inline table): a table
    // header would define it twice
    let defined = parsed(src).is_some_and(|t| section.split('.').try_fold(toml::Value::Table(t), |v, k| v.get(k).cloned().ok_or(())).is_ok());
    let text = match at {
        Some(i) => {
            let sep = if src[..i].ends_with('\n') { "" } else { "\n" };
            Some(format!("{}{sep}{lines}{}", &src[..i], &src[i..]))
        }
        None if !defined => Some(format!("{}\n\n{header}\n{lines}", src.trim_end())),
        None => None,
    };
    let has_all = |s: &str| {
        parsed(s).is_some_and(|t| {
            let sec = section.split('.').try_fold(toml::Value::Table(t), |v, k| v.get(k).cloned().ok_or(()));
            sec.is_ok_and(|sec| entries.iter().all(|(k, v)| sec.get(k) == Some(v)))
        })
    };
    if let Some(text) = text.filter(|t| has_all(t)) {
        return text;
    }
    // (else the document edited as data: its comments lost, never a table twice)
    let Some(mut doc) = parsed(src) else { return src.to_string() };
    let mut t = &mut doc;
    for k in section.split('.') {
        let next = t.entry(k.to_string()).or_insert_with(|| toml::Value::Table(Default::default()));
        let Some(tbl) = next.as_table_mut() else { return src.to_string() };
        t = tbl;
    }
    for (k, v) in entries {
        t.insert(k.clone(), v.clone());
    }
    toml::to_string(&doc).unwrap_or_else(|_| src.to_string())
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
pub(crate) fn relative(from: &str, to: &str) -> String {
    let f: Vec<&str> = from.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), f.len() - common).collect();
    parts.extend(t[common..].iter().map(|s| s.to_string()));
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// `dirs` added to the `members` list of the `section` table in `file`, as text (the file's formatting, comments and
/// line endings kept - `crate::toml_text`): into its `members = [ … ]` where it is, one line or several, else a
/// `members` line under the section; the file written from `fresh` when absent (an empty `fresh`: left alone). An
/// edit that wouldn't read as the members added (a section written another way) isn't made: said, with what to add.
/// None when nothing changed; else what was done.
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
    let quoted: Vec<String> = new.iter().map(|d| toml::Value::String(d.to_string()).to_string()).collect();
    let name = file.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    let not_edited = || Ok(Some(format!("{} has no {section} bitx can add to as text: add {} to its members", file.display(), quoted.join(", "))));
    // the section's header line (`[ workspace ]  # the build` too) and where its body ends: the next header, an array
    // of tables' (`[[tool.uv.index]]`) too
    let header_of = |line: &str| -> Option<String> {
        let t = line[..crate::toml_text::code_end(line)].trim();
        if t.starts_with("[[") {
            return Some(t.to_string());
        }
        (t.starts_with('[') && t.ends_with(']')).then(|| format!("[{}]", t[1..t.len() - 1].split('.').map(str::trim).collect::<Vec<_>>().join(".")))
    };
    let (mut pos, mut body, mut end) = (0, None, src.len());
    for line in src.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        match (body, header_of(line)) {
            (None, Some(h)) if h == section => body = Some(pos),
            (Some(_), Some(_)) => {
                end = start;
                break;
            }
            _ => {}
        }
    }
    let Some(body) = body else { return not_edited() };
    // into its `members = [ … ]` where it is - its layout and comments kept - else a `members` line under the header
    let out = match crate::toml_text::key_line(&src, body, end, "members") {
        Some(at) => match crate::toml_text::array_span(&src, at).and_then(|(open, close)| crate::toml_text::append_to_array(&src, open, close, &quoted)) {
            Some(out) => out,
            None => return not_edited(),
        },
        None => {
            // (in the header line's ending; a header ending the file gets one)
            let nl = if src[..body].ends_with("\r\n") {
                "\r\n"
            } else if src[..body].ends_with('\n') {
                "\n"
            } else {
                crate::toml_text::line_ending(&src)
            };
            let eof = if src[..body].ends_with('\n') { "" } else { nl };
            format!("{}{eof}members = [{}]{nl}{}", &src[..body], quoted.join(", "), &src[body..])
        }
    };
    // (what it reads as: the members added, nothing else - else the file left as it was, and said)
    // (its whole members array - tables, multi-line strings and all - and the rest of the document, members taken out)
    let reads = |text: &str| -> Option<(Vec<toml::Value>, toml::Value)> {
        let mut doc = toml::Value::Table(toml::from_str::<toml::Table>(text).ok()?);
        let mut v = &mut doc;
        for k in section.trim_matches(['[', ']']).split('.') {
            v = v.get_mut(k)?;
        }
        let members = match v.as_table_mut()?.remove("members") {
            Some(toml::Value::Array(a)) => a,
            Some(_) => return None,
            None => Vec::new(),
        };
        Some((members, doc))
    };
    let Some((mut expected, rest)) = reads(&src) else { return not_edited() };
    expected.extend(new.iter().map(|d| toml::Value::String(d.to_string())));
    if reads(&out) != Some((expected, rest)) {
        return not_edited();
    }
    fs::write(file, out)?;
    Ok(Some(format!("added {} to {name}'s members", quoted.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// members added to a root its author wrote, as text: a multi-line `members` with a comment after its last item
    /// (it was joined onto one line, the comment swallowing the rest: the file no longer parsed), a `#` inside a
    /// string, an item elsewhere starting like `members`, CRLF line endings - each kept as written
    #[test]
    fn members_are_added_where_the_author_wrote_them() {
        let d = std::env::temp_dir().join(format!("bitx-members-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        let f = d.join("pyproject.toml");
        let add = |src: &str, dirs: &[&str]| -> (String, Option<String>) {
            fs::write(&f, src).unwrap();
            let note = register_members(&f, "[tool.uv.workspace]", &dirs.iter().map(|x| x.to_string()).collect::<Vec<_>>(), "").unwrap();
            (fs::read_to_string(&f).unwrap(), note)
        };
        let (out, note) = add("[tool.uv.workspace]\nmembers = [\n    \"x/*\",  # globbed\n]\n", &["remote/acme-money", "remote/acme-tax"]);
        assert_eq!(out, "[tool.uv.workspace]\nmembers = [\n    \"x/*\",  # globbed\n    \"remote/acme-money\",\n    \"remote/acme-tax\",\n]\n");
        assert!(note.unwrap().starts_with("added "));
        // a `#` in a string, and an exclude list whose item starts like the key, before it
        let src = "[tool.uv.workspace]\nexclude = [\n    \"members = old\",\n]\nmembers = [\n    \"libs/a#1\"  # odd name\n]\n";
        let (out, _) = add(src, &["remote/b"]);
        assert_eq!(out, src.replace("    \"libs/a#1\"  # odd name\n", "    \"libs/a#1\",  # odd name\n    \"remote/b\",\n"));
        // CRLF: the added lines too
        let (out, _) = add("[tool.uv.workspace]\r\nmembers = [\r\n    \"x/*\",  # globbed\r\n]\r\n", &["remote/b"]);
        assert_eq!(out, "[tool.uv.workspace]\r\nmembers = [\r\n    \"x/*\",  # globbed\r\n    \"remote/b\",\r\n]\r\n");
        let (out, _) = add("# root\r\n[tool.uv.workspace]  # ours\r\n\r\n[tool.ruff]\r\nx = 1\r\n", &["remote/b"]);
        assert_eq!(out, "# root\r\n[tool.uv.workspace]  # ours\r\nmembers = [\"remote/b\"]\r\n\r\n[tool.ruff]\r\nx = 1\r\n");
        // one line, as before; a glob covering it: nothing
        let (out, _) = add("[tool.uv.workspace]\nmembers = [\"libs/*\"]\n", &["libs/a", "remote/b"]);
        assert_eq!(out, "[tool.uv.workspace]\nmembers = [\"libs/*\", \"remote/b\"]\n");
        // a section it can't edit as text (an inline table): said, the file left as it was
        let src = "[tool.uv]\nworkspace = { members = [\"a\"] }\n";
        let (out, note) = add(src, &["remote/b"]);
        assert_eq!(out, src);
        assert!(note.unwrap().contains("add \"remote/b\" to its members"));
        // a multi-line string among the members (a table's): its text kept, the members after it
        let src = "[tool.uv.workspace]\nmembers = [\n    \"a\",\n    { x = \"\"\"\nfoo # bar\"\"\" },\n]\n";
        let (out, _) = add(src, &["remote/b"]);
        assert_eq!(out, src.replace("},\n]", "},\n    \"remote/b\",\n]"));
        // the closing bracket on the last member's line, as before
        let (out, _) = add("[tool.uv.workspace]\nmembers = [\n    \"a\"]\n", &["remote/b"]);
        assert_eq!(out, "[tool.uv.workspace]\nmembers = [\n    \"a\", \"remote/b\"]\n");
        // the header ending the file, no line ending after it
        let (out, _) = add("[project]\nname = \"r\"\n[tool.uv.workspace]", &["remote/b"]);
        assert_eq!(out, "[project]\nname = \"r\"\n[tool.uv.workspace]\nmembers = [\"remote/b\"]\n");
        // a later array of tables with its own `members`: not the section's
        let src = "[tool.uv.workspace]\n\n[[tool.uv.index]]\nname = \"x\"\nmembers = 1\n";
        let (out, _) = add(src, &["remote/b"]);
        assert_eq!(out, "[tool.uv.workspace]\nmembers = [\"remote/b\"]\n\n[[tool.uv.index]]\nname = \"x\"\nmembers = 1\n");
        // the first member on the key line: the added ones indented as the others
        let (out, _) = add("[tool.uv.workspace]\nmembers = [\"a\",\n           \"b\",\n]\n", &["remote/c"]);
        assert_eq!(out, "[tool.uv.workspace]\nmembers = [\"a\",\n           \"b\",\n           \"remote/c\",\n]\n");
        // an edit reading as anything but the members added (a dotted key under the section): not made, said
        let src = "[tool.uv.workspace]\nmembers.x = [\"a\"]\n";
        let (out, note) = add(src, &["remote/b"]);
        assert_eq!(out, src);
        assert!(note.unwrap().contains("add \"remote/b\" to its members"));
        let _ = fs::remove_dir_all(&d);
    }

    /// test tooling appended to a root's groups as text: its comments, order and layout kept; a package any group
    /// names already not added again, to another group either
    #[test]
    fn test_tooling_is_appended_to_a_roots_groups_as_text() {
        let s = |x: &str| toml::Value::String(x.into());
        let src = "# the workspace\n[tool.uv.workspace]\nmembers = [\"a\"]  # its projects\n\n[dependency-groups]\n# what the tests run with\ntest = [\n    \"pytest<9\",  # pinned\n    \"hypothesis\"  # fuzz\n]\nlint = [\"ruff\"]\nempty = []\n\n[tool.ruff]\nline-length = 100\n";
        let out = append_to_group(src, "test", &[s("coverage[toml]==7.6.1")]).unwrap();
        assert!(out.contains("    \"hypothesis\",  # fuzz\n    \"coverage[toml]==7.6.1\",\n]"), "{out}");
        let out = append_to_group(&out, "lint", &[s("mypy")]).unwrap();
        assert!(out.contains("lint = [\"ruff\", \"mypy\"]"), "{out}");
        let out = append_to_group(&out, "empty", &[s("x")]).unwrap();
        assert!(out.contains("empty = [\"x\"]"), "{out}");
        let out = append_to_group(&out, "dev", &[s("pytest==8.3.4 ; python_version < '3.10'")]).unwrap();
        assert!(out.contains("[dependency-groups]\ndev = [\"pytest==8.3.4 ; python_version < '3.10'\"]\n# what the tests run with"), "{out}");
        assert!(out.starts_with("# the workspace\n[tool.uv.workspace]\nmembers = [\"a\"]  # its projects\n") && out.ends_with("[tool.ruff]\nline-length = 100\n"), "{out}");
        let t: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(t["dependency-groups"]["test"].as_array().unwrap().len(), 3, "{out}");
        assert_eq!(append_to_group("[tool.uv.workspace]\nmembers = []\n", "dev", &[s("pytest")]).unwrap(), "[tool.uv.workspace]\nmembers = []\n\n[dependency-groups]\ndev = [\"pytest\"]\n");
        // through the merge: pytest named by `test`, so no `dev` pin of it; the file as it was otherwise
        let d = std::env::temp_dir().join(format!("bitx-uv-groups-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("pyproject.toml"), src).unwrap();
        assert!(merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest==9.2.0")])]).unwrap().is_none());
        assert_eq!(fs::read_to_string(d.join("pyproject.toml")).unwrap(), src);
        assert!(merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest==9.2.0"), s("pytest-cov==6.0.0")])]).unwrap().is_some());
        let out = fs::read_to_string(d.join("pyproject.toml")).unwrap();
        assert_eq!(out, src.replace("[dependency-groups]\n", "[dependency-groups]\ndev = [\"pytest-cov==6.0.0\"]\n"));
        // a group it can't edit as text (an inline table of groups): said, the file untouched
        fs::write(d.join("pyproject.toml"), "dependency-groups = { lint = [\"ruff\"] }\n\n[tool.uv.workspace]\nmembers = []\n").unwrap();
        let note = merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest")])]).unwrap().unwrap();
        assert!(note.contains("add the Python projects' test tooling") && note.contains("dev = [\"pytest\"]"), "{note}");
        let _ = fs::remove_dir_all(&d);
    }

    /// a root's groups edited through `crate::toml_text`: a `#` inside the last item's string (a URL's fragment) isn't
    /// a comment, an item of another group starting like the group's key isn't its key line, a CRLF file's added lines
    /// end in CRLF; an edit reading as anything but the groups added isn't made
    #[test]
    fn groups_are_appended_as_toml_reads_them() {
        let s = |x: &str| toml::Value::String(x.into());
        // (a) a `#` in the last item's string
        let src = "[dependency-groups]\ndev = [\n    \"foo @ https://h/x#egg=foo\"  # pinned\n]\n";
        assert_eq!(append_to_group(src, "dev", &[s("bar")]).unwrap(), "[dependency-groups]\ndev = [\n    \"foo @ https://h/x#egg=foo\",  # pinned\n    \"bar\",\n]\n");
        // (b) an item of another group starting like the key
        let src = "[dependency-groups]\nlint = [\n    \"dev==1.0\",\n]\ndev = [\"pytest\"]\n";
        assert_eq!(append_to_group(src, "dev", &[s("ruff")]).unwrap(), "[dependency-groups]\nlint = [\n    \"dev==1.0\",\n]\ndev = [\"pytest\", \"ruff\"]\n");
        // (c) CRLF: into an array, a new group line, a new table
        let src = "[dependency-groups]\r\ndev = [\r\n    \"pytest\",  # ours\r\n]\r\n";
        assert_eq!(append_to_group(src, "dev", &[s("ruff")]).unwrap(), "[dependency-groups]\r\ndev = [\r\n    \"pytest\",  # ours\r\n    \"ruff\",\r\n]\r\n");
        assert_eq!(append_to_group(src, "lint", &[s("ruff")]).unwrap(), "[dependency-groups]\r\nlint = [\"ruff\"]\r\ndev = [\r\n    \"pytest\",  # ours\r\n]\r\n");
        assert_eq!(append_to_group("[tool.uv.workspace]\r\nmembers = []\r\n", "dev", &[s("x")]).unwrap(), "[tool.uv.workspace]\r\nmembers = []\r\n\r\n[dependency-groups]\r\ndev = [\"x\"]\r\n");
        // the header ending the file; a later array of tables isn't the table's body
        assert_eq!(append_to_group("[dependency-groups]", "dev", &[s("x")]).unwrap(), "[dependency-groups]\ndev = [\"x\"]\n");
        let src = "[dependency-groups]\n\n[[tool.uv.index]]\ndev = 1\n";
        assert_eq!(append_to_group(src, "dev", &[s("x")]).unwrap(), "[dependency-groups]\ndev = [\"x\"]\n\n[[tool.uv.index]]\ndev = 1\n");
        // through the merge, each edit verified: a group under a dotted key (`dev.x`) - said, the file untouched
        let d = std::env::temp_dir().join(format!("bitx-uv-groups-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        let f = d.join("pyproject.toml");
        let src = "[dependency-groups]\nlint = [\"ruff\"]\ndev.x = 1\n";
        fs::write(&f, src).unwrap();
        let note = merge_dependency_groups(&f, &[("lint".into(), vec![s("mypy")]), ("dev".into(), vec![s("pytest")])]).unwrap().unwrap();
        assert!(note.contains("add the Python projects' test tooling"), "{note}");
        assert_eq!(fs::read_to_string(&f).unwrap(), src);
        let _ = fs::remove_dir_all(&d);
    }

    /// one import's two edits of a root its author wrote - members, then the test tooling's group - each made on the
    /// other's result: a commented CRLF root keeps its text, both added in CRLF
    #[test]
    fn members_and_groups_compose_in_one_root() {
        let s = |x: &str| toml::Value::String(x.into());
        let d = std::env::temp_dir().join(format!("bitx-uv-both-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        let f = d.join("pyproject.toml");
        let src = "# our projects\r\n[tool.uv.workspace]\r\nmembers = [\r\n    \"libs/*\",  # globbed\r\n]\r\n\r\n[dependency-groups]  # ours\r\nlint = [\r\n    \"dev==1.0\",\r\n    \"ruff @ https://h/x#egg=ruff\"  # pinned\r\n]\r\n\r\n[tool.ruff]\r\nline-length = 100\r\n";
        fs::write(&f, src).unwrap();
        assert!(register_members(&f, "[tool.uv.workspace]", &["s/money".to_string()], "").unwrap().unwrap().starts_with("added "));
        assert!(merge_dependency_groups(&f, &[("dev".into(), vec![s("pytest==8.3.4")]), ("lint".into(), vec![s("mypy")])]).unwrap().unwrap().starts_with("added "));
        let want = src
            .replace("  # globbed\r\n", "  # globbed\r\n    \"s/money\",\r\n")
            .replace("[dependency-groups]  # ours\r\n", "[dependency-groups]  # ours\r\ndev = [\"pytest==8.3.4\"]\r\n")
            .replace("egg=ruff\"  # pinned\r\n", "egg=ruff\",  # pinned\r\n    \"mypy\",\r\n");
        assert_eq!(fs::read_to_string(&f).unwrap(), want);
        let _ = fs::remove_dir_all(&d);
    }

    /// The uv workspace root for imported Python projects: its members' list, registered into, and their test tooling
    /// merged into its dependency groups - each requirement once, by name
    #[test]
    fn a_uv_workspace_root_here_takes_the_imported_projects_test_tooling_once() {
        let d = std::env::temp_dir().join(format!("bitx-uv-root-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(d.join("s/root")).unwrap();
        fs::create_dir_all(d.join("s/money")).unwrap();
        fs::write(d.join("s/root/pyproject.toml"), "[project]\nname = \"root\"\nversion = \"0.0.0\"\n\n[tool.uv]\npackage = false\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n\n[dependency-groups]\ndev = [\"pytest>=8\"]\n").unwrap();
        fs::write(d.join("s/money/pyproject.toml"), "[project]\nname = \"money\"\nversion = \"1.0.0\"\n\n[tool.uv.sources]\ntax = { workspace = true }\n").unwrap();
        assert!(crate::python::is_virtual(&d.join("s/root")) && !crate::python::is_virtual(&d.join("s/money")));
        assert!(crate::python::uses_workspace_sources(&d.join("s/money")) && !crate::python::uses_workspace_sources(&d.join("s/root/x")));
        let src = "[tool.uv.workspace]\nmembers = []\n";
        fs::write(d.join("pyproject.toml"), src).unwrap();
        register_members(&d.join("pyproject.toml"), "[tool.uv.workspace]", &["s/money".to_string()], "").unwrap();
        let s = |x: &str| toml::Value::String(x.into());
        assert!(merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest>=7")])]).unwrap().is_some());
        // again, and a member's recorded pin of it: nothing twice; a new one added
        assert!(merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest>=7")])]).unwrap().is_none());
        assert!(merge_dependency_groups(&d.join("pyproject.toml"), &[("dev".into(), vec![s("pytest==8.3.4"), s("ruff")]), ("tests".into(), vec![s("pytest-cov")])]).unwrap().is_some());
        let out = fs::read_to_string(d.join("pyproject.toml")).unwrap();
        let t: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(t["tool"]["uv"]["workspace"]["members"].as_array().unwrap(), &vec![s("s/money")], "{out}");
        assert_eq!(t["dependency-groups"]["dev"].as_array().unwrap(), &vec![s("pytest>=7"), s("ruff")], "{out}");
        assert_eq!(t["dependency-groups"]["tests"].as_array().unwrap(), &vec![s("pytest-cov")], "{out}");
        assert!(t.get("project").is_none(), "{out}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_crates_own_manifest_is_edited_as_text_only_where_it_cant_build() {
        let rg = "[package]\nname = \"rg\" # the binary\nedition.workspace = true\n\n[dependencies]\ngrep = { version = \"0.3\", path = \"crates/grep\" }\n\n[workspace]\nmembers = [\n  \"crates/grep\",\n]\n\n[workspace.package]\nedition = \"2021\"\n\n[profile.release]\ndebug = 1\n";
        let out = crate::cargo::with_path(&crate::cargo::without_workspace_tables(rg), "crates/grep", "../grep");
        assert_eq!(out, "[package]\nname = \"rg\" # the binary\nedition.workspace = true\n\n[dependencies]\ngrep = { version = \"0.3\", path = \"../grep\" }\n\n[profile.release]\ndebug = 1\n");
        assert_eq!(join_relative("s/searcher", "../matcher").as_deref(), Some("s/matcher"));
        assert_eq!(join_relative("s", "../../x"), None);
        let root = with_table_entries("[workspace]\nmembers = []\n", "workspace.package", &[("edition".into(), toml::Value::String("2021".into()))]);
        let root = with_table_entries(&root, "workspace.package", &[("license".into(), toml::Value::String("MIT".into()))]);
        let t: toml::Table = toml::from_str(&root).unwrap();
        assert_eq!(t["workspace"]["package"]["edition"].as_str(), Some("2021"), "{root}");
        assert_eq!(t["workspace"]["package"]["license"].as_str(), Some("MIT"), "{root}");
        // a workspace dependency's entry: what the crate adds itself out, the path at the crate here
        let resolved: toml::Value = toml::from_str::<toml::Table>("d = { version = \"=0.1.1\", path = \"../core\", features = [\"a\", \"b\"], optional = true }").unwrap()["d"].clone();
        let own: toml::Value = toml::from_str::<toml::Table>("d = { workspace = true, features = [\"b\"], optional = true }").unwrap()["d"].clone();
        let w = workspace_dependency(&resolved, &own, "core", &|_| Some("s/core".into()), &|_| Some("0.3.0".into())).unwrap();
        assert_eq!(w.to_string(), toml::from_str::<toml::Table>("d = { version = \"0.3.0\", path = \"s/core\", features = [\"a\"] }").unwrap()["d"].to_string());
    }

    #[test]
    fn root_entries_go_into_the_section_however_the_root_writes_it() {
        let e = |k: &str, v: &str| vec![(k.to_string(), toml::Value::String(v.into()))];
        let get = |s: &str, k: &str| toml::from_str::<toml::Table>(s).unwrap_or_else(|e| panic!("{e}\n{s}"))["workspace"]["package"][k].as_str().map(String::from);
        // a header with spaces and a comment: the same table, comments kept
        let out = with_table_entries("[workspace]\nmembers = []\n\n[ workspace . package ]  # shared\nlicense = \"MIT\"\n", "workspace.package", &e("edition", "2021"));
        assert_eq!(get(&out, "edition").as_deref(), Some("2021"));
        assert!(out.contains("# shared") && out.matches("package").count() == 1, "{out}");
        // dotted keys under [workspace]: never a second definition
        let out = with_table_entries("[workspace]\nmembers = []\npackage.license = \"MIT\"\n", "workspace.package", &e("edition", "2021"));
        assert_eq!((get(&out, "edition").as_deref(), get(&out, "license").as_deref()), (Some("2021"), Some("MIT")), "{out}");
        // an inline table
        let out = with_table_entries("[workspace]\nmembers = []\npackage = { license = \"MIT\" }\n", "workspace.package", &e("edition", "2021"));
        assert_eq!((get(&out, "edition").as_deref(), get(&out, "license").as_deref()), (Some("2021"), Some("MIT")), "{out}");
        // none yet: the table made at the end
        let out = with_table_entries("[workspace]\nmembers = []\n", "workspace.package", &e("edition", "2021"));
        assert!(out.ends_with("[workspace.package]\nedition = \"2021\"\n"), "{out}");
    }

    #[test]
    fn a_crate_manifest_needing_nothing_stays_as_recorded() {
        let src = "[package]\nname = \"cli\"\nversion = \"0.1.1\"\nedition = \"2021\"\n\n[dependencies]\n";
        assert_eq!(crate_manifest_here(src, "s/cli", Some("0.1.1"), &[]), src);
        // a path dependency re-pointed: rewritten
        let dep = "[package]\nname = \"cli\"\nversion = \"0.1.1\"\n\n[dependencies]\ncore = { path = \"../core\" }\n";
        let out = crate_manifest_here(dep, "s/cli", None, &[("core".into(), "t/core".into())]);
        assert!(out.contains("path = \"../../t/core\""), "{out}");
    }

    /// the imported crates' `[patch]` redirects written to the root as text: the rest of the file byte for byte, a git
    /// repository's under its quoted URL, into its table when there's one; never when the table is defined otherwise
    #[test]
    fn patch_entries_go_under_their_source() {
        let path = |p: &str| -> Vec<(String, toml::Value)> {
            let mut t = toml::Table::new();
            t.insert("path".into(), toml::Value::String(p.into()));
            vec![("util".into(), toml::Value::Table(t))]
        };
        let src = "# root\n[workspace]\nmembers = [\"remote/util\"] # here\n\n[profile.dev] # fast\nopt-level = 1\n";
        let out = with_patch_entries(src, "crates-io", &path("remote/util")).unwrap();
        assert_eq!(out, format!("{src}\n[patch.crates-io]\nutil = {{ path = \"remote/util\" }}\n"));
        let url = "file:///srv/git/Util.git";
        let out = with_patch_entries(src, url, &path("remote/util")).unwrap();
        assert_eq!(out, format!("{src}\n[patch.\"{url}\"]\nutil = {{ path = \"remote/util\" }}\n"));
        // into the table there, however written
        let with = format!("{src}\n[ patch . \"{url}\" ]  # ours\nother = {{ path = \"x\" }}\n");
        let out = with_patch_entries(&with, url, &path("remote/util")).unwrap();
        assert!(out.starts_with(&format!("{src}\n[ patch . \"{url}\" ]  # ours\nutil = {{ path = \"remote/util\" }}\nother")), "{out}");
        // defined another way: not as text
        let dotted = format!("{src}\n[patch]\n\"{url}\".other = {{ path = \"x\" }}\n");
        assert_eq!(with_patch_entries(&dotted, url, &path("remote/util")), None);
    }

    /// a CRLF root gets CRLF lines; a lookalike header inside a multi-line string isn't the table's
    #[test]
    fn patch_entries_keep_the_files_line_endings_and_skip_strings() {
        let path = || -> Vec<(String, toml::Value)> {
            let mut t = toml::Table::new();
            t.insert("path".into(), toml::Value::String("remote/util".into()));
            vec![("util".into(), toml::Value::Table(t))]
        };
        let crlf = "# root\r\n[workspace]\r\nmembers = []\r\n";
        let out = with_patch_entries(crlf, "crates-io", &path()).unwrap();
        assert_eq!(out, format!("{crlf}\r\n[patch.crates-io]\r\nutil = {{ path = \"remote/util\" }}\r\n"));
        assert!(!out.replace("\r\n", "").contains('\n'), "{out:?}");
        let into = "[workspace]\r\nmembers = []\r\n\r\n[patch.crates-io]\r\nother = { path = \"o\" }\r\n";
        let out = with_patch_entries(into, "crates-io", &path()).unwrap();
        assert!(out.contains("[patch.crates-io]\r\nutil = { path = \"remote/util\" }\r\nother") && !out.replace("\r\n", "").contains('\n'), "{out:?}");
        // a lookalike in a multi-line string (basic and literal) before the real header
        for (open, close) in [("\"\"\"", "\"\"\""), ("'''", "'''")] {
            let src = format!("[workspace]\nmembers = []\n\n[workspace.metadata.notes]\ntext = {open}\n[patch.crates-io]\nnot a table\n{close}\n\n[patch.crates-io]\nother = {{ path = \"o\" }}\n");
            let out = with_patch_entries(&src, "crates-io", &path()).unwrap_or_else(|| panic!("the real table found: {src}"));
            assert!(out.contains("[patch.crates-io]\nnot a table\n") && out.contains("[patch.crates-io]\nutil = { path = \"remote/util\" }\nother"), "{out}");
        }
        assert_eq!(lines_in_multiline_string("a = \"\"\"x\nb\n\"\"\"\nc = '#\"\"\"'\nd\n"), vec![false, true, true, false, false]);
    }
}
