//! Aspects are installed once per workspace, with peer semantics. Bit's runtime keeps one instance per aspect id (its
//! slots, providers and types are that instance's), so two copies of one aspect in a workspace break whoever gets the
//! other one. pnpm (legacy's installer) installs every dependent's pinned version: legacy ends up with duplicates (a
//! workspace on published versions of its own aspects had 23 versions of one aspect, in 60 directories). bitx doesn't:
//! - an aspect that is a workspace component: every dependency on its package, from any package and whatever version
//!   it pins, is the workspace component's link (link-workspace-packages without the range check, for aspects only -
//!   a pinned version of a workspace component that isn't an aspect still comes from the registry);
//! - any other aspect: one version for the whole install - the one the workspace policy asks for, else the highest
//!   referenced (newer versions add API newer dependents call) - and every dependent gets that copy;
//! - the exception, a Harmony app (a component whose app file composes aspects into a runtime): the versions it pins
//!   itself are its own, for the app and everything resolved under it (a context of its own, like another importer:
//!   its packages that reach those aspects are variants of their own); each aspect is still one copy there, and an
//!   aspect it doesn't pin is the workspace's.
//!
//! What counts as an aspect: a Bit component package (`componentId` in its package.json) whose `dist` has an
//! `*.aspect.js` (read from the store, where the package's integrity puts it), or a workspace component with an
//! `*.aspect.*` file or the aspect env (`teambit.harmony/aspect`). Envs (an `*.env.*` file; the envs components are
//! configured with) keep their versions - components choose their env version - and so do Bit's core aspects (the
//! runtime's own copies). A package not in the store yet is undecided: the install plans once more after fetching it.
//!
//! The workspace can turn the rule off: `"aspectsAsPeers": false` in workspace.jsonc's
//! `teambit.dependencies/dependency-resolver` config installs every dependent's pinned version, as legacy does.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use rayon::prelude::*;
use serde_json::{json, Value};

use super::parse_node_id;
use super::peers::split_node_id;
use super::range::Range;
use super::registry::Store;
use crate::models::ComponentId;
use crate::semver::Semver;

/// Whether the workspace installs aspects once (`"aspectsAsPeers"` in the dependency-resolver config; on by default).
pub(crate) fn enabled(config: Option<&Value>) -> bool {
    config
        .and_then(|c| c["teambit.dependencies/dependency-resolver"]["aspectsAsPeers"].as_bool())
        .unwrap_or(true)
}

/// What a package version is, as far as this rule goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Aspect,
    Other,
    /// not in the store yet
    Unknown,
}

/// A package (`name`, `version`, `integrity`) fetched into the store: whether it's there now.
pub(crate) type Fetch<'a> = Box<dyn Fn(&str, &str, &str) -> bool + Send + Sync + 'a>;

/// Reads packages' kinds from the store, once per version.
pub(crate) struct Detector<'a> {
    store: Option<Store>,
    kinds: Mutex<HashMap<String, Kind>>,
    /// application types the aspects read register (`*.app-type.js`: `name = 'bit-cloud'`)
    app_types: Mutex<BTreeSet<String>>,
    /// a package not in the store yet is fetched into it (an install's planning: its kind decided now, not by
    /// planning everything again once the install fetched it)
    fetch: Option<Fetch<'a>>,
    /// packages whose fetch failed: not fetched again by this detector (planning reads kinds more than once - a
    /// registry failing slowly cost every one of them its timeouts each time)
    failed: Mutex<HashSet<String>>,
    /// (fetches tried, of which failed)
    fetches: Mutex<(usize, usize)>,
}

impl<'a> Detector<'a> {
    pub(crate) fn new() -> Self {
        Detector {
            store: Store::open().ok(),
            kinds: Mutex::new(HashMap::new()),
            app_types: Mutex::new(BTreeSet::new()),
            fetch: None,
            failed: Mutex::new(HashSet::new()),
            fetches: Mutex::new((0, 0)),
        }
    }

    /// A detector that fetches a package missing from the store to read its kind.
    pub(crate) fn fetching(fetch: Fetch<'a>) -> Self {
        Detector {
            fetch: Some(fetch),
            ..Self::new()
        }
    }

    /// `base` (`name@version`) with its integrity.
    fn kind(&self, base: &str, integrity: Option<&str>) -> Kind {
        if let Some(k) = self.kinds.lock().unwrap().get(base) {
            return *k;
        }
        let fetched = |st: &Store, i: &str| {
            if st.has(i) {
                return true;
            }
            if self.failed.lock().unwrap().contains(base) {
                return false;
            }
            let Some((f, (name, version))) = self.fetch.as_ref().zip(parse_node_id(base)) else {
                return false;
            };
            let ok = f(&name, &version, i) && st.has(i);
            let mut n = self.fetches.lock().unwrap();
            n.0 += 1;
            if !ok {
                n.1 += 1;
                self.failed.lock().unwrap().insert(base.to_string());
            }
            ok
        };
        let dir = self
            .store
            .as_ref()
            .zip(integrity)
            .filter(|(st, i)| fetched(st, i))
            .and_then(|(st, i)| st.path_for(i).ok());
        let (kind, types) = match dir {
            Some(d) => package_kind(&d),
            None => (Kind::Unknown, Vec::new()),
        };
        self.app_types.lock().unwrap().extend(types);
        if kind != Kind::Unknown {
            self.kinds.lock().unwrap().insert(base.to_string(), kind);
        }
        kind
    }

    /// (packages fetched to read their kind, of which failed)
    pub(crate) fn fetch_stats(&self) -> (usize, usize) {
        *self.fetches.lock().unwrap()
    }

    pub(crate) fn app_types(&self) -> BTreeSet<String> {
        self.app_types.lock().unwrap().clone()
    }
}

/// A package directory's kind, and the application types it registers.
fn package_kind(dir: &Path) -> (Kind, Vec<String>) {
    let Some(pj) = fs::read(dir.join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return (Kind::Other, vec![]);
    };
    if pj.get("componentId").is_none() {
        return (Kind::Other, vec![]);
    }
    let names: Vec<String> = fs::read_dir(dir.join("dist"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    if names.iter().any(|n| n.ends_with(".env.js"))
        || !names.iter().any(|n| n.ends_with(".aspect.js"))
    {
        return (Kind::Other, vec![]);
    }
    let types = names
        .iter()
        .filter(|n| n.ends_with(".app-type.js"))
        .filter_map(|n| fs::read_to_string(dir.join("dist").join(n)).ok())
        .filter_map(|src| app_type_name(&src))
        .collect();
    (Kind::Aspect, types)
}

/// The `name` an application type declares (`name = 'bit-cloud';`, compiled `this.name = "bit-cloud"` or
/// `_defineProperty(this, "name", 'bit-cloud')`).
fn app_type_name(src: &str) -> Option<String> {
    for (i, _) in src.match_indices("name") {
        let before = src[..i].chars().last();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let rest = src[i + 4..].trim_start_matches(['"', '\'']).trim_start();
        let Some(rest) = rest
            .strip_prefix('=')
            .or_else(|| rest.strip_prefix(','))
            .or_else(|| rest.strip_prefix(':'))
        else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(q) = rest.chars().next().filter(|c| *c == '\'' || *c == '"') else {
            continue;
        };
        let value: String = rest[1..].chars().take_while(|c| *c != q).collect();
        if !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Some(value);
        }
    }
    None
}

/// The top-level files of a component's directory.
fn top_files(dir: &Path) -> Vec<String> {
    // (read once per directory and its modification time: an install asks for each component's several times, and
    // adding, removing or renaming a file changes the directory's time)
    static SEEN: std::sync::Mutex<
        Option<std::collections::HashMap<std::path::PathBuf, (std::time::SystemTime, Vec<String>)>>,
    > = std::sync::Mutex::new(None);
    let mtime = fs::metadata(dir).and_then(|m| m.modified()).ok();
    if let Some(t) = mtime {
        if let Some((at, files)) = SEEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(dir))
        {
            if *at == t {
                return files.clone();
            }
        }
    }
    let files = read_top_files(dir);
    if let Some(t) = mtime {
        SEEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(dir.to_path_buf(), (t, files.clone()));
    }
    files
}

fn read_top_files(dir: &Path) -> Vec<String> {
    // (the entry's own type, without a stat each; a link is followed)
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| t.is_file() || (t.is_symlink() && e.path().is_file()))
        })
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

fn has_suffix_kind(files: &[String], kind: &str) -> bool {
    files.iter().any(|f| {
        ["ts", "tsx", "js", "mjs", "cjs"]
            .iter()
            .any(|ext| f.ends_with(&format!(".{kind}.{ext}")))
    })
}

/// Whether a workspace component is an aspect: an `*.aspect.*` file (and no `*.env.*`), or the aspect env.
pub(crate) fn workspace_component_is_aspect(dir: &Path, env: Option<&str>) -> bool {
    let files = top_files(dir);
    if has_suffix_kind(&files, "env") {
        return false;
    }
    has_suffix_kind(&files, "aspect")
        || env.is_some_and(|e| {
            matches!(
                e.split('@').next().unwrap_or(e),
                "teambit.harmony/aspect" | "teambit.harmony/envs/core-aspect-env"
            )
        })
}

/// The application types a workspace component registers (its `*.app-type.*` files).
pub(crate) fn workspace_app_types(dir: &Path) -> Vec<String> {
    top_files(dir)
        .iter()
        .filter(|f| f.contains(".app-type."))
        .filter_map(|f| fs::read_to_string(dir.join(f)).ok())
        .filter_map(|src| app_type_name(&src))
        .collect()
}

/// Whether a workspace component is a Harmony app: an app file (legacy's `*.bit-app.*`, or `*.<type>.*` for an
/// application type an aspect registers - ApplicationMain.getAppPattern) that composes aspects (imports one).
pub(crate) fn is_harmony_app(dir: &Path, app_types: &BTreeSet<String>) -> bool {
    let files = top_files(dir);
    let kinds: Vec<&str> = std::iter::once("bit-app")
        .chain(app_types.iter().map(String::as_str))
        .collect();
    files
        .iter()
        .filter(|f| {
            kinds
                .iter()
                .any(|k| has_suffix_kind(std::slice::from_ref(f), k))
        })
        .filter_map(|f| fs::read_to_string(dir.join(f)).ok())
        .any(|src| imports_an_aspect(&src))
}

/// Whether source imports an aspect (`import { XAspect } from '…'`, `import XAspect from '…'`).
fn imports_an_aspect(src: &str) -> bool {
    let mut rest = src;
    while let Some(i) = rest.find("import") {
        let stmt = &rest[i + 6..];
        let end = stmt.find(" from ").unwrap_or(0).min(400);
        let bindings = &stmt[..end];
        if bindings
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
            .any(|w| w.len() > 6 && w.ends_with("Aspect"))
        {
            return true;
        }
        rest = stmt;
    }
    false
}

/// What every reference to an aspect becomes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    /// the workspace component's link (the node id the install links to the component)
    Workspace(String),
    /// the workspace's one version (`name@version`)
    Version(String),
}

/// A Harmony app's own aspect versions: aspect name → `name@version`.
#[derive(Clone, Debug)]
pub(crate) struct App {
    pub id: ComponentId,
    pub pins: BTreeMap<String, String>,
    /// the packages it depends on itself (an app without a stored graph: its context starts from their root nodes)
    pub direct: Vec<String>,
}

#[derive(Default, Debug)]
pub(crate) struct Rule {
    pub targets: BTreeMap<String, Target>,
    pub apps: Vec<App>,
    /// (name, range) an app pins that no known version satisfies: resolved for the app
    pub unresolved_pins: Vec<(ComponentId, String, String)>,
    /// a package with several versions, some not in the store yet: whether it's an aspect is known once fetched
    pub undecided: bool,
}

impl Rule {
    pub(crate) fn is_aspect(&self, name: &str) -> bool {
        self.targets.contains_key(name)
    }

    /// The bases an app pins (`name@version`), for every app.
    pub(crate) fn pinned_bases(&self) -> HashSet<String> {
        self.apps
            .iter()
            .flat_map(|a| a.pins.values().cloned())
            .collect()
    }

    /// The version (`name@version`) the Harmony app `app` pins for the aspect `name`, if it pins one.
    pub(crate) fn app_pins(&self, app: &ComponentId, name: &str) -> Option<&String> {
        self.apps
            .iter()
            .find(|a| a.id == *app)
            .and_then(|a| a.pins.get(name))
    }
}

/// What the workspace knows to plan the rule.
pub(crate) struct Inputs<'a> {
    pub edges: &'a BTreeMap<String, BTreeSet<String>>,
    pub root_votes: &'a BTreeMap<String, BTreeMap<String, usize>>,
    pub integrity: &'a BTreeMap<String, String>,
    /// workspace components that are aspects: package name → the node id linked to the component, and its version
    pub ws_aspects: &'a BTreeMap<String, (String, String)>,
    /// package names whose versions stay (envs, Bit's core aspects)
    pub exempt: &'a HashSet<String>,
    /// the workspace policy's ranges
    pub policy: &'a BTreeMap<String, String>,
    /// Harmony apps with what each declares (name, spec)
    pub apps: &'a [(ComponentId, Vec<(String, String)>)],
}

/// Decide the targets: which packages are aspects, and the version every reference to each gets.
pub(crate) fn plan(detector: &Detector, i: &Inputs) -> Rule {
    let mut versions: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |id: &str| {
        let base = split_node_id(id).0;
        if let Some((n, v)) = parse_node_id(base) {
            versions.entry(n).or_default().insert(v);
        }
    };
    for (id, deps) in i.edges {
        add(id);
        deps.iter().for_each(|d| add(d));
    }
    i.root_votes
        .values()
        .flat_map(|v| v.keys())
        .for_each(|id| add(id));
    versions.retain(|n, _| {
        !i.exempt.contains(n)
            && !crate::deps::core_aspects::is_core_aspect_package(n)
            && n.starts_with('@')
    });
    let kinds: Vec<(String, Vec<(String, Kind)>)> = versions
        .par_iter()
        .filter(|(n, _)| !i.ws_aspects.contains_key(*n))
        .map(|(n, vs)| {
            (
                n.clone(),
                vs.iter()
                    .map(|v| {
                        (
                            v.clone(),
                            detector.kind(
                                &format!("{n}@{v}"),
                                i.integrity.get(&format!("{n}@{v}")).map(String::as_str),
                            ),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let mut rule = Rule::default();
    for (name, (link, _)) in i.ws_aspects {
        rule.targets
            .insert(name.clone(), Target::Workspace(link.clone()));
    }
    for (name, vs) in kinds {
        let aspect = vs.iter().any(|(_, k)| *k == Kind::Aspect);
        if !aspect {
            rule.undecided |= vs.len() > 1
                && vs.iter().any(|(_, k)| *k == Kind::Unknown)
                && !vs.iter().any(|(_, k)| *k == Kind::Other);
            continue;
        }
        // versions the install can lay out (described: an integrity)
        let mut cands: Vec<(Semver, String)> = vs
            .iter()
            .filter(|(v, _)| i.integrity.contains_key(&format!("{name}@{v}")))
            .filter_map(|(v, _)| Semver::parse(v).map(|s| (s, v.clone())))
            .collect();
        if cands.is_empty() {
            continue;
        }
        cands.sort_by(|a, b| b.0.cmp(&a.0));
        let best_in = |r: &Range| {
            cands
                .iter()
                .find(|(s, _)| r.satisfies(s))
                .map(|(_, v)| v.clone())
        };
        // the policy's range, else the highest referenced: an aspect's newer version adds API its newer dependents call
        // (an older one most packages pin breaks them: "registerEnvoyTrustedCidrs is not a function"), and its older
        // dependents keep working with it
        let chosen = i
            .policy
            .get(&name)
            .and_then(|p| Range::parse(p))
            .and_then(|r| best_in(&r))
            .unwrap_or_else(|| cands[0].1.clone());
        rule.targets
            .insert(name.clone(), Target::Version(format!("{name}@{chosen}")));
    }
    // Harmony apps: a declared version the workspace's target doesn't satisfy is the app's own
    for (app, declared) in i.apps {
        let mut pins = BTreeMap::new();
        for (name, spec) in declared {
            let Some(target) = rule.targets.get(name) else {
                continue;
            };
            let Some(r) = Range::parse(spec) else {
                continue;
            };
            let workspace_version = match target {
                Target::Workspace(_) => i.ws_aspects.get(name).map(|(_, v)| v.clone()),
                Target::Version(base) => parse_node_id(base).map(|(_, v)| v),
            };
            if workspace_version
                .and_then(|v| Semver::parse(&v))
                .is_some_and(|v| r.satisfies(&v))
            {
                continue;
            }
            let best = versions
                .get(name)
                .into_iter()
                .flatten()
                .filter(|v| i.integrity.contains_key(&format!("{name}@{v}")))
                .filter_map(|v| Semver::parse(v).filter(|s| r.satisfies(s)).map(|s| (s, v)))
                .max_by(|a, b| a.0.cmp(&b.0));
            match best {
                Some((_, v)) => {
                    pins.insert(name.clone(), format!("{name}@{v}"));
                }
                None => rule
                    .unresolved_pins
                    .push((app.clone(), name.clone(), spec.clone())),
            }
        }
        if !pins.is_empty() {
            rule.apps.push(App {
                id: app.clone(),
                pins,
                direct: declared.iter().map(|(n, _)| n.clone()).collect(),
            });
        }
    }
    rule
}

/// What applying the rule changed.
#[derive(Default, Debug)]
pub(crate) struct Applied {
    /// aspect versions that went (each to its workspace copy)
    pub collapsed: BTreeSet<String>,
    /// the nodes of the apps' own contexts (their pinned aspects, and the variants that reach them)
    pub app_nodes: HashSet<String>,
    /// an app without a stored graph: (app, package, node) - its own dependencies' variants in its context, linked in its
    /// node_modules (one with a graph has them in its graph)
    pub app_links: Vec<(ComponentId, String, String)>,
    pub lock_changed: bool,
}

/// `id` with every aspect reference in it (the id itself, its peer groups) the workspace's: `canon` (name → node id).
fn map_id(id: &str, canon: &HashMap<String, String>) -> String {
    let (base, groups) = split_node_id(id);
    if let Some(c) = parse_node_id(base).and_then(|(n, _)| canon.get(&n)) {
        return c.clone();
    }
    let mut out = base.to_string();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for g in groups {
        let g = match parse_node_id(split_node_id(g).0).and_then(|(n, _)| canon.get(&n)) {
            Some(c) => split_node_id(c).0.to_string(),
            None => map_id(g, canon),
        };
        if seen.insert(g.clone()) {
            out.push_str(&format!("({g})"));
        }
    }
    out
}

fn reach(
    edges: &BTreeMap<String, BTreeSet<String>>,
    starts: impl IntoIterator<Item = String>,
) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = starts.into_iter().collect();
    while let Some(id) = stack.pop() {
        if let Some(deps) = edges.get(&id) {
            stack.extend(deps.iter().filter(|d| !seen.contains(*d)).cloned());
        }
        seen.insert(id);
    }
    seen
}

fn graph_roots(graphs: &[(ComponentId, Value)]) -> Vec<String> {
    graphs
        .iter()
        .flat_map(|(_, g)| {
            g["edges"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["id"] == ".")
        })
        .flat_map(|e| {
            e["neighbours"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["id"].as_str().map(String::from))
        })
        .collect()
}

/// Apply the rule to everything the install merged: the edges, the root votes, the components' graphs and bit.lock's
/// records (its resolved packages and roots). What only the replaced versions reached drops out.
pub(crate) fn apply(
    rule: &Rule,
    edges: &mut BTreeMap<String, BTreeSet<String>>,
    root_votes: &mut BTreeMap<String, BTreeMap<String, usize>>,
    graphs: &mut [(ComponentId, Value)],
    cache_pkgs: &mut BTreeMap<String, Value>,
    cache_roots: &mut BTreeMap<String, String>,
) -> Applied {
    let mut out = Applied::default();
    if rule.targets.is_empty() {
        return out;
    }
    let pinned = rule.pinned_bases();
    // name → the node every reference gets: the workspace link, or the version's complete copy (most dependencies, then
    // the shortest id)
    let canon: HashMap<String, String> = rule
        .targets
        .iter()
        .map(|(name, t)| {
            let id = match t {
                Target::Workspace(link) => link.clone(),
                Target::Version(base) => edges
                    .iter()
                    .filter(|(k, _)| split_node_id(k).0 == base)
                    .max_by(|a, b| {
                        a.1.len()
                            .cmp(&b.1.len())
                            .then(b.0.len().cmp(&a.0.len()))
                            .then(b.0.cmp(a.0))
                    })
                    .map(|(k, _)| k.clone())
                    .unwrap_or_else(|| base.clone()),
            };
            (name.clone(), id)
        })
        .collect();
    let canon_base = |name: &str| canon.get(name).map(|c| split_node_id(c).0.to_string());
    // a node's id once the rule applies: None when it goes (another version of an aspect)
    let key = |id: &str| -> Option<String> {
        let (base, groups) = split_node_id(id);
        let Some((name, _)) = parse_node_id(base) else {
            return Some(id.to_string());
        };
        if !rule.is_aspect(&name) {
            return Some(map_id(id, &canon));
        }
        let kept = pinned.contains(base)
            || (canon_base(&name).as_deref() == Some(base)
                && !matches!(rule.targets.get(&name), Some(Target::Workspace(_))));
        kept.then(|| {
            let mut out = base.to_string();
            for g in groups {
                out.push_str(&format!("({})", map_id(g, &canon)));
            }
            out
        })
    };
    let before = reach(
        edges,
        root_votes
            .values()
            .flat_map(|v| v.keys().cloned())
            .chain(graph_roots(graphs)),
    );
    let mut new_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, deps) in edges.iter() {
        let Some(new_id) = key(id) else {
            out.collapsed.insert(split_node_id(id).0.to_string());
            continue;
        };
        let mapped: Vec<String> = deps
            .iter()
            .map(|d| map_id(d, &canon))
            .filter(|d| *d != new_id)
            .collect();
        new_edges.entry(new_id).or_default().extend(mapped);
    }
    let mut new_votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for (name, votes) in root_votes.iter() {
        match rule.targets.get(name) {
            Some(Target::Workspace(_)) => {}
            Some(Target::Version(_)) => {
                let n = votes.values().fold(0usize, |a, b| a.saturating_add(*b));
                new_votes.insert(name.clone(), BTreeMap::from([(canon[name].clone(), n)]));
            }
            None => {
                let m = new_votes.entry(name.clone()).or_default();
                for (id, n) in votes {
                    *m.entry(map_id(id, &canon)).or_default() += n;
                }
            }
        }
    }
    // the apps' contexts
    let mut app_refs: HashMap<ComponentId, HashMap<String, String>> = HashMap::new();
    let mut plain_used: HashSet<String> = HashSet::new();
    let mut variant_of_pins: HashSet<String> = HashSet::new();
    for app in &rule.apps {
        let pin_id: HashMap<&str, String> = app
            .pins
            .iter()
            .filter_map(|(n, base)| {
                new_edges
                    .keys()
                    .filter(|k| split_node_id(k).0 == base)
                    .max_by(|a, b| {
                        new_edges[*a]
                            .len()
                            .cmp(&new_edges[*b].len())
                            .then(b.len().cmp(&a.len()))
                    })
                    .map(|k| (n.as_str(), k.clone()))
            })
            .collect();
        if pin_id.is_empty() {
            continue;
        }
        let pin_name = |d: &str| {
            parse_node_id(d)
                .map(|(n, _)| n)
                .filter(|n| pin_id.contains_key(n.as_str()))
        };
        // the pinned aspects each node reaches in the app's context (a reference to a pinned aspect is the pin, whose
        // own dependencies then count)
        let mut reaches: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
        let ctx_dep = |d: &String| -> String {
            pin_name(d)
                .map(|n| pin_id[n.as_str()].clone())
                .unwrap_or_else(|| d.clone())
        };
        for (id, deps) in &new_edges {
            for d in deps {
                let target = ctx_dep(d);
                dependents.entry(target).or_default().push(id.clone());
                if let Some(n) = pin_name(d) {
                    reaches.entry(id.clone()).or_default().insert(n);
                }
            }
        }
        let mut work: Vec<String> = reaches.keys().cloned().collect();
        while let Some(id) = work.pop() {
            let mine = reaches.get(&id).cloned().unwrap_or_default();
            for p in dependents.get(&id).into_iter().flatten() {
                let e = reaches.entry(p.clone()).or_default();
                let len = e.len();
                e.extend(mine.iter().cloned());
                if e.len() != len {
                    work.push(p.clone());
                }
            }
        }
        let variant = |id: &str| -> String {
            let self_name = parse_node_id(id).map(|(n, _)| n).unwrap_or_default();
            let pins: Vec<String> = reaches
                .get(id)
                .into_iter()
                .flatten()
                .filter(|n| **n != self_name)
                .map(|n| split_node_id(&pin_id[n.as_str()]).0.to_string())
                .collect();
            if pins.is_empty() {
                return id.to_string();
            }
            let mut out = id.to_string();
            for p in pins {
                out.push_str(&format!("({p})"));
            }
            out
        };
        let ctx_ref = |d: &String| -> String { variant(&ctx_dep(d)) };
        let pinned_ids: HashSet<&String> = pin_id.values().collect();
        let mut stack: Vec<String> = pin_id.values().cloned().collect();
        let mut refs: HashMap<String, String> = HashMap::new();
        if let Some((_, g)) = graphs.iter().find(|(id, _)| *id == app.id) {
            for raw in graph_roots(std::slice::from_ref(&(app.id.clone(), g.clone()))) {
                let mapped = map_id(&raw, &canon);
                refs.insert(raw, ctx_ref(&mapped));
                stack.push(mapped);
            }
        } else {
            // no stored graph: its own dependencies are the root's nodes - those reaching a pinned aspect get a variant
            for name in app
                .direct
                .iter()
                .filter(|n| !pin_id.contains_key(n.as_str()))
            {
                let Some((id, _)) = new_votes
                    .get(name)
                    .and_then(|v| v.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))))
                else {
                    continue;
                };
                let v = variant(id);
                if v != *id {
                    out.app_links.push((app.id.clone(), name.clone(), v));
                    stack.push(id.clone());
                }
            }
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut added: Vec<(String, BTreeSet<String>)> = Vec::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n.clone()) {
                continue;
            }
            let v = variant(&n);
            if v == n && !pinned_ids.contains(&n) {
                continue;
            }
            if v == n {
                plain_used.insert(n.clone());
            } else if pinned_ids.contains(&n) {
                variant_of_pins.insert(n.clone());
            }
            out.app_nodes.insert(v.clone());
            let deps: BTreeSet<String> = new_edges
                .get(&n)
                .into_iter()
                .flatten()
                .map(&ctx_ref)
                .filter(|d| *d != v)
                .collect();
            stack.extend(new_edges.get(&n).into_iter().flatten().map(&ctx_dep));
            added.push((v, deps));
        }
        for (v, deps) in added {
            new_edges.entry(v).or_default().extend(deps);
        }
        for (name, id) in &pin_id {
            let v = variant(id);
            out.app_nodes.insert(v.clone());
            refs.entry(format!("pin:{name}")).or_insert(v);
        }
        app_refs.insert(app.id.clone(), refs);
    }
    // a pin only its apps' variants use isn't a node of its own
    for id in variant_of_pins.difference(&plain_used) {
        new_edges.remove(id);
    }
    // the components' graphs: an app's direct dependencies in its context (its pins added), the others' the workspace's
    for (cid, g) in graphs.iter_mut() {
        let refs = app_refs.get(cid);
        for e in g["edges"].as_array_mut().into_iter().flatten() {
            let root = e["id"] == ".";
            if !root {
                if let Some(k) = e["id"].as_str().and_then(&key) {
                    e["id"] = Value::String(k);
                }
            }
            let Some(nbs) = e["neighbours"].as_array_mut() else {
                continue;
            };
            for n in nbs.iter_mut() {
                let Some(raw) = n["id"].as_str().map(String::from) else {
                    continue;
                };
                let new = match refs.filter(|_| root).and_then(|r| r.get(&raw)) {
                    Some(v) => v.clone(),
                    None => map_id(&raw, &canon),
                };
                n["id"] = Value::String(new);
            }
            if let (true, Some(refs)) = (root, refs) {
                for (k, v) in refs.iter().filter(|(k, _)| k.starts_with("pin:")) {
                    let name = &k[4..];
                    let has = nbs.iter().any(|n| {
                        n["id"]
                            .as_str()
                            .and_then(parse_node_id)
                            .is_some_and(|(n, _)| n == name)
                    });
                    if has {
                        for n in nbs.iter_mut().filter(|n| {
                            n["id"]
                                .as_str()
                                .and_then(parse_node_id)
                                .is_some_and(|(n, _)| n == name)
                        }) {
                            n["id"] = Value::String(v.clone());
                        }
                    } else {
                        nbs.push(json!({ "id": v }));
                    }
                }
            }
        }
    }
    // what only the replaced versions reached drops out (what nothing reached before - components' own copies - stays)
    let before_mapped: HashSet<String> = before.iter().filter_map(|id| key(id)).collect();
    let after = reach(
        &new_edges,
        new_votes
            .values()
            .flat_map(|v| v.keys().cloned())
            .chain(graph_roots(graphs))
            .chain(out.app_nodes.iter().cloned()),
    );
    new_edges.retain(|id, _| after.contains(id) || !before_mapped.contains(id));
    *edges = new_edges;
    *root_votes = new_votes;

    // bit.lock: each resolved package's dependencies and the roots; the replaced versions' records go
    let lock_ref = |d: &str| split_node_id(&map_id(d, &canon)).0.to_string();
    let lock_reach = |pkgs: &BTreeMap<String, Value>, start: Vec<String>| -> HashSet<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack = start;
        while let Some(id) = stack.pop() {
            if seen.insert(id.clone()) {
                stack.extend(
                    pkgs.get(&id)
                        .and_then(|p| p["deps"].as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|d| d.as_str().map(String::from)),
                );
            }
        }
        seen
    };
    let referenced: HashSet<String> = cache_pkgs
        .values()
        .flat_map(|p| {
            p["deps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_str().map(String::from))
        })
        .collect();
    let sources: Vec<String> = cache_pkgs
        .keys()
        .filter(|id| !referenced.contains(*id))
        .cloned()
        .collect();
    let lock_before = lock_reach(
        cache_pkgs,
        cache_roots
            .values()
            .cloned()
            .chain(sources.iter().cloned())
            .collect(),
    );
    let len = cache_pkgs.len();
    cache_pkgs.retain(|id, _| key(id).is_some());
    for (id, p) in cache_pkgs.iter_mut() {
        let Some(deps) = p["deps"].as_array() else {
            continue;
        };
        let mut new: Vec<String> = Vec::new();
        for d in deps.iter().filter_map(|d| d.as_str()) {
            let t = lock_ref(d);
            if t != *id && !new.contains(&t) {
                new.push(t);
            }
        }
        if deps
            .iter()
            .filter_map(|d| d.as_str())
            .ne(new.iter().map(String::as_str))
        {
            p["deps"] = json!(new);
            out.lock_changed = true;
        }
    }
    let roots_before = cache_roots.clone();
    *cache_roots = std::mem::take(cache_roots)
        .into_iter()
        .filter(|(name, _)| !matches!(rule.targets.get(name), Some(Target::Workspace(_))))
        .map(|(name, id)| {
            let id = match rule.targets.get(&name) {
                Some(Target::Version(base)) => base.clone(),
                _ => map_id(&id, &canon),
            };
            (name, id)
        })
        .collect();
    out.lock_changed |= roots_before != *cache_roots;
    let kept_sources = sources.into_iter().filter(|id| cache_pkgs.contains_key(id));
    let lock_after = lock_reach(
        cache_pkgs,
        cache_roots
            .values()
            .cloned()
            .chain(kept_sources)
            .chain(pinned.iter().cloned())
            .collect(),
    );
    cache_pkgs.retain(|id, _| !lock_before.contains(id) || lock_after.contains(id));
    out.lock_changed |= cache_pkgs.len() != len;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn cid(s: &str) -> ComponentId {
        ComponentId::parse_scoped(s).0
    }

    #[test]
    fn app_type_names() {
        assert_eq!(
            app_type_name("export class CloudAppType {\n  name = 'bit-cloud';\n}").as_deref(),
            Some("bit-cloud")
        );
        assert_eq!(
            app_type_name("this.name = \"harmony\";").as_deref(),
            Some("harmony")
        );
        assert_eq!(
            app_type_name("_defineProperty(this, \"name\", 'react-app');").as_deref(),
            Some("react-app")
        );
        assert_eq!(app_type_name("const filename = 'x';"), None);
    }

    #[test]
    fn an_app_file_composing_aspects() {
        assert!(imports_an_aspect(
            "import { join } from 'path';\nimport { HopeAspect } from '@teambit/hope.hope';\n"
        ));
        assert!(imports_an_aspect(
            "import ReactAspect from '@teambit/react';"
        ));
        assert!(!imports_an_aspect("import { ReactApp } from '@bitdev/react.app-types.react-app';\nexport default ReactApp.from({});"));
    }

    #[test]
    fn every_reference_gets_the_one_copy() {
        let mut rule = Rule::default();
        rule.targets
            .insert("@s/ws".into(), Target::Workspace("@s/ws@1.0.0".into()));
        rule.targets
            .insert("@s/x".into(), Target::Version("@s/x@2.0.0".into()));
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("a@1.0.0".into(), set(&["@s/ws@0.0.1", "@s/x@1.0.0"]));
        edges.insert(
            "b@1.0.0(@s/x@1.0.0)".into(),
            set(&["@s/ws@0.0.2", "@s/x@1.0.0"]),
        );
        edges.insert("@s/x@1.0.0".into(), set(&["only-old@1.0.0"]));
        edges.insert("@s/x@2.0.0".into(), set(&["c@1.0.0"]));
        edges.insert("@s/ws@0.0.1".into(), set(&["ws-old@1.0.0"]));
        let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        for id in ["a@1.0.0", "b@1.0.0(@s/x@1.0.0)", "@s/x@2.0.0"] {
            votes.insert(
                parse_node_id(id).unwrap().0,
                BTreeMap::from([(id.to_string(), 1)]),
            );
        }
        let mut lock: BTreeMap<String, Value> = BTreeMap::new();
        lock.insert("a@1.0.0".into(), json!({ "deps": ["@s/x@1.0.0"] }));
        lock.insert("@s/x@1.0.0".into(), json!({ "deps": ["only-old@1.0.0"] }));
        lock.insert("only-old@1.0.0".into(), json!({ "deps": [] }));
        lock.insert("@s/x@2.0.0".into(), json!({ "deps": [] }));
        let mut roots = BTreeMap::from([
            ("a".to_string(), "a@1.0.0".to_string()),
            ("@s/x".to_string(), "@s/x@2.0.0".to_string()),
        ]);
        let applied = apply(
            &rule,
            &mut edges,
            &mut votes,
            &mut [],
            &mut lock,
            &mut roots,
        );
        assert_eq!(edges["a@1.0.0"], set(&["@s/ws@1.0.0", "@s/x@2.0.0"]));
        assert_eq!(
            edges["b@1.0.0(@s/x@2.0.0)"],
            set(&["@s/ws@1.0.0", "@s/x@2.0.0"])
        );
        assert!(
            !edges.contains_key("@s/x@1.0.0")
                && !edges.contains_key("only-old@1.0.0")
                && !edges.contains_key("@s/ws@0.0.1")
        );
        assert_eq!(applied.collapsed, set(&["@s/x@1.0.0", "@s/ws@0.0.1"]));
        assert_eq!(lock["a@1.0.0"]["deps"], json!(["@s/x@2.0.0"]));
        assert!(!lock.contains_key("@s/x@1.0.0") && !lock.contains_key("only-old@1.0.0"));
    }

    #[test]
    fn an_apps_pin_is_its_own_context() {
        let mut rule = Rule::default();
        rule.targets
            .insert("@s/x".into(), Target::Version("@s/x@2.0.0".into()));
        rule.apps.push(App {
            id: cid("s.app/app"),
            pins: BTreeMap::from([("@s/x".to_string(), "@s/x@1.0.0".to_string())]),
            direct: vec![],
        });
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        edges.insert("user@1.0.0".into(), set(&["@s/x@1.0.0"]));
        edges.insert("@s/x@1.0.0".into(), set(&[]));
        edges.insert("@s/x@2.0.0".into(), set(&[]));
        let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
        votes.insert(
            "user".into(),
            BTreeMap::from([("user@1.0.0".to_string(), 1)]),
        );
        votes.insert(
            "@s/x".into(),
            BTreeMap::from([("@s/x@2.0.0".to_string(), 1)]),
        );
        let mut graphs = vec![(
            cid("s.app/app"),
            json!({ "edges": [{ "id": ".", "neighbours": [{ "id": "user@1.0.0" }] }] }),
        )];
        let applied = apply(
            &rule,
            &mut edges,
            &mut votes,
            &mut graphs,
            &mut BTreeMap::new(),
            &mut BTreeMap::new(),
        );
        // the workspace's user gets 2.0.0; the app's user is a variant with the app's 1.0.0
        assert_eq!(edges["user@1.0.0"], set(&["@s/x@2.0.0"]));
        assert_eq!(edges["user@1.0.0(@s/x@1.0.0)"], set(&["@s/x@1.0.0"]));
        assert!(edges.contains_key("@s/x@1.0.0"));
        assert!(
            applied.app_nodes.contains("user@1.0.0(@s/x@1.0.0)")
                && applied.app_nodes.contains("@s/x@1.0.0")
        );
        let nbs: Vec<&str> = graphs[0].1["edges"][0]["neighbours"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(nbs, ["user@1.0.0(@s/x@1.0.0)", "@s/x@1.0.0"]);
    }
}
