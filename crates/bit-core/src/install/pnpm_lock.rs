//! Adopting a pnpm monorepo: the versions in its `pnpm-lock.yaml` seed `bit.lock` on the first install,
//! so starting with bitx changes no installed version. Reads lockfile v9 (`packages` + `snapshots`)
//! and v6 (`/name@version` keys with dependencies inline). Peer suffixes (`(react@18.3.1)`) are
//! dropped: install converges peers for the workspace itself. Workspace links (`link:`) are components.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde_json::{json, Map, Value};
use yaml_rust2::{Yaml, YamlLoader};

use super::parse_node_id;

pub const PNPM_LOCK: &str = "pnpm-lock.yaml";

/// pnpm mode: workspace.jsonc's `teambit.dependencies/dependency-resolver` `"installer": "pnpm"`. The workspace's
/// lockfile is then `pnpm-lock.yaml` (not bit.lock's packages) and pnpm's engine fetches and links the plan.
pub fn enabled(cfg: Option<&Value>) -> bool {
    cfg.is_some_and(|c| {
        c["teambit.dependencies/dependency-resolver"]["installer"].as_str() == Some("pnpm")
    })
}

/// The importer holding what the root's doesn't reach (other versions components get in their own
/// node_modules): pnpm installs only what its importers reach.
pub const EXTRA_IMPORTER: &str = "node_modules/.bitx-pnpm";

/// bitx's install plan, as the lockfile pnpm installs.
pub struct Plan<'a> {
    /// bit.lock's packages: `roots`, `resolved`, `overrides`, `integrity`
    pub packages: &'a Value,
    pub nodes: &'a BTreeSet<String>,
    pub edges: &'a BTreeMap<String, BTreeSet<String>>,
    pub aliases: &'a HashMap<(String, String), String>,
    /// `name@version` → integrity, for every node
    pub integrity: &'a BTreeMap<(String, String), String>,
    pub bins: &'a HashMap<String, bool>,
    /// name → node linked at the workspace root
    pub root_choice: &'a BTreeMap<&'a str, &'a str>,
    /// workspace components' packages: linked by bitx, not installed by pnpm
    pub ws_packages: &'a HashSet<String>,
}

/// The link name a node's dependency gets (an npm alias, or its own name).
pub(crate) fn link_name(
    aliases: &HashMap<(String, String), String>,
    node: &str,
    dep: &str,
) -> Option<String> {
    let pkg_id = node.split('(').next().unwrap_or(node);
    let dep_base = dep.split('(').next().unwrap_or(dep);
    let (name, _) = parse_node_id(dep)?;
    Some(
        aliases
            .get(&(pkg_id.to_string(), dep.to_string()))
            .or_else(|| aliases.get(&(node.to_string(), dep.to_string())))
            .or_else(|| aliases.get(&(pkg_id.to_string(), dep_base.to_string())))
            .cloned()
            .unwrap_or(name),
    )
}

/// A dependency as a lockfile reference under `link`: `1.2.3(peer@1)`, or `name@1.2.3` when aliased.
fn dep_ref(link: &str, dep: &str) -> String {
    match parse_node_id(dep) {
        Some((name, _)) if name == link => dep[name.len() + 1..].to_string(),
        _ => dep.to_string(),
    }
}

/// A snapshot's `dependencies` as bitx's (deps, aliases): `name: 1.2.3` → `name@1.2.3`, `alias: pkg@1.2.3` →
/// `pkg@1.2.3` linked as `alias`.
fn snapshot_deps(snap: &Value) -> (Vec<String>, Map<String, Value>) {
    let mut deps = Vec::new();
    let mut aliases = Map::new();
    for section in ["dependencies", "optionalDependencies"] {
        for (link, r) in snap[section].as_object().into_iter().flatten() {
            let Some(r) = r.as_str() else { continue };
            if r.starts_with("link:") {
                continue;
            }
            let id = if r.starts_with(|c: char| c.is_ascii_digit())
                || super::remote::is_remote_version(r)
            {
                format!("{link}@{r}")
            } else {
                r.to_string()
            };
            if parse_node_id(&id).is_some_and(|(n, _)| n != *link) {
                aliases.insert(id.clone(), Value::String(link.clone()));
            }
            deps.push(id);
        }
    }
    (deps, aliases)
}

fn same_deps(entry: &Value, deps: &[String], aliases: &Map<String, Value>) -> bool {
    let mine: BTreeSet<&str> = entry["deps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .collect();
    let theirs: BTreeSet<&str> = deps.iter().map(String::as_str).collect();
    let my_aliases = entry["aliases"].as_object().cloned().unwrap_or_default();
    mine == theirs && my_aliases == *aliases
}

/// The plan's packages as lockfile v9 sections, without importers.
struct Graph {
    /// nodes pnpm can install: those with an integrity
    nodes: BTreeSet<String>,
    packages: BTreeMap<String, Value>,
    snapshots: BTreeMap<String, Value>,
    /// what pnpm's format has no place for: bitx's resolution state (pnpm mode's lockfile carries it)
    bitx: Value,
}

/// A package's `resolution` as pnpm records it: `{integrity}` for a registry's, `{integrity, tarball}` for a tarball's
/// URL, `{tarball}` for a host's archive of a commit, `{commit, repo, type: git}` for another repository's.
fn remote_resolution(id: &str, integrity: Option<&str>) -> Value {
    let version = parse_node_id(id).map(|(_, v)| v).unwrap_or_default();
    if !super::remote::is_remote_version(&version) {
        return json!({ "integrity": integrity });
    }
    if let Some(rest) = version
        .strip_prefix("git+")
        .or_else(|| version.starts_with("git://").then_some(version.as_str()))
    {
        if let Some((repo, commit)) = rest.rsplit_once('#') {
            return json!({ "commit": commit, "repo": repo, "type": "git" });
        }
    }
    if super::remote::is_commit_version(&version) {
        return json!({ "tarball": version });
    }
    json!({ "integrity": integrity, "tarball": version })
}

fn graph(plan: &Plan) -> Graph {
    let resolved = plan.packages["resolved"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut packages: BTreeMap<String, Value> = BTreeMap::new();
    let mut snapshots: BTreeMap<String, Value> = BTreeMap::new();
    let mut graph_only: Vec<String> = Vec::new();
    let mut unknown_peers: Vec<String> = Vec::new();
    let mut deps_overrides: Map<String, Value> = Map::new();
    // resolved entries with no integrity (a version the registry doesn't serve): kept for bitx, not for pnpm
    let mut unresolved: Map<String, Value> = Map::new();
    // nodes pnpm can install: those with an integrity (the others are reported as failures, as bitx does)
    let nodes: BTreeSet<String> = plan
        .nodes
        .iter()
        .filter(|n| {
            parse_node_id(n).is_some_and(|(name, ver)| plan.integrity.contains_key(&(name, ver)))
        })
        .cloned()
        .collect();
    let meta = |id: &str, integrity: Option<&str>, entry: Option<&Value>, has_bin: bool| -> Value {
        // (in pnpm's key order)
        let mut m = json!({ "resolution": remote_resolution(id, integrity) });
        // (a registry tarball not at the standard path: where it is, as pnpm records it)
        if let Some(t) = entry
            .and_then(|e| e["tarball"].as_str())
            .filter(|_| m["resolution"]["tarball"].is_null())
        {
            m["resolution"]["tarball"] = t.into();
        }
        // (a key that isn't `name@version` says its version: a tarball's, a repository's)
        if let Some(v) = entry.and_then(|e| e["version"].as_str()) {
            m["version"] = v.into();
        }
        for k in ["cpu", "os", "libc"] {
            if let Some(v) = entry.map(|e| &e[k]).filter(|v| !v.is_null()) {
                m[k] = v.clone();
            }
        }
        if has_bin {
            m["hasBin"] = true.into();
        }
        if let Some(e) = entry {
            if let Some(p) = e["peers"].as_object().filter(|p| !p.is_empty()) {
                m["peerDependencies"] = Value::Object(p.clone());
            }
            let optional: Map<String, Value> = e["optionalPeers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n.as_str())
                .map(|n| (n.to_string(), json!({ "optional": true })))
                .collect();
            if !optional.is_empty() {
                m["peerDependenciesMeta"] = Value::Object(optional);
            }
        }
        m
    };
    // bitx's resolved packages: each with its metadata and its own dependencies (the base snapshot)
    for (id, e) in &resolved {
        if e["integrity"].as_str().is_none() {
            unresolved.insert(id.clone(), e.clone());
            continue;
        }
        packages.insert(
            id.clone(),
            meta(
                id,
                e["integrity"].as_str(),
                Some(e),
                e["hasBin"].as_bool() == Some(true),
            ),
        );
        if e.get("peers").is_none() {
            unknown_peers.push(id.clone());
        }
    }
    // the installed graph: every node's dependencies as linked
    let mut node_snapshots: BTreeMap<String, Value> = BTreeMap::new();
    for n in &nodes {
        let Some((name, ver)) = parse_node_id(n) else {
            continue;
        };
        let base = format!("{name}@{ver}");
        if !packages.contains_key(&base) {
            let integ = plan
                .integrity
                .get(&(name.clone(), ver.clone()))
                .map(String::as_str);
            packages.insert(
                base.clone(),
                meta(
                    &base,
                    integ,
                    None,
                    plan.bins.get(&base).copied().unwrap_or(false),
                ),
            );
            graph_only.push(base.clone());
        }
        let mut deps = Map::new();
        let mut optional = Map::new();
        for dep in plan.edges.get(n).into_iter().flatten() {
            let Some((dep_name, dep_ver)) = parse_node_id(dep) else {
                continue;
            };
            let Some(link) = link_name(plan.aliases, n, dep) else {
                continue;
            };
            if nodes.contains(dep) {
                deps.insert(link.clone(), Value::String(dep_ref(&link, dep)));
            } else if plan.ws_packages.contains(&dep_name) {
                // a workspace component: bitx links it
            } else if resolved
                .get(&format!("{dep_name}@{dep_ver}"))
                .is_some_and(|e| ["os", "cpu", "libc"].iter().any(|k| !e[*k].is_null()))
            {
                // another platform's binary: pnpm skips it here, installs it where it fits
                optional.insert(link.clone(), Value::String(dep_ref(&link, dep)));
            }
        }
        let mut snap = json!({});
        if !deps.is_empty() {
            snap["dependencies"] = Value::Object(deps);
        }
        if !optional.is_empty() {
            snap["optionalDependencies"] = Value::Object(optional);
        }
        node_snapshots.insert(n.clone(), snap);
    }
    for (id, e) in resolved
        .iter()
        .filter(|(id, _)| !unresolved.contains_key(*id))
    {
        let platform = ["os", "cpu", "libc"].iter().any(|k| !e[*k].is_null());
        match node_snapshots.get(id) {
            // the node's snapshot stands for its resolved entry too, unless the two differ
            Some(snap) => {
                let (deps, aliases) = snapshot_deps(snap);
                if !same_deps(e, &deps, &aliases) {
                    deps_overrides.insert(
                        id.clone(),
                        json!({ "deps": e["deps"], "aliases": e["aliases"] }),
                    );
                }
            }
            None => {
                let mut deps = Map::new();
                for dep in e["deps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d.as_str())
                {
                    let link = e["aliases"][dep]
                        .as_str()
                        .map(String::from)
                        .or_else(|| parse_node_id(dep).map(|(n, _)| n));
                    if let Some(link) = link {
                        deps.insert(link.clone(), Value::String(dep_ref(&link, dep)));
                    }
                }
                let mut snap = json!({});
                if !deps.is_empty() {
                    snap["dependencies"] = Value::Object(deps);
                }
                if platform {
                    snap["optional"] = true.into();
                }
                let (d, a) = snapshot_deps(&snap);
                if !same_deps(e, &d, &a) {
                    deps_overrides.insert(
                        id.clone(),
                        json!({ "deps": e["deps"], "aliases": e["aliases"] }),
                    );
                }
                snapshots.insert(id.clone(), snap);
            }
        }
    }
    snapshots.extend(node_snapshots);
    let mut bitx = json!({ "lockfileVersion": 1 });
    for key in ["roots", "overrides", "integrity"] {
        if plan.packages[key]
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            bitx[key] = plan.packages[key].clone();
        }
    }
    if !graph_only.is_empty() {
        bitx["graphOnly"] = json!(graph_only);
    }
    if !unknown_peers.is_empty() {
        bitx["unknownPeers"] = json!(unknown_peers);
    }
    if !deps_overrides.is_empty() {
        bitx["deps"] = Value::Object(deps_overrides);
    }
    if !unresolved.is_empty() {
        bitx["unresolved"] = Value::Object(unresolved);
    }
    Graph {
        nodes,
        packages,
        snapshots,
        bitx,
    }
}

/// The plan as pnpm-lock.yaml (v9, as JSON; bitx-only data under `bitx`), and the importers' manifests (relative
/// dir → manifest) pnpm needs to install it frozen.
pub fn lockfile(plan: &Plan) -> (Value, Vec<(String, Value)>) {
    let Graph {
        nodes,
        packages,
        snapshots,
        bitx,
    } = graph(plan);
    // importers: the root's links, and an extra importer reaching every other node
    let mut root_deps = Map::new();
    let mut root_manifest = Map::new();
    let mut reached: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::new();
    for (name, n) in plan.root_choice {
        if !nodes.contains(&n.to_string()) {
            continue;
        }
        let Some((pkg, ver)) = parse_node_id(n) else {
            continue;
        };
        let specifier = if pkg == *name {
            ver.clone()
        } else {
            format!("npm:{pkg}@{ver}")
        };
        root_deps.insert(
            name.to_string(),
            json!({ "specifier": specifier, "version": dep_ref(name, n) }),
        );
        root_manifest.insert(name.to_string(), Value::String(specifier));
        stack.push(n.to_string());
    }
    let reaches = |snap: &Value| -> Vec<String> { snapshot_deps(snap).0 };
    while let Some(n) = stack.pop() {
        if reached.insert(n.clone()) {
            if let Some(s) = snapshots.get(&n) {
                stack.extend(reaches(s));
            }
        }
    }
    let mut extra_deps = Map::new();
    let mut extra_manifest = Map::new();
    let mut unreached: Vec<&String> = nodes.iter().filter(|n| !reached.contains(*n)).collect();
    // only the tops: a node another unreached node depends on comes with it
    let below: HashSet<String> = unreached
        .iter()
        .flat_map(|n| snapshots.get(*n).map(reaches).unwrap_or_default())
        .collect();
    unreached.retain(|n| !below.contains(*n));
    for (i, n) in unreached.iter().enumerate() {
        let Some((pkg, ver)) = parse_node_id(n) else {
            continue;
        };
        let alias = format!("bitx-{i}");
        extra_deps.insert(
            alias.clone(),
            json!({ "specifier": format!("npm:{pkg}@{ver}"), "version": n }),
        );
        extra_manifest.insert(alias, Value::String(format!("npm:{pkg}@{ver}")));
    }
    let mut importers = json!({ ".": {} });
    if !root_deps.is_empty() {
        importers["."]["dependencies"] = Value::Object(root_deps);
    }
    let mut manifests = vec![(
        ".".to_string(),
        json!({ "name": "bitx-workspace", "version": "0.0.0", "private": true, "dependencies": root_manifest }),
    )];
    if !extra_deps.is_empty() {
        importers[EXTRA_IMPORTER] = json!({ "dependencies": extra_deps });
        manifests.push((EXTRA_IMPORTER.to_string(), json!({ "name": "bitx-pnpm-extra", "version": "0.0.0", "private": true, "dependencies": extra_manifest })));
    }
    let lock = json!({
        "lockfileVersion": "9.0",
        "settings": { "autoInstallPeers": true, "excludeLinksFromLockfile": false },
        "importers": importers,
        "packages": packages,
        "snapshots": snapshots,
        "bitx": bitx,
    });
    (lock, manifests)
}

/// workspace.jsonc's `teambit.dependencies/dependency-resolver` `"lockfile": "pnpm"`: bitx's installer also writes the
/// workspace's resolution as pnpm-lock.yaml (bit.lock stays the source: it holds component versions too), and adopts
/// the edits pnpm or Renovate make to it on the next install.
pub fn configured(cfg: Option<&Value>) -> bool {
    cfg.is_some_and(|c| {
        c["teambit.dependencies/dependency-resolver"]["lockfile"].as_str() == Some("pnpm")
    })
}

/// A workspace project (the root, a component) as a pnpm importer: its directory relative to the workspace and its
/// direct dependencies.
pub struct Importer {
    pub dir: String,
    pub deps: Vec<ImporterDep>,
}

pub struct ImporterDep {
    /// the name it's linked under (an npm alias, or the package's name)
    pub name: String,
    /// `dependencies`, `devDependencies` or `optionalDependencies`
    pub section: &'static str,
    /// as the project's manifest declares it
    pub specifier: String,
    pub target: DepTarget,
}

pub enum DepTarget {
    /// an installed node (`name@version(peer@x)`)
    Node(String),
    /// a workspace component, linked: its directory relative to the workspace
    Component(String),
}

/// The plan as the workspace's pnpm-lock.yaml (v9, as JSON): one importer per project, workspace components as
/// `link:`s - the lockfile `pnpm install --frozen-lockfile` installs for the same projects. No `bitx` block: bit.lock
/// holds bitx's state.
pub fn workspace_lockfile(plan: &Plan, projects: &[Importer]) -> Value {
    let Graph {
        nodes,
        packages,
        mut snapshots,
        ..
    } = graph(plan);
    let renamed = peer_suffixes(&packages, &mut snapshots);
    let mut importers = Map::new();
    let mut sorted: Vec<&Importer> = projects.iter().collect();
    sorted.sort_by(|a, b| a.dir.cmp(&b.dir));
    for p in sorted {
        let mut sections: BTreeMap<&str, BTreeMap<&str, Value>> = BTreeMap::new();
        for d in &p.deps {
            let version = match &d.target {
                DepTarget::Node(n) if nodes.contains(n) => {
                    dep_ref(&d.name, renamed.get(n).unwrap_or(n))
                }
                DepTarget::Node(_) => continue,
                DepTarget::Component(dir) => format!("link:{}", relative_dir(&p.dir, dir)),
            };
            sections.entry(d.section).or_default().insert(
                &d.name,
                json!({ "specifier": d.specifier, "version": version }),
            );
        }
        let mut importer = Map::new();
        for section in ["dependencies", "devDependencies", "optionalDependencies"] {
            if let Some(deps) = sections.remove(section) {
                importer.insert(
                    section.to_string(),
                    Value::Object(deps.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
                );
            }
        }
        importers.insert(p.dir.clone(), Value::Object(importer));
    }
    json!({
        "lockfileVersion": "9.0",
        "settings": { "autoInstallPeers": true, "excludeLinksFromLockfile": false },
        "importers": importers,
        "packages": packages,
        "snapshots": snapshots,
    })
}

/// The importers legacy's install records, and how bitx's plan fills them in.
pub struct LegacyForm<'a> {
    /// legacy's project manifests (`legacy_manifests::manifests`)
    pub projects: &'a [super::legacy_manifests::Project],
    /// the overrides legacy installs with
    pub overrides: &'a Map<String, Value>,
    /// workspace components: package name → directory
    pub components: &'a HashMap<String, String>,
    /// the node a project's dependency gets: (project dir, name, specifier) → node
    pub pick: &'a dyn Fn(&str, &str, &str) -> Option<String>,
    /// the nodes whose package has install scripts (legacy's `bit.depsRequiringBuild`)
    pub requiring_build: &'a BTreeSet<String>,
    /// dependency-resolver `autoInstallPeers` and `dedupePeers` (legacy's defaults: both on)
    pub auto_install_peers: bool,
    pub dedupe_peers: bool,
}

/// The plan as legacy Bit's install writes pnpm-lock.yaml (v9): its settings and overrides, an importer per project
/// with the specifiers legacy's manifests give, every workspace component injected (`file:<dir>`) into each env root
/// with its own dependencies, and legacy's `bit` block. A legacy `bit install` finds every importer up to date and
/// installs the lockfile as is: no package re-resolved, the file left byte for byte.
pub fn legacy_lockfile(plan: &Plan, form: &LegacyForm) -> Value {
    use super::legacy_manifests::Manifest;
    // (keys are bitx's node ids as they are: each the `.pnpm` directory bitx installed it in, by pnpm's naming)
    let Graph {
        nodes,
        mut packages,
        mut snapshots,
        ..
    } = graph(plan);
    // a dependency's reference under `link`: `1.2.3(peer@1)`, or `pkg@1.2.3` for an alias
    let reference = |link: &str, node: &str| -> Option<String> {
        nodes.contains(node).then(|| dep_ref(link, node))
    };
    let raw_of = |p: &super::legacy_manifests::Project| -> Manifest {
        p.raw.clone().unwrap_or_else(|| p.manifest.clone())
    };
    let comp_projects: HashMap<&str, &super::legacy_manifests::Project> = form
        .projects
        .iter()
        .filter_map(|p| Some((p.name.as_deref()?, p)))
        .collect();
    let roots: Vec<&super::legacy_manifests::Project> = form
        .projects
        .iter()
        .filter(|p| p.dir.contains(".bit_roots/"))
        .collect();

    // the injected copies: per env root, each component's variant - its dependencies (peers from the root when it has
    // them, other workspace components as their own variants in that root) and the peer suffix legacy keys it by (its
    // peers' versions and its injected dependencies' suffixes, by name)
    struct Variant {
        deps: Map<String, Value>,
        optional: Map<String, Value>,
        suffix: BTreeMap<String, String>,
    }
    let mut variants: BTreeMap<(String, String), Variant> = BTreeMap::new();
    for root in &roots {
        let root_deps = &root.manifest.dependencies;
        let mut pending: Vec<&str> = root_deps
            .iter()
            .filter(|(_, v)| v.as_str().is_some_and(|s| s.starts_with("workspace:")))
            .map(|(k, _)| k.as_str())
            .collect();
        pending.sort();
        // a component's peers resolved in this root, before the suffixes of what it injects are known
        for pkg in &pending {
            let Some(p) = comp_projects.get(pkg) else {
                continue;
            };
            let raw = raw_of(p);
            let mut deps = Map::new();
            let mut optional = Map::new();
            let mut suffix = BTreeMap::new();
            let mut names: Vec<(&String, &Value, bool)> = raw
                .dependencies
                .iter()
                .map(|(k, v)| (k, v, false))
                .collect();
            names.extend(raw.optional_dependencies.iter().map(|(k, v)| (k, v, true)));
            names.extend(
                raw.peer_dependencies
                    .iter()
                    .filter(|(k, _)| {
                        !raw.dependencies.contains_key(*k)
                            && !raw.optional_dependencies.contains_key(*k)
                    })
                    .map(|(k, v)| (k, v, false)),
            );
            for (name, spec, opt) in names {
                let spec = spec.as_str().unwrap_or_default();
                if spec.starts_with("workspace:") {
                    continue;
                }
                let peer = raw.peer_dependencies.contains_key(name);
                // a peer resolves from the root that injects the component, when the root declares it
                let node = match root_deps.get(name).and_then(Value::as_str) {
                    Some(root_spec) if peer && !root_spec.starts_with("workspace:") => {
                        (form.pick)(&root.dir, name, root_spec)
                    }
                    _ => (form.pick)(&p.dir, name, spec),
                };
                let Some(node) = node else { continue };
                let Some(r) = reference(name, &node) else {
                    continue;
                };
                if peer {
                    let base = node.split('(').next().unwrap_or(&node).to_string();
                    suffix.insert(name.clone(), base);
                }
                if opt {
                    optional.insert(name.clone(), Value::String(r));
                } else {
                    deps.insert(name.clone(), Value::String(r));
                }
            }
            variants.insert(
                (root.dir.clone(), pkg.to_string()),
                Variant {
                    deps,
                    optional,
                    suffix,
                },
            );
        }
        // suffixes: a component's own peers and those of the components it injects, transitively
        let mut full: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for pkg in &pending {
            let mut acc: BTreeMap<String, String> = BTreeMap::new();
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            let mut stack: Vec<&str> = vec![pkg];
            while let Some(cur) = stack.pop() {
                if !seen.insert(cur) {
                    continue;
                }
                if let Some(v) = variants.get(&(root.dir.clone(), cur.to_string())) {
                    for (k, val) in &v.suffix {
                        acc.entry(k.clone()).or_insert_with(|| val.clone());
                    }
                }
                if let Some(p) = comp_projects.get(cur) {
                    for (dep, spec) in &raw_of(p).dependencies {
                        if spec.as_str().is_some_and(|s| s.starts_with("workspace:")) {
                            if let Some((k, _)) = comp_projects.get_key_value(dep.as_str()) {
                                stack.push(k);
                            }
                        }
                    }
                }
            }
            full.insert(pkg.to_string(), acc);
        }
        for pkg in &pending {
            if let Some(v) = variants.get_mut(&(root.dir.clone(), pkg.to_string())) {
                v.suffix = full.get(*pkg).cloned().unwrap_or_default();
            }
        }
    }
    let injected_id = |root: &str, pkg: &str| -> Option<String> {
        let dir = form.components.get(pkg)?;
        let v = variants.get(&(root.to_string(), pkg.to_string()))?;
        let suffix: String = v
            .suffix
            .iter()
            .map(|(n, id)| {
                format!(
                    "({id})",
                    id = if id.starts_with(&format!("{n}@")) {
                        id.clone()
                    } else {
                        format!("{n}@{id}")
                    }
                )
            })
            .collect();
        Some(format!("file:{dir}{suffix}"))
    };
    for ((root, pkg), v) in &variants {
        let Some(dir) = form.components.get(pkg) else {
            continue;
        };
        let Some(p) = comp_projects.get(pkg.as_str()) else {
            continue;
        };
        let raw = raw_of(p);
        let mut snap = Map::new();
        let mut deps = v.deps.clone();
        for (dep, spec) in &raw.dependencies {
            if spec.as_str().is_some_and(|s| s.starts_with("workspace:")) {
                if let Some(id) = injected_id(root, dep) {
                    deps.insert(dep.clone(), Value::String(id));
                }
            }
        }
        if !deps.is_empty() {
            snap.insert("dependencies".into(), Value::Object(deps));
        }
        if !v.optional.is_empty() {
            snap.insert(
                "optionalDependencies".into(),
                Value::Object(v.optional.clone()),
            );
        }
        let Some(key) = injected_id(root, pkg) else {
            continue;
        };
        snapshots.insert(format!("{pkg}@{key}"), Value::Object(snap));
        let mut meta = json!({ "resolution": { "directory": dir, "type": "directory" } });
        if !raw.peer_dependencies.is_empty() {
            meta["peerDependencies"] = Value::Object(raw.peer_dependencies.clone());
        }
        if !raw.optional_peers.is_empty() {
            meta["peerDependenciesMeta"] = Value::Object(
                raw.optional_peers
                    .iter()
                    .map(|n| (n.clone(), json!({ "optional": true })))
                    .collect(),
            );
        }
        packages.insert(format!("{pkg}@file:{dir}"), meta);
    }

    // importers: each project's dependencies as its manifest specifies them (links excluded, as
    // excludeLinksFromLockfile has it), each at the node bitx gives it
    let mut importers = Map::new();
    let mut sorted: Vec<&super::legacy_manifests::Project> = form.projects.iter().collect();
    sorted.sort_by(|a, b| a.dir.cmp(&b.dir));
    for p in sorted {
        let m = &p.manifest;
        let mut importer = Map::new();
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        // (autoInstallPeers: a peer no other field has is installed as a dependency)
        let mut with_peers = m.dependencies.clone();
        for (name, spec) in &m.peer_dependencies {
            if !m.dependencies.contains_key(name)
                && !m.optional_dependencies.contains_key(name)
                && !m.dev_dependencies.contains_key(name)
            {
                with_peers.insert(name.clone(), spec.clone());
            }
        }
        for (section, entries) in [
            ("dependencies", &with_peers),
            ("optionalDependencies", &m.optional_dependencies),
            ("devDependencies", &m.dev_dependencies),
        ] {
            let mut out: BTreeMap<&str, Value> = BTreeMap::new();
            for (name, spec) in entries {
                let spec = spec.as_str().unwrap_or_default();
                if spec.starts_with("link:") || !placed.insert(name.as_str()) {
                    continue;
                }
                let version = if spec.starts_with("workspace:") {
                    injected_id(&p.dir, name)
                } else {
                    (form.pick)(&p.dir, name, spec).and_then(|n| reference(name, &n))
                };
                if let Some(version) = version {
                    out.insert(name, json!({ "specifier": spec, "version": version }));
                }
            }
            if !out.is_empty() {
                importer.insert(
                    section.to_string(),
                    Value::Object(out.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
                );
            }
        }
        importers.insert(p.dir.clone(), Value::Object(importer));
    }

    // what the importers reach, as a legacy install leaves its lockfile: nothing else
    let key_of = |name: &str, r: &str| -> String {
        if r.starts_with(|c: char| c.is_ascii_digit())
            || r.starts_with("file:")
            || super::remote::is_remote_version(r)
        {
            format!("{name}@{r}")
        } else {
            r.to_string()
        }
    };
    let mut reached: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();
    for importer in importers.values() {
        for section in ["dependencies", "optionalDependencies", "devDependencies"] {
            for (name, d) in importer[section].as_object().into_iter().flatten() {
                if let Some(r) = d["version"].as_str() {
                    stack.push(key_of(name, r));
                }
            }
        }
    }
    while let Some(key) = stack.pop() {
        if !reached.insert(key.clone()) {
            continue;
        }
        let Some(snap) = snapshots.get(&key) else {
            continue;
        };
        for section in ["dependencies", "optionalDependencies"] {
            for (name, r) in snap[section].as_object().into_iter().flatten() {
                if let Some(r) = r.as_str() {
                    stack.push(key_of(name, r));
                }
            }
        }
    }
    snapshots.retain(|k, _| reached.contains(k));
    let bases: BTreeSet<String> = snapshots
        .keys()
        .map(|k| k.split('(').next().unwrap_or(k).to_string())
        .collect();
    packages.retain(|k, _| bases.contains(k));

    let mut lock = Map::new();
    lock.insert("lockfileVersion".into(), Value::String("9.0".into()));
    lock.insert("settings".into(), json!({ "autoInstallPeers": form.auto_install_peers, "dedupePeers": form.dedupe_peers, "excludeLinksFromLockfile": true, "injectWorkspacePackages": true }));
    if !form.overrides.is_empty() {
        lock.insert("overrides".into(), Value::Object(form.overrides.clone()));
    }
    lock.insert("importers".into(), Value::Object(importers));
    lock.insert(
        "packages".into(),
        Value::Object(packages.into_iter().collect()),
    );
    let build: Vec<String> = form
        .requiring_build
        .iter()
        .filter(|n| snapshots.contains_key(*n))
        .cloned()
        .collect();
    if !build.is_empty() {
        lock.insert("bit".into(), json!({ "depsRequiringBuild": build }));
    }
    lock.insert(
        "snapshots".into(),
        Value::Object(snapshots.into_iter().collect()),
    );
    Value::Object(lock)
}

/// pnpm's ids for peer variants: a package with peers is keyed by the versions it gets them at
/// (`name@1.0.0(peer@2.0.0)`, nested for a peer that has its own). bitx resolves one version per peer for the
/// workspace, so most of its nodes carry no suffix: added from each snapshot's dependencies, and every reference
/// renamed. Returns node → pnpm id for the renamed ones.
fn peer_suffixes(
    packages: &BTreeMap<String, Value>,
    snapshots: &mut BTreeMap<String, Value>,
) -> HashMap<String, String> {
    let full = |link: &str, r: &str| {
        if r.starts_with(|c: char| c.is_ascii_digit()) || super::remote::is_remote_version(r) {
            format!("{link}@{r}")
        } else {
            r.to_string()
        }
    };
    let mut renamed: HashMap<String, String> = HashMap::new();
    // a peer renamed in one pass changes its dependents' suffix in the next (bounded: peer chains are short)
    for _ in 0..5 {
        let mut next: HashMap<String, String> = HashMap::new();
        for (id, snap) in snapshots.iter().filter(|(id, _)| !id.contains('(')) {
            let peers: BTreeSet<&String> = packages
                .get(id)
                .and_then(|p| p["peerDependencies"].as_object())
                .into_iter()
                .flatten()
                .map(|(n, _)| n)
                .collect();
            let suffix: String = peers
                .into_iter()
                .filter_map(|peer| {
                    let r = ["dependencies", "optionalDependencies"]
                        .iter()
                        .find_map(|s| snap[*s][peer.as_str()].as_str())?;
                    let dep = full(peer, r);
                    Some(format!("({})", renamed.get(&dep).unwrap_or(&dep)))
                })
                .collect();
            if !suffix.is_empty() {
                next.insert(id.clone(), format!("{id}{suffix}"));
            }
        }
        if next == renamed {
            break;
        }
        renamed = next;
    }
    if renamed.is_empty() {
        return renamed;
    }
    let old = std::mem::take(snapshots);
    for (id, mut snap) in old {
        for section in ["dependencies", "optionalDependencies"] {
            for (link, r) in snap
                .get_mut(section)
                .and_then(Value::as_object_mut)
                .into_iter()
                .flatten()
            {
                if let Some(to) = r.as_str().and_then(|r| renamed.get(&full(link, r))) {
                    *r = Value::String(dep_ref(link, to));
                }
            }
        }
        snapshots.insert(renamed.get(&id).cloned().unwrap_or(id), snap);
    }
    renamed
}

/// `to` relative to `from` (workspace-relative directories, `.` for the root), as pnpm writes `link:` paths.
fn relative_dir(from: &str, to: &str) -> String {
    let parts = |d: &str| -> Vec<String> {
        d.split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(String::from)
            .collect()
    };
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let rel: Vec<String> = std::iter::repeat_n("..".to_string(), from.len() - common)
        .chain(to[common..].iter().cloned())
        .collect();
    if rel.is_empty() {
        ".".to_string()
    } else {
        rel.join("/")
    }
}

/// Where bitx keeps the sha1 of the pnpm-lock.yaml it last wrote (or found matching its resolution): the file itself
/// is exactly what legacy's install writes, with no mark of its own, so an edit made since (pnpm, Renovate, by hand)
/// shows as a mismatch with this record.
const MARK: &str = "node_modules/.bitx-pnpm-lock.sha1";

/// The lockfile's text: the YAML pnpm writes.
pub fn render(lock: &Value) -> String {
    to_yaml(lock)
}

/// Write the workspace's pnpm-lock.yaml when its text changes; returns whether it did.
pub fn write(root: &Path, lock: &Value) -> std::io::Result<bool> {
    let text = render(lock);
    let path = root.join(PNPM_LOCK);
    let changed = !std::fs::read_to_string(&path).is_ok_and(|old| old == text);
    if changed {
        std::fs::write(path, &text)?;
    }
    mark_text(root, &text)?;
    Ok(changed)
}

/// Record the workspace's pnpm-lock.yaml as it is as bitx's (its versions are bit.lock's).
pub fn mark(root: &Path) -> std::io::Result<()> {
    match std::fs::read_to_string(root.join(PNPM_LOCK)) {
        Ok(text) => mark_text(root, &text),
        Err(_) => Ok(()),
    }
}

fn mark_text(root: &Path, text: &str) -> std::io::Result<()> {
    let path = root.join(MARK);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, crate::hash::sha1_hex(text.as_bytes()))
}

/// Whether the workspace's pnpm-lock.yaml is one bitx wrote from bit.lock (or recorded as matching it), unchanged
/// since.
pub fn intact(root: &Path) -> bool {
    let Ok(src) = std::fs::read_to_string(root.join(PNPM_LOCK)) else {
        return false;
    };
    std::fs::read_to_string(root.join(MARK))
        .is_ok_and(|m| m.trim() == crate::hash::sha1_hex(src.as_bytes()))
}

/// Whether the workspace has a pnpm-lock.yaml that isn't bitx's from bit.lock: pnpm's own, or one edited since bitx
/// wrote it.
pub fn edited(root: &Path) -> bool {
    root.join(PNPM_LOCK).is_file() && !intact(root)
}

/// A lockfile value as the YAML pnpm writes: block mappings, `resolution`/`engines` as flow mappings, platform lists as
/// flow sequences, single quotes only where YAML needs them, and a blank line between top-level sections and between
/// the entries of `importers`, `packages` and `snapshots`.
fn to_yaml(lock: &Value) -> String {
    let mut out = String::new();
    if let Some(m) = lock.as_object() {
        emit_map(&mut out, m, 0, true);
    }
    out
}

fn emit_map(out: &mut String, m: &Map<String, Value>, indent: usize, spaced: bool) {
    emit_entries(out, m.iter().collect(), indent, spaced);
}

/// Maps pnpm writes sorted by key (the rest keep their fields' order).
const SORTED: [&str; 8] = [
    "importers",
    "packages",
    "snapshots",
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
];

fn emit_entries(out: &mut String, entries: Vec<(&String, &Value)>, indent: usize, spaced: bool) {
    for (i, (k, v)) in entries.into_iter().enumerate() {
        if spaced && i > 0 {
            out.push('\n');
        }
        out.push_str(&" ".repeat(indent));
        out.push_str(&yaml_scalar(k, false));
        out.push(':');
        match v {
            Value::Object(o) if o.is_empty() => out.push_str(" {}\n"),
            Value::Object(o) if ["resolution", "engines"].contains(&k.as_str()) => {
                let items: Vec<String> = o
                    .iter()
                    .map(|(k, v)| format!("{}: {}", yaml_scalar(k, true), yaml_value(v, true)))
                    .collect();
                out.push_str(&format!(" {{{}}}\n", items.join(", ")));
            }
            Value::Object(o) => {
                out.push('\n');
                // the top level's big sections: a blank line after the header and between entries
                let big =
                    indent == 0 && ["importers", "packages", "snapshots"].contains(&k.as_str());
                if big {
                    out.push('\n');
                }
                let mut entries: Vec<(&String, &Value)> = o.iter().collect();
                if SORTED.contains(&k.as_str()) {
                    entries.sort_by(|a, b| a.0.cmp(b.0));
                }
                emit_entries(out, entries, indent + 2, big);
            }
            // lists pnpm writes as block sequences
            Value::Array(a)
                if ["depsRequiringBuild", "transitivePeerDependencies"].contains(&k.as_str())
                    && !a.is_empty() =>
            {
                out.push('\n');
                for v in a {
                    out.push_str(&format!(
                        "{}- {}\n",
                        " ".repeat(indent + 2),
                        yaml_value(v, false)
                    ));
                }
            }
            Value::Array(a) => {
                let items: Vec<String> = a.iter().map(|v| yaml_value(v, true)).collect();
                out.push_str(&format!(" [{}]\n", items.join(", ")));
            }
            v => out.push_str(&format!(" {}\n", yaml_value(v, false))),
        }
    }
}

fn yaml_value(v: &Value, flow: bool) -> String {
    match v {
        Value::String(s) => yaml_scalar(s, flow),
        Value::Null => "null".to_string(),
        v => v.to_string(),
    }
}

/// A string as a YAML scalar: plain unless YAML would read it as something else (a number, a boolean, an indicator
/// at the start, `: ` or ` #` inside, flow punctuation in a flow collection), then single-quoted.
fn yaml_scalar(s: &str, flow: bool) -> String {
    let reserved = [
        "true", "false", "null", "~", "yes", "no", "on", "off", "y", "n",
    ];
    // `9.0`, `1`, `1e5` read as numbers; `1.0.0` doesn't
    let numeric = s
        .chars()
        .all(|c| c.is_ascii_digit() || "+-._eE".contains(c))
        && s.chars().any(|c| c.is_ascii_digit())
        && s.matches('.').count() < 2;
    let quote = s.is_empty()
        || s.starts_with(|c: char| "-?:,[]{}#&*!|>'\"%@`".contains(c) || c.is_whitespace())
        || s.ends_with(|c: char| c == ':' || c.is_whitespace())
        || s.contains(": ")
        || s.contains(" #")
        || s.contains(['\n', '\t'])
        || (flow && s.contains([',', '[', ']', '{', '}']))
        || reserved.contains(&s.to_ascii_lowercase().as_str())
        || numeric;
    if quote {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        s.to_string()
    }
}

/// Whether the workspace's pnpm-lock.yaml is one bitx wrote (pnpm mode's lockfile, with its `bitx` block).
pub fn written_by_bitx(root: &Path) -> bool {
    std::fs::read_to_string(root.join(PNPM_LOCK)).is_ok_and(|s| s.contains("\nbitx:\n"))
}

/// bit.lock's packages section from a pnpm-lock.yaml bitx wrote (its `bitx` block); None for any other
/// pnpm-lock.yaml (adopting one goes through [`seed`]).
pub fn read_packages(root: &Path) -> Option<Value> {
    let src = std::fs::read_to_string(root.join(PNPM_LOCK)).ok()?;
    let doc = lock_document(&src)?;
    let bitx = yaml_json(&doc["bitx"]);
    if !bitx.is_object() {
        return None;
    }
    let skip: HashSet<&str> = bitx["graphOnly"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .collect();
    let unknown_peers: HashSet<&str> = bitx["unknownPeers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .collect();
    let mut resolved = Map::new();
    for (key, meta) in doc["packages"].as_hash().into_iter().flatten() {
        let Some(id) = scalar(key) else { continue };
        if skip.contains(id.as_str()) {
            continue;
        }
        let meta = yaml_json(meta);
        let snap = yaml_json(&doc["snapshots"][id.as_str()]);
        let (deps, aliases) = match bitx["deps"].get(&id) {
            Some(o) => (
                o["deps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d.as_str().map(String::from))
                    .collect(),
                o["aliases"].as_object().cloned().unwrap_or_default(),
            ),
            None => snapshot_deps(&snap),
        };
        let mut e = json!({ "integrity": meta["resolution"]["integrity"], "deps": deps, "hasBin": meta["hasBin"].as_bool().unwrap_or(false) });
        if let Some(t) = meta["resolution"]["tarball"].as_str().filter(|_| {
            parse_node_id(&id).is_some_and(|(_, v)| !super::remote::is_remote_version(&v))
        }) {
            e["tarball"] = t.into();
        }
        if !unknown_peers.contains(id.as_str()) {
            e["peers"] = meta["peerDependencies"]
                .as_object()
                .map(|m| Value::Object(m.clone()))
                .unwrap_or_else(|| json!({}));
            let optional: Vec<&String> = meta["peerDependenciesMeta"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, m)| m["optional"].as_bool() == Some(true))
                .map(|(n, _)| n)
                .collect();
            if !optional.is_empty() {
                e["optionalPeers"] = json!(optional);
            }
        }
        if !aliases.is_empty() {
            e["aliases"] = Value::Object(aliases);
        }
        for k in ["os", "cpu", "libc"] {
            if !meta[k].is_null() {
                e[k] = meta[k].clone();
            }
        }
        resolved.insert(id, e);
    }
    for (id, e) in bitx["unresolved"].as_object().into_iter().flatten() {
        resolved.insert(id.clone(), e.clone());
    }
    let section = |k: &str| {
        if bitx[k].is_object() {
            bitx[k].clone()
        } else {
            json!({})
        }
    };
    Some(
        json!({ "roots": section("roots"), "resolved": resolved, "overrides": section("overrides"), "integrity": section("integrity") }),
    )
}

fn yaml_json(y: &Yaml) -> Value {
    match y {
        Yaml::Hash(h) => Value::Object(
            h.iter()
                .filter_map(|(k, v)| Some((scalar(k)?, yaml_json(v))))
                .collect(),
        ),
        Yaml::Array(a) => Value::Array(a.iter().map(yaml_json).collect()),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Integer(i) => json!(i),
        Yaml::String(s) | Yaml::Real(s) => Value::String(s.clone()),
        _ => Value::Null,
    }
}

/// The lockfile's own document. pnpm 11 can write two into pnpm-lock.yaml: first the one locking pnpm itself and the
/// config dependencies (`packageManagerDependencies`, `configDependencies`), then the lockfile with the workspace's
/// importers and packages. A lockfile with one document is that document.
pub(crate) fn lock_document(src: &str) -> Option<Yaml> {
    let docs = YamlLoader::load_from_str(src).ok()?;
    let is_lock = |d: &Yaml| {
        ["packages", "snapshots", "bitx"]
            .iter()
            .any(|k| !d[*k].is_badvalue())
            || d["importers"].as_hash().is_some_and(|h| {
                h.values().any(|imp| {
                    ["dependencies", "devDependencies", "optionalDependencies"]
                        .iter()
                        .any(|k| !imp[*k].is_badvalue())
                })
            })
    };
    let at = docs.iter().rposition(is_lock).unwrap_or(0);
    docs.into_iter().nth(at)
}

/// `bit.lock`'s packages section (`roots`, `resolved`) from the workspace's pnpm-lock.yaml, if any.
pub fn seed(root: &Path) -> Option<Value> {
    let src = std::fs::read_to_string(root.join(PNPM_LOCK)).ok()?;
    convert(&src)
}

/// A pnpm-lock.yaml with no version bit.lock doesn't have, and no record of an edit (no sha1 of bitx's in node_modules,
/// as in a fresh clone): the lockfile bitx wrote with bit.lock (legacy's form leaves out the packages its importers
/// don't reach), nothing to adopt.
pub fn no_new_versions(root: &Path, lock: &Value, adopted: &Value) -> bool {
    let ids = |v: &Value| -> BTreeSet<String> {
        v["resolved"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, e)| e["integrity"].is_string())
            .map(|(id, _)| id.clone())
            .collect()
    };
    !root.join(MARK).exists() && ids(adopted).is_subset(&ids(lock))
}

/// Whether two packages sections hold the same versions: roots, resolved ids, their integrities and dependencies
/// (in any order) - a pnpm-lock.yaml pnpm rewrote without changing a version adopts nothing.
pub fn same_versions(a: &Value, b: &Value) -> bool {
    let resolved = |v: &Value| -> BTreeMap<String, (Option<String>, BTreeSet<String>)> {
        v["resolved"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, e)| {
                (
                    id.clone(),
                    (
                        e["integrity"].as_str().map(String::from),
                        e["deps"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|d| d.as_str().map(String::from))
                            .collect(),
                    ),
                )
            })
            .collect()
    };
    a["roots"] == b["roots"] && resolved(a) == resolved(b)
}

/// Each importer's specifiers (`dependencies/<name>` → specifier), from a lockfile value.
pub fn importer_specifiers(importers: &Value) -> BTreeMap<String, BTreeMap<String, String>> {
    importers
        .as_object()
        .into_iter()
        .flatten()
        .map(|(dir, imp)| {
            let mut m = BTreeMap::new();
            for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (name, d) in imp[section].as_object().into_iter().flatten() {
                    m.insert(
                        format!("{section}/{name}"),
                        d["specifier"].as_str().unwrap_or_default().to_string(),
                    );
                }
            }
            (dir.clone(), m)
        })
        .collect()
}

/// The specifiers legacy's manifests give each importer (what [`legacy_lockfile`] records, whether or not the plan has
/// a node for each).
pub fn legacy_specifiers(
    projects: &[super::legacy_manifests::Project],
) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for p in projects {
        let m = &p.manifest;
        let mut specs = BTreeMap::new();
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        let mut with_peers = m.dependencies.clone();
        for (name, spec) in &m.peer_dependencies {
            if !m.dependencies.contains_key(name)
                && !m.optional_dependencies.contains_key(name)
                && !m.dev_dependencies.contains_key(name)
            {
                with_peers.insert(name.clone(), spec.clone());
            }
        }
        for (section, entries) in [
            ("dependencies", &with_peers),
            ("optionalDependencies", &m.optional_dependencies),
            ("devDependencies", &m.dev_dependencies),
        ] {
            for (name, spec) in entries {
                let spec = spec.as_str().unwrap_or_default();
                if spec.starts_with("link:") || !placed.insert(name.as_str()) {
                    continue;
                }
                specs.insert(format!("{section}/{name}"), spec.to_string());
            }
        }
        out.insert(p.dir.clone(), specs);
    }
    out
}

/// Whether the workspace's pnpm-lock.yaml already says what bitx would write: importers with the specifiers of one
/// of `wanted` (the projects' manifests, or what bitx records of them, haven't changed), and every package version of
/// `packages` (the install's resolution) among its own. A lockfile another writer made that way (a legacy install's,
/// with its own peer wiring, maybe a few versions bitx doesn't need) is kept byte for byte: a legacy install of it
/// changes no version either.
pub fn keeps(
    root: &Path,
    wanted: &[BTreeMap<String, BTreeMap<String, String>>],
    packages: &Value,
) -> bool {
    let Ok(src) = std::fs::read_to_string(root.join(PNPM_LOCK)) else {
        return false;
    };
    let Some(doc) = lock_document(&src) else {
        return false;
    };
    let theirs = importer_specifiers(&yaml_json(&doc["importers"]));
    if !wanted.contains(&theirs) {
        return false;
    }
    let theirs: BTreeSet<String> = doc["packages"]
        .as_hash()
        .into_iter()
        .flatten()
        .filter_map(|(k, _)| scalar(k).and_then(|k| node_id(&k)))
        .collect();
    packages["resolved"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, e)| e["integrity"].is_string())
        .all(|(id, _)| theirs.contains(id))
}

/// What pnpm installed, from the workspace's pnpm-lock.yaml (v9): each snapshot's dependencies (full ids, peer
/// suffixes included), each importer's direct dependencies (importer dir → name → id), and each package's entry
/// (`packages`: resolution, engines, peers…). Workspace
/// links and injected workspace packages (`link:`, `file:`) left out.
#[allow(clippy::type_complexity)]
pub(crate) fn installed_graph(
    root: &Path,
) -> Option<(
    HashMap<String, Vec<String>>,
    HashMap<String, HashMap<String, String>>,
    HashMap<String, Value>,
    Value,
)> {
    let src = std::fs::read_to_string(root.join(PNPM_LOCK)).ok()?;
    let doc = lock_document(&src)?;
    doc["snapshots"].as_hash()?;
    let full = |name: &str, r: &str| -> Option<String> {
        if r.starts_with("link:")
            || r.starts_with("file:")
            || r.starts_with("workspace:")
            || r.contains("@file:")
        {
            return None;
        }
        Some(
            if r.starts_with(|c: char| c.is_ascii_digit()) || super::remote::is_remote_version(&r) {
                format!("{name}@{r}")
            } else {
                r.to_string()
            },
        )
    };
    let mut nodes: HashMap<String, Vec<String>> = HashMap::new();
    for (key, snap) in doc["snapshots"].as_hash().into_iter().flatten() {
        let Some(id) = scalar(key).filter(|k| !k.contains("@file:")) else {
            continue;
        };
        let mut deps = Vec::new();
        for section in ["dependencies", "optionalDependencies"] {
            for (name, r) in snap[section].as_hash().into_iter().flatten() {
                if let Some(d) = scalar(name).zip(scalar(r)).and_then(|(n, r)| full(&n, &r)) {
                    deps.push(d);
                }
            }
        }
        nodes.insert(id, deps);
    }
    let mut importers: HashMap<String, HashMap<String, String>> = HashMap::new();
    for (dir, importer) in doc["importers"].as_hash().into_iter().flatten() {
        let Some(dir) = scalar(dir) else { continue };
        let entry = importers.entry(dir).or_default();
        for section in ["dependencies", "devDependencies", "optionalDependencies"] {
            for (name, dep) in importer[section].as_hash().into_iter().flatten() {
                if let Some(id) = scalar(name)
                    .zip(scalar(&dep["version"]))
                    .and_then(|(n, r)| full(&n, &r).map(|id| (n, id)))
                {
                    entry.insert(id.0, id.1);
                }
            }
        }
    }
    let packages = doc["packages"]
        .as_hash()
        .into_iter()
        .flatten()
        .filter_map(|(k, meta)| Some((scalar(k)?, yaml_json(meta))))
        .collect();
    // and the lockfile as is: importers with their specifiers, every snapshot (injected workspace packages too, with
    // their transitive peers), legacy's `bit` block
    let raw = json!({
        "importers": yaml_json(&doc["importers"]),
        "snapshots": yaml_json(&doc["snapshots"]),
        "bit": yaml_json(&doc["bit"]),
        "settings": yaml_json(&doc["settings"]),
        "overrides": yaml_json(&doc["overrides"]),
        "pnpmfileChecksum": yaml_json(&doc["pnpmfileChecksum"]),
    });
    Some((nodes, importers, packages, raw))
}

/// `name@version` → integrity, from the workspace's pnpm-lock.yaml (empty without one).
pub fn integrities(root: &Path) -> BTreeMap<String, String> {
    let Ok(src) = std::fs::read_to_string(root.join(PNPM_LOCK)) else {
        return BTreeMap::new();
    };
    let Some(doc) = lock_document(&src) else {
        return BTreeMap::new();
    };
    doc["packages"]
        .as_hash()
        .into_iter()
        .flatten()
        .filter_map(|(key, meta)| {
            Some((
                scalar(key).and_then(|k| node_id(&k))?,
                scalar(&meta["resolution"]["integrity"])?,
            ))
        })
        .collect()
}

fn convert(src: &str) -> Option<Value> {
    let doc = lock_document(src)?;
    let mut resolved: BTreeMap<String, Value> = BTreeMap::new();
    // metadata: integrity, bin, platform (v9: `packages`; v6: the same entries carry dependencies too)
    for (key, meta) in doc["packages"].as_hash().into_iter().flatten() {
        let Some(id) = scalar(key).and_then(|k| node_id(&k)) else {
            continue;
        };
        let mut v = json!({ "deps": [], "hasBin": meta["hasBin"].as_bool().unwrap_or(false) });
        if let Some(i) = scalar(&meta["resolution"]["integrity"]) {
            v["integrity"] = i.into();
        }
        // a tarball's or a repository's (`name@<url>`): its own version; a commit's content keyed by the commit
        if let Some((_, version)) =
            parse_node_id(&id).filter(|(_, v)| super::remote::is_remote_version(v))
        {
            if let Some(own) = scalar(&meta["version"]) {
                v["version"] = own.into();
            }
            if v["integrity"].is_null() && super::remote::is_commit_version(&version) {
                v["integrity"] = super::remote::commit_integrity(&version).into();
            }
        }
        for k in ["os", "cpu", "libc"] {
            let list: Vec<String> = meta[k]
                .as_vec()
                .into_iter()
                .flatten()
                .filter_map(scalar)
                .collect();
            if !list.is_empty() {
                v[k] = json!(list);
            }
        }
        resolved.insert(id, v);
    }
    // dependencies: v9 keeps them per snapshot (one per peer variant); v6 inline in `packages`. The variants differ in
    // their peers: a name they resolve differently is a peer resolved per dependent, recorded in none (one entry lists
    // one version of each dependency; install resolves peers)
    let mut varies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let graphs = if doc["snapshots"].as_hash().is_some() {
        &doc["snapshots"]
    } else {
        &doc["packages"]
    };
    for (key, snap) in graphs.as_hash().into_iter().flatten() {
        let Some(id) = scalar(key).and_then(|k| node_id(&k)) else {
            continue;
        };
        let mut deps: Vec<String> = Vec::new();
        let mut aliases: Map<String, Value> = Map::new();
        for section in ["dependencies", "optionalDependencies"] {
            for (name, version) in snap[section].as_hash().into_iter().flatten() {
                if let Some((dep, alias)) = dep_id(name, version) {
                    if let Some(a) = alias {
                        aliases.insert(dep.clone(), a.into());
                    }
                    if !deps.contains(&dep) {
                        deps.push(dep);
                    }
                }
            }
        }
        if let Some(entry) = resolved.get_mut(&id) {
            let link_of = |d: &str, aliases: &Map<String, Value>| {
                aliases
                    .get(d)
                    .and_then(|a| a.as_str())
                    .map(String::from)
                    .or_else(|| node_id_name(d))
            };
            let known: Vec<(Option<String>, String)> = entry["deps"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|x| x.as_str())
                .map(|x| {
                    (
                        link_of(x, entry["aliases"].as_object().unwrap_or(&Map::new())),
                        x.to_string(),
                    )
                })
                .collect();
            let existing = entry["deps"].as_array_mut().unwrap();
            for d in deps {
                let link = link_of(&d, &aliases);
                match known.iter().find(|(l, _)| *l == link) {
                    Some((_, x)) if *x == d => {}
                    Some(_) => {
                        varies.entry(id.clone()).or_default().extend(link);
                    }
                    None => existing.push(d.into()),
                }
            }
            if !aliases.is_empty() {
                entry["aliases"] = Value::Object(aliases);
            }
        }
    }
    for (id, names) in &varies {
        if let Some(entry) = resolved.get_mut(id) {
            let aliases = entry["aliases"].as_object().cloned().unwrap_or_default();
            if let Some(deps) = entry["deps"].as_array_mut() {
                deps.retain(|d| {
                    d.as_str().is_none_or(|d| {
                        aliases
                            .get(d)
                            .and_then(|a| a.as_str())
                            .map(String::from)
                            .or_else(|| node_id_name(d))
                            .is_none_or(|l| !names.contains(&l))
                    })
                });
            }
        }
    }
    // roots: each importer's direct dependencies; a name pinned differently by several packages takes the
    // version most of them use
    let mut votes: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for (_, importer) in doc["importers"].as_hash().into_iter().flatten() {
        for section in ["dependencies", "devDependencies", "optionalDependencies"] {
            for (name, dep) in importer[section].as_hash().into_iter().flatten() {
                // v9/v6.1: { specifier, version }; older v6: version directly
                let version = if dep.as_hash().is_some() {
                    &dep["version"]
                } else {
                    dep
                };
                // roots are keyed by the name they're linked under, so an alias root needs nothing more
                if let (Some(n), Some((id, _))) = (scalar(name), dep_id(name, version)) {
                    // (a tarball's or a repository's: the spec that resolved to it, as an install records it)
                    if let (Some(spec), Some(entry)) =
                        (scalar(&dep["specifier"]), resolved.get_mut(&id))
                    {
                        if parse_node_id(&id)
                            .is_some_and(|(_, v)| super::remote::is_remote_version(&v))
                        {
                            let specs = entry
                                .as_object_mut()
                                .unwrap()
                                .entry("specs")
                                .or_insert_with(|| json!([]));
                            if let Some(list) = specs
                                .as_array_mut()
                                .filter(|l| !l.iter().any(|x| x.as_str() == Some(spec.as_str())))
                            {
                                list.push(spec.into());
                            }
                        }
                    }
                    *votes.entry(n).or_default().entry(id).or_default() += 1;
                }
            }
        }
    }
    let roots: Map<String, Value> = votes
        .into_iter()
        .filter_map(|(name, ids)| {
            ids.into_iter()
                .max_by_key(|(_, n)| *n)
                .map(|(id, _)| (name, Value::String(id)))
        })
        .collect();
    if roots.is_empty() && resolved.is_empty() {
        return None;
    }
    Some(json!({ "roots": roots, "resolved": resolved, "integrity": {} }))
}

/// `name@version` → `name`.
fn node_id_name(id: &str) -> Option<String> {
    parse_node_id(id).map(|(n, _)| n)
}

/// A lock key as a bitx node id: `react-dom@18.3.1(react@18.3.1)` / `/react-dom@18.3.1` → `react-dom@18.3.1`.
fn node_id(key: &str) -> Option<String> {
    let base = key.trim_start_matches('/').split('(').next()?;
    let at = if let Some(rest) = base.strip_prefix('@') {
        rest.find('@')? + 1
    } else {
        base.find('@')?
    };
    (at > 0 && at + 1 < base.len()).then(|| base.to_string())
}

/// A dependency entry (`name: version`) as a node id, with the alias it's linked under (`string-width-cjs:
/// string-width@4.2.3`); workspace links are skipped.
fn dep_id(name: &Yaml, version: &Yaml) -> Option<(String, Option<String>)> {
    let (name, version) = (scalar(name)?, scalar(version)?);
    if version.starts_with("link:")
        || version.starts_with("file:")
        || version.starts_with("workspace:")
    {
        return None;
    }
    let version = version.split('(').next()?.to_string();
    if version.starts_with(|c: char| c.is_ascii_digit())
        || super::remote::is_remote_version(&version)
    {
        return Some((format!("{name}@{version}"), None));
    }
    let id = node_id(&version)?;
    Some((id, Some(name)))
}

fn scalar(y: &Yaml) -> Option<String> {
    match y {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const V9: &str = "lockfileVersion: '9.0'
importers:
  .:
    devDependencies:
      typescript:
        specifier: ^5.6.0
        version: 5.9.3
  packages/ui:
    dependencies:
      '@pm/utils':
        specifier: workspace:*
        version: link:../utils
      react-dom:
        specifier: ^18.3.1
        version: 18.3.1(react@18.3.1)
packages:
  react-dom@18.3.1:
    resolution: {integrity: sha512-dom}
    peerDependencies:
      react: ^18.3.1
  react@18.3.1:
    resolution: {integrity: sha512-react}
  typescript@5.9.3:
    resolution: {integrity: sha512-ts}
    hasBin: true
  '@esbuild/darwin-arm64@0.21.5':
    resolution: {integrity: sha512-esb}
    cpu: [arm64]
    os: [darwin]
snapshots:
  react-dom@18.3.1(react@18.3.1):
    dependencies:
      react: 18.3.1
      string-width-cjs: string-width@4.2.3
  react@18.3.1: {}
  typescript@5.9.3: {}
  '@esbuild/darwin-arm64@0.21.5':
    optional: true
";

    #[test]
    fn pnpm_v9_lock_becomes_packages_section() {
        let v = convert(V9).unwrap();
        assert_eq!(
            v["roots"],
            json!({ "typescript": "typescript@5.9.3", "react-dom": "react-dom@18.3.1" })
        );
        assert_eq!(
            v["resolved"]["react-dom@18.3.1"]["deps"],
            json!(["react@18.3.1", "string-width@4.2.3"])
        );
        assert_eq!(
            v["resolved"]["react-dom@18.3.1"]["aliases"],
            json!({ "string-width@4.2.3": "string-width-cjs" })
        );
        assert_eq!(v["resolved"]["react-dom@18.3.1"]["integrity"], "sha512-dom");
        assert_eq!(v["resolved"]["typescript@5.9.3"]["hasBin"], true);
        assert_eq!(
            v["resolved"]["@esbuild/darwin-arm64@0.21.5"]["os"],
            json!(["darwin"])
        );
    }

    /// pnpm 11's document locking pnpm itself, ahead of the lockfile's own
    pub(crate) const PM_DOC: &str = "---
lockfileVersion: '9.0'
importers:
  .:
    configDependencies: {}
    packageManagerDependencies:
      pnpm:
        specifier: 12.18.0
        version: 12.18.0
packages:
  pnpm@12.18.0:
    resolution: {integrity: sha512-pnpm}
    hasBin: true
snapshots:
  pnpm@12.18.0: {}
---
";

    #[test]
    fn a_lockfile_after_pnpms_own_document_is_the_one_read() {
        let two = format!("{PM_DOC}{V9}");
        assert_eq!(convert(&two), convert(V9));
        assert!(convert(&two).unwrap()["resolved"]
            .get("pnpm@12.18.0")
            .is_none());
        assert!(lock_document(&two).unwrap()["importers"]["packages/ui"]
            .as_hash()
            .is_some());
        // one document, or only pnpm's: that document
        assert!(lock_document(V9).unwrap()["importers"]["packages/ui"]
            .as_hash()
            .is_some());
        assert!(lock_document(PM_DOC).unwrap()["packages"]["pnpm@12.18.0"]
            .as_hash()
            .is_some());
    }

    #[test]
    fn peer_variants_seed_one_version_of_each_dependency() {
        let src = "lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      parser:
        specifier: 6.19.1
        version: 6.19.1(typescript@5.5.3)
packages:
  parser@6.19.1:
    resolution: {integrity: sha512-p}
    peerDependencies:
      typescript: '*'
    peerDependenciesMeta:
      typescript:
        optional: true
  debug@4.4.3:
    resolution: {integrity: sha512-d}
  typescript@5.5.3:
    resolution: {integrity: sha512-a}
  typescript@6.0.3:
    resolution: {integrity: sha512-b}
snapshots:
  parser@6.19.1(typescript@5.5.3):
    dependencies:
      debug: 4.4.3
      typescript: 5.5.3
  parser@6.19.1(typescript@6.0.3):
    dependencies:
      debug: 4.4.3
      typescript: 6.0.3
  debug@4.4.3: {}
  typescript@5.5.3: {}
  typescript@6.0.3: {}
";
        let v = convert(src).unwrap();
        // the variants' typescript is resolved per dependent at install, not listed twice
        assert_eq!(
            v["resolved"]["parser@6.19.1"]["deps"],
            json!(["debug@4.4.3"])
        );
    }

    /// BITX_RT_DIR=<dir with a pnpm-lock.yaml bitx wrote> BITX_RT_BITLOCK=<a bit.lock>: the packages read back match
    #[test]
    #[ignore]
    fn roundtrip_files() {
        let dir = std::env::var("BITX_RT_DIR").unwrap();
        let got = read_packages(Path::new(&dir)).unwrap();
        let src = std::fs::read_to_string(std::env::var("BITX_RT_BITLOCK").unwrap()).unwrap();
        let want: Value = serde_json::from_str(&src[src.find('{').unwrap()..]).unwrap();
        let want = &want["packages"];
        for k in ["roots", "overrides", "integrity"] {
            assert_eq!(got[k], want[k], "{k}");
        }
        let (g, w) = (
            got["resolved"].as_object().unwrap(),
            want["resolved"].as_object().unwrap(),
        );
        let missing: Vec<&String> = w.keys().filter(|k| !g.contains_key(*k)).collect();
        let extra: Vec<&String> = g.keys().filter(|k| !w.contains_key(*k)).collect();
        eprintln!(
            "resolved {} / {} · missing {} {:?} · extra {} {:?}",
            g.len(),
            w.len(),
            missing.len(),
            &missing[..missing.len().min(5)],
            extra.len(),
            &extra[..extra.len().min(5)]
        );
        let mut differ = 0;
        for (k, we) in w {
            let Some(ge) = g.get(k) else { continue };
            let norm = |e: &Value| {
                let mut e = e.clone();
                for k in ["deps", "optionalPeers"] {
                    if let Some(d) = e[k].as_array_mut() {
                        d.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                    }
                }
                e
            };
            if norm(ge) != norm(we) {
                differ += 1;
                if differ <= 5 {
                    eprintln!("{k}:\n  got  {}\n  want {}", norm(ge), norm(we));
                }
            }
        }
        eprintln!("{differ} entries differ");
        assert!(missing.is_empty() && extra.is_empty() && differ == 0);
    }

    #[test]
    fn yaml_quotes_like_pnpm() {
        assert_eq!(yaml_scalar("9.0", false), "'9.0'");
        assert_eq!(yaml_scalar("1.0.0", false), "1.0.0");
        assert_eq!(yaml_scalar("@scope/pkg@1.0.0", false), "'@scope/pkg@1.0.0'");
        assert_eq!(yaml_scalar("^1.0.0", false), "^1.0.0");
        assert_eq!(yaml_scalar(">=14", true), "'>=14'");
        assert_eq!(yaml_scalar("workspace:*", false), "workspace:*");
        assert_eq!(yaml_scalar("link:../comp2", false), "link:../comp2");
        assert_eq!(yaml_scalar("true", false), "'true'");
    }

    #[test]
    fn link_paths_are_relative() {
        assert_eq!(relative_dir("comp1", "comp2"), "../comp2");
        assert_eq!(relative_dir(".", "a/b"), "a/b");
        assert_eq!(relative_dir("a/b", "a/c/d"), "../c/d");
    }

    #[test]
    fn peer_variants_get_pnpm_suffixes() {
        let packages: BTreeMap<String, Value> = [
            (
                "user@1.0.0".to_string(),
                json!({ "peerDependencies": { "react": "^18" } }),
            ),
            ("react@18.3.1".to_string(), json!({})),
            ("app@1.0.0".to_string(), json!({})),
        ]
        .into();
        let mut snapshots: BTreeMap<String, Value> = [
            (
                "user@1.0.0".to_string(),
                json!({ "dependencies": { "react": "18.3.1" } }),
            ),
            ("react@18.3.1".to_string(), json!({})),
            (
                "app@1.0.0".to_string(),
                json!({ "dependencies": { "user": "1.0.0" } }),
            ),
        ]
        .into();
        let renamed = peer_suffixes(&packages, &mut snapshots);
        assert_eq!(renamed["user@1.0.0"], "user@1.0.0(react@18.3.1)");
        assert!(snapshots.contains_key("user@1.0.0(react@18.3.1)"));
        assert_eq!(
            snapshots["app@1.0.0"]["dependencies"]["user"],
            "1.0.0(react@18.3.1)"
        );
    }

    /// A workspace with two components (button depends on theme) and one env: legacy's form, settings to snapshots.
    #[test]
    fn legacy_form_has_legacy_importers_and_injected_components() {
        use crate::install::legacy_manifests::{manifests, Comp, CompDep, Env, Inputs, Pkg};
        let packages = json!({
            "roots": { "react": "react@18.3.1" },
            "resolved": {
                "react@18.3.1": { "integrity": "sha512-react", "deps": [], "peers": {} },
                "ui-lib@1.0.0": { "integrity": "sha512-ui", "deps": ["react@18.3.1"], "peers": { "react": "^18.0.0" } },
            },
        });
        let nodes: BTreeSet<String> = ["react@18.3.1", "ui-lib@1.0.0"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let edges: BTreeMap<String, BTreeSet<String>> = [(
            "ui-lib@1.0.0".to_string(),
            ["react@18.3.1".to_string()].into(),
        )]
        .into();
        let aliases = HashMap::new();
        let integrity: BTreeMap<(String, String), String> = [
            (("react".into(), "18.3.1".into()), "sha512-react".into()),
            (("ui-lib".into(), "1.0.0".into()), "sha512-ui".into()),
        ]
        .into();
        let bins = HashMap::new();
        let root_choice: BTreeMap<&str, &str> = [("react", "react@18.3.1")].into();
        let ws: HashSet<String> =
            ["@acme/ui.button".to_string(), "@acme/ui.theme".to_string()].into();
        let plan = Plan {
            packages: &packages,
            nodes: &nodes,
            edges: &edges,
            aliases: &aliases,
            integrity: &integrity,
            bins: &bins,
            root_choice: &root_choice,
            ws_packages: &ws,
        };
        let pkg = |name: &str, version: &str, lifecycle: &str| Pkg {
            name: name.into(),
            version: version.into(),
            lifecycle: lifecycle.into(),
            optional: false,
        };
        let env = Env {
            id: "acme.envs/react".into(),
            self_peers: vec![("react".into(), "18.3.1".into(), false, false)],
            package: None,
            root_dir: "node_modules/.bit_roots/acme.envs_react".into(),
        };
        let button = Comp {
            dir: "ui/button".into(),
            package_name: "@acme/ui.button".into(),
            env: env.id.clone(),
            packages: vec![
                pkg("react", "^18.0.0", "peer"),
                pkg("ui-lib", "^1.0.0", "runtime"),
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
            env: env.id.clone(),
            packages: vec![pkg("react", "^18.0.0", "peer")],
            components: vec![],
            missing: vec![],
        };
        let (projects, overrides) = manifests(&Inputs {
            comps: vec![button, theme],
            apps: vec![],
            envs: vec![env],
            root_policy: vec![],
            overrides: Map::new(),
        });
        let components: HashMap<String, String> = [
            ("@acme/ui.button".to_string(), "ui/button".to_string()),
            ("@acme/ui.theme".to_string(), "ui/theme".to_string()),
        ]
        .into();
        let pick = |_: &str, name: &str, _: &str| -> Option<String> {
            nodes
                .iter()
                .find(|n| n.starts_with(&format!("{name}@")))
                .cloned()
        };
        let build: BTreeSet<String> = ["ui-lib@1.0.0".to_string()].into();
        let form = LegacyForm {
            projects: &projects,
            overrides: &overrides,
            components: &components,
            pick: &pick,
            requiring_build: &build,
            auto_install_peers: true,
            dedupe_peers: true,
        };
        let text = render(&legacy_lockfile(&plan, &form));
        // no header of bitx's own; legacy's settings and overrides
        assert!(text.starts_with("lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  dedupePeers: true\n  excludeLinksFromLockfile: true\n  injectWorkspacePackages: true\n\noverrides:\n  '@teambit/legacy@*': '-'\n  '@teambit/harmony@*': '-'\n\nimporters:\n\n  .:\n"), "{text}");
        // the root: what the components agree on; a component: its peers merged into its dependencies, no workspace links
        assert!(text.contains("  .:\n    dependencies:\n      react:\n        specifier: ^18.0.0\n        version: 18.3.1\n      ui-lib:\n        specifier: ^1.0.0\n        version: 1.0.0\n"), "{text}");
        assert!(text.contains("  ui/button:\n    dependencies:\n      react:\n        specifier: ^18.0.0\n        version: 18.3.1\n      ui-lib:\n"), "{text}");
        assert!(!text.contains("link:"), "{text}");
        // the env root injects every component, keyed by its peers
        assert!(text.contains("  node_modules/.bit_roots/acme.envs_react:\n    dependencies:\n      '@acme/ui.button':\n        specifier: workspace:*\n        version: file:ui/button(react@18.3.1)\n"), "{text}");
        assert!(text.contains("  '@acme/ui.button@file:ui/button':\n    resolution: {directory: ui/button, type: directory}\n    peerDependencies:\n      react: ^18.0.0\n"), "{text}");
        assert!(text.contains("  '@acme/ui.button@file:ui/button(react@18.3.1)':\n    dependencies:\n      '@acme/ui.theme': file:ui/theme(react@18.3.1)\n      react: 18.3.1\n      ui-lib: 1.0.0\n"), "{text}");
        // legacy's `bit` block, between packages and snapshots, as a block sequence
        assert!(
            text.contains("\nbit:\n  depsRequiringBuild:\n    - ui-lib@1.0.0\n\nsnapshots:\n"),
            "{text}"
        );
    }

    #[test]
    fn pnpm_v6_keys() {
        assert_eq!(
            node_id("/react-dom@18.3.1(react@18.3.1)").as_deref(),
            Some("react-dom@18.3.1")
        );
        assert_eq!(
            node_id("/@types/node@20.1.0").as_deref(),
            Some("@types/node@20.1.0")
        );
        assert_eq!(node_id("react").as_deref(), None);
    }
}
