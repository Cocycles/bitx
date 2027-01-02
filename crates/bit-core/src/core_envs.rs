//! Core envs: the languages bitx builds with their own toolchain, each behind one interface (`CoreEnv`) - its
//! services as commands use them: install, compile, test, the isolated build, what it generates, a unit's kind and
//! its public API. Commands ask the registry (`for_dir`, `all`) instead of branching per language, so a language is
//! one module plus one line here. (The design: docs/env-api.md. npm packages aren't here: their envs build them.)
//!
//! Its manifest service too: which components it takes (discovery), their versions and the pins on them (tags),
//! how they refer to each other (the dependency graph) and their published names (release tags).

use std::path::Path;

use anyhow::Result;

use crate::api::ApiItem;
use crate::workspace::manifest::Discovered;
use crate::workspace::manifest_version::VersionWrite;
use crate::toolchain::{Installed, Toolchain};
use crate::units::KindInfo;
use crate::workspace::Workspace;

/// A component failed by a service: its rootDir and why.
pub type Failure = (String, String);

/// One isolated build's result, as `bitx build` lists it: the unit's name, whether it built, and how (`wheel`,
/// `jar`, `cargo build`).
pub struct Built {
    pub name: String,
    pub ok: bool,
    pub how: &'static str,
    pub secs: f64,
}

/// A workspace component a component's manifest depends on, and whether only optionally - for its tests and tooling
/// (dev dependencies, a test scope) or an extra: a cycle through such an edge is one the build tools allow.
pub struct Dep {
    pub to: Ref,
    pub dev: bool,
}

/// How a component's manifest refers to another workspace component.
pub enum Ref {
    /// by its directory (workspace-relative): a path dependency, a Gradle project path
    Dir(String),
    /// by a name the other one's core env lists in `names` (same env)
    Name(String),
}

/// What a component's manifest says about it: its description and keywords (Bit's doc `description` and `labels`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct About {
    pub description: Option<String>,
    pub keywords: Vec<String>,
}

impl About {
    /// A description on one line (a pom's spans several, indented), none when blank; the non-blank keywords.
    pub fn new(description: Option<&str>, keywords: Vec<String>) -> Self {
        let description = description.map(|d| d.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|d| !d.is_empty());
        About { description, keywords: keywords.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect() }
    }
}

/// A TOML array's strings.
pub fn toml_strings(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array()).into_iter().flatten().filter_map(|k| k.as_str().map(String::from)).collect()
}

/// A core env's test run: whether it passed, and the results of the components it reported on (by their directory,
/// as given), recorded in their builds for Bit's Tests tab.
#[derive(Debug, Default)]
pub struct TestRun {
    pub passed: bool,
    pub results: Vec<(String, crate::tests_result::TestsResult)>,
}

impl TestRun {
    /// A run that says only whether it passed (the repository's own test command): each component with no test files
    /// reported, its success the run's.
    fn unreported(passed: bool, components: &[(String, Vec<String>)], start: u64) -> Self {
        TestRun { passed, results: components.iter().map(|(d, _)| (d.clone(), crate::tests_result::TestsResult::new(Vec::new(), passed, Some(start)))).collect() }
    }
}

pub trait CoreEnv: Sync {
    /// The toolchain it is (its manifest, its name in reports).
    fn toolchain(&self) -> Toolchain;

    // ---- manifest -----------------------------------------------------------------------------------------------

    /// Whether discovery reads it before npm workspaces (a directory both declare is then its, not an npm package).
    fn discovers_before_npm(&self) -> bool {
        false
    }
    /// The directories (workspace-relative) the workspace's own manifests declare as its components: workspace
    /// members, and the root itself when it's one.
    fn declared(&self, root: &Path) -> anyhow::Result<Vec<String>>;
    /// The component at `dir` (workspace-relative), when its manifest declares one.
    fn component(&self, root: &Path, dir: &str) -> anyhow::Result<Option<Discovered>>;
    /// Whether the root's manifests declare a multi-component workspace (even an empty one).
    fn declares_workspace(&self, root: &Path) -> bool;
    /// The version the component at `dir` declares.
    fn read_version(&self, root: &Path, dir: &Path) -> Option<String>;
    /// A tag's edits: its components' new versions, and the pins other components have on them.
    fn write_versions(&self, w: VersionWrite) -> anyhow::Result<()>;
    /// The names other components' manifests refer to the component at `dir` by.
    fn names(&self, _root: &Path, _dir: &Path) -> Vec<String> {
        Vec::new()
    }
    /// The workspace components the component at `dir` (workspace-relative) refers to in its manifest.
    fn refs(&self, root: &Path, dir: &str) -> Vec<Dep>;
    /// The workspace's resolved packages from its language's own lock, in bit.lock's packages form, under its
    /// ecosystem's name (`pypi`, `crates`): what install mirrors into bit.lock. None without a lock.
    fn lock_graph(&self, _root: &Path) -> Option<(&'static str, serde_json::Value)> {
        None
    }
    /// Brings the lock at `root` up to the workspace's packages before a snap of the components at `dirs` reads it
    /// (best effort): nothing by default.
    fn refresh_lock(&self, _root: &Path, _dirs: &[std::path::PathBuf]) {}
    /// The directory whose lock resolves the component at `dir`: the workspace root, unless the language keeps one
    /// lock per project (independent Python projects, each with its own uv.lock).
    fn lock_root(&self, root: &Path, _dir: &Path) -> std::path::PathBuf {
        root.to_path_buf()
    }
    /// What builds its components here (for their dependency graphs): the toolchain's version and the declared
    /// requirement, e.g. `{ "python": { "used": "3.13.7", "requires": ">=3.11" } }`.
    fn toolchains(&self, _root: &Path, _dir: &Path) -> serde_json::Value {
        serde_json::json!({})
    }
    /// The name its lock (and so bit.lock's graph) knows the component in `dir` by: a Python project's normalized
    /// name, a crate's name.
    fn lock_name(&self, dir: &Path) -> Option<String> {
        self.names(dir, dir).into_iter().next().or_else(|| self.package_name(dir))
    }
    /// The name it's published under (release tags are named after it).
    fn package_name(&self, dir: &Path) -> Option<String>;
    /// What its version records as its package (the dependency-resolver data's `package`): the ecosystem, the name
    /// users install it by, and the registries its manifest names explicitly to publish to (none: Bit Cloud's, the
    /// owner's registry, serves it; bitx never publishes to a public one by default). `publish: false` when the
    /// manifest says it's never published.
    fn package(&self, root: &Path, dir: &Path) -> Option<serde_json::Value> {
        let _ = root;
        let name = self.package_name(dir)?;
        Some(serde_json::json!({ "ecosystem": self.toolchain().name(), "name": name }))
    }
    /// What the component at `dir` says about itself in its manifest (a description, keywords): its doc props on
    /// Bit Cloud when its docs file doesn't set them.
    fn about(&self, _root: &Path, _dir: &Path) -> About {
        About::default()
    }
    /// What the component at `dir` provides for import: a Python project's top-level packages and modules, a Java
    /// module's packages.
    fn provides(&self, _dir: &Path) -> Vec<String> {
        Vec::new()
    }
    /// What the component at `dir` imports, by file (relative to it): (file, the imported name).
    fn imports(&self, _dir: &Path) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Whether the component at `dir` depends on a published release of the workspace's own packages, so its imports
    /// of them aren't the workspace components' (an upgrade test on an old release).
    fn uses_published_workspace(&self, _dir: &Path) -> bool {
        false
    }
    /// Whether `import` (from `imports`) is something a component providing `provided` (from `provides`) provides.
    fn import_matches(&self, import: &str, provided: &str) -> bool {
        import == provided
    }

    /// Whether install installs the component at `dir` (workspace-relative) itself.
    fn installs(&self, _ws: &Workspace, _dir: &str) -> bool {
        true
    }
    /// Whether it installs when install only plans (or writes the lockfile).
    fn installs_when_planning(&self) -> bool {
        false
    }
    /// Install the components' dependencies exactly as their versions' graphs record them (`graphs`: bitx's
    /// schema), with `local` (workspace components here, editable) and `wheels` (workspace dependencies' built
    /// packages): `bitx sign`'s install. None: this env can't, its regular install runs.
    /// What a build of `graphs`' roots needs (`with_dev`: their dev dependencies too, for their tests), by package id;
    /// None: everything in them.
    fn needed_packages(&self, _graphs: &[serde_json::Value], _with_dev: bool) -> Option<std::collections::HashSet<String>> {
        None
    }
    fn install_from_graphs(&self, _ws: &Workspace, _graphs: &[serde_json::Value], _local: &[String], _wheels: &[std::path::PathBuf], _with_dev: bool) -> Option<Result<Installed>> {
        None
    }
    /// Install the components' dependencies (`dirs`: workspace-relative rootDirs).
    fn install(&self, ws: &Workspace, dirs: &[String], force: bool) -> Result<Installed>;
    /// The command an install failure is reported as (`cargo fetch`, `pip install`).
    fn install_command(&self) -> &'static str;
    /// The install's line in `bitx install`'s report.
    fn install_line(&self, components: usize, up_to_date: bool) -> String;

    /// Compile the components: the ones that failed, and why. `Err`: the toolchain couldn't run at all (every one
    /// failed with it).
    fn compile(&self, ws: &Workspace, dirs: &[String]) -> Result<Vec<Failure>>;
    /// The command compile reports it ran (`cargo build`, `mvn compile`).
    fn compile_label(&self, ws: &Workspace) -> &'static str;

    /// Its test files (globs relative to a component), None when bitx doesn't run its tests.
    fn test_patterns(&self) -> Option<&'static [&'static str]>;
    /// Of a component's test files (relative to its folder `dir`), the ones its own test runner runs (Python: none in
    /// a nested project's folder, only those under its configured `testpaths`), and the note on those it doesn't
    /// run that a developer would expect to (`component`: its name in it).
    fn select_tests(&self, _dir: &Path, files: Vec<String>, _component: &str) -> (Vec<String>, Option<String>) {
        (files, None)
    }
    /// A test file its patterns don't name, by its content (`abs`: the file): a Rust source with `#[test]`s.
    fn is_test_file(&self, _rel: &str, _abs: &Path) -> bool {
        false
    }
    /// Whether the component at `dir` turns its tests off for bitx (`test = false` in its manifest's Bit settings:
    /// tests that need a setup only the repository's own CI makes - bitx's e2e crate needs a built binary): built and
    /// versioned, its tests left to the repository.
    fn tests_off(&self, _dir: &Path) -> bool {
        false
    }

    /// How `bitx test` names its run (`pytest`, `mvn test`).
    fn test_label(&self, ws: &Workspace) -> String;
    /// Whether its tests can run, and why not.
    fn test_ready(&self, _ws: &Workspace) -> Result<()> {
        Ok(())
    }
    /// Run the components' tests (`specs`: per component, its test files relative to the workspace): whether they
    /// passed, and (`record`: a build, which records them) each component's results as its tool reported them.
    fn test(&self, ws: &Workspace, components: &[(String, Vec<String>)], record: bool) -> Result<TestRun>;

    /// The isolated builds of the components into `out` (as CI and Ripple build them; `dirs`: rootDir and unit
    /// name), each result handed to `done` as it finishes.
    fn build(&self, ws: &Workspace, dirs: &[(String, String)], out: &Path, done: &mut dyn FnMut(Built)) -> Result<()>;

    /// A directory (`depth` 1: at the component's root) it generates, never the component's files.
    fn generated_dir(&self, _name: &str, _depth: usize) -> bool {
        false
    }
    /// A file (relative to the component) it generates.
    fn generated_file(&self, _rel: &str) -> bool {
        false
    }

    /// The unit's kind (`library`, `app`, `service`), with `importers` workspace units depending on it.
    fn kind(&self, dir: &Path, rel: &str, importers: usize) -> KindInfo;

    /// Whether it reads the API of a component whose entry is `main_file` (a JavaScript package with a Cargo.toml,
    /// napi-rs's, is read as JavaScript).
    fn reads_api_of(&self, main_file: &str) -> bool;
    /// Whether its API reader is cheap enough for every `bitx status` (runs inside bitx, no process).
    fn api_in_status(&self) -> bool;
    /// The component's public API, read from its sources; what couldn't be read goes to `problems`.
    fn api(&self, dir: &Path, main_file: &str, problems: &mut Vec<(String, String)>) -> Vec<ApiItem>;
}

/// Every core env, in the order commands run them.
/// The env id a core env's components record: `cocycles.envs/python`, `cocycles.envs/java`, `cocycles.envs/rust`.
pub fn env_id(t: Toolchain) -> String {
    descriptor(t).id.to_string()
}

/// A core env's descriptor (its crate's: `crates/envs/<lang>`), the env component's id and version among it.
pub fn descriptor(t: Toolchain) -> &'static bitx_env::Descriptor {
    match t {
        Toolchain::Python => &bitx_env_python::DESCRIPTOR,
        Toolchain::Java => &bitx_env_java::DESCRIPTOR,
        Toolchain::Cargo => &bitx_env_rust::DESCRIPTOR,
    }
}

/// The core env a recorded env id names (`cocycles.envs/python`, with a version or not).
pub fn descriptor_of(id: &str) -> Option<&'static bitx_env::Descriptor> {
    let bare = id.split('@').next().unwrap_or(id);
    [Toolchain::Python, Toolchain::Java, Toolchain::Cargo].into_iter().map(descriptor).find(|d| d.id == bare)
}

/// The core env a recorded env id names, as the services it runs.
pub fn of_env(id: &str) -> Option<&'static dyn CoreEnv> {
    let bare = id.split('@').next().unwrap_or(id);
    [Toolchain::Python, Toolchain::Java, Toolchain::Cargo].into_iter().find(|t| descriptor(*t).id == bare).map(of)
}

/// The version of a core env this bitx ships (its crate's). `BITX_TEST_CORE_ENV_VERSION` stands in for it where a
/// component's env version is settled (crate::fs_version), so tests can play a bitx upgrade.
pub fn shipped_version(d: &bitx_env::Descriptor) -> String {
    std::env::var("BITX_TEST_CORE_ENV_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| d.version.to_string())
}

/// A core env asked for at a version this bitx doesn't ship (`cocycles.envs/python@0.9.0` configured): said once per
/// command - the components record the version it runs.
pub fn warn_unshipped_version(d: &bitx_env::Descriptor, requested: &str, shipped: &str) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(format!("{}@{requested}", d.id)) {
        crate::ui::console::get().line(&format!(" ⚠ {}@{requested} is configured, but this bitx runs {}@{shipped}: its components record {shipped}", d.id, d.id));
    }
}

/// When a version recorded one of bitx's core envs at a version later than this bitx has (`cocycles.envs/python@1.2.0`
/// built by a bitx whose Python env is 1.0.0): what to tell, as this bitx builds it with its own, older env.
pub fn newer_than_this_bitx(env: &str) -> Option<String> {
    let (id, ver) = env.split_once('@')?;
    let d = descriptor_of(id)?;
    let (want, have) = (crate::semver::Semver::parse(ver)?, crate::semver::Semver::parse(d.version)?);
    (want > have).then(|| format!("recorded with {env}, newer than this bitx's ({id}@{}): upgrade bitx to build it with the env it recorded", d.version))
}

/// Whether something besides the component's own config gives the component at `rel` (workspace-relative) its env:
/// its component.json, or a workspace variant aimed at it - what the implied core env must not override.
pub fn env_configured_elsewhere(root: &Path, ws_config: Option<&serde_json::Value>, id: &crate::models::ComponentId, rel: &str) -> bool {
    let component_json = std::fs::read_to_string(root.join(rel).join("component.json")).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let in_component_json = component_json.is_some_and(|c| c["extensions"].as_object().is_some_and(|e| e.keys().any(|k| k == crate::deps::core_aspects::ENVS_ASPECT || crate::deps::core_aspects::is_core_env(k.split('@').next().unwrap_or(k)) || k.contains('@'))));
    in_component_json || ws_config.is_some_and(|c| crate::workspace::variants::variant_sets_env(c, id, rel))
}

/// In manifest mode, a language component's env config (`config`: its bit.lock entry's) naming another env than its
/// own core env (`bitx env set` / `env replace` to Node): the env keys - the envs aspect and the env's entry - that a
/// tag keeps in bit.lock. The user's choice stays configured, as the manifest implies a versioned Python project or Java
/// module its core env otherwise; set back to its core env (or unset), nothing is kept and it's implied again. None
/// otherwise (a .bitmap workspace's version records the env, as legacy's).
pub fn chosen_env_config(ws: &Workspace, root_dir: &str, config: &serde_json::Value) -> Option<serde_json::Map<String, serde_json::Value>> {
    if !ws.is_manifest_mode() {
        return None;
    }
    let env = config.get(crate::deps::core_aspects::ENVS_ASPECT)?.get("env")?.as_str()?;
    let bare = env.split('@').next().unwrap_or(env);
    let own = for_dir(&ws.root, &ws.root.join(root_dir))?;
    if descriptor(own.toolchain()).id == bare {
        return None;
    }
    let mut out = serde_json::Map::new();
    for (k, v) in config.as_object()? {
        if k == crate::deps::core_aspects::ENVS_ASPECT || k.split('@').next() == Some(bare) {
            out.insert(k.clone(), v.clone());
        }
    }
    Some(out)
}

/// Whether `id` is one of the core envs' own components (`cocycles.envs/rust`, the contract `cocycles.envs/env`): no
/// implied core env for those - an env isn't its own env (Bit Cloud refuses a version that records itself as its env,
/// and the contract and the Rust env would be each other's) - they keep the env a crate had before core envs.
pub fn is_env_component(id: &crate::models::ComponentId) -> bool {
    crate::deps::core_aspects::is_bitx_env(&id.to_string())
}

/// The env config a core env's component gets when it has none configured: its env at the version this bitx has
/// (`cocycles.envs/python@1.0.0` and the envs aspect naming it) - only while it was never versioned (`new`). A
/// versioned one keeps the env and version it recorded (an old crate its Node env): upgrading bitx never changes how
/// a version builds, nor marks a component modified. `dir`: the component's, absolute. (The env's own entry carries
/// `__env`, as manifest discovery's implied envs do: left out when the component configures an env.)
pub fn implied_env_config(root: &Path, dir: &Path, new: bool) -> Vec<(String, serde_json::Value)> {
    if !new {
        return Vec::new();
    }
    let Some(t) = Toolchain::of(root, dir) else { return Vec::new() };
    let d = descriptor(t);
    vec![(d.id_at_version(), serde_json::json!({ "__env": true })), (crate::deps::core_aspects::ENVS_ASPECT.to_string(), serde_json::json!({ "env": d.id }))]
}

/// A version's `package` record: `{ ecosystem, name, registries?, publish? }` (registries only when the manifest
/// names some; `publish: false` only when it says never).
fn package_value(ecosystem: &str, name: &str, registries: Vec<serde_json::Value>, publish: bool) -> serde_json::Value {
    let mut v = serde_json::json!({ "ecosystem": ecosystem, "name": name });
    if !registries.is_empty() {
        v["registries"] = serde_json::Value::Array(registries);
    }
    if !publish {
        v["publish"] = serde_json::Value::Bool(false);
    }
    v
}

pub fn all() -> [&'static dyn CoreEnv; 3] {
    [&PYTHON, &JAVA, &CARGO]
}

/// The core env of a toolchain.
pub fn of(t: Toolchain) -> &'static dyn CoreEnv {
    match t {
        Toolchain::Python => &PYTHON,
        Toolchain::Java => &JAVA,
        Toolchain::Cargo => &CARGO,
    }
}

/// The core env that builds the component in `dir` of the workspace at `root` (None: an npm package, its env
/// builds it).
pub fn for_dir(root: &Path, dir: &Path) -> Option<&'static dyn CoreEnv> {
    Toolchain::of(root, dir).map(of)
}

fn plural(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn timed(f: impl FnOnce() -> Result<bool>) -> Result<(bool, f64)> {
    let t = std::time::Instant::now();
    Ok((f()?, t.elapsed().as_secs_f64()))
}

// ---- python ----------------------------------------------------------------------------------------------------

pub struct Python;
pub static PYTHON: Python = Python;

impl CoreEnv for Python {
    fn toolchain(&self) -> Toolchain {
        Toolchain::Python
    }
    fn declared(&self, root: &Path) -> Result<Vec<String>> {
        let mut out = Vec::new();
        // a uv workspace's members
        if let Some((members, exclude)) = crate::python::uv_workspace(root) {
            let exclude: Vec<String> = exclude.into_iter().map(|e| format!("!{e}")).collect();
            out.extend(crate::workspace::manifest::expand_dirs(root, &[members, exclude].concat())?);
        }
        // the root's own project (a single-project repo, or a uv workspace whose root is a project too) - not in a
        // repo whose root is an npm one: a pyproject.toml there is the JS repo's tooling
        if !root.join("package.json").is_file() {
            out.push(".".into());
        }
        // no uv workspace and no project at the root: a repository of independent projects (langchain's libs/*,
        // dagster's python_modules/*), each with its own lock - every project in it
        if crate::python::uv_workspace(root).is_none() && !crate::python::is_project(root) {
            out.extend(crate::python::independent_projects(root));
        }
        Ok(out)
    }
    fn component(&self, root: &Path, dir: &str) -> Result<Option<Discovered>> {
        crate::workspace::manifest::python_component(root, dir)
    }
    fn declares_workspace(&self, root: &Path) -> bool {
        crate::python::uv_workspace(root).is_some()
    }
    fn read_version(&self, _root: &Path, dir: &Path) -> Option<String> {
        // `[project] version`, else where a dynamic one lives (a file, git tags); a PEP 440 one in semver
        let v = crate::python::read_pyproject(dir)?;
        let version = crate::python::project_version(&v).or_else(|| crate::python::read_version_source(dir, &crate::python::version_source(dir, &v)?))?;
        Some(crate::pep440::to_semver(&version).unwrap_or(version))
    }
    fn write_versions(&self, w: VersionWrite) -> Result<()> {
        crate::workspace::manifest_version::python_write(w)
    }
    fn names(&self, _root: &Path, dir: &Path) -> Vec<String> {
        crate::python::read_pyproject(dir).as_ref().and_then(crate::python::project_name).map(|n| crate::python::normalize_name(&n)).into_iter().collect()
    }
    fn refs(&self, root: &Path, dir: &str) -> Vec<Dep> {
        // the requirements naming another workspace project (dependencies, optional ones, groups, Poetry's; all but
        // the dependencies are optional)
        // and what uv.lock says it requires (dependencies a build hook computes are declared nowhere else)
        let abs = root.join(dir);
        let mut reqs = crate::python::requirements(&abs);
        let own = crate::python::read_pyproject(&abs).as_ref().and_then(crate::python::project_name).map(|n| crate::python::normalize_name(&n));
        for (n, dev) in own.map(|o| crate::python::lock_requirements(&crate::python::lock_root(root, &abs), &o)).unwrap_or_default() {
            match reqs.iter_mut().find(|(r, _)| *r == n) {
                Some(r) => r.1 &= dev,
                None => reqs.push((n, dev)),
            }
        }
        reqs.into_iter().map(|(n, dev)| Dep { to: Ref::Name(n), dev }).collect()
    }
    fn package_name(&self, dir: &Path) -> Option<String> {
        crate::python::read_pyproject(dir).as_ref().and_then(crate::python::project_name)
    }
    fn about(&self, _root: &Path, dir: &Path) -> About {
        crate::python::read_pyproject(dir).map(|v| crate::python::project_about(&v)).unwrap_or_default()
    }
    fn package(&self, root: &Path, dir: &Path) -> Option<serde_json::Value> {
        // its PyPI name; the indexes it publishes to: uv's `[[tool.uv.index]]` entries with a `publish-url` (the
        // project's own, else the workspace root's)
        let v = crate::python::read_pyproject(dir)?;
        let name = crate::python::normalize_name(&crate::python::project_name(&v)?);
        let indexes = |v: &toml::Value| -> Vec<serde_json::Value> {
            v.get("tool").and_then(|t| t.get("uv")).and_then(|u| u.get("index")).and_then(|i| i.as_array()).into_iter().flatten()
                .filter_map(|i| {
                    let url = i.get("publish-url")?.as_str()?;
                    Some(serde_json::json!({ "name": i.get("name").and_then(|n| n.as_str()).unwrap_or_default(), "url": url }))
                })
                .collect()
        };
        let mut registries = indexes(&v);
        if registries.is_empty() {
            registries = crate::python::read_pyproject(root).map(|r| indexes(&r)).unwrap_or_default();
        }
        Some(package_value("pypi", &name, registries, true))
    }
    fn provides(&self, dir: &Path) -> Vec<String> {
        crate::python::top_level_modules(dir)
    }
    fn lock_graph(&self, root: &Path) -> Option<(&'static str, serde_json::Value)> {
        crate::python::lock_graph(root).map(|g| ("pypi", g))
    }
    fn lock_root(&self, root: &Path, dir: &Path) -> std::path::PathBuf {
        crate::python::lock_root(root, dir)
    }
    fn toolchains(&self, root: &Path, dir: &Path) -> serde_json::Value {
        let requires = crate::python::read_pyproject(dir).and_then(|v| v.get("project")?.get("requires-python")?.as_str().map(String::from));
        let mut t = serde_json::Map::new();
        if let Some(u) = crate::python::python_version(root) {
            t.insert("used".into(), serde_json::json!(u));
        }
        if let Some(r) = requires {
            t.insert("requires".into(), serde_json::json!(r));
        }
        if t.is_empty() { serde_json::json!({}) } else { serde_json::json!({ "python": t }) }
    }
    fn imports(&self, dir: &Path) -> Vec<(String, String)> {
        // (what each file requires: its module-level imports - optional ones, under TYPE_CHECKING, in a try or a
        // function, aren't dependencies its manifest must declare)
        source_files(dir, &["py"], &PYTHON).into_iter().flat_map(|(rel, src)| crate::python::required_modules(&src).into_iter().map(move |m| (rel.clone(), m))).collect()
    }
    fn install(&self, ws: &Workspace, dirs: &[String], force: bool) -> Result<Installed> {
        crate::python::install(&ws.root, dirs, force)
    }
    fn needed_packages(&self, graphs: &[serde_json::Value], with_dev: bool) -> Option<std::collections::HashSet<String>> {
        crate::python::needed_packages(graphs, with_dev)
    }
    fn install_from_graphs(&self, ws: &Workspace, graphs: &[serde_json::Value], local: &[String], wheels: &[std::path::PathBuf], with_dev: bool) -> Option<Result<Installed>> {
        // (each local project's version: one computed from git is handed to its build backend)
        let bitmap = ws.bitmap().ok();
        let versions: std::collections::HashMap<String, String> = local
            .iter()
            .filter_map(|d| {
                let v = bitmap.as_ref()?.entries.iter().find(|e| e.root_dir() == d.as_str())?.version().to_string();
                crate::semver::Semver::parse(&v).map(|_| (d.clone(), v))
            })
            .collect();
        Some(crate::python::install_from_graphs(&ws.root, graphs, local, wheels, &versions, with_dev))
    }
    fn install_command(&self) -> &'static str {
        "pip install"
    }
    fn install_line(&self, n: usize, up_to_date: bool) -> String {
        format!("Python {} {}", plural(n, "project"), if up_to_date { "up to date in .venv" } else { "installed into .venv" })
    }
    fn compile(&self, ws: &Workspace, dirs: &[String]) -> Result<Vec<Failure>> {
        let failed = crate::python::compile(&ws.root, dirs, &ws.scope_path.join("tmp").join("pycache"))?;
        Ok(failed.into_iter().map(|d| (d, "a file doesn't compile (python -m compileall: see its output above)".to_string())).collect())
    }
    fn compile_label(&self, _ws: &Workspace) -> &'static str {
        "python -m compileall"
    }
    fn test_patterns(&self) -> Option<&'static [&'static str]> {
        Some(crate::python::TEST_PATTERNS)
    }
    fn select_tests(&self, dir: &Path, files: Vec<String>, component: &str) -> (Vec<String>, Option<String>) {
        let (files, skipped) = crate::tests_result::pytest_collects(dir, files);
        (files, crate::tests_result::nested_tests_note(component, &skipped))
    }
    fn tests_off(&self, dir: &Path) -> bool {
        crate::python::read_pyproject(dir).and_then(|v| v.get("tool")?.get("bit")?.get("test")?.as_bool()) == Some(false)
    }
    fn test_label(&self, _ws: &Workspace) -> String {
        "pytest".into()
    }
    fn test_ready(&self, ws: &Workspace) -> Result<()> {
        crate::python::pytest(&ws.root).map(|_| ())
    }
    fn test(&self, ws: &Workspace, components: &[(String, Vec<String>)], record: bool) -> Result<TestRun> {
        // (the repository's own test command, when its root pyproject.toml declares one)
        let start = bitx_time::now();
        if let Some(cmd) = repo_test_command(&ws.root, crate::toolchain::Toolchain::Python).filter(|_| all_selected(ws, crate::toolchain::Toolchain::Python, components)) {
            return run_repo_command(&ws.root, &cmd).map(|ok| TestRun::unreported(ok, components, start));
        }
        let python = crate::python::pytest(&ws.root)?;
        // each project's tests from its own folder, as its own `pytest` runs them: what its code and tests read
        // relative to the working directory (a settings file `../.env`, fixtures) is found
        // (a build's run: pytest's JUnit report too, the project's results - written where its pytest options say,
        // relative to its folder, else in the scope's tmp: this run's own file, there while pytest names it)
        let mut codes = Vec::new();
        let mut reported: Vec<(String, Option<i32>, Vec<crate::tests_result::TestsFile>)> = Vec::new();
        let mut unplaced: Vec<String> = Vec::new();
        for (dir, specs) in components {
            let prefix = format!("{}/", dir.trim_end_matches('/'));
            let specs: Vec<String> = specs.iter().map(|s| s.strip_prefix(prefix.as_str()).unwrap_or(s).to_string()).collect();
            let cwd = ws.root.join(dir);
            let mut cmd = std::process::Command::new(&python);
            cmd.args(["-m", "pytest"]).args(&specs).env("PYTHONPYCACHEPREFIX", ws.scope_path.join("tmp").join("pycache")).current_dir(&cwd);
            let config = record.then(|| crate::tests_result::pytest_config(&cwd, &specs));
            let ours = ws.scope_path.join("tmp").join("tests").join(format!("pytest-junit-{}-{}.xml", std::process::id(), &uuid::Uuid::new_v4().simple().to_string()[..8]));
            let read_from = match config.as_ref().map(|c| crate::tests_result::pytest_report(c, &cwd, ours.clone())) {
                Some(crate::tests_result::PytestReport::Ours(p)) => {
                    if let Some(parent) = p.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    cmd.arg(format!("--junitxml={}", p.display()));
                    Some(p)
                }
                Some(crate::tests_result::PytestReport::Theirs(p)) => Some(p),
                Some(crate::tests_result::PytestReport::Off) | None => None,
            };
            let since = std::time::SystemTime::now();
            let status = crate::test_runner::exec(&mut cmd)?;
            codes.push(status.code());
            // (theirs only as this run wrote it)
            let xml = read_from.filter(|p| crate::tests_result::written_since(p, since)).and_then(|p| std::fs::read_to_string(p).ok());
            let _ = std::fs::remove_file(&ours);
            if let (Some(xml), Some(config)) = (xml, config) {
                let split = crate::tests_result::pytest_results(&xml, &cwd, &config.rootdir, &[(".".to_string(), specs.clone())]);
                unplaced.extend(split.unplaced);
                reported.push((dir.clone(), status.code(), split.components.into_iter().flat_map(|(_, f)| f).collect()));
            }
        }
        if !unplaced.is_empty() {
            eprintln!("warning: {} pytest result(s) aren't recorded - no component's test file collected them: {}", unplaced.len(), unplaced.iter().take(5).cloned().collect::<Vec<_>>().join(", "));
        }
        let passed = pytest_runs_passed(&codes);
        // (a project whose files collected no test passes as the whole run does)
        let results = reported.into_iter().map(|(d, code, files)| (d, crate::tests_result::TestsResult::new(files, code == Some(0) || (code == Some(5) && passed), Some(start)))).collect();
        Ok(TestRun { passed, results })
    }
    fn build(&self, ws: &Workspace, dirs: &[(String, String)], out: &Path, done: &mut dyn FnMut(Built)) -> Result<()> {
        for (dir, name) in dirs {
            // (a virtual project - a uv workspace's root, `package = false` - has nothing to package, as a Java build's
            // root has no jar: building one would package whatever its folder holds, the members and node_modules)
            if crate::python::is_virtual(&ws.root.join(dir)) {
                continue;
            }
            // (the component's version: a backend computing it from git gets it from bitx)
            let entry = ws.bitmap().ok().and_then(|b| b.entries.iter().find(|e| e.root_dir() == dir.as_str()).cloned());
            let version = entry.as_ref().map(|e| e.version().to_string()).filter(|v| crate::semver::Semver::parse(v).is_some());
            // (the workspace components it depends on, at the versions its version recorded: the wheel requires those)
            let pins = entry.as_ref().filter(|_| version.is_some()).map(|e| recorded_component_pins(ws, e)).unwrap_or_default();
            let (ok, secs) = timed(|| crate::python::wheel(&ws.root, dir, &out.join(name), version.as_deref(), &pins))?;
            done(Built { name: name.clone(), ok, how: "wheel", secs });
        }
        Ok(())
    }
    fn generated_dir(&self, name: &str, _depth: usize) -> bool {
        crate::python::generated_dir(name)
    }
    fn generated_file(&self, rel: &str) -> bool {
        crate::python::generated_file(rel)
    }
    fn kind(&self, dir: &Path, rel: &str, importers: usize) -> KindInfo {
        let v = crate::python::read_pyproject(dir).unwrap_or(toml::Value::Table(Default::default()));
        // a package, or a module that isn't a script's entry
        let main = crate::python::main_file(dir, &v);
        let script = ["main.py", "app.py", "__main__.py"].iter().any(|s| main.rsplit('/').next() == Some(*s));
        let importable = main.ends_with("__init__.py") || (dir.join(&main).is_file() && !script);
        crate::units::python_kind(&v, rel, importers, importable)
    }
    fn reads_api_of(&self, main_file: &str) -> bool {
        main_file.ends_with(".py")
    }
    fn api_in_status(&self) -> bool {
        // (a Python process per project)
        false
    }
    fn api(&self, dir: &Path, main_file: &str, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
        // (a project without Python code of its own - a uv workspace's virtual root, its entry its pyproject.toml - has
        // no API: its manifest isn't Python source)
        if !main_file.ends_with(".py") {
            return Vec::new();
        }
        crate::api_python::project_api(dir, main_file, problems)
    }
}

/// Whether the projects' pytest runs (their exit codes) passed, as one run of all of them would have: a project whose
/// files collected no test (pytest's 5 - fixture-only `test_*.py` files, an `addopts` marker deselecting them all)
/// passes when another project's tests ran; every run collecting none is pytest's own failure.
fn pytest_runs_passed(codes: &[Option<i32>]) -> bool {
    const NO_TESTS: i32 = 5;
    let all_empty = !codes.is_empty() && codes.iter().all(|c| *c == Some(NO_TESTS));
    !all_empty && codes.iter().all(|c| matches!(c, Some(0) | Some(NO_TESTS)))
}

// ---- java ------------------------------------------------------------------------------------------------------

pub struct Java;
pub static JAVA: Java = Java;

fn gradle(ws: &Workspace) -> bool {
    crate::java::root_tool(&ws.root) == Some(crate::java::BuildTool::Gradle)
}

impl CoreEnv for Java {
    fn toolchain(&self) -> Toolchain {
        Toolchain::Java
    }
    fn declared(&self, root: &Path) -> Result<Vec<String>> {
        // the build's modules (Maven <modules>, Gradle includes), else the root's own module - not in a repo whose
        // root is an npm or Python one
        Ok(match crate::java::declared_modules(root) {
            Some(modules) => modules,
            None if !root.join("package.json").is_file() && !crate::python::is_project(root) => vec![".".into()],
            None => Vec::new(),
        })
    }
    fn component(&self, root: &Path, dir: &str) -> Result<Option<Discovered>> {
        crate::workspace::manifest::java_component(root, dir)
    }
    fn declares_workspace(&self, root: &Path) -> bool {
        crate::java::declared_modules(root).is_some()
    }
    fn read_version(&self, root: &Path, dir: &Path) -> Option<String> {
        crate::java::module_version(root, dir)
    }
    fn write_versions(&self, w: VersionWrite) -> Result<()> {
        crate::workspace::manifest_version::java_write(w)
    }
    fn names(&self, _root: &Path, dir: &Path) -> Vec<String> {
        crate::java::read_pom(dir).and_then(|p| p.artifact_id).into_iter().collect()
    }
    fn refs(&self, root: &Path, dir: &str) -> Vec<Dep> {
        match crate::java::read_pom(&root.join(dir)) {
            // a <dependency> on another module's artifactId
            Some(pom) => pom.depends_on.into_iter().map(|(a, dev)| Dep { to: Ref::Name(a), dev }).collect(),
            // project(":libs:money"), projects.libs.money
            None => crate::java::gradle_project_refs(&root.join(dir)).into_iter().map(|(d, dev)| Dep { to: Ref::Dir(d), dev }).collect(),
        }
    }
    fn package_name(&self, dir: &Path) -> Option<String> {
        crate::java::read_pom(dir).and_then(|p| p.artifact_id)
    }
    fn about(&self, _root: &Path, dir: &Path) -> About {
        crate::java::module_about(dir)
    }
    fn package(&self, root: &Path, dir: &Path) -> Option<serde_json::Value> {
        // `groupId:artifactId`; the repositories it deploys to: the pom's `distributionManagement` (its own, else its
        // parents' up the repository), Gradle's `publishing { repositories { maven { url … } } }`
        let (group, artifact) = match crate::java::read_pom(dir) {
            Some(p) => (p.group_id.unwrap_or_default(), p.artifact_id?),
            None => (crate::java::gradle_group_of(root, dir).unwrap_or_default(), crate::java::package_name_of(root, dir)?),
        };
        let name = if group.is_empty() { artifact } else { format!("{group}:{artifact}") };
        Some(package_value("maven", &name, crate::java::deploy_repositories(root, dir), true))
    }
    fn provides(&self, dir: &Path) -> Vec<String> {
        // its packages, and its classes (`com.acme.money.Money` from Money.java / Money.kt): a package split across
        // modules (Maven's, Jenkins') is resolved by class
        let mut out: Vec<String> = crate::java::main_source_dirs(dir)
            .into_iter()
            .flat_map(|d| source_files(&d, &["java", "kt"], &JAVA))
            .filter_map(|(rel, src)| {
                let pkg = crate::java::declared_package(&src)?;
                let stem = rel.rsplit('/').next()?.rsplit_once('.')?.0.to_string();
                Some([format!("{pkg}.{stem}"), pkg])
            })
            .flatten()
            .collect();
        out.sort();
        out.dedup();
        out
    }
    fn uses_published_workspace(&self, dir: &Path) -> bool {
        crate::java::read_pom(dir).is_none() && crate::java::uses_own_published_artifact(dir)
    }
    fn imports(&self, dir: &Path) -> Vec<(String, String)> {
        source_files(dir, &["java", "kt"], &JAVA).into_iter().flat_map(|(rel, src)| crate::java::imported_names(&src).into_iter().map(move |m| (rel.clone(), m))).collect()
    }
    fn import_matches(&self, import: &str, provided: &str) -> bool {
        let class = |n: &str| n.rsplit('.').next().is_some_and(|l| l.chars().next().is_some_and(char::is_uppercase));
        if class(provided) {
            // a class: itself, its nested classes and static members (`com.acme.money.Money.Currency`)
            return import == provided || import.strip_prefix(provided).is_some_and(|r| r.starts_with('.'));
        }
        // a package: `com.acme.money.*` and Kotlin's top-level `com.acme.money.format` - a class import
        // (`com.acme.money.Money`) only ever matches the class, so a class no module has (generated, or another
        // module's in a split package) isn't pinned on one that happens to share the package
        import.strip_prefix(provided).and_then(|rest| rest.strip_prefix('.')).is_some_and(|rest| rest == "*" || (!rest.contains('.') && !class(rest)))
    }
    fn installs(&self, ws: &Workspace, dir: &str) -> bool {
        // (a module builds through its build: the root's, or the one above it in a folder)
        crate::java::build_root(&ws.root, &ws.root.join(dir)).is_some()
    }
    fn install(&self, ws: &Workspace, dirs: &[String], force: bool) -> Result<Installed> {
        let mut result = Installed::UpToDate;
        for (i, (root, rels, _)) in crate::java::by_build_root(&ws.root, dirs).into_iter().enumerate() {
            let stamp = ws.scope_path.join("tmp").join(if i == 0 { "java-install".to_string() } else { format!("java-install-{i}") });
            match crate::java::install(&root, &rels, &stamp, force)? {
                Installed::Failed => result = Installed::Failed,
                Installed::Done if !matches!(result, Installed::Failed) => result = Installed::Done,
                _ => {}
            }
        }
        Ok(result)
    }
    fn install_command(&self) -> &'static str {
        "the build tool"
    }
    fn install_line(&self, n: usize, up_to_date: bool) -> String {
        format!("dependencies of {} (Java) {}", plural(n, "module"), if up_to_date { "up to date" } else { "fetched" })
    }
    fn compile(&self, ws: &Workspace, dirs: &[String]) -> Result<Vec<Failure>> {
        let mut failed = Vec::new();
        for (root, rels, origs) in crate::java::by_build_root(&ws.root, dirs) {
            for f in crate::java::compile(&root, &rels)? {
                let orig = rels.iter().position(|r| *r == f).map(|i| origs[i].clone()).unwrap_or(f);
                failed.push((orig, "doesn't compile (the build tool's output above)".to_string()));
            }
        }
        Ok(failed)
    }
    fn compile_label(&self, ws: &Workspace) -> &'static str {
        if gradle(ws) { "gradle classes" } else { "mvn compile" }
    }
    fn test_patterns(&self) -> Option<&'static [&'static str]> {
        Some(crate::java::TEST_PATTERNS)
    }
    fn tests_off(&self, dir: &Path) -> bool {
        crate::java::bit_setting(dir, "test").as_deref() == Some("false")
    }
    fn test_label(&self, ws: &Workspace) -> String {
        if gradle(ws) { "gradle test" } else { "mvn test" }.into()
    }
    fn test(&self, ws: &Workspace, components: &[(String, Vec<String>)], record: bool) -> Result<TestRun> {
        let start = bitx_time::now();
        let dirs: Vec<String> = components.iter().map(|(d, _)| d.clone()).collect();
        // a build's run: each module's JUnit reports read after it (its build tool's: Surefire's, cleared first - it
        // never removes one - or Gradle's, which it replaces itself)
        let gradle_module = |d: &String| {
            let abs = ws.root.join(d);
            let root = crate::java::build_root(&ws.root, &abs).unwrap_or_else(|| ws.root.clone());
            crate::java::root_tool(&root) == Some(crate::java::BuildTool::Gradle)
        };
        if record {
            for d in dirs.iter().filter(|d| !gradle_module(d)) {
                crate::tests_result::clear_surefire_reports(&ws.root.join(d));
            }
        }
        let since = std::time::SystemTime::now();
        let mut ok = true;
        // (each build root's run: whether it passed)
        let mut passed: Vec<(std::path::PathBuf, bool)> = Vec::new();
        for (root, rels, _) in crate::java::by_build_root(&ws.root, &dirs) {
            let p = crate::java::test(&root, &rels)?;
            ok &= p;
            passed.push((root, p));
        }
        let passed_of = |d: &String| {
            let abs = ws.root.join(d);
            let root = crate::java::build_root(&ws.root, &abs).unwrap_or_else(|| ws.root.clone());
            passed.iter().find(|(r, _)| *r == root).map(|(_, p)| *p).unwrap_or(ok)
        };
        let results = if !record {
            Vec::new()
        } else {
            dirs.iter()
                .map(|d| {
                    let p = passed_of(d);
                    (d.clone(), crate::tests_result::TestsResult::new(crate::tests_result::jvm_results(&ws.root.join(d), gradle_module(d), since, p), p, Some(start)))
                })
                .collect()
        };
        Ok(TestRun { passed: ok, results })
    }
    fn build(&self, ws: &Workspace, dirs: &[(String, String)], out: &Path, done: &mut dyn FnMut(Built)) -> Result<()> {
        // (the components' versions: a module's jar carries its own - the poms rewritten in one copy per build where
        // they differ, removed after)
        let entries: Vec<(std::path::PathBuf, String)> = ws.bitmap().map(|b| b.entries.iter().map(|e| (ws.root.join(e.root_dir()), e.version().to_string())).collect()).unwrap_or_default();
        let mut copies: Vec<(std::path::PathBuf, Option<crate::java::VersionedBuild>)> = Vec::new();
        for (dir, name) in dirs {
            let abs = ws.root.join(dir);
            let root = crate::java::build_root(&ws.root, &abs).unwrap_or_else(|| ws.root.clone());
            let rel = abs.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| dir.clone());
            let rel = if rel.is_empty() { ".".to_string() } else { rel };
            if !copies.iter().any(|(r, _)| *r == root) {
                let versions: Vec<(String, String)> = entries
                    .iter()
                    .filter_map(|(d, v)| {
                        let r = d.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
                        Some((if r.is_empty() { ".".to_string() } else { r }, v.clone()))
                    })
                    .collect();
                let scratch = ws.root.join(".bitx-core-build").join(format!("java-tree-{}", copies.len()));
                copies.push((root.clone(), crate::java::VersionedBuild::of(&root, &versions, &scratch)?));
            }
            let built_in = copies.iter().find(|(r, _)| *r == root).and_then(|(_, c)| c.as_ref().map(|c| c.dir.clone())).unwrap_or_else(|| root.clone());
            let (ok, secs) = timed(|| crate::java::jar(&built_in, &rel, &out.join(name)))?;            done(Built { name: name.clone(), ok, how: "jar", secs });
        }
        Ok(())
    }
    fn generated_dir(&self, name: &str, depth: usize) -> bool {
        // (only at the module's root: a package named build under its sources is its own)
        depth == 1 && crate::java::generated_dir(name)
    }
    fn kind(&self, dir: &Path, rel: &str, importers: usize) -> KindInfo {
        crate::units::java_kind(dir, rel, importers)
    }
    fn reads_api_of(&self, main_file: &str) -> bool {
        main_file.ends_with(".java") || main_file.ends_with(".kt") || main_file == crate::java::POM || main_file.starts_with("build.gradle")
    }
    fn api_in_status(&self) -> bool {
        true
    }
    fn api(&self, dir: &Path, _main_file: &str, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
        // its Java sources' public types, and its Kotlin sources' declarations
        let mut items = crate::api_java::module_api(dir, problems);
        items.extend(crate::api_kotlin::module_api(dir, problems));
        items
    }
}

// ---- cargo -----------------------------------------------------------------------------------------------------

pub struct Cargo;
pub static CARGO: Cargo = Cargo;

impl CoreEnv for Cargo {
    fn toolchain(&self) -> Toolchain {
        Toolchain::Cargo
    }
    fn discovers_before_npm(&self) -> bool {
        true
    }
    fn declared(&self, root: &Path) -> Result<Vec<String>> {
        use anyhow::Context;
        let Ok(src) = std::fs::read_to_string(root.join("Cargo.toml")) else { return Ok(Vec::new()) };
        let v: toml::Value = toml::from_str(&src).context("parsing Cargo.toml")?;
        let list = |k: &str| -> Vec<String> { v.get("workspace").and_then(|w| w.get(k)).and_then(|l| l.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
        let exclude = list("exclude");
        let mut out: Vec<String> = crate::workspace::manifest::expand_dirs(root, &list("members"))?.into_iter().filter(|d| !exclude.contains(d)).collect();
        // crates the root's `[patch]` points at in the repository (a vendored crate: `layout-rs = { path =
        // "vendor/layout-rs" }`): built with as much as the members are
        for (_, reg) in v.get("patch").and_then(|p| p.as_table()).into_iter().flatten() {
            for (_, spec) in reg.as_table().into_iter().flatten() {
                let Some(p) = spec.get("path").and_then(|p| p.as_str()) else { continue };
                let dir = normalize(p);
                if !dir.is_empty() && !dir.starts_with("..") && crate::cargo::is_package(&root.join(&dir)) && !out.contains(&dir) {
                    out.push(dir);
                }
            }
        }
        // the root's own crate (a single-crate repo, or a workspace whose root is a crate too)
        if v.get("package").is_some() {
            out.push(".".into());
        }
        Ok(out)
    }
    fn component(&self, root: &Path, dir: &str) -> Result<Option<Discovered>> {
        // (a member with a package.json is an npm package with native code, napi-rs's: npm's to discover)
        if dir != "." && root.join(dir).join("package.json").is_file() {
            return Ok(None);
        }
        crate::workspace::manifest::cargo_component(root, dir)
    }
    fn declares_workspace(&self, root: &Path) -> bool {
        std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()).is_some_and(|v| v.get("workspace").is_some())
    }
    fn read_version(&self, root: &Path, dir: &Path) -> Option<String> {
        crate::workspace::manifest_version::cargo_read(root, dir)
    }
    fn write_versions(&self, w: VersionWrite) -> Result<()> {
        crate::workspace::manifest_version::cargo_write(w)
    }
    fn refs(&self, root: &Path, dir: &str) -> Vec<Dep> {
        let Some(v) = std::fs::read_to_string(root.join(dir).join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()) else { return Vec::new() };
        let workspace: Option<toml::Value> = std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|s| toml::from_str(&s).ok());
        cargo_refs(&v, workspace.as_ref(), dir)
    }
    fn package_name(&self, dir: &Path) -> Option<String> {
        crate::cargo::crate_name(dir)
    }
    fn about(&self, root: &Path, dir: &Path) -> About {
        crate::cargo::crate_about(root, dir)
    }
    fn package(&self, root: &Path, dir: &Path) -> Option<serde_json::Value> {
        // its crate name; `publish = ["acme"]` the registries it publishes to (their index from the workspace's
        // .cargo/config.toml), `publish = false` never published
        let src = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
        let m: toml::Table = toml::from_str(&src).ok()?;
        let pkg = m.get("package")?;
        let name = pkg.get("name")?.as_str()?.to_string();
        let config: Option<toml::Table> = std::fs::read_to_string(root.join(".cargo/config.toml")).ok().and_then(|s| toml::from_str(&s).ok());
        let (registries, publish) = match pkg.get("publish") {
            Some(toml::Value::Boolean(false)) => (Vec::new(), false),
            Some(toml::Value::Array(regs)) => (
                regs.iter()
                    .filter_map(|r| r.as_str())
                    .map(|r| {
                        let url = config.as_ref().and_then(|c| c.get("registries")?.get(r)?.get("index")?.as_str().map(String::from));
                        serde_json::json!({ "name": r, "url": url })
                    })
                    .collect(),
                true,
            ),
            _ => (Vec::new(), true),
        };
        Some(package_value("cargo", &name, registries, publish))
    }
    fn lock_graph(&self, root: &Path) -> Option<(&'static str, serde_json::Value)> {
        crate::cargo::lock_graph(root).map(|g| ("crates", g))
    }
    fn refresh_lock(&self, root: &Path, dirs: &[std::path::PathBuf]) {
        // (a crate never built yet isn't in the lock: its version would record no graph, which sign builds from)
        let snapped: Vec<String> = dirs.iter().filter_map(|d| crate::cargo::crate_name(d)).collect();
        crate::cargo::ensure_lock_covers_workspace(root, &snapped);
    }
    fn toolchains(&self, root: &Path, dir: &Path) -> serde_json::Value {
        let manifest: Option<toml::Value> = std::fs::read_to_string(dir.join("Cargo.toml")).ok().and_then(|s| toml::from_str(&s).ok());
        let requires = manifest.as_ref().and_then(|m| m.get("package")?.get("rust-version")?.as_str().map(String::from));
        let mut t = serde_json::Map::new();
        if let Some(u) = crate::cargo::rustc_version(root) {
            t.insert("used".into(), serde_json::json!(u));
        }
        if let Some(r) = requires {
            t.insert("requires".into(), serde_json::json!(r));
        }
        if t.is_empty() { serde_json::json!({}) } else { serde_json::json!({ "rust": t }) }
    }
    fn installs(&self, _ws: &Workspace, dir: &str) -> bool {
        // (the root's Cargo.toml is the workspace's: the root crate is fetched with its members)
        dir != "."
    }
    fn installs_when_planning(&self) -> bool {
        true
    }
    fn install(&self, ws: &Workspace, _dirs: &[String], _force: bool) -> Result<Installed> {
        // (one `cargo fetch` for the whole Cargo workspace)
        Ok(if crate::cargo::run(&ws.root, &["fetch".to_string()])? { Installed::Done } else { Installed::Failed })
    }
    fn install_command(&self) -> &'static str {
        "cargo fetch"
    }
    fn install_line(&self, n: usize, _up_to_date: bool) -> String {
        format!("cargo fetch for {}", plural(n, "crate"))
    }
    fn compile(&self, ws: &Workspace, dirs: &[String]) -> Result<Vec<Failure>> {
        // one `cargo build` of every crate: a failure fails them all (cargo's output says which)
        let mut args = vec!["build".to_string()];
        for n in dirs.iter().filter_map(|d| crate::cargo::crate_name(&ws.root.join(d))) {
            args.push("-p".into());
            args.push(n);
        }
        let ok = crate::cargo::run(&ws.root, &args)?;
        Ok(if ok { Vec::new() } else { dirs.iter().map(|d| (d.clone(), "cargo build failed (see its output above)".to_string())).collect() })
    }
    fn compile_label(&self, _ws: &Workspace) -> &'static str {
        "cargo build"
    }
    fn test_patterns(&self) -> Option<&'static [&'static str]> {
        // integration tests; unit tests live in the sources (`is_test_file`)
        Some(bitx_env_rust::TEST_PATTERNS)
    }
    fn tests_off(&self, dir: &Path) -> bool {
        std::fs::read_to_string(dir.join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()).and_then(|v| v.get("package")?.get("metadata")?.get("bit")?.get("test")?.as_bool()) == Some(false)
    }
    fn is_test_file(&self, rel: &str, abs: &Path) -> bool {
        rel.starts_with("src/") && rel.ends_with(".rs") && std::fs::read_to_string(abs).is_ok_and(|s| s.contains("#[test]") || s.contains("::test]"))
    }
    fn test_label(&self, _ws: &Workspace) -> String {
        "cargo test".into()
    }
    fn test_ready(&self, _ws: &Workspace) -> Result<()> {
        crate::tools::require(crate::tools::Tool::Cargo, "building and testing crates").map(|_| ())
    }
    fn test(&self, ws: &Workspace, components: &[(String, Vec<String>)], _record: bool) -> Result<TestRun> {
        let start = bitx_time::now();
        // (the repository's own test command, when its root Cargo.toml declares one: run as its CI runs it)
        if let Some(cmd) = repo_test_command(&ws.root, crate::toolchain::Toolchain::Cargo).filter(|_| all_selected(ws, crate::toolchain::Toolchain::Cargo, components)) {
            return run_repo_command(&ws.root, &cmd).map(|ok| TestRun::unreported(ok, components, start));
        }
        // one `cargo test` of the crates, in the Cargo workspace
        let mut cmd = std::process::Command::new("cargo");
        cmd.arg("test").current_dir(&ws.root);
        for name in components.iter().filter_map(|(d, _)| crate::cargo::crate_name(&ws.root.join(d))) {
            cmd.arg("-p").arg(name);
        }
        // (streamed as cargo prints it: `bitx test` records no results - a build's run does, crate by crate)
        Ok(TestRun { passed: crate::test_runner::exec(&mut cmd)?.success(), results: Vec::new() })
    }
    fn build(&self, ws: &Workspace, dirs: &[(String, String)], out: &Path, done: &mut dyn FnMut(Built)) -> Result<()> {
        // the crates laid out together in one isolated workspace (as sign lays them out from their versions), each
        // compiled once, into the repository's own target directory (what's compiled there already is reused); then
        // each packaged - its `.crate` in `out` - unless no registry would take it (a git dependency with no version)
        let only_dirs: Vec<String> = dirs.iter().map(|(d, _)| d.clone()).collect();
        let laid = crate::cargo::lay_out_from_tree(&ws.root, &only_dirs, &out.join(".cargo-workspace"))?;
        let target = crate::cargo::target_dir(&ws.root);
        let cargo = |args: &[&str]| -> Result<bool> {
            let status = std::process::Command::new("cargo").args(args).current_dir(&laid.dir).env("CARGO_TARGET_DIR", &target).stdout(std::process::Stdio::inherit()).status()?;
            Ok(status.success())
        };
        // one build of the whole laid-out workspace (the repository's feature set: its compiled dependencies reused);
        // only when it fails, each crate on its own, to say which
        let started = std::time::Instant::now();
        let all_ok = cargo(&["build", "--quiet", "--workspace"])?;
        let all_secs = started.elapsed().as_secs_f64();
        for (_, krate) in &laid.targets {
            let (ok, secs) = if all_ok { (true, all_secs) } else { timed(|| cargo(&["build", "--quiet", "-p", krate.as_str()]))? };
            let mut how = "cargo build";
            if ok && laid.unpackable(krate).is_none() {
                // (a crate that builds but doesn't package - a license-file or readme outside its folder - is built:
                // its .crate is what's missing, said so)
                let packaged = cargo(&["package", "--quiet", "--no-verify", "--allow-dirty", "--exclude-lockfile", "-p", krate.as_str()])?;
                // exactly this crate's package at this version - target/package is shared with the repository's own
                // packaging (other crates, earlier versions)
                let version = std::fs::read_to_string(laid.dir.join(krate).join("Cargo.toml"))
                    .ok()
                    .and_then(|s| s.parse::<toml::Table>().ok())
                    .and_then(|t| t.get("package")?.get("version")?.as_str().map(String::from));
                let file = version.map(|v| target.join("package").join(format!("{krate}-{v}.crate"))).filter(|f| f.is_file());
                match (packaged, file) {
                    (true, Some(f)) => {
                        let dest = out.join(krate);
                        std::fs::create_dir_all(&dest)?;
                        std::fs::copy(&f, dest.join(f.file_name().unwrap_or_default()))?;
                        how = "cargo build + package";
                    }
                    _ => how = "cargo build (not packaged: cargo package failed)",
                }
            }
            done(Built { name: krate.clone(), ok, how, secs });
        }
        Ok(())
    }
    fn kind(&self, dir: &Path, rel: &str, importers: usize) -> KindInfo {
        let toml: toml::Value = std::fs::read_to_string(dir.join("Cargo.toml")).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or(toml::Value::Table(Default::default()));
        let has = |f: &str| dir.join(f).is_file();
        crate::units::cargo_kind(&toml, rel, importers, has("src/lib.rs"), has("src/main.rs") || dir.join("src/bin").is_dir())
    }
    fn reads_api_of(&self, main_file: &str) -> bool {
        main_file.ends_with(".rs")
    }
    fn api_in_status(&self) -> bool {
        true
    }
    fn api(&self, dir: &Path, main_file: &str, problems: &mut Vec<(String, String)>) -> Vec<ApiItem> {
        crate::api_rust::crate_api(dir, main_file, problems)
    }
}

/// The workspace components a version's dependency graph says its component depends on directly, by package name
/// (normalized) → the version they're at: from the graph's root node's edges to component nodes.
fn recorded_component_pins(ws: &Workspace, e: &crate::workspace::BitMapEntry) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(repo) = crate::repo::Repository::open(&ws.scope_path) else { return out };
    let id = e.id();
    let Some(v) = crate::models::ModelComponent::load(&repo, &id).ok().flatten().and_then(|m| m.resolve(e.version())).and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten()) else { return out };
    let Some(g) = v.value["dependenciesGraphRef"].as_str().and_then(|g| repo.load(g).ok().flatten()).and_then(|o| o.json_value().ok()) else { return out };
    let Some(root) = g["root"].as_str() else { return out };
    for edge in g["packages"][root]["dependencies"].as_array().into_iter().flatten() {
        let Some(dep) = edge["id"].as_str() else { continue };
        if g["packages"][dep]["component"].is_null() {
            continue;
        }
        if let Some((name, version)) = dep.strip_prefix("pkg:pypi/").and_then(|r| r.rsplit_once('@')) {
            if crate::semver::Semver::parse(version).is_some() {
                out.insert(crate::python::normalize_name(name), version.to_string());
            }
        }
    }
    out
}

/// The command the repository runs its `t` tests with, when its root manifest says (`[workspace.metadata.bit]
/// test = "..."` in Cargo.toml, `[tool.bit] test = "..."` in pyproject.toml): bitx runs that, as the repository's CI
/// does, instead of its own run per component.
pub fn repo_test_command(root: &Path, t: crate::toolchain::Toolchain) -> Option<String> {
    let read = |file: &str, path: &[&str]| -> Option<String> {
        let mut v: toml::Value = toml::from_str(&std::fs::read_to_string(root.join(file)).ok()?).ok()?;
        for k in path {
            v = v.get(*k)?.clone();
        }
        v.as_str().map(String::from).filter(|s| !s.trim().is_empty())
    };
    match t {
        crate::toolchain::Toolchain::Cargo => read("Cargo.toml", &["workspace", "metadata", "bit", "test"]),
        crate::toolchain::Toolchain::Python => read(crate::python::PYPROJECT, &["tool", "bit", "test"]),
        crate::toolchain::Toolchain::Java => None,
    }
}

/// Whether `components` are every component of toolchain `t` the workspace tests (its repository-wide test command
/// stands in for them only then: `bitx test <id>`, or changed components and their dependents, test what's asked).
fn all_selected(ws: &Workspace, t: crate::toolchain::Toolchain, components: &[(String, Vec<String>)]) -> bool {
    let Ok(bitmap) = ws.bitmap() else { return false };
    let selected: std::collections::HashSet<String> = components.iter().map(|(d, _)| normalize(d)).collect();
    bitmap.entries.iter().all(|e| {
        let dir = ws.root.join(e.root_dir());
        match for_dir(&ws.root, &dir) {
            Some(env) if env.toolchain() == t && !env.tests_off(&dir) => selected.contains(&normalize(e.root_dir())),
            _ => true,
        }
    })
}

/// `cmd` run by the platform's shell in `root`, its output to the terminal.
fn run_repo_command(root: &Path, cmd: &str) -> Result<bool> {
    let mut c = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    Ok(crate::test_runner::exec(c.current_dir(root))?.success())
}

/// The workspace crates a crate's manifest (`member`, at `dir`, workspace-relative) depends on: its path dependencies,
/// in every dependency table, through the workspace's own table (`workspace = true`) and the root's (`workspace`)
/// `[patch.<source>]` path redirects (Tokio's: crates depending on each other by version). A patch applies only to a
/// dependency from the source it patches, as Cargo applies it: `[patch.crates-io]` to a crates.io dependency (no
/// `git`, `path` or `registry`), `[patch.<registry>]` to one with that `registry`, `[patch."<git url>"]` to one from
/// that repository (URLs compared as Cargo canonicalizes them).
fn cargo_refs(member: &toml::Value, workspace: Option<&toml::Value>, dir: &str) -> Vec<Dep> {
    let patched = |name: &str, source: &str| -> Option<String> {
        let patches = workspace?.get("patch")?.as_table()?;
        // (an entry is the crate its `package` names, else its key: `util-fork = { package = "util", path = … }`)
        patches.iter().filter(|(k, _)| cargo_source_key(k) == source).find_map(|(_, reg)| {
            reg.as_table()?.iter().find(|(key, spec)| spec.get("package").and_then(|p| p.as_str()).unwrap_or(key) == name).and_then(|(_, spec)| spec.get("path")?.as_str().map(normalize))
        })
    };
    let mut tables: Vec<(&toml::Value, bool)> = Vec::new();
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let dev = k == "dev-dependencies";
        tables.extend(member.get(k).map(|t| (t, dev)));
        for target in member.get("target").and_then(|t| t.as_table()).into_iter().flat_map(|t| t.values()) {
            tables.extend(target.get(k).map(|t| (t, dev)));
        }
    }
    let mut out: Vec<Dep> = Vec::new();
    for (table, dev) in tables {
        for (name, spec) in table.as_table().into_iter().flatten() {
            // (`workspace = true`: the workspace's entry is the dependency's source, its paths the root's)
            let inherited = spec.get("workspace").and_then(|w| w.as_bool()) == Some(true);
            let (spec, base) = match inherited {
                true => match workspace.and_then(|w| w.get("workspace")?.get("dependencies")?.get(name)) {
                    Some(s) => (s, "."),
                    None => continue,
                },
                false => (spec, dir),
            };
            // (`foo = { package = "real-name" }` renames)
            let package = spec.get("package").and_then(|p| p.as_str()).unwrap_or(name);
            let dir = match spec.get("path").and_then(|p| p.as_str()) {
                Some(p) => Some(join(base, p)),
                None => patched(package, &cargo_dependency_source(spec)),
            };
            let Some(d) = dir else { continue };
            match out.iter_mut().find(|x| matches!(&x.to, Ref::Dir(o) if *o == d)) {
                Some(x) => x.dev &= dev,
                None => out.push(Dep { to: Ref::Dir(d), dev }),
            }
        }
    }
    out
}

/// The source a (non-path) Cargo dependency comes from, as its `[patch]` key reads after [`cargo_source_key`]: its git
/// repository, its `registry`, else crates.io.
fn cargo_dependency_source(spec: &toml::Value) -> String {
    if let Some(git) = spec.get("git").and_then(|g| g.as_str()) {
        return cargo_source_key(git);
    }
    spec.get("registry").and_then(|r| r.as_str()).map(cargo_source_key).unwrap_or_else(|| "crates-io".into())
}

/// A `[patch]` key or a dependency's source, comparable as Cargo's `CanonicalUrl` compares them: a registry's name as it
/// is; a URL without a trailing `/` or `.git`, its scheme and host lowercased (case-insensitive in any URL) - and a
/// github.com one lowercased whole and on https, as Cargo does for GitHub alone (another host's paths can differ by
/// case).
pub(crate) fn cargo_source_key(key: &str) -> String {
    let k = key.trim();
    let Some((scheme, rest)) = k.split_once("://") else { return k.to_string() };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest).trim_end_matches('/');
    let (authority, path) = rest.split_once('/').map(|(a, p)| (a, format!("/{p}"))).unwrap_or((rest, String::new()));
    let (user, host) = authority.rsplit_once('@').map(|(u, h)| (format!("{u}@"), h)).unwrap_or((String::new(), authority));
    let host = host.to_ascii_lowercase();
    if host == "github.com" {
        return format!("https://{user}{host}{}", path.to_ascii_lowercase());
    }
    format!("{}://{user}{host}{path}", scheme.to_ascii_lowercase())
}

/// `a/./b/../c/` → `a/c` (`.` for the root)
pub(crate) fn normalize(p: &str) -> String {
    let p = p.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// `rel` relative to the directory `dir` (workspace-relative), normalized
fn join(dir: &str, rel: &str) -> String {
    normalize(&if dir == "." { rel.to_string() } else { format!("{dir}/{rel}") })
}

/// The component's source files with these extensions, under `dir` (relative to it, with their content), outside
/// what its core env generates and what git ignores.
fn source_files(dir: &Path, exts: &[&str], env: &'static dyn CoreEnv) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(true)
        // (a directory with its own manifest is a component of its own - a nested module, a member under the root
        // project - whose files aren't this one's)
        .filter_entry(move |e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && (e.depth() > 0 && (env.generated_dir(&e.file_name().to_string_lossy(), e.depth()) || e.file_name() == "node_modules" || crate::toolchain::has_manifest(e.path()))))
        })
        .build();
    for e in walker.flatten() {
        let p = e.path();
        if !p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x)) {
            continue;
        }
        let rel = p.strip_prefix(dir).unwrap_or(p).to_string_lossy().replace('\\', "/");
        if let Ok(src) = std::fs::read_to_string(p) {
            out.push((rel, src));
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crate_refs(member: &str, root: &str, dir: &str) -> Vec<(String, bool)> {
        let member: toml::Value = toml::from_str(member).unwrap();
        let root: toml::Value = toml::from_str(root).unwrap();
        cargo_refs(&member, Some(&root), dir)
            .into_iter()
            .map(|d| match d.to {
                Ref::Dir(p) => (p, d.dev),
                Ref::Name(n) => panic!("a crate refers by directory, not {n}"),
            })
            .collect()
    }

    /// a crate's path dependencies, direct and through the workspace's table, relative to where each is written; a
    /// dev-dependency is dev, a build-dependency isn't; a registry dependency with no patch is none
    #[test]
    fn a_crates_path_dependencies_are_its_refs() {
        let root = "[workspace]\nmembers = [\"app\", \"crates/*\"]\n\n[workspace.dependencies]\nlog-util = { path = \"crates/log\", package = \"logger\" }\nserde = \"1\"\n";
        let member = "[dependencies]\nutil = { path = \"../crates/util\", version = \"0.1\" }\nlog-util = { workspace = true }\nserde = { workspace = true }\nrand = \"0.8\"\n\n[dev-dependencies]\ntestkit = { path = \"../crates/testkit\" }\n\n[build-dependencies]\ngen = { path = \"../crates/gen\" }\n";
        assert_eq!(
            crate_refs(member, root, "app"),
            vec![("crates/log".into(), false), ("crates/util".into(), false), ("crates/testkit".into(), true), ("crates/gen".into(), false)]
        );
    }

    /// `[patch.crates-io]` redirects crates.io dependencies only - never a git or path dependency, nor one from
    /// another registry; `[patch.<registry>]` that registry's; `[patch."<url>"]` dependencies from that repository,
    /// however its URL is written
    #[test]
    fn a_patch_applies_to_dependencies_from_its_source_only() {
        let root = "[workspace]\nmembers = [\"app\", \"util\", \"other\", \"forked\", \"inner\"]\n\n[patch.crates-io]\nutil = { path = \"util\" }\nother = { path = \"other\" }\n\n[patch.\"https://github.com/Acme/forked.git\"]\nforked = { path = \"forked\" }\n\n[patch.acme]\ninner = { path = \"inner\" }\n";
        let refs = |deps: &str| crate_refs(&format!("[dependencies]\n{deps}"), root, "app");
        assert_eq!(refs("util = \"0.1\""), vec![("util".into(), false)], "a crates.io dependency");
        assert_eq!(refs("util = { version = \"0.1\", features = [\"x\"] }"), vec![("util".into(), false)]);
        assert!(refs("util = { git = \"https://github.com/acme/util\" }").is_empty(), "a git dependency isn't crates.io's");
        assert!(refs("util = { version = \"0.1\", registry = \"acme\" }").is_empty(), "another registry's");
        assert_eq!(refs("other = { path = \"../vendor/other\" }"), vec![("vendor/other".into(), false)], "a path dependency stays its path");
        assert_eq!(refs("forked = { git = \"https://github.com/acme/forked\" }"), vec![("forked".into(), false)], "the patched repository, URL as Cargo canonicalizes it");
        assert_eq!(refs("forked = { git = \"https://github.com/acme/forked/\", branch = \"main\" }"), vec![("forked".into(), false)]);
        assert!(refs("forked = \"1\"").is_empty(), "crates.io's forked isn't the repository's");
        assert!(refs("forked = { git = \"https://github.com/someone/forked\" }").is_empty(), "another repository");
        assert_eq!(refs("inner = { version = \"1\", registry = \"acme\" }"), vec![("inner".into(), false)], "the patched registry's");
        assert!(refs("inner = \"1\"").is_empty(), "crates.io's inner isn't acme's");
        // through the workspace's table: its entry's source decides
        let ws = format!("{root}\n[workspace.dependencies]\nutil = \"0.1\"\nforked = {{ git = \"https://github.com/acme/forked.git\" }}\nother = {{ git = \"https://github.com/acme/other\" }}\n");
        let inherited = crate_refs("[dependencies]\nutil = { workspace = true }\nforked = { workspace = true }\nother = { workspace = true }\n", &ws, "app");
        assert_eq!(inherited, vec![("forked".into(), false), ("util".into(), false)]);
    }

    #[test]
    fn patch_keys_compare_as_cargo_canonicalizes_them() {
        let k = cargo_source_key;
        assert_eq!(k("crates-io"), "crates-io");
        // a trailing `/` and `.git` on any host
        assert_eq!(k("https://git.acme.dev/Team/Util.git/"), k("https://git.acme.dev/Team/Util"));
        assert_eq!(k("file:///srv/git/Util.git"), "file:///srv/git/Util");
        // another host's paths are case-sensitive; its scheme and host aren't
        assert_ne!(k("https://git.acme.dev/Team/Util"), k("https://git.acme.dev/team/util"));
        assert_eq!(k("HTTPS://Git.Acme.dev/Team/Util"), "https://git.acme.dev/Team/Util");
        // github.com: lowercased, on https
        assert_eq!(k("https://GitHub.com/Acme/Forked.git/"), k("https://github.com/acme/forked"));
        assert_eq!(k("http://github.com/acme/forked"), "https://github.com/acme/forked");
        assert_ne!(k("https://github.com/acme/a"), k("https://github.com/acme/b"));
    }

    /// a renamed `[patch]` entry is the crate its `package` names, as Cargo reads it
    #[test]
    fn a_renamed_patch_entry_patches_its_package() {
        let root = "[workspace]\nmembers = [\"app\", \"util\"]\n\n[patch.crates-io]\nutil-fork = { package = \"util\", path = \"util\" }\n";
        assert_eq!(crate_refs("[dependencies]\nutil = \"0.1\"\n", root, "app"), vec![("util".into(), false)]);
        assert!(crate_refs("[dependencies]\nutil-fork = \"0.1\"\n", root, "app").is_empty(), "the key isn't a crate name");
    }

    #[test]
    fn a_project_collecting_no_test_passes_beside_ones_that_ran() {
        assert!(pytest_runs_passed(&[Some(0), Some(5)]));
        assert!(pytest_runs_passed(&[Some(0)]));
        assert!(!pytest_runs_passed(&[Some(5)]), "nothing collected anywhere: pytest's own failure");
        assert!(!pytest_runs_passed(&[Some(5), Some(5)]));
        assert!(!pytest_runs_passed(&[Some(0), Some(1)]));
        assert!(!pytest_runs_passed(&[Some(5), Some(2)]));
        assert!(!pytest_runs_passed(&[Some(0), None]), "killed by a signal");
    }

    /// `test = false` in a component's own manifest turns its tests off for bitx, in each language's place for Bit
    /// settings; anything else leaves them on
    #[test]
    fn a_manifest_can_turn_its_tests_off() {
        let d = std::env::temp_dir().join(format!("bitx-tests-off-{}", uuid::Uuid::new_v4().simple()));
        let w = |rel: &str, src: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        w("e2e/Cargo.toml", "[package]\nname = \"e2e\"\nversion = \"0.1.0\"\n\n[package.metadata.bit]\ntest = false\n");
        w("core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n");
        w("py/pyproject.toml", "[project]\nname = \"py\"\nversion = \"1.0.0\"\n\n[tool.bit]\ntest = false\n");
        w("py2/pyproject.toml", "[project]\nname = \"py2\"\nversion = \"1.0.0\"\n");
        w("jv/pom.xml", "<project><artifactId>jv</artifactId><properties><bit.test>false</bit.test></properties></project>");
        let env = |rel: &str| for_dir(&d, &d.join(rel)).unwrap_or_else(|| panic!("no core env for {rel}"));
        assert!(env("e2e").tests_off(&d.join("e2e")));
        assert!(!env("core").tests_off(&d.join("core")));
        assert!(env("py").tests_off(&d.join("py")));
        assert!(!env("py2").tests_off(&d.join("py2")));
        assert!(env("jv").tests_off(&d.join("jv")));
        std::fs::remove_dir_all(&d).ok();
    }
}

#[cfg(test)]
mod env_version_tests {
    use super::*;

    #[test]
    fn a_version_recorded_with_a_newer_core_env_is_told() {
        let have = descriptor(Toolchain::Python).version;
        assert_eq!(newer_than_this_bitx(&format!("cocycles.envs/python@{have}")), None);
        assert!(newer_than_this_bitx("cocycles.envs/python@999.0.0").is_some_and(|m| m.contains("upgrade bitx")));
        assert_eq!(newer_than_this_bitx("cocycles.envs/python"), None);
        assert_eq!(newer_than_this_bitx("teambit.react/react@1.0.0"), None);
        assert_eq!(descriptor_of("cocycles.envs/rust@1.0.0").map(|d| d.language), Some("Rust"));
    }
}
