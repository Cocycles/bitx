//! A component's resolved package tree (`dependenciesGraphRef`, legacy's DependenciesGraph schema 2.0),
//! recorded on snap so an install of that version (bitx's, legacy's, Ripple's) gets exactly what the workspace
//! resolved and tested, with no fresh resolution.
//!
//! What legacy puts in a component's graph (pnpm `calcDependenciesGraph` with root components: the component's
//! importer plus its env's root importer, filtered from the workspace lockfile, converted by
//! lockfile-deps-graph-converter's `convertLockfileToGraph`):
//! - the root edge (`.`): the component's dev packages (`lifecycle: "dev"`, its importer's devDependencies - external
//!   dev component dependencies, the env's package when it isn't a workspace component), then what its injected
//!   package depends on (`"runtime"`): runtime packages, its peers as resolved, and its component dependencies -
//!   workspace components (prod and dev, its env excepted) with specifier `*`, external ones at their version.
//!   Each `{ name, specifier, id, lifecycle, optional }`;
//! - every node those reach, and every node the env's root reaches (the env's package and its env.jsonc peers):
//!   an edge per node with dependencies or a peer suffix (`{ id, neighbours: [{ id, optional }], attr: { pkgId,
//!   transitivePeerDependencies } }`), and a package per package id (legacy's pick: bundledDependencies, cpu,
//!   deprecated, engines, hasBin, libc, os, peerDependencies, peerDependenciesMeta, resolution);
//! - the workspace components among them as injected packages at their version (`pkg@1.2.0`, a snap's
//!   `0.0.0-<hash>`) with a peer suffix, their own dependencies as neighbours, and a package entry of their peers and
//!   `component: { name, scope }` (no resolution: they're installed from their own versions);
//! - the component itself left out (its own entry and any edge back to it, through a cycle);
//! - the lockfile settings and overrides it was resolved under.
//!
//! Built here from bitx's installed resolution, once per snap: `.bitx-graph.json` (every node's dependencies,
//! the root and peer versions, integrities), each package's package.json for its lockfile attributes (read once),
//! and the components' Versions for what each depends on.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rayon::prelude::*;
use serde_json::{json, Map, Value};

use crate::models::ComponentId;

/// What a workspace component depends on, as its injected package and its importer (from its Version).
#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub id: ComponentId,
    /// the version its graph records it at (a snap's `0.0.0-<hash>`)
    pub version: String,
    pub package_name: String,
    pub root_dir: String,
    /// (name, specifier)
    pub runtime: Vec<(String, String)>,
    pub dev: Vec<(String, String)>,
    /// (name, range)
    pub peers: Vec<(String, String)>,
    /// (package name, version, dev): component dependencies
    pub components: Vec<(String, String, bool)>,
    /// the env's package name when the env is a component dependency (never injected as one)
    pub env_package: Option<String>,
    /// what the env's root holds: the env's package (an external env) and its peers, (name, version)
    pub env_root: Vec<(String, String)>,
    /// the env root's importer in a pnpm lockfile (`node_modules/.bit_roots/<env>`), when legacy installed
    pub env_root_dir: Option<String>,
}

impl Manifest {
    /// What a Version records: its dependency-resolver data (packages and components with their lifecycle,
    /// the env among them), else its dependency fields.
    pub fn from_version(v: &Value, id: ComponentId, version: String, package_name: String, root_dir: String) -> Self {
        let mut m = Manifest { id, version, package_name, root_dir, ..Default::default() };
        let env = v["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.envs/envs").and_then(|e| e["data"]["id"].as_str().map(String::from));
        let data = v["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["name"] == "teambit.dependencies/dependency-resolver")
            .and_then(|e| e["data"]["dependencies"].as_array().cloned());
        match data {
            Some(deps) => {
                for d in deps {
                    let version = d["version"].as_str().unwrap_or("*").to_string();
                    let lifecycle = d["lifecycle"].as_str().unwrap_or("runtime");
                    if d["__type"] == "component" {
                        let Some(pkg) = d["packageName"].as_str() else { continue };
                        let bare = d["id"].as_str().map(|i| i.rsplit_once('@').map(|(b, _)| b).unwrap_or(i).to_string());
                        if bare.is_some() && bare == env {
                            m.env_package = Some(pkg.to_string());
                        }
                        m.components.push((pkg.to_string(), version, lifecycle == "dev"));
                    } else if let Some(name) = d["id"].as_str() {
                        match lifecycle {
                            "dev" => m.dev.push((name.to_string(), version)),
                            "peer" => m.peers.push((name.to_string(), version)),
                            _ => m.runtime.push((name.to_string(), version)),
                        }
                    }
                }
            }
            None => {
                let pairs = |k: &str| -> Vec<(String, String)> { v[k].as_object().into_iter().flatten().map(|(n, r)| (n.clone(), r.as_str().unwrap_or("*").to_string())).collect() };
                m.runtime = pairs("packageDependencies");
                m.dev = pairs("devPackageDependencies");
                m.peers = pairs("peerPackageDependencies");
                for (key, dev) in [("dependencies", false), ("devDependencies", true)] {
                    for d in v[key].as_array().into_iter().flatten() {
                        if let Some(pkg) = d["packageName"].as_str() {
                            m.components.push((pkg.to_string(), d["id"]["version"].as_str().unwrap_or("*").to_string(), dev));
                        }
                    }
                }
            }
        }
        m
    }
}

/// A component version as its graph records it: a snap's hash as `0.0.0-<hash>` (legacy snapToSemver).
pub fn graph_version(version: &str) -> String {
    if crate::hash::is_hash(version) {
        format!("0.0.0-{version}")
    } else {
        version.to_string()
    }
}

/// Whether `node_modules/.bitx-graph.json` describes the tree as installed now: bitx's install wrote it, and no pnpm
/// install (legacy's) ran since - pnpm writes `.modules.yaml` and `.pnpm/lock.yaml` on every install, bitx neither,
/// and a later pnpm install leaves bitx's file behind with the versions it replaced.
fn bitx_graph_is_current(nm: &Path) -> bool {
    let mtime = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(graph) = mtime(nm.join(crate::install::GRAPH_FILE)) else { return false };
    [nm.join(".modules.yaml"), nm.join(".pnpm").join("lock.yaml")].into_iter().filter_map(mtime).all(|pnpm| pnpm <= graph)
}

/// The graph `bitx install` resolved, shared by every component of a snap.
pub struct InstalledGraph {
    root: PathBuf,
    /// `.pnpm` directory name → node id
    by_dir: HashMap<String, String>,
    /// node id → its dependencies (node ids), as installed
    nodes: HashMap<String, Vec<String>>,
    /// package name → the node at the workspace root
    roots: HashMap<String, String>,
    /// package name → the version the workspace resolves it to as a peer
    peer_versions: HashMap<String, String>,
    /// package id (`name@version`) → integrity
    integrity: HashMap<String, String>,
    /// importer directory → name → node: what each project resolves (from a pnpm-lock.yaml, when legacy installed)
    importers: HashMap<String, HashMap<String, String>>,
    /// package id → its pnpm-lock.yaml entry (when legacy installed): the attributes as legacy reads them
    lock_packages: HashMap<String, Value>,
    /// the pnpm-lock.yaml's importers, snapshots and `bit` block (when legacy installed)
    lock: Value,
    /// packages legacy's lockfile records as built (`bit.depsRequiringBuild`)
    requires_build: HashSet<String>,
    /// package id → its lockfile attributes (from the installed package.json), read once
    attrs: Mutex<HashMap<String, Value>>,
    /// `.pnpm` directory → (node id, dependency directories): nodes the installed graph doesn't list, read once
    dirs: Mutex<HashMap<String, (Option<String>, Vec<String>)>>,
    /// package id → the tarball URL bit.lock records for it (one off the registry's standard path)
    tarballs: HashMap<String, String>,
    /// the registry's published `dist.integrity` of `name@version` (None: unknown), for the entries recorded with a
    /// tarball on a private host (see [`portable_resolution`])
    published: Option<PublishedIntegrity>,
    /// package id → why its graph entries are recorded without their source ([`InstalledGraph::unportable`])
    unportable: Mutex<BTreeMap<String, String>>,
}

/// The registry's published integrity of `(name, version)`, when it can say.
pub type PublishedIntegrity = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// A workspace component as an injected package: its node and what it depends on.
#[derive(Debug, Clone)]
struct Injected {
    /// `pkg@version`, before its peer suffix
    key: String,
    /// (name, specifier, node key) - node keys of other injected components are their `key`s until renamed
    deps: Vec<(String, String, String)>,
    /// peer names it has resolved (its own peers that are installed)
    peers: BTreeSet<String>,
    package: Value,
}

/// Everything a snap's graphs share: the injected workspace components, each node's transitive peers.
pub struct Composer<'a> {
    g: &'a InstalledGraph,
    manifests: HashMap<String, Manifest>,
    /// per env root (a pnpm lockfile's `.bit_roots/<env>` importer, where legacy injects every component and resolves
    /// their peers; None: the workspace's own resolution)
    contexts: HashMap<Option<String>, Ctx>,
    /// node → peer names its dependencies need from above (pnpm `transitivePeerDependencies`)
    transitive: HashMap<String, BTreeSet<String>>,
}

/// The injected workspace components as one env root has them.
struct Ctx {
    /// package name → injected component (None: a dependency it has isn't installed)
    injected: HashMap<String, Option<Injected>>,
    /// injected key → id with its peer suffix
    injected_id: HashMap<String, String>,
    /// injected key → its transitive peers
    transitive: HashMap<String, BTreeSet<String>>,
}

/// Transitive peers to a fixed point (cycles converge): what a node's dependencies peer-depend on, and need from
/// above, that it doesn't provide itself (a dependency of that name) or take as its own peer. `known`: what's
/// computed already for nodes outside `deps`.
fn transitive_peers(
    deps: &BTreeMap<String, Vec<String>>,
    own_peers: &dyn Fn(&str) -> Option<BTreeSet<String>>,
    known: &HashMap<String, BTreeSet<String>>,
) -> HashMap<String, BTreeSet<String>> {
    let name_of = |id: &str| crate::install::parse_node_id(id).map(|(n, _)| n).unwrap_or_default();
    let peers: HashMap<&String, BTreeSet<String>> = deps.keys().chain(deps.values().flatten()).map(|n| (n, own_peers(n).unwrap_or_default())).collect();
    let mut transitive: HashMap<String, BTreeSet<String>> = HashMap::new();
    loop {
        let mut changed = false;
        for (id, ds) in deps {
            let mut s: BTreeSet<String> = BTreeSet::new();
            for d in ds {
                if let Some(p) = peers.get(d) {
                    s.extend(p.iter().cloned());
                }
                if let Some(t) = transitive.get(d).or_else(|| known.get(d)) {
                    s.extend(t.iter().cloned());
                }
            }
            for d in ds {
                s.remove(&name_of(d));
            }
            if let Some(p) = peers.get(id) {
                s.retain(|n| !p.contains(n));
            }
            s.remove(&name_of(id));
            if transitive.get(id) != Some(&s) {
                if s.is_empty() && !transitive.contains_key(id) {
                    continue;
                }
                transitive.insert(id.clone(), s);
                changed = true;
            }
        }
        if !changed {
            return transitive;
        }
    }
}

impl InstalledGraph {
    /// `None` when the workspace wasn't installed by bitx (an isolated layout).
    pub fn load(root: &Path) -> Option<Self> {
        if !root.join("node_modules").join(".pnpm").is_dir() {
            return None;
        }
        let nm = root.join("node_modules");
        let mut graph: Value = if bitx_graph_is_current(&nm) {
            std::fs::read(nm.join(crate::install::GRAPH_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
        } else {
            crate::progress::log("deps graph: node_modules was installed by pnpm after bitx's install: reading pnpm-lock.yaml");
            Value::Null
        };
        // a workspace legacy installed (pnpm): its lockfile is the installed graph
        let mut importers = HashMap::new();
        let mut lock_packages: HashMap<String, Value> = HashMap::new();
        let mut lock = Value::Null;
        if graph.is_null() {
            if let Some((nodes, imps, packages, raw)) = crate::install::pnpm_lock::installed_graph(root) {
                lock = raw;
                let roots: Map<String, Value> = imps.get(".").into_iter().flatten().map(|(k, v)| (k.clone(), json!(v))).collect();
                let integrity: Map<String, Value> = packages.iter().filter_map(|(k, p)| p["resolution"]["integrity"].as_str().map(|i| (k.clone(), json!(i)))).collect();
                graph = json!({ "nodes": nodes, "roots": roots, "integrity": integrity });
                importers = imps;
                lock_packages = packages;
            }
        }
        let by_dir = graph["nodes"].as_object().into_iter().flatten().map(|(id, _)| (crate::install::node_dir(id), id.clone())).collect();
        let nodes = graph["nodes"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, d)| (id.clone(), d.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()))
            .collect();
        let strings = |v: &Value| -> HashMap<String, String> { v.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect() };
        let packages = crate::workspace::manifest::read_packages(root).unwrap_or(Value::Null);
        let mut integrity = strings(&graph["integrity"]);
        for (id, p) in packages["resolved"].as_object().into_iter().flatten() {
            if let Some(i) = p["integrity"].as_str() {
                integrity.entry(id.clone()).or_insert_with(|| i.to_string());
            }
        }
        for (id, i) in strings(&packages["integrity"]) {
            integrity.entry(id).or_insert(i);
        }
        let tarballs = packages["resolved"].as_object().into_iter().flatten().filter_map(|(id, p)| Some((pkg_id(id).to_string(), p["tarball"].as_str()?.to_string()))).collect();
        Some(InstalledGraph {
            root: root.to_path_buf(),
            by_dir,
            nodes,
            roots: strings(&graph["roots"]),
            peer_versions: strings(&graph["peers"]),
            integrity,
            importers,
            lock_packages,
            requires_build: lock["bit"]["depsRequiringBuild"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect(),
            lock,
            attrs: Mutex::new(HashMap::new()),
            dirs: Mutex::new(HashMap::new()),
            tarballs,
            published: None,
            unportable: Mutex::new(BTreeMap::new()),
        })
    }

    /// Where the registry's published integrity comes from (the workspace's configured registry), to check the entries
    /// recorded with a tarball on a private host against: without it they're checked against nothing.
    pub fn check_integrity_with(&mut self, published: PublishedIntegrity) {
        self.published = Some(published);
    }

    /// The packages the snap's graphs record without their source (`name@version (why)`, sorted): a machine-local or
    /// unstable one - a git or tarball URL, a private registry mirror's `_external` copy, bytes the registry doesn't
    /// publish under the name and version. Importers resolve them from their own registry.
    pub fn unportable(&self) -> Vec<String> {
        self.unportable.lock().unwrap().iter().map(|(k, why)| format!("{k} ({why})")).collect()
    }

    /// Whether some installed package has no integrity on record (an install before bitx kept them with the graph).
    pub fn lacks_integrity(&self) -> bool {
        self.nodes.is_empty() || self.nodes.keys().any(|n| !self.integrity.contains_key(pkg_id(n)))
    }

    /// Integrities from elsewhere (the components' stored graphs), for packages without one.
    pub fn add_integrity(&mut self, more: impl IntoIterator<Item = (String, String)>) {
        for (k, v) in more {
            self.integrity.entry(k).or_insert(v);
        }
    }

    /// The `.pnpm` directory a link resolves to.
    fn node_dir_of(link: &Path) -> Option<String> {
        let real = crate::platform::canonicalize(link).ok()?;
        let parts: Vec<String> = real.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
        let i = parts.iter().position(|p| p == ".pnpm")?;
        parts.get(i + 1).cloned()
    }

    /// Whether `name` is installed for the component as a link outside the package store: Bit's core aspects linked
    /// from its runtime (legacy leaves them out of components' manifests too), a local directory. Not a graph node.
    fn linked_outside_store(&self, root_dir: &str, name: &str) -> bool {
        [self.root.join(root_dir).join("node_modules").join(name), self.root.join("node_modules").join(name)]
            .iter()
            .find(|l| std::fs::symlink_metadata(l).is_ok())
            .and_then(|l| crate::platform::canonicalize(l).ok())
            .is_some_and(|real| !real.components().any(|c| c.as_os_str() == ".pnpm"))
            // (Bit's own packages, never installed for a component: legacy overrides them to "-")
            || name == "@teambit/legacy"
            || name == "@teambit/harmony"
    }

    /// The packages linked into a component's own node_modules from the package store: (name, node).
    fn own_links(&self, root_dir: &str) -> Vec<(String, String)> {
        let nm = self.root.join(root_dir).join("node_modules");
        let mut out = Vec::new();
        for e in std::fs::read_dir(&nm).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with('.') {
                continue;
            }
            let names: Vec<String> = if n.starts_with('@') {
                std::fs::read_dir(e.path()).into_iter().flatten().flatten().map(|x| format!("{n}/{}", x.file_name().to_string_lossy())).collect()
            } else {
                vec![n]
            };
            for name in names {
                if let Some(id) = Self::node_dir_of(&nm.join(&name)).and_then(|d| self.id_of(&d)) {
                    out.push((name, id));
                }
            }
        }
        out.sort();
        out
    }

    /// The node a component resolves `name` to: its own nested link, else the workspace root's.
    fn resolve(&self, root_dir: &str, name: &str) -> Option<String> {
        // (a pnpm lockfile: what the component's importer has, else the root's)
        if !self.importers.is_empty() {
            if let Some(id) = self.importers.get(root_dir).and_then(|i| i.get(name)).or_else(|| self.roots.get(name)) {
                return Some(id.clone());
            }
        }
        let dir = [self.root.join(root_dir).join("node_modules").join(name), self.root.join("node_modules").join(name)].iter().find_map(|l| Self::node_dir_of(l));
        match dir {
            Some(d) => self.id_of(&d),
            None => self.roots.get(name).cloned(),
        }
    }

    /// A node's id: the installed graph's (peer variants included), else `name@version` from its package.json.
    fn id_of(&self, dir: &str) -> Option<String> {
        if let Some(id) = self.by_dir.get(dir) {
            return Some(id.clone());
        }
        self.node(dir).0
    }

    /// A node's dependencies: the installed graph's, else the links next to its package.
    fn deps_of(&self, id: &str) -> Vec<String> {
        if let Some(d) = self.nodes.get(id) {
            return d.clone();
        }
        let dir = crate::install::node_dir(id);
        self.node(&dir).1.iter().filter_map(|d| self.id_of(d)).collect()
    }

    fn node(&self, dir: &str) -> (Option<String>, Vec<String>) {
        if let Some(n) = self.dirs.lock().unwrap().get(dir) {
            return n.clone();
        }
        let n = (self.read_id(dir), self.read_deps(dir));
        self.dirs.lock().unwrap().insert(dir.to_string(), n.clone());
        n
    }

    fn read_id(&self, dir: &str) -> Option<String> {
        let nm = self.root.join("node_modules").join(".pnpm").join(dir).join("node_modules");
        // the package is the entry that isn't a link (scoped: one level down)
        for e in std::fs::read_dir(&nm).ok()?.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let candidates: Vec<PathBuf> = if name.starts_with('@') { std::fs::read_dir(&p).ok()?.flatten().map(|x| x.path()).collect() } else { vec![p] };
            for c in candidates {
                if std::fs::symlink_metadata(&c).is_ok_and(|m| !m.file_type().is_symlink()) {
                    let pj: Value = serde_json::from_slice(&std::fs::read(c.join("package.json")).ok()?).ok()?;
                    return Some(format!("{}@{}", pj["name"].as_str()?, pj["version"].as_str()?));
                }
            }
        }
        None
    }

    /// A node's dependencies (`.pnpm` directories): the links next to its package.
    fn read_deps(&self, dir: &str) -> Vec<String> {
        let nm = self.root.join("node_modules").join(".pnpm").join(dir).join("node_modules");
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&nm) else { return out };
        for e in rd.flatten() {
            let p = e.path();
            let entries: Vec<PathBuf> = if e.file_name().to_string_lossy().starts_with('@') {
                std::fs::read_dir(&p).map(|r| r.flatten().map(|x| x.path()).collect()).unwrap_or_default()
            } else {
                vec![p]
            };
            for c in entries {
                if std::fs::symlink_metadata(&c).is_ok_and(|m| m.file_type().is_symlink()) {
                    if let Some(d) = Self::node_dir_of(&c).filter(|d| d != dir) {
                        out.push(d);
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// A package's lockfile attributes, in legacy's field order (buildPackages' pick): bundledDependencies,
    /// cpu, deprecated, engines, hasBin, libc, os, peerDependencies, peerDependenciesMeta, resolution.
    fn attributes(&self, id: &str) -> Value {
        let pkg_id = pkg_id(id).to_string();
        if let Some(a) = self.attrs.lock().unwrap().get(&pkg_id) {
            return a.clone();
        }
        let name = crate::install::parse_node_id(&pkg_id).map(|(n, _)| n).unwrap_or_default();
        // (a pnpm lockfile's entry has the package.json fields legacy picks: no bin field, `hasBin` itself)
        if let Some(entry) = self.lock_packages.get(&pkg_id) {
            let mut pj = entry.clone();
            if pj["hasBin"] == true {
                pj["bin"] = json!("-");
            }
            let mut a = package_attributes(&pj, self.integrity.get(&pkg_id).map(String::as_str));
            // (the lockfile's resolution as is: a tarball URL with its integrity; a directory's dropped)
            if entry["resolution"].is_object() && entry["resolution"]["type"] != "directory" {
                a["resolution"] = entry["resolution"].clone();
            }
            if self.requires_build.contains(&pkg_id) {
                a["requiresBuild"] = json!(true);
            }
            self.make_portable(&pkg_id, &mut a);
            self.attrs.lock().unwrap().insert(pkg_id, a.clone());
            return a;
        }
        let pj: Value = std::fs::read(self.root.join("node_modules").join(".pnpm").join(crate::install::node_dir(id)).join("node_modules").join(&name).join("package.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let mut a = package_attributes(&pj, self.integrity.get(&pkg_id).map(String::as_str));
        // (the tarball bit.lock pinned it to: judged like a lockfile's)
        if let (Some(t), Some(r)) = (self.tarballs.get(&pkg_id), a.get_mut("resolution").and_then(|r| r.as_object_mut())) {
            r.insert("tarball".into(), json!(t));
        }
        self.make_portable(&pkg_id, &mut a);
        self.attrs.lock().unwrap().insert(pkg_id, a.clone());
        a
    }

    /// A package's resolution as another machine can use it ([`portable_resolution`]); why not, recorded.
    fn make_portable(&self, pkg_id: &str, a: &mut Value) {
        let Some((name, version)) = crate::install::parse_node_id(pkg_id) else { return };
        // (a git or tarball URL's package, or a directory's, isn't recorded at all: see `Composer::graph`)
        if unrecorded_version(&version) {
            return;
        }
        let published = |n: &str, v: &str| self.published.as_ref().and_then(|p| p(n, v));
        if let Some(why) = portable_resolution(&name, &version, a, &published) {
            self.unportable.lock().unwrap().insert(pkg_id.to_string(), why);
        }
    }

    /// A package's peer names (optional ones too).
    fn peer_names(&self, id: &str) -> BTreeSet<String> {
        self.attributes(id)["peerDependencies"].as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect()
    }

    /// A platform-specific package (pnpm records it as an optional dependency).
    fn platform_specific(&self, id: &str) -> bool {
        let a = self.attributes(id);
        a["os"].is_array() || a["cpu"].is_array() || a["libc"].is_array()
    }

    /// The version the workspace resolves `name` to as a peer.
    fn peer_version(&self, name: &str, root: Option<&str>) -> Option<String> {
        if let Some((_, v)) = root.and_then(|r| self.importers.get(r)?.get(name)).and_then(|id| crate::install::parse_node_id(id)) {
            return Some(v);
        }
        self.peer_versions.get(name).cloned().or_else(|| self.roots.get(name).and_then(|n| crate::install::parse_node_id(n)).map(|(_, v)| v))
    }

    /// What a snap's graphs share, for the workspace components `manifests` (every one, at the version its graphs
    /// record): the injected components and every node's transitive peers, computed once.
    pub fn composer(&self, manifests: Vec<Manifest>) -> Composer<'_> {
        let manifests: HashMap<String, Manifest> = manifests.into_iter().map(|m| (m.package_name.clone(), m)).collect();
        // every package's attributes, read once up front in parallel (their peers are needed below)
        let all: Vec<&String> = self.nodes.keys().collect();
        all.par_iter().for_each(|n| {
            self.attributes(n);
        });
        let deps: BTreeMap<String, Vec<String>> = self.nodes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut transitive = transitive_peers(&deps, &|n| Some(self.peer_names(n)), &HashMap::new());
        // (legacy installed: the lockfile records each snapshot's transitive peers)
        for (id, snap) in self.lock["snapshots"].as_object().into_iter().flatten() {
            if self.nodes.contains_key(id) {
                let t: BTreeSet<String> = snap["transitivePeerDependencies"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
                if t.is_empty() {
                    transitive.remove(id);
                } else {
                    transitive.insert(id.clone(), t);
                }
            }
        }
        // the env roots the components are injected in (each component's graph is its env root's)
        let roots: BTreeSet<Option<String>> = manifests.values().map(|m| m.env_root_dir.clone().filter(|d| self.importers.contains_key(d))).collect();
        let contexts: HashMap<Option<String>, Ctx> = roots
            .into_par_iter()
            .map(|ctx| {
                // each workspace component as an injected package (its peers from the env root)
                // (legacy installed: each one as the env root's lockfile entry has it - its dependencies, peer suffix and
                // transitive peers exactly as legacy reads them)
                let from_lock: HashMap<String, (Injected, String, BTreeSet<String>)> =
                    manifests.par_iter().filter_map(|(pkg, m)| Some((pkg.clone(), self.inject_from_lock(m, &manifests, ctx.as_deref()?)?))).collect();
                let injected: HashMap<String, Option<Injected>> = manifests
                    .par_iter()
                    .map(|(pkg, m)| (pkg.clone(), from_lock.get(pkg).map(|(i, _, _)| i.clone()).or_else(|| self.inject(m, &manifests, ctx.as_deref()))))
                    .collect();
                let deps: BTreeMap<String, Vec<String>> = injected.values().flatten().map(|i| (i.key.clone(), i.deps.iter().map(|(_, _, k)| k.clone()).collect())).collect();
                let peers_of: HashMap<&String, &BTreeSet<String>> = injected.values().flatten().map(|i| (&i.key, &i.peers)).collect();
                let own = |n: &str| peers_of.get(&n.to_string()).map(|p| (*p).clone()).or_else(|| Some(self.peer_names(n)));
                let mut t = transitive_peers(&deps, &own, &transitive);
                for (i, _, tp) in from_lock.values() {
                    t.insert(i.key.clone(), tp.clone());
                }
                // an injected component's id: its version and the peers it gets from above (its own and its
                // dependencies'), flat (`dedupePeers`), each at the version the root resolves it to
                let injected_id: HashMap<String, String> = injected
                    .values()
                    .flatten()
                    .map(|i| {
                        if let Some((_, id, _)) = from_lock.get(package_of(&i.key)) {
                            return (i.key.clone(), id.clone());
                        }
                        let names: BTreeSet<&String> = i.peers.iter().chain(t.get(&i.key).into_iter().flatten()).collect();
                        let suffix: String = names.into_iter().filter_map(|n| self.peer_version(n, ctx.as_deref()).map(|v| format!("({n}@{v})"))).collect();
                        (i.key.clone(), format!("{}{suffix}", i.key))
                    })
                    .collect();
                (ctx, Ctx { injected, injected_id, transitive: t })
            })
            .collect();
        Composer { g: self, manifests, contexts, transitive }
    }

    /// A workspace component as legacy's lockfile has it injected in the env root `root` (`pkg@file:<dir>(peers)`):
    /// its dependencies (specifiers from its own importer), its id at its version (`file:` refs replaced by the
    /// components' versions, like legacy's replaceFileVersion) and its transitive peers.
    fn inject_from_lock(&self, m: &Manifest, manifests: &HashMap<String, Manifest>, root: &str) -> Option<(Injected, String, BTreeSet<String>)> {
        let r = self.lock["importers"][root]["dependencies"][&m.package_name]["version"].as_str()?;
        let snap = self.lock["snapshots"].get(format!("{}@{r}", m.package_name))?;
        let replace = |s: &str| -> String {
            let mut out = s.to_string();
            for (name, other) in manifests {
                let needle = format!("{name}@file:");
                while let Some(i) = out.find(&needle) {
                    let rest = &out[i + needle.len()..];
                    let end = rest.find(['(', ')', '\'', '"']).unwrap_or(rest.len());
                    out = format!("{}{name}@{}{}", &out[..i], other.version, &rest[end..]);
                }
            }
            out
        };
        let importer = &self.lock["importers"][&m.root_dir];
        let spec_of = |name: &str| ["dependencies", "optionalDependencies", "devDependencies"].iter().find_map(|s| importer[*s][name]["specifier"].as_str().map(String::from));
        let key = format!("{}@{}", m.package_name, m.version);
        let mut deps: Vec<(String, String, String)> = Vec::new();
        for section in ["dependencies", "optionalDependencies"] {
            for (name, dep) in snap[section].as_object().into_iter().flatten() {
                let Some(dep) = dep.as_str() else { continue };
                if dep.starts_with("link:") {
                    continue;
                }
                let id = if let Some(other) = dep.starts_with("file:").then(|| manifests.get(name)).flatten() {
                    format!("{name}@{}", other.version)
                } else if dep.starts_with("file:") {
                    continue;
                } else if dep.starts_with(|c: char| c.is_ascii_digit()) {
                    format!("{name}@{dep}")
                } else {
                    dep.to_string()
                };
                let spec = if dep.starts_with("file:") { "*".to_string() } else { spec_of(name).unwrap_or_else(|| "*".into()) };
                deps.push((name.clone(), spec, id));
            }
        }
        deps.sort_by(|a, b| a.0.cmp(&b.0));
        let suffix = r.find('(').map(|i| replace(&r[i..])).unwrap_or_default();
        let peers: BTreeSet<String> = m.peers.iter().map(|(n, _)| n.clone()).collect();
        let transitive = snap["transitivePeerDependencies"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
        let mut package = Map::new();
        if !m.peers.is_empty() {
            package.insert("peerDependencies".into(), Value::Object(m.peers.iter().map(|(n, r)| (n.clone(), Value::String(r.clone()))).collect()));
        }
        package.insert("component".into(), json!({ "name": m.id.name, "scope": m.id.scope }));
        let id = format!("{key}{suffix}");
        Some((Injected { key, deps, peers, package: Value::Object(package) }, id, transitive))
    }

    /// A workspace component as its injected package: its runtime packages, its peers as installed, and its
    /// component dependencies (workspace ones as their injected keys). None when a dependency isn't installed.
    fn inject(&self, m: &Manifest, manifests: &HashMap<String, Manifest>, root: Option<&str>) -> Option<Injected> {
        let key = format!("{}@{}", m.package_name, m.version);
        let mut deps: Vec<(String, String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let missing = |name: &str| {
            crate::progress::log(&format!("deps graph: {}: {name} isn't installed for it (no graph)", m.package_name));
        };
        for (name, spec) in &m.runtime {
            if seen.insert(name.clone()) && !manifests.contains_key(name) {
                let Some(id) = self.resolve(&m.root_dir, name) else {
                    if self.linked_outside_store(&m.root_dir, name) {
                        continue;
                    }
                    missing(name);
                    return None;
                };
                deps.push((name.clone(), spec.clone(), id));
            }
        }
        let mut peers = BTreeSet::new();
        for (name, range) in &m.peers {
            // a peer that isn't installed isn't an error (pnpm leaves it missing)
            if seen.insert(name.clone()) {
                if let Some(id) = root.and_then(|r| self.importers.get(r)?.get(name).cloned()).or_else(|| self.resolve(&m.root_dir, name)) {
                    let spec = m.env_root.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap_or_else(|| range.clone());
                    deps.push((name.clone(), spec, id));
                    peers.insert(name.clone());
                }
            }
        }
        for (pkg, version, dev) in &m.components {
            if *pkg == m.package_name || m.env_package.as_deref() == Some(pkg.as_str()) || !seen.insert(pkg.clone()) {
                continue;
            }
            match manifests.get(pkg) {
                // a workspace component: injected, at its version (prod and dev alike)
                Some(other) => deps.push((pkg.clone(), "*".into(), format!("{pkg}@{}", other.version))),
                // an external component's package, installed: a runtime one only (a dev one is the importer's)
                None if !dev => {
                    let Some(id) = self.resolve(&m.root_dir, pkg) else {
                        if self.linked_outside_store(&m.root_dir, pkg) {
                            continue;
                        }
                        missing(pkg);
                        return None;
                    };
                    deps.push((pkg.clone(), version.clone(), id));
                }
                None => {}
            }
        }
        deps.sort_by(|a, b| a.0.cmp(&b.0));
        let mut package = Map::new();
        if !m.peers.is_empty() {
            package.insert("peerDependencies".into(), Value::Object(m.peers.iter().map(|(n, r)| (n.clone(), Value::String(r.clone()))).collect()));
        }
        package.insert("component".into(), json!({ "name": m.id.name, "scope": m.id.scope }));
        Some(Injected { key, deps, peers, package: Value::Object(package) })
    }
}

impl Composer<'_> {
    /// The id a node key stands for: an injected component's with its peer suffix, any other as is.
    fn id(&self, ctx: &Ctx, key: &str) -> String {
        ctx.injected_id.get(key).cloned().unwrap_or_else(|| key.to_string())
    }

    /// The serialized graph of the workspace component `package_name`, or `None` unless every package it reaches
    /// is installed.
    pub fn graph(&self, package_name: &str) -> Option<Vec<u8>> {
        let m = self.manifests.get(package_name)?;
        let root = m.env_root_dir.clone().filter(|d| self.g.importers.contains_key(d));
        let ctx = self.contexts.get(&root)?;
        let Some(me) = ctx.injected.get(package_name).and_then(|i| i.as_ref()) else { return None };
        let g = self.g;
        // the root edge: the importer's dev packages, then what the injected package depends on
        let mut dev: Vec<(String, String, String)> = Vec::new();
        let seen_runtime: HashSet<&str> = me.deps.iter().map(|(n, _, _)| n.as_str()).collect();
        let mut seen = seen_runtime.clone();
        for (name, spec) in &m.dev {
            if !self.manifests.contains_key(name) && seen.insert(name) {
                let Some(id) = g.resolve(&m.root_dir, name) else {
                    if g.linked_outside_store(&m.root_dir, name) {
                        continue;
                    }
                    crate::progress::log(&format!("deps graph: {package_name}: its dev package {name} isn't installed (no graph)"));
                    return None;
                };
                dev.push((name.clone(), spec.clone(), id));
            }
        }
        for (pkg, version, is_dev) in &m.components {
            if *is_dev && !self.manifests.contains_key(pkg) && seen.insert(pkg) {
                let Some(id) = g.resolve(&m.root_dir, pkg) else {
                    if g.linked_outside_store(&m.root_dir, pkg) {
                        continue;
                    }
                    crate::progress::log(&format!("deps graph: {package_name}: its dev component {pkg} isn't installed (no graph)"));
                    return None;
                };
                dev.push((pkg.clone(), version.clone(), id));
            }
        }
        // (legacy installed: the component importer's devDependencies, as legacy reads them)
        if let Some(lock_dev) = g.lock["importers"][&m.root_dir]["devDependencies"].as_object().filter(|_| root.is_some()) {
            dev = lock_dev
                .iter()
                .filter_map(|(name, d)| {
                    let r = d["version"].as_str()?;
                    if r.starts_with("link:") || r.starts_with("file:") || seen_runtime.contains(name.as_str()) {
                        return None;
                    }
                    let id = if r.starts_with(|c: char| c.is_ascii_digit()) { format!("{name}@{r}") } else { r.to_string() };
                    Some((name.clone(), d["specifier"].as_str().unwrap_or("*").to_string(), id))
                })
                .collect();
        }
        dev.sort_by(|a, b| a.0.cmp(&b.0));
        // (bitx installed: what the install linked into the component's own node_modules beyond what its Version
        // declares - an app's own pins, a peer it gets at another version - as legacy's importer lists every package
        // its install gives the component)
        let mut runtime: Vec<(String, String, String)> = me.deps.clone();
        let own_links = if g.lock.is_null() { g.own_links(&m.root_dir) } else { Vec::new() };
        if g.lock.is_null() {
            for (name, id) in &own_links {
                if seen.insert(name.as_str()) {
                    let spec = crate::install::parse_node_id(id).map(|(_, v)| v).unwrap_or_else(|| "*".into());
                    runtime.push((name.clone(), spec, id.clone()));
                }
            }
            runtime.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let mut root_neighbours: Vec<Value> = Vec::new();
        for (deps, lifecycle) in [(&dev, "dev"), (&runtime, "runtime")] {
            for (name, spec, key) in deps {
                root_neighbours.push(json!({ "name": name, "specifier": spec, "id": self.id(ctx, key), "lifecycle": lifecycle, "optional": false }));
            }
        }
        // every node reached, in legacy's order (filterLockfileByImporters: depth first from each start, a stack - the
        // last dependency first): from the component's own dependencies, then from the env's root (where its own
        // injected package leads to its component dependencies, and is left out itself)
        let mut starts: Vec<String> = Vec::new();
        let lock_importer = |dir: &str| -> Option<Vec<String>> {
            let imp = g.lock["importers"].get(dir)?;
            let mut out = Vec::new();
            for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (name, d) in imp[section].as_object().into_iter().flatten() {
                    let Some(r) = d["version"].as_str() else { continue };
                    if r.starts_with("link:") {
                        continue;
                    }
                    if r.starts_with("file:") {
                        // (a workspace component: the root's own injected package is the component itself)
                        if *name == m.package_name {
                            out.push(me.key.clone());
                        }
                        continue;
                    }
                    out.push(if r.starts_with(|c: char| c.is_ascii_digit()) { format!("{name}@{r}") } else { r.to_string() });
                }
            }
            Some(out)
        };
        match (root.as_deref().and_then(|_| lock_importer(&m.root_dir)), root.as_deref().and_then(lock_importer)) {
            (Some(own), Some(env)) => {
                starts.extend(own);
                starts.extend(env);
            }
            _ => {
                starts.extend(dev.iter().chain(&runtime).map(|(_, _, k)| k.clone()));
                for (name, _) in &m.env_root {
                    if !self.manifests.contains_key(name) {
                        let in_root = root.as_deref().and_then(|r| g.importers.get(r)?.get(name).cloned());
                        if let Some(id) = in_root.or_else(|| g.resolve(&m.root_dir, name)).or_else(|| g.roots.get(name).cloned()) {
                            starts.push(id);
                        }
                    }
                }
            }
        }
        let mut order: Vec<String> = Vec::new();
        let mut reached: HashSet<String> = HashSet::new();
        for s in starts {
            let mut stack = vec![s];
            while let Some(k) = stack.pop() {
                if !reached.insert(k.clone()) {
                    continue;
                }
                let Some(next) = self.neighbours(ctx, &k) else {
                    crate::progress::log(&format!("deps graph: {package_name}: its dependency {k} has a package that isn't installed (no graph)"));
                    return None;
                };
                stack.extend(next);
                // (its own injected package: what it leads to only)
                if k != me.key {
                    order.push(k);
                }
            }
        }
        // (a component with no dependencies of its own still has its env's root - legacy records that graph too;
        // only one with neither has none)
        if root_neighbours.is_empty() && order.is_empty() {
            return None;
        }
        let mut edges: Vec<Value> = Vec::new();
        let mut packages: Map<String, Value> = Map::new();
        for k in &order {
            let id = self.id(ctx, k);
            let pkg = pkg_id(&id).to_string();
            // (legacy installed: a snapshot's optionalDependencies are the optional neighbours)
            let lock_optional: Option<HashSet<String>> = g.lock["snapshots"].get(k).map(|snap| {
                snap["optionalDependencies"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, r)| r.as_str().map(|r| if r.starts_with(|c: char| c.is_ascii_digit()) { format!("{name}@{r}") } else { r.to_string() }))
                    .collect()
            });
            let mut neighbours: Vec<(bool, String)> = self
                .neighbours(ctx, k)?
                .into_iter()
                // (a cycle back to this component: its own entry is left out, and the edges to it)
                .filter(|n| *n != me.key)
                .map(|n| {
                    let optional = match lock_optional.as_ref() {
                        Some(o) => o.contains(&n),
                        None => !self.is_injected(&n) && g.platform_specific(&n),
                    };
                    (optional, self.id(ctx, &n))
                })
                .collect();
            // non-optional dependencies first (a snapshot's dependencies, then its optionalDependencies)
            neighbours.sort_by(|a, b| a.0.cmp(&b.0));
            if !neighbours.is_empty() || pkg != id {
                let mut edge = Map::new();
                edge.insert("id".into(), json!(id));
                edge.insert("neighbours".into(), Value::Array(neighbours.into_iter().map(|(optional, id)| json!({ "id": id, "optional": optional })).collect()));
                let mut attr = Map::new();
                if pkg != id {
                    attr.insert("pkgId".into(), json!(pkg));
                }
                if let Some(t) = ctx.transitive.get(k).or_else(|| self.transitive.get(k)).filter(|t| !t.is_empty()) {
                    attr.insert("transitivePeerDependencies".into(), json!(t));
                }
                if !attr.is_empty() {
                    edge.insert("attr".into(), Value::Object(attr));
                }
                edges.push(Value::Object(edge));
            }
            if !packages.contains_key(&pkg) {
                let p = match ctx.injected.get(package_of(k)).and_then(|i| i.as_ref()).filter(|_| self.is_injected(k)) {
                    Some(i) => i.package.clone(),
                    None => {
                        let mut a = g.attributes(k);
                        // (an installed version of a workspace component is still the component, as legacy marks it)
                        if let Some(other) = self.manifests.get(package_of(k)) {
                            a["component"] = json!({ "name": other.id.name, "scope": other.id.scope });
                            if let Some(rb) = a.as_object_mut().and_then(|o| o.shift_remove("requiresBuild")) {
                                a["requiresBuild"] = rb;
                            }
                        }
                        a
                    }
                };
                packages.insert(pkg, lockfile_key_order(p));
            }
        }
        edges.push(json!({ "id": ".", "neighbours": root_neighbours }));
        let mut graph = json!({ "schemaVersion": "2.0", "packages": packages, "edges": edges });
        // a git repository's or a tarball URL's package, a directory's: not recorded (machine-local, or what it points
        // to moves). The component's own dependency on one goes from the root edge too - the importer resolves the
        // spec the component declares; another package's keeps naming it, for the importer to resolve
        let version_of = |id: &str| crate::install::parse_node_id(pkg_id(id)).map(|(_, v)| v).unwrap_or_default();
        for k in graph["packages"].as_object().into_iter().flatten().map(|(k, _)| k).filter(|k| crate::install::remote::is_remote_version(&version_of(k))) {
            g.unportable.lock().unwrap().insert(k.clone(), "a git or tarball URL: importers resolve the spec declared for it".into());
        }
        crate::install::drop_local_entries(&mut graph);
        crate::install::drop_graph_entries(&mut graph, &|id| crate::install::remote::is_remote_version(&version_of(id)), false);
        if let Some(root) = graph["edges"].as_array_mut().and_then(|e| e.iter_mut().find(|e| e["id"] == ".")).and_then(|e| e["neighbours"].as_array_mut()) {
            root.retain(|n| !n["id"].as_str().is_some_and(|id| crate::install::remote::is_remote_version(&version_of(id))));
        }
        if g.lock.is_null() {
            // bitx's own resolution: the settings and overrides legacy's lockfile has for it
            graph["lockfileSettings"] = json!({ "autoInstallPeers": true, "dedupePeers": true, "excludeLinksFromLockfile": true, "injectWorkspacePackages": true });
            graph["overrides"] = json!({ "@teambit/legacy@*": "-", "@teambit/harmony@*": "-" });
        } else {
            // legacy's lockfile: its own, in serialize()'s order (DependenciesGraph's constructor: the readPackage
            // hooks' checksum without overrides stands for their overrides, and isn't kept)
            let checksum = g.lock["pnpmfileChecksum"].as_str();
            let overrides = g.lock["overrides"].as_object().filter(|o| !o.is_empty()).cloned();
            let hooks_only = checksum == Some("bit-1") && overrides.is_none();
            if let Some(c) = checksum.filter(|_| !hooks_only) {
                graph["pnpmfileChecksum"] = json!(c);
            }
            if g.lock["settings"].is_object() {
                graph["lockfileSettings"] = g.lock["settings"].clone();
            }
            if hooks_only {
                graph["overrides"] = json!({ "@teambit/legacy@*": "-", "@teambit/harmony@*": "-" });
            } else if let Some(o) = overrides {
                graph["overrides"] = Value::Object(o);
            }
        }
        serde_json::to_vec(&graph).ok()
    }

    /// Whether a node key is a workspace component's injected package (not an installed version of it).
    fn is_injected(&self, key: &str) -> bool {
        self.manifests.get(package_of(key)).is_some_and(|m| key == format!("{}@{}", m.package_name, m.version))
    }

    /// A node's dependencies (keys): an injected component's, or the installed node's. None for an injected
    /// component with a dependency that isn't installed.
    fn neighbours(&self, ctx: &Ctx, key: &str) -> Option<Vec<String>> {
        match ctx.injected.get(package_of(key)) {
            Some(i) if self.is_injected(key) => Some(i.as_ref()?.deps.iter().map(|(_, _, k)| k.clone()).collect()),
            _ => {
                let mut d = self.g.deps_of(key);
                // (a lockfile's snapshot order kept: its dependencies, then its optionalDependencies)
                if self.g.lock.is_null() {
                    d.sort();
                }
                Some(d)
            }
        }
    }
}

/// `name@1.0.0(peer@2)` → `name@1.0.0`
fn pkg_id(id: &str) -> &str {
    crate::install::peers::split_node_id(id).0
}

/// `name@1.0.0(…)` → `name`
fn package_of(id: &str) -> &str {
    let base = pkg_id(id);
    let at = if let Some(rest) = base.strip_prefix('@') { rest.find('@').map(|i| i + 1) } else { base.find('@') };
    at.map_or(base, |i| &base[..i])
}

/// A package's attributes with their keys as legacy's lockfile reader (pnpm's engine, @pnpm/napi readLockfile)
/// gives them, whatever the source: peer maps sorted by name (as pnpm writes a lockfile), a resolution's
/// `tarball` before its `integrity`.
fn lockfile_key_order(mut p: Value) -> Value {
    for key in ["peerDependencies", "peerDependenciesMeta"] {
        if let Some(m) = p.get_mut(key).and_then(|v| v.as_object_mut()) {
            m.sort_keys();
        }
    }
    if let Some(r) = p.get_mut("resolution").and_then(|v| v.as_object_mut()) {
        if let Some(t) = r.shift_remove("tarball") {
            let rest = std::mem::take(r);
            r.insert("tarball".into(), t);
            r.extend(rest);
        }
    }
    p
}

/// A version a stored graph doesn't record: a git repository's or a tarball URL's (what it points to moves, or is
/// another machine's to reach), a workspace directory's (`file:`, `link:`).
fn unrecorded_version(version: &str) -> bool {
    crate::install::remote::is_remote_version(version) || crate::install::is_local_version(version)
}

/// Hosts whose tarball URLs every machine can download from: npm's public registry (or what stands in for it) and
/// Bit's.
fn portable_host(host: &str) -> bool {
    let of = |u: &str| crate::install::npm_config::host_of(u);
    let npm = crate::install::npm_config::npm_registry();
    let bit = crate::install::registry::bit_registry();
    Some(host.to_string()) == of(&npm) || Some(host.to_string()) == of(&bit) || host == "registry.npmjs.org" || host == "registry.yarnpkg.com"
}

/// Why a recorded tarball URL is no source another machine can install from by name and version, if it isn't: a git
/// host's archive, or a private registry mirror's copy of something outside npm (its `_external` path).
fn unstable_tarball(url: &str) -> Option<&'static str> {
    let host = crate::install::npm_config::host_of(url).unwrap_or_default();
    let path = url.split_once("://").map_or(url, |(_, r)| r);
    if host == "codeload.github.com" || ((host == "github.com" || host == "gitlab.com" || host == "bitbucket.org") && ["/tarball/", "/archive/", "/-/archive/", "/get/"].iter().any(|p| path.contains(p))) {
        return Some("its tarball is a git host's archive");
    }
    if path.contains("/_external/") {
        return Some("its tarball is a private registry mirror's `_external` copy, not the published package");
    }
    None
}

/// A registry package's recorded `resolution` made portable - what an install on another machine, through another
/// registry, can use (a graph is stored with the component's version, and installed wherever it's imported):
/// - a tarball URL only on a public registry's host (npm's, Bit's); one on a private host is left out (the importer
///   downloads from the registry it's configured with), its integrity kept - when the configured registry publishes
///   that integrity for the name and version (asked through `published`, only for such entries: bitx's install checked
///   every other against the registry it came from);
/// - no resolution at all for a source that's machine-local or unstable (a git host's archive, a private registry
///   mirror's `_external` copy) or bytes the registry doesn't publish under the name and version: the importer resolves
///   `name@version` from its registry, as legacy does an entry without a resolution (`getPkgsToResolve`), and bitx one
///   without an integrity.
///
/// Why the resolution went, when it did.
fn portable_resolution(name: &str, version: &str, a: &mut Value, published: &dyn Fn(&str, &str) -> Option<String>) -> Option<String> {
    let r = a.get_mut("resolution")?.as_object_mut()?;
    let tarball = r.get("tarball").and_then(Value::as_str)?.to_string();
    if let Some(why) = unstable_tarball(&tarball) {
        a.as_object_mut()?.shift_remove("resolution");
        return Some(why.to_string());
    }
    let host = crate::install::npm_config::host_of(&tarball).unwrap_or_default();
    if portable_host(&host) {
        return None;
    }
    let recorded = r.get("integrity").and_then(Value::as_str).map(String::from);
    let why = match (&recorded, recorded.as_ref().and(published(name, version))) {
        (None, _) => Some(format!("recorded as a tarball on {host} without an integrity")),
        (Some(i), Some(p)) if *i != p => Some(format!("its integrity isn't the one the registry publishes ({p}): {host}'s copy")),
        _ => None,
    };
    match why {
        Some(why) => {
            a.as_object_mut()?.shift_remove("resolution");
            Some(why)
        }
        None => {
            r.shift_remove("tarball");
            None
        }
    }
}

/// A package.json's lockfile attributes in legacy's order, with its integrity as the resolution.
fn package_attributes(pj: &Value, integrity: Option<&str>) -> Value {
    let mut a = Map::new();
    for key in ["bundledDependencies", "cpu", "deprecated", "engines"] {
        if let Some(v) = pj.get(key).filter(|v| !v.is_null() && v.as_object().is_none_or(|o| !o.is_empty())) {
            a.insert(key.into(), v.clone());
        }
    }
    if pj["bin"].is_object() || pj["bin"].is_string() {
        a.insert("hasBin".into(), json!(true));
    }
    for key in ["libc", "os", "peerDependencies", "peerDependenciesMeta"] {
        if let Some(v) = pj.get(key).filter(|v| !v.is_null() && v.as_object().is_none_or(|o| !o.is_empty())) {
            a.insert(key.into(), v.clone());
        }
    }
    if let Some(i) = integrity {
        a.insert("resolution".into(), json!({ "integrity": i }));
    }
    Value::Object(a)
}

#[cfg(test)]
mod key_order_tests {
    use super::*;

    /// The keys as legacy's lockfile reader gives them: peers sorted by name, the resolution's tarball first.
    #[test]
    fn package_attributes_have_lockfile_key_order() {
        let p = json!({
            "peerDependencies": { "react": "^19.0.0", "vitest": "^3.1.1", "@testing-library/react": "^16.0.0" },
            "peerDependenciesMeta": { "vitest": { "optional": true }, "@types/react": { "optional": true } },
            "resolution": { "integrity": "sha512-abc", "tarball": "https://registry.example.com/x/-/x-1.0.0.tgz" },
        });
        let out = lockfile_key_order(p);
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&out["peerDependencies"]), ["@testing-library/react", "react", "vitest"]);
        assert_eq!(keys(&out["peerDependenciesMeta"]), ["@types/react", "vitest"]);
        assert_eq!(keys(&out["resolution"]), ["tarball", "integrity"]);
        assert_eq!(keys(&out), ["peerDependencies", "peerDependenciesMeta", "resolution"]);
        assert_eq!(keys(&lockfile_key_order(json!({ "resolution": { "integrity": "sha512-abc" } }))["resolution"]), ["integrity"]);
    }

    /// What a stored graph keeps of a recorded resolution: a public registry's tarball as is; a private host's tarball
    /// left out, its integrity kept while the registry publishes it; no resolution for a git archive, a mirror's
    /// `_external` copy, a private host's copy of other bytes, or a private tarball without an integrity.
    #[test]
    fn a_resolution_is_recorded_portable() {
        let published = |_: &str, v: &str| (v == "1.0.0").then(|| "sha512-npm".to_string());
        let run = |res: Value, version: &str| {
            let mut a = json!({ "engines": { "node": ">=8" }, "resolution": res });
            let why = portable_resolution("pkg", version, &mut a, &published);
            (a, why)
        };
        // (no tarball: as recorded)
        assert_eq!(run(json!({ "integrity": "sha512-npm" }), "1.0.0"), (json!({ "engines": { "node": ">=8" }, "resolution": { "integrity": "sha512-npm" } }), None));
        // a public registry's tarball: kept (an odd file name the standard path wouldn't find)
        let npm = json!({ "tarball": "https://registry.npmjs.org/pkg/-/pkg-1.0.0-x.tgz", "integrity": "sha512-npm" });
        assert_eq!(run(npm.clone(), "1.0.0").0["resolution"], npm);
        // a private host's tarball of the published bytes: the integrity alone
        let (a, why) = run(json!({ "tarball": "https://mirror.example.com/api/npm/pkg/-/pkg-1.0.0.tgz", "integrity": "sha512-npm" }), "1.0.0");
        assert_eq!((a["resolution"].clone(), why), (json!({ "integrity": "sha512-npm" }), None));
        // ...the registry can't say (offline, or it doesn't have the package): the integrity alone too
        let (a, why) = run(json!({ "tarball": "https://mirror.example.com/api/npm/pkg/-/pkg-2.0.0.tgz", "integrity": "sha512-other" }), "2.0.0");
        assert_eq!((a["resolution"].clone(), why), (json!({ "integrity": "sha512-other" }), None));
        // ...of other bytes than the registry publishes: no resolution
        let (a, why) = run(json!({ "tarball": "https://mirror.example.com/api/npm/pkg/-/pkg-1.0.0.tgz", "integrity": "sha512-mirror" }), "1.0.0");
        assert!(a.get("resolution").is_none() && a["engines"].is_object(), "{a}");
        assert!(why.unwrap().contains("sha512-npm"));
        // a mirror's `_external` copy, whatever its integrity: no resolution
        let (a, why) = run(json!({ "tarball": "https://mirror.example.com/api/npm/repo/_external/owner-pkg-master.tar.gz", "integrity": "sha512-npm" }), "1.0.0");
        assert!(a.get("resolution").is_none() && why.unwrap().contains("_external"), "{a}");
        // a git host's archive
        let (a, why) = run(json!({ "tarball": "https://codeload.github.com/owner/pkg/tar.gz/0123abc", "integrity": "sha512-npm" }), "1.0.0");
        assert!(a.get("resolution").is_none() && why.unwrap().contains("git host"), "{a}");
        let (a, _) = run(json!({ "tarball": "https://github.com/owner/pkg/archive/refs/heads/master.tar.gz" }), "1.0.0");
        assert!(a.get("resolution").is_none(), "{a}");
        // a private tarball without an integrity
        let (a, why) = run(json!({ "tarball": "https://mirror.example.com/pkg-1.0.0.tgz" }), "1.0.0");
        assert!(a.get("resolution").is_none() && why.is_some(), "{a}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A bitx-installed workspace: each `(node id, package.json fields, dependencies)` laid out in `.pnpm`, the
    /// `roots` linked at the workspace root, and `.bitx-graph.json` listing them.
    fn installed(nodes: &[(&str, Value, &[&str])], roots: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("bitx-deps-graph-{}", uuid::Uuid::new_v4().simple()));
        let mut graph_nodes = Map::new();
        let mut integrity = Map::new();
        for (id, fields, deps) in nodes {
            let (name, version) = crate::install::parse_node_id(id).unwrap();
            let dir = root.join("node_modules/.pnpm").join(crate::install::node_dir(id)).join("node_modules").join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            let mut pj = json!({ "name": name, "version": version });
            for (k, v) in fields.as_object().unwrap() {
                pj[k] = v.clone();
            }
            std::fs::write(dir.join("package.json"), pj.to_string()).unwrap();
            graph_nodes.insert(id.to_string(), json!(deps));
            integrity.insert(pkg_id(id).to_string(), json!(format!("sha512-{name}")));
        }
        let mut root_map = Map::new();
        for id in roots {
            let (name, _) = crate::install::parse_node_id(id).unwrap();
            let link = root.join("node_modules").join(&name);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(root.join("node_modules/.pnpm").join(crate::install::node_dir(id)).join("node_modules").join(&name), &link).unwrap();
            root_map.insert(name, json!(id));
        }
        let graph = json!({ "nodes": graph_nodes, "roots": root_map, "peers": { "react": "18.3.1" }, "integrity": integrity });
        std::fs::write(root.join("node_modules").join(crate::install::GRAPH_FILE), graph.to_string()).unwrap();
        root
    }

    fn manifest(name: &str, version: &str) -> Manifest {
        Manifest { id: ComponentId::new("acme.ui", name), version: version.into(), package_name: format!("@acme/ui.{name}"), root_dir: name.into(), ..Default::default() }
    }

    fn edge<'a>(g: &'a Value, prefix: &str) -> &'a Value {
        g["edges"].as_array().unwrap().iter().find(|e| e["id"].as_str().unwrap().starts_with(prefix)).unwrap_or_else(|| panic!("no edge {prefix}: {g}"))
    }

    #[test]
    fn a_graph_holds_component_dependencies_trees_and_the_env_root() {
        let root = installed(
            &[
                ("dep@1.0.0", json!({}), &["sub@2.0.0"]),
                ("sub@2.0.0", json!({ "peerDependencies": { "react": "^18" } }), &[]),
                ("own@1.0.0", json!({ "bin": "x.js" }), &[]),
                ("react@18.3.1", json!({}), &[]),
                ("@acme/env@3.0.0", json!({}), &["tool@1.0.0"]),
                ("tool@1.0.0", json!({}), &[]),
                ("env-peer@5.0.0", json!({}), &[]),
                ("devtool@1.0.0", json!({}), &[]),
            ],
            &["dep@1.0.0", "own@1.0.0", "react@18.3.1", "@acme/env@3.0.0", "env-peer@5.0.0", "devtool@1.0.0"],
        );
        let g = InstalledGraph::load(&root).unwrap();
        // card (snapped here) → button (a workspace component) → dep → sub (peer react, from above)
        let mut button = manifest("button", "1.2.0");
        button.runtime = vec![("dep".into(), "^1.0.0".into())];
        button.peers = vec![("react".into(), "^18.0.0".into())];
        let mut card = manifest("card", "0.0.0-abc");
        card.runtime = vec![("own".into(), "1.0.0".into())];
        card.dev = vec![("devtool".into(), "^1.0.0".into())];
        card.components = vec![("@acme/ui.button".into(), "1.2.0".into(), false), ("@acme/env".into(), "3.0.0".into(), true)];
        card.env_package = Some("@acme/env".into());
        card.env_root = vec![("@acme/env".into(), "3.0.0".into()), ("env-peer".into(), "5.0.0".into())];
        let c = g.composer(vec![button, card]);
        let graph: Value = serde_json::from_slice(&c.graph("@acme/ui.card").unwrap()).unwrap();
        let packages = graph["packages"].as_object().unwrap();
        // the component dependency, injected: its version and peer suffix, its own tree, `component`, no resolution
        let b = edge(&graph, "@acme/ui.button@");
        assert_eq!(b["id"], "@acme/ui.button@1.2.0(react@18.3.1)");
        assert_eq!(b["attr"]["pkgId"], "@acme/ui.button@1.2.0");
        assert_eq!(b["neighbours"], json!([{ "id": "dep@1.0.0", "optional": false }, { "id": "react@18.3.1", "optional": false }]));
        assert_eq!(packages["@acme/ui.button@1.2.0"], json!({ "peerDependencies": { "react": "^18.0.0" }, "component": { "name": "button", "scope": "acme.ui" } }));
        // its dependencies' packages and edges, transitive peers recorded
        assert_eq!(edge(&graph, "dep@")["attr"]["transitivePeerDependencies"], json!(["react"]));
        assert!(packages.contains_key("sub@2.0.0") && packages.contains_key("react@18.3.1"));
        assert_eq!(packages["dep@1.0.0"]["resolution"]["integrity"], "sha512-dep");
        assert_eq!(packages["own@1.0.0"]["hasBin"], true);
        // the env's root: the env's package (and its tree) and its peers
        for p in ["@acme/env@3.0.0", "tool@1.0.0", "env-peer@5.0.0"] {
            assert!(packages.contains_key(p), "{p} missing: {graph}");
        }
        // the root edge: dev packages and the external env's package as dev, then the injected package's dependencies
        let root_edge = graph["edges"].as_array().unwrap().last().unwrap();
        assert_eq!(root_edge["id"], ".");
        let names: Vec<(String, String, String)> = root_edge["neighbours"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["name"].as_str().unwrap().into(), n["specifier"].as_str().unwrap().into(), n["lifecycle"].as_str().unwrap().into()))
            .collect();
        let expected: Vec<(String, String, String)> = [("@acme/env", "3.0.0", "dev"), ("devtool", "^1.0.0", "dev"), ("@acme/ui.button", "*", "runtime"), ("own", "1.0.0", "runtime")]
            .iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect();
        assert_eq!(names, expected);
        assert_eq!(root_edge["neighbours"][2]["id"], "@acme/ui.button@1.2.0(react@18.3.1)");
        // the component itself isn't in its graph
        assert!(!packages.keys().any(|k| k.starts_with("@acme/ui.card@")));
        assert_eq!(graph["schemaVersion"], "2.0");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A component with no dependencies of its own, on a workspace env (so not even the env's package): its graph is
    /// its env's root, as legacy records it. One with no env root either has nothing to record.
    #[test]
    fn a_component_without_dependencies_records_its_env_roots_graph() {
        let root = installed(&[("env-peer@5.0.0", json!({}), &["tool@1.0.0"]), ("tool@1.0.0", json!({}), &[])], &["env-peer@5.0.0"]);
        let g = InstalledGraph::load(&root).unwrap();
        let mut types = manifest("types", "0.0.0-abc");
        types.env_root = vec![("env-peer".into(), "^5.0.0".into())];
        let bare = manifest("bare", "1.0.0");
        let c = g.composer(vec![types, bare]);
        let graph: Value = serde_json::from_slice(&c.graph("@acme/ui.types").expect("a graph")).unwrap();
        assert!(graph["packages"]["env-peer@5.0.0"].is_object() && graph["packages"]["tool@1.0.0"].is_object(), "{graph}");
        assert_eq!(edge(&graph, "env-peer@")["neighbours"], json!([{ "id": "tool@1.0.0", "optional": false }]));
        assert_eq!(graph["edges"].as_array().unwrap().last().unwrap(), &json!({ "id": ".", "neighbours": [] }));
        assert!(c.graph("@acme/ui.bare").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A pnpm install (legacy's) after bitx's leaves `.bitx-graph.json` behind with the versions it replaced: the
    /// tree is pnpm's then, its lockfile the resolution - until bitx installs again.
    #[test]
    fn a_bitx_graph_older_than_a_pnpm_install_is_stale() {
        let root = installed(&[("dep@1.0.0", json!({}), &[])], &["dep@1.0.0"]);
        let nm = root.join("node_modules");
        assert!(bitx_graph_is_current(&nm));
        let set_mtime = |p: &Path, t: std::time::SystemTime| std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::write(nm.join(".modules.yaml"), "layoutVersion: 5\n").unwrap();
        set_mtime(&nm.join(crate::install::GRAPH_FILE), hour_ago);
        assert!(!bitx_graph_is_current(&nm));
        // (no pnpm-lock.yaml here: nothing about the installed packages is known - not bitx's old versions)
        assert!(InstalledGraph::load(&root).unwrap().lacks_integrity());
        // pnpm's lock.yaml in the store counts the same
        std::fs::write(nm.join(".pnpm/lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        set_mtime(&nm.join(".modules.yaml"), hour_ago - std::time::Duration::from_secs(60));
        assert!(!bitx_graph_is_current(&nm));
        // bitx installing again: its graph is the newer
        set_mtime(&nm.join(".pnpm/lock.yaml"), hour_ago - std::time::Duration::from_secs(60));
        assert!(bitx_graph_is_current(&nm));
        assert!(!InstalledGraph::load(&root).unwrap().lacks_integrity());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cycle_back_to_the_component_is_left_out_and_a_missing_package_means_no_graph() {
        let root = installed(&[("dep@1.0.0", json!({}), &[])], &["dep@1.0.0"]);
        let g = InstalledGraph::load(&root).unwrap();
        let mut a = manifest("a", "1.0.0");
        a.components = vec![("@acme/ui.b".into(), "1.0.0".into(), false)];
        a.runtime = vec![("dep".into(), "^1".into())];
        let mut b = manifest("b", "1.0.0");
        b.components = vec![("@acme/ui.a".into(), "1.0.0".into(), false)];
        let mut broken = manifest("broken", "1.0.0");
        broken.runtime = vec![("not-installed".into(), "^1".into())];
        let c = g.composer(vec![a, b, broken]);
        let graph: Value = serde_json::from_slice(&c.graph("@acme/ui.a").unwrap()).unwrap();
        // b is there (its package), with no edge back to a
        assert!(graph["packages"].as_object().unwrap().contains_key("@acme/ui.b@1.0.0"), "{graph}");
        assert!(!graph.to_string().contains("@acme/ui.a@"), "{graph}");
        assert!(c.graph("@acme/ui.broken").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A workspace legacy installed: its pnpm-lock.yaml is the resolution - the env root's injected packages, their
    /// peer suffixes and transitive peers, optional dependencies, the lockfile's own settings.
    #[test]
    fn a_legacy_installed_workspace_graph_follows_its_lockfile() {
        let root = std::env::temp_dir().join(format!("bitx-deps-graph-lock-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(root.join("node_modules/.pnpm")).unwrap();
        let lock = r#"lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  dedupePeers: true

importers:

  .:
    dependencies:
      react:
        specifier: ^18.0.0
        version: 18.3.1

  card:
    dependencies:
      react:
        specifier: ~18.3.0
        version: 18.3.1
    devDependencies:
      devtool:
        specifier: ^1.0.0
        version: 1.0.0

  node_modules/.bit_roots/acme.envs_react:
    dependencies:
      '@acme/ui.button':
        specifier: workspace:*
        version: file:button(react@18.3.1)
      '@acme/ui.card':
        specifier: workspace:*
        version: file:card(react@18.3.1)
      react:
        specifier: ~18.3.0
        version: 18.3.1

packages:

  dep@1.0.0:
    resolution: {integrity: sha512-dep}
    hasBin: true

  devtool@1.0.0:
    resolution: {integrity: sha512-devtool}

  fsevents@2.0.0:
    resolution: {integrity: sha512-fsevents}
    os: [darwin]

  react@18.3.1:
    resolution: {integrity: sha512-react}

  '@acme/ui.button@file:button':
    resolution: {directory: button, type: directory}

snapshots:

  dep@1.0.0(react@18.3.1):
    dependencies:
      react: 18.3.1
    optionalDependencies:
      fsevents: 2.0.0
    transitivePeerDependencies:
      - supports-color

  devtool@1.0.0: {}

  fsevents@2.0.0: {}

  react@18.3.1: {}

  '@acme/ui.button@file:button(react@18.3.1)':
    dependencies:
      dep: 1.0.0(react@18.3.1)
      react: 18.3.1
    transitivePeerDependencies:
      - supports-color

  '@acme/ui.card@file:card(react@18.3.1)':
    dependencies:
      '@acme/ui.button': file:button(react@18.3.1)
      react: 18.3.1
"#;
        std::fs::write(root.join("pnpm-lock.yaml"), lock).unwrap();
        let g = InstalledGraph::load(&root).unwrap();
        let mut button = manifest("button", "0.0.0-abc");
        button.peers = vec![("react".into(), "^18.0.0".into())];
        button.env_root_dir = Some("node_modules/.bit_roots/acme.envs_react".into());
        let mut card = manifest("card", "1.0.0");
        card.peers = vec![("react".into(), "^18.0.0".into())];
        card.components = vec![("@acme/ui.button".into(), "0.0.0-abc".into(), false)];
        card.env_root_dir = button.env_root_dir.clone();
        card.env_root = vec![("react".into(), "~18.3.0".into())];
        let c = g.composer(vec![button, card]);
        let graph: Value = serde_json::from_slice(&c.graph("@acme/ui.card").unwrap()).unwrap();
        // the injected button: its `file:` ref replaced by its version, the lockfile's dependencies and transitive peers
        let b = edge(&graph, "@acme/ui.button@");
        assert_eq!(b["id"], "@acme/ui.button@0.0.0-abc(react@18.3.1)");
        assert_eq!(b["attr"], json!({ "pkgId": "@acme/ui.button@0.0.0-abc", "transitivePeerDependencies": ["supports-color"] }));
        // an optional dependency is the lockfile's, and its package attributes too
        assert_eq!(edge(&graph, "dep@")["neighbours"], json!([{ "id": "react@18.3.1", "optional": false }, { "id": "fsevents@2.0.0", "optional": true }]));
        assert_eq!(graph["packages"]["dep@1.0.0"], json!({ "hasBin": true, "resolution": { "integrity": "sha512-dep" } }));
        assert_eq!(graph["packages"]["fsevents@2.0.0"]["os"], json!(["darwin"]));
        // the root edge: the importer's devDependencies, then the injected card's dependencies with the importer's specifiers
        let root_edge = graph["edges"].as_array().unwrap().last().unwrap();
        let names: Vec<(&str, &str, &str)> = root_edge["neighbours"].as_array().unwrap().iter().map(|n| (n["name"].as_str().unwrap(), n["specifier"].as_str().unwrap(), n["lifecycle"].as_str().unwrap())).collect();
        assert_eq!(names, [("devtool", "^1.0.0", "dev"), ("@acme/ui.button", "*", "runtime"), ("react", "~18.3.0", "runtime")]);
        // the lockfile's settings, no overrides of its own
        assert_eq!(graph["lockfileSettings"], json!({ "autoInstallPeers": true, "dedupePeers": true }));
        assert!(graph.get("overrides").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A lockfile entry a private registry mirror served (its `_external` copy of a repository, under a published
    /// name and version) is recorded without a resolution, and said; one on the mirror's own path loses its tarball
    /// and keeps the integrity the registry publishes; their edges stay, for importers to install them by version.
    #[test]
    fn a_graph_records_no_private_mirror_source() {
        let root = std::env::temp_dir().join(format!("bitx-deps-graph-mirror-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(root.join("node_modules/.pnpm")).unwrap();
        let lock = r#"lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      dep:
        specifier: ^1.0.0
        version: 1.0.0

  card:
    dependencies:
      dep:
        specifier: ^1.0.0
        version: 1.0.0

packages:

  dep@1.0.0:
    resolution: {integrity: sha512-mirror, tarball: 'https://mirror.example.com/api/npm/repo/_external/owner-dep-master.tar.gz'}

  sub@2.0.0:
    resolution: {integrity: sha512-sub, tarball: 'https://mirror.example.com/api/npm/repo/sub/-/sub-2.0.0.tgz'}

snapshots:

  dep@1.0.0:
    dependencies:
      sub: 2.0.0

  sub@2.0.0: {}
"#;
        std::fs::write(root.join("pnpm-lock.yaml"), lock).unwrap();
        let mut g = InstalledGraph::load(&root).unwrap();
        g.check_integrity_with(Box::new(|name, _| (name == "sub").then(|| "sha512-sub".to_string())));
        let mut card = manifest("card", "1.0.0");
        card.runtime = vec![("dep".into(), "^1.0.0".into())];
        let c = g.composer(vec![card]);
        let graph: Value = serde_json::from_slice(&c.graph("@acme/ui.card").unwrap()).unwrap();
        assert_eq!(graph["packages"]["dep@1.0.0"], json!({}), "{graph}");
        assert_eq!(graph["packages"]["sub@2.0.0"], json!({ "resolution": { "integrity": "sha512-sub" } }), "{graph}");
        assert_eq!(edge(&graph, "dep@")["neighbours"], json!([{ "id": "sub@2.0.0", "optional": false }]));
        assert!(!String::from_utf8(serde_json::to_vec(&graph).unwrap()).unwrap().contains("mirror.example.com"), "{graph}");
        let unportable = g.unportable();
        assert_eq!(unportable.len(), 1, "{unportable:?}");
        assert!(unportable[0].starts_with("dep@1.0.0 (") && unportable[0].contains("_external"), "{unportable:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_version_manifest_reads_the_dependency_resolver_data() {
        let v = json!({ "extensions": [
            { "name": "teambit.envs/envs", "data": { "id": "acme.envs/react" } },
            { "name": "teambit.dependencies/dependency-resolver", "data": { "dependencies": [
                { "__type": "package", "id": "lodash", "version": "^4.0.0", "lifecycle": "runtime" },
                { "__type": "package", "id": "react", "version": "^18.0.0", "lifecycle": "peer" },
                { "__type": "package", "id": "vitest", "version": "3.0.0", "lifecycle": "dev" },
                { "__type": "component", "id": "acme.ui/button@1.0.0", "packageName": "@acme/ui.button", "version": "1.0.0", "lifecycle": "runtime" },
                { "__type": "component", "id": "acme.envs/react@2.0.0", "packageName": "@acme/envs.react", "version": "2.0.0", "lifecycle": "dev" },
            ] } },
        ] });
        let m = Manifest::from_version(&v, ComponentId::new("acme.ui", "card"), graph_version("a".repeat(40).as_str()), "@acme/ui.card".into(), "card".into());
        assert_eq!(m.version, format!("0.0.0-{}", "a".repeat(40)));
        assert_eq!(m.runtime, [("lodash".to_string(), "^4.0.0".to_string())]);
        assert_eq!(m.peers, [("react".to_string(), "^18.0.0".to_string())]);
        assert_eq!(m.dev, [("vitest".to_string(), "3.0.0".to_string())]);
        assert_eq!(m.env_package.as_deref(), Some("@acme/envs.react"));
        assert_eq!(m.components.len(), 2);
    }
}
