//! Components their language's own toolchain installs and builds - no env, no node_modules: Cargo crates, Python
//! projects, Java modules and Go modules. A component's toolchain is its manifest's: a `Cargo.toml` makes a crate; a
//! `pyproject.toml` declaring a project (`[project]` or `[tool.poetry]`) makes a Python project, a `pom.xml` or Gradle
//! build file a Java module and a `go.mod` a Go module - unless a `package.json` next to it makes the directory an npm
//! package (discovery reads npm workspaces first, and agrees).

use std::collections::HashMap;
use std::path::Path;

use crate::models::ComponentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Toolchain {
    Cargo,
    Python,
    /// Maven or Gradle (Java, Kotlin)
    Java,
    /// the go command (Go modules)
    Go,
}

impl Toolchain {
    /// The toolchain of the component in `dir` of the workspace at `root`; None for an npm package (an env builds
    /// it). Python, Java and Go only where the workspace enables them (see `enabled`).
    pub fn of(root: &Path, dir: &Path) -> Option<Toolchain> {
        // a package folder with a package.json is an npm package, a Cargo.toml next to it (napi-rs) or not; the
        // workspace root keeps its root crate (a root package.json is often only the repo's tooling)
        // (the root's Cargo.toml is often only the Cargo workspace - no `[package]`: a Python or Java project there
        // is the root's component)
        let root_dir = same_dir(root, dir);
        if dir.join("Cargo.toml").is_file()
            && (!dir.join("package.json").is_file() || root_dir)
            && (!root_dir || crate::cargo::is_package(dir))
        {
            return Some(Toolchain::Cargo);
        }
        if dir.join("package.json").is_file() {
            return None;
        }
        // (a workspace taking no Python, Java or Go components - every one made before them - probes nothing more:
        // this is asked for every component by most commands)
        let langs = languages(root);
        if langs
            .as_ref()
            .is_some_and(|l| !l.iter().any(|x| x == "python" || x == "java" || x == "go"))
        {
            return None;
        }
        Toolchain::of_dir(dir).filter(|t| {
            langs
                .as_ref()
                .is_none_or(|l| l.iter().any(|x| x == t.name()))
        })
    }

    /// The toolchain `dir`'s manifests make it, whatever the workspace enables: a folder with a package.json is an
    /// npm package (a Cargo.toml next to it is its native code, napi-rs's).
    pub fn of_dir(dir: &Path) -> Option<Toolchain> {
        if dir.join("package.json").is_file() {
            return None;
        }
        if crate::cargo::is_package(dir) {
            return Some(Toolchain::Cargo);
        }
        if crate::python::is_project(dir) {
            return Some(Toolchain::Python);
        }
        if crate::java::is_module(dir) {
            return Some(Toolchain::Java);
        }
        if crate::go::is_module(dir) {
            return Some(Toolchain::Go);
        }
        None
    }

    /// `cargo`, `python`: discovery's `source` and the name reports use
    pub fn name(self) -> &'static str {
        match self {
            Toolchain::Cargo => "cargo",
            Toolchain::Python => "python",
            Toolchain::Java => "java",
            Toolchain::Go => "go",
        }
    }

    pub fn manifest(self) -> &'static str {
        match self {
            Toolchain::Cargo => "Cargo.toml",
            Toolchain::Python => "pyproject.toml",
            Toolchain::Java => "pom.xml",
            Toolchain::Go => "go.mod",
        }
    }

    /// The language's name in reports: `Rust`, `Python`, `Java`, `Go`
    pub fn language(self) -> &'static str {
        match self {
            Toolchain::Cargo => "Rust",
            Toolchain::Python => "Python",
            Toolchain::Java => "Java",
            Toolchain::Go => "Go",
        }
    }

    /// What a component of it is called: `crate`, `project`
    pub fn unit_noun(self) -> &'static str {
        match self {
            Toolchain::Cargo => "crate",
            Toolchain::Python => "project",
            Toolchain::Java => "module",
            Toolchain::Go => "module",
        }
    }
}

/// The languages a workspace takes components in, beyond npm packages and crates: `workspace.jsonc`'s
/// `teambit.workspace/workspace.languages` (`bitx init` writes it). A workspace without the setting - one made before
/// these languages, in either mode - gets none of them: upgrading bitx never turns a folder that happens to have a
/// pyproject.toml, pom.xml or go.mod into a component, or hands an existing component to another toolchain. A
/// directory that isn't a workspace yet (`bitx init`, `bitx impact` without one) has them all.
pub fn languages(root: &Path) -> Option<Vec<String>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<
            HashMap<std::path::PathBuf, (Option<std::time::SystemTime>, Option<Vec<String>>)>,
        >,
    > = std::sync::OnceLock::new();
    let file = root.join(crate::workspace::WORKSPACE_JSONC);
    let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some((_, v)) = cache.get(root).filter(|(t, _)| *t == mtime) {
        return v.clone();
    }
    let v = match std::fs::read_to_string(&file) {
        // not a workspace: everything
        Err(_) => None,
        Ok(src) => Some(
            crate::workspace::jsonc::parse(&src)
                .ok()
                .and_then(|c| {
                    c["teambit.workspace/workspace"]["languages"]
                        .as_array()
                        .cloned()
                })
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        ),
    };
    cache.insert(root.to_path_buf(), (mtime, v.clone()));
    v
}

/// The languages `bitx init` enables in a new workspace.
pub const INIT_LANGUAGES: &[&str] = &["python", "java", "go"];

/// Whether the workspace at `root` takes `t`'s components (crates always: they were before these languages).
pub fn enabled(root: &Path, t: Toolchain) -> bool {
    t == Toolchain::Cargo || languages(root).is_none_or(|l| l.iter().any(|x| x == t.name()))
}

/// Whether a workspace whose config is `ws_config` takes `t`'s components (crates always; None: not a workspace yet).
pub fn enabled_in_config(ws_config: Option<&serde_json::Value>, t: Toolchain) -> bool {
    t == Toolchain::Cargo || enabled_in(ws_config, t.name())
}

/// Whether a workspace whose config is `ws_config` takes `lang`'s components (None: not a workspace yet).
pub fn enabled_in(ws_config: Option<&serde_json::Value>, lang: &str) -> bool {
    match ws_config {
        None => true,
        Some(c) => c["teambit.workspace/workspace"]["languages"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == lang)),
    }
}

/// `a` and `b` are the same directory (`root/.` is `root`).
fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect::<std::path::PathBuf>()
    };
    norm(a) == norm(b)
}

/// How a toolchain's install of its components went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    Done,
    /// nothing changed since its last install: nothing ran
    UpToDate,
    Failed,
}

/// Every manifest file that declares a component, whatever its language (watch re-reads the components when
/// one changes).
pub const MANIFESTS: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "go.mod",
    "go.work",
];

/// The manifest a repo's root has, for messages ("keeps your package.json"): package.json, else Cargo.toml,
/// pyproject.toml, pom.xml, the Gradle build file, go.mod.
pub fn root_manifest(root: &Path) -> &'static str {
    [
        "package.json",
        "Cargo.toml",
        "pyproject.toml",
        "pom.xml",
        "build.gradle.kts",
        "build.gradle",
        "go.mod",
    ]
    .into_iter()
    .find(|m| root.join(m).is_file())
    .unwrap_or("package.json")
}

/// A directory with its own manifest is a package of its own (its files aren't its parent's).
pub fn has_manifest(dir: &Path) -> bool {
    dir.join("package.json").is_file()
        || dir.join("Cargo.toml").is_file()
        || crate::python::is_project(dir)
        || crate::java::is_module(dir)
        || crate::go::is_module(dir)
}

// ---- dependencies between components ---------------------------------------------------------------------------

/// What a core env component's manifest and sources say about it, read once (in parallel, for every component).
struct Facts {
    id: ComponentId,
    env: &'static dyn crate::core_envs::CoreEnv,
    names: Vec<String>,
    refs: Vec<crate::core_envs::Dep>,
    provides: Vec<String>,
    /// (file, imported name); only read when asked for
    imports: Vec<(String, String)>,
}

fn facts(root: &Path, components: &[(ComponentId, String)], with_imports: bool) -> Vec<Facts> {
    use rayon::prelude::*;
    components
        .par_iter()
        .filter_map(|(id, d)| {
            let dir = root.join(d);
            let env = crate::core_envs::for_dir(root, &dir)?;
            Some(Facts {
                id: id.clone(),
                env,
                names: env.names(root, &dir),
                refs: env.refs(root, d),
                provides: if with_imports {
                    env.provides(&dir)
                } else {
                    Vec::new()
                },
                // (a component on a published release of the workspace's packages imports that release)
                imports: if with_imports && !env.uses_published_workspace(&dir) {
                    env.imports(&dir)
                } else {
                    Vec::new()
                },
            })
        })
        .collect()
}

/// The dependency graph and, by component, the imports of other workspace components its manifest doesn't declare
/// (`file -> imported name (component)`): such an import works in the workspace and breaks wherever the component is
/// installed on its own, and the graph (impact, dependents) misses it. Every component's manifest and sources read
/// once, in parallel.
pub fn manifest_graph(root: &Path, components: &[(ComponentId, String)]) -> ManifestGraph {
    let facts = facts(root, components, true);
    let (mut deps, mut dev_only) = graph(root, components, &facts);
    let (undeclared, test_only) = undeclared(&facts, &deps);
    // what only tests import without declaring: dev dependencies (the version records them; nothing to fix)
    for (id, list) in &test_only {
        let d = deps.entry(id.clone()).or_default();
        for c in list {
            if !d.contains(c) {
                d.push(c.clone());
                dev_only.insert((id.clone(), c.clone()));
            }
        }
        d.sort();
    }
    ManifestGraph {
        deps,
        dev_only,
        undeclared,
        test_only,
    }
}

/// What the manifests say about the dependencies between core env components.
pub struct ManifestGraph {
    /// component → the workspace components it depends on
    pub deps: HashMap<ComponentId, Vec<ComponentId>>,
    /// (component, dependency) edges only its tests and tooling need: a cycle through one is allowed
    pub dev_only: std::collections::HashSet<(ComponentId, ComponentId)>,
    /// component → `file -> import (component)` lines its manifest doesn't declare
    pub undeclared: HashMap<ComponentId, Vec<String>>,
    /// component → the workspace components only its tests import without its manifest declaring them (dev
    /// dependencies, in `deps` and `dev_only` too)
    pub test_only: HashMap<ComponentId, Vec<ComponentId>>,
}

type Graph = HashMap<ComponentId, Vec<ComponentId>>;

fn graph(
    _root: &Path,
    components: &[(ComponentId, String)],
    facts: &[Facts],
) -> (Graph, std::collections::HashSet<(ComponentId, ComponentId)>) {
    let by_dir: HashMap<String, &ComponentId> = components
        .iter()
        .map(|(id, d)| (crate::core_envs::normalize(d), id))
        .collect();
    // (env, name) → the component going by it
    let mut by_name: HashMap<(Toolchain, &str), &ComponentId> = HashMap::new();
    for f in facts {
        for n in &f.names {
            by_name.insert((f.env.toolchain(), n.as_str()), &f.id);
        }
    }
    let mut out: HashMap<ComponentId, Vec<ComponentId>> = HashMap::new();
    let mut dev_only = std::collections::HashSet::new();
    for f in facts {
        // dependency → only dev
        let mut deps: Vec<(ComponentId, bool)> = Vec::new();
        for r in &f.refs {
            let dep = match &r.to {
                crate::core_envs::Ref::Dir(p) => {
                    by_dir.get(&crate::core_envs::normalize(p)).copied()
                }
                crate::core_envs::Ref::Name(n) => {
                    by_name.get(&(f.env.toolchain(), n.as_str())).copied()
                }
            };
            if let Some(dep) = dep.filter(|dep| **dep != f.id) {
                match deps.iter_mut().find(|(d, _)| d == dep) {
                    Some(e) => e.1 &= r.dev,
                    None => deps.push((dep.clone(), r.dev)),
                }
            }
        }
        if !deps.is_empty() {
            deps.sort();
            for (d, dev) in &deps {
                if *dev {
                    dev_only.insert((f.id.clone(), d.clone()));
                }
            }
            out.insert(f.id.clone(), deps.into_iter().map(|(d, _)| d).collect());
        }
    }
    (out, dev_only)
}

/// A test or test-support file of a component (`tests/…`, `test_x.py`, `x_test.py`, `conftest.py`, Maven/Gradle's
/// `src/test/…`, Go's `x_test.go` and `testdata/…`): what only its tests need.
pub fn is_test_path(rel: &str) -> bool {
    let file = rel.rsplit('/').next().unwrap_or(rel);
    rel.split('/').any(|seg| {
        matches!(
            seg,
            "tests" | "test" | "testing" | "integration_tests" | "testFixtures" | "testdata"
        )
    }) || file.starts_with("test_")
        || file.ends_with("_test.py")
        || file.ends_with("_test.go")
        || file == "conftest.py"
}

/// Undeclared imports of other workspace components: those in code (`file -> import (component)` lines, an issue),
/// and those only tests make (component → the components they import: dev dependencies, recorded as such).
type Undeclared = (
    HashMap<ComponentId, Vec<String>>,
    HashMap<ComponentId, Vec<ComponentId>>,
);

fn undeclared(facts: &[Facts], deps: &HashMap<ComponentId, Vec<ComponentId>>) -> Undeclared {
    let mut out: HashMap<ComponentId, Vec<String>> = HashMap::new();
    let mut test_only: HashMap<ComponentId, Vec<ComponentId>> = HashMap::new();
    // (env, a provided name) → the components providing it
    let mut providers: HashMap<(Toolchain, &str), Vec<&ComponentId>> = HashMap::new();
    for f in facts {
        for n in &f.provides {
            providers
                .entry((f.env.toolchain(), n.as_str()))
                .or_default()
                .push(&f.id);
        }
    }
    if providers.is_empty() {
        return (out, test_only);
    }
    for f in facts {
        // what it reaches through its declared dependencies, transitively
        let mut reach: std::collections::HashSet<&ComponentId> = std::collections::HashSet::new();
        let mut stack: Vec<&ComponentId> = deps.get(&f.id).into_iter().flatten().collect();
        while let Some(d) = stack.pop() {
            if reach.insert(d) {
                stack.extend(deps.get(d).into_iter().flatten());
            }
        }
        let mut found: Vec<String> = Vec::new();
        for (file, import) in &f.imports {
            // the components providing it: a provided name is the import or one of its dotted prefixes
            // (`com.acme.money` of `com.acme.money.Money`), the env saying whether it matches, and the most specific
            // one anyone provides decides - the component's own (its class in a package another module shares too)
            // or a declared dependency's is fine
            let mut prefixes: Vec<&str> = import
                .char_indices()
                .filter(|(_, c)| *c == '.')
                .map(|(i, _)| &import[..i])
                .chain(std::iter::once(import.as_str()))
                .collect();
            prefixes.reverse();
            let owners = prefixes
                .into_iter()
                .filter(|p| f.env.import_matches(import, p))
                .find_map(|p| providers.get(&(f.env.toolchain(), p)));
            let Some(owners) = owners else { continue };
            // (a dependency's dependencies come along wherever it's installed: Maven's compile scope, Python's
            // requirements)
            if owners.iter().any(|o| **o == f.id || reach.contains(*o)) {
                continue;
            }
            let owner = owners[0];
            if is_test_path(file) {
                let list = test_only.entry(f.id.clone()).or_default();
                if !list.contains(owner) {
                    list.push(owner.clone());
                }
                continue;
            }
            let line = format!("{file} -> {import} ({owner})");
            if !found.contains(&line) {
                found.push(line);
            }
        }
        if !found.is_empty() {
            out.insert(f.id.clone(), found);
        }
    }
    // (one also imported by code is an issue there, not only a test's)
    for (id, lines) in &out {
        if let Some(list) = test_only.get_mut(id) {
            list.retain(|c| !lines.iter().any(|l| l.ends_with(&format!("({c})"))));
        }
    }
    test_only.retain(|_, l| !l.is_empty());
    (out, test_only)
}

/// The workspace components the core env component in `dir` (absolute) depends on by its manifest, and whether only
/// optionally (dev, test, an extra): what its version records as its component dependencies. `components`: every
/// workspace component's id → (version, rootDir). The other components' names (what manifests refer to them by) are
/// read once per workspace and process.
pub fn manifest_deps_of(
    root: &Path,
    components: &HashMap<ComponentId, (String, String)>,
    dir: &Path,
) -> Vec<(ComponentId, bool)> {
    type Names = HashMap<(Toolchain, String), ComponentId>;
    static NAMES: std::sync::OnceLock<
        std::sync::Mutex<HashMap<std::path::PathBuf, (usize, std::sync::Arc<Names>)>>,
    > = std::sync::OnceLock::new();
    let Some(env) = crate::core_envs::for_dir(root, dir) else {
        return Vec::new();
    };
    let rel = dir
        .strip_prefix(root)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    // (the caches are read and filled under their lock, never computed under it: the computing can run rayon jobs,
    // and a worker waiting in them can be handed another component's call here - which would wait on the lock forever)
    let cached = NAMES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(root)
        .filter(|(n, _)| *n == components.len())
        .map(|(_, m)| m.clone());
    let names = match cached {
        Some(m) => m,
        None => {
            let mut m: Names = HashMap::new();
            for (id, (_, d)) in components {
                let abs = root.join(d);
                if let Some(e) = crate::core_envs::for_dir(root, &abs) {
                    for n in e.names(root, &abs) {
                        m.insert((e.toolchain(), n), id.clone());
                    }
                }
            }
            let m = std::sync::Arc::new(m);
            NAMES
                .get_or_init(Default::default)
                .lock()
                .unwrap()
                .insert(root.to_path_buf(), (components.len(), m.clone()));
            m
        }
    };
    let own = components
        .iter()
        .find(|(_, (_, d))| crate::core_envs::normalize(d) == crate::core_envs::normalize(&rel))
        .map(|(id, _)| id.clone());
    let mut out: Vec<(ComponentId, bool)> = Vec::new();
    for r in env.refs(root, &rel) {
        let dep = match &r.to {
            crate::core_envs::Ref::Dir(p) => components
                .iter()
                .find(|(_, (_, d))| {
                    crate::core_envs::normalize(d) == crate::core_envs::normalize(p)
                })
                .map(|(id, _)| id.clone()),
            crate::core_envs::Ref::Name(n) => names.get(&(env.toolchain(), n.clone())).cloned(),
        };
        let Some(dep) = dep.filter(|d| Some(d) != own.as_ref()) else {
            continue;
        };
        match out.iter_mut().find(|(d, _)| *d == dep) {
            Some(e) => e.1 &= r.dev,
            None => out.push((dep, r.dev)),
        }
    }
    // what only its tests import of other components without declaring it: dev dependencies (the workspace's graph,
    // read once per workspace and process)
    if let Some(own) = &own {
        type TestOnly = HashMap<ComponentId, Vec<ComponentId>>;
        static TEST_ONLY: std::sync::OnceLock<
            std::sync::Mutex<HashMap<std::path::PathBuf, (usize, std::sync::Arc<TestOnly>)>>,
        > = std::sync::OnceLock::new();
        let cached = TEST_ONLY
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .get(root)
            .filter(|(n, _)| *n == components.len())
            .map(|(_, m)| m.clone());
        let test_only = match cached {
            Some(m) => m,
            None => {
                // (manifest_graph runs rayon jobs: not under the lock)
                let list: Vec<(ComponentId, String)> = components
                    .iter()
                    .map(|(id, (_, d))| (id.clone(), d.clone()))
                    .collect();
                let m = std::sync::Arc::new(manifest_graph(root, &list).test_only);
                TEST_ONLY
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap()
                    .insert(root.to_path_buf(), (components.len(), m.clone()));
                m
            }
        };
        for c in test_only.get(own).into_iter().flatten() {
            if !out.iter().any(|(d, _)| d == c) {
                out.push((c.clone(), true));
            }
        }
    }
    out
}

/// One component's dependency graph (what its version's `dependenciesGraphRef` points to), from its language's lock
/// (`lock`: a core env's `lock_graph` - `roots` and `packages` by package URL): everything its node (`root`) reaches,
/// each package with its hashes, source and dependency edges; the workspace's own packages as component nodes at the
/// versions this snap gives them (`components`: a workspace package's lock purl → (`id@version`, the purl at that
/// version)), every edge renamed with them; `toolchains`: what built it. Canonical JSON (keys sorted, no empty
/// fields), so identical graphs are one object. `manifests`: file name → the component's manifest resolved for an
/// isolated build (a crate's `Cargo.toml`); `workspace`: what its workspace root sets for it (a Cargo workspace's
/// `[patch]` and `[profile]`). Its `schemaVersion` isn't legacy Bit's (`2.0`): legacy skips it ("If
/// the schema version is not supported, then we just ignore the data") and never turns it into a pnpm lockfile.
pub fn version_graph(
    lock: &serde_json::Value,
    root: &str,
    components: &HashMap<String, (String, String)>,
    toolchains: &serde_json::Value,
    manifests: &serde_json::Map<String, serde_json::Value>,
    workspace: &serde_json::Map<String, serde_json::Value>,
) -> Option<Vec<u8>> {
    let all = lock["packages"].as_object()?;
    all.get(root)?;
    // the component's own node without its version (its Version says which): consecutive versions whose
    // dependencies didn't change share one graph object
    let own = root
        .rsplit_once('@')
        .map(|(p, _)| p.to_string())
        .unwrap_or_else(|| root.to_string());
    let rename = |id: &str| {
        if id == root {
            own.clone()
        } else {
            components
                .get(id)
                .map(|(_, p)| p.clone())
                .unwrap_or_else(|| id.to_string())
        }
    };
    let mut packages: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    let mut todo = vec![root.to_string()];
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(node) = all.get(&id) else { continue };
        let mut out = node.as_object().cloned().unwrap_or_default();
        out.remove("workspace");
        if let Some((component, _)) = components.get(&id) {
            // (its own: the component's id; another's: at its version)
            let c = if id == root {
                component
                    .rsplit_once('@')
                    .map(|(c, _)| c)
                    .unwrap_or(component)
            } else {
                component
            };
            out.insert("component".into(), serde_json::json!(c));
        }
        if let Some(deps) = out.get_mut("dependencies").and_then(|d| d.as_array_mut()) {
            for e in deps.iter_mut() {
                if let Some(dep) = e["id"].as_str().map(String::from) {
                    todo.push(dep.clone());
                    e["id"] = serde_json::json!(rename(&dep));
                }
            }
            sort_edges(deps);
        }
        packages.insert(rename(&id), serde_json::Value::Object(out));
    }
    let mut graph = serde_json::Map::new();
    graph.insert("schemaVersion".into(), serde_json::json!("bitx/1"));
    graph.insert("root".into(), serde_json::json!(rename(root)));
    if toolchains.as_object().is_some_and(|t| !t.is_empty()) {
        graph.insert("toolchains".into(), toolchains.clone());
    }
    graph.insert("packages".into(), serde_json::json!(packages));
    // the component's manifests as it builds outside the workspace (a crate's Cargo.toml with what it inherits
    // written in): what an isolated build - bitx sign - writes in place of the stored ones
    if !manifests.is_empty() {
        graph.insert(
            "manifests".into(),
            serde_json::Value::Object(manifests.clone()),
        );
    }
    if !workspace.is_empty() {
        graph.insert(
            "workspace".into(),
            serde_json::Value::Object(workspace.clone()),
        );
    }
    serde_json::to_vec(&canonical(serde_json::Value::Object(graph))).ok()
}

/// Dependency edges in one order: by the package they point to, then by their canonical form (an optional edge with
/// extras and a plain one to the same package).
pub(crate) fn sort_edges(edges: &mut [serde_json::Value]) {
    edges.sort_by_cached_key(|e| {
        (
            e["id"].as_str().unwrap_or_default().to_string(),
            canonical(e.clone()).to_string(),
        )
    });
}

/// `v` with every object's keys sorted (serde_json keeps insertion order here): one serialization per graph.
fn canonical(v: serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => {
            let sorted: std::collections::BTreeMap<String, serde_json::Value> =
                m.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.into_iter().map(canonical).collect())
        }
        other => other,
    }
}
