//! Legacy's build pipeline, run as legacy runs it: Bit's own builder (from Bit's runtime, build_pipeline.js) computes
//! the env's build/snap/tag pipelines - the env's tasks and the ones aspects register, their order, phases
//! (`location`) and dependencies - and runs every task's own code with its pre-build and post-build, skipping the
//! tasks after a failed dependency. The capsules are bitx's: a dir per component (its files and package.json; the
//! dependencies resolved through `<root>/node_modules`: the workspace's install cloned under the root (`build_store`)
//! with the built components' packages pointing at their capsules, and Bit's runtime for an env's dependency the
//! workspace lacks; a capsule's own `node_modules` for the versions its component gets that the root's aren't), never
//! an install of their own. The tasks bitx implements natively (ExtractSchema) run in bitx
//! when the builder reaches them, called back over the host's protocol.

use std::collections::HashMap;
use crate::program::BIT;
use crate::platform::Canonical;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::local_build::TaskRun;
use crate::models::ComponentId;
use crate::workspace::Workspace;

// (with the guard on Bit's dependencies cache: deps_cache_guard.js)
pub(crate) const HOST: &str = concat!(include_str!("build_pipeline.js"), include_str!("deps_cache_guard.js"));
pub(crate) const SCHEMA_TASK: (&str, &str) = ("teambit.semantics/schema", "ExtractSchema");
/// legacy's schema artifact (schema.task.ts: SCHEMA_ARTIFACT_NAME, getSchemaArtifactPath)
pub(crate) const SCHEMA_ARTIFACT: (&str, &str) = ("schema", "artifacts/schema.json");

/// The pipeline that runs after the build pipeline (legacy's tagListener): a snap's or a tag's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deploy {
    Snap,
    Tag,
}

/// Legacy's builder options.
#[derive(Debug, Clone, Default)]
pub struct PipelineOptions {
    /// the snap or tag pipeline after the build pipeline (`bitx build`: none)
    pub deploy: Option<Deploy>,
    /// no tester task (`--skip-tests`)
    pub skip_tests: bool,
    /// tasks left out: a task's name, its aspect id or `<aspect>:<name>` (`--skip-tasks`)
    pub skip_tasks: Vec<String>,
    /// only these tasks (`bitx build --tasks`), the same forms
    pub tasks: Vec<String>,
    /// the tester's and linter's failures don't stop the snap/tag pipeline (`--loose`)
    pub loose: bool,
    /// components (bare ids) the tester task leaves out: their package's own test script runs instead, as `bitx test`
    /// runs it
    pub script_tested: Vec<String>,
    /// the components' own aspects (their Versions' extensions, an app type's aspect among them) loaded before the
    /// pipeline, failing it when one can't be - legacy's sign loads them (a sign's workspace configures none)
    pub load_component_aspects: bool,
}

/// A component's capsule: its dir, and its package's name (what the other capsules require it by).
#[derive(Debug, Clone)]
pub struct Capsule {
    pub id: ComponentId,
    pub dir: PathBuf,
    pub package: String,
}

/// An artifact a task produced for a component: legacy's artifact object, its files still in the capsule.
#[derive(Debug, Clone)]
pub struct Artifact {
    /// name, description, generatedBy, storage, task - in legacy's order, without the files
    pub object: Value,
    /// the dir the files' paths are relative to
    pub root: PathBuf,
    pub files: Vec<String>,
}

/// What the pipeline recorded for a component (legacy's RawBuilderData).
#[derive(Debug, Clone, Default)]
pub struct ComponentBuild {
    pub pipeline: Vec<Value>,
    pub aspects_data: Vec<Value>,
    pub artifacts: Vec<Artifact>,
    pub bit_version: Option<String>,
}

#[derive(Debug, Default)]
pub struct PipelineRun {
    /// every task of the pipelines that ran, in order
    pub tasks: Vec<TaskRun>,
    pub components: HashMap<ComponentId, ComponentBuild>,
    /// whether the snap/tag pipeline ran (it doesn't after a failed build pipeline)
    pub deployed: bool,
}

/// Where a workspace's capsules go, one dir per workspace: where legacy keeps its own (~/Library/Caches on macOS and
/// Linux alike, %LOCALAPPDATA% on Windows), in bitx's dir. Never under a dot-dir (the tasks' globs, like Jest's
/// testMatch, skip dot paths) or a node_modules (Jest and bundlers skip those).
pub fn capsules_root(ws: &Workspace) -> PathBuf {
    let key = crate::hash::sha1_hex(ws.root.to_string_lossy().as_bytes());
    let cache = match std::env::var_os("LOCALAPPDATA").filter(|d| cfg!(windows) && !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => crate::platform::home_dir().join("Library").join("Caches"),
    };
    cache.join("bitx").join("capsules").join(&key[..12])
}

/// The workspace's capsules root, ready for a build: emptied but for its package store (`build_store`, kept for the
/// next build), by its real path (as legacy's capsules are: a task matching files against capsule paths sees one
/// form), and locked - one build of a workspace at a time works in it, the next waits. The lock goes with the value.
pub struct BuildRoot {
    pub dir: PathBuf,
    _lock: std::fs::File,
}

pub fn prepare_root(ws: &Workspace) -> Result<BuildRoot> {
    let root = capsules_root(ws);
    std::fs::create_dir_all(&root)?;
    let lock = lock_root(&root)?;
    for e in std::fs::read_dir(&root)?.flatten() {
        if e.file_name() == "node_modules" && e.file_type().is_ok_and(|t| t.is_dir()) {
            clear_node_modules(&e.path())?;
        } else {
            crate::platform::remove_link(&e.path());
        }
    }
    Ok(BuildRoot { dir: root.canonical()?, _lock: lock })
}

/// `--reuse-capsules` (legacy's): the builds of this process run in the capsules the last build left, as they are.
static REUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the last build ran on, in its capsules root: its capsules and compile-only capsules (`--reuse-capsules` runs
/// on them again).
const LAST_BUILD: &str = ".bitx-last-build.json";

/// Turns `--reuse-capsules` on for this process: the builds reuse the capsules root as the last build left it (see
/// [`reuse_root`]), with the task cache off - nothing read from it, nothing written to it.
pub fn reuse_capsules() {
    REUSE.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::task_cache::disable();
}

pub fn reusing() -> bool {
    REUSE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Records what a build runs on (its capsules, its compile-only ones) in its capsules root, for a later
/// `--reuse-capsules`.
pub fn record_build(root: &Path, capsules: &[Capsule], compile_only: &[Capsule]) -> Result<()> {
    let list = |cs: &[Capsule]| cs.iter().map(|c| json!({ "scope": c.id.scope, "name": c.id.name, "dir": c.dir, "package": c.package })).collect::<Vec<_>>();
    std::fs::write(root.join(LAST_BUILD), serde_json::to_vec_pretty(&json!({ "capsules": list(capsules), "compileOnly": list(compile_only) }))?)?;
    Ok(())
}

/// The components the last build of the workspace built (`--reuse-capsules` without ids builds them again). An error
/// when there's no build to reuse.
pub fn last_build_ids(ws: &Workspace) -> Result<Vec<ComponentId>> {
    Ok(last_build(&capsules_root(ws))?.0.into_iter().map(|c| c.id).collect())
}

fn last_build(root: &Path) -> Result<(Vec<Capsule>, Vec<Capsule>)> {
    let none = || anyhow!("--reuse-capsules: there's no earlier build to reuse in {} - build once without it first", root.display());
    let v: Value = std::fs::read(root.join(LAST_BUILD)).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(none)?;
    let list = |k: &str| -> Vec<Capsule> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| Some(Capsule { id: ComponentId::new(c["scope"].as_str()?, c["name"].as_str()?), dir: PathBuf::from(c["dir"].as_str()?), package: c["package"].as_str()?.to_string() }))
            .collect()
    };
    let (capsules, compile_only) = (list("capsules"), list("compileOnly"));
    if capsules.is_empty() || capsules.iter().chain(&compile_only).any(|c| !c.dir.is_dir()) {
        return Err(none());
    }
    Ok((capsules, compile_only))
}

/// `--reuse-capsules`: the workspace's capsules root as the last build left it - locked, nothing cleared, cloned,
/// linked or rewritten - with the capsules of `ids` and the last build's compile-only capsules. An error when there's
/// no earlier build, or it didn't build one of `ids`. Says which dir it reuses.
pub fn reuse_root(ws: &Workspace, ids: &[ComponentId]) -> Result<(BuildRoot, Vec<Capsule>, Vec<Capsule>)> {
    let root = capsules_root(ws);
    if !root.is_dir() {
        return Err(last_build(&root).unwrap_err());
    }
    let lock = lock_root(&root)?;
    let (all, compile_only) = last_build(&root)?;
    let missing: Vec<String> = ids.iter().filter(|id| !all.iter().any(|c| &c.id == *id)).map(|id| id.to_string()).collect();
    if !missing.is_empty() {
        return Err(anyhow!("--reuse-capsules: the last build didn't build {} - build {} without --reuse-capsules first", missing.join(", "), if missing.len() == 1 { "it" } else { "them" }));
    }
    let capsules: Vec<Capsule> = all.into_iter().filter(|c| ids.contains(&c.id)).collect();
    let dir = root.canonical()?;
    // (one line, kept above the live line)
    crate::progress::step(format!("reusing the capsules in {} as the last build left them: no package store clone, no relink, no files rewritten, no task cache", dir.display()), None);
    Ok((BuildRoot { dir, _lock: lock }, capsules, compile_only))
}

/// An exclusive lock on `<root>.lock` (flock on Unix, LockFileEx on Windows; released with the file); waits for a
/// build holding it.
fn lock_root(root: &Path) -> Result<std::fs::File> {
    let path = root.with_extension("lock");
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).with_context(|| format!("locking {}", path.display()))?;
    crate::diag::lock::flock(&f, &path, "the workspace's build lock", None, || crate::progress::phase("waiting for another build of this workspace", 0)).with_context(|| format!("locking {}", path.display()))?;
    Ok(f)
}

/// A capsules root's node_modules emptied but for its package store.
fn clear_node_modules(nm: &Path) -> Result<()> {
    for e in std::fs::read_dir(nm)?.flatten() {
        if e.file_name() != crate::build_store::STORE_DIR {
            crate::platform::remove_link(&e.path());
        }
    }
    Ok(())
}

/// The capsules' dir names: a component's name (`scope.name` when two components share it).
pub fn capsule_dir_names(ids: &[ComponentId]) -> HashMap<ComponentId, String> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for id in ids {
        *count.entry(id.name.as_str()).or_default() += 1;
    }
    ids.iter()
        .map(|id| {
            let n = id.name.replace('/', ".");
            (id.clone(), if count[id.name.as_str()] > 1 { format!("{}.{n}", id.scope) } else { n })
        })
        .collect()
}

/// The capsules of workspace components as they are now (`bitx build`): each one's files and its workspace
/// package.json (the link's, as bitx installs it), in a fresh dir under `root`.
pub fn workspace_capsules(ws: &Workspace, ids: &[ComponentId], root: &Path) -> Result<Vec<Capsule>> {
    let bitmap = ws.bitmap()?;
    let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
    let names = capsule_dir_names(ids);
    let report = crate::status::status(ws)?;
    let mut capsules = Vec::new();
    for id in ids {
        let entry = bitmap.entries.iter().find(|e| &e.id() == id).ok_or_else(|| anyhow!("{id} isn't in the workspace"))?;
        let root_dir = entry.root_dir().to_string();
        let nested: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| d.starts_with(&format!("{root_dir}/"))).collect();
        let dir = root.join(&names[id]);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        for f in crate::workspace::files::component_files(&ignore, &root_dir, &nested)? {
            if f.relative_path == "package.json" {
                continue;
            }
            let p = dir.join(&f.relative_path);
            std::fs::create_dir_all(p.parent().unwrap_or(&dir))?;
            std::fs::copy(&f.abs, &p)?;
        }
        let pkg = crate::deps::detect::component_package_name(id);
        let linked: Option<Value> = std::fs::read(ws.root.join("node_modules").join(&pkg).join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let mut pj = linked.unwrap_or_else(|| json!({ "name": pkg, "version": "0.0.0", "main": format!("dist/{}", entry.main_file().rsplit_once('.').map(|(b, _)| format!("{b}.js")).unwrap_or_default()) }));
        if let Some(st) = report.components.iter().find(|c| &c.id == id) {
            add_manifest(ws, &bitmap, &mut pj, st);
        }
        let package = pj["name"].as_str().unwrap_or(&pkg).to_string();
        std::fs::write(dir.join("package.json"), format!("{}\n", crate::json::stringify_indent(&pj, 2)?))?;
        capsules.push(Capsule { id: id.clone(), dir, package });
    }
    Ok(capsules)
}

/// A workspace component's capsule package.json as legacy's isolator writes it, on its workspace link's: the
/// dependencies by lifecycle (an optional runtime one under optionalDependencies, an optional peer marked in
/// peerDependenciesMeta: legacy toDependenciesManifest), component dependencies at their package versions (a peer
/// component at its range), and the component's teambit.pkg/pkg `packageJson` props (legacy's mergeToNewProps; the
/// name and dependencies stay Bit's). Not what only the workspace link carries (`pack::WORKSPACE_LINK_ONLY`).
fn add_manifest(ws: &Workspace, bitmap: &crate::workspace::BitMap, pj: &mut Value, st: &crate::status::ComponentStatus) {
    let (mut deps, mut dev, mut peers, mut optional, mut peer_meta) = (serde_json::Map::new(), serde_json::Map::new(), serde_json::Map::new(), serde_json::Map::new(), serde_json::Map::new());
    for p in &st.issues.ordered.packages {
        let is_optional = p.optional == Some(true);
        match p.lifecycle {
            "dev" => dev.insert(p.name.clone(), json!(p.version)),
            "peer" => {
                if is_optional {
                    peer_meta.insert(p.name.clone(), json!({ "optional": true }));
                }
                peers.insert(p.name.clone(), json!(p.version))
            }
            _ if is_optional => optional.insert(p.name.clone(), json!(p.version)),
            _ => deps.insert(p.name.clone(), json!(p.version)),
        };
    }
    for c in st.issues.ordered.components.iter().filter(|c| c.id != st.id) {
        if let Some(range) = &c.peer_range {
            peers.insert(c.package_name.clone(), json!(range));
        } else if st.fs_component_deps.contains(&c.id) {
            // legacy's getCurrentPackageJson: a workspace component's package version (getComponentPackageVersion: its
            // link's, what its capsule says), else the version this component depends on (snapToSemver) - not the
            // root's copy, which may be another component's version
            let version = if bitmap.entries.iter().any(|e| e.id() == c.id) {
                let linked: Option<Value> = std::fs::read(ws.root.join("node_modules").join(&c.package_name).join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
                linked.as_ref().and_then(|l| l["version"].as_str().map(String::from)).unwrap_or_else(|| "*".into())
            } else if c.version.is_empty() {
                "*".to_string()
            } else {
                crate::config_merge::snap_to_semver(&c.version)
            };
            if c.dev { &mut dev } else { &mut deps }.insert(c.package_name.clone(), json!(version));
        }
    }
    let Some(obj) = pj.as_object_mut() else { return };
    for k in crate::pack::WORKSPACE_LINK_ONLY {
        obj.shift_remove(k);
    }
    for (key, map) in [("dependencies", deps), ("devDependencies", dev), ("peerDependencies", peers), ("optionalDependencies", optional), ("peerDependenciesMeta", peer_meta)] {
        if !map.is_empty() || obj.contains_key(key) {
            obj.insert(key.to_string(), Value::Object(map));
        }
    }
    let pkg_config = st.issues.extensions.iter().find(|(n, _, _)| n == "teambit.pkg/pkg").map(|(_, c, _)| c["packageJson"].clone());
    for (k, v) in pkg_config.as_ref().and_then(Value::as_object).into_iter().flatten() {
        if !["name", "dependencies", "devDependencies", "peerDependencies", "extensions"].contains(&k.as_str()) {
            obj.insert(k.clone(), v.clone());
        }
    }
}

/// Copies the capsules (what the pipeline built in them) to `out/<capsule dir>` (`bitx build`'s build/), fresh; not
/// a capsule's `node_modules` (links into the build root's store).
pub fn mirror_capsules(capsules: &[Capsule], out: &Path) -> Result<()> {
    for c in capsules {
        let Some(name) = c.dir.file_name() else { continue };
        let target = out.join(name);
        if target.exists() {
            std::fs::remove_dir_all(&target)?;
        }
        copy_dir(&c.dir, &target, true)?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path, top: bool) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let kind = e.file_type()?;
        if top && e.file_name() == "node_modules" {
            continue;
        }
        if kind.is_dir() {
            copy_dir(&src, &dst, false)?;
        } else if kind.is_file() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// `<root>/node_modules`, what every capsule resolves its dependencies from (Node looks up the capsule's parent
/// dirs), laid out as legacy's capsules root is: its own package store (`build_store`, a clone of the workspace's)
/// and a link per package at its top ([`root_packages`]: the workspace's root, its `@types` packages as legacy's
/// dedupe has them) - into that store when the package is in it, so every package's real path is under the root;
/// else at the package (Bit's runtime, as legacy links Bit's own aspects; a package the build root fetched) - except
/// the capsules' own packages, which point at their capsules (legacy links capsules to each other). A link into the
/// store the install's plan doesn't have at the root (an older install's) is left out. Each capsule gets its
/// component's own versions too ([`link_capsule_versions`]).
/// Returns the workspace components outside the build that the root holds as their workspace copies (not their
/// published packages), as compile-only capsules: the host compiles those the build reaches with their own envs
/// before the build's compile ([`run`]), as legacy's isolator keeps them capsules its compiler task compiles.
pub fn link_root_node_modules(ws: &Workspace, root: &Path, capsules: &[Capsule]) -> Result<Vec<Capsule>> {
    let started = std::time::Instant::now();
    let nm = root.join("node_modules");
    if nm.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        clear_node_modules(&nm)?;
    } else {
        crate::platform::remove_link(&nm);
    }
    std::fs::create_dir_all(&nm)?;
    let own: HashMap<&str, &Path> = capsules.iter().map(|c| (c.package.as_str(), c.dir.as_path())).collect();
    let ws_nm = ws.root.join("node_modules");
    let store = crate::build_store::ensure(&ws_nm, &nm)?;
    let planned = planned_roots(&ws_nm);
    // what the workspace's root resolves each package to (its real path); a link into the store the install's plan
    // doesn't have at the root (an older install's) is left out (a dangling link of the install isn't the capsules'
    // business)
    let ws_root: HashMap<String, PathBuf> = crate::build_store::top_level_packages(&ws_nm)
        .into_iter()
        .filter(|(p, target)| !own.contains_key(p.as_str()) && !(store.as_ref().is_some_and(|s| s.locate(target).is_some()) && planned.as_ref().is_some_and(|r| !r.contains(p))))
        .collect();
    // (an npm-style install of real dirs, without a store: its root holds every package, the transitive ones too -
    // the capsules resolve it as it is)
    let Resolution { at_root, own_of } = match &store {
        Some(store) => root_packages(ws, root, &ws_nm, &ws_root, store, capsules),
        None => Resolution { at_root: ws_root.clone(), own_of: HashMap::new() },
    };
    for (p, target) in at_root.iter().filter(|(p, _)| !own.contains_key(p.as_str())) {
        match store.as_ref().and_then(|s| s.locate(target)) {
            Some(copy) => crate::platform::link_dir(&copy, &nm.join(p))?,
            None => crate::platform::link_dir_absolute(target, &nm.join(p))?,
        }
    }
    for (pkg, dir) in &own {
        crate::platform::link_dir_absolute(dir, &nm.join(pkg))?;
    }
    let mut compile_only = Vec::new();
    if let Some(store) = &store {
        let versions = OwnVersions { store, own_of: &own_of };
        link_capsule_versions(capsules, &versions)?;
        let bitmap = ws.bitmap()?;
        let outside = components_outside(&ws_nm, &own);
        prune_deps(&root.join(DEPS_DIR), &outside.iter().map(|(p, _)| p.as_str()).collect());
        // an exported, unmodified dependency as its published package (legacy's isolator installs it from the
        // registry: filterUnmodifiedExportedDependencies) - its dist and declarations as its env built them. The
        // workspace's copy holds bitx's workspace compile, without declarations: a dependent's type-check through an
        // `exports` `types` condition at dist/*.d.ts would miss its type-only exports
        let published = published_outside(ws, &bitmap, &outside, &own);
        // the others beside the capsules, outside node_modules, as legacy's capsule of a dependency is: tools treat
        // what's in node_modules as a library - TypeScript doesn't type-check a `.ts` entry there (TS7016: no
        // declarations), Jest doesn't transform it - and a workspace component is resolved as source
        {
            use rayon::prelude::*;
            outside.par_iter().try_for_each(|(pkg, dir)| {
                let at = root.join(DEPS_DIR).join(pkg);
                match published.get(pkg) {
                    Some(from) => crate::build_store::copy_package(from, &at),
                    None => store.materialize(dir, &at),
                }
            })?;
        }
        for (pkg, dir) in &outside {
            let at = root.join(DEPS_DIR).join(pkg);
            crate::platform::link_dir(&at, &nm.join(pkg))?;
            link_own_versions(pkg, &at.join("node_modules"), &versions)?;
            let id = component_of_package(dir);
            if let Some(id) = id.filter(|_| !published.contains_key(pkg)) {
                // (its compile rewrites its package.json - the source `types` hidden - and writes its dist: never into
                // a file shared with the workspace's copy, as a hard link would be where the root can't clone)
                own_file(&at.join("package.json"))?;
                compile_only.push(Capsule { id, dir: at, package: pkg.clone() });
            }
        }
    }
    crate::progress::log(&format!("capsules root node_modules linked in {} ms", started.elapsed().as_millis()));
    Ok(compile_only)
}

/// A file made the copy's own: a hard link to another copy's file replaced by a file of its own, with its content.
fn own_file(path: &Path) -> Result<()> {
    let Ok(bytes) = std::fs::read(path) else { return Ok(()) };
    let tmp = path.with_extension("bitx-own");
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The workspace components outside the build (bitx's component links at the top of the workspace's node_modules,
/// real dirs) and their package dirs: what the build root gets a copy of
/// ([`crate::build_store::StoreMap::materialize`]) rather than a link into the workspace - every one, as legacy's
/// capsules hold the whole graph: a link left to the workspace has a component reached only through another (the
/// workspace's package.json of a component doesn't list its component dependencies) load its source, and its
/// React, from the workspace. Copy-on-write clones and a component's few source files: cheap even by the hundred.
fn components_outside(ws_nm: &Path, own: &HashMap<&str, &Path>) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = crate::build_store::top_level_packages(ws_nm)
        .into_iter()
        .filter(|(name, _)| !own.contains_key(name.as_str()) && crate::compile::is_component_link_dir(ws_nm, name))
        .map(|(name, _)| {
            let dir = ws_nm.join(&name);
            (name, dir)
        })
        .collect();
    out.sort();
    out
}

/// The workspace components outside the build that the build root takes as their published packages, by package
/// name: the extracted package in bitx's store. As legacy's isolator decides (filterUnmodifiedExportedDependencies,
/// then enforceDependencyClosedPackageSet): only what the build reaches (its capsules' dependencies, and theirs), each
/// exported, unmodified, its version's package on the registry with declarations (a version that wasn't built or
/// published isn't there), and no package whose dependencies lead - directly or through others - to a component the
/// build builds or one that stays the workspace's copy: that one stays the workspace's copy too, as legacy keeps it a
/// capsule. Anything else (a new or modified component, a registry that can't be read) keeps the workspace's copy.
/// Each lookup is bounded ([`PUBLISHED_LOOKUP`]), a host that fails to answer isn't asked again in the build, and an
/// answer (published or not) is remembered for the process.
fn published_outside(ws: &Workspace, bitmap: &crate::workspace::bitmap::BitMap, outside: &[(String, PathBuf)], own: &HashMap<&str, &Path>) -> HashMap<String, PathBuf> {
    use rayon::prelude::*;
    use std::collections::HashSet;
    if outside.is_empty() {
        return HashMap::new();
    }
    let outside_dirs: HashMap<&str, &Path> = outside.iter().map(|(p, d)| (p.as_str(), d.as_path())).collect();
    // what the build reaches: its capsules' dependencies, then each reached package's (its published package's when
    // it has one - a workspace link's package.json doesn't list its component dependencies)
    let mut reached: Vec<String> = Vec::new();
    let mut frontier: Vec<String> = own.values().flat_map(|d| package_deps(&read_package_json(d), true)).filter(|n| outside_dirs.contains_key(n.as_str())).collect();
    frontier.sort();
    frontier.dedup();
    if frontier.is_empty() {
        return HashMap::new();
    }
    let modified: HashSet<ComponentId> = match crate::status::quick_status(ws) {
        Ok((modified, new)) => modified.into_iter().chain(new).collect(),
        Err(e) => {
            crate::progress::log(&format!("build root: the workspace's modified components unknown ({e:#}): the components outside the build are the workspace's copies"));
            return HashMap::new();
        }
    };
    let Ok(store) = crate::install::registry::Store::open() else { return HashMap::new() };
    let regs = crate::install::registry::Registries::load(&ws.root, crate::remote::GlobalConfig::load().token());
    let dl = crate::install::registry::Downloader::new();
    let down: std::sync::Mutex<HashSet<String>> = Default::default();
    // package name -> its published package (dir, package.json)
    let mut published: HashMap<String, (PathBuf, Value)> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    while !frontier.is_empty() {
        let level: Vec<String> = frontier.drain(..).filter(|n| seen.insert(n.clone())).collect();
        reached.extend(level.iter().cloned());
        let found: Vec<(String, Option<(PathBuf, Value)>)> = level
            .par_iter()
            .map(|pkg| {
                let dir = outside_dirs[pkg.as_str()];
                let version = installable_version(bitmap, &modified, dir);
                let got = version.and_then(|v| match published_package(&regs, &dl, &store, &down, pkg, &v) {
                    Ok(d) => {
                        let pj = read_package_json(&d);
                        if declares_types(&d, &pj) {
                            crate::progress::log(&format!("build root: {pkg}@{v} as its published package"));
                            Some((d, pj))
                        } else {
                            crate::progress::log(&format!("build root: {pkg}@{v} is published without declarations: the workspace's copy"));
                            None
                        }
                    }
                    Err(e) => {
                        crate::progress::log(&format!("build root: {pkg}@{v} isn't installable from the registry ({e}): the workspace's copy"));
                        None
                    }
                });
                (pkg.clone(), got)
            })
            .collect();
        for (pkg, got) in found {
            let deps = match &got {
                Some((_, pj)) => package_deps(pj, false),
                None => package_deps(&read_package_json(outside_dirs[pkg.as_str()]), false),
            };
            frontier.extend(deps.into_iter().filter(|n| outside_dirs.contains_key(n.as_str()) && !seen.contains(n)));
            if let Some(p) = got {
                published.insert(pkg, p);
            }
        }
        frontier.sort();
        frontier.dedup();
    }
    // dependency-closed (legacy's enforceDependencyClosedPackageSet): a published package reaching a component the
    // build builds, or a workspace copy, stays a workspace copy itself - until nothing changes
    loop {
        let back: Vec<String> = published
            .iter()
            .filter(|(_, (_, pj))| package_deps(pj, false).iter().any(|n| own.contains_key(n.as_str()) || (outside_dirs.contains_key(n.as_str()) && !published.contains_key(n))))
            .map(|(p, _)| p.clone())
            .collect();
        if back.is_empty() {
            break;
        }
        for p in back {
            crate::progress::log(&format!("build root: {p} depends on a component the build builds or takes from the workspace: the workspace's copy"));
            published.remove(&p);
        }
    }
    published.into_iter().map(|(p, (d, _))| (p, d)).collect()
}

/// How long a build waits for a registry's answer about one dependency's package before it takes the workspace's copy.
const PUBLISHED_LOOKUP: std::time::Duration = std::time::Duration::from_secs(8);

/// The registry version of a workspace component outside the build, when it can be installed: exported (a scope in
/// .bitmap, not local-only), not new, not modified - its link's `version` (a tag, or `0.0.0-<hash>` for a snap).
fn installable_version(bitmap: &crate::workspace::bitmap::BitMap, modified: &std::collections::HashSet<ComponentId>, dir: &Path) -> Option<String> {
    let id = component_of_package(dir)?;
    let entry = bitmap.entries.iter().find(|e| e.id() == id)?;
    if entry.scope().is_empty() || entry.is_new() || entry.local_only() || modified.contains(&id) {
        return None;
    }
    read_package_json(dir)["version"].as_str().filter(|v| !v.is_empty()).map(String::from)
}

fn read_package_json(dir: &Path) -> Value {
    std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

/// The package names a package.json depends on (runtime, peer, optional; `dev` too).
fn package_deps(pj: &Value, dev: bool) -> Vec<String> {
    let mut keys = vec!["dependencies", "peerDependencies", "optionalDependencies"];
    if dev {
        keys.push("devDependencies");
    }
    keys.iter().flat_map(|k| pj[*k].as_object().into_iter().flatten().map(|(n, _)| n.clone())).collect()
}

/// `name@version`'s published package, extracted in bitx's store: the workspace's file scopes' packages first, then a
/// known integrity the store holds, then the registry - one bounded request ([`PUBLISHED_LOOKUP`]), not asked when its
/// host already failed to answer in this build (`down`, and install's host cut-off). An answer is remembered for the
/// process; a failure to connect isn't (it marks the host down instead).
fn published_package(regs: &crate::install::registry::Registries, dl: &crate::install::registry::Downloader, store: &crate::install::registry::Store, down: &std::sync::Mutex<std::collections::HashSet<String>>, name: &str, version: &str) -> std::result::Result<PathBuf, String> {
    use crate::install::registry::connection_level;
    static ANSWERS: std::sync::Mutex<Option<HashMap<String, std::result::Result<PathBuf, String>>>> = std::sync::Mutex::new(None);
    let key = format!("{name}@{version}");
    if let Some(a) = ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key).cloned()) {
        return a;
    }
    let remember = |a: std::result::Result<PathBuf, String>| {
        ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key.clone(), a.clone());
        a
    };
    let in_store = |integrity: &str| store.path_for(integrity).ok().filter(|_| store.has(integrity));
    // a file scope's package: its integrity read locally
    if let Ok(Some(i)) = regs.scope_packages().integrity(name, version) {
        if let Some(d) = in_store(&i) {
            return remember(Ok(d));
        }
        return match dl.fetch_into_store(regs, store, name, version, &i, true) {
            Ok(_) => remember(store.path_for(&i).map_err(|e| format!("{e:#}"))),
            Err(e) => Err(format!("{e:#}")),
        };
    }
    if let Some(d) = crate::install::registry::cached_integrity(name, version).and_then(|i| in_store(&i)) {
        return remember(Ok(d));
    }
    let registry = regs.registry_for(name);
    let host = crate::install::npm_config::host_of(&registry).unwrap_or_default();
    if down.lock().unwrap_or_else(|e| e.into_inner()).contains(&host) || regs.host_cut_off(&registry, 1).is_some() {
        return Err(format!("{host} didn't answer earlier in this build"));
    }
    let mark_down = |url: &str| {
        regs.note_connection(url, true);
        down.lock().unwrap_or_else(|e| e.into_inner()).insert(host.clone());
    };
    let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
    let meta = match dl.packument_with_version(regs, &registry, &url, version, PUBLISHED_LOOKUP) {
        Ok(m) => m,
        Err(e) => {
            let e = format!("{e:#}");
            if connection_level(&e) {
                mark_down(&url);
                return Err(e);
            }
            // (an answer: not published, refused - the same for the rest of the build)
            return remember(Err(e));
        }
    };
    let dist = &meta["versions"][version]["dist"];
    let Some(integrity) = dist["integrity"].as_str().map(String::from) else {
        return remember(Err(format!("{name}@{version} isn't published on {registry}")));
    };
    if let Some(t) = dist["tarball"].as_str() {
        regs.remember_tarball(name, version, t);
    }
    if let Some(d) = in_store(&integrity) {
        return remember(Ok(d));
    }
    match dl.fetch_into_store(regs, store, name, version, &integrity, true) {
        Ok(_) => remember(store.path_for(&integrity).map_err(|e| format!("{e:#}"))),
        Err(e) => {
            let e = format!("{e:#}");
            if connection_level(&e) {
                mark_down(&url);
            }
            Err(e)
        }
    }
}

/// Whether a package's types entry - its `exports` `.` `types` condition, else `types` / `typings`, else the
/// declaration file beside its `main` (TypeScript's own fallback) - is a declaration file it has.
fn declares_types(dir: &Path, pj: &Value) -> bool {
    let exports = &pj["exports"];
    let main_dts = pj["main"].as_str().and_then(|m| {
        let m = m.trim_start_matches("./");
        [(".js", ".d.ts"), (".cjs", ".d.cts"), (".mjs", ".d.mts")].iter().find_map(|(js, dts)| m.strip_suffix(js).map(|b| format!("{b}{dts}")))
    });
    let entry = [&exports["."]["types"], &exports["types"], &pj["types"], &pj["typings"]].into_iter().find_map(|v| v.as_str().or_else(|| v["default"].as_str()).map(String::from)).or(main_dts);
    entry.is_some_and(|t| [".d.ts", ".d.mts", ".d.cts"].iter().any(|x| t.ends_with(x)) && dir.join(t.trim_start_matches("./")).is_file())
}

/// Where the build root holds the workspace components outside the build
/// (`<root>/.bitx-deps/<package>`), each linked from the root's node_modules.
const DEPS_DIR: &str = ".bitx-deps";

/// The copies in `<root>/.bitx-deps` of packages no longer outside the build (built now, or gone from the
/// workspace) removed: the root's node_modules mustn't reach a stale copy, and it isn't left to grow.
fn prune_deps(deps: &Path, keep: &std::collections::HashSet<&str>) {
    for e in std::fs::read_dir(deps).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('@') && e.file_type().is_ok_and(|t| t.is_dir()) {
            for s in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                if !keep.contains(format!("{name}/{}", s.file_name().to_string_lossy()).as_str()) {
                    crate::platform::remove_link(&s.path());
                }
            }
            let _ = std::fs::remove_dir(e.path());
        } else if !keep.contains(name.as_str()) {
            crate::platform::remove_link(&e.path());
        }
    }
}

/// The component a workspace package dir is (its package.json's `componentId`).
fn component_of_package(dir: &Path) -> Option<ComponentId> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    Some(ComponentId::new(v["componentId"]["scope"].as_str()?, v["componentId"]["name"].as_str()?))
}

/// The packages the workspace's install put at its root (bitx records them with the install); None when it doesn't
/// say (an install by pnpm or an older bitx): then every top-level package is taken as the install's.
fn planned_roots(ws_nm: &Path) -> Option<std::collections::HashSet<String>> {
    let state: Value = serde_json::from_slice(&std::fs::read(ws_nm.join(".bitx-install.json")).ok()?).ok()?;
    Some(state["roots"].as_array()?.iter().filter_map(Value::as_str).map(String::from).collect())
}

/// Each capsule's own `node_modules`: what its component gets that the capsules root doesn't give it
/// ([`root_packages`]), pointing at the build store's copies. Legacy installs each capsule from its component's own
/// dependencies; without these a capsule would resolve the root's version (another component's), not the one its
/// component declares.
fn link_capsule_versions(capsules: &[Capsule], versions: &OwnVersions) -> Result<()> {
    for c in capsules {
        link_own_versions(&c.package, &c.dir.join("node_modules"), versions)?;
    }
    Ok(())
}

/// What [`link_own_versions`] links: the build store, and each workspace component's own packages by its package name
/// (package → the copy: a path of the workspace's install, or one the build root fetched).
struct OwnVersions<'a> {
    store: &'a crate::build_store::StoreMap,
    own_of: &'a HashMap<String, Vec<(String, PathBuf)>>,
}

/// A workspace package's own links (the links in its package's `node_modules` and in its component dir's, where the
/// install puts the versions its component gets that the root's aren't), by name: the package's own first (the
/// install's current plan).
fn own_links(ws: &Workspace, package: &str, root_dir: Option<&str>) -> Vec<(String, PathBuf)> {
    let ws_nm = ws.root.join("node_modules");
    let mut sources = vec![ws_nm.join(package).join("node_modules")];
    if let Some(dir) = root_dir {
        sources.push(ws.root.join(dir).join("node_modules"));
    }
    let mut seen = std::collections::HashSet::new();
    sources.iter().flat_map(|nm| crate::build_store::top_level_packages(nm)).filter(|(name, _)| seen.insert(name.clone())).collect()
}

/// A component's own packages ([`Resolution::own_of`]) linked into `nm`: the build store's copy of a path of the
/// workspace's install, or a node the build made in its store ([`place_node`]) - for a capsule, and for a workspace
/// component outside the build that a capsule reaches (legacy's capsule of it gets them installed: a React 19
/// component beside a root React 18 loads 19 there, as its dependent's capsule does). (The only own links a capsule
/// gets: a workspace component's or Bit's runtime's resolves through the root, a built component's to its capsule.)
fn link_own_versions(package: &str, nm: &Path, v: &OwnVersions) -> Result<()> {
    for (name, real) in v.own_of.get(package).into_iter().flatten() {
        if let Some(copy) = v.store.locate(real) {
            crate::platform::link_dir(&copy, &nm.join(name))?;
        }
    }
    Ok(())
}

/// A package dir's version (its package.json's).
fn package_version(dir: &Path) -> Option<String> {
    read_package_json(dir)["version"].as_str().map(String::from)
}

/// Where 0.1.0-beta.4's builds kept the packages the build root fetched or made (`<root>/.bitx-packages`): removed,
/// so Jest's haste map, which crawls the capsules root, doesn't find their `package.json`s.
const LEGACY_PACKAGES_DIR: &str = ".bitx-packages";

/// Written into a node the build made in its store ([`place_node`]), beside its `node_modules`: what it was made as
/// (the layout, and for a bound copy what it holds, [`made_mark`]). An install's node has none.
const MADE_MARK: &str = ".bitx-made";
/// Bump when what a made node holds changes: an older build's node of the same name is made again.
const MADE_LAYOUT: &str = "made 1";

/// What [`root_packages`] decides: the capsules root's top (package → its real path: the workspace install's, or a
/// copy the build root fetched) and each workspace component's own packages by its package name.
struct Resolution {
    at_root: HashMap<String, PathBuf>,
    own_of: HashMap<String, Vec<(String, PathBuf)>>,
}

/// A workspace component's package dependencies as legacy's isolator manifests its capsule for the install
/// (`resolveVersionsFromDependenciesOnly`: the versions it records): its packages, its dependencies on components
/// outside the workspace as their packages (an env's `@teambit/*` aspects, an exported component; a peer component
/// at its range), and its env's peers. (name, range), the first of a name.
fn component_deps(st: &crate::status::ComponentStatus, in_workspace: &dyn Fn(&ComponentId) -> bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |name: &str, spec: String| {
        if !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), spec));
        }
    };
    for p in &st.issues.ordered.packages {
        add(&p.name, p.version.clone());
    }
    for c in st.issues.ordered.components.iter().filter(|c| c.id != st.id && !in_workspace(&c.id)) {
        let spec = match &c.peer_range {
            Some(r) => r.clone(),
            None if c.version.is_empty() => "*".to_string(),
            None => crate::config_merge::snap_to_semver(&c.version),
        };
        add(&c.package_name, spec);
    }
    // its env's peers, each one, used or not: the root component manifest legacy installs a capsule as carries them
    // (its pnpm lockfile's importers list them), and they're part of what its dedupe counts (`dedupePeerDependencies`)
    for e in st.issues.ordered.policy.iter().filter(|e| e.lifecycle == "peer" && e.source.starts_with("env")) {
        add(&e.name, e.version.clone());
    }
    out
}

/// Whether `spec` (a semver range or version) allows `version`; anything that isn't a range (a tag, a URL,
/// `workspace:`) allows any.
fn allows(spec: &str, version: Option<&str>) -> bool {
    match crate::install::range::Range::parse(spec) {
        Some(r) => version.and_then(crate::semver::Semver::parse).is_some_and(|v| r.satisfies(&v)),
        None => true,
    }
}

/// The copies of each package in the workspace's store (`node_modules/.pnpm/<name>@<version>…/node_modules/<name>`),
/// by their real paths: the versions the build root can give a package besides the ones linked at the workspace's root.
fn store_copies(ws_nm: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut out: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let store = ws_nm.join(crate::build_store::STORE_DIR);
    for e in std::fs::read_dir(&store).into_iter().flatten().flatten() {
        let entry = e.file_name().to_string_lossy().to_string();
        // `@scope+name@1.0.0_peer…`, `name@1.0.0`
        let at = if let Some(rest) = entry.strip_prefix('@') { rest.find('@').map(|i| i + 1) } else { entry.find('@') };
        let Some(at) = at.filter(|i| *i > 0) else { continue };
        let name = entry[..at].replacen('+', "/", 1);
        if let Ok(real) = e.path().join("node_modules").join(&name).canonical() {
            out.entry(name).or_default().push(real);
        }
    }
    out
}

/// The capsules root's top and each workspace component's own packages. The root is the workspace's root as its
/// install has it - what the workspace compiles and tests with - but for an `@types` package, which every capsule's
/// TypeScript compile takes as an implicit type library whether its component depends on it or not: there it's what
/// legacy's isolator installs in its capsules root (`installInCapsules`: versions resolved from the dependencies only,
/// deduped by `dedupeDependencies`) when the root's copy isn't in that range - legacy's range
/// ([`crate::install::legacy_manifests::root_range`]: the intersection most of the build's components agree on, else
/// the most common version) over the build's components (its capsules and the workspace components they reach,
/// legacy's capsule list), a copy one of them resolves or the workspace's store has, else the registry's exact
/// version fetched into the build store ([`fetch_node`]). The workspace's install keeps one version of each `@types` package
/// for the whole workspace, so a deprecated, empty stub pinned at its root (TS2688 in every capsule) gives way to the
/// version the components' envs give them. Each component then gets, in its own `node_modules`, its own links that
/// differ from the root's (as the install laid them out) and, for an `@types` package it declares that the root's
/// new copy doesn't allow, the copy the workspace resolves for it when that one does. When the workspace's status
/// can't be read: the workspace's root as it is, and the own links.
fn root_packages(ws: &Workspace, root: &Path, ws_nm: &Path, ws_root: &HashMap<String, PathBuf>, store: &crate::build_store::StoreMap, capsules: &[Capsule]) -> Resolution {
    let bitmap = ws.bitmap().ok();
    let owns = crate::install::bit_owns_checker(ws);
    let root_dir_of = |id: &ComponentId| bitmap.as_ref().and_then(|b| b.entries.iter().find(|e| e.id() == *id)).map(|e| e.root_dir().to_string());
    // the workspace's component links (package names as the install linked them) by component
    let links: HashMap<ComponentId, String> = crate::build_store::top_level_packages(ws_nm)
        .into_iter()
        .filter(|(name, _)| crate::compile::is_component_link_dir(ws_nm, name))
        .filter_map(|(name, _)| Some((component_of_package(&ws_nm.join(&name))?, name)))
        .collect();
    let report = match crate::status::status(ws) {
        Ok(r) => r,
        Err(e) => {
            crate::progress::log(&format!("build root: the components' dependencies unknown ({e:#}): the workspace root's packages"));
            let own_of = links
                .iter()
                .map(|(id, pkg)| (pkg.clone(), own_links(ws, pkg, root_dir_of(id).as_deref()).into_iter().filter(|(n, r)| ws_root.get(n) != Some(r) && !owns(n)).collect()))
                .collect();
            return Resolution { at_root: ws_root.clone(), own_of };
        }
    };
    let in_workspace = |id: &ComponentId| bitmap.as_ref().is_some_and(|b| b.entries.iter().any(|e| e.id() == *id));
    // the build's components: its capsules and the workspace components they reach (legacy's capsule list: the
    // seeders and their dependencies' graph)
    let by_id: HashMap<&ComponentId, &crate::status::ComponentStatus> = report.components.iter().map(|st| (&st.id, st)).collect();
    let mut build: std::collections::HashSet<ComponentId> = capsules.iter().map(|c| c.id.clone()).collect();
    let mut frontier: Vec<ComponentId> = build.iter().cloned().collect();
    while let Some(id) = frontier.pop() {
        for c in by_id.get(&id).map(|st| st.issues.ordered.components.as_slice()).unwrap_or_default() {
            if in_workspace(&c.id) && build.insert(c.id.clone()) {
                frontier.push(c.id.clone());
            }
        }
    }
    let mut versions: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut version_of = |dir: &Path| versions.entry(dir.to_path_buf()).or_insert_with(|| package_version(dir)).clone();
    let in_store = store_copies(ws_nm);
    // per component, in the report's order: (its package, its own links, its dependencies)
    struct Comp {
        package: String,
        own: Vec<(String, PathBuf)>,
        deps: Vec<(String, String)>,
        in_build: bool,
        // the workspace components it depends on
        uses: Vec<ComponentId>,
    }
    let comps: Vec<Comp> = report
        .components
        .iter()
        .map(|st| {
            let package = links.get(&st.id).cloned().unwrap_or_else(|| crate::deps::detect::component_package_name(&st.id));
            let own = own_links(ws, &package, root_dir_of(&st.id).as_deref());
            let uses = st.issues.ordered.components.iter().filter(|c| c.id != st.id && in_workspace(&c.id)).map(|c| c.id.clone()).collect();
            Comp { package, own, deps: component_deps(st, &in_workspace), in_build: build.contains(&st.id), uses }
        })
        .collect();
    // package → the ranges the build's components declare, in component order (legacy's indexByDepId)
    let mut ranges: Vec<(String, Vec<String>)> = Vec::new();
    for c in comps.iter().filter(|c| c.in_build) {
        for (name, spec) in &c.deps {
            match ranges.iter_mut().find(|(n, _)| n == name) {
                Some((_, r)) => r.push(spec.clone()),
                None => ranges.push((name.clone(), vec![spec.clone()])),
            }
        }
    }
    // the workspace's root as its install has it (what the workspace compiles and tests with; a package only its own
    // policy puts there stays too - code that reaches a package it doesn't declare finds it, as in the workspace)
    let mut out: HashMap<String, PathBuf> = ws_root.clone();
    let fetcher = std::cell::OnceCell::<Fetcher>::new();
    let _ = std::fs::remove_dir_all(root.join(LEGACY_PACKAGES_DIR));
    let mut fetched: HashMap<(String, String), Option<PathBuf>> = HashMap::new();
    // a copy of `name` that `spec` allows: `first` (when it does), else the newest the workspace's install has, else
    // the registry's exact version
    let mut copy_for = |name: &str, spec: &str, first: &[&PathBuf], version_of: &mut dyn FnMut(&Path) -> Option<String>| -> Option<PathBuf> {
        if let Some(c) = first.iter().find(|c| allows(spec, version_of(c).as_deref())) {
            return Some((*c).clone());
        }
        let mut have: Vec<(crate::semver::Semver, &PathBuf)> = in_store
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let v = version_of(c)?;
                allows(spec, Some(&v)).then(|| crate::semver::Semver::parse(&v)).flatten().map(|sv| (sv, c))
            })
            .collect();
        have.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        if let Some((_, c)) = have.first() {
            return Some((*c).clone());
        }
        let exact = spec.trim().trim_start_matches('=');
        crate::semver::Semver::parse(exact)?;
        fetched
            .entry((name.to_string(), exact.to_string()))
            .or_insert_with(|| {
                match fetch_node(store, name, exact, &|at, nm| {
                    fetcher.get_or_init(|| Fetcher::new(ws)).fetch(name, exact, at)?;
                    link_fetched_deps(at, nm, &in_store, store)
                }) {
                    Ok(dir) => {
                        crate::progress::log(&format!("build root: {name}@{exact} from the registry, as the components declare it (the workspace's install doesn't have it)"));
                        Some(dir)
                    }
                    Err(e) => {
                        crate::progress::log(&format!("build root: {name}@{exact}, as the components declare it, couldn't be fetched ({e})"));
                        None
                    }
                }
            })
            .clone()
    };
    // an `@types` package - an implicit type library of every capsule's compile, whether its component depends on it or
    // not - at legacy's deduped range when the root's copy isn't in it (the workspace's one version of it, a stub
    // pinned by the workspace's policy)
    // (not a package the workspace's peer policy pins: legacy keeps that version at the capsules root)
    let peer_policy: std::collections::HashSet<String> = ws
        .config()
        .ok()
        .flatten()
        .and_then(|cfg| cfg["teambit.dependencies/dependency-resolver"]["policy"]["peerDependencies"].as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default();
    let mut swaps: Vec<(String, String, PathBuf)> = Vec::new();
    for (p, specs) in ranges.iter().filter(|(p, _)| p.starts_with("@types/")) {
        let Some(at_ws) = ws_root.get(p) else { continue };
        if peer_policy.contains(p) {
            continue;
        }
        let specs: Vec<&str> = specs.iter().map(String::as_str).collect();
        let range = crate::install::legacy_manifests::root_range(&specs);
        if allows(&range, version_of(at_ws).as_deref()) {
            continue;
        }
        let resolved: Vec<&PathBuf> = comps.iter().filter(|c| c.in_build).filter_map(|c| c.own.iter().find(|(n, _)| n == p).map(|(_, r)| r)).collect();
        if let Some(c) = copy_for(p, &range, &resolved, &mut version_of) {
            swaps.push((p.clone(), range, c));
        }
    }
    // (decided together: a swap stays only while every root `@types` package agrees with it - none bound to another
    // copy of it, and its copy bound to no other copy of one at the root (`@types/react-dom` peering on `@types/react`:
    // two copies would load as implicit type libraries of every capsule). A package the build's components resolve at
    // the root whose declarations reach another copy of it (a UI library peering on `@types/react`, bound to the
    // workspace's copy: beside the root's new one, two React type libraries in one compile - TS2786, "'X' cannot be
    // used as a JSX component") is bound to the root's ([`TypeBindings::rebind`]), as legacy's install binds its peers
    // to the capsules root's; a dependency only its code reaches doesn't count. A swap that can't be kept is dropped,
    // with a warning. Dropping one can unsettle another: again until none is dropped)
    let mut types = TypeBindings::new(store, &in_store, root);
    let mut seeds: Vec<&String> = ranges.iter().map(|(n, _)| n).filter(|n| out.contains_key(n.as_str())).collect();
    seeds.sort();
    let kept = |p: &str, range: &str, by: &str, version_of: &mut dyn FnMut(&Path) -> Option<String>| {
        let v = ws_root.get(p).and_then(|r| version_of(r)).unwrap_or_else(|| "?".into());
        let line = format!("the build's components' versions of {p} dedupe to {range}, but the build root keeps the workspace's {v}: {by} is bound to it");
        crate::progress::log(&format!("build root: {line}"));
        eprintln!(" ⚠ {line}");
    };
    loop {
        let mut root = out.clone();
        root.extend(swaps.iter().map(|(p, _, c)| (p.clone(), c.clone())));
        if let Some(i) = swaps.iter().position(|(p, _, c)| disagrees(&root, p, c, &|r| store.locate(r)).is_some()) {
            let (p, range, c) = swaps.remove(i);
            let q = disagrees(&root, &p, &c, &|r| store.locate(r)).unwrap_or_default();
            kept(&p, &range, &q, &mut version_of);
            continue;
        }
        let swapped: HashMap<&str, PathBuf> = swaps.iter().map(|(p, _, c)| (p.as_str(), c.canonical().unwrap_or_else(|_| c.clone()))).collect();
        let mut rebinds: Vec<(String, PathBuf)> = Vec::new();
        let mut dropped = None;
        for seed in seeds.iter().filter(|s| !swapped.is_empty() && !swapped.contains_key(s.as_str())) {
            let at = &root[seed.as_str()];
            let Some(wrong) = types.disagreeing(seed, at, &swapped) else { continue };
            match types.rebind(seed, at, &swapped) {
                Some(o) => rebinds.push(((*seed).clone(), o)),
                None => {
                    dropped = Some((wrong, (*seed).clone()));
                    break;
                }
            }
        }
        if let Some((p, by)) = dropped {
            let i = swaps.iter().position(|(q, _, _)| *q == p).expect("a swapped package");
            let (p, range, _) = swaps.remove(i);
            kept(&p, &range, &by, &mut version_of);
            continue;
        }
        for (name, copy) in rebinds {
            crate::progress::log(&format!("build root: {name} ({}), bound to the build root's types", copy.display()));
            root.insert(name, copy);
        }
        out = root;
        break;
    }
    types.at_root = out.iter().filter(|(n, _)| n.starts_with("@types/")).map(|(n, r)| (n.clone(), r.canonical().unwrap_or_else(|_| r.clone()))).collect();
    for (p, range, c) in &swaps {
        crate::progress::log(&format!("build root: {p} at {range} ({}), as the build's components' versions dedupe, not the workspace root's", c.display()));
    }
    // each component's own: a dependency the root's copy doesn't allow, and its other own links that differ from the
    // root's (as before)
    let mut own_of: HashMap<String, Vec<(String, PathBuf)>> = HashMap::new();
    for c in &comps {
        let mut mine: Vec<(String, PathBuf)> = Vec::new();
        for (name, spec) in &c.deps {
            if owns(name) {
                continue;
            }
            // (an `@types` package the root's copy doesn't allow: the component's own; any other is its own link, below)
            let at_root = out.get(name);
            if !name.starts_with("@types/") || at_root.is_some_and(|r| allows(spec, version_of(r).as_deref())) {
                continue;
            }
            // (only what the workspace resolves for it - its own link, else the workspace root's copy - when that's in
            // its range: those are the copies the workspace's other packages are bound to. Another version from the
            // store or the registry would sit beside packages whose peers resolve the workspace's - `@types/react-dom`
            // bound to the workspace's `@types/react` beside a capsule's own, two React type libraries in one compile)
            let own = c.own.iter().find(|(n, _)| n == name).map(|(_, r)| r);
            let got = own.into_iter().chain(ws_root.get(name)).find(|r| allows(spec, version_of(r).as_deref())).cloned();
            if let Some(got) = got.filter(|g| Some(g) != at_root) {
                mine.push((name.clone(), got));
            }
        }
        for (name, real) in &c.own {
            if !mine.iter().any(|(n, _)| n == name) && out.get(name) != Some(real) && !owns(name) {
                mine.push((name.clone(), real.clone()));
            }
        }
        own_of.insert(c.package.clone(), mine);
    }
    // (one copy of each type library per compile, as legacy's install of a capsule binds its packages' peers to the
    // copy the capsule resolves - two copies of one fail on types that are the same by name only: TS2786, "Element is
    // not assignable to ReactNode" in a dependency's sources)
    let index: HashMap<&ComponentId, usize> = report.components.iter().enumerate().map(|(i, st)| (&st.id, i)).collect();
    let canon = |p: &PathBuf| p.canonical().unwrap_or_else(|_| p.clone());
    let version = |r: Option<&PathBuf>| r.and_then(|r| package_version(r)).unwrap_or_else(|| "?".into());
    let warn = |line: String| {
        crate::progress::log(&format!("build root: {line}"));
        eprintln!(" ⚠ {line}");
    };
    // the workspace components a component's compile reaches, itself first
    let reached = |i: usize| -> Vec<usize> {
        let mut seen = std::collections::HashSet::from([i]);
        let mut out = vec![i];
        let mut k = 0;
        while k < out.len() {
            for u in comps[out[k]].uses.iter().filter_map(|u| index.get(u)) {
                if seen.insert(*u) {
                    out.push(*u);
                }
            }
            k += 1;
        }
        out
    };
    // A component's own copy of an `@types` package at the root (with none there, its own is the only one) against
    // what its compile reaches: another workspace component built with another copy of it, or a package whose
    // declarations reach another copy. A link the install left it that it no longer declares (legacy's capsule
    // wouldn't have it) gives way to the root's, with a warning. A copy it declares stays - its own packages are bound
    // to it below - and another component built with another copy is reported: legacy's capsules of the two hold
    // the two copies as well.
    let mut stale: Vec<(usize, String, String, Option<String>)> = Vec::new();
    for (i, c) in comps.iter().enumerate().filter(|(_, c)| c.in_build) {
        for (p, copy) in own_of[&c.package].iter().filter(|(n, _)| n.starts_with("@types/") && out.contains_key(n.as_str())) {
            // (declared: at a version the root's copy isn't in - its own copy for that; a link the install left it is
            // there for no version it declares now)
            let spec = c.deps.iter().find(|(n, _)| n == p).map(|(_, s)| s.clone());
            let declared = spec.as_deref().is_some_and(|s| !allows(s, out.get(p).and_then(|r| package_version(r)).as_deref()));
            let want: HashMap<&str, PathBuf> = HashMap::from([(p.as_str(), canon(copy))]);
            let mut by: Option<(String, Option<PathBuf>)> = None;
            for j in reached(i) {
                let d = &comps[j];
                let d_own = &own_of[&d.package];
                let resolves = |n: &str| d_own.iter().find(|(m, _)| m == n).map(|(_, r)| r).or_else(|| out.get(n));
                if j != i && d.deps.iter().any(|(n, _)| n == p) && resolves(p) != Some(copy) {
                    by = Some((d.package.clone(), resolves(p).cloned()));
                    break;
                }
                if declared && j == i {
                    continue;
                }
                let bound = d.deps.iter().map(|(n, _)| n).filter(|n| *n != p && !owns(n)).find(|n| resolves(n).is_some_and(|at| types.disagreeing(n, at, &want).is_some()));
                if let Some(n) = bound {
                    by = Some((if j == i { n.clone() } else { format!("{} (through {n})", d.package) }, out.get(p).cloned()));
                    break;
                }
            }
            let Some((by, theirs)) = by else { continue };
            if declared {
                warn(format!(
                    "{} declares {p} {} and builds with its {}, but {by}, which its compile reaches, builds with {p}@{}: two copies of a type library in one compile don't type-check together",
                    c.package,
                    spec.as_deref().unwrap_or("?"),
                    version(Some(copy)),
                    version(theirs.as_ref())
                ));
            } else {
                stale.push((i, p.clone(), by, spec));
            }
        }
    }
    for (i, p, by, spec) in stale {
        let mine = own_of.get_mut(&comps[i].package).expect("each component's own");
        let Some(at) = mine.iter().position(|(n, _)| *n == p) else { continue };
        let (_, own) = mine.remove(at);
        let why = match spec {
            Some(s) => format!("it declares {s}, which the root's allows"),
            None => "it doesn't declare it".to_string(),
        };
        warn(format!(
            "{} builds with the build root's {p}@{}, not the {} the install left it ({why}): {by}, which its compile reaches, is bound to the root's",
            comps[i].package,
            version(out.get(&p)),
            version(Some(&own))
        ));
    }
    // Each component's packages bound to the copies it builds with - its own `@types` packages, else the root's - as
    // legacy's install of its capsule binds them: a package whose declarations reach another copy (its own link the
    // install bound to the workspace's copy, a package at the root bound to the root's beside its own copy) gets a
    // copy of its own bound to them ([`TypeBindings::rebind`]).
    let swapped_names: Vec<String> = swaps.iter().map(|(p, _, _)| p.clone()).collect();
    for c in comps.iter().filter(|c| c.in_build) {
        let mine = own_of[&c.package].clone();
        let mut want: HashMap<&str, PathBuf> = swapped_names.iter().filter_map(|p| out.get(p).map(|r| (p.as_str(), canon(r)))).collect();
        for (n, r) in mine.iter().filter(|(n, _)| n.starts_with("@types/")) {
            want.insert(n.as_str(), canon(r));
        }
        if want.is_empty() {
            continue;
        }
        let mut rebound: Vec<(String, PathBuf)> = Vec::new();
        for (n, _) in c.deps.iter().filter(|(n, _)| !owns(n) && !want.contains_key(n.as_str())) {
            let Some(at) = mine.iter().find(|(m, _)| m == n).map(|(_, r)| r).or_else(|| out.get(n)) else { continue };
            let Some(wrong) = types.disagreeing(n, at, &want) else { continue };
            match types.rebind(n, at, &want) {
                Some(copy) => rebound.push((n.clone(), copy)),
                None => warn(format!(
                    "{}'s {n} is bound to another copy of {wrong} than the {} it builds with, and couldn't be bound to that one: two copies of a type library in one compile don't type-check together",
                    c.package,
                    version(want.get(wrong.as_str()))
                )),
            }
        }
        let mine = own_of.get_mut(&c.package).expect("each component's own");
        for (n, copy) in rebound {
            crate::progress::log(&format!("build root: {}'s {n} ({}), bound to the types it builds with", c.package, copy.display()));
            mine.retain(|(m, _)| *m != n);
            mine.push((n, copy));
        }
    }
    Resolution { at_root: out, own_of }
}

/// A root `@types` package (of `root`, `p` at `copy` in it) that disagrees with `copy`: one whose install binds it to
/// another copy of `p`, or one `copy`'s install binds to a copy other than the root's - their sibling in the store dir
/// each is installed in (`.pnpm/<id>/node_modules/@types/<name>`; a node the build made in its store too, linked to
/// the build store's copies): a path is the same package as its build store copy (`locate`,
/// [`crate::build_store::StoreMap::locate`]).
fn disagrees(root: &HashMap<String, PathBuf>, p: &str, copy: &Path, locate: &dyn Fn(&Path) -> Option<PathBuf>) -> Option<String> {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    // (a package's real path and its build store copy's)
    let ids = |path: &Path| -> Vec<PathBuf> {
        let r = real(path);
        let copy = r.as_deref().and_then(locate).and_then(|c| real(&c));
        r.into_iter().chain(copy).collect()
    };
    let same = |a: &Path, b: &Path| -> bool {
        let b = ids(b);
        ids(a).iter().any(|x| b.contains(x))
    };
    // (`of`, the package `own`: its dependency `name`, in the `node_modules` it's in)
    let sibling = |of: &Path, own: &str, name: &str| {
        let r = real(of)?;
        real(&own.split('/').try_fold(r.as_path(), |d, _| d.parent())?.join(name))
    };
    let mut names: Vec<&String> = root.keys().filter(|q| q.starts_with("@types/") && q.as_str() != p).collect();
    names.sort();
    names.into_iter().find(|q| {
        let q_at = &root[q.as_str()];
        let binds_p = sibling(q_at, q, p).is_some_and(|b| !same(&b, copy));
        let binds_q = sibling(copy, p, q).is_some_and(|b| !same(&b, q_at));
        binds_p || binds_q
    }).cloned()
}

/// Which copies of the type libraries a package's declarations reach, and copies of packages bound to other ones - as
/// TypeScript follows them: from a package's declaration files, through the packages they import (its dependencies
/// as the store links them, beside it: `.pnpm/<id>/node_modules/*`, a node the build made in its store too). A
/// dependency only its code uses isn't followed: it isn't in any compile's program. A package outside the
/// workspace's store (Bit's runtime) isn't followed either. Each dir and package is read once.
struct TypeBindings<'a> {
    store: &'a crate::build_store::StoreMap,
    in_store: &'a HashMap<String, Vec<PathBuf>>,
    // the capsules root (what a made copy's mark is relative to, [`made_mark`])
    root: &'a Path,
    // a copy made in the build store (its real path) → its pnpm id, and whether its node has the plain name
    made_ids: HashMap<PathBuf, (String, bool)>,
    // a dir of dependency links → its packages (their real paths: the workspace's install's)
    dirs: HashMap<PathBuf, Vec<(String, PathBuf)>>,
    // a package (its real path) → the packages its declarations import ([`type_refs`])
    refs: HashMap<PathBuf, std::collections::HashSet<String>>,
    // a package → a type library → the copies of it its declarations reach
    bound: HashMap<PathBuf, HashMap<String, Vec<PathBuf>>>,
    // a package → the copies it's bound to ([`want_key`]) → its copy bound to them (None: none can be)
    made: HashMap<PathBuf, HashMap<String, Option<PathBuf>>>,
    // the build root's type libraries (their real paths), once decided: what a declaration TypeScript resolves up the
    // dirs finds ([`AT_ROOT`])
    at_root: HashMap<String, PathBuf>,
}

/// A copy [`TypeBindings::bound`] finds as the build root's (TypeScript resolving it up the dirs).
const AT_ROOT: &str = "\0the build root's";

impl<'a> TypeBindings<'a> {
    fn new(store: &'a crate::build_store::StoreMap, in_store: &'a HashMap<String, Vec<PathBuf>>, root: &'a Path) -> Self {
        TypeBindings { store, in_store, root, made_ids: HashMap::new(), dirs: HashMap::new(), refs: HashMap::new(), bound: HashMap::new(), made: HashMap::new(), at_root: HashMap::new() }
    }

    /// The first of `want` (name → a copy, its real path), by name, that the declarations reached from `name` (at its
    /// real path `at`, itself included) reach another copy of.
    fn disagreeing(&mut self, name: &str, at: &Path, want: &HashMap<&str, PathBuf>) -> Option<String> {
        let mut names: Vec<&&str> = want.keys().collect();
        names.sort();
        names
            .into_iter()
            .find(|p| {
                let copies = self.bound(name, at, p);
                // (the build root's copy: the one decided, while it's being decided the one wanted)
                copies.iter().any(|c| match c.as_os_str() == AT_ROOT {
                    true => self.at_root.get(**p).is_some_and(|r| *r != want[**p]),
                    false => *c != want[**p],
                })
            })
            .map(|p| p.to_string())
    }

    /// The dir a package's dependencies are linked in: the store dir holding it (the workspace's, or the build store's
    /// for a node the build made there).
    fn deps_dir(&self, name: &str, real: &Path) -> Option<PathBuf> {
        self.store.locate(real)?;
        let dir = name.split('/').try_fold(real, |d, _| d.parent())?;
        (dir.file_name()? == "node_modules").then(|| dir.to_path_buf())
    }

    /// The packages linked in `dir` (computed once), by their workspace install's real paths: a link to the build
    /// store's copy is the workspace's package.
    fn entries(&mut self, dir: &Path) -> &[(String, PathBuf)] {
        if !self.dirs.contains_key(dir) {
            let store = self.store;
            let list = crate::build_store::top_level_packages(dir).into_iter().map(|(n, r)| {
                let r = store.unlocate(&r).unwrap_or(r);
                (n, r)
            });
            self.dirs.insert(dir.to_path_buf(), list.collect());
        }
        &self.dirs[dir]
    }

    fn refs_of(&mut self, real: &Path) -> &std::collections::HashSet<String> {
        if !self.refs.contains_key(real) {
            self.refs.insert(real.to_path_buf(), type_refs(real));
        }
        &self.refs[real]
    }

    /// The copies of the type library `p` the declarations reached from `name` (at its real path `at`) import.
    fn bound(&mut self, name: &str, at: &Path, p: &str) -> Vec<PathBuf> {
        if let Some(found) = self.bound.get(at).and_then(|m| m.get(p)) {
            return found.clone();
        }
        let mut seen = std::collections::HashSet::from([at.to_path_buf()]);
        let mut found: Vec<PathBuf> = Vec::new();
        let mut stack = vec![(name.to_string(), at.to_path_buf())];
        while let Some((from, real)) = stack.pop() {
            let Some(dir) = self.deps_dir(&from, &real) else { continue };
            if self.refs_of(&real).is_empty() {
                continue;
            }
            self.entries(&dir);
            let (refs, entries) = (&self.refs[&real], &self.dirs[&dir]);
            for (n, r) in entries.iter().filter(|(n, _)| refs.contains(n.as_str())) {
                if n == p {
                    if !found.contains(r) {
                        found.push(r.clone());
                    }
                } else if *n != from && seen.insert(r.clone()) {
                    stack.push((n.clone(), r.clone()));
                }
            }
            // (one its declarations import without its install linking it: what TypeScript finds up the dirs - the
            // store's hoisted copy (`.pnpm/node_modules`), else the build root's)
            if refs.contains(p) && !entries.iter().any(|(n, _)| n == p) {
                let hoisted = dir.parent().and_then(Path::parent).filter(|s| s.file_name().is_some_and(|f| f == crate::build_store::STORE_DIR)).map(|s| s.join("node_modules").join(p)).and_then(|h| h.canonical().ok());
                let copy = hoisted.map(|h| self.store.unlocate(&h).unwrap_or(h)).unwrap_or_else(|| PathBuf::from(AT_ROOT));
                if !found.contains(&copy) {
                    found.push(copy);
                }
            }
        }
        self.bound.entry(at.to_path_buf()).or_default().insert(p.to_string(), found.clone());
        found
    }

    /// A copy of `name` (at its real path `at`) whose declarations reach the copies of `want` only: the workspace
    /// store's copy of its version bound to them (the install's peer variant, for a component that has them), else a
    /// peer variant the build makes in its store, as the install would ([`TypeBindings::make`]): the package's files,
    /// and its dependencies beside it as the store has them but for those of `want`, and the ones whose declarations
    /// reach other copies, bound to them too - as legacy's install binds a package's peers to the copies its capsule
    /// resolves. None when it can't be made.
    fn rebind(&mut self, name: &str, at: &Path, want: &HashMap<&str, PathBuf>) -> Option<PathBuf> {
        let version = package_version(at)?;
        let mut others: Vec<PathBuf> = self.in_store.get(name).into_iter().flatten().filter(|o| o.as_path() != at && package_version(o).as_deref() == Some(version.as_str())).cloned().collect();
        others.sort();
        // (of the copies of its version, the first by path gets the plain variant name: the same one in every build)
        let first = others.iter().all(|o| at < o.as_path());
        if let Some(o) = others.into_iter().find(|o| self.disagreeing(name, o, want).is_none()) {
            return Some(o);
        }
        let key = want_key(want);
        if let Some(made) = self.made.get(at).and_then(|m| m.get(&key)) {
            return made.clone();
        }
        // (a cycle through it links the package as it is)
        self.made.entry(at.to_path_buf()).or_default().insert(key.clone(), None);
        let made = self.make(name, at, &version, want, first);
        if let Err(e) = &made {
            crate::progress::log(&format!("build root: {name}@{version} couldn't be bound to the build's types ({e:#})"));
        }
        let made = made.ok();
        self.made.entry(at.to_path_buf()).or_default().insert(key, made.clone());
        made
    }

    // (only the compiles see the copy: a package only code reaches it from - another package's runtime dependency on
    // it - still loads the store's, so at run time the two can both load; legacy's install has one copy of each)
    //
    // The copy is a peer variant in the build store, as pnpm lays one out:
    // `.pnpm/<name>@<version>_<peer>@<version>…/node_modules/<name>`, its dependencies beside it - a package whose code
    // imports itself by name resolves itself there, and Jest's haste map (whose rootDir is the capsules root) leaves
    // it out, as it does everything in a `node_modules` (a copy outside one was a haste package by its name: two of a
    // name - two bindings, or a copy beside its component's capsule - failed every test importing it). Its id is
    // pnpm's (`<name>@<version>(<peer>@<version>)…`: its peers and the dependencies bound otherwise than the store's,
    // a copy the build made by its own id), its node's name pnpm's for that id ([`crate::install::node_dir`]) when
    // that names it alone: the first copy of its version by path ([`TypeBindings::rebind`]), bound to plain nodes.
    // Else, and when the install has a node of that name (bound otherwise: [`TypeBindings::rebind`] takes one that
    // isn't), pnpm's hashed form of the name, by what the copy holds ([`made_mark`]). A node the build made before
    // that holds the same (its mark, [`MADE_MARK`]) is reused.
    fn make(&mut self, name: &str, at: &Path, version: &str, want: &HashMap<&str, PathBuf>, first: bool) -> Result<PathBuf> {
        let from = self.deps_dir(name, at).ok_or_else(|| anyhow!("its dependencies aren't where the store links them"))?;
        // (not itself: the copy is in its place)
        let deps: Vec<(String, PathBuf)> = self.entries(&from).iter().filter(|(d, _)| d != name).cloned().collect();
        // (dependency, the store's copy of it, the copy linked)
        let mut targets: Vec<(String, Option<PathBuf>, PathBuf)> = Vec::new();
        for (dep, real) in deps {
            let target = match want.get(dep.as_str()) {
                Some(copy) => copy.clone(),
                None if self.refs_of(at).contains(dep.as_str()) && self.disagreeing(&dep, &real, want).is_some() => self.rebind(&dep, &real, want).unwrap_or_else(|| real.clone()),
                None => real.clone(),
            };
            targets.push((dep, Some(real), target));
        }
        // (a type library its declarations import without depending on it - found by TypeScript up the dirs, where
        // another copy can be - linked beside it too)
        let refs = self.refs_of(at).clone();
        let linked: std::collections::HashSet<String> = targets.iter().map(|(l, _, _)| l.clone()).collect();
        for (p, copy) in want.iter().filter(|(p, _)| **p != name && refs.contains(**p) && !linked.contains(**p)) {
            targets.push((p.to_string(), None, copy.clone()));
        }
        let peers: std::collections::HashSet<String> = read_package_json(at)["peerDependencies"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        let mut bindings: Vec<(String, String, bool)> = Vec::new();
        for (dep, store_copy, target) in &targets {
            if store_copy.as_ref() == Some(target) && !peers.contains(dep) {
                continue;
            }
            let (id, plain) = self.node_id(dep, target);
            bindings.push((dep.clone(), id, plain));
        }
        bindings.sort();
        let semver = crate::semver::Semver::parse(version).is_some();
        let id = format!("{name}{}{}", if semver { format!("@{version}") } else { String::new() }, bindings.iter().map(|(_, b, _)| format!("({b})")).collect::<String>());
        let plain = semver && first && bindings.iter().all(|(_, _, p)| *p);
        let store = self.store;
        let located = |p: &Path| store.locate(p).unwrap_or_else(|| p.to_path_buf());
        let held: Vec<(String, PathBuf)> = targets.iter().map(|(d, _, t)| (d.clone(), located(t))).collect();
        let mark = made_mark(self.root, &located(at), &held);
        let store_dir = store.dir();
        let mut node = made_node(name, &id, (!plain).then_some(mark.as_str()))?;
        let existing = node_mark(store_dir, &node);
        if plain && matches!(existing, Some(None)) {
            // (the install's node of that name, bound otherwise)
            node = made_node(name, &id, Some(&mark))?;
        }
        let copy = match node_mark(store_dir, &node) {
            Some(Some(m)) if m == mark => store_dir.join(&node).join("node_modules").join(name).canonical()?,
            Some(None) => return Err(anyhow!("the build store's {node} is the install's")),
            _ => place_node(store_dir, &node, name, &mark, &mut |pkg, nm| {
                crate::build_store::copy_package(at, pkg)?;
                for (dep, target) in &held {
                    // (relative inside the build store; a package outside it, Bit's runtime's, by its path)
                    match store.locate(target) {
                        Some(_) => crate::platform::link_dir(target, &nm.join(dep))?,
                        None => crate::platform::link_dir_absolute(target, &nm.join(dep))?,
                    }
                }
                Ok(())
            })?,
        };
        let plain = plain && node == crate::install::node_dir(&id);
        self.made_ids.insert(copy.clone(), (id, plain));
        Ok(copy)
    }

    /// The pnpm id of the copy of `dep` at `target` (its real path) - a copy the build made by its own - and whether
    /// its node has the plain name for it (one per id in a store).
    fn node_id(&self, dep: &str, target: &Path) -> (String, bool) {
        if let Some(made) = self.made_ids.get(target) {
            return made.clone();
        }
        let id = format!("{dep}@{}", package_version(target).unwrap_or_default());
        let node = dep.split('/').try_fold(target, |d, _| d.parent()).and_then(Path::parent).and_then(Path::file_name);
        let plain = node.is_some_and(|n| n.to_string_lossy() == crate::install::node_dir(&id));
        (id, plain)
    }
}

/// What a copy the build makes holds (its [`MADE_MARK`]): a digest of the copy it's made from (`at`) and the copies
/// its dependencies are linked to (`held`), by their paths in the build root (`root`) - the same in every build that
/// binds it the same (a path a task's output can name, as a compile's build info does), another for another binding.
fn made_mark(root: &Path, at: &Path, held: &[(String, PathBuf)]) -> String {
    // (by their text in one form: `/` for `\`, without Windows' `\\?\`, and case-insensitive there - a store path and
    // the root can come in either form)
    let form = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").map(str::to_string).unwrap_or(s);
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s
        }
    };
    let roots: Vec<String> = [form(root), form(&root.canonical().unwrap_or_else(|_| root.to_path_buf()))].into_iter().map(|r| r.trim_end_matches('/').to_string()).collect();
    let rel = |p: &Path| {
        let s = form(p);
        roots.iter().find_map(|r| s.strip_prefix(r.as_str()).and_then(|rest| rest.strip_prefix('/')).map(str::to_string)).unwrap_or(s)
    };
    let mut parts: Vec<String> = held.iter().map(|(n, p)| format!("{n}={}", rel(p))).collect();
    parts.sort();
    let text = format!("{}\n{}", rel(at), parts.join("\n"));
    format!("{MADE_LAYOUT} {}", &crate::hash::sha1_hex(text.as_bytes())[..16])
}

/// The name of the build store's node for a package `name` the build makes, of pnpm id `id`: pnpm's for that id
/// ([`crate::install::node_dir`], as the install names its nodes), else (`hashed_by`: what tells it apart) pnpm's
/// hashed form of a name (`<its first characters>_<32 hex digits>`) by the id and that. Always one entry of the store:
/// a name that isn't a package name is an error, and so is a node name that would leave the store (a git or `file:`
/// dependency's package.json can say any version: [`crate::install::node_dir`] escapes path characters).
fn made_node(name: &str, id: &str, hashed_by: Option<&str>) -> Result<String> {
    let parts: Vec<&str> = name.split('/').collect();
    let valid = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', ':', '\0']);
    let shape = match parts.as_slice() {
        [one] => !one.starts_with('@') && valid(one),
        [scope, one] => scope.starts_with('@') && valid(scope) && valid(one),
        _ => false,
    };
    if !shape {
        return Err(anyhow!("{name:?} isn't a package name"));
    }
    let plain = crate::install::node_dir(id);
    let node = match hashed_by {
        None => plain,
        Some(by) => {
            use sha2::Digest;
            let max = if cfg!(windows) { 60 } else { 120 };
            let hash: String = sha2::Sha256::digest(format!("{id}\n{by}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
            format!("{}_{}", plain.chars().take(max - 33).collect::<String>(), &hash[..32])
        }
    };
    let mut components = Path::new(&node).components();
    let one = matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none();
    if !one || node.starts_with('.') {
        return Err(anyhow!("{node:?} isn't a store node's name"));
    }
    Ok(node)
}

/// A node of the build store (`node`): None when it isn't there, else its [`MADE_MARK`] - None for the install's.
fn node_mark(store_dir: &Path, node: &str) -> Option<Option<String>> {
    let dir = store_dir.join(node);
    std::fs::symlink_metadata(&dir).ok()?;
    Some(std::fs::read_to_string(dir.join(MADE_MARK)).ok())
}

/// The build store's node `node` for the package `name`, made by `fill` (given the package's dir and the
/// `node_modules` it's in, where its dependencies go) - beside the store's nodes, then swapped in whole with its
/// `mark` ([`MADE_MARK`]): a node that's there is complete. What was there (an earlier build's) is replaced. The
/// package's real path.
fn place_node(store_dir: &Path, node: &str, name: &str, mark: &str, fill: &mut dyn FnMut(&Path, &Path) -> Result<()>) -> Result<PathBuf> {
    let tmp = store_dir.join(format!("{node}.tmp-{}", uuid::Uuid::new_v4().simple()));
    let nm = tmp.join("node_modules");
    let filled = fill(&nm.join(name), &nm).and_then(|_| Ok(std::fs::write(tmp.join(MADE_MARK), mark)?));
    if let Err(e) = filled {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let at = store_dir.join(node);
    if std::fs::symlink_metadata(&at).is_ok() {
        std::fs::remove_dir_all(&at)?;
    }
    std::fs::rename(&tmp, &at)?;
    Ok(at.join("node_modules").join(name).canonical()?)
}

/// `name@version` from the registry in the build store, as the install lays out a package
/// (`.pnpm/<name>@<version>/node_modules/<name>`, `fill` given its dir and the `node_modules` its dependencies go in):
/// an earlier build's node, or the install's of that name, as it is. The package's real path.
fn fetch_node(store: &crate::build_store::StoreMap, name: &str, version: &str, fill: &dyn Fn(&Path, &Path) -> std::result::Result<(), String>) -> std::result::Result<PathBuf, String> {
    let node = made_node(name, &format!("{name}@{version}"), None).map_err(|e| format!("{e:#}"))?;
    let mark = format!("{MADE_LAYOUT} fetched");
    let there = |n: &str| store.dir().join(n).join("node_modules").join(name).canonical().map_err(|e| e.to_string());
    match node_mark(store.dir(), &node) {
        Some(Some(m)) if m == mark => there(&node),
        Some(None) => there(&node),
        _ => place_node(store.dir(), &node, name, &mark, &mut |at, nm| fill(at, nm).map_err(|e| anyhow!(e))).map_err(|e| format!("{e:#}")),
    }
}

/// `want`'s copies as a key: each name and path, by name.
fn want_key(want: &HashMap<&str, PathBuf>) -> String {
    let mut parts: Vec<String> = want.iter().map(|(n, p)| format!("{n}={}", p.display())).collect();
    parts.sort();
    parts.join("\n")
}

/// The packages a package's declaration files (`.d.ts`, `.d.mts`, `.d.cts`; its TypeScript sources too when its
/// `types`/`typings` names a source file - not its specs or compositions) import, reference (`/// <reference types>`)
/// or augment (`declare module`), outside its own `node_modules` and comments: each by its name and its `@types`
/// package's (`react` and `@types/react`; `@scope/name` and `@types/scope__name`), as TypeScript resolves either.
fn type_refs(dir: &Path) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let pj = read_package_json(dir);
    let entry = pj["types"].as_str().or_else(|| pj["typings"].as_str()).unwrap_or_default();
    let sources = [".ts", ".tsx", ".mts", ".cts"].iter().any(|x| entry.ends_with(x)) && !is_declaration_file(entry);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let file = e.file_name();
            let file = file.to_string_lossy();
            if kind.is_dir() {
                if file != "node_modules" && !file.starts_with('.') {
                    stack.push(e.path());
                }
                continue;
            }
            let typed = is_declaration_file(&file) || (sources && [".ts", ".tsx", ".mts", ".cts"].iter().any(|x| file.ends_with(x)));
            if !kind.is_file() || !typed || [".spec.", ".test.", ".composition.", ".stories."].iter().any(|x| file.contains(x)) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            let text = without_comments(&text);
            for spec in module_specifiers(&text) {
                if spec.is_empty() || spec.starts_with('.') || spec.starts_with('/') || spec.contains(':') {
                    continue;
                }
                let mut parts = spec.split('/');
                let first = parts.next().unwrap_or_default();
                let name = match (first.starts_with('@'), parts.next()) {
                    (true, Some(second)) => format!("{first}/{second}"),
                    (true, None) => continue,
                    (false, _) => first.to_string(),
                };
                let other = match name.strip_prefix("@types/") {
                    Some(rest) => match rest.split_once("__") {
                        Some((scope, n)) => format!("@{scope}/{n}"),
                        None => rest.to_string(),
                    },
                    None => format!("@types/{}", name.trim_start_matches('@').replacen('/', "__", 1)),
                };
                out.insert(name);
                out.insert(other);
            }
        }
    }
    out
}

fn is_declaration_file(file: &str) -> bool {
    [".d.ts", ".d.mts", ".d.cts"].iter().any(|x| file.ends_with(x))
}

/// TypeScript source without its comments (JSDoc's examples aren't imports), but for triple-slash directives
/// (`/// <reference types="…" />`); strings and template literals are kept as they are.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut line_start = true;
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' => {
                out.push(c);
                while let Some(s) = chars.next() {
                    out.push(s);
                    if s == '\\' {
                        if let Some(e) = chars.next() {
                            out.push(e);
                        }
                    } else if s == c || (s == '\n' && c != '`') {
                        break;
                    }
                }
                line_start = false;
            }
            '/' if chars.peek() == Some(&'/') => {
                let mut comment = String::from("/");
                while let Some(&s) = chars.peek() {
                    if s == '\n' {
                        break;
                    }
                    comment.push(s);
                    chars.next();
                }
                if line_start && comment.starts_with("///") {
                    out.push_str(&comment);
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for s in chars.by_ref() {
                    if last == '*' && s == '/' {
                        break;
                    }
                    if s == '\n' {
                        out.push('\n');
                    }
                    last = s;
                }
            }
            _ => {
                out.push(c);
                if c == '\n' {
                    line_start = true;
                } else if !c.is_whitespace() {
                    line_start = false;
                }
            }
        }
    }
    out
}

/// The quoted module names in TypeScript source after `from`, `import`, `require`, `module` and `types=` (on one
/// line): what it imports, augments or references - a loose scan, an extra name only follows one more package.
fn module_specifiers(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for key in ["from", "import", "require", "module", "types="] {
        let mut rest = text;
        while let Some(i) = rest.find(key) {
            let after = &rest[i + key.len()..];
            let t = after.trim_start_matches([' ', '\t', '(']);
            if let Some(q) = t.chars().next().filter(|c| *c == '\'' || *c == '"') {
                if let Some(end) = t[1..].find(q) {
                    let s = &t[1..1 + end];
                    if !s.contains('\n') {
                        out.push(s);
                    }
                }
            }
            rest = after;
        }
    }
    out
}

/// A package the build root fetched (`dir`) given its dependencies beside it, in the `node_modules` it's in (`nm`):
/// for each, the newest copy the workspace's store has that its range allows (the build store's copy of it) - an
/// error naming the first it can't, so the package isn't used without it.
fn link_fetched_deps(dir: &Path, nm: &Path, in_store: &HashMap<String, Vec<PathBuf>>, store: &crate::build_store::StoreMap) -> std::result::Result<(), String> {
    let pj = read_package_json(dir);
    for (name, spec) in pj["dependencies"].as_object().into_iter().flatten() {
        let spec = spec.as_str().unwrap_or("*");
        let mut have: Vec<(crate::semver::Semver, &PathBuf)> = in_store
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let v = package_version(c)?;
                allows(spec, Some(&v)).then(|| crate::semver::Semver::parse(&v)).flatten().map(|sv| (sv, c))
            })
            .collect();
        have.sort_by(|a, b| b.0.cmp(&a.0));
        let copy = have.first().and_then(|(_, c)| store.locate(c)).ok_or_else(|| format!("its dependency {name}@{spec} isn't in the workspace's install"))?;
        crate::platform::link_dir(&copy, &nm.join(name)).map_err(|e| format!("{e:#}"))?;
    }
    Ok(())
}

/// The registry's packages for the build root (a version the workspace's install doesn't have), set up once a build
/// needs one.
struct Fetcher {
    store: Option<crate::install::registry::Store>,
    regs: crate::install::registry::Registries,
    dl: crate::install::registry::Downloader,
    down: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Fetcher {
    fn new(ws: &Workspace) -> Self {
        Fetcher {
            store: crate::install::registry::Store::open().ok(),
            regs: crate::install::registry::Registries::load(&ws.root, crate::remote::GlobalConfig::load().token()),
            dl: crate::install::registry::Downloader::new(),
            down: Default::default(),
        }
    }

    /// `name@version` from the registry (bitx's store when it has it), copied to `at`.
    fn fetch(&self, name: &str, version: &str, at: &Path) -> std::result::Result<PathBuf, String> {
        let store = self.store.as_ref().ok_or("bitx's package store can't be opened")?;
        let from = published_package(&self.regs, &self.dl, store, &self.down, name, version)?;
        crate::build_store::copy_package(&from, at).map_err(|e| format!("{e:#}"))?;
        Ok(at.to_path_buf())
    }
}

/// The Bit package whose builder runs the pipeline: the workspace's (Bit's runtime linked into it for its envs and
/// aspects), else bitx's runtime in ~/.bitx (installed there on first use, never into the workspace). Not a workspace
/// whose `@teambit/bit` is its own component (Bit's own repository): legacy there is the installed Bit, whose core
/// aspects are its own and the repository's components only what it builds (DependencyLinker.isBitRepoWorkspace holds
/// only for a Bit running from the repository's sources) - a pipeline on the repository's compiled sources would be
/// another Bit, and one that a single broken component of the build stops from loading.
fn bit_package(ws: &Workspace) -> Result<PathBuf> {
    crate::install::heal_runtime_links(&ws.root);
    let nm = ws.root.join("node_modules");
    let local = nm.join(crate::install::BIT_RUNTIME);
    if local.join("dist").join("load-bit.js").exists() && !crate::compile::is_component_link_dir(&nm, crate::install::BIT_RUNTIME) {
        // (the runtime it's linked from, when it's bitx's: one @teambit/harmony in it)
        crate::ui::runtime::heal_installed_bit_core();
        return Ok(local.canonical()?);
    }
    let rt = crate::ui::runtime::bit_core()?.join(crate::install::BIT_RUNTIME);
    Ok(rt.canonical().unwrap_or(rt))
}

/// Whether a build shows everything (every task, every line the tasks print), as legacy does: in CI and other
/// non-terminal output (logs are read after the fact, there's no live line), with `--log`, or BITX_BUILD_OUTPUT=all
/// (`=compact` forces the short form). In a terminal: one line per env, failures in full, the rest in the output log.
pub fn full_build_output() -> bool {
    use std::io::IsTerminal;
    match std::env::var("BITX_BUILD_OUTPUT").ok().as_deref() {
        Some("all") => true,
        Some("compact") => false,
        _ => crate::progress::logs_to_console() || !std::io::stdout().is_terminal(),
    }
}

/// Where the last build's full output is: what its tasks printed (test runners' console, bundlers' warnings).
pub fn output_log() -> PathBuf {
    crate::platform::bitx_dir().join("logs").join("build-output.log")
}

/// How many of the build output's last lines a CI job's log gets when the build fails ([`show_output_log`]).
const OUTPUT_TAIL: usize = 80;

/// Where the last build's full output is, for a failed build's message: its log file on a developer's machine. On a
/// CI runner the file goes with the runner: when the build's output went to the job's log as it ran
/// (`full_build_output`, CI's default), the message says it's there - printing its tail again would show each error
/// twice, and the logger's lines bitx leaves out (its "✔ … Succeeded in" steps of a failed build) - else its last
/// lines are printed first (a collapsible group) and the message says so.
pub fn show_output_log() -> String {
    let path = output_log();
    if !on_ci_runner() {
        return format!("the tasks' full output: {}", path.display());
    }
    if full_build_output() {
        return "the tasks' output is in the job's log above".into();
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return "the tasks printed nothing more".into();
    }
    let tail = &lines[lines.len().saturating_sub(OUTPUT_TAIL)..];
    let title = if tail.len() < lines.len() { format!("the tasks' output (its last {} of {} lines)", tail.len(), lines.len()) } else { "the tasks' output".to_string() };
    crate::ci_format::group_untimed(&title);
    for l in tail {
        println!("{l}");
    }
    crate::ci_format::end_group();
    format!("{title}: in the job's log above")
}

/// A CI provider's runner (its own variable, or `CI`), whose files go with it - not output just redirected to a file.
fn on_ci_runner() -> bool {
    let ci_set = std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0");
    ci_set || crate::ci_format::ci().is_some_and(|c| c.provider != crate::ci_format::Provider::Generic)
}

/// Copies the build host's output to [`output_log`], its status lines (Bit's logger: "building …", "running tasks …",
/// "testing components …") to the live line; every line to the terminal when `echo`. Each line is activity for the
/// idle watchdog ([`HostActivity`]). (The log is the command's: a native build before it in the same command - a sign's
/// - keeps its lines in it, `build_output::open_log`.)
fn tee_output(err: impl std::io::Read, echo: bool, activity: Watch) {
    let mut file = crate::build_output::open_log();
    let mut ci = echo.then(crate::ci_format::format).flatten().map(|_| CiStream::default());
    // whether a task of the running pipeline failed or threw: legacy's builder ends every pipeline with "Succeeded"
    let mut pipeline_failed = false;
    let mut statuses = Statuses::default();
    // its warnings and errors (an env Bit couldn't load, an uncaught exception's stack) in bitx.log too
    let host_log = crate::diag::host::HostLog::new("build host");
    for line in BufReader::new(err).lines().map_while(|l| l.ok()) {
        activity.lock().unwrap().saw(&line);
        if !line.starts_with("BITX_STATUS ") {
            host_log.line(line.strip_prefix("BITX_LOG ").unwrap_or(&line));
        }
        // Bit's status line (its loader's text): the live line only
        if let Some(status) = line.strip_prefix("BITX_STATUS ") {
            if !echo {
                statuses.show(status.chars().take(140).collect::<String>());
            }
            if let Some(ci) = ci.as_mut() {
                ci.status(status);
            }
            continue;
        }
        // a line Bit's logger persisted (legacy's "✔ (3/11) [Tester: JestTest] Completed successfully in 7s")
        let (mut line, persisted) = match line.strip_prefix("BITX_LOG ") {
            Some(l) => (l.to_string(), true),
            None => (line, false),
        };
        if persisted {
            line = pipeline_line(&line, &mut pipeline_failed);
        }
        if let Some(f) = file.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        // of the logger's lines, only the builder's own are shown: the others (a compiler's diagnostics, its own
        // progress) are in the log - a task's errors are reported once, with its results
        if persisted && !builder_line(&line) {
            continue;
        }
        if let Some(ci) = ci.as_mut() {
            ci.line(&line, persisted);
            continue;
        }
        if echo {
            eprintln!("{line}");
            continue;
        }
        if let Some(status) = status_line(&line) {
            statuses.show(status);
        }
    }
    if ci.is_some_and(|c| c.open) {
        crate::ci_format::end_group();
    }
}

/// The build host's status lines as the live line shows them: each text once as a phase (a line of its own without a
/// terminal), a text seen before only redrawn - though still logged and the current phase (`mark`: what a hang or an
/// interrupt reports) - Bit's isolator says "ensuring N capsule(s) for all envs and
/// aspects …" again for every env and task that asks for the capsules, not a new step of the build.
#[derive(Default)]
struct Statuses {
    seen: std::collections::HashSet<String>,
}

impl Statuses {
    /// Whether `status` is new (then a phase), else a repeat (redrawn in place).
    fn first(&mut self, status: &str) -> bool {
        self.seen.insert(status.to_string())
    }

    fn show(&mut self, status: String) {
        if self.first(&status) {
            crate::progress::phase(status, 0);
        } else {
            crate::progress::mark(status.clone());
            crate::progress::update(status);
        }
    }
}

/// Whether a line Bit's logger persisted is the builder's own: the pipeline's title (`Running build pipeline using 1
/// environment(s), total 10 tasks`, and its end), a task's result or its failure, skip or throw.
fn builder_line(line: &str) -> bool {
    let t = crate::ripple::strip_ansi(line);
    let t = t.trim_start_matches(['✔', '✖', '⚠', 'ℹ', ' ']);
    (t.starts_with("Running ") && t.contains(" pipeline using ")) || task_result(t)
}

/// A persisted line of the builder as bitx shows it: the end of a pipeline in which a task failed or threw (`✔ Running
/// build pipeline using 2 environment(s), total 21 tasks. Succeeded in 3s` - legacy's builder says so whatever its
/// tasks did) says it failed; `failed` follows the pipeline's tasks, from its title on.
fn pipeline_line(line: &str, failed: &mut bool) -> String {
    let t = crate::ripple::strip_ansi(line);
    let t = t.trim_start_matches(['✔', '✖', '⚠', 'ℹ', ' ']);
    if t.starts_with("Running ") && t.contains(" pipeline using ") {
        if let Some((title, took)) = t.rsplit_once(". Succeeded in ") {
            if std::mem::take(failed) {
                return format!("✖ {title}. Failed in {took}");
            }
        } else {
            *failed = false;
        }
    } else if t.contains("task \"") && (t.contains("has failed") || t.contains("threw an error")) {
        *failed = true;
    }
    line.to_string()
}

/// Whether a persisted line ends the task: its result (`✔ (2/10) [Compiler: TSCompiler] Completed successfully in
/// 844ms`, `✖ (3/10) env: …, task "…" has failed in 7s`), its failure, throw or skip.
fn task_result(line: &str) -> bool {
    let t = crate::ripple::strip_ansi(line);
    let t = t.trim_start_matches(['✔', '✖', '⚠', 'ℹ', ' ']);
    let progress = t.strip_prefix('(').and_then(|r| r.split_once(')')).is_some_and(|(n, _)| n.contains('/') && n.split('/').all(|x| x.parse::<u32>().is_ok()));
    progress || (t.contains("task \"") && (t.contains("has failed") || t.contains("threw an error") || t.contains("has skipped")))
}

/// The build's output in CI: Bit's own lines at the top level, each task's output in a collapsible group of its
/// own titled with legacy's progress line (`(3/11) [Tester: JestTest] testing components using Jest`), opened at the
/// task's first line of output (a task that prints nothing is just its result line) and closed at its result.
#[derive(Default)]
struct CiStream {
    /// the task running: its progress line, until its output opens its group
    task: Option<String>,
    open: bool,
}

impl CiStream {
    /// A status line: a task's progress line (`(3/11) [Tester: JestTest] …`) starts the task.
    fn status(&mut self, status: &str) {
        let t = status.trim();
        let progress = t.strip_prefix('(').and_then(|r| r.split_once(") ")).is_some_and(|(n, rest)| n.contains('/') && n.split('/').all(|x| x.parse::<u32>().is_ok()) && rest.contains("]"));
        if progress {
            self.close();
            self.task = Some(t.to_string());
        }
    }

    fn line(&mut self, line: &str, persisted: bool) {
        if persisted && (self.task.is_none() && !self.open || task_result(line)) {
            // a task's result, the pipeline's title, a failure: Bit's logger, at the top level (a task's own
            // logger lines - "✔ compile typescript components. Succeeded in 797ms" - stay in its group)
            self.close();
            self.task = None;
        } else if !self.open {
            if let Some(title) = self.task.take() {
                crate::ci_format::group(&title);
                self.open = true;
            }
        }
        crate::ci_format::line(line);
    }

    fn close(&mut self) {
        if self.open {
            crate::ci_format::end_group();
            self.open = false;
        }
    }
}

/// A line of Bit's own progress (not a task's console output): shown on the live line.
fn status_line(line: &str) -> Option<String> {
    let clean = crate::ripple::strip_ansi(line);
    let t = clean.trim();
    const STARTS: [&str; 13] = ["building ", "running ", "compil", "testing ", "linting ", "bundling ", "generating ", "extract", "packing ", "pre-bundling", "preparing ", "publishing ", "importing "];
    let starts = |s: &str| STARTS.iter().any(|p| s.to_ascii_lowercase().starts_with(p));
    // Bit's logger lines start at the margin (a task's console output is indented, or a stack frame)
    let t = t.trim_start_matches(['-', '✔', '✓', '·', ' ']);
    (!clean.starts_with("  ") && t.len() < 160 && starts(t)).then(|| t.split(". original seeders").next().unwrap_or(t).to_string())
}

/// A manifest-mode workspace's .bitmap, on disk while Bit's builder runs (it loads the workspace from one), removed
/// when dropped. Nothing when the workspace has its own .bitmap.
struct LegacyBitmap(Option<std::path::PathBuf>);

impl LegacyBitmap {
    fn write(ws: &Workspace) -> Result<Self> {
        let path = ws.root.join(crate::workspace::BITMAP);
        if path.exists() {
            return Ok(LegacyBitmap(None));
        }
        std::fs::write(&path, ws.bitmap()?.to_string()?).context("writing the .bitmap Bit's builder loads")?;
        Ok(LegacyBitmap(Some(path)))
    }
}

impl Drop for LegacyBitmap {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Bit's preview runtime bundle: its preview task writes it into `<workspace>/public/bit-preview` (legacy's
/// PUBLIC_DIR under the workspace, its UI root) when the pre-bundle doesn't fit the workspace's aspects, and reuses
/// it from there. A build keeps it beside its capsules root instead (`<root>.preview-bundle`): moved into the
/// workspace for the run, and out again after - a build leaves no output in the workspace (a CI job's commit-back
/// would stage it). A bundle the workspace had before the build (`bit start`'s) stays where it is.
struct PreviewBundle {
    dir: PathBuf,
    stash: PathBuf,
    /// `<root>.preview-bundle.pending`: written while the bundle may be in the workspace for a build, removed after -
    /// left by a build that was killed, it says the workspace's bundle is the build's (freshly written, unmarked)
    pending: PathBuf,
    /// whether `public` was made for the bundle (removed with it, when it's left empty)
    made_public: bool,
    /// false: the workspace's own bundle, left alone
    ours: bool,
}

/// In a bundle the build keeps (written as it moves the bundle out): a bundle in the workspace with it is the
/// build's, left by a build that was killed while it was in - moved out again by the next.
const BUNDLE_MARKER: &str = ".bitx-build-bundle";

impl PreviewBundle {
    fn bring(ws_root: &Path, root: &Path) -> Self {
        let public = ws_root.join("public");
        let dir = public.join("bit-preview");
        let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let stash = root.with_file_name(format!("{name}.preview-bundle"));
        let pending = root.with_file_name(format!("{name}.preview-bundle.pending"));
        let made_public = public.symlink_metadata().is_err();
        if dir.symlink_metadata().is_ok() {
            // a build's own leftover (killed while the bundle was in): the build's again; else the workspace's
            let leftover = dir.join(BUNDLE_MARKER).is_file() || std::fs::read_to_string(&pending).is_ok_and(|p| Path::new(p.trim()) == dir);
            if !leftover {
                return PreviewBundle { dir, stash, pending, made_public, ours: false };
            }
        } else if stash.is_dir() && std::fs::create_dir_all(&public).is_ok() && std::fs::rename(&stash, &dir).is_err() {
            // (another filesystem: the preview task builds it again)
            let _ = std::fs::remove_dir_all(&stash);
        }
        let _ = std::fs::write(&pending, dir.to_string_lossy().as_bytes());
        PreviewBundle { dir, stash, pending, made_public, ours: true }
    }
}

impl Drop for PreviewBundle {
    fn drop(&mut self) {
        if !self.ours {
            return;
        }
        if self.dir.symlink_metadata().is_ok() {
            let _ = std::fs::write(self.dir.join(BUNDLE_MARKER), "");
            let _ = std::fs::remove_dir_all(&self.stash);
            if std::fs::rename(&self.dir, &self.stash).is_err() {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
        if self.made_public || self.dir.parent().is_some_and(|p| std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())) {
            if let Some(public) = self.dir.parent() {
                let _ = std::fs::remove_dir(public);
            }
        }
        let _ = std::fs::remove_file(&self.pending);
    }
}

/// Whether bitx runs a task natively. `BITX_BUILD_RUNTIME_ONLY=1` runs every task's own code (the parity check
/// compares the two).
fn is_native(aspect: &str, name: &str) -> bool {
    (aspect, name) == SCHEMA_TASK && !std::env::var("BITX_BUILD_RUNTIME_ONLY").is_ok_and(|v| v == "1")
}

/// Runs the build pipeline (then `opts.deploy`'s) on the capsules, the tasks' output streamed to the terminal.
/// `compile_only`: the workspace components outside the build the root holds as workspace copies
/// ([`link_root_node_modules`]). Those the capsules reach are compiled first, each with its own env's compiler, as
/// legacy's compiler task compiles its dependency capsules: their declarations exist before a dependent compiles.
/// Nothing else runs on them. A compile of theirs that fails fails the build's compile task, as legacy's does: their
/// rows are in the tasks then, attributed to them; they're never among the components the build records.
pub fn run(ws: &Workspace, capsules: &[Capsule], compile_only: &[Capsule], root: &Path, opts: &PipelineOptions) -> Result<PipelineRun> {
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!("Node.js is needed to run the build pipeline (none found on PATH)"))?;
    // Bit's builder loads the workspace as legacy does, from a .bitmap on disk: a manifest-mode workspace has its
    // components only in its manifests, so their .bitmap is written for the run (the same components bitx sees) and
    // removed after it - the workspace stays manifest-only
    let _bitmap = LegacyBitmap::write(ws)?;
    // (the files of the env and aspect versions Bit loads from the local scope: there before it loads them)
    crate::version_sources::heal(ws);
    let _preview_bundle = PreviewBundle::bring(&ws.root, root);
    let bit = bit_package(ws)?;
    let script = std::env::temp_dir().join(format!("bitx-build-pipeline-{}-{}.cjs", std::process::id(), uuid::Uuid::new_v4().simple()));
    std::fs::write(&script, HOST).context("writing the build pipeline host")?;
    let mut cmd = crate::env_host::node_command(&node);
    // (Bit's engine: the aspects it loads can fetch from the scope - through the network's proxy, node_env.rs)
    crate::node_env::engine_process(&mut cmd);
    if !std::env::var("NODE_OPTIONS").is_ok_and(|o| o.contains("max-old-space-size")) {
        cmd.arg("--max-old-space-size=8192");
    }
    cmd.arg(&script).current_dir(&ws.root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = crate::diag::proc::spawn(&mut cmd);
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(&script);
            return Err(anyhow!("starting {}: {e}", node.display()));
        }
    };
    let tracked = crate::diag::proc::track(&cmd, child.id());
    // the tasks' own output (Bit's logger, test runners' console, bundlers) goes to the build's output log; the
    // terminal shows its status lines on the live line and the results after (`--log` / BITX_BUILD_OUTPUT=all: all of it)
    let echo = full_build_output();
    crate::progress::phase(format!("loading Bit and the envs of {} component{}", capsules.len(), if capsules.len() == 1 { "" } else { "s" }), 0);
    let activity = Watch::default();
    let output = child.stderr.take().map(|err| {
        let activity = activity.clone();
        std::thread::spawn(move || tee_output(err, echo, activity))
    });
    let mut cache = crate::task_cache::BuildCache::new(ws, &bit, &node, capsules, compile_only);
    let result = drive(ws, &mut child, &bit, capsules, compile_only, root, opts, &activity, &mut cache);
    match child.try_wait() {
        Ok(Some(status)) => tracked.finish(&status),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            tracked.stopped();
        }
    }
    // (a host stopped for idling may have left processes holding its stderr: not waited for)
    if let Some(t) = output.filter(|_| !result.as_ref().is_err_and(|e| e.is::<HostIdle>())) {
        let _ = t.join();
    }
    let _ = std::fs::remove_file(&script);
    result
}

/// The host's conversation: the job, its questions answered, its result read.
#[allow(clippy::too_many_arguments)]
fn drive(ws: &Workspace, child: &mut std::process::Child, bit: &Path, capsules: &[Capsule], compile_only: &[Capsule], root: &Path, opts: &PipelineOptions, activity: &Watch, cache: &mut crate::task_cache::BuildCache) -> Result<PipelineRun> {
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("the build pipeline host has no stdin"))?;
    // (the tasks' rows: the build's components', and a compile-only dependency's when its compile failed)
    let all: Vec<Capsule> = capsules.iter().chain(compile_only).cloned().collect();
    let stdout = read_lines(child.stdout.take().ok_or_else(|| anyhow!("the build pipeline host has no stdout"))?);
    let idle = idle_timeout();
    let mut cpu = CpuLiveness::new(Some(child.id()), idle);
    let job = json!({
        "type": "run",
        "bitDir": bit,
        "workspaceDir": ws.root,
        "ids": capsules.iter().map(|c| c.id.to_string()).collect::<Vec<_>>(),
        "capsules": capsules.iter().map(|c| (c.id.to_string(), json!(c.dir))).collect::<serde_json::Map<String, Value>>(),
        "compileOnly": compile_only.iter().map(|c| (c.id.to_string(), json!(c.dir))).collect::<serde_json::Map<String, Value>>(),
        "capsulesRootDir": root,
        "envs": expected_envs(ws, capsules.iter().chain(compile_only)),
        "deploy": opts.deploy.map(|d| if d == Deploy::Snap { "snap" } else { "tag" }),
        "skipTests": opts.skip_tests,
        "skipTasks": opts.skip_tasks,
        "tasks": opts.tasks,
        "loose": opts.loose,
        "scriptTested": opts.script_tested,
        "loadComponentsAspects": opts.load_component_aspects,
        // the slow tasks' results kept between builds (crate::task_cache), asked for with `cache` messages
        "taskCache": crate::task_cache::enabled_for(ws),
        // compile output reused too (opt-in)
        "compileCache": crate::task_cache::compile_enabled(ws),
        // test results reused too (opt-in)
        "testCache": crate::task_cache::test_enabled(ws),
    });
    let send = |stdin: &mut std::process::ChildStdin, v: &Value| -> Result<()> {
        // one message per line: Node's readline also breaks lines at U+2028/U+2029, which JSON leaves unescaped
        let line = serde_json::to_string(v)?.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        writeln!(stdin, "{line}").context("writing to the build pipeline host")?;
        stdin.flush()?;
        Ok(())
    };
    send(&mut stdin, &job)?;
    loop {
        let Some(line) = next_line(&stdout, activity, idle, &mut cpu)? else {
            return Err(anyhow!("the build pipeline host exited without a result (its output is above)"));
        };
        if line.trim().is_empty() {
            continue;
        }
        // not a message: the output of a process a task ran with inherited stdio (npm publish), the user's to see
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            eprint!("{line}");
            continue;
        };
        match msg["type"].as_str() {
            Some("plan") => {
                let native: Vec<bool> = msg["tasks"].as_array().into_iter().flatten().map(|t| is_native(t["aspectId"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or(""))).collect();
                send(&mut stdin, &json!({ "native": native }))?;
            }
            Some("native") => {
                let answer = native_task(ws, &msg).unwrap_or_else(|e| json!({ "error": format!("{e:#}") }));
                send(&mut stdin, &answer)?;
            }
            Some("cache") => {
                let answer = cache.handle(&msg);
                send(&mut stdin, &answer)?;
            }
            Some("result") => return Ok(read_result(&msg, capsules, &all)),
            Some("error") => {
                let task = msg["threw"]["name"].as_str().map(|name| (format!("{}:{name}", msg["threw"]["aspectId"].as_str().unwrap_or_default()), msg["threw"]["env"].as_str().map(String::from)));
                let error = msg["error"].as_str().unwrap_or("failed").lines().take(12).collect::<Vec<_>>().join("\n");
                return Err(PipelineThrew { tasks: read_tasks(&msg, &all), task, error }.into());
            }
            other => return Err(anyhow!("unexpected message from the build pipeline host: {other:?}")),
        }
    }
}

/// What the build host last did, and when: a line on its stdout (the protocol) or stderr (Bit's status lines, the
/// tasks' output), or bitx's last answer to it. Bit's runtime can wait forever without a word - importing an env's
/// objects bit.cloud can't serve (offline), retried - so a host silent, and using no CPU ([`CpuLiveness`]), for
/// [`idle_timeout`] is stopped.
struct HostActivity {
    at: std::time::Instant,
    /// Bit's last status line (its loader's text: "importing 1 components to load aspects …")
    status: Option<String>,
    /// the last line of its other output
    line: Option<String>,
}

impl Default for HostActivity {
    fn default() -> Self {
        HostActivity { at: std::time::Instant::now(), status: None, line: None }
    }
}

impl HostActivity {
    /// A line of the host's stderr.
    fn saw(&mut self, line: &str) {
        self.at = std::time::Instant::now();
        let clean = crate::ripple::strip_ansi(line);
        let t = clean.trim();
        if let Some(status) = t.strip_prefix("BITX_STATUS ") {
            self.status = Some(status.to_string());
        } else if !t.is_empty() {
            self.line = Some(t.chars().take(300).collect());
        }
    }
}

type Watch = std::sync::Arc<std::sync::Mutex<HostActivity>>;

/// How long the build host may sit idle - nothing printed, no CPU used by it or the processes it started - before
/// it's stopped: `BITX_BUILD_IDLE_TIMEOUT` - minutes, or with a unit (`90s`, `10m`); `0` waits forever - else 15
/// minutes, or 30 where its CPU can't be read (Windows, no `ps`: busy can't be told from idle there).
fn idle_timeout() -> Option<std::time::Duration> {
    parse_idle_timeout(std::env::var("BITX_BUILD_IDLE_TIMEOUT").ok().as_deref(), crate::env_aspects::cpu_liveness())
}

fn parse_idle_timeout(v: Option<&str>, cpu_readable: bool) -> Option<std::time::Duration> {
    let default = std::time::Duration::from_secs(if cpu_readable { 15 } else { 30 } * 60);
    crate::env_aspects::parse_timeout(v, default)
}

/// The idle watchdog's CPU reading: the CPU time of the build host and every process it started (the workers and
/// compilers, test runners and bundlers its tasks run), sampled every few seconds. Any CPU used since the last sample
/// is progress: a build busy on a loaded machine can go many minutes without a word, while a host waiting on a remote
/// it can't reach uses none.
struct CpuLiveness {
    pid: Option<u32>,
    /// each process's CPU ms at the last sample
    last: HashMap<u32, u64>,
    checked: std::time::Instant,
    every: std::time::Duration,
}

impl CpuLiveness {
    fn new(pid: Option<u32>, idle: Option<std::time::Duration>) -> Self {
        let every = idle.map_or(std::time::Duration::from_secs(5), |i| (i / 3).min(std::time::Duration::from_secs(5)));
        let last = pid.and_then(crate::env_aspects::tree_cpu_ms).unwrap_or_default();
        CpuLiveness { pid, last, checked: std::time::Instant::now(), every }
    }

    /// Whether the processes used CPU since the last sample, sampling them if one is due.
    fn progressed(&mut self) -> bool {
        if self.checked.elapsed() < self.every {
            return false;
        }
        self.checked = std::time::Instant::now();
        match self.pid.and_then(crate::env_aspects::tree_cpu_ms) {
            Some(now) => self.saw(now),
            None => false,
        }
    }

    /// Whether the sample `now` (CPU ms by pid) shows [`crate::env_aspects::CPU_PROGRESS_MS`] used since the last one,
    /// which it becomes. A process that's new since counts all its CPU; one that exited, none (its CPU doesn't go
    /// backwards: a worker ending while another works is still progress).
    fn saw(&mut self, now: HashMap<u32, u64>) -> bool {
        let used: u64 = now.iter().map(|(pid, cpu)| cpu.saturating_sub(self.last.get(pid).copied().unwrap_or(0))).sum();
        self.last = now;
        used >= crate::env_aspects::CPU_PROGRESS_MS
    }
}

/// The host's stdout, a line at a time, from a thread of its own: [`next_line`] waits on it with the watchdog.
fn read_lines(out: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = BufReader::new(out);
        loop {
            let mut line = String::new();
            match out.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) if tx.send(Ok(line)).is_ok() => {}
                Ok(_) => break,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    rx
}

/// The host's next stdout line (None: it exited), waiting as long as it shows it's alive: a [`HostIdle`] error once
/// it has printed nothing - on stdout or stderr - and used no CPU ([`CpuLiveness`]) for `idle` since bitx last heard
/// from it or answered it.
fn next_line(rx: &std::sync::mpsc::Receiver<std::io::Result<String>>, activity: &Watch, idle: Option<std::time::Duration>, cpu: &mut CpuLiveness) -> Result<Option<String>> {
    use std::sync::mpsc::RecvTimeoutError;
    // bitx has just sent or handled something: the wait starts now
    activity.lock().unwrap().at = std::time::Instant::now();
    let Some(idle) = idle else {
        return Ok(rx.recv().ok().transpose()?);
    };
    loop {
        if cpu.progressed() {
            activity.lock().unwrap().at = std::time::Instant::now();
        }
        let quiet = activity.lock().unwrap().at.elapsed();
        if quiet >= idle {
            let a = activity.lock().unwrap();
            return Err(HostIdle { after: idle, status: a.status.clone(), line: a.line.clone() }.into());
        }
        match rx.recv_timeout((idle - quiet).min(cpu.every)) {
            Ok(line) => return Ok(Some(line?)),
            Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The build host printed nothing for `after`: stopped, with what it was last doing.
#[derive(Debug)]
pub struct HostIdle {
    pub after: std::time::Duration,
    pub status: Option<String>,
    pub line: Option<String>,
}

impl std::fmt::Display for HostIdle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secs = self.after.as_secs();
        let after = if secs >= 60 && secs % 60 == 0 { format!("{} minute{}", secs / 60, if secs == 60 { "" } else { "s" }) } else { format!("{secs}s") };
        write!(f, "the build pipeline host printed nothing and used no CPU for {after}, and was stopped")?;
        if let Some(s) = &self.status {
            write!(f, "; Bit was last: {s}")?;
        }
        if let Some(l) = self.line.as_ref().filter(|l| self.status.as_ref() != Some(*l)) {
            write!(f, "\nits last output: {l}")?;
        }
        let importing = self.status.iter().chain(&self.line).any(|s| s.contains("importing") || s.contains("to load aspects"));
        if importing {
            write!(f, "\nBit's runtime is importing components (an env or aspect) the local scope doesn't have, and bit.cloud doesn't answer: run `{BIT} install` while online to bring them, or the env isn't available offline")?;
        } else {
            write!(f, "\nan env may be waiting on something it can't reach (an env not available offline?): run `{BIT} install`, and see {}", output_log().display())?;
        }
        write!(f, "\n(BITX_BUILD_IDLE_TIMEOUT sets the wait, e.g. 15m; 0 waits forever)")
    }
}

impl std::error::Error for HostIdle {}

/// The env bitx resolves for each component built (as compile does): the host warns when Bit's runtime couldn't load
/// it, instead of the task errors building with Bit's default env brings.
fn expected_envs<'a>(ws: &Workspace, capsules: impl Iterator<Item = &'a Capsule>) -> serde_json::Map<String, Value> {
    let ids: std::collections::HashSet<&ComponentId> = capsules.map(|c| &c.id).collect();
    let envs = crate::compile::component_envs(ws).unwrap_or_default();
    envs.into_iter()
        .filter(|(id, _, _)| ids.contains(id))
        // (`<env>@<version>`: the host loads a compile-only dependency's env by it)
        .filter_map(|(id, _, env)| env.map(|(e, v)| (id.to_string(), json!(if v.is_empty() { e } else { format!("{e}@{v}") }))))
        .collect()
}

/// A native task's run on the components the builder gives it: their results and artifact definitions, as a
/// task's execute returns them.
fn native_task(ws: &Workspace, msg: &Value) -> Result<Value> {
    let (aspect, name) = (msg["task"]["aspectId"].as_str().unwrap_or(""), msg["task"]["name"].as_str().unwrap_or(""));
    if (aspect, name) != SCHEMA_TASK {
        return Err(anyhow!("bitx has no native {aspect}:{name}"));
    }
    // (legacy's task skips a component whose schema is disabled: no result for it)
    let components: Vec<&Value> = msg["components"].as_array().into_iter().flatten().filter(|c| c["schemaDisabled"] != true).collect();
    // a few extractor processes, each taking components until none is left
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(vec![Value::Null; components.len()]);
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8).min(components.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let mut extractor = None;
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(c) = components.get(i) else { break };
                    let r = extract_schema(ws, c, &mut extractor);
                    results.lock().unwrap()[i] = r;
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    Ok(json!({ "componentsResults": results, "artifacts": [{ "name": SCHEMA_ARTIFACT.0, "globPatterns": [SCHEMA_ARTIFACT.1] }] }))
}

/// ExtractSchema on one component's capsule: its schema written where legacy's task writes it, its result.
/// `extractor`: the worker's extractor process, started on first use and again after one stopped.
fn extract_schema(ws: &Workspace, c: &Value, extractor: &mut Option<crate::ui::artifacts::SchemaExtractor>) -> Value {
    let start = crate::lane::now_ms().parse::<u64>().unwrap_or(0);
    let dir = PathBuf::from(c["dir"].as_str().unwrap_or_default());
    let id = c["id"].as_str().unwrap_or_default();
    if let Some(env) = c["noSchemaExtractor"].as_str() {
        return json!({ "id": id, "startTime": start, "endTime": start, "warnings": [format!("No SchemaExtractor defined for {env}")] });
    }
    let (scope, cname) = id.split_once('/').unwrap_or(("", id));
    if extractor.as_mut().is_none_or(|x| !x.alive()) {
        *extractor = crate::ui::artifacts::SchemaExtractor::start(&ws.root).ok();
    }
    let (main_file, id_json) = (c["mainFile"].as_str().unwrap_or("index.ts"), json!({ "scope": scope, "name": cname, "version": c["version"] }));
    let schema = match extractor.as_mut() {
        Some(x) => x.extract(&dir, main_file, &id_json),
        None => crate::ui::artifacts::extract_dir(&ws.root, &dir, main_file, &id_json),
    };
    let written = schema.and_then(|s| {
        let p = dir.join(SCHEMA_ARTIFACT.1);
        std::fs::create_dir_all(p.parent().unwrap_or(&dir))?;
        std::fs::write(&p, crate::json::stringify_indent(&s, 2)?)?;
        Ok(())
    });
    let end = crate::lane::now_ms().parse::<u64>().unwrap_or(0);
    // legacy: a schema that can't be extracted is a warning, not a failure (schema.task.ts)
    match written {
        Ok(()) => json!({ "id": id, "startTime": start, "endTime": end }),
        Err(e) => json!({ "id": id, "startTime": start, "endTime": end, "warnings": [format!("{e:#}")] }),
    }
}

/// The pipeline stopped because a task threw (legacy's builder rethrows it, ending the build): the tasks that
/// completed before it, and the task that threw (`<aspect>:<name>`, its env). Shown as the throw's error.
#[derive(Debug)]
pub struct PipelineThrew {
    pub tasks: Vec<TaskRun>,
    pub task: Option<(String, Option<String>)>,
    pub error: String,
}

impl std::fmt::Display for PipelineThrew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.task {
            Some((task, Some(env))) => write!(f, "the build pipeline failed: {task} ({env}) threw: {}", self.error),
            Some((task, None)) => write!(f, "the build pipeline failed: {task} threw: {}", self.error),
            None => write!(f, "the build pipeline failed: {}", self.error),
        }?;
        // (a scope bit.cloud refused: the login, not a missing scope)
        match crate::remote::runtime_auth_hint(&self.error) {
            Some(hint) => write!(f, "\n  hint: {hint}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for PipelineThrew {}

/// The tasks of a host message (a result, or an error's completed ones), as bitx reads them.
fn read_tasks(msg: &Value, capsules: &[Capsule]) -> Vec<TaskRun> {
    let mut tasks = read_tasks_as_reported(msg, capsules);
    reattribute_errors(&mut tasks, capsules);
    bundle_errors_to_their_owner(&mut tasks, capsules);
    tasks
}

/// The capsule a path is in: its component (the longest capsule dir it's under, as given or canonical).
fn capsule_owner(capsules: &[Capsule]) -> impl Fn(&str) -> Option<ComponentId> + '_ {
    let dirs: Vec<(String, &ComponentId)> = capsules
        .iter()
        .flat_map(|c| {
            let raw = c.dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
            let canonical = c.dir.canonicalize().ok().map(|d| d.to_string_lossy().trim_end_matches(['/', '\\']).to_string());
            std::iter::once((raw, &c.id)).chain(canonical.map(|d| (d, &c.id)))
        })
        .collect();
    move |path: &str| {
        let t = path.trim_start();
        dirs.iter().filter(|(d, _)| !d.is_empty() && t.starts_with(d.as_str()) && t[d.len()..].starts_with(['/', '\\'])).max_by_key(|(d, _)| d.len()).map(|(_, id)| (*id).clone())
    }
}

/// A bundler's module error (`Module build failed …`, `moduleIdentifier: <loaders>!<file>`) a bundling task files
/// under every component of its bundle (an env's preview: one MDX error "found in 5 components") goes to the one
/// component whose file it names - when that component has a row in the task. An error whose file no component of
/// the task owns (a shared file, the env's own) stays under every component of the bundle, as reported.
fn bundle_errors_to_their_owner(tasks: &mut [TaskRun], capsules: &[Capsule]) {
    let owner_of = capsule_owner(capsules);
    let owner = |error: &str| -> Option<ComponentId> {
        if !error.contains("moduleIdentifier:") {
            return None;
        }
        let owners: Vec<ComponentId> = crate::ci_format::parse_module_build_errors(error).iter().map(|f| f.file.as_deref().and_then(&owner_of)).collect::<Option<Vec<_>>>()?;
        // (one owner for every module error the text has: else it's the bundle's)
        let first = owners.first()?.clone();
        owners.iter().all(|o| *o == first).then_some(first)
    };
    for t in tasks.iter_mut() {
        let rows: Vec<ComponentId> = t.components.iter().map(|(id, _)| id.clone()).collect();
        let mut owned: Vec<(ComponentId, String)> = Vec::new();
        for (id, errors) in t.components.iter_mut() {
            errors.retain(|e| match owner(e).filter(|o| rows.contains(o)) {
                Some(o) if o != *id => {
                    owned.push((o, e.clone()));
                    false
                }
                _ => true,
            });
        }
        for (o, e) in owned {
            if let Some((_, errs)) = t.components.iter_mut().find(|(id, _)| *id == o) {
                if !errs.contains(&e) {
                    errs.push(e);
                }
            }
        }
    }
}

/// An error on a file of another component's capsule, filed under a component the task ran on: an env's compiler
/// type-checks its components' dependencies too, and an older one files a dependency's error under whichever of its
/// own components it was compiling (a dependency's type error shown on a component that doesn't even import it).
/// It moves to the owner only when the owner has a row in the same task (still printed under the failing task); else
/// it stays where the compile reported it, even when the owner's own env reports the same error: legacy's builder
/// fails the row a compiler put it on (typescript-compiler 2.x pins every diagnostic of a run on its first project),
/// the owner's env may not check types at all, and a failed task always shows its error. (A component of the task's
/// own env always has a row in it; the build host leaves out the repeats its compile waves make, `compileInWaves`.)
fn reattribute_errors(tasks: &mut [TaskRun], capsules: &[Capsule]) {
    let owner = capsule_owner(capsules);
    for t in tasks.iter_mut() {
        let rows: Vec<ComponentId> = t.components.iter().map(|(id, _)| id.clone()).collect();
        let mut moves: Vec<(ComponentId, String)> = Vec::new();
        for (id, errors) in t.components.iter_mut() {
            let mut keep = Vec::new();
            for e in errors.drain(..) {
                match owner(&e).filter(|o| o != id) {
                    // the owner's row in this task: printed there
                    Some(o) if rows.contains(&o) => moves.push((o, e)),
                    _ => keep.push(e),
                }
            }
            *errors = keep;
        }
        for (o, e) in moves {
            if let Some((_, errs)) = t.components.iter_mut().find(|(id, _)| *id == o) {
                if !errs.contains(&e) {
                    errs.push(e);
                }
            }
        }
    }
}

fn read_tasks_as_reported(msg: &Value, capsules: &[Capsule]) -> Vec<TaskRun> {
    let id_of = |s: &str| capsules.iter().find(|c| c.id.to_string() == s).map(|c| c.id.clone());
    msg["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let components: Vec<(ComponentId, Vec<String>)> = t["components"]
                .as_array()
                .into_iter()
                .flatten()
                // (as text: a tool's colors are for its terminal output; the stored report keeps them, as legacy's)
                .filter_map(|c| Some((id_of(c["id"].as_str()?)?, c["errors"].as_array().into_iter().flatten().map(error_text).collect())))
                .collect();
            // a task the builder skipped records its components as pending
            let pending = t["components"].as_array().is_some_and(|cs| !cs.is_empty() && cs.iter().all(|c| c["status"] == "pending"));
            TaskRun {
                aspect: t["aspectId"].as_str().unwrap_or_default().to_string(),
                name: t["name"].as_str().unwrap_or_default().to_string(),
                description: t["description"].as_str().unwrap_or_default().to_string(),
                env: t["env"].as_str().map(String::from),
                start: t["startTime"].as_u64().unwrap_or(0),
                end: t["endTime"].as_u64().unwrap_or(0),
                components,
                // (a task bitx didn't run, saying why: an env's tester whose components' own test scripts run instead)
                skipped: t["notRun"].as_str().map(String::from).or_else(|| pending.then(|| "a task it depends on failed".to_string())),
                native: t["native"] == true,
                warnings: Vec::new(),
            }
        })
        .collect()
}

/// A component's error from the host as text. One without any (a blank message, not text) still fails the component
/// - the builder counted it - and says so, never an empty line under a failed task.
fn error_text(e: &Value) -> String {
    let text = match e {
        Value::String(s) => crate::test_runner::strip_ansi(s),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    if text.trim().is_empty() {
        "bitx: the task failed this component without an error message (the build's output log may say why)".to_string()
    } else {
        text
    }
}

/// `capsules`: the build's (what it records a build of); `all`: theirs and the compile-only dependencies' (rows of tasks).
fn read_result(msg: &Value, capsules: &[Capsule], all: &[Capsule]) -> PipelineRun {
    let id_of = |s: &str| capsules.iter().find(|c| c.id.to_string() == s).map(|c| c.id.clone());
    let tasks = read_tasks(msg, all);
    let mut components = HashMap::new();
    for (key, c) in msg["components"].as_object().into_iter().flatten() {
        let Some(id) = id_of(key) else { continue };
        let artifacts = c["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let mut object = serde_json::Map::new();
                for k in ["name", "description", "generatedBy", "storage", "task"] {
                    if !a[k].is_null() {
                        object.insert(k.to_string(), a[k].clone());
                    }
                }
                Artifact { object: Value::Object(object), root: PathBuf::from(a["rootDir"].as_str().unwrap_or_default()), files: a["files"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect() }
            })
            .collect();
        let mut artifacts: Vec<Artifact> = artifacts;
        if let Some(junit) = capsules.iter().find(|x| x.id == id).and_then(|cap| written_junit(c, &artifacts, &cap.dir)) {
            artifacts.push(junit);
        }
        components.insert(
            id,
            ComponentBuild {
                pipeline: c["pipeline"].as_array().cloned().unwrap_or_default(),
                aspects_data: c["aspectsData"].as_array().cloned().unwrap_or_default(),
                artifacts,
                bit_version: c["bitVersion"].as_str().map(String::from),
            },
        );
    }
    PipelineRun { tasks, components, deployed: msg["deployed"] == true }
}

/// legacy's getJUnitArtifactPath: `<CAPSULE_ARTIFACTS_DIR>/__bit_junit.xml`
const JUNIT_ARTIFACT: &str = "artifacts/__bit_junit.xml";

/// The junit report the tester task wrote into the component's capsule (`dir`), as its `junit` artifact, when the
/// tester recorded its tests and the build has no junit artifact: the env's tester task (`defender.tester-task`)
/// declares the artifact with a `rootDir` that doubles the path, so the builder never finds the file it wrote.
fn written_junit(c: &Value, artifacts: &[Artifact], dir: &std::path::Path) -> Option<Artifact> {
    let tested = c["aspectsData"].as_array().into_iter().flatten().any(|d| d["aspectId"] == "teambit.defender/tester" && d["data"]["tests"].is_object());
    if !tested || artifacts.iter().any(|a| a.object["name"] == "junit") || !dir.join(JUNIT_ARTIFACT).is_file() {
        return None;
    }
    let task = c["pipeline"].as_array().into_iter().flatten().find(|t| t["taskId"] == "teambit.defender/tester").and_then(|t| t["taskName"].as_str()).unwrap_or("TestComponents");
    let object = serde_json::json!({ "name": "junit", "generatedBy": "teambit.defender/tester", "storage": "default", "task": { "id": "teambit.defender/tester", "name": task } });
    Some(Artifact { object, root: dir.to_path_buf(), files: vec![JUNIT_ARTIFACT.to_string()] })
}

#[cfg(test)]
mod tests {
    /// A tester that recorded its tests and wrote its junit report into the capsule, without the artifact (the env's
    /// tester task declares it under a doubled path): the report is the component's junit artifact; with one already,
    /// or no tests recorded, nothing is added.
    #[test]
    fn a_junit_report_the_tester_wrote_is_the_junit_artifact() {
        let dir = std::env::temp_dir().join(format!("bitx-junit-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("artifacts")).unwrap();
        std::fs::write(dir.join(super::JUNIT_ARTIFACT), "<testsuites/>").unwrap();
        let c = serde_json::json!({ "aspectsData": [{ "aspectId": "teambit.defender/tester", "data": { "tests": { "testFiles": [] } } }], "pipeline": [{ "taskId": "teambit.defender/tester", "taskName": "JestTest" }] });
        let a = super::written_junit(&c, &[], &dir).expect("the junit artifact");
        assert_eq!((a.object["name"].clone(), a.object["task"]["name"].clone(), a.files.clone()), (serde_json::json!("junit"), serde_json::json!("JestTest"), vec![super::JUNIT_ARTIFACT.to_string()]));
        assert!(super::written_junit(&c, &[a], &dir).is_none());
        assert!(super::written_junit(&serde_json::json!({ "aspectsData": [] }), &[], &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A root `@types` package bound to the workspace's copy of another keeps that one from being swapped.
    #[cfg(unix)]
    #[test]
    fn a_types_package_bound_to_another_copy_keeps_the_root_copy() {
        use std::collections::HashMap;
        use std::path::PathBuf;
        let dir = std::env::temp_dir().join(format!("bitx-bound-{}", uuid::Uuid::new_v4().simple()));
        let pnpm = dir.join(".pnpm");
        let pkg = |id: &str, name: &str| -> PathBuf {
            let d = pnpm.join(id).join("node_modules").join(name);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let react18 = pkg("@types+react@18.3.0", "@types/react");
        let react19 = pkg("@types+react@19.0.0", "@types/react");
        let dom = pkg("@types+react-dom@18.3.0", "@types/react-dom");
        std::os::unix::fs::symlink(&react18, dom.parent().unwrap().join("react")).unwrap();
        let node = pkg("@types+node@20.0.0", "@types/node");
        let root: HashMap<String, PathBuf> =
            [("@types/react", &react18), ("@types/react-dom", &dom), ("@types/node", &node)].into_iter().map(|(n, p)| (n.to_string(), p.clone())).collect();
        let plain = |root: &HashMap<String, PathBuf>, p: &str, c: &std::path::Path| super::disagrees(root, p, c, &|_| None);
        assert_eq!(plain(&root, "@types/react", &react19).as_deref(), Some("@types/react-dom"));
        assert_eq!(plain(&root, "@types/react", &react18), None, "bound to the same copy");
        assert_eq!(plain(&root, "@types/node", &node), None, "nothing binds it");
        // the other way: a copy bound to another copy of a package that stays at the root
        let dom19 = pkg("@types+react-dom@19.0.0", "@types/react-dom");
        std::os::unix::fs::symlink(&react19, dom19.parent().unwrap().join("react")).unwrap();
        assert_eq!(plain(&root, "@types/react-dom", &dom19).as_deref(), Some("@types/react"));
        let mut both = root.clone();
        both.insert("@types/react".into(), react19.clone());
        assert_eq!(plain(&both, "@types/react-dom", &dom19), None, "both swapped: consistent");
        both.insert("@types/react-dom".into(), dom19.clone());
        assert_eq!(plain(&both, "@types/react", &react19), None);
        // a copy the build root fetched into its store (a clone of the workspace's: the same packages by another path):
        // bound through the node it's in, to the build store's copies
        let clone = dir.join("build-store");
        let react19_copy = clone.join("@types+react@19.0.0/node_modules/@types/react");
        std::fs::create_dir_all(&react19_copy).unwrap();
        let (ws_store, clone_dir) = (std::fs::canonicalize(&pnpm).unwrap(), clone.clone());
        let locate = move |r: &std::path::Path| r.strip_prefix(&ws_store).ok().map(|rest| clone_dir.join(rest));
        let fetched = clone.join("@types+react-dom@19.0.0/node_modules/@types/react-dom");
        std::fs::create_dir_all(&fetched).unwrap();
        std::os::unix::fs::symlink(&react19_copy, fetched.parent().unwrap().join("react")).unwrap();
        let disagrees_t = |root: &HashMap<String, PathBuf>, p: &str, c: &std::path::Path| super::disagrees(root, p, c, &locate);
        assert_eq!(disagrees_t(&root, "@types/react-dom", &fetched).as_deref(), Some("@types/react"));
        assert_eq!(disagrees_t(&both, "@types/react-dom", &fetched), None, "bound to the build store's copy of the root's");
        // and the other way: a root package that's a fetched copy, bound to the build store's copy of the one swapped in
        let mut fetched_root = both.clone();
        fetched_root.insert("@types/react-dom".into(), fetched.clone());
        assert_eq!(disagrees_t(&fetched_root, "@types/react", &react19), None);
        assert_eq!(disagrees_t(&fetched_root, "@types/react", &react18).as_deref(), Some("@types/react-dom"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A status the host repeats (the isolator's, once per env) is a phase once; a new text is a phase again.
    #[test]
    fn a_repeated_status_is_announced_once() {
        let mut s = super::Statuses::default();
        let ensuring = "ensuring 3 capsule(s) for all envs and aspects for ws at /tmp/capsules";
        assert!(s.first(ensuring));
        assert!(s.first("building 3 components"));
        assert!(!s.first(ensuring));
        assert!(!s.first("building 3 components"));
        assert!(s.first("ensuring 4 capsule(s) for all envs and aspects for ws at /tmp/capsules"));
    }

    use super::*;
    use std::process::Command;
    use std::time::Duration;

    /// the preview bundle a build's preview task writes into the workspace (`public/bit-preview`) leaves it with the
    /// build, kept beside the capsules root for the next build; a bundle the workspace had stays
    #[test]
    fn the_preview_bundle_a_build_writes_leaves_the_workspace() {
        let base = std::env::temp_dir().join(format!("bitx-preview-bundle-{}", uuid::Uuid::new_v4().simple()));
        let (ws, root) = (base.join("ws"), base.join("capsules").join("abc"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let bundle = ws.join("public/bit-preview");
        {
            let _guard = PreviewBundle::bring(&ws, &root);
            // (the preview task's write)
            std::fs::create_dir_all(&bundle).unwrap();
            std::fs::write(bundle.join("preview.js"), "bundle").unwrap();
        }
        assert!(!ws.join("public").exists(), "the workspace is left as it was");
        let stash = base.join("capsules").join("abc.preview-bundle");
        assert_eq!(std::fs::read_to_string(stash.join("preview.js")).unwrap(), "bundle");
        // the next build finds it where the preview task looks, and it leaves again
        {
            let _guard = PreviewBundle::bring(&ws, &root);
            assert_eq!(std::fs::read_to_string(bundle.join("preview.js")).unwrap(), "bundle");
        }
        assert!(!ws.join("public").exists() && stash.join("preview.js").is_file());
        // a workspace's own bundle (and its public dir) stays
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("own.js"), "own").unwrap();
        drop(PreviewBundle::bring(&ws, &root));
        assert!(bundle.join("own.js").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// a build killed while the bundle is in the workspace (its guard never dropped) leaves it there: the next build
    /// knows it for its own - by the pending record when the killed build wrote it, by the marker when it was moved
    /// back in - and moves it out again, never mistaking it for the workspace's
    #[test]
    fn a_preview_bundle_a_killed_build_left_is_moved_out_by_the_next() {
        let base = std::env::temp_dir().join(format!("bitx-preview-bundle-kill-{}", uuid::Uuid::new_v4().simple()));
        let (ws, root) = (base.join("ws"), base.join("capsules").join("abc"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let bundle = ws.join("public/bit-preview");
        let stash = base.join("capsules").join("abc.preview-bundle");
        // killed while the preview task's freshly written bundle was in (unmarked)
        let guard = PreviewBundle::bring(&ws, &root);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("preview.js"), "fresh").unwrap();
        std::mem::forget(guard);
        drop(PreviewBundle::bring(&ws, &root));
        assert!(!ws.join("public").exists(), "the killed build's bundle left the workspace");
        assert_eq!(std::fs::read_to_string(stash.join("preview.js")).unwrap(), "fresh");
        // killed while a kept bundle was moved back in: its marker says it's the build's (no pending record either)
        std::mem::forget(PreviewBundle::bring(&ws, &root));
        assert!(bundle.join(BUNDLE_MARKER).is_file());
        let _ = std::fs::remove_file(base.join("capsules").join("abc.preview-bundle.pending"));
        drop(PreviewBundle::bring(&ws, &root));
        assert!(!ws.join("public").exists() && stash.join("preview.js").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// a copy in `.bitx-deps` of a package no longer outside the build (built now, or gone) is removed
    #[test]
    fn copies_no_longer_outside_the_build_are_pruned() {
        let deps = std::env::temp_dir().join(format!("bitx-deps-prune-{}", uuid::Uuid::new_v4().simple()));
        for p in ["@s/kept", "@s/built", "@gone/x", "plain", "plain-gone"] {
            std::fs::create_dir_all(deps.join(p)).unwrap();
            std::fs::write(deps.join(p).join("package.json"), "{}").unwrap();
        }
        prune_deps(&deps, &["@s/kept", "plain"].into_iter().collect());
        let mut left: Vec<String> = walkdir_names(&deps);
        left.sort();
        assert_eq!(left, ["@s", "@s/kept", "plain"]);
        let _ = std::fs::remove_dir_all(&deps);
    }

    fn walkdir_names(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with('@') {
                out.extend(std::fs::read_dir(e.path()).unwrap().flatten().map(|s| format!("{n}/{}", s.file_name().to_string_lossy())));
            }
            out.push(n);
        }
        out
    }

    #[test]
    fn a_dependencys_error_filed_under_another_component_goes_to_its_owner() {
        let id = |s: &str| ComponentId::parse_scoped(s).0;
        let cap = |s: &str, dir: &str| Capsule { id: id(s), dir: PathBuf::from(dir), package: String::new() };
        let capsules = vec![cap("acme.shop/hooks/use-cart", "/caps/hooks.use-cart"), cap("acme.shop/utils/format-price", "/caps/utils.format-price"), cap("acme.shop/ui/tag", "/caps/ui.tag")];
        let err = "/caps/utils.format-price/format-price.ts(13,9): error TS2322: Type 'string' is not assignable to type 'number'.".to_string();
        let own = "/caps/hooks.use-cart/use-cart.ts(1,1): error TS1: own".to_string();
        let task = |env: &str, components: Vec<(ComponentId, Vec<String>)>| TaskRun { aspect: "teambit.compilation/compiler".into(), name: "TypescriptCompile".into(), description: String::new(), env: Some(env.into()), start: 0, end: 0, components, skipped: None, native: false, warnings: Vec::new() };
        // the owner's env reports it too: it still fails the other env's component it was filed under, as legacy's
        // builder fails it (typescript-compiler 2.x files it there)
        let mut tasks = vec![task("react", vec![(id("acme.shop/hooks/use-cart"), vec![err.clone()]), (id("acme.shop/ui/tag"), vec![])]), task("node", vec![(id("acme.shop/utils/format-price"), vec![err.clone()])])];
        reattribute_errors(&mut tasks, &capsules);
        assert_eq!(tasks[0].components, vec![(id("acme.shop/hooks/use-cart"), vec![err.clone()]), (id("acme.shop/ui/tag"), vec![])]);
        assert_eq!(tasks[1].failed().count(), 1);
        // the owner has a row in the same task: moved there; the component's own errors stay
        let mut tasks = vec![task("react", vec![(id("acme.shop/hooks/use-cart"), vec![err.clone(), own.clone()]), (id("acme.shop/utils/format-price"), vec![])])];
        reattribute_errors(&mut tasks, &capsules);
        assert_eq!(tasks[0].components, vec![(id("acme.shop/hooks/use-cart"), vec![own.clone()]), (id("acme.shop/utils/format-price"), vec![err.clone()])]);
        // reported nowhere else and no row of the owner's (its env checks no types): kept where the compile reported
        // it - a failed task always shows its error
        let mut tasks = vec![task("react", vec![(id("acme.shop/hooks/use-cart"), vec![err.clone(), own.clone()])]), task("node", vec![(id("acme.shop/utils/format-price"), vec![])])];
        reattribute_errors(&mut tasks, &capsules);
        assert_eq!(tasks[0].components, vec![(id("acme.shop/hooks/use-cart"), vec![err, own])]);
        assert!(tasks[1].failed().next().is_none());
    }

    /// One MDX error in an env's preview bundle, which the task files under every component of the bundle: it's the
    /// docs file's component's; an error on a file no component of the task owns stays under every one.
    #[test]
    fn a_bundle_error_goes_to_the_component_whose_file_it_names() {
        let id = |s: &str| ComponentId::parse_scoped(s).0;
        let cap = |s: &str, dir: &str| Capsule { id: id(s), dir: PathBuf::from(dir), package: String::new() };
        let capsules = vec![cap("acme.shop/ui/card", "/caps/ui.card"), cap("acme.shop/ui/tag", "/caps/ui.tag"), cap("acme.shop/hooks/cart", "/caps/hooks.cart")];
        let mdx = |file: &str| format!("message:   × Module build failed (from ./node_modules/.pnpm/@teambit+mdx.modules.mdx-pre-loader@0.0.1/node_modules/@teambit/mdx.modules.mdx-pre-loader/dist/index.js):\n  ╰─▶   × card.docs.mdx:21:2: Unexpected character `!`\nmoduleName: ../caps/ui.card/dist/card.docs.mdx\nmoduleIdentifier: /ws/node_modules/babel-loader/lib/index.js??ruleSet[1].rules[3].use[0]!{file}");
        let err = mdx("/caps/ui.card/dist/card.docs.mdx");
        let other = "Cannot find module 'x'".to_string();
        let task = |components: Vec<(ComponentId, Vec<String>)>| TaskRun { aspect: "teambit.preview/preview".into(), name: "GeneratePreview".into(), description: String::new(), env: Some("react".into()), start: 0, end: 0, components, skipped: None, native: false, warnings: Vec::new() };
        let mut tasks = vec![task(vec![(id("acme.shop/ui/tag"), vec![err.clone(), other.clone()]), (id("acme.shop/ui/card"), vec![err.clone()]), (id("acme.shop/hooks/cart"), vec![err.clone()])])];
        bundle_errors_to_their_owner(&mut tasks, &capsules);
        assert_eq!(tasks[0].components, vec![(id("acme.shop/ui/tag"), vec![other.clone()]), (id("acme.shop/ui/card"), vec![err.clone()]), (id("acme.shop/hooks/cart"), vec![])]);
        // the owner isn't in this bundle (its row is another task's): left under the bundle's components
        let mut tasks = vec![task(vec![(id("acme.shop/ui/tag"), vec![err.clone()]), (id("acme.shop/hooks/cart"), vec![err.clone()])])];
        bundle_errors_to_their_owner(&mut tasks, &capsules);
        assert_eq!(tasks[0].failed().count(), 2);
        // a file no component owns (the env's own template): under every component, as reported
        let shared = mdx("/env/preview/template.mdx");
        let mut tasks = vec![task(vec![(id("acme.shop/ui/tag"), vec![shared.clone()]), (id("acme.shop/ui/card"), vec![shared.clone()])])];
        bundle_errors_to_their_owner(&mut tasks, &capsules);
        assert_eq!(tasks[0].failed().count(), 2);
    }

    /// The source of a top-level `function <name>` (or `async function <name>`) of the build host (up to its closing
    /// brace at column 0).
    fn host_function(name: &str) -> String {
        let start = HOST.find(&format!("\nfunction {name}(")).or_else(|| HOST.find(&format!("\nasync function {name}("))).unwrap() + 1;
        let end = start + HOST[start..].find("\n}\n").unwrap() + 3;
        HOST[start..end].to_string()
    }

    /// The build host's diagnostic matching functions, for a script run by Node (`run_host_script`).
    fn diagnostic_functions() -> String {
        let names = ["withoutVerbatimPrefix", "comparablePath", "capsuleOf", "fileOfDiagnostic", "watchDiagnostics", "placeReportedDiagnostics", "attributeDiagnostics", "capsuleTsconfigs", "settleReferences", "errorText", "recordCompileOnlyError", "recordedCompileOnlyError", "setAsideCompileOnly"];
        let mut out = String::from("const path = require('path');\nconst fs = require('fs');\nconst bare = (id) => id.toStringWithoutVersion();\nconst comp = (id) => ({ id: { toStringWithoutVersion: () => id } });\nconst NO_MESSAGE = 'no message';\n");
        for n in names {
            out.push_str(&host_function(n));
            out.push('\n');
        }
        out
    }

    /// `body` run by Node after the diagnostic functions; its stdout, trimmed (None without Node).
    fn run_host_script(tag: &str, body: &str) -> Option<String> {
        let node = crate::env_host::node_binary()?;
        let dir = std::env::temp_dir().join(format!("bitx-diagnostics-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("check.cjs");
        std::fs::write(&file, format!("{}\n{body}", diagnostic_functions())).unwrap();
        let out = std::process::Command::new(node).arg(&file).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// A Windows file system, for `comparablePath`'s `realpath`: what exists is under `C:\Users\runneradmin` (its 8.3
    /// short name `RUNNER~1`), but for paths with `missing` in them; the real path comes back with the verbatim prefix
    /// for what's under `capsules\k\app`, as GetFinalPathNameByHandle gives it.
    const WINDOWS_FS: &str = r#"
const win = { platform: 'win32', cwd: 'C:\\Users\\runneradmin\\AppData\\Local\\bitx\\capsules\\k' };
win.realpath = (p) => {
  let s = withoutVerbatimPrefix(p).replace(/\//g, '\\');
  if (/missing/i.test(s)) throw new Error('ENOENT');
  s = s.replace(/^[a-z]:/i, (d) => d.toUpperCase()).replace(/^C:\\users\\runner~1(?=\\|$)/i, 'C:\\Users\\runneradmin');
  if (!/^C:\\Users\\runneradmin(\\|$)/i.test(s)) throw new Error('ENOENT');
  return /\\capsules\\k\\app(\\|$)/i.test(s) ? `\\\\?\\${s}` : s;
};
const root = 'C:\\Users\\runneradmin\\AppData\\Local\\bitx\\capsules\\k';
const capsules = ['lib', 'lib-extra', 'app'].map((id) => ({ id, dir: `${root}\\${id}` }));
const owner = (file, list = capsules) => { const c = capsuleOf(file, list, win); return c ? c.id : null; };
"#;

    /// A TypeScript diagnostic's file, in each form it can take on Windows, is matched to the capsule holding it:
    /// `/` separators, an 8.3 short name, another case, the verbatim prefix, a path relative to the working directory,
    /// a capsule path given in short form or with the prefix; the longest capsule dir wins (`lib-extra` isn't `lib`'s);
    /// a file outside every capsule has none.
    #[test]
    fn windows_shaped_diagnostic_paths_match_their_capsule() {
        let body = format!(
            r#"{WINDOWS_FS}
const short = [{{ id: 'lib', dir: 'C:\\Users\\RUNNER~1\\AppData\\Local\\bitx\\capsules\\k\\lib' }}, {{ id: 'app', dir: '\\\\?\\C:\\Users\\runneradmin\\AppData\\Local\\bitx\\capsules\\k\\app' }}];
console.log(JSON.stringify([
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/lib/index.ts'),
  owner('C:\\Users\\RUNNER~1\\AppData\\Local\\bitx\\capsules\\k\\lib\\index.ts'),
  owner('C:/Users/RUNNER~1/AppData/Local/bitx/capsules/k/lib/index.ts'),
  owner('c:/users/runneradmin/appdata/local/bitx/capsules/k/lib/index.ts'),
  owner('\\\\?\\C:\\Users\\runneradmin\\AppData\\Local\\bitx\\capsules\\k\\lib\\index.ts'),
  owner('lib\\index.ts'),
  owner('./lib/index.ts'),
  owner('C:\\Users\\RUNNER~1\\AppData\\Local\\bitx\\capsules\\k\\lib\\missing\\gone.ts'),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/lib-extra/index.ts'),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/app/index.ts'),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/lib'),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/node_modules/@types/node/index.d.ts'),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/libx/index.ts'),
  owner('D:/elsewhere/lib/index.ts'),
  owner('c:/users/runneradmin/appdata/local/bitx/capsules/k/lib/index.ts', short),
  owner('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/app/index.ts', short),
  comparablePath('C:\\Users\\RUNNER~1\\AppData\\Local\\bitx\\capsules\\k\\lib\\', win),
  comparablePath('\\\\?\\UNC\\server\\share\\x', {{ ...win, realpath: () => undefined }}),
  fileOfDiagnostic('C:/Users/runneradmin/x/lib/index.ts(2,9): error TS2322: Type'),
  fileOfDiagnostic('\u001b[96mlib/index.ts\u001b[0m:\u001b[93m2\u001b[0m:\u001b[93m9\u001b[0m - error TS2322: Type'),
  fileOfDiagnostic('C:\\Users\\runneradmin\\x\\lib\\index.ts: TS2322 Type'),
]));
"#
        );
        let Some(out) = run_host_script("windows", &body) else { return };
        let v: Value = serde_json::from_str(&out).unwrap();
        let expected = json!([
            "lib", "lib", "lib", "lib", "lib", "lib", "lib", "lib", "lib-extra", "app", "lib", null, null, null, "lib", "app",
            "c:/users/runneradmin/appdata/local/bitx/capsules/k/lib",
            "//server/share/x",
            "C:/Users/runneradmin/x/lib/index.ts",
            "lib/index.ts",
            "C:\\Users\\runneradmin\\x\\lib\\index.ts"
        ]);
        assert_eq!(v, expected);
    }

    /// A diagnostic the compiler reported but put on no component's results (its file matched no capsule path, as on
    /// Windows) still fails the task when its file is in the capsule of one of the task's components: on that
    /// component when it has results, a seeder without results gets one; one naming no file goes to the task's first
    /// component, saying so. One in another env's component's capsule, or in a file outside every capsule, is printed
    /// and fails nothing, as typescript-compiler 5 does; one already on a row isn't added again.
    #[test]
    fn a_reported_diagnostic_the_compiler_dropped_is_never_lost() {
        let body = format!(
            r#"{WINDOWS_FS}
const cap = (id) => ({{ path: `${{root}}\\${{id}}`, component: comp(`s/${{id}}`) }});
const [lib, extra, app] = [cap('lib'), cap('lib-extra'), cap('app')];
const network = {{ graphCapsules: [lib, extra, app], seedersCapsules: [lib, extra] }};
const d = (file) => ({{ text: `${{file}}(2,9): error TS2322: Type 'string' is not assignable to type 'number'.\r\n`, fileName: file }});
const own = d('C:/Users/RUNNER~1/AppData/Local/bitx/capsules/k/lib/index.ts');
const extraOwn = d('c:/users/runneradmin/appdata/local/bitx/capsules/k/lib-extra/index.ts');
const appOwn = d('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/app/index.ts');
const pkg = d('C:/Users/runneradmin/AppData/Local/bitx/capsules/k/node_modules/@ci/wrapper/index.d.ts');
const outside = d('D:/a/elsewhere/index.ts');
const general = {{ text: 'error TS6053: File not found.\r\n' }};
const printed = [];
const opts = {{ ...win, print: (t) => printed.push(t.startsWith('✖ ') && t.endsWith('.\n') ? fileOfDiagnostic(t.slice(2)) : t) }};
const errs = (r) => r.componentsResults.map((row) => [bare(row.component.id), row.errors.length, row.errors.map((e) => e.startsWith('bitx:') ? 'unmatched' : 'own')]);
const one = placeReportedDiagnostics({{ componentsResults: [{{ component: lib.component, errors: [] }}] }}, network, [own, extraOwn, appOwn, pkg, outside, general], opts);
const two = placeReportedDiagnostics({{ componentsResults: [] }}, network, [outside], opts);
const three = placeReportedDiagnostics({{ componentsResults: [{{ component: lib.component, errors: [own.text] }}] }}, network, [own, own], opts);
const four = placeReportedDiagnostics({{ componentsResults: [{{ component: lib.component, errors: [] }}] }}, network, [], opts);
const five = placeReportedDiagnostics({{ componentsResults: [] }}, network, [general], opts);
console.log(JSON.stringify([errs(one), errs(two), errs(three), errs(four), errs(five), printed]));
"#
        );
        let Some(out) = run_host_script("placed", &body) else { return };
        let v: Value = serde_json::from_str(&out).unwrap();
        let expected = json!([
            [["s/lib", 2, ["own", "unmatched"]], ["s/lib-extra", 1, ["own"]]],
            [],
            [["s/lib", 1, ["own"]]],
            [["s/lib", 0, []]],
            [["s/lib", 1, ["unmatched"]]],
            [
                "C:/Users/runneradmin/AppData/Local/bitx/capsules/k/app/index.ts",
                "C:/Users/runneradmin/AppData/Local/bitx/capsules/k/node_modules/@ci/wrapper/index.d.ts",
                "D:/a/elsewhere/index.ts",
                "D:/a/elsewhere/index.ts"
            ]
        ]);
        assert_eq!(v, expected);
    }

    /// On Windows a Jest config's `moduleNameMapper` key `\.(jpg|png)$` (the defender jest-tester's base config has
    /// one) is "absolute" to `path.isAbsolute` - a path on the current drive. It's a regex, not a pattern bitx can't
    /// follow: the tests' key has the config's paths and the run is cached (it was uncacheable for every Windows Jest
    /// env). A driveless path still counts as one, and so does a pattern whose first segment exists at the drive's
    /// root, or that's under a dir, or on a share.
    #[test]
    fn a_windows_jest_configs_regex_keys_arent_paths_and_its_paths_still_count() {
        let Some(node) = crate::env_host::node_binary() else { return };
        let names = ["installCopy", "inside", "namedPathDigest", "driveRootRegex", "toolConfigInputs"];
        let mut script = String::from("const path = require('path').win32;\nconst fs = require('fs');\nlet capsulesRootReal;\nlet lockedInstall = false;\nconst LOCKFILES = [];\nconst localPackageDirs = new Map();\nconst MAX_NAMED_DIR_FILES = 2000;\n");
        for n in names {
            script.push_str(&host_function(n));
            script.push('\n');
        }
        script.push_str(
            r#"
const special = /[*?{}[\]$()|^+]/;
const atRoot = (p) => /^([a-z]:)?\\\$Recycle\.Bin$/i.test(p);
const options = {
  transformIgnorePatterns: ['[/\\\\]node_modules[/\\\\].+\\.(js|ts|cjs)$', '^.+\\.module\\.(css|sass|scss)$'],
  moduleNameMapper: { '\\.(jpg|jpeg|png|gif)$': 'C:\\env\\file-mock.js', '^.+\\.(css|sass|scss|less)$': 'C:\\env\\identity-obj-proxy.js' },
  setupFiles: ['\\setup\\polyfill.js'],
};
(async () => {
  const jest = await toolConfigInputs({ options }, undefined);
  const glob = await toolConfigInputs({ options: { roots: ['\\src\\**\\*.js'] } }, undefined);
  console.log(JSON.stringify({
    jest,
    glob: Object.keys(glob),
    regex: driveRootRegex('\\.(jpg|png)$', special, path, atRoot),
    slash: driveRootRegex('/.(jpg|png)$', special, path, atRoot),
    existing: driveRootRegex('\\$Recycle.Bin\\(x)', special, path, atRoot),
    under: driveRootRegex('\\src\\(x)', special, path, atRoot),
    unc: driveRootRegex('\\\\server\\share\\(x)', special, path, atRoot),
    drive: driveRootRegex('C:\\(x)', special, path, atRoot),
    plain: driveRootRegex('\\setup.js', special, path, atRoot),
    posix: driveRootRegex('\\.(jpg|png)$', special, require('path').posix, atRoot),
  }));
})();
"#,
        );
        let dir = std::env::temp_dir().join(format!("bitx-jest-regex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("check.cjs");
        std::fs::write(&file, script).unwrap();
        let out = std::process::Command::new(node).arg(&file).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
        // the regexes left out; the files it maps to and the driveless setup file keyed (missing here)
        assert_eq!(v["jest"], json!({ "files": { "C:\\env\\file-mock.js": "missing", "C:\\env\\identity-obj-proxy.js": "missing", "\\setup\\polyfill.js": "missing" } }), "{v}");
        assert_eq!(v["glob"], json!(["uncacheable"]), "a driveless glob under a dir is still one bitx can't follow");
        let flags: Vec<&Value> = ["regex", "slash", "existing", "under", "unc", "drive", "plain", "posix"].iter().map(|k| &v[*k]).collect();
        assert_eq!(flags, [true, true, false, false, false, false, false, false].map(Value::Bool).iter().collect::<Vec<_>>(), "{v}");
    }

    /// A TypeScript 5 compiler (`findCapsulePathForFile`: the capsule path a file starts with) finds the capsule of a
    /// file named by another path than its capsule's (here through a symlink, as Windows' short names and junctions
    /// do), returning the capsule's path as it was given; and each diagnostic it formats is recorded, until its
    /// project-references build starts.
    #[cfg(unix)]
    #[test]
    fn a_watched_compiler_finds_a_file_named_another_way_and_records_its_diagnostics() {
        let root = std::env::temp_dir().join(format!("bitx-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real/lib")).unwrap();
        std::fs::write(root.join("real/lib/index.ts"), "").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("linked")).unwrap();
        let body = format!(
            r#"
const compiler = {{
  findCapsulePathForFile(paths, fileName) {{ let f; for (const p of paths) if (fileName.startsWith(p) && (!f || p.length > f.length)) f = p; return f; }},
  handleDiagnosticError(diagnostic) {{ return `${{diagnostic.file.fileName}}(1,1): error TS1: x`; }},
  runTscBuild() {{ return 'built'; }},
}};
const watch = watchDiagnostics(compiler);
const again = watchDiagnostics(compiler) === watch;
const dirs = new Map([[{linked:?}, []]]);
const found = compiler.findCapsulePathForFile(dirs.keys(), {real:?});
const none = compiler.findCapsulePathForFile(dirs.keys(), '/nowhere/index.ts');
const text = compiler.handleDiagnosticError({{ file: {{ fileName: {real:?} }} }});
const recorded = [watch.reported.length, watch.reported[0].text === text];
// (a project-references build starts over: what an abandoned single-program run reported isn't its)
const built = compiler.runTscBuild();
console.log(JSON.stringify([again, found === {linked:?}, none === undefined, ...recorded, built, watch.reported.length, Object.keys(compiler).includes('bitxDiagnostics')]));
"#,
            linked = root.join("linked/lib").to_string_lossy(),
            real = root.join("real/lib/index.ts").canonicalize().unwrap().to_string_lossy(),
        );
        let out = run_host_script("watch", &body);
        let _ = std::fs::remove_dir_all(&root);
        let Some(out) = out else { return };
        assert_eq!(out, r#"[true,true,true,1,true,"built",0,false]"#);
    }

    /// A diagnostic whose file TypeScript names by another path than its capsule's (here the capsule's path goes through
    /// a symlink, as Windows' short names and junctions do) still reaches its component: never left on a row the builder
    /// drops (the dependent's, from another env), where it would vanish and the build pass.
    #[cfg(unix)]
    #[test]
    fn a_diagnostic_reaches_its_component_through_a_symlinked_capsule_path() {
        let root = std::env::temp_dir().join(format!("bitx-attribute-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real/lib")).unwrap();
        std::fs::create_dir_all(root.join("real/app")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("linked")).unwrap();
        let real_lib = root.join("real/lib").canonicalize().unwrap();
        let body = format!(
            "const lib = {{ path: {linked_lib:?}, component: comp('s/lib') }};\n\
             const app = {{ path: {linked_app:?}, component: comp('s/app') }};\n\
             const network = {{ graphCapsules: [lib, app], seedersCapsules: [lib] }};\n\
             const error = {real:?} + '/index.ts(2,9): error TS2322: Type string is not assignable to type number.';\n\
             const one = attributeDiagnostics({{ componentsResults: [{{ component: app.component, errors: [error] }}, {{ component: lib.component, errors: [] }}] }}, network);\n\
             const two = attributeDiagnostics({{ componentsResults: [{{ component: app.component, errors: [error] }}] }}, {{ graphCapsules: [app], seedersCapsules: [lib] }});\n\
             console.log(JSON.stringify([one.componentsResults.map((r) => r.errors.length), two.componentsResults.map((r) => r.errors.length)]));\n",
            linked_lib = root.join("linked/lib").to_string_lossy(),
            linked_app = root.join("linked/app").to_string_lossy(),
            real = real_lib.to_string_lossy(),
        );
        let out = run_host_script("attribute", &body);
        let _ = std::fs::remove_dir_all(&root);
        let Some(out) = out else { return };
        // moved to lib's row; and where lib has no row of its own, still kept (one error, never zero)
        assert_eq!(out, "[[0,1],[1]]");
    }

    /// A diagnostic in another component's capsule that the dependent's compile reported (a TypeScript compile
    /// type-checking the dependency's source through its package) stays on the dependent. Left out only when that
    /// component is of the dependent's own env (`ownEnv`: compiled in an earlier wave) and its own compile reported
    /// the same diagnostic.
    #[test]
    fn another_envs_diagnostic_stays_on_the_dependent_unless_its_own_compile_reported_it() {
        let body = r#"
const cap = (id) => ({ path: `/caps/${id}`, component: comp(`s/${id}`) });
const [lib, app] = [cap('lib'), cap('app')];
const network = { graphCapsules: [lib, app], seedersCapsules: [app] };
const error = "/caps/lib/index.ts(2,23): error TS5097: An import path can only end with a '.ts' extension.";
const result = () => ({ componentsResults: [{ component: app.component, errors: [error] }] });
const opts = { realpath: () => undefined };
const kept = attributeDiagnostics(result(), network, opts);
const reported = attributeDiagnostics(result(), network, { ...opts, reportedOn: new Map([['s/lib', new Set([error])]]) });
const other = attributeDiagnostics(result(), network, { ...opts, reportedOn: new Map([['s/lib', new Set(['another'])]]) });
const reportedOn = new Map([['s/lib', new Set([error])]]);
const otherEnv = attributeDiagnostics(result(), network, { ...opts, reportedOn, ownEnv: new Set(['s/app']) });
const ownEnv = attributeDiagnostics(result(), network, { ...opts, reportedOn, ownEnv: new Set(['s/app', 's/lib']) });
console.log(JSON.stringify([kept, reported, other, otherEnv, ownEnv].map((r) => r.componentsResults.map((row) => row.errors.length))));
"#;
        let Some(out) = run_host_script("other-env", body) else { return };
        // (left out only for a component of the task's own env compiled in an earlier wave: another env's stays, as in
        // legacy, whatever its own compile reported)
        assert_eq!(out, "[[1],[0],[1],[1],[0]]");
    }

    /// A dependency compiled only for its declarations, rebuilt by the build's compile (a project reference), is reported
    /// once: an error its own compile recorded (the build has it from that compile) leaves its row and the dependent's
    /// of its own env;
    /// one it didn't report stays on its row, as legacy's compile task has its row; one in the task's own component's file
    /// goes to that component. A diagnostic in its files that no row has, and that its compile recorded, isn't printed
    /// again.
    #[test]
    fn a_compile_only_dependencys_errors_are_reported_once() {
        let body = r#"
const cap = (id) => ({ path: `/caps/${id}`, component: comp(`s/${id}`) });
const [lib, app] = [cap('lib'), cap('app')];
const network = { graphCapsules: [lib, app], seedersCapsules: [app] };
const libError = "/caps/lib/index.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.";
const libNew = "/caps/lib/index.ts(4,1): error TS2304: Cannot find name 'y'.";
const appError = "/caps/app/index.ts(3,1): error TS2304: Cannot find name 'x'.";
const otherLib = "/caps/lib/other.ts(2,1): error TS2551: Property 'b' does not exist.";
const state = () => ({ compileOnly: new Set(['s/lib']), dependencyErrors: new Map([['s/lib', [libError]]]), compilingDependencies: false });
const opts = { realpath: () => undefined };
const r = setAsideCompileOnly({ componentsResults: [{ component: lib.component, errors: [libError, appError, libNew] }, { component: app.component, errors: [libError, otherLib] }] }, network, state(), opts);
const rows = r.componentsResults.map((row) => [bare(row.component.id), row.errors.length]);
const clean = setAsideCompileOnly({ componentsResults: [{ component: lib.component, errors: [libError] }, { component: app.component, errors: [] }] }, network, state(), opts).componentsResults.length;
const unchanged = setAsideCompileOnly({ componentsResults: [{ component: lib.component, errors: [libError] }] }, network, { ...state(), compilingDependencies: true }, opts).componentsResults.length;
const printed = [];
placeReportedDiagnostics({ componentsResults: [{ component: app.component, errors: [] }] }, network, [{ text: libError, fileName: '/caps/lib/index.ts' }, { text: otherLib, fileName: '/caps/lib/other.ts' }], { ...opts, compileOnly: state(), print: (t) => printed.push(t) });
const envState = () => ({ ...state(), dependencyEnvs: new Map([['s/lib', 'node']]) });
const onApp = (envId) => setAsideCompileOnly({ componentsResults: [{ component: app.component, errors: [libError] }] }, network, envState(), { ...opts, envId }).componentsResults[0].errors.length;
console.log(JSON.stringify({ rows, clean, unchanged, printed: printed.length, sameEnv: onApp('node'), otherEnv: onApp('react') }));
"#;
        let Some(out) = run_host_script("compile-only", body) else { return };
        // (on a dependent of the dependency's own env it's left out; on another env's dependent it stays, as legacy's
        // builder fails the row a compiler pinned it on)
        assert_eq!(out, r#"{"rows":[["s/app",2],["s/lib",1]],"clean":1,"unchanged":1,"printed":1,"sameEnv":0,"otherEnv":1}"#);
    }

    /// A capsule's project reference to a dependency capsule that has no tsconfig (its env's compiler isn't
    /// TypeScript's: a no-op compiler copying sources for Node's type stripping) is dropped: TypeScript stops the
    /// whole compile on it ("TS5083: Cannot read file"). References to a tsconfig that's there stay (by its dir: as
    /// its file).
    #[test]
    fn a_reference_to_a_capsule_without_a_tsconfig_is_dropped() {
        let root = std::env::temp_dir().join(format!("bitx-refs-{}", uuid::Uuid::new_v4().simple()));
        for d in ["app", "ts-lib", "plain-lib", "esm-lib"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("ts-lib/tsconfig.json"), "{}").unwrap();
        std::fs::write(root.join("esm-lib/tsconfig.esm.json"), "{}").unwrap();
        let refs = |r: &[&str]| r.iter().map(|p| serde_json::json!({ "path": root.join(p).to_string_lossy() })).collect::<Vec<_>>();
        let config = serde_json::json!({ "compilerOptions": { "composite": true }, "references": refs(&["ts-lib", "plain-lib", "esm-lib/tsconfig.esm.json", "missing/tsconfig.json"]) });
        std::fs::write(root.join("app/tsconfig.json"), config.to_string()).unwrap();
        std::fs::write(root.join("ts-lib/tsconfig.build.json"), serde_json::json!({ "references": refs(&["ts-lib"]) }).to_string()).unwrap();
        let body = format!(
            "const root = {root:?};\n\
             const changed = settleReferences(['app', 'ts-lib', 'plain-lib'].map((d) => path.join(root, d)));\n\
             const app = JSON.parse(fs.readFileSync(path.join(root, 'app/tsconfig.json'), 'utf8'));\n\
             const rel = (f) => path.relative(root, f).split(path.sep).join('/');\n\
             console.log(JSON.stringify([changed.map(rel), app.references.map((r) => rel(r.path)), app.compilerOptions]));\n",
            root = root.to_string_lossy(),
        );
        let out = run_host_script("refs", &body);
        let _ = std::fs::remove_dir_all(&root);
        let Some(out) = out else { return };
        assert_eq!(out, r#"[["app/tsconfig.json","ts-lib/tsconfig.build.json"],["ts-lib/tsconfig.json","esm-lib/tsconfig.esm.json"],{"composite":true}]"#);
    }

    /// Whether the TypeScript pre-build found a dependency's tsconfig when it wrote its dependent's (it writes them all
    /// at once: a race) doesn't show in the dependent's capsule - its files are its tasks' cache key. Both outcomes
    /// end as the same file, byte for byte, in the pre-build's own format.
    #[test]
    fn a_capsules_references_are_the_same_whichever_tsconfig_the_pre_build_found_first() {
        let root = std::env::temp_dir().join(format!("bitx-refs-race-{}", uuid::Uuid::new_v4().simple()));
        for d in ["found", "not-yet", "lib"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("lib/tsconfig.json"), "{}").unwrap();
        let lib = root.join("lib");
        // (legacy's pre-build: JSON.stringify(tsconfig, undefined, 2), the dependency's tsconfig or its dir)
        let written = |reference: &Path| serde_json::to_string_pretty(&serde_json::json!({ "compilerOptions": { "composite": true }, "references": [{ "path": reference.to_string_lossy() }] })).unwrap();
        std::fs::write(root.join("found/tsconfig.json"), written(&lib.join("tsconfig.json"))).unwrap();
        std::fs::write(root.join("not-yet/tsconfig.json"), written(&lib)).unwrap();
        let body = format!("console.log(JSON.stringify(settleReferences(['found', 'not-yet'].map((d) => path.join({root:?}, d))).length));\n", root = root.to_string_lossy());
        let out = run_host_script("refs-race", &body);
        let (found, not_yet) = (std::fs::read_to_string(root.join("found/tsconfig.json")).unwrap(), std::fs::read_to_string(root.join("not-yet/tsconfig.json")).unwrap());
        let _ = std::fs::remove_dir_all(&root);
        let Some(out) = out else { return };
        assert_eq!(out, "1", "only the reference by dir is rewritten");
        assert_eq!(not_yet, found);
        assert_eq!(found, written(&lib.join("tsconfig.json")));
    }

    /// The end of a pipeline in which a task failed or threw says it failed (legacy's builder says "Succeeded"
    /// whatever its tasks did); the next pipeline starts clean.
    #[test]
    fn a_pipeline_with_a_failed_task_ends_failed() {
        let mut failed = false;
        let lines = [
            "Running build pipeline using 2 environment(s), total 3 tasks",
            "✔ (1/3) [Aspect: CoreExporter] Completed successfully in 1ms",
            "✖ env: x/react-env, task \"teambit.compilation/compiler:TypescriptCompile\" has failed",
            "⚠ env: x/react-env, task \"teambit.defender/tester:VitestTest\" has skipped due to \"teambit.compilation/compiler:TypescriptCompile\" failure",
            "✔ Running build pipeline using 2 environment(s), total 3 tasks. Succeeded in 3s",
            "Running snap pipeline using 1 environment(s), total 1 tasks",
            "✔ Running snap pipeline using 1 environment(s), total 1 tasks. Succeeded in 1s",
        ];
        let shown: Vec<String> = lines.iter().map(|l| pipeline_line(l, &mut failed)).collect();
        assert_eq!(shown[4], "✖ Running build pipeline using 2 environment(s), total 3 tasks. Failed in 3s");
        assert_eq!(shown[6], lines[6]);
        assert_eq!(&shown[..4], &lines[..4]);
    }

    #[test]
    fn a_blank_error_still_says_why() {
        assert_eq!(error_text(&json!("\u{1b}[31mbad\u{1b}[0m")), "bad");
        for blank in [json!(""), json!("  "), Value::Null] {
            assert!(error_text(&blank).contains("without an error message"), "{blank}");
        }
    }

    #[test]
    fn idle_timeout_values() {
        assert_eq!(parse_idle_timeout(None, true), Some(Duration::from_secs(900)));
        assert_eq!(parse_idle_timeout(None, false), Some(Duration::from_secs(1800)));
        assert_eq!(parse_idle_timeout(Some("10"), true), Some(Duration::from_secs(600)));
        assert_eq!(parse_idle_timeout(Some("90s"), true), Some(Duration::from_secs(90)));
        assert_eq!(parse_idle_timeout(Some("2m"), true), Some(Duration::from_secs(120)));
        assert_eq!(parse_idle_timeout(Some("0"), true), None);
        assert_eq!(parse_idle_timeout(Some("soon"), true), Some(Duration::from_secs(900)));
    }

    /// CPU used by the host or any process it started is progress - new workers included, exited ones not counted
    /// against it; a sliver of CPU (the runtime's timers) isn't.
    #[test]
    fn cpu_liveness_counts_the_whole_tree() {
        let mut l = CpuLiveness { pid: None, last: HashMap::from([(1, 1000), (2, 500)]), checked: std::time::Instant::now(), every: Duration::from_secs(5) };
        // nothing used
        assert!(!l.saw(HashMap::from([(1, 1000), (2, 500)])));
        // under the threshold
        assert!(!l.saw(HashMap::from([(1, 1010), (2, 510)])));
        // a child working while the host is still
        assert!(l.saw(HashMap::from([(1, 1010), (2, 900)])));
        // the child exits, a new worker starts and works
        assert!(l.saw(HashMap::from([(1, 1010), (3, 200)])));
        // the worker exits: nothing used since
        assert!(!l.saw(HashMap::from([(1, 1010)])));
        // no pid: never progress (a sample can't be taken)
        assert!(!l.progressed());
    }

    /// A quiet host busy on the CPU (a long compile or test run printing nothing) isn't stopped, though it's silent
    /// for well past the idle time; its result comes through.
    #[test]
    fn a_quiet_host_using_cpu_is_waited_for() {
        if !crate::env_aspects::cpu_liveness() {
            return;
        }
        // a busy child of the host: CPU on a process the host started, the host itself asleep
        let mut child = Command::new("sh")
            .args(["-c", "yes > /dev/null & p=$!; sleep 4; kill $p; echo done"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let activity = Watch::default();
        let rx = read_lines(child.stdout.take().unwrap());
        let idle = Some(Duration::from_millis(1500));
        let mut cpu = CpuLiveness::new(Some(child.id()), idle);
        assert_eq!(next_line(&rx, &activity, idle, &mut cpu).unwrap().as_deref(), Some("done\n"));
        let _ = child.wait();
    }

    /// A host that says what it's doing, then waits on something that never comes (Bit's runtime importing an env
    /// bit.cloud can't serve): stopped once it has been silent for the idle time, naming its last status.
    #[test]
    fn a_silent_host_is_stopped_with_what_it_was_doing() {
        let mut child = Command::new("sh")
            .args(["-c", "echo 'BITX_STATUS importing 1 components to load aspects from the workspace' >&2; sleep 30"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let activity = Watch::default();
        let a = activity.clone();
        let err = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(|l| l.ok()) {
                a.lock().unwrap().saw(&line);
            }
        });
        let rx = read_lines(child.stdout.take().unwrap());
        let start = std::time::Instant::now();
        let mut cpu = CpuLiveness::new(Some(child.id()), Some(Duration::from_secs(1)));
        let e = next_line(&rx, &activity, Some(Duration::from_secs(1)), &mut cpu).unwrap_err();
        let _ = child.kill();
        let _ = child.wait();
        assert!(start.elapsed() < Duration::from_secs(10), "stopped after the idle time, not the host's sleep");
        let idle = e.downcast_ref::<HostIdle>().expect("a HostIdle error");
        assert_eq!(idle.status.as_deref(), Some("importing 1 components to load aspects from the workspace"));
        let msg = e.to_string();
        assert!(msg.contains("used no CPU for 1s") && msg.contains("importing 1 components") && msg.contains("bitx install"), "{msg}");
    }

    /// Output keeps the host alive (a long task printing as it goes); its lines and its exit come through.
    #[test]
    fn a_host_that_prints_is_waited_for() {
        // (Windows: Git's sh can take over a second to start on a CI runner - a longer limit, and still printing for
        // longer than it)
        let (tries, idle) = if cfg!(windows) { (8, 3000) } else { (3, 1200) };
        let mut child = Command::new("sh")
            .args(["-c", &format!("for i in $(seq {tries}); do echo working >&2; sleep 0.5; done; echo done")])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let activity = Watch::default();
        let a = activity.clone();
        let err = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(|l| l.ok()) {
                a.lock().unwrap().saw(&line);
            }
        });
        let rx = read_lines(child.stdout.take().unwrap());
        let idle = Some(Duration::from_millis(idle));
        let mut cpu = CpuLiveness::new(None, idle);
        assert_eq!(next_line(&rx, &activity, idle, &mut cpu).unwrap().as_deref(), Some("done\n"));
        assert_eq!(next_line(&rx, &activity, idle, &mut cpu).unwrap(), None);
        let _ = child.wait();
    }

    /// A copy the build makes is a node of its store named as pnpm names a peer variant (its hashed form when another
    /// copy has the plain name), one entry of the store whatever its package.json says: a version that isn't semver (a
    /// git or `file:` dependency's `1.0.0/../../../../x`) has its path characters escaped, and a name that isn't a
    /// package name is refused.
    #[test]
    fn a_made_copys_node_is_a_pnpm_variant_inside_the_store() {
        assert_eq!(super::made_node("@ci/ui", "@ci/ui@1.0.0(@types/ci-react@18.0.0)", None).unwrap(), "@ci+ui@1.0.0_@types+ci-react@18.0.0");
        assert_eq!(super::made_node("@ci/wrap", "@ci/wrap@1.0.0(@ci/self@1.0.0(@types/ci-react@18.0.0))", None).unwrap(), "@ci+wrap@1.0.0_@ci+self@1.0.0_@types+ci-react@18.0.0_");
        let hashed = super::made_node("@ci/ui", "@ci/ui@1.0.0(@types/ci-react@18.0.0)", Some("made 1 a")).unwrap();
        let (head, hash) = hashed.rsplit_once('_').unwrap();
        assert!(head.starts_with("@ci+ui@1.0.0") && hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "{hashed}");
        assert_ne!(hashed, super::made_node("@ci/ui", "@ci/ui@1.0.0(@types/ci-react@18.0.0)", Some("made 1 b")).unwrap(), "another copy, another name");
        for version in ["1.0.0/../../../../x", "../../x", "/etc", "1.0.0\\..\\..\\x"] {
            for by in [None, Some("made 1 c")] {
                let node = super::made_node("@ci/ui", &format!("@ci/ui@{version}"), by).unwrap();
                assert_eq!(std::path::Path::new(&node).components().count(), 1, "{version}: {node}");
                assert!(!node.contains(['/', '\\']), "{version}: {node}");
            }
        }
        for name in ["..", "../x", "@ci/../../x", "@ci/ui/../../x", "/abs", "@ci", "a\\..\\b", "", "x/y"] {
            assert!(super::made_node(name, &format!("{name}@1.0.0"), None).is_err(), "{name}");
        }
    }

    /// What a made copy holds is told by the paths in the build root: the same in another build root, another for
    /// another binding.
    #[test]
    fn a_made_copys_mark_is_its_bindings_wherever_the_build_root_is() {
        let mark = |root: &str, types: &str| {
            let root = std::path::Path::new(root);
            let held = [("@types/ci-react".to_string(), root.join(format!("node_modules/.pnpm/@types+ci-react@{types}/node_modules/@types/ci-react")))];
            super::made_mark(root, &root.join("node_modules/.pnpm/@ci+ui@1.0.0/node_modules/@ci/ui"), &held)
        };
        assert_eq!(mark("/one/root", "18.0.0"), mark("/another/root", "18.0.0"));
        assert_ne!(mark("/one/root", "18.0.0"), mark("/one/root", "19.0.0"));
        // a path in Windows' other forms (`\\?\`, `\`) is the same path
        let root = std::path::Path::new("/one/root");
        let ui = "/one/root/node_modules/.pnpm/@ci+ui@1.0.0/node_modules/@ci/ui";
        let types = "/one/root/node_modules/.pnpm/@types+ci-react@18.0.0/node_modules/@types/ci-react";
        let verbatim = |p: &str| PathBuf::from(format!(r"\\?\{}", p.replace('/', "\\")));
        let held = [("@types/ci-react".to_string(), verbatim(types))];
        assert_eq!(super::made_mark(root, &verbatim(ui), &held), mark("/one/root", "18.0.0"));
    }

    /// Declarations' imports, references and augmentations - not what their comments mention.
    #[test]
    fn type_refs_reads_declarations_not_comments() {
        let dir = std::env::temp_dir().join(format!("bitx-type-refs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("package.json"), r#"{ "name": "x", "types": "dist/index.d.ts" }"#).unwrap();
        std::fs::write(
            dir.join("dist/index.d.ts"),
            "/// <reference types=\"node\" />\n/** @example import { x } from 'in-jsdoc'; */\n// import 'in-line-comment';\nimport type { A } from '@scope/a/sub';\nexport * from \"b\";\ndeclare module 'c' {}\nexport type D = import('d').D;\nexport declare const s = \"from 'in-a-string-is-kept-loosely'\";\n",
        )
        .unwrap();
        std::fs::write(dir.join("dist/index.spec.d.ts"), "import 'in-a-spec';\n").unwrap();
        std::fs::write(dir.join("dist/source.ts"), "import 'in-a-source';\n").unwrap();
        let refs = super::type_refs(&dir);
        for name in ["@types/node", "node", "@scope/a", "@types/scope__a", "b", "@types/b", "c", "d"] {
            assert!(refs.contains(name), "{name}: {refs:?}");
        }
        for name in ["in-jsdoc", "in-line-comment", "in-a-spec", "in-a-source"] {
            assert!(!refs.contains(name), "{name}: {refs:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
