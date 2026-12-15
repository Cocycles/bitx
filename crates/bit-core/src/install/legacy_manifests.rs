//! The project manifests legacy's install hands pnpm (Bit 2.2.164, root components on): one per workspace component,
//! the workspace root, and one root per env under `node_modules/.bit_roots`. pnpm-lock.yaml's importers record them,
//! and pnpm installs a lockfile as is ("Lockfile is up to date, resolution step is skipped") only when every importer
//! matches its manifest - so a pnpm-lock.yaml bitx writes keeps its versions under a legacy `bit install` only with
//! these manifests, specifier for specifier.
//!
//! Legacy's steps, each mirrored here:
//! - a component (workspace-manifest-factory `buildComponentDependenciesMap`): its dependency list as a manifest
//!   (`toDependenciesManifest`: snaps as `0.0.0-<hash>`), workspace components left out but referenced as
//!   `workspace:*` (`referenceLocalPackages`, isolated linker, not for aspects/envs), `@teambit/legacy` dropped,
//!   root-policy packages it misses added;
//! - the root (`dedupeDependencies`): every package hoisted at the range most components agree on
//!   (hoist-dependencies), the workspace policy merged in, workspace references dropped;
//! - env peers (`mergeEnvPeersToRoot`): a peer every env asks at one version goes to the root, one envs disagree on
//!   goes into each component at its env's version (`injectConflictingPeersToComponents`);
//! - `WorkspaceManifest.toJson`: the root's peers copied to its dependencies, the env peers added where missing;
//! - pnpm's readPackage hook (`readWorkspacePackageHook`): a component's (and the root's) peers merged into its
//!   dependencies, `workspace:` references dropped - the raw manifest stays for the component's injected copy;
//! - install's `_getEnvManifests`: an env root depends on the env's forced peers, every workspace component
//!   (`workspace:*`) and the env's package (an env from outside the workspace and not a core env).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::semver_intersect::{intersect, is_range, version_gt};

/// One workspace component, as legacy's dependency list has it.
#[derive(Debug, Clone, Default)]
pub struct Comp {
    /// its directory, relative to the workspace
    pub dir: String,
    pub package_name: String,
    /// the env id legacy keys its policy by (any stable string per env)
    pub env: String,
    /// packages in recorded order
    pub packages: Vec<Pkg>,
    /// component dependencies in recorded order
    pub components: Vec<CompDep>,
    /// imported packages nothing installs: (name, imported from a dev file)
    pub missing: Vec<(String, bool)>,
}

#[derive(Debug, Clone)]
pub struct Pkg {
    pub name: String,
    pub version: String,
    /// `runtime`, `dev` or `peer`
    pub lifecycle: String,
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub struct CompDep {
    pub package_name: String,
    /// its version as recorded (a snap's hash, a tag)
    pub version: String,
    /// `runtime`, `dev` or `peer`
    pub lifecycle: String,
    /// a workspace component: linked, not installed
    pub in_workspace: bool,
    /// an aspect the component is configured with (its env among them)
    pub extension: bool,
}

/// An env the workspace's components use.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// the id its components' `env` field holds
    pub id: String,
    /// env.jsonc `peers` at their `version` (the env's own policy): (name, version, workspaceSingleton, override)
    pub self_peers: Vec<(String, String, bool, bool)>,
    /// the env's package when it isn't a core env nor a workspace component: (name, version)
    pub package: Option<(String, String)>,
    /// its root's directory, relative to the workspace (`node_modules/.bit_roots/<id>`)
    pub root_dir: String,
}

/// An app component: legacy gives it a root of its own.
#[derive(Debug, Clone, Default)]
pub struct App {
    /// the app component's package
    pub package_name: String,
    /// its root's directory, relative to the workspace (`node_modules/.bit_roots/<id>`)
    pub root_dir: String,
}

#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub comps: Vec<Comp>,
    pub apps: Vec<App>,
    /// in the order legacy lists them (`_getAllUsedEnvIds`)
    pub envs: Vec<Env>,
    /// the workspace policy: (name, version, lifecycle)
    pub root_policy: Vec<(String, String, String)>,
    /// dependency-resolver `overrides`
    pub overrides: Map<String, Value>,
}

/// A project as pnpm gets it: `manifest` after Bit's readPackage hook (what its importer records), `raw` before it (what
/// its injected copy depends on, `workspace:*` references included) when the two differ.
#[derive(Debug, Clone)]
pub struct Project {
    pub dir: String,
    pub name: Option<String>,
    pub manifest: Manifest,
    pub raw: Option<Manifest>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Manifest {
    pub dependencies: Map<String, Value>,
    pub optional_dependencies: Map<String, Value>,
    pub dev_dependencies: Map<String, Value>,
    pub peer_dependencies: Map<String, Value>,
    /// peers marked optional
    pub optional_peers: BTreeSet<String>,
}

impl Manifest {
    fn section(&mut self, lifecycle: &str) -> &mut Map<String, Value> {
        match lifecycle {
            "dev" => &mut self.dev_dependencies,
            "peer" => &mut self.peer_dependencies,
            "optional" => &mut self.optional_dependencies,
            _ => &mut self.dependencies,
        }
    }

    fn has(&self, name: &str) -> bool {
        self.dependencies.contains_key(name)
            || self.dev_dependencies.contains_key(name)
            || self.peer_dependencies.contains_key(name)
            || self.optional_dependencies.contains_key(name)
    }

    /// As JSON (the dump bitx can write for comparing with legacy's).
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert(
            "dependencies".into(),
            Value::Object(self.dependencies.clone()),
        );
        m.insert(
            "optionalDependencies".into(),
            Value::Object(self.optional_dependencies.clone()),
        );
        m.insert(
            "devDependencies".into(),
            Value::Object(self.dev_dependencies.clone()),
        );
        m.insert(
            "peerDependencies".into(),
            Value::Object(self.peer_dependencies.clone()),
        );
        Value::Object(m)
    }
}

/// `{...first, ...second}`: second's keys win, first's order first.
fn spread(first: &Map<String, Value>, second: &Map<String, Value>) -> Map<String, Value> {
    let mut out = first.clone();
    for (k, v) in second {
        out.insert(k.clone(), v.clone());
    }
    out
}

/// legacy snapToSemver: a snap's hash as `0.0.0-<hash>`
fn snap_to_semver(v: &str) -> String {
    if crate::hash::is_hash(v) {
        format!("0.0.0-{v}")
    } else {
        v.to_string()
    }
}

/// `+`, `+^`, `+~`: "the version the workspace has"
fn is_plus(v: &str) -> bool {
    matches!(v, "+" | "+^" | "+~")
}

/// resolvePlusVersion
fn resolve_plus(v: &str, found: Option<&str>) -> String {
    let Some(found) = found else {
        return "*".to_string();
    };
    let bare = found.trim_start_matches(['^', '~']);
    match v {
        "+" => found.to_string(),
        "+^" => format!("^{bare}"),
        "+~" => format!("~{bare}"),
        _ => v.to_string(),
    }
}

/// A component's manifest before dedupe and env peers (buildComponentDependenciesMap).
fn component_manifest(c: &Comp, root_policy: &[(String, String, String)]) -> Manifest {
    let mut m = Manifest::default();
    let mut before_filter: BTreeSet<String> = BTreeSet::new();
    let mut additional = Map::new();
    for d in &c.components {
        if d.in_workspace && !d.extension && d.package_name != "@teambit/harmony" {
            additional.insert(d.package_name.clone(), Value::String("workspace:*".into()));
        }
    }
    // toDependenciesManifest over the list without the workspace's components: components then packages, as the list
    // has them (dependency-list-factory: component dependencies first)
    for d in &c.components {
        before_filter.insert(d.package_name.clone());
        if d.in_workspace || d.version.is_empty() {
            continue;
        }
        m.section(&d.lifecycle).insert(
            d.package_name.clone(),
            Value::String(snap_to_semver(&d.version)),
        );
    }
    let ws_names: BTreeSet<&str> = c
        .components
        .iter()
        .filter(|d| d.in_workspace)
        .map(|d| d.package_name.as_str())
        .collect();
    for p in &c.packages {
        before_filter.insert(p.name.clone());
        if p.name == "@teambit/legacy" || ws_names.contains(p.name.as_str()) {
            continue;
        }
        let section = if p.optional && p.lifecycle == "runtime" {
            "optional"
        } else {
            p.lifecycle.as_str()
        };
        m.section(section)
            .insert(p.name.clone(), Value::String(snap_to_semver(&p.version)));
        if p.optional && p.lifecycle == "peer" {
            m.optional_peers.insert(p.name.clone());
        }
    }
    // root-policy packages the component imports without declaring them
    let root_deps: Vec<&(String, String, String)> = root_policy
        .iter()
        .filter(|(_, _, l)| l == "runtime")
        .collect();
    let runtime_missing: Vec<&str> = c
        .missing
        .iter()
        .filter(|(_, dev)| !dev)
        .map(|(n, _)| n.as_str())
        .collect();
    let dev_missing: Vec<&str> = c
        .missing
        .iter()
        .filter(|(n, dev)| *dev && !runtime_missing.contains(&n.as_str()))
        .map(|(n, _)| n.as_str())
        .collect();
    let mut missing_runtime = Map::new();
    let mut missing_dev = Map::new();
    for (name, version, _) in root_deps {
        if before_filter.contains(name) {
            continue;
        }
        if runtime_missing.contains(&name.as_str()) {
            missing_runtime.insert(name.clone(), Value::String(version.clone()));
        } else if dev_missing.contains(&name.as_str()) {
            missing_dev.insert(name.clone(), Value::String(version.clone()));
        }
    }
    m.dependencies = spread(&spread(&missing_runtime, &additional), &m.dependencies);
    m.dev_dependencies = spread(&missing_dev, &m.dev_dependencies);
    m
}

/// One component's entry in the dedupe index
struct Item {
    range: String,
    lifecycle: &'static str,
}

fn key_of(lifecycle: &str) -> &'static str {
    match lifecycle {
        "dev" => "dev",
        "peer" => "peer",
        "optional" => "optional",
        _ => "runtime",
    }
}

/// hoist-dependencies `findMostCommonVersion`: the most frequent, ties to the higher version (lodash countBy order)
fn most_common(versions: &[&str]) -> (String, usize) {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for v in versions {
        match counts.iter_mut().find(|(x, _)| x == v) {
            Some(e) => e.1 += 1,
            None => counts.push((v, 1)),
        }
    }
    let mut best = ("0.0.0".to_string(), 0usize);
    for (v, n) in counts {
        if n > best.1 || (n == best.1 && version_gt(v, &best.0)) {
            best = (v.to_string(), n);
        }
    }
    best
}

/// hoist-dependencies `findBestRange`: the intersection of the most ranges (combinations by total count, highest first;
/// lodash sortBy is stable and the list is reversed, so among equal totals the later combination wins)
fn best_range(ranges: &[&str]) -> (Vec<String>, String, usize) {
    let mut uniq: Vec<&str> = Vec::new();
    for r in ranges {
        if !uniq.contains(r) {
            uniq.push(r);
        }
    }
    let count = |r: &str| ranges.iter().filter(|x| **x == r).count();
    // arrayCombinations: by size 1..n-1 in lexicographic index order, then the whole array
    let mut combos: Vec<Vec<&str>> = Vec::new();
    fn rec<'a>(n: usize, src: &[&'a str], got: Vec<&'a str>, all: &mut Vec<Vec<&'a str>>) {
        if n == 0 {
            if !got.is_empty() {
                all.push(got);
            }
            return;
        }
        for j in 0..src.len() {
            let mut g = got.clone();
            g.push(src[j]);
            rec(n - 1, &src[j + 1..], g, all);
        }
    }
    if uniq.len() <= 16 {
        for i in 0..uniq.len() {
            rec(i, &uniq, Vec::new(), &mut combos);
        }
    }
    combos.push(uniq.clone());
    let mut with_total: Vec<(Vec<&str>, usize)> = combos
        .into_iter()
        .map(|c| {
            let t = c.iter().map(|r| count(r)).sum();
            (c, t)
        })
        .collect();
    with_total.sort_by_key(|(_, t)| *t);
    with_total.reverse();
    for (combo, total) in with_total {
        if let Some(r) = intersect(&combo) {
            return (combo.into_iter().map(String::from).collect(), r, total);
        }
    }
    (Vec::new(), "0.0.0".to_string(), 0)
}

/// The range legacy's root manifest gives a package the components declare differently (dedupeDependencies): the most
/// common exact version, or the intersection of the most ranges (`*` and `^5.4.5` → `>=5.4.5 <6.0.0`), whichever more
/// components agree on - the root's version is the one that satisfies it, never the newest `*` allows.
pub(crate) fn root_range(ranges: &[&str]) -> String {
    if ranges.iter().all(|r| *r == ranges[0]) {
        return ranges.first().map(|r| r.to_string()).unwrap_or_default();
    }
    let (versions, range_items): (Vec<&str>, Vec<&str>) =
        ranges.iter().partition(|r| is_range(r) != Some(true));
    if range_items.is_empty() {
        return most_common(&versions).0;
    }
    if versions.is_empty() {
        return best_range(ranges).1;
    }
    let (common, common_count) = most_common(&versions);
    let (_, best, best_count) = best_range(ranges);
    if best_count < common_count {
        common
    } else {
        best
    }
}

/// Which of a package's component items (range, lifecycle) legacy's dedupe leaves in the component's own manifest
/// (hoistDependencies, no root components): none when one range is declared; peers only, all (as peers); exact
/// versions only, those other than the most common; ranges only, those outside the intersection the root takes; both,
/// the same (the most common version can't outcount the intersection, which counts it too). pnpm then links into the component's node_modules the kept ones
/// whose version differs from the root's (dedupeDirectDeps).
#[cfg(test)]
pub(crate) fn kept_in_component(items: &[(&str, &str)]) -> Vec<bool> {
    let ranges: Vec<&str> = items.iter().map(|(r, _)| *r).collect();
    if items.len() <= 1 || ranges.iter().all(|r| *r == ranges[0]) {
        return vec![false; items.len()];
    }
    if items.iter().all(|(_, l)| *l == "peer") {
        return vec![true; items.len()];
    }
    let (versions, range_items): (Vec<&str>, Vec<&str>) =
        ranges.iter().partition(|r| is_range(r) != Some(true));
    if range_items.is_empty() {
        let common = most_common(&versions).0;
        return ranges.iter().map(|r| *r != common).collect();
    }
    let (combo, _, best_count) = best_range(&ranges);
    if !versions.is_empty() && best_count < most_common(&versions).1 {
        return vec![true; items.len()];
    }
    ranges
        .iter()
        .map(|r| !combo.iter().any(|c| c == r))
        .collect()
}

#[derive(Default)]
struct Deduped {
    root: BTreeMap<&'static str, Map<String, Value>>,
}

impl Deduped {
    fn set(&mut self, lifecycle: &str, name: &str, version: &str) {
        self.root
            .entry(key_of(lifecycle))
            .or_default()
            .insert(name.to_string(), Value::String(version.to_string()));
    }
}

/// dedupeDependencies with root components on: the root's dependencies (components keep their full manifests).
fn dedupe(root_policy: &[(String, String, String)], comps: &[Manifest]) -> Deduped {
    // indexByDepId: package → items, in component then field order
    let mut index: Vec<(String, Vec<Item>)> = Vec::new();
    for m in comps {
        for (section, lifecycle) in [
            (&m.dependencies, "runtime"),
            (&m.optional_dependencies, "optional"),
            (&m.dev_dependencies, "dev"),
            (&m.peer_dependencies, "peer"),
        ] {
            for (name, v) in section {
                let item = Item {
                    range: v.as_str().unwrap_or_default().to_string(),
                    lifecycle,
                };
                match index.iter_mut().find(|(n, _)| n == name) {
                    Some((_, items)) => items.push(item),
                    None => index.push((name.clone(), vec![item])),
                }
            }
        }
    }
    let mut out = Deduped::default();
    for (name, items) in &index {
        // preserved: a root policy entry wins
        if let Some((_, v, l)) = root_policy.iter().find(|(n, _, _)| n == name) {
            out.set(l, name, v);
            continue;
        }
        let ranges: Vec<&str> = items.iter().map(|i| i.range.as_str()).collect();
        let all_same = ranges.iter().all(|r| *r == ranges[0]);
        if items.len() == 1 || all_same {
            out.set(items[0].lifecycle, name, &items[0].range);
            continue;
        }
        // (peers only: kept in the components, and hoisted too since root components dedupe peers)
        let lifecycle = if items.iter().any(|i| i.lifecycle == "runtime") {
            "runtime"
        } else {
            "dev"
        };
        out.set(lifecycle, name, &root_range(&ranges));
    }
    // mergeWithRootDeps: the workspace policy's other packages
    for (name, v, l) in root_policy {
        let exists = ["runtime", "dev", "peer"]
            .iter()
            .any(|k| out.root.get(k).is_some_and(|m| m.contains_key(name)));
        if !exists {
            out.set(l, name, v);
        }
    }
    // excludeWorkspaceDependencies
    for m in out.root.values_mut() {
        m.retain(|_, v| {
            v.as_str()
                .is_some_and(|s| !s.starts_with("file:") && !s.starts_with("workspace:"))
        });
    }
    out
}

/// readWorkspacePackageHook: peers merged into dependencies, `workspace:` references dropped
fn importer_view(m: &Manifest) -> Manifest {
    let mut out = m.clone();
    let deps: Map<String, Value> = m
        .dependencies
        .iter()
        .filter(|(_, v)| !v.as_str().unwrap_or_default().starts_with("workspace:"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.dependencies = spread(&m.peer_dependencies, &deps);
    out
}

/// removeCoreDependencies: `@teambit/legacy` and `@teambit/harmony` (not their links)
fn remove_core(m: &mut Manifest) {
    for name in ["@teambit/legacy", "@teambit/harmony"] {
        if m.dependencies
            .get(name)
            .and_then(Value::as_str)
            .is_some_and(|v| !v.starts_with("link:"))
        {
            m.dependencies.shift_remove(name);
        }
        m.peer_dependencies.shift_remove(name);
    }
}

/// Legacy's manifests for the workspace, and the overrides it installs with (the env peers' `override`s, the
/// workspace's own, the core packages removed).
pub fn manifests(inp: &Inputs) -> (Vec<Project>, Map<String, Value>) {
    let ws_names: BTreeSet<&str> = inp.comps.iter().map(|c| c.package_name.as_str()).collect();
    let mut comp_manifests: Vec<Manifest> = inp
        .comps
        .iter()
        .map(|c| component_manifest(c, &inp.root_policy))
        .collect();
    let deduped = dedupe(&inp.root_policy, &comp_manifests);

    // mergeEnvPeersToRoot: package → version → envs, in component order
    let env_of = |id: &str| inp.envs.iter().find(|e| e.id == id);
    let mut peer_versions: Vec<(String, Vec<(String, Vec<String>)>)> = Vec::new();
    let mut singleton: BTreeSet<String> = BTreeSet::new();
    let mut override_flag: BTreeSet<String> = BTreeSet::new();
    for c in &inp.comps {
        let Some(env) = env_of(&c.env) else { continue };
        for (name, version, single, over) in &env.self_peers {
            if ws_names.contains(name.as_str()) {
                continue;
            }
            let entry = match peer_versions.iter_mut().position(|(n, _)| n == name) {
                Some(i) => &mut peer_versions[i].1,
                None => {
                    peer_versions.push((name.clone(), Vec::new()));
                    &mut peer_versions.last_mut().unwrap().1
                }
            };
            match entry.iter_mut().find(|(v, _)| v == version) {
                Some((_, envs)) => {
                    if !envs.contains(&env.id) {
                        envs.push(env.id.clone());
                    }
                }
                None => entry.push((version.clone(), vec![env.id.clone()])),
            }
            if *single {
                singleton.insert(name.clone());
            }
            if *over {
                override_flag.insert(name.clone());
            }
        }
    }
    let mut root_env_peers: Vec<(String, String)> = Vec::new();
    let mut peer_overrides = Map::new();
    let mut env_overrides: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for (name, versions) in &peer_versions {
        if versions.len() == 1 {
            root_env_peers.push((name.clone(), versions[0].0.clone()));
            if override_flag.contains(name) && !is_plus(&versions[0].0) {
                peer_overrides.insert(name.clone(), Value::String(versions[0].0.clone()));
            }
            continue;
        }
        if singleton.contains(name) || override_flag.contains(name) {
            let chosen = conflicting_peer_version(versions);
            root_env_peers.push((name.clone(), chosen.clone()));
            if override_flag.contains(name) && !is_plus(&chosen) {
                peer_overrides.insert(name.clone(), Value::String(chosen));
            }
        } else {
            for (version, envs) in versions {
                if is_plus(version) {
                    continue;
                }
                for e in envs {
                    env_overrides
                        .entry(e.clone())
                        .or_default()
                        .insert(name.clone(), Value::String(version.clone()));
                }
            }
        }
    }
    for (c, m) in inp.comps.iter().zip(comp_manifests.iter_mut()) {
        if let Some(o) = env_overrides.get(&c.env) {
            m.dependencies = spread(o, &m.dependencies);
        }
    }

    let mut projects = Vec::new();
    for (c, m) in inp.comps.iter().zip(&comp_manifests) {
        let mut raw = m.clone();
        remove_core(&mut raw);
        let view = importer_view(&raw);
        projects.push(Project {
            dir: c.dir.clone(),
            name: Some(c.package_name.clone()),
            raw: (view != raw).then_some(raw),
            manifest: view,
        });
    }

    // the root: WorkspaceManifest.toJson({ copyPeerToRuntime, resolveEnvPeersFromRoot })
    let mut root = Manifest {
        dependencies: deduped.root.get("runtime").cloned().unwrap_or_default(),
        optional_dependencies: deduped.root.get("optional").cloned().unwrap_or_default(),
        dev_dependencies: deduped.root.get("dev").cloned().unwrap_or_default(),
        peer_dependencies: deduped.root.get("peer").cloned().unwrap_or_default(),
        optional_peers: BTreeSet::new(),
    };
    root.dependencies = spread(&root.peer_dependencies, &root.dependencies);
    for (name, version) in &root_env_peers {
        let version = if is_plus(version) {
            let found = root
                .dependencies
                .get(name)
                .or(root.optional_dependencies.get(name))
                .or(root.dev_dependencies.get(name))
                .or(root.peer_dependencies.get(name))
                .and_then(Value::as_str)
                .map(String::from);
            resolve_plus(version, found.as_deref())
        } else {
            version.clone()
        };
        if !root.has(name) {
            root.dependencies
                .insert(name.clone(), Value::String(version));
        }
    }
    // (installComponents: `@teambit/harmony` isn't installed unless the workspace forces it)
    root.dependencies.shift_remove("@teambit/harmony");
    remove_core(&mut root);
    let root_view = importer_view(&root);
    projects.push(Project {
        dir: ".".to_string(),
        name: None,
        manifest: root_view,
        raw: None,
    });

    // env roots
    let workspace_deps: Map<String, Value> = inp
        .comps
        .iter()
        .map(|c| (c.package_name.clone(), Value::String("workspace:*".into())))
        .collect();
    for env in &inp.envs {
        let mut deps = Map::new();
        for (name, version, _, _) in &env.self_peers {
            if version == "-" {
                continue;
            }
            let v = if is_plus(version) {
                resolve_plus(version, workspace_deps.get(name).and_then(Value::as_str))
            } else {
                version.clone()
            };
            deps.insert(name.clone(), Value::String(v));
        }
        let mut deps = spread(&deps, &workspace_deps);
        if let Some((pkg, ver)) = &env.package {
            deps.insert(pkg.clone(), Value::String(snap_to_semver(ver)));
        }
        projects.push(Project {
            dir: env.root_dir.clone(),
            name: None,
            manifest: Manifest {
                dependencies: deps,
                ..Default::default()
            },
            raw: None,
        });
    }

    // app roots (_getAppManifests): the app's own manifest, its env's forced peers first and the workspace components
    // it reaches last
    let by_pkg: BTreeMap<&str, (&Comp, &Manifest)> = inp
        .comps
        .iter()
        .zip(&comp_manifests)
        .map(|(c, m)| (c.package_name.as_str(), (c, m)))
        .collect();
    for app in &inp.apps {
        let Some((c, m)) = by_pkg.get(app.package_name.as_str()) else {
            continue;
        };
        let mut reached = Map::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stack: Vec<&str> = vec![c.package_name.as_str()];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur) {
                continue;
            }
            let Some((cc, _)) = by_pkg.get(cur) else {
                continue;
            };
            reached.insert(cur.to_string(), Value::String("workspace:*".into()));
            for d in cc.components.iter().filter(|d| d.in_workspace).rev() {
                stack.push(d.package_name.as_str());
            }
        }
        let mut env_deps = Map::new();
        if let Some(env) = env_of(&c.env) {
            for (name, version, _, _) in &env.self_peers {
                if version != "-" {
                    let v = if is_plus(version) {
                        resolve_plus(version, workspace_deps.get(name).and_then(Value::as_str))
                    } else {
                        version.clone()
                    };
                    env_deps.insert(name.clone(), Value::String(v));
                }
            }
        }
        let mut manifest = (*m).clone();
        remove_core(&mut manifest);
        manifest.dependencies = spread(&spread(&env_deps, &manifest.dependencies), &reached);
        projects.push(Project {
            dir: app.root_dir.clone(),
            name: None,
            manifest,
            raw: None,
        });
    }

    // overrides: { ...peerOverrides, ...workspace overrides, core packages removed }
    let mut overrides = spread(&peer_overrides, &inp.overrides);
    overrides.insert("@teambit/legacy@*".into(), Value::String("-".into()));
    overrides.insert("@teambit/harmony@*".into(), Value::String("-".into()));
    (projects, overrides)
}

/// resolveConflictingPeerVersions: the version satisfying the most envs (ties to the higher)
fn conflicting_peer_version(versions: &[(String, Vec<String>)]) -> String {
    let semvers: Vec<&String> = versions
        .iter()
        .map(|(v, _)| v)
        .filter(|v| !is_plus(v) && coerce(v).is_some())
        .collect();
    if semvers.is_empty() {
        let all: Vec<&str> = versions.iter().map(|(v, _)| v.as_str()).collect();
        return ["+", "+~", "+^"]
            .iter()
            .find(|p| all.contains(p))
            .map(|p| p.to_string())
            .unwrap_or_else(|| versions[0].0.clone());
    }
    let mut best = semvers[0].clone();
    let mut best_count = 0;
    for cand in &semvers {
        let Some(c) = coerce(cand) else { continue };
        let mut n = 0;
        for (v, envs) in versions {
            if v == *cand
                || is_plus(v)
                || super::range::Range::parse(v).is_some_and(|r| r.satisfies(&c))
            {
                n += envs.len();
            }
        }
        if n > best_count || (n == best_count && coerce(&best).is_some_and(|b| c > b)) {
            best = (*cand).clone();
            best_count = n;
        }
    }
    best
}

/// semver.coerce: the first version-looking part of a range
fn coerce(s: &str) -> Option<crate::semver::Semver> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let rest = &s[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let parts: Vec<u64> = rest[..end]
        .split('.')
        .filter(|p| !p.is_empty())
        .take(3)
        .filter_map(|p| p.parse().ok())
        .collect();
    Some(crate::semver::Semver {
        major: *parts.first()?,
        minor: parts.get(1).copied().unwrap_or(0),
        patch: parts.get(2).copied().unwrap_or(0),
        pre: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, version: &str, lifecycle: &str) -> Pkg {
        Pkg {
            name: name.into(),
            version: version.into(),
            lifecycle: lifecycle.into(),
            optional: false,
        }
    }

    fn get<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
        m.get(k).and_then(Value::as_str)
    }

    #[test]
    fn what_legacy_keeps_in_a_components_manifest() {
        // one range everywhere: the root's
        assert_eq!(
            kept_in_component(&[("^1.0.0", "runtime"), ("^1.0.0", "dev")]),
            vec![false, false]
        );
        // ranges: those outside the intersection most agree on
        assert_eq!(
            kept_in_component(&[
                ("^1.0.0", "runtime"),
                ("^1.2.0", "runtime"),
                ("^2.0.0", "runtime")
            ]),
            vec![false, false, true]
        );
        // exact versions: all but the most common
        assert_eq!(
            kept_in_component(&[
                ("1.0.0", "runtime"),
                ("1.0.0", "runtime"),
                ("2.0.0", "runtime")
            ]),
            vec![false, false, true]
        );
        // versions and ranges: the ones outside the intersection most agree on
        assert_eq!(
            kept_in_component(&[
                ("3.2.47", "runtime"),
                ("3.2.47", "runtime"),
                ("^3.3.0", "runtime")
            ]),
            vec![false, false, true]
        );
    }

    #[test]
    fn root_range_is_the_intersection_most_components_agree_on() {
        assert_eq!(root_range(&["*", "*", "^5.4.5"]), ">=5.4.5 <6.0.0");
        assert_eq!(root_range(&["^18.0.0", "^18.2.0"]), ">=18.2.0 <19.0.0");
        // exact versions: the most common one, unless more ranges agree
        assert_eq!(root_range(&["1.0.0", "1.0.0", "2.0.0"]), "1.0.0");
        // (ranges and a version they allow: their intersection, the version)
        assert_eq!(
            root_range(&["^1.0.0", "^1.0.0", "^1.0.0", "1.2.0"]),
            "1.2.0"
        );
        assert_eq!(root_range(&["^7.0.0"]), "^7.0.0");
    }

    #[test]
    fn hoists_the_range_components_agree_on_and_injects_conflicting_env_peers() {
        let react_env = Env {
            id: "acme.envs/react".into(),
            self_peers: vec![
                ("react".into(), "~19.2.0".into(), false, false),
                ("graphql".into(), "15.8.0".into(), false, false),
            ],
            package: None,
            root_dir: "node_modules/.bit_roots/acme.envs_react".into(),
        };
        let node_env = Env {
            id: "acme.envs/node@1.0.0".into(),
            self_peers: vec![("react".into(), "^18.0.0".into(), false, false)],
            package: Some(("@acme/envs.node".into(), "1.0.0".into())),
            root_dir: "node_modules/.bit_roots/acme.envs_node@1.0.0".into(),
        };
        let button = Comp {
            dir: "ui/button".into(),
            package_name: "@acme/ui.button".into(),
            env: react_env.id.clone(),
            packages: vec![
                pkg("react", "^18.3.0 || ^19.2.0", "peer"),
                pkg("classnames", "^2.5.1", "runtime"),
            ],
            components: vec![CompDep {
                package_name: "@acme/ui.theme".into(),
                version: "1.0.0".into(),
                lifecycle: "runtime".into(),
                in_workspace: true,
                extension: false,
            }],
            missing: vec![],
        };
        let theme = Comp {
            dir: "ui/theme".into(),
            package_name: "@acme/ui.theme".into(),
            env: node_env.id.clone(),
            packages: vec![
                pkg("react", "^18.3.0", "peer"),
                pkg("classnames", "^2.3.0", "runtime"),
            ],
            components: vec![],
            missing: vec![],
        };
        let (projects, overrides) = manifests(&Inputs {
            comps: vec![button, theme],
            apps: vec![App {
                package_name: "@acme/ui.button".into(),
                root_dir: "node_modules/.bit_roots/acme.ui_button".into(),
            }],
            envs: vec![react_env, node_env],
            root_policy: vec![],
            overrides: Map::new(),
        });
        let by_dir = |d: &str| projects.iter().find(|p| p.dir == d).unwrap();
        let root = &by_dir(".").manifest;
        // classnames: the ranges intersect; react: peers only, hoisted as a dev dependency, and copied to dependencies
        assert_eq!(
            get(&root.dependencies, "classnames"),
            Some(">=2.5.1 <3.0.0")
        );
        assert_eq!(
            get(&root.dev_dependencies, "react"),
            Some(">=18.3.0 <19.0.0")
        );
        // graphql: one version across envs → the root
        assert_eq!(get(&root.dependencies, "graphql"), Some("15.8.0"));
        // react: the envs disagree → each component gets its env's
        let button = by_dir("ui/button");
        assert_eq!(get(&button.manifest.dependencies, "react"), Some("~19.2.0"));
        assert_eq!(get(&button.manifest.dependencies, "@acme/ui.theme"), None);
        assert_eq!(
            get(&button.raw.as_ref().unwrap().dependencies, "@acme/ui.theme"),
            Some("workspace:*")
        );
        assert_eq!(
            get(&by_dir("ui/theme").manifest.dependencies, "react"),
            Some("^18.0.0")
        );
        let env_root = &by_dir("node_modules/.bit_roots/acme.envs_node@1.0.0").manifest;
        assert_eq!(
            get(&env_root.dependencies, "@acme/ui.button"),
            Some("workspace:*")
        );
        assert_eq!(
            get(&env_root.dependencies, "@acme/envs.node"),
            Some("1.0.0")
        );
        assert_eq!(get(&env_root.dependencies, "react"), Some("^18.0.0"));
        assert_eq!(get(&overrides, "@teambit/legacy@*"), Some("-"));
        // an app's root: its env's peers, its own manifest and the workspace components it reaches
        let app = &by_dir("node_modules/.bit_roots/acme.ui_button").manifest;
        assert_eq!(get(&app.dependencies, "react"), Some("~19.2.0"));
        assert_eq!(get(&app.dependencies, "classnames"), Some("^2.5.1"));
        assert_eq!(
            get(&app.dependencies, "@acme/ui.button"),
            Some("workspace:*")
        );
        assert_eq!(
            get(&app.dependencies, "@acme/ui.theme"),
            Some("workspace:*")
        );
        assert_eq!(
            get(&app.peer_dependencies, "react"),
            Some("^18.3.0 || ^19.2.0")
        );
    }

    #[test]
    fn most_common_exact_version_wins() {
        assert_eq!(most_common(&["1.0.0", "2.0.0", "1.0.0"]).0, "1.0.0");
        assert_eq!(most_common(&["1.0.0", "2.0.0"]).0, "2.0.0");
    }
}
