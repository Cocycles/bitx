//! Legacy's root components, opt-in (`bitx install --legacy-roots`, or dependency-resolver `"legacyRoots": true`):
//! `node_modules/.bit_roots/<id with / → _>/node_modules/` per env and per app, each holding injected copies of the
//! workspace's components, so every root resolves the components' peers its own way (comp3's root gets react 16,
//! comp4's react 17, both through the shared comp1 and comp2). Legacy's `rootComponents: true` is on in almost every
//! legacy workspace, so it isn't taken as the opt-in: a default install writes no app roots and no injected copies. A
//! workspace that loads envs from roots (`resolveEnvsFromRoots` or `rootComponents`) gets its env roots as links
//! (`link_env_roots`), since Bit's runtime loads each env version from there.
//!
//! Legacy (scopes/workspace/install `_getRootManifests`, pnpm `injectWorkspacePackages`): an env root depends on the
//! env package, the env's forced peers and every workspace component; an app root on what the app declares, its env's
//! forced peers and the workspace components it reaches - and `linkPkgsToRootComponents` then copies every workspace
//! component into every root. Here a root's `node_modules` gets:
//! - an injected copy of every workspace component: the component's linked package (`node_modules/<pkg>`) mirrored
//!   with real files - its sources and dist hard-linked (copied across devices), its package.json copied - and its
//!   own `node_modules` links except its peers, which resolve from the root;
//! - the root's own version of each package it declares that differs from the workspace root's (a link into
//!   `.pnpm`; the hoisted layout places a copy), the rest resolving from the workspace root as Node walks up.
//!
//! Nothing is written into an existing file: a root is rebuilt from scratch, so a hard link never carries a write
//! into the workspace's files or the package store.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::registry::Store;
use super::{
    configured_env, env_peer_policy, hoisted, node_dir, parse_node_id, peers, range,
    symlink_relative, WsComponent,
};
use crate::deps::detect::component_package_name;
use crate::models::ComponentId;
use crate::status::StatusReport;
use crate::workspace::Workspace;

/// Bitx's preview entries share the roots directory (`bitx start`): never a root, never pruned.
const PREVIEW_DIR: &str = ".bitx-preview";

/// Whether workspace.jsonc opts in to roots (dependency-resolver `legacyRoots`).
pub fn configured(cfg: Option<&Value>) -> bool {
    cfg.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["legacyRoots"] == true)
}

/// Where the roots go: `<rootComponentsDirectory>/.bit_roots` when the workspace sets one (legacy's
/// `workspace.rootComponentsPath`), else `node_modules/.bit_roots`.
pub fn roots_dir(ws: &Workspace) -> PathBuf {
    let custom = ws.config().ok().flatten().and_then(|c| {
        c["teambit.workspace/workspace"]["rootComponentsDirectory"]
            .as_str()
            .map(String::from)
    });
    match custom {
        Some(d) => ws.root.join(d).join(".bit_roots"),
        None => ws.root.join("node_modules").join(".bit_roots"),
    }
}

/// What the install planned and laid out, for building the roots.
pub(super) struct Layout<'a> {
    pub ws: &'a Workspace,
    pub nm: &'a Path,
    pub comps: &'a [WsComponent],
    pub status: &'a StatusReport,
    pub graphs: &'a [(ComponentId, Value)],
    pub nodes: &'a BTreeSet<String>,
    pub edges: &'a BTreeMap<String, BTreeSet<String>>,
    pub root_choice: &'a BTreeMap<&'a str, &'a str>,
    pub integrity: &'a BTreeMap<String, String>,
    pub versions: &'a BTreeMap<(String, String), String>,
    pub aliases: &'a HashMap<(String, String), String>,
    pub foreign: &'a HashSet<String>,
    pub store: &'a Store,
    pub hoisted: bool,
}

/// One root: its directory under `.bit_roots`, the workspace components injected into it, the packages it gets its
/// own version of (name → plan node) and, for an env not in the workspace, the env's package and node.
#[derive(Debug, Default)]
struct Root {
    dir: String,
    injected: BTreeSet<String>,
    direct: BTreeMap<String, String>,
    env_pkg: Option<(String, String)>,
}

impl Layout<'_> {
    fn status_of(&self, c: &WsComponent) -> Option<&crate::status::ComponentStatus> {
        self.status.components.iter().find(|st| st.id == c.id)
    }

    fn ws_packages(&self) -> HashMap<&str, &WsComponent> {
        self.comps
            .iter()
            .map(|c| (c.package_name.as_str(), c))
            .collect()
    }

    /// The component's peers (resolved from the root it's injected into, not its own node_modules).
    fn peers_of(&self, c: &WsComponent) -> HashSet<String> {
        let Some(st) = self.status_of(c) else {
            return HashSet::new();
        };
        st.issues
            .ordered
            .packages
            .iter()
            .filter(|p| p.lifecycle == "peer")
            .map(|p| p.name.clone())
            .chain(
                st.issues
                    .ordered
                    .components
                    .iter()
                    .filter(|d| d.peer_range.is_some())
                    .map(|d| d.package_name.clone()),
            )
            .collect()
    }

    /// The component and every workspace component it reaches through its dependencies.
    fn closure(&self, c: &WsComponent) -> BTreeSet<String> {
        let ws = self.ws_packages();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut stack = vec![c];
        while let Some(c) = stack.pop() {
            if !seen.insert(c.package_name.clone()) {
                continue;
            }
            for d in self
                .status_of(c)
                .into_iter()
                .flat_map(|st| st.issues.ordered.components.iter())
            {
                if let Some(dep) = ws.get(d.package_name.as_str()) {
                    stack.push(dep);
                }
            }
        }
        seen
    }

    /// The plan node a root declaring `name` at `spec` gets: the workspace root's version when the range allows it,
    /// else the newest planned version that fits (what the component's own node_modules has).
    fn pick(&self, name: &str, spec: &str) -> Option<String> {
        let root = self.root_choice.get(name).map(|s| s.to_string());
        let Some(r) = range::Range::parse(spec) else {
            return root;
        };
        let fits = |id: &str| {
            parse_node_id(peers::split_node_id(id).0)
                .and_then(|(n, v)| (n == name).then_some(v))
                .and_then(|v| crate::semver::Semver::parse(&v))
                .filter(|v| r.satisfies(v))
        };
        if root.as_deref().is_some_and(|id| fits(id).is_some()) {
            return root;
        }
        self.nodes
            .iter()
            .filter(|id| !self.foreign.contains(peers::split_node_id(id).0))
            .filter_map(|id| fits(id).map(|v| (v, id)))
            .max_by(|a, b| {
                a.0.cmp(&b.0)
                    .then(b.1.len().cmp(&a.1.len()))
                    .then(b.1.cmp(a.1))
            })
            .map(|(_, id)| id.clone())
            .or(root)
    }

    /// The version a component gets of each package it declares (name → node), workspace components left out.
    fn declared(&self, c: &WsComponent) -> BTreeMap<String, String> {
        let ws = self.ws_packages();
        let mut out = BTreeMap::new();
        for p in self
            .status_of(c)
            .into_iter()
            .flat_map(|st| st.issues.ordered.packages.iter())
        {
            if ws.contains_key(p.name.as_str()) {
                continue;
            }
            if let Some(node) = self.pick(&p.name, &p.version) {
                out.insert(p.name.clone(), node);
            }
        }
        out
    }

    /// The component's env as (`scope/name`, version when known).
    fn env_of(&self, c: &WsComponent) -> Option<(String, Option<String>)> {
        // (as configured now: `env set` to another version before a snap is that version's root)
        if let Some(env) = configured_env(c, self.status_of(c)) {
            return Some(env);
        }
        // (no env configured: legacy's default, the node env)
        self.status_of(c)?;
        Some(("teambit.harmony/node".to_string(), None))
    }

    /// The env's forced peers (env.jsonc / core env policy), each at the node the root gets.
    fn env_peers(&self, env: &str, ver: Option<&str>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Some(policy) = env_peer_policy(
            self.ws,
            self.nm,
            env,
            ver.unwrap_or_default(),
            self.integrity,
        ) else {
            return out;
        };
        for p in policy["peers"].as_array().into_iter().flatten() {
            let (Some(name), Some(spec)) = (p["name"].as_str(), p["version"].as_str()) else {
                continue;
            };
            if spec == "-" || spec.starts_with('+') {
                continue;
            }
            if let Some(node) = self.pick(name, spec) {
                out.insert(name.to_string(), node);
            }
        }
        out
    }

    /// Every root the workspace gets: one per env its components use, one per app.
    fn plan(&self) -> Result<Vec<Root>> {
        let ws = self.ws_packages();
        let all: BTreeSet<String> = self.comps.iter().map(|c| c.package_name.clone()).collect();
        let graph_of: HashMap<&ComponentId, &Value> =
            self.graphs.iter().map(|(id, g)| (id, g)).collect();
        let mut roots: BTreeMap<String, Root> = BTreeMap::new();
        for c in self.comps {
            let Some((env, ver)) = self.env_of(c) else {
                continue;
            };
            let (env_id, _) = ComponentId::parse_scoped(&env);
            let pkg = component_package_name(&env_id);
            // core envs and workspace envs: no version in the directory (legacy keeps the lockfile stable across tags)
            let external = !crate::env_policy::is_core_env(&env) && !ws.contains_key(pkg.as_str());
            let dir = match (&ver, external) {
                (Some(v), true) => format!("{}@{v}", env.replace('/', "_")),
                _ => env.replace('/', "_"),
            };
            if roots.contains_key(&dir) {
                continue;
            }
            let mut root = Root {
                dir: dir.clone(),
                injected: all.clone(),
                direct: self.env_peers(&env, ver.as_deref()),
                env_pkg: None,
            };
            if let (true, Some(ver)) = (external, &ver) {
                // the env's node: the peer variant this component's graph recorded, else any of that version
                let matches =
                    |n: &str| parse_node_id(n).is_some_and(|(name, v)| name == pkg && v == *ver);
                let from_graph = graph_of.get(&c.id).and_then(|g| {
                    g["edges"]
                        .as_array()?
                        .iter()
                        .filter_map(|e| e["id"].as_str())
                        .find(|n| matches(n) && self.nodes.contains(*n))
                        .map(String::from)
                });
                if let Some(node) =
                    from_graph.or_else(|| self.nodes.iter().find(|n| matches(n)).cloned())
                {
                    root.env_pkg = Some((pkg.clone(), node));
                }
            }
            roots.insert(dir, root);
        }
        for app in crate::apps::legacy_apps(self.ws)? {
            let Some(c) = self.comps.iter().find(|c| c.id == app.id) else {
                continue;
            };
            let dir = app.id.to_string().replace('/', "_");
            if roots.contains_key(&dir) {
                continue;
            }
            let mut direct = self
                .env_of(c)
                .map(|(env, ver)| self.env_peers(&env, ver.as_deref()))
                .unwrap_or_default();
            direct.extend(self.declared(c));
            // every workspace component, like legacy's `linkPkgsToRootComponents` (the app's own ones resolve
            // through its root as any other: one copy each)
            roots.insert(
                dir.clone(),
                Root {
                    dir,
                    injected: all.clone(),
                    direct,
                    env_pkg: None,
                },
            );
        }
        Ok(roots.into_values().collect())
    }

    /// The node the workspace root has of `name`, if any.
    fn root_node(&self, name: &str) -> Option<&str> {
        self.root_choice.get(name).copied()
    }
}

/// Builds every root under `roots_dir` (stale ones removed). Returns how many.
pub(super) fn link(l: &Layout, base: &Path) -> Result<usize> {
    let roots = l.plan()?;
    let keep: HashSet<&str> = roots.iter().map(|r| r.dir.as_str()).collect();
    for e in fs::read_dir(base).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name != PREVIEW_DIR && !keep.contains(name.as_str()) {
            remove(&e.path())?;
        }
    }
    let ws_canon = crate::platform::canonicalize(&l.ws.root)?;
    let nm_canon = crate::platform::canonicalize(l.nm)?;
    let by_pkg = l.ws_packages();
    let pnpm = l.nm.join(".pnpm");
    for root in &roots {
        let dir = base.join(&root.dir);
        remove(&dir)?;
        let rnm = dir.join("node_modules");
        fs::create_dir_all(&rnm)?;
        for pkg in &root.injected {
            let Some(c) = by_pkg.get(pkg.as_str()) else {
                continue;
            };
            inject(
                &l.nm.join(pkg),
                &rnm.join(pkg),
                &ws_canon,
                &nm_canon.join(pkg),
                &l.peers_of(c),
            )?;
        }
        if let Some((pkg, node)) = &root.env_pkg {
            let target = if l.hoisted {
                l.nm.join(pkg)
            } else {
                pnpm.join(node_dir(node)).join("node_modules").join(pkg)
            };
            symlink_relative(&target, &rnm.join(pkg))?;
        }
        // only what differs from the workspace root: the rest resolves from there
        let own: BTreeMap<String, String> = root
            .direct
            .iter()
            .filter(|(n, node)| {
                l.root_node(n) != Some(node.as_str()) && !root.injected.contains(*n)
            })
            .map(|(n, node)| (n.clone(), node.clone()))
            .collect();
        if l.hoisted {
            let mut skip: HashSet<String> = root.injected.iter().cloned().collect();
            skip.extend(root.env_pkg.iter().map(|(p, _)| p.clone()));
            hoisted::link(
                &rnm, l.nodes, l.edges, &own, l.versions, l.store, l.aliases, l.foreign, &skip,
            )?;
        } else {
            for (name, node) in &own {
                // (an npm alias is linked under its name, to the node's package under its real name)
                let real = super::parse_node_id(node)
                    .map(|(real, _)| real)
                    .unwrap_or_else(|| name.clone());
                symlink_relative(
                    &pnpm.join(node_dir(node)).join("node_modules").join(&real),
                    &rnm.join(name),
                )?;
            }
        }
    }
    Ok(roots.len())
}

/// Whether workspace.jsonc has legacy load envs from their roots (workspace `resolveEnvsFromRoots`, or dependency-resolver
/// `rootComponents`): Bit's runtime (`bitx run`) then loads each env from `.bit_roots/<env id with / → _>@<ver>`.
pub fn env_roots_configured(cfg: Option<&Value>) -> bool {
    cfg.is_some_and(|c| {
        c["teambit.workspace/workspace"]["resolveEnvsFromRoots"] == true
            || c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true
    })
}

/// The env roots a workspace that loads envs from roots needs: root dir → (env package, the env's version, the
/// workspace components using it). Per env version not in the workspace (workspace and core envs load from the
/// workspace and the runtime).
fn env_roots_wanted<'a>(
    comps: &'a [WsComponent],
    status: &StatusReport,
) -> BTreeMap<String, (String, String, Vec<&'a WsComponent>)> {
    let ws: HashSet<&str> = comps.iter().map(|c| c.package_name.as_str()).collect();
    let mut roots: BTreeMap<String, (String, String, Vec<&WsComponent>)> = BTreeMap::new();
    for c in comps {
        // the env version as configured now (`bitx env set x env@<another version>`, not snapped yet): Bit's runtime
        // loads that version, from its own root - the stored Version's root would leave it on teambit.harmony/node
        let st = status.components.iter().find(|st| st.id == c.id);
        let Some((env, Some(ver))) = configured_env(c, st) else {
            continue;
        };
        let pkg = component_package_name(&ComponentId::parse_scoped(&env).0);
        if ws.contains(pkg.as_str()) || crate::env_policy::is_core_env(&env) {
            continue;
        }
        roots
            .entry(format!("{}@{ver}", env.replace('/', "_")))
            .or_insert_with(|| (pkg, ver, Vec::new()))
            .2
            .push(c);
    }
    roots
}

/// Whether every env root the workspace needs is there (`link_env_roots`): an install with nothing else to do still
/// writes missing ones (e.g. after a switch brought a component on another env version).
pub(super) fn env_roots_intact(
    ws: &Workspace,
    comps: &[WsComponent],
    status: &StatusReport,
) -> bool {
    let base = roots_dir(ws);
    // (the components' links: the env's own is there only when the plan has the env, and one it lacks isn't asked for
    // again by every install)
    env_roots_wanted(comps, status)
        .iter()
        .all(|(dir, (_, _, users))| {
            let rnm = base.join(dir).join("node_modules");
            users
                .iter()
                .all(|c| fs::symlink_metadata(rnm.join(&c.package_name)).is_ok())
        })
}

/// The env roots alone, as links (a plain install of a workspace that loads envs from roots): per env version not in
/// the workspace, `.bit_roots/<env id with / → _>@<ver>/node_modules/` links the env's package and the workspace
/// components using it. No injected copies, no per-root peers (that's `--legacy-roots`), so it costs a few links per
/// env. Nothing is removed: roots another install wrote stay, and an entry already there that isn't a link (an injected
/// copy) is left as it is. Returns how many env roots there are.
pub(super) fn link_env_roots(l: &Layout, base: &Path) -> Result<usize> {
    let graph_of: HashMap<&ComponentId, &Value> = l.graphs.iter().map(|(id, g)| (id, g)).collect();
    let pnpm = l.nm.join(".pnpm");
    let is_copy = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_symlink());
    let mut made = 0;
    for (dir, (pkg, ver, users)) in &env_roots_wanted(l.comps, l.status) {
        // the peer variant a user's graph recorded, else any planned node of that version
        let matches = |n: &str| parse_node_id(n).is_some_and(|(name, v)| name == *pkg && v == *ver);
        let from_graph = users.iter().find_map(|c| {
            graph_of.get(&c.id)?["edges"]
                .as_array()?
                .iter()
                .filter_map(|e| e["id"].as_str())
                .find(|n| matches(n) && l.nodes.contains(*n))
                .map(String::from)
        });
        let rnm = base.join(dir).join("node_modules");
        if let Some(node) = from_graph.or_else(|| l.nodes.iter().find(|n| matches(n)).cloned()) {
            let target = if l.hoisted {
                l.nm.join(pkg)
            } else {
                pnpm.join(node_dir(&node)).join("node_modules").join(pkg)
            };
            if !is_copy(&rnm.join(pkg)) {
                symlink_relative(&target, &rnm.join(pkg))?;
            }
        }
        for c in users {
            if !is_copy(&rnm.join(&c.package_name)) {
                symlink_relative(&l.nm.join(&c.package_name), &rnm.join(&c.package_name))?;
            }
        }
        made += 1;
    }
    Ok(made)
}

/// Removes the roots (a default install: roots are opt-in), keeping bitx's preview entries.
pub(super) fn remove_all(base: &Path) -> Result<()> {
    for e in fs::read_dir(base).into_iter().flatten().flatten() {
        if e.file_name() != PREVIEW_DIR {
            remove(&e.path())?;
        }
    }
    Ok(())
}

/// When roots are off but would help: two apps getting different versions of a peer that components they share
/// declare (one workspace copy of those components can resolve only one of them). One line, or None.
pub(super) fn hint(l: &Layout) -> Result<Option<String>> {
    // (cheap first: no component declares a peer → no app listing)
    if !l.comps.iter().any(|c| !l.peers_of(c).is_empty()) {
        return Ok(None);
    }
    let apps: Vec<(&WsComponent, BTreeSet<String>, BTreeMap<String, String>)> =
        crate::apps::legacy_apps(l.ws)?
            .iter()
            .filter_map(|a| l.comps.iter().find(|c| c.id == a.id))
            .map(|c| (c, l.closure(c), l.declared(c)))
            .collect();
    let by_pkg = l.ws_packages();
    let version = |node: &str| parse_node_id(peers::split_node_id(node).0).map(|(_, v)| v);
    for (i, (a, a_comps, a_decl)) in apps.iter().enumerate() {
        for (b, b_comps, b_decl) in apps.iter().skip(i + 1) {
            if a.id == b.id {
                continue;
            }
            let mut names: BTreeSet<String> = BTreeSet::new();
            for shared in a_comps
                .intersection(b_comps)
                .filter(|p| **p != a.package_name && **p != b.package_name)
            {
                names.extend(
                    by_pkg
                        .get(shared.as_str())
                        .map(|c| l.peers_of(c))
                        .unwrap_or_default(),
                );
            }
            for name in names {
                let get = |decl: &BTreeMap<String, String>| {
                    decl.get(&name)
                        .cloned()
                        .or_else(|| l.root_node(&name).map(String::from))
                        .and_then(|n| version(&n))
                };
                if let (Some(va), Some(vb)) = (get(a_decl), get(b_decl)) {
                    if va != vb {
                        return Ok(Some(format!(
                            "{} needs {name}@{va} and {} needs {name}@{vb} through shared components: install with --legacy-roots (or set legacyRoots) to give each its own root",
                            a.id, b.id
                        )));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// After a compile: each injected copy of a compiled component gets the new dist (removed and mirrored again, never
/// written into - its files may be hard links).
pub fn refresh_dists(ws: &Workspace, package_names: &[String]) -> Result<()> {
    let base = roots_dir(ws);
    if !base.is_dir() || package_names.is_empty() {
        return Ok(());
    }
    let nm = ws.root.join("node_modules");
    let ws_canon = crate::platform::canonicalize(&ws.root)?;
    let nm_canon = crate::platform::canonicalize(&nm)?;
    for e in fs::read_dir(&base)?.flatten() {
        if e.file_name() == PREVIEW_DIR {
            continue;
        }
        for pkg in package_names {
            let inj = e.path().join("node_modules").join(pkg);
            if !fs::symlink_metadata(&inj).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            remove(&inj.join("dist"))?;
            let src = nm.join(pkg).join("dist");
            if src.exists() {
                mirror(&src, &inj.join("dist"), &ws_canon, &nm_canon.join(pkg))?;
            }
        }
    }
    Ok(())
}

/// The injected copy of a component at `dest`: its linked package `src` mirrored (see `mirror`), and its own
/// `node_modules` links, except its peers.
fn inject(
    src: &Path,
    dest: &Path,
    ws_canon: &Path,
    pkg_canon: &Path,
    peers: &HashSet<String>,
) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dest)?;
    for e in fs::read_dir(src)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == "node_modules" || name.starts_with(".dist-") {
            continue;
        }
        mirror(&e.path(), &dest.join(&name), ws_canon, pkg_canon)?;
    }
    for (name, link) in package_links(&src.join("node_modules")) {
        if peers.contains(&name) {
            continue;
        }
        if let Ok(target) = crate::platform::canonicalize(&link) {
            symlink_relative(&target, &dest.join("node_modules").join(&name))?;
        }
    }
    Ok(())
}

/// `src` (a file, a directory, or a link to either) as real files at `dest`: hard links for the component's own
/// files (its sources in the workspace, its dist in its linked package), copies of anything else and of package.json
/// - never a hard link into the package store. Dangling links are skipped.
fn mirror(src: &Path, dest: &Path, ws_canon: &Path, pkg_canon: &Path) -> Result<()> {
    let Ok(real) = crate::platform::canonicalize(src) else {
        return Ok(());
    };
    if real.is_dir() {
        fs::create_dir_all(dest)?;
        for e in fs::read_dir(&real)?.flatten() {
            mirror(&e.path(), &dest.join(e.file_name()), ws_canon, pkg_canon)?;
        }
        return Ok(());
    }
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p)?;
    }
    let nm_canon = ws_canon.join("node_modules");
    let own =
        real.starts_with(ws_canon) && (!real.starts_with(&nm_canon) || real.starts_with(pkg_canon));
    let linkable = own && real.file_name().is_some_and(|n| n != "package.json");
    if !linkable || fs::hard_link(&real, dest).is_err() {
        fs::copy(&real, dest)?;
    }
    Ok(())
}

/// The package links in a `node_modules` directory (scoped ones too): (name, path).
fn package_links(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if name.starts_with('@') && !e.path().is_symlink() {
            for s in fs::read_dir(e.path()).into_iter().flatten().flatten() {
                out.push((
                    format!("{name}/{}", s.file_name().to_string_lossy()),
                    s.path(),
                ));
            }
        } else {
            out.push((name, e.path()));
        }
    }
    out
}

/// A root, an injected copy or a link, gone (links aren't followed).
fn remove(p: &Path) -> Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p)?,
        // (a link: on Windows a junction, which remove_file refuses)
        Ok(_) => crate::platform::remove_symlink(p)?,
        Err(_) => {}
    }
    Ok(())
}
