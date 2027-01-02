//! What `bitx start` runs besides the workspace's own envs, found without making the workspace install it:
//! the prebuilt UI and preview runtime (static files of pinned @teambit/ui and @teambit/preview versions - the
//! ones bitx's GraphQL answers), and the default preview (an rspack React preview) for envs that run only on
//! Bit's runtime. Each comes from the workspace when it has it, else from bitx's own cache in ~/.bitx: the
//! bundles as tarballs in the package store, the default preview as a small project bitx installs once.

use std::path::{Path, PathBuf};
use crate::program::BIT;

use anyhow::{anyhow, Context, Result};

use crate::install::registry::{Downloader, Registries, Store};
use crate::platform::Canonical;

pub const UI: (&str, &str) = ("@teambit/ui", "1.0.1257");
pub const PREVIEW: (&str, &str) = ("@teambit/preview", "1.0.1259");
pub const TYPESCRIPT: (&str, &str) = ("typescript", "5.9.3");
pub const DEFAULT_PREVIEW: (&str, &str) = ("@teambit/rspack.dev-services.preview.react-preview", "1.0.10");
/// what the default preview's components resolve as host dependencies. React 19: the prebuilt preview runtime
/// (`PREVIEW`) is bundled with React 19's jsx-runtime inline (only react and react-dom are its externals, as
/// legacy's preview rspack config has them), so the elements it creates - its render-context providers, which
/// wrap the docs page - are React 19 elements, which react-dom 18 refuses ("Objects are not valid as a React
/// child")
const DEFAULT_PREVIEW_HOST: &[&str] = &["react@19.2.7", "react-dom@19.2.7", "@mdx-js/react@3", "@teambit/mdx.ui.mdx-scope-context@1"];
/// the default preview's install in ~/.bitx, by its package version and a revision of its host dependencies (a
/// new revision installs anew: an install made with older host dependencies is left alone)
const DEFAULT_PREVIEW_PROJECT: &str = "default-preview-1.0.10-2";
/// the component templates and workspace starters Bit 2.2.164's core aspects register, and what legacy's
/// generator runs them with
const GENERATORS: &[&str] = &[
    "@bitdev/react.generators.react-templates@6.0.9",
    "@bitdev/node.generators.node-templates@6.0.6",
    "@bitdev/symphony.generators.symphony-templates@5.0.4",
    "@teambit/mdx.generator.mdx-templates@1.0.14",
    "@bitdev/react.generators.react-starters@2.0.2",
    "@bitdev/node.generators.node-starters@1.0.2",
    "@bitdev/symphony.generators.symphony-starters@1.0.2",
    "@teambit/component-id@1.2.4",
    "camelcase@6.2.0",
    "comment-json@4.2.5",
];
const GENERATORS_VERSION: &str = "2.2.164-2";

/// `name` at exactly `version` in the workspace's node_modules
fn installed(root: &Path, name: &str, version: &str) -> Option<PathBuf> {
    let at = |dir: PathBuf| -> Option<PathBuf> {
        let pj: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
        (pj["version"].as_str() == Some(version)).then_some(dir)
    };
    if let Some(d) = at(root.join("node_modules").join(name)) {
        return Some(d);
    }
    let prefix = format!("{}@{version}", name.replace('/', "+"));
    std::fs::read_dir(root.join("node_modules/.pnpm")).ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        (n == prefix || n.starts_with(&format!("{prefix}_"))).then(|| at(e.path().join("node_modules").join(name))).flatten()
    })
}

/// A package's files (no dependencies): the workspace's copy, else the package store's (downloaded once)
pub fn package_files(root: &Path, (name, version): (&str, &str)) -> Result<PathBuf> {
    if let Some(d) = installed(root, name, version) {
        return Ok(d);
    }
    store_package(root, (name, version)).map(|(dir, _)| dir)
}

/// A package's files in the package store, downloaded when the store doesn't have them (true: downloaded now), from
/// the registries configured for `root` (its .npmrc, the user's, npm_config_*: as an install there)
fn store_package(root: &Path, (name, version): (&str, &str)) -> Result<(PathBuf, bool)> {
    let token = crate::global_config::GlobalConfig::load().token();
    let regs = Registries::load(root, token);
    let store = Store::open()?;
    let dl = Downloader::new();
    let integrity = dl.dist_integrity(&regs, name, version)?;
    let fetched = !store.has_and_mark(&integrity);
    if fetched {
        super::console::get().line(&format!(" {} {name}@{version} (once, into ~/.bitx)", super::console::get().dim("fetching")));
        dl.fetch_into_store(&regs, &store, name, version, &integrity, true).with_context(|| format!("fetching {name}@{version}"))?;
    }
    Ok((store.path_for(&integrity)?, fetched))
}

/// The prebuilt workspace UI (workspace.html, static/…)
pub fn ui_bundle(root: &Path) -> Result<PathBuf> {
    let dir = package_files(root, UI)?.join("artifacts/ui-bundle/public/bit");
    dir.join("workspace.html").exists().then_some(dir).ok_or_else(|| anyhow!("{}@{} has no prebuilt UI", UI.0, UI.1))
}

/// The prebuilt preview runtime (static/js/main.*.cjs, static/css/main.*.css)
pub fn preview_bundle(root: &Path) -> Result<PathBuf> {
    let dir = package_files(root, PREVIEW)?.join("artifacts/ui-bundle/static");
    dir.is_dir().then_some(dir).ok_or_else(|| anyhow!("{}@{} has no prebuilt preview runtime", PREVIEW.0, PREVIEW.1))
}

/// The default preview package with its dependencies: the workspace's, else bitx's own install of it
pub fn default_preview(root: &Path) -> Option<PathBuf> {
    if let Some(d) = installed(root, DEFAULT_PREVIEW.0, DEFAULT_PREVIEW.1) {
        return Some(d);
    }
    let project = own_default_preview().map_err(|e| super::console::get().detail(&format!("{e:#}"))).ok()?;
    Some(project.join("node_modules").join(DEFAULT_PREVIEW.0))
}

/// The default preview's package in its project (what makes the project complete)
fn default_preview_ready(project: &Path) -> bool {
    project.join("node_modules").join(DEFAULT_PREVIEW.0).join("package.json").exists()
}

/// bitx's own install of the default preview (its project in ~/.bitx/runtime), installed when it isn't there
fn own_default_preview() -> Result<PathBuf> {
    let project = runtime_dir().join(DEFAULT_PREVIEW_PROJECT);
    let console = super::console::get();
    let mut pkgs = vec![format!("{}@{}", DEFAULT_PREVIEW.0, DEFAULT_PREVIEW.1)];
    pkgs.extend(DEFAULT_PREVIEW_HOST.iter().map(|s| s.to_string()));
    let announce = || console.line(&format!(" {} the default preview (once, into ~/.bitx)", console.dim("installing")));
    ensure_project(&project, "the default preview", &default_preview_ready, &announce, &|tmp| from_bit_cloud_first(tmp, "the default preview", "bit.cloud's registry", &|dir| install_project(dir, "the default preview", &pkgs)), &|_| Ok(()))
}

/// The project with the core templates and starters (`bitx templates`, `create`, `new`), installed once
/// into ~/.bitx: the directory their packages resolve from
pub fn generators() -> Result<PathBuf> {
    let project = runtime_dir().join(generators_project());
    let pkgs: Vec<String> = GENERATORS.iter().map(|s| s.to_string()).collect();
    let announce = || crate::progress::phase("installing the core templates (once, into ~/.bitx)", 0);
    ensure_project(&project, "the core templates", &generators_ready, &announce, &|tmp| from_bit_cloud_first(tmp, "the core templates", "bit.cloud's registry", &|dir| install_project(dir, "the core templates", &pkgs)), &|_| Ok(()))
}

/// An env that isn't in a workspace, for its starters (`bitx new <starter> --env <env-id>`, which legacy imports into
/// its global scope and loads from there): its package installed into ~/.bitx/cache/generator-envs, at `version`, else
/// the registry's latest (installed again once a day, as legacy imports an env without a version each time).
pub fn generator_env(id: &str, version: &str) -> Result<PathBuf> {
    let pkg = crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(id).0);
    let key = format!("{}@{}", pkg.trim_start_matches('@').replace('/', "+"), if version.is_empty() { "latest" } else { version });
    let project = crate::platform::bitx_dir().join("cache").join("generator-envs").join(key);
    if version.is_empty() {
        let age = std::fs::metadata(project.join(COMPLETE_MARKER)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a.as_secs() > 24 * 60 * 60) {
            // (an install that never finished, to ensure_project: made again)
            let _ = std::fs::write(project.join(INSTALLING_MARKER), "");
            let _ = std::fs::remove_file(project.join(COMPLETE_MARKER));
        }
    }
    let spec = if version.is_empty() { pkg.clone() } else { format!("{pkg}@{version}") };
    let what = format!("the env {id}");
    let ready = |p: &Path| p.join("node_modules").join(&pkg).join("package.json").exists();
    let announce = || crate::progress::phase(format!("installing {what}"), 0);
    ensure_project(&project, &what, &ready, &announce, &|tmp| install_project(tmp, &what, std::slice::from_ref(&spec)), &|_| Ok(()))
}

/// Every package the core templates' project installs (one missing - an interrupted install - would fail every
/// template listing)
fn generators_ready(project: &Path) -> bool {
    GENERATORS.iter().all(|spec| {
        let name = spec.rsplit_once('@').map(|(n, _)| n).filter(|n| !n.is_empty()).unwrap_or(spec);
        project.join("node_modules").join(name).join("package.json").exists()
    })
}

/// The packages this bitx uses from the package store itself, not through a runtime project (what each is, and
/// the package): the prebuilt UI and preview runtime, and the schema extractor's TypeScript. In use by the current
/// runtime for pruning, as its projects' packages are.
pub const STORE_PINS: [(&str, (&str, &str)); 3] = [("the prebuilt workspace UI", UI), ("the prebuilt preview runtime", PREVIEW), ("TypeScript for API schemas", TYPESCRIPT)];

/// One part of what [`install_ahead`] puts on the machine
#[derive(Debug, serde::Serialize)]
pub struct RuntimePart {
    /// what it is, in words ("Bit's runtime", "the default preview"…)
    pub what: String,
    /// its package, `name@version`
    pub package: String,
    pub path: PathBuf,
    /// installed (or fetched) now: it wasn't on the machine
    pub installed: bool,
}

/// What [`install_ahead`] did
#[derive(Debug, serde::Serialize)]
pub struct RuntimeInstall {
    /// the Bit version of the runtime
    pub version: String,
    /// where the runtime projects are (~/.bitx/runtime)
    pub path: PathBuf,
    /// anything was installed now
    pub installed: bool,
    /// Bit's runtime was updated in place to the release's tree
    pub updated: bool,
    /// Bit's runtime is outdated and wasn't updated now: what uses it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred: Option<String>,
    pub components: Vec<RuntimePart>,
    /// the bytes of its files (each file once)
    pub bytes: u64,
}

/// `bitx store install-runtime`: everything this bitx would otherwise install into ~/.bitx on first use, installed
/// now - Bit's runtime (an outdated one updated in place to the release's tree: [`update_in_place`]), the default
/// preview, the core templates, and the prebuilt UI and preview bundles and the schema extractor's TypeScript in the
/// package store - each with the same install, locks and registries as on demand. Needs no workspace. What's there
/// and current is left as it is.
pub fn install_ahead() -> Result<RuntimeInstall> {
    let ver = crate::install::bit_runtime_version();
    let rt = runtime_dir();
    std::fs::create_dir_all(&rt).with_context(|| format!("creating {}", rt.display()))?;
    let mut parts = Vec::new();

    let had = own_bit_core().is_some();
    let (mut updated, mut deferred) = (false, None);
    if had && outdated() {
        match update_in_place()? {
            RuntimeStep::Updated => updated = true,
            RuntimeStep::Deferred(why) => deferred = Some(why),
            _ => {}
        }
    }
    let nm = bit_core()?;
    parts.push(RuntimePart { what: "Bit's runtime".into(), package: format!("{}@{ver}", crate::install::BIT_RUNTIME), path: nm.parent().map(Path::to_path_buf).unwrap_or(nm), installed: !had });

    let preview = rt.join(DEFAULT_PREVIEW_PROJECT);
    let had = project_complete(&preview, &default_preview_ready);
    let preview = own_default_preview()?;
    parts.push(RuntimePart { what: "the default preview".into(), package: format!("{}@{}", DEFAULT_PREVIEW.0, DEFAULT_PREVIEW.1), path: preview, installed: !had });

    let templates = rt.join(generators_project());
    let had = project_complete(&templates, &generators_ready);
    let templates = generators()?;
    parts.push(RuntimePart { what: "the core templates".into(), package: format!("generators@{GENERATORS_VERSION}"), path: templates, installed: !had });

    for (what, pkg) in STORE_PINS {
        let (path, fetched) = store_package(&rt, pkg)?;
        parts.push(RuntimePart { what: what.into(), package: format!("{}@{}", pkg.0, pkg.1), path, installed: fetched });
    }
    let bytes = parts.iter().map(|p| part_size(&p.path, p.installed || updated)).sum();
    Ok(RuntimeInstall { version: ver, path: rt, installed: parts.iter().any(|p| p.installed), updated, deferred, components: parts, bytes })
}

/// Written in a runtime project by `bitx store install-runtime`: the bytes of its files, so a run with nothing to
/// install doesn't walk ~1 GB of files again to report its size
const SIZE_MARKER: &str = ".bitx-size";

/// The bytes of the files under `path`: a runtime project's recorded ones ([`SIZE_MARKER`]) unless it changed now
/// (`changed`) or has none, else counted (and recorded)
fn part_size(path: &Path, changed: bool) -> u64 {
    let marker = path.join(SIZE_MARKER);
    let in_runtime = path.starts_with(runtime_dir());
    if in_runtime && !changed {
        if let Some(n) = std::fs::read_to_string(&marker).ok().and_then(|s| s.trim().parse().ok()) {
            return n;
        }
    }
    let n = disk_size(std::iter::once(path));
    if in_runtime {
        let _ = std::fs::write(&marker, n.to_string());
    }
    n
}

/// The bytes of the files under `roots`, each file once (a hard link counted at its first path); links not followed
fn disk_size<'a>(roots: impl Iterator<Item = &'a Path>) -> u64 {
    fn walk(p: &Path, seen: &mut std::collections::HashSet<(u64, u64)>) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(p) else { return 0 };
        if meta.file_type().is_symlink() {
            return 0;
        }
        if meta.is_dir() {
            return std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| walk(&e.path(), seen)).sum();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 && !seen.insert((meta.dev(), meta.ino())) {
                return 0;
            }
        }
        #[cfg(not(unix))]
        let _ = &seen;
        meta.len()
    }
    let mut seen = std::collections::HashSet::new();
    roots.map(|r| walk(r, &mut seen)).sum()
}

/// Bit's runtime's node_modules (bitx's own install, in ~/.bitx/runtime) when it's there already - never installing
/// it (a compile doesn't start a download)
pub fn bit_core_if_installed() -> Option<PathBuf> {
    let nm = own_bit_core()?;
    link_pending_core_aspects(&nm);
    Some(nm)
}

/// bitx's own install of Bit's runtime (~/.bitx/runtime/bit-<version>) when it's complete
fn own_bit_core() -> Option<PathBuf> {
    let nm = runtime_dir().join(bit_core_project()).join("node_modules");
    (bit_core_ready(&nm) && !install_in_progress(&runtime_dir().join(bit_core_project()))).then_some(nm)
}

/// A runtime's node_modules with Bit itself and the React env (what an install that finished has)
fn bit_core_ready(nm: &Path) -> bool {
    nm.join(crate::install::BIT_RUNTIME).join("package.json").exists() && nm.join("@teambit/react/package.json").exists()
}

/// Bit's own runtime (`@teambit/bit` at the pinned version, its core aspects at its root): where bitx loads Bit's code
/// from when the workspace doesn't have it (builds, the core envs' testers, linters and formatters, apps on Bit's
/// framework, `env get`). bitx's own install in ~/.bitx/runtime - nothing else on the machine is used - installed once:
/// by `bitx install` / `bitx link` for a workspace that needs it ([`for_workspace`]), else by the first command that
/// runs Bit's code (never by native commands: status, snap, export…). Workspaces get only links to its core aspects.
pub fn bit_core() -> Result<PathBuf> {
    let ver = crate::install::bit_runtime_version();
    bit_core_titled(&format!("setting up Bit's runtime (first time only, into ~/.bitx: Bit {ver})"))
}

/// [`bit_core`], `title` the line that stays above the install's progress when it's installed now
fn bit_core_titled(title: &str) -> Result<PathBuf> {
    let ver = crate::install::bit_runtime_version();
    let project = runtime_dir().join(bit_core_project());
    if let Some(nm) = own_bit_core() {
        // (one installed before harmony was made a singleton heals here, once)
        if let Err(e) = single_harmony(&project) {
            crate::progress::log(&format!("Bit's runtime: one @teambit/harmony: {e:#}"));
        }
        mark_used(&project);
        link_pending_core_aspects(&nm);
        return Ok(nm);
    }
    let ready = |project: &Path| bit_core_ready(&project.join("node_modules"));
    let announce = || announce_line(title);
    let install = |dir: &Path| install_bit_runtime(dir, &ver, title);
    let prepare = |dir: &Path| single_harmony(dir).context("Bit's runtime: one @teambit/harmony");
    let what = format!("Bit {ver}'s runtime");
    let nm = ensure_project(&project, &what, &ready, &announce, &install, &prepare)?.join("node_modules");
    link_pending_core_aspects(&nm);
    Ok(nm)
}

/// `title` as a line that stays (the live line below it shows the work's progress)
fn announce_line(title: &str) {
    use std::io::IsTerminal;
    let clear = if std::io::stderr().is_terminal() { "\r\x1b[2K" } else { "" };
    eprintln!("{clear}{title}…");
    crate::progress::phase(title.trim_start_matches("· ").to_string(), 0);
}

/// Bit `ver`'s runtime installed into the project `dir` (a bitx project asking for `@teambit/bit` itself: its core
/// aspects land at its root) from Bit's release lockfile when it can be ([`release_lock`]) - then recorded in it
/// ([`RELEASE_LOCK_MARKER`]). The install's phases go to the live line under `title`.
///
/// When npm's configuration names a company registry, the runtime still comes from bit.cloud's registry
/// ([`from_bit_cloud_first`]; the user's proxy, TLS and credentials still apply), so the release lockfile holds and
/// nothing is resolved on the day (a company registry's stale copy of a package's metadata, a version it lacks, can't
/// stop it); the company registry when that fails.
fn install_bit_runtime(dir: &Path, ver: &str, title: &str) -> Result<()> {
    from_bit_cloud_first(dir, "Bit's runtime", "Bit's release lockfile", &|dir| install_bit_runtime_from(dir, ver, title))
}

/// `install` of the runtime project `dir` (`what`: "Bit's runtime", "the default preview"…) from bit.cloud's registry
/// when npm's configuration names a company registry - Bit's own packages, served as Bit publishes them, and npm's
/// through bit.cloud's proxy of it, never a company registry's stale or altered copy - an `.npmrc` of the project's own
/// routing it there ([`route_to_bit_cloud`]); when that fails (bit.cloud's registry blocked, a proxy that refuses
/// it), `install` again from scratch from the company registry. `BITX_RUNTIME_REGISTRY=company` keeps every one on
/// the company registry ([`runtime_from_bit_cloud`]). Not for a user's own packages (a generator env): a company
/// registry may be the only one that has them.
fn from_bit_cloud_first(dir: &Path, what: &str, how: &str, install: &dyn Fn(&Path) -> Result<()>) -> Result<()> {
    let company = crate::install::registry::not_bit_cloud(dir).filter(|_| runtime_from_bit_cloud());
    if let Some(company) = company {
        // (a routing file that can't be written: the company registry, as when bit.cloud's install fails)
        let routed = route_to_bit_cloud(dir).unwrap_or_else(|e| {
            crate::progress::log(&format!("{what}: couldn't route it to bit.cloud's registry, installing it from {company}: {e:#}"));
            let _ = std::fs::remove_file(dir.join(".npmrc"));
            false
        });
        if routed {
            let bit = crate::install::registry::bit_registry();
            crate::progress::log(&format!("{what}: from {bit} ({how}), not from {company} (BITX_RUNTIME_REGISTRY=company keeps it there)"));
            match install(dir) {
                Ok(()) => return Ok(()),
                // (one stopped at its limit isn't made again: it would wait as long again)
                Err(e) if e.downcast_ref::<StepStopped>().is_some() => return Err(e),
                Err(e) => {
                    crate::progress::log(&format!("{what}: from {bit} failed, installing it from {company} instead: {e:#}"));
                    start_over(dir)?;
                }
            }
        }
    }
    install(dir)
}

/// [`install_bit_runtime`] from the registry npm's configuration (with the project's `.npmrc`) names.
fn install_bit_runtime_from(dir: &Path, ver: &str, title: &str) -> Result<()> {
    let on_line = |line: &str| {
        // the install's phases ("· install: fetching packages"), on the live line
        if let Some(p) = line.trim().strip_prefix("· install: ") {
            crate::progress::update(format!("{title} · {p}"));
        }
    };
    let seeded = release_lock(ver);
    if seeded.is_none() && ver == RELEASE_LOCK.0 {
        if let Some(r) = crate::install::registry::not_bit_cloud(dir) {
            crate::progress::log(&format!("Bit's runtime: resolved from {r}, not from Bit's release lockfile (bit.cloud's tarballs: other integrities than a company registry's copies)"));
        }
    }
    let t = std::time::Instant::now();
    crate::progress::log(&format!("Bit's runtime: installing Bit {ver} into {}", dir.display()));
    let made = install_project_with(dir, "Bit's runtime", &[format!("{}@{ver}", crate::install::BIT_RUNTIME)], &on_line, &|dir| {
        if let Some((lock, _)) = &seeded {
            std::fs::write(dir.join(crate::install::pnpm_lock::PNPM_LOCK), lock)?;
        }
        Ok(())
    });
    crate::progress::log(&format!("Bit's runtime: install {} in {} s", if made.is_ok() { "done" } else { "failed" }, t.elapsed().as_secs()));
    made?;
    // (its versions are in bit.lock now: the lockfile would only be reported as one bitx doesn't keep in sync)
    let _ = std::fs::remove_file(dir.join(crate::install::pnpm_lock::PNPM_LOCK));
    if let Some((_, id)) = &seeded {
        std::fs::write(dir.join(RELEASE_LOCK_MARKER), id)?;
    }
    Ok(())
}

/// Whether Bit's runtime comes from bit.cloud's registry when npm's configuration names a company registry: yes,
/// unless `BITX_RUNTIME_REGISTRY=company` (a company that allows packages from its own registry only) or
/// `BITX_BIT_CLOUD=off` (no bit.cloud - but a loopback stand-in for its registry, `BITX_BIT_REGISTRY_URL`, as anywhere).
fn runtime_from_bit_cloud() -> bool {
    crate::cloud_gate::cloud_url_allowed(&crate::install::registry::bit_registry()) && !std::env::var("BITX_RUNTIME_REGISTRY").is_ok_and(|v| v.trim().eq_ignore_ascii_case("company"))
}

/// An `.npmrc` in the runtime project `dir` routing its packages - Bit's scopes and the rest - to bit.cloud's registry
/// (which proxies npm's): npm's precedence puts it over the user's and the global one, so their registries give way and
/// everything else they set (proxies, TLS, credentials) stays. False, with no file left, when it doesn't take: a
/// registry the environment sets (`npm_config_registry`…) is over any `.npmrc` - an explicit choice, kept - and Bit's
/// `registry` setting may name a company registry.
fn route_to_bit_cloud(dir: &Path) -> Result<bool> {
    let bit = crate::install::registry::bit_registry();
    // (marked as bitx's route: a user's unscoped credentials, set for the company registry, aren't sent to it)
    let mut rc = format!("{}=true\nregistry={bit}/\n", crate::install::npm_config::BIT_CLOUD_ROUTE_KEY);
    for scope in crate::install::registry::BIT_CLOUD_SCOPES {
        rc.push_str(&format!("{scope}:registry={bit}/\n"));
    }
    let path = dir.join(".npmrc");
    std::fs::write(&path, rc).with_context(|| format!("writing {}", path.display()))?;
    if crate::install::registry::not_bit_cloud(dir).is_some() {
        let _ = std::fs::remove_file(&path);
        return Ok(false);
    }
    Ok(true)
}

/// The runtime project `dir` emptied for another install: what the failed one left moved aside and removed (as
/// [`ensure_project`] does before each attempt), only [`INSTALLING_MARKER`] in it.
fn start_over(dir: &Path) -> Result<()> {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let aside = dir.with_file_name(format!("{name}.old-{}", uuid::Uuid::new_v4().simple()));
    std::fs::rename(dir, &aside).with_context(|| format!("moving {} aside", dir.display()))?;
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(INSTALLING_MARKER), "")).with_context(|| format!("creating {}", dir.display()))
}

/// The lockfile of Bit's release bundle (`pnpm-lock.yaml` of the release legacy runs), gzipped, for the version it was
/// taken from: a static file of bitx's, nothing on the machine is read for it. Bitx's install of the runtime starts
/// from it (an install adopts a pnpm-lock.yaml's versions), so the runtime is the release's dependency tree - not
/// one resolved again on the day it's installed (where `junit-report-builder ^3.0.1` became 3.0.1, not the release's
/// 3.2.1, and newer patch versions came in).
const RELEASE_LOCK: (&str, &[u8]) = ("2.2.164", include_bytes!("bit-2.2.164.pnpm-lock.yaml.gz"));

/// Written in Bit's runtime project when it was installed from a release lockfile ([`release_lock`]): that lockfile's
/// id. A runtime without it, or with another id, isn't the release's tree ([`outdated`]).
pub const RELEASE_LOCK_MARKER: &str = ".bitx-release-lock";

/// The lockfile Bit `version`'s runtime installs from, and its id (its sha1): [`RELEASE_LOCK`] when it's that version
/// and the runtime's packages come from bit.cloud's registry - the release's `@teambit` packages (and a few others) are
/// bit.cloud's tarballs, whose integrities aren't npm's copies'; `BITX_RUNTIME_LOCK` names another (a pnpm-lock.yaml:
/// a release candidate's, a test's - an explicit choice, used with `BITX_BIT_CLOUD=off` too). None otherwise -
/// `BITX_BIT_CLOUD=off` (offline, or no bit.cloud), or npm's configuration pointing elsewhere (a company registry:
/// [`crate::install::registry::not_bit_cloud`]): the install resolves the runtime's dependencies itself from that
/// registry, and an existing runtime is never updated ([`outdated`]).
fn release_lock(version: &str) -> Option<(Vec<u8>, String)> {
    if let Some(path) = std::env::var_os("BITX_RUNTIME_LOCK").filter(|p| !p.is_empty()) {
        let lock = std::fs::read(path).ok()?;
        let id = crate::hash::sha1_hex(&lock);
        return Some((lock, id));
    }
    if version != RELEASE_LOCK.0 || crate::cloud_gate::bit_cloud_off() || crate::install::registry::not_bit_cloud(&runtime_dir().join(bit_core_project())).is_some() {
        return None;
    }
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(RELEASE_LOCK.1), &mut out).ok()?;
    let id = crate::hash::sha1_hex(&out);
    Some((out, id))
}

/// Whether bitx's runtime is installed but isn't its release lockfile's tree: installed before bitx installed from it
/// (resolved on the day: ~117 packages differ from the release), or from another lockfile. Never when no release
/// lockfile applies ([`release_lock`]).
pub fn outdated() -> bool {
    own_bit_core().is_some() && release_lock(&crate::install::bit_runtime_version()).is_some_and(|(_, id)| !marked_with(&runtime_dir().join(bit_core_project()), &id))
}

fn marked_with(project: &Path, id: &str) -> bool {
    std::fs::read_to_string(project.join(RELEASE_LOCK_MARKER)).is_ok_and(|m| m.trim() == id)
}

/// `BITX_RUNTIME=lazy`: a `bitx install` / `bitx link` never installs or updates Bit's runtime - the first command that
/// runs Bit's code installs it. Anything else (the default): they do, in the foreground ([`for_workspace`]).
pub fn lazy() -> bool {
    std::env::var("BITX_RUNTIME").is_ok_and(|v| v.trim().eq_ignore_ascii_case("lazy"))
}

/// What [`for_workspace`] did about Bit's runtime
#[derive(Debug)]
pub enum RuntimeStep {
    /// nothing to do: the workspace doesn't need it, it's there and current, or BITX_RUNTIME=lazy
    Nothing,
    /// installed now (first time)
    Installed,
    /// updated in place to the release lockfile's tree
    Updated,
    /// outdated, not updated now: something uses it (why)
    Deferred(String),
}

/// After a `bitx install` or `bitx link` of the workspace whose node_modules is `nm`: when its envs and aspects need
/// Bit's runtime (it links the core aspects from it, or waits for them: [`crate::install::core_aspects_wanted`]), the
/// runtime is installed when it's missing and updated in place when it's outdated ([`outdated`], [`update_in_place`]),
/// in the foreground, each with a line and its progress - unless `BITX_RUNTIME=lazy`. Never for bitx's own projects.
pub fn for_workspace(nm: &Path) -> Result<RuntimeStep> {
    if lazy() || within_runtime_dir(nm) || !crate::install::core_aspects_wanted(nm) {
        return Ok(RuntimeStep::Nothing);
    }
    if own_bit_core().is_none() {
        bit_core_titled("· setting up Bit's runtime (first time only)")?;
        return Ok(RuntimeStep::Installed);
    }
    if outdated() {
        let step = update_in_place()?;
        // (the workspace's links to the packages the update replaced point where they were: linked again - another
        // workspace's are, by its next install or link, or when it next loads Bit or its envs:
        // [`crate::install::heal_runtime_links`])
        if matches!(step, RuntimeStep::Updated) {
            if let Some(rt) = own_bit_core() {
                crate::install::link_missing_core_aspects(nm, &rt)?;
            }
        }
        return Ok(step);
    }
    Ok(RuntimeStep::Nothing)
}

/// Whether `p` is in ~/.bitx/runtime (a project bitx installs for itself)
fn within_runtime_dir(p: &Path) -> bool {
    let rt = runtime_dir();
    p.starts_with(&rt) || p.canonical().is_ok_and(|c| rt.canonical().is_ok_and(|r| c.starts_with(r)))
}

/// Bit's runtime, installed before bitx installed it from Bit's release lockfile ([`outdated`]), made the release's
/// tree in place: its install run again in its project with the lockfile, under its lock - only the packages that
/// differ are fetched (the store has the rest), the ones no longer used removed - while commands that need the runtime
/// wait on the lock (it's marked as being installed: [`INSTALLING_MARKER`]). Not while something uses it (a running
/// app, a build: [`crate::install::prune::in_use`]): deferred to a later install. A failed update leaves the runtime
/// as it was, still used.
pub fn update_in_place() -> Result<RuntimeStep> {
    let ver = crate::install::bit_runtime_version();
    let project = runtime_dir().join(bit_core_project());
    let what = format!("Bit {ver}'s runtime");
    let _lock = lock_project(&project, &what)?;
    // (what an update that was cut off - a killed process - set aside: back first)
    restore_set_aside(&project);
    // (updated, or removed, by the process this one waited for)
    let Some((_, id)) = release_lock(&ver) else { return Ok(RuntimeStep::Nothing) };
    if !bit_core_ready(&project.join("node_modules")) || install_in_progress(&project) || marked_with(&project, &id) {
        return Ok(RuntimeStep::Nothing);
    }
    if let Some(why) = crate::install::prune::in_use(&project) {
        crate::progress::log(&format!("Bit's runtime: not updated to the release's tree now: {why}"));
        return Ok(RuntimeStep::Deferred(why));
    }
    // (offline: the runtime stays as it is - an update that can't fetch would only fail)
    if let Some(why) = registry_unreachable(&project) {
        crate::progress::log(&format!("Bit's runtime: not updated to the release's tree now: {why}"));
        return Ok(RuntimeStep::Nothing);
    }
    let title = format!("· updating Bit's runtime to Bit {ver}'s release");
    announce_line(&title);
    std::fs::write(project.join(INSTALLING_MARKER), "")?;
    let _ = std::fs::remove_file(project.join(COMPLETE_MARKER));
    // installed again from the lockfile: bit.lock's versions (and the resolved cache's) would win over it - set aside,
    // never deleted, until the update succeeded (put back on any failure); one harmony checked again after
    let set_aside = set_aside_for_update(&project);
    let _ = std::fs::remove_file(project.join("node_modules").join(SINGLE_HARMONY_MARKER));
    let _ = std::fs::remove_file(project.join("node_modules").join(SINGLE_COPIES_MARKER));
    let made = set_aside
        .and_then(|()| install_bit_runtime(&project, &ver, &title))
        .and_then(|()| single_harmony(&project).context("Bit's runtime: one @teambit/harmony"))
        .and_then(|()| if bit_core_ready(&project.join("node_modules")) { Ok(()) } else { Err(anyhow!("the update finished without Bit's package or the React env")) });
    match &made {
        Ok(()) => discard_set_aside(&project),
        Err(_) => {
            // (a failed install changes nothing it didn't finish - its fetches come before any link - and what it
            // wrote of its own goes: the runtime is the one it was)
            let _ = std::fs::remove_file(project.join(crate::install::pnpm_lock::PNPM_LOCK));
            restore_set_aside(&project);
        }
    }
    std::fs::write(project.join(COMPLETE_MARKER), "")?;
    let _ = std::fs::remove_file(project.join(INSTALLING_MARKER));
    match made {
        Ok(()) => {
            mark_used(&project);
            crate::progress::log(&format!("Bit's runtime: updated to the release's tree ({id})"));
            Ok(RuntimeStep::Updated)
        }
        Err(e) => Err(e.context(format!("updating {what} in {}", project.display()))),
    }
}

/// The files an in-place update of Bit's runtime sets aside ([`update_in_place`]): its bit.lock and its resolved cache,
/// each as `<file>.pre-update`.
fn update_set_aside_files(project: &Path) -> [PathBuf; 2] {
    [project.join("bit.lock"), project.join("node_modules").join(crate::install::RESOLVED_CACHE)]
}

fn pre_update(file: &Path) -> PathBuf {
    file.with_file_name(format!("{}.pre-update", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
}

/// Renames the files [`update_set_aside_files`] names aside (a missing one: nothing to set aside)
fn set_aside_for_update(project: &Path) -> Result<()> {
    for f in update_set_aside_files(project) {
        if f.exists() {
            std::fs::rename(&f, pre_update(&f)).with_context(|| format!("setting {} aside", f.display()))?;
        }
    }
    Ok(())
}

/// Puts back what [`set_aside_for_update`] set aside, over whatever an install wrote in its place
fn restore_set_aside(project: &Path) {
    for f in update_set_aside_files(project) {
        let aside = pre_update(&f);
        if aside.exists() {
            if let Err(e) = std::fs::rename(&aside, &f) {
                crate::progress::log(&format!("Bit's runtime: putting {} back: {e}", f.display()));
            }
        }
    }
}

/// Removes what [`set_aside_for_update`] set aside: the update succeeded
fn discard_set_aside(project: &Path) {
    for f in update_set_aside_files(project) {
        let _ = std::fs::remove_file(pre_update(&f));
    }
}

/// Why the registries Bit's runtime installs from can't be reached now (None: they can) - each accepting a connection
/// within a few seconds, or the proxy npm and Bit are configured with accepting one when there is one (proxy-only
/// egress is online): an update isn't started offline.
pub(crate) fn registry_unreachable(project: &Path) -> Option<String> {
    let regs = Registries::load(project, crate::global_config::GlobalConfig::load().token());
    let mut urls = vec![regs.registry_for(crate::install::BIT_RUNTIME), regs.registry_for("typescript")];
    urls.dedup();
    let tls = crate::install::network::tls_config(regs.network());
    urls.into_iter().find_map(|url| {
        let proxy = regs.network().proxy_for(&url).map(|(p, _)| p.clone());
        let ok = match &proxy {
            Some(p) => reachable_through(&url, p, tls.clone()),
            None => reachable(&url),
        };
        (!ok).then(|| format!("{url} can't be reached{} (offline?)", if proxy.is_some() { " through the configured proxy" } else { "" }))
    })
}

/// Whether `url` can be reached through `proxy`: the proxy accepts a TCP connection (its name resolved) within a few
/// seconds - only that failing, or a connection to it failing, is offline. Then a HEAD through it, with npm's TLS
/// settings (`tls`: cafile, ca, strict-ssl - what install's clients trust), whose outcome is logged: any answer or
/// error past the connection to the proxy (a TLS-inspecting proxy whose CA isn't trusted here, a 407, a tunnel
/// refused, a slow registry) is the network being there.
fn reachable_through(url: &str, proxy: &str, tls: ureq::tls::TlsConfig) -> bool {
    if !reachable(proxy) {
        return false;
    }
    let Ok(p) = ureq::Proxy::new(proxy) else { return true };
    let agent: ureq::Agent = crate::diag::http::config_builder()
        .tls_config(tls)
        .proxy(Some(p))
        .timeout_resolve(Some(std::time::Duration::from_secs(3)))
        .timeout_connect(Some(std::time::Duration::from_secs(5)))
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .http_status_as_error(false)
        .build()
        .into();
    match agent.head(url).call() {
        Ok(r) => {
            crate::progress::log(&format!("offline check: {url} through the proxy: HTTP {}", r.status().as_u16()));
            true
        }
        // (the proxy itself couldn't be connected to after all)
        Err(e @ (ureq::Error::HostNotFound | ureq::Error::ConnectionFailed)) => {
            crate::progress::log(&format!("offline check: {url} through the proxy: {e}"));
            false
        }
        Err(e) => {
            crate::progress::log(&format!("offline check: {url} through the proxy: {e} (the proxy answered: online)"));
            true
        }
    }
}

/// Whether `url`'s host accepts a TCP connection within 3 s - its name resolved within 3 s too (a resolver that
/// doesn't answer offline would otherwise hold the command)
fn reachable(url: &str) -> bool {
    use std::net::ToSocketAddrs;
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host_port = host_port.rsplit_once('@').map_or(host_port, |(_, h)| h);
    let addr = if host_port.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { host_port.to_string() } else { format!("{host_port}:{}", if scheme == "http" { 80 } else { 443 }) };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(addr.to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
    });
    let Ok(Ok(addrs)) = rx.recv_timeout(std::time::Duration::from_secs(3)) else { return false };
    addrs.iter().any(|a| std::net::TcpStream::connect_timeout(a, std::time::Duration::from_secs(3)).is_ok())
}

/// Written in a workspace's node_modules by an install that wanted Bit's core aspects linked (components on envs and
/// aspects running on Bit's framework) while Bit's runtime wasn't on this machine: they're linked once it is.
pub const CORE_ASPECTS_PENDING: &str = ".bitx-core-aspects-pending";

/// The workspaces' node_modules waiting for Bit's core aspects ([`CORE_ASPECTS_PENDING`]), one per line
fn pending_list() -> PathBuf {
    runtime_dir().join(".core-aspects-pending")
}

/// Records that `nm` (a workspace's node_modules) wants Bit's core aspects linked, once Bit's runtime is installed:
/// the marker in it, and its path in ~/.bitx's list the runtime's first use goes through.
pub fn want_core_aspects(nm: &Path) -> Result<()> {
    std::fs::create_dir_all(nm)?;
    std::fs::write(nm.join(CORE_ASPECTS_PENDING), "")?;
    let list = pending_list();
    let line = nm.canonical().unwrap_or_else(|_| nm.to_path_buf()).to_string_lossy().into_owned();
    let current = std::fs::read_to_string(&list).unwrap_or_default();
    if !current.lines().any(|l| l == line) {
        std::fs::create_dir_all(runtime_dir())?;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&list)?;
        use std::io::Write;
        writeln!(f, "{line}")?;
    }
    Ok(())
}

/// The workspaces an install left waiting for Bit's core aspects ([`want_core_aspects`]): linked from `rt` (a
/// runtime's node_modules), each where nothing is in its place yet - an install put the workspace's own packages
/// there. Once per process; a workspace whose links fail stays on the list.
fn link_pending_core_aspects(rt: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let list = pending_list();
    if !list.exists() {
        return;
    }
    ONCE.call_once(|| {
        let Ok(text) = std::fs::read_to_string(&list) else { return };
        let mut left = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let nm = PathBuf::from(line);
            if !nm.join(CORE_ASPECTS_PENDING).exists() {
                continue;
            }
            match crate::install::link_missing_core_aspects(&nm, rt) {
                Ok(n) => {
                    let _ = std::fs::remove_file(nm.join(CORE_ASPECTS_PENDING));
                    crate::progress::log(&format!("Bit's runtime: linked {n} core aspects into {}", nm.display()));
                }
                Err(e) => {
                    crate::progress::log(&format!("Bit's runtime: linking core aspects into {}: {e:#}", nm.display()));
                    left.push(line.to_string());
                }
            }
        }
        let _ = if left.is_empty() { std::fs::remove_file(&list) } else { std::fs::write(&list, left.join("\n") + "\n") };
    });
}

/// [`single_harmony`] for bitx's own install of Bit's runtime when it's installed (a workspace links its Bit from there:
/// a build that runs it never asks [`bit_core`] for it). Failures are logged, the runtime stays as it is.
pub fn heal_installed_bit_core() {
    let project = runtime_dir().join(bit_core_project());
    if project.join("node_modules").join(crate::install::BIT_RUNTIME).join("package.json").exists() {
        if let Err(e) = single_harmony(&project) {
            crate::progress::log(&format!("Bit's runtime: one @teambit/harmony: {e:#}"));
        }
    }
}

/// Written in Bit's runtime once its packages all use its own `@teambit/harmony` (that version): checked once.
const SINGLE_HARMONY_MARKER: &str = ".bitx-single-harmony";

/// One `@teambit/harmony` in Bit's runtime: the version `@teambit/bit` itself depends on, for every package in it.
/// Bit's release bundle (what legacy runs) is installed with `"@teambit/harmony": "0.4.12"` overriding
/// every copy (the release's `pnpm config set overrides`, .circleci/config.yml); without it, UI packages of the
/// core aspects (`@teambit/ui-foundation.ui.menu`…) bring 0.4.6, and a component whose types reach both gets two
/// `SlotRegistry` and `Aspect` classes ("Types have separate declarations of a private property"). The override
/// goes into the runtime's workspace.jsonc for its future installs; packages an existing install linked to another
/// copy are relinked to Bit's (each link replaced whole: a running build may be reading the runtime).
/// Each other `@teambit` package gets one copy per version too ([`single_teambit_copies`]).
fn single_harmony(project: &Path) -> Result<()> {
    let nm = project.join("node_modules");
    single_teambit_copies(&nm)?;
    let own = nm.join("@teambit/harmony");
    let version = std::fs::read(own.join("package.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|p| p["version"].as_str().map(String::from));
    let Some(version) = version else { return Ok(()) };
    let marker = nm.join(SINGLE_HARMONY_MARKER);
    if std::fs::read_to_string(&marker).is_ok_and(|v| v == version) {
        return Ok(());
    }
    // the override, for the runtime's next install
    let config = project.join(crate::workspace::WORKSPACE_JSONC);
    if let Ok(src) = std::fs::read_to_string(&config) {
        let current = crate::workspace::jsonc::parse(&src).ok().and_then(|c| c["teambit.dependencies/dependency-resolver"]["overrides"]["@teambit/harmony"].as_str().map(String::from));
        if current.as_deref() != Some(version.as_str()) {
            let updated = crate::workspace::jsonc::set_string(&src, &["teambit.dependencies/dependency-resolver", "overrides", "@teambit/harmony"], &version)?;
            crate::workspace::jsonc::parse(&updated)?;
            std::fs::write(&config, updated)?;
        }
    }
    // the links an install made without it: each package's own, and the hidden hoist
    let target = crate::platform::canonicalize(&own)?;
    let pnpm = nm.join(".pnpm");
    let mut links: Vec<PathBuf> = vec![pnpm.join("node_modules/@teambit/harmony")];
    links.extend(std::fs::read_dir(&pnpm).into_iter().flatten().flatten().map(|e| e.path().join("node_modules/@teambit/harmony")));
    for link in links {
        let Ok(meta) = std::fs::symlink_metadata(&link) else { continue };
        // (harmony's own directory, in its own node, is the package itself)
        if !meta.file_type().is_symlink() || crate::platform::canonicalize(&link).is_ok_and(|t| t == target) {
            continue;
        }
        let parent = link.parent().and_then(|p| crate::platform::canonicalize(p).ok()).unwrap_or_else(|| nm.clone());
        relink_dir(&target, &parent, &link)?;
    }
    std::fs::write(marker, &version)?;
    Ok(())
}

/// Written in Bit's runtime once [`single_teambit_copies`] relinked its copies (the revision of that rule): checked
/// once. A runtime that had nothing to relink gets no marker - it's left exactly as it is.
const SINGLE_COPIES_MARKER: &str = ".bitx-single-teambit-copies";
const SINGLE_COPIES_REV: &str = "1";

/// One copy of each `@teambit` package version in Bit's runtime (`nm`, its node_modules): the one its root links.
/// Bit's release lockfile names a package's directory by its peers, and pnpm's peer cycles among the core aspects
/// (install → importer → component-writer → install…) give one version several directories
/// (`@teambit+generator@1.0.1259_…react@19.3.0`, `…_868f132a…`) that Bit's own packages link a mix of. Node loads
/// each as its own module, so one process holds several `Aspect` objects for one id: a Harmony built from an
/// app's aspect list (bit.cloud's `createHarmonyApp`) takes a dependency's from one copy while Bit's manifests
/// attached its runtime to another's - the dependency has no runtime there, and its dependent's provider gets
/// `null` (`Cannot read properties of null (reading 'registerOnComponentCreate')`). The directories differ only by
/// the name the peers gave them (their dependencies are the same versions), so every link to another copy of
/// the root's version is relinked to the root's. Another version is left alone; so is anything outside `@teambit`
/// (webpack's, Apollo's variants do resolve other dependencies).
fn single_teambit_copies(nm: &Path) -> Result<()> {
    let marker = nm.join(SINGLE_COPIES_MARKER);
    if std::fs::read_to_string(&marker).is_ok_and(|v| v == SINGLE_COPIES_REV) {
        return Ok(());
    }
    let version_of = |dir: &Path| std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|p| p["version"].as_str().map(String::from));
    // the root's copy of each package: name → (its directory, version)
    let mut own: std::collections::HashMap<String, (PathBuf, String)> = std::collections::HashMap::new();
    for e in std::fs::read_dir(nm.join("@teambit")).into_iter().flatten().flatten() {
        let Ok(dir) = crate::platform::canonicalize(e.path()) else { continue };
        if let Some(v) = version_of(&dir) {
            own.insert(e.file_name().to_string_lossy().into_owned(), (dir, v));
        }
    }
    if own.is_empty() {
        return Ok(());
    }
    // each package's own links, and the hidden hoist's
    let pnpm = nm.join(".pnpm");
    let mut relinked = 0usize;
    let mut scopes: Vec<PathBuf> = vec![pnpm.join("node_modules/@teambit")];
    scopes.extend(std::fs::read_dir(&pnpm).into_iter().flatten().flatten().map(|e| e.path().join("node_modules/@teambit")));
    for scope in scopes {
        for e in std::fs::read_dir(&scope).into_iter().flatten().flatten() {
            let Some((target, version)) = own.get(e.file_name().to_string_lossy().as_ref()) else { continue };
            let link = e.path();
            // (a package's own directory, in its own node, is the package itself)
            if !std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            let Ok(current) = crate::platform::canonicalize(&link) else { continue };
            if current == *target || version_of(&current).as_ref() != Some(version) {
                continue;
            }
            let parent = crate::platform::canonicalize(&scope).unwrap_or_else(|_| scope.clone());
            relink_dir(target, &parent, &link)?;
            relinked += 1;
        }
    }
    // (a runtime that already has one copy of each is left exactly as it is: no marker, checked again next time)
    if relinked > 0 {
        crate::progress::log(&format!("Bit's runtime: {relinked} links to another copy of a @teambit package version re-pointed at the root's copy"));
        std::fs::write(marker, SINGLE_COPIES_REV)?;
    }
    Ok(())
}

/// Replaces the link `link` (in the directory `parent`, canonical) with one to `target`: a new link renamed over it
/// on Unix, so a reader never finds it missing.
fn relink_dir(target: &Path, parent: &Path, link: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let tmp = link.with_file_name(format!(".harmony-{}", uuid::Uuid::new_v4().simple()));
        std::os::unix::fs::symlink(crate::platform::relative(parent, target), &tmp)?;
        std::fs::rename(&tmp, link)?;
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        crate::platform::link_dir(target, link)?;
    }
    Ok(())
}

/// Bit's runtime node_modules when it's installed already ([`bit_core_if_installed`]): for what's only offered when
/// it's there (the generator's own component-generator template).
pub fn installed_bit_core() -> Option<PathBuf> {
    bit_core_if_installed()
}

/// `~/.bitx/runtime`: the projects bitx installs for itself
pub fn runtime_dir() -> PathBuf {
    crate::platform::bitx_dir().join("runtime")
}

/// The directory names, under [`runtime_dir`], of the runtime projects this bitx uses: Bit's runtime (at the pinned
/// or `BITX_BIT_RUNTIME` version), the default preview and the core templates. Any other project there is an
/// earlier generation (an older default preview revision, another runtime version), which pruning removes.
pub fn current_projects() -> Vec<String> {
    vec![bit_core_project(), DEFAULT_PREVIEW_PROJECT.to_string(), generators_project()]
}

/// The kinds of project bitx installs into ~/.bitx/runtime, by name prefix (`bit-<version>`,
/// `default-preview-<version>[-<revision>]`, `generators-<version>[-<revision>]`)
pub const PROJECT_PREFIXES: &[&str] = &["bit-", "default-preview-", "generators-"];

fn bit_core_project() -> String {
    format!("bit-{}", crate::install::bit_runtime_version())
}

pub(crate) fn generators_project() -> String {
    format!("generators-{GENERATORS_VERSION}")
}

/// Written in a runtime project when this bitx finds it in use (at most once a day): how pruning tells an
/// earlier generation another bitx still uses from one nothing has used for days.
pub const LAST_USED_MARKER: &str = ".bitx-last-used";

/// How many times a runtime project's install is made when it fails on what can pass the next time (a registry
/// that didn't answer, a rate limit, a connection cut off) - the first try included.
const INSTALL_ATTEMPTS: u32 = 3;

/// Written in a runtime project first thing when bitx installs it, removed once [`COMPLETE_MARKER`] is written: a
/// project that has it and no completion marker is an install at work, or one that was interrupted.
pub const INSTALLING_MARKER: &str = ".bitx-installing";
/// Written in a runtime project last, once its install and its preparation finished and it's `ready`.
pub const COMPLETE_MARKER: &str = ".bitx-complete";

/// Whether `project` is complete: `ready`, and either marked complete or never marked as being installed (a project an
/// earlier bitx installed, before the markers - its install made it whole or failed, and `ready` tells which).
fn project_complete(project: &Path, ready: &dyn Fn(&Path) -> bool) -> bool {
    ready(project) && (project.join(COMPLETE_MARKER).exists() || !project.join(INSTALLING_MARKER).exists())
}

/// Whether an install of `project` is at work or was interrupted (it never finished: not to be used).
fn install_in_progress(project: &Path) -> bool {
    project.join(INSTALLING_MARKER).exists() && !project.join(COMPLETE_MARKER).exists()
}

/// `project` (a runtime project, `ready` when complete), installed when it isn't: once per machine, by one process
/// at a time, and never used half-installed.
///
/// - another bitx installing it at the same time (an IDE's and a terminal's, two workspaces' installs) is waited
///   for - a lock next to it, `<name>.lock` - and its install is used;
/// - the install is made in place, at its final path - the links it makes (absolute junctions on Windows, the
///   runtime's links into itself) must resolve where the project stays, so it is never installed elsewhere and moved:
///   [`INSTALLING_MARKER`] goes in first and [`COMPLETE_MARKER`] last, so an install that fails or is interrupted
///   never leaves a project that counts as installed, and what one left is removed whole before installing again;
/// - a failure that can pass on another try (the registry's: no answer in time, a rate limit, a server error) is
///   tried again from scratch after a growing pause - the packages already downloaded stay in the store;
/// - the error says what failed to install, where, and why (the install's own last lines).
fn ensure_project(
    project: &Path,
    what: &str,
    ready: &dyn Fn(&Path) -> bool,
    announce: &dyn Fn(),
    install: &dyn Fn(&Path) -> Result<()>,
    prepare: &dyn Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    if project_complete(project, ready) {
        mark_used(project);
        return Ok(project.to_path_buf());
    }
    let parent = project.parent().ok_or_else(|| anyhow!("{} has no parent directory", project.display()))?;
    let name = project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    std::fs::create_dir_all(parent).with_context(|| format!("installing {what}: creating {}", parent.display()))?;
    let _lock = lock_project(project, what)?;
    // (installed by the process this one waited for)
    if project_complete(project, ready) {
        mark_used(project);
        return Ok(project.to_path_buf());
    }
    announce();
    let mut attempt = 1;
    loop {
        // what an interrupted or failed install left (or an earlier bitx's incomplete one): moved aside whole, then
        // removed - the install starts from an empty directory
        if project.symlink_metadata().is_ok() {
            let aside = parent.join(format!("{name}.old-{}", uuid::Uuid::new_v4().simple()));
            std::fs::rename(project, &aside).with_context(|| format!("installing {what}: moving the incomplete {} aside", project.display()))?;
            // (a link to a project elsewhere: only the link goes)
            if std::fs::symlink_metadata(&aside).is_ok_and(|m| m.file_type().is_symlink()) || std::fs::read_link(&aside).is_ok() {
                crate::platform::remove_link(&aside);
            } else {
                let _ = std::fs::remove_dir_all(&aside);
            }
        }
        let made = std::fs::create_dir_all(project)
            .and_then(|()| std::fs::write(project.join(INSTALLING_MARKER), ""))
            .with_context(|| format!("creating {}", project.display()))
            .and_then(|()| install(project))
            .and_then(|()| prepare(project))
            .and_then(|()| if ready(project) { Ok(()) } else { Err(anyhow!("the install finished without every package {what} needs")) })
            .and_then(|()| std::fs::write(project.join(COMPLETE_MARKER), "").with_context(|| format!("marking {} complete", project.display())));
        match made {
            Ok(()) => {
                let _ = std::fs::remove_file(project.join(INSTALLING_MARKER));
                mark_used(project);
                // (still under its lock: the generations it replaces that nothing uses go now)
                crate::install::prune::remove_earlier_generations(project);
                return Ok(project.to_path_buf());
            }
            Err(e) => {
                let text = format!("{e:#}");
                // (a step stopped at its limit isn't tried again: it would wait as long again)
                // (a fetch summary is tried again for its transient failures only - its text names no HTTP status)
                let transient = match e.chain().find_map(|c| c.downcast_ref::<RuntimeFetchFailed>()) {
                    Some(f) => f.transient > 0,
                    None => crate::install::registry::transient(&text),
                };
                if attempt < INSTALL_ATTEMPTS && transient && e.downcast_ref::<StepStopped>().is_none() {
                    let wait = std::time::Duration::from_secs(2u64 << (attempt - 1));
                    crate::progress::log(&format!("installing {what} failed (attempt {attempt} of {INSTALL_ATTEMPTS}), trying again in {} s: {text}", wait.as_secs()));
                    std::thread::sleep(wait);
                    attempt += 1;
                    continue;
                }
                // (nothing left that looks installed: the next run starts over)
                let _ = std::fs::remove_dir_all(project);
                let tries = if attempt > 1 { format!(" ({attempt} attempts)") } else { String::new() };
                // (the cause kept as itself, not as text: a summary of the fetches that failed is shown as it is)
                return Err(e.context(format!("installing {what} into {} failed{tries}", project.display())));
            }
        }
    }
}

/// An exclusive lock on `<project>.lock` (flock on Unix, LockFileEx on Windows; released with the file, and by the
/// OS when the process dies): another process installing the same project is waited for - at most
/// [`lock_wait_limit`], logged with its pid every half minute. The holder writes its pid into the file.
fn lock_project(project: &Path, what: &str) -> Result<std::fs::File> {
    lock_project_within(project, what, lock_wait_limit())
}

/// [`lock_project`], waiting at most `limit`.
fn lock_project_within(project: &Path, what: &str, limit: std::time::Duration) -> Result<std::fs::File> {
    let path = project.with_file_name(format!("{}.lock", project.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).with_context(|| format!("installing {what}: locking {}", path.display()))?;
    // (one line that stays, the live line under it, when it has to wait; the wait and its holder in the log)
    let got = crate::diag::lock::flock(&f, &path, &format!("the runtime lock ({what})"), Some(limit), || announce_line(&format!("waiting for another bitx installing {what}")))
        .with_context(|| format!("installing {what}: locking {}", path.display()))?;
    if !got {
        let holder = crate::diag::lock::holder(&path).map(|p| format!("pid {p}")).unwrap_or_else(|| "pid unknown".into());
        return Err(anyhow!("installing {what}: another bitx ({holder}) has held {} for {} - let it finish (or stop it) and try again", path.display(), held_for(limit)));
    }
    Ok(f)
}

/// "15 minutes", "1 minute", "45 seconds" - how long a wait for a lock lasted.
fn held_for(d: std::time::Duration) -> String {
    let s = d.as_secs();
    let (n, unit) = if s >= 60 && s % 60 == 0 { (s / 60, "minute") } else { (s, "second") };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// How long a runtime install waits for another process installing the same project (`BITX_RUNTIME_LOCK_TIMEOUT`,
/// seconds; 15 minutes, as an install waits for another in its workspace).
fn lock_wait_limit() -> std::time::Duration {
    std::time::Duration::from_secs(std::env::var("BITX_RUNTIME_LOCK_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|n: &u64| *n > 0).unwrap_or(15 * 60))
}

/// [`LAST_USED_MARKER`] in `project`, rewritten when it's a day old (or missing).
fn mark_used(project: &Path) {
    let marker = project.join(LAST_USED_MARKER);
    let fresh = std::fs::metadata(&marker).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() < 24 * 60 * 60);
    if !fresh {
        let _ = std::fs::write(&marker, "");
    }
}

/// a bitx workspace with only `pkgs`, installed by this binary
fn install_project(project: &Path, what: &str, pkgs: &[String]) -> Result<()> {
    install_project_with(project, what, pkgs, &|_| {}, &|_| Ok(()))
}

/// [`install_project`], each line the install prints to stderr (its phases among them) given to `on_line` as it comes,
/// and `setup` run on the project once it's a workspace, before the install
fn install_project_with(project: &Path, what: &str, pkgs: &[String], on_line: &(dyn Fn(&str) + Sync), setup: &dyn Fn(&Path) -> Result<()>) -> Result<()> {
    std::fs::create_dir_all(project)?;
    let exe = std::env::current_exe()?;
    let log = super::console::get().log_path().and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let run = |args: &[String]| -> Result<()> {
        let mut child = std::process::Command::new(&exe);
        crate::program::pass_to(&mut child);
        child.args(args).current_dir(project);
        let limit = runtime_install_timeout();
        let (status, out, err) = run_streaming(&mut child, on_line, limit)?;
        let Some(status) = status else {
            return Err(anyhow::Error::new(StepStopped(format!("{BIT} {} didn't finish within {}s: stopped (BITX_RUNTIME_INSTALL_TIMEOUT sets the limit)", args.join(" "), limit.as_secs()))));
        };
        let text = format!("{out}{err}");
        if let Some(mut f) = log.as_ref() {
            use std::io::Write;
            let _ = f.write_all(text.as_bytes());
        }
        if status.success() {
            return Ok(());
        }
        // its whole output in the log; packages its registry didn't serve: one summary (the nested command's own
        // lines - its header, its "error: install failed" - are never shown inside the outer command's)
        crate::progress::log(&format!("{what}: {BIT} {} failed:\n{text}", args.join(" ")));
        if let Some(f) = RuntimeFetchFailed::from_output(&text, project, what) {
            return Err(anyhow::Error::new(f));
        }
        // why it failed (a registry that didn't answer…): its last lines, not only that it did
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("==> ") && !l.starts_with("error: ")).collect();
        let tail = lines[lines.len().saturating_sub(12)..].join("\n");
        Err(anyhow!("{BIT} {} failed:\n{tail}", args.join(" ")))
    };
    if !project.join(".bitmap").exists() {
        run(&["init".to_string()])?;
    }
    setup(project)?;
    let mut args = vec!["install".to_string()];
    args.extend(pkgs.iter().cloned());
    run(&args)
}

/// An install bitx runs for itself (Bit's runtime, the core templates, the default preview, a generator env) stopped
/// on packages it couldn't fetch: how many, of which kind, from where - one line for the user
/// ([`RuntimeFetchFailed::from_output`]), the install's own output in the log. Transient ones (the registry didn't
/// answer, or answered 5xx) are tried again ([`ensure_project`]); the rest are the registry's answer.
#[derive(Debug, PartialEq, Default)]
pub struct RuntimeFetchFailed {
    /// what was being installed ("Bit's runtime", "the core templates"…)
    pub what: String,
    /// the registry it installs from (a company registry, npm's, or bit.cloud's)
    pub registry: String,
    /// whether that is bit.cloud's own registry
    pub bit_cloud: bool,
    /// packages that couldn't be fetched, all kinds
    pub failed: usize,
    /// not on the registry, or not allowed there (404, 410, 401, 403, no version satisfying the range)
    pub not_found: usize,
    /// a tarball other than the one recorded (another integrity: Bit's release's are bit.cloud's)
    pub other_contents: usize,
    /// only versions too new for the minimum release age
    pub too_new: usize,
    /// the registry didn't answer, or answered with an error (timeouts, 5xx, 429): worth trying again
    pub transient: usize,
    /// of the transient ones, those the registry rate-limited (HTTP 429): named on their own - a registry (or the
    /// CDN in front of it) limiting this machine reads differently from one that doesn't answer
    pub rate_limited: usize,
}

impl RuntimeFetchFailed {
    /// The summary of a failed install's output (its "install failed: N packages couldn't be fetched", or its "✖ N
    /// failures", each package's line under it), None when it didn't stop on fetches. `project`: the install's, for
    /// its registry; `what`: what it installs.
    pub fn from_output(text: &str, project: &Path, what: &str) -> Option<Self> {
        let (registry, bit_cloud) = match crate::install::registry::not_bit_cloud(project) {
            Some(r) => (r, false),
            None => (crate::install::registry::bit_registry(), true),
        };
        Self::parse(text, what, registry, bit_cloud)
    }

    fn parse(text: &str, what: &str, registry: String, bit_cloud: bool) -> Option<Self> {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let fetched = lines.iter().position(|l| l.contains("install failed: ") && l.contains(" couldn't be fetched"));
        let (at, count) = match fetched {
            Some(at) => (at, lines[at].split("install failed: ").nth(1)?),
            None => {
                let at = lines.iter().position(|l| l.strip_prefix("✖ ").is_some_and(|r| r.ends_with(" failures") || r.ends_with(" failure")))?;
                (at, lines[at].strip_prefix("✖ ")?)
            }
        };
        let failed = count.split_whitespace().next()?.replace(',', "").parse().ok()?;
        let mut f = Self { what: what.to_string(), registry, bit_cloud, failed, ..Default::default() };
        for l in lines[at + 1..].iter().take_while(|l| !l.is_empty() && !l.starts_with("==> ") && !l.starts_with("error: ")) {
            if l.contains("integrity check failed") {
                f.other_contents += 1;
            } else if l.contains("only versions published in the last") {
                f.too_new += 1;
            } else if crate::install::registry::definitive(l) || l.contains("no published version satisfies") {
                f.not_found += 1;
            } else if crate::install::registry::transient(l) {
                f.transient += 1;
                if crate::install::registry::http_status(l) == Some(429) {
                    f.rate_limited += 1;
                }
            }
        }
        // (the network's alone: every one of them - downloads cut off at a host come as one summary, "couldn't reach
        // …", not a line each)
        let answered = f.not_found + f.other_contents + f.too_new;
        if answered == 0 && (f.transient > 0 || crate::install::registry::transient(&lines[at..].join("\n"))) {
            f.transient = f.failed;
        }
        Some(f)
    }
}

impl std::fmt::Display for RuntimeFetchFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut why = Vec::new();
        if self.not_found > 0 {
            why.push(format!("{} not found there", self.not_found));
        }
        if self.other_contents > 0 {
            why.push(format!("{} with other contents than the recorded ones", self.other_contents));
        }
        if self.too_new > 0 {
            why.push(format!("{} newer than the minimum release age allows", self.too_new));
        }
        if self.rate_limited > 0 {
            why.push(format!("{} rate-limited (HTTP 429)", self.rate_limited));
        }
        if self.transient > self.rate_limited {
            why.push(format!("{} not answered, or answered with an error", self.transient - self.rate_limited));
        }
        let classified = self.not_found + self.other_contents + self.too_new + self.transient;
        if classified > 0 && classified < self.failed {
            why.push(format!("{} other", self.failed - classified));
        }
        let why = if why.is_empty() { String::new() } else { format!(" ({})", why.join(", ")) };
        let plural = if self.failed == 1 { "package" } else { "packages" };
        write!(f, "{} couldn't be installed from {}: {} {plural} couldn't be fetched{why}", self.what, self.registry, self.failed)?;
        // what helps, by kind: packages the registry doesn't have (or has other bytes of) - what it has to proxy; a
        // registry that's unreachable or erroring - later
        if (self.not_found > 0 || self.other_contents > 0) && !self.bit_cloud {
            write!(f, " - {}", crate::install::registry::bit_cloud_scopes_hint(&self.registry))?;
        } else if self.rate_limited > 0 && self.rate_limited == classified {
            write!(f, " - the registry is rate-limiting this machine: try again later")?;
        } else if self.transient > 0 && self.transient == classified {
            write!(f, " - the registry is unreachable or erroring: try again later")?;
        }
        write!(f, "; see {} (the next command that needs it tries again)", crate::progress::log_path().display())
    }
}

impl std::error::Error for RuntimeFetchFailed {}

/// A runtime install step stopped at its time limit
#[derive(Debug)]
struct StepStopped(String);

impl std::fmt::Display for StepStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StepStopped {}

/// How long one runtime install step (`bitx init`, `bitx install` in the runtime's project) may run
/// (`BITX_RUNTIME_INSTALL_TIMEOUT`, seconds; 30 minutes): its own network requests are bounded, this bounds the rest
fn runtime_install_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(std::env::var("BITX_RUNTIME_INSTALL_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|n: &u64| *n > 0).unwrap_or(30 * 60))
}

/// Runs `cmd` (stdin closed), each stderr line given to `on_line` as it comes: its exit status (None when `limit`
/// passed first and it was killed), stdout and stderr. Once it exits, the output is what arrived within a moment: a
/// process it left running that inherited the pipes (a daemon a script started) is never waited on for EOF.
fn run_streaming(cmd: &mut std::process::Command, on_line: &(dyn Fn(&str) + Sync), limit: std::time::Duration) -> Result<(Option<std::process::ExitStatus>, String, String)> {
    use std::io::BufRead;
    use std::time::{Duration, Instant};
    // (its own tree: what the install starts goes with it at the limit, and with bitx)
    crate::children::own_tree(cmd);
    let mut child = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()?;
    crate::children::register_tree(&child);
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(child.stdout.is_none()));
    if let Some(mut o) = child.stdout.take() {
        let (out, done) = (out.clone(), out_done.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = std::io::Read::read(&mut o, &mut chunk) {
                if n == 0 {
                    break;
                }
                out.lock().unwrap().push_str(&String::from_utf8_lossy(&chunk[..n]));
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
    match child.stderr.take() {
        Some(e) => {
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(e).lines().map_while(|l| l.ok()) {
                    if tx.send(Some(line)).is_err() {
                        return;
                    }
                }
                let _ = tx.send(None);
            });
        }
        None => {
            let _ = tx.send(None);
        }
    }
    let mut err = String::new();
    let mut err_done = false;
    let take = |line: String, err: &mut String| {
        on_line(&line);
        err.push_str(&line);
        err.push('\n');
    };
    let started = Instant::now();
    let status = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(line)) => take(line, &mut err),
            Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => err_done = true,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if started.elapsed() >= limit {
            crate::children::kill_tree(&mut child);
            let _ = child.wait();
            break None;
        }
        if err_done {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    crate::children::unregister_tree(child.id());
    // what's left of the output, within a moment
    let grace = Instant::now() + Duration::from_secs(2);
    while !err_done {
        let Some(left) = grace.checked_duration_since(Instant::now()) else { break };
        match rx.recv_timeout(left) {
            Ok(Some(line)) => take(line, &mut err),
            Ok(None) | Err(_) => err_done = true,
        }
    }
    while !out_done.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = out.lock().unwrap().clone();
    Ok((status, out, err))
}

/// The preview modules registry the link files register with (what @teambit/preview.modules.preview-modules
/// does, without importing it): a Map on window the preview runtime reads
pub const PREVIEW_MODULES_JS: &str = r#"class PreviewModules extends Map {
  constructor(...args) {
    super(...args);
    this.onSet = new Set();
  }
  set(id, preview) {
    super.set(id, preview);
    this.onSet.forEach((callback) => callback());
    return this;
  }
  loadComponentPreviews(compId, previews) {
    Object.entries(previews).forEach(([previewName, moduleFile]) => {
      const preview = this.get(previewName);
      if (!preview) return;
      preview.componentMap[compId] = moduleFile;
    });
  }
}
function getPreviewModules() {
  if (typeof window !== 'undefined') {
    if (!window.__bit_preview_modules) window.__bit_preview_modules = new PreviewModules();
    return window.__bit_preview_modules;
  }
  return new PreviewModules();
}
export const PREVIEW_MODULES = getPreviewModules();
export function linkModules(previewName, previewModule) {
  PREVIEW_MODULES.set(previewName, previewModule);
}
"#;

/// TypeScript for the schema extractor: the workspace's (its newest 5.x), else a pinned one in the store
pub fn typescript(root: &Path) -> Option<PathBuf> {
    let direct = root.join("node_modules/typescript");
    if direct.join("package.json").exists() {
        return Some(direct);
    }
    let mut found: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(root.join("node_modules/.pnpm"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let ver = n.strip_prefix("typescript@")?.split('_').next()?.to_string();
            let parts: Vec<u64> = ver.split('.').map(|p| p.parse().unwrap_or(0)).collect();
            (parts.first() == Some(&5)).then(|| (parts, e.path().join("node_modules/typescript")))
        })
        .filter(|(_, p)| p.join("package.json").exists())
        .collect();
    found.sort();
    found.pop().map(|(_, p)| p).or_else(|| package_files(root, TYPESCRIPT).ok())
}

#[cfg(test)]
mod tests {
    /// A runtime install that stopped on fetches: one summary from its output - how many, why, from where, and what
    /// a company registry has to proxy - none for another failure
    #[test]
    fn a_failed_runtime_fetch_is_summed_up() {
        use super::RuntimeFetchFailed;
        let out = "==> bit install\n ✖ install failed: 3 packages couldn't be fetched - node_modules and bit.lock are unchanged\n   @teambit/a@1.0.0: http://127.0.0.1:4987/@teambit/a/-/a-1.0.0.tgz responded with HTTP 404 Not Found\n   @teambit/b@1.0.0: http://127.0.0.1:4987/@teambit%2Fb responded with HTTP 404 Not Found\n   @pnpm/network.agent@0.1.0: integrity check failed (expected sha512 b664…, got 46ea…, 15867 bytes)\n==> bit install · 2.0s\nerror: install failed: 3 packages couldn't be fetched\n";
        let f = RuntimeFetchFailed::parse(out, "Bit's runtime", "http://127.0.0.1:4987".into(), false).unwrap();
        assert_eq!((f.failed, f.not_found, f.other_contents, f.transient), (3, 2, 1, 0));
        let line = f.to_string();
        assert!(line.starts_with("Bit's runtime couldn't be installed from http://127.0.0.1:4987: 3 packages couldn't be fetched (2 not found there, 1 with other contents than the recorded ones) - http://127.0.0.1:4987 has to proxy https://node-registry.bit.cloud for @teambit, @bitdev, @bitdesign (and npm for the rest); see "), "{line}");
        assert!(!line.contains('\n'));
        let on_bit = RuntimeFetchFailed::parse(out, "Bit's runtime", crate::cloud_gate::BIT_REGISTRY.into(), true).unwrap().to_string();
        assert!(!on_bit.contains("has to proxy"), "{on_bit}");
        assert_eq!(RuntimeFetchFailed::parse("error: the registry didn't answer\n", "x", "x".into(), false), None);
        let section = "\n ✖ 2 failures\n   @teambit/x: http://r/@teambit%2Fx responded with HTTP 404 Not Found\n   @teambit/y@^1.0.0: no published version satisfies it\n";
        assert_eq!(RuntimeFetchFailed::parse(section, "x", "http://r".into(), false).map(|f| (f.failed, f.not_found)), Some((2, 2)));
    }

    /// A registry that didn't answer, or answered 5xx: counted as transient (so the install is tried again), named
    /// as such, and never "not found" or "has to proxy bit.cloud"; the project it was installing named
    #[test]
    fn a_transient_fetch_failure_is_tried_again_and_said_so() {
        use super::RuntimeFetchFailed;
        let out = " ✖ install failed: 2 packages couldn't be fetched - node_modules and bit.lock are unchanged\n   @teambit/a@1.0.0: http://r/@teambit/a/-/a-1.0.0.tgz responded with HTTP 503 Service Unavailable\n   @teambit/b@1.0.0: http://r/@teambit%2Fb: timed out reading the response\n";
        let f = RuntimeFetchFailed::parse(out, "the core templates", "http://r".into(), false).unwrap();
        assert_eq!((f.failed, f.not_found, f.transient), (2, 0, 2));
        let line = f.to_string();
        assert!(line.starts_with("the core templates couldn't be installed from http://r: 2 packages couldn't be fetched (2 not answered, or answered with an error) - the registry is unreachable or erroring: try again later; see "), "{line}");
        assert!(!line.contains("has to proxy") && !line.contains("not found"), "{line}");
        // (one summary line for downloads cut off at a host: the network's)
        let cut = " ✖ install failed: 40 packages couldn't be fetched - node_modules and bit.lock are unchanged\n   every download from r was cut off: connection refused\n";
        assert_eq!(RuntimeFetchFailed::parse(cut, "x", "http://r".into(), false).map(|f| f.transient), Some(40));
    }

    /// A registry that rate-limited the install (HTTP 429): still transient (tried again), but counted on its own in
    /// the one line - not lumped with the requests nothing answered
    #[test]
    fn a_rate_limited_fetch_is_counted_apart_from_no_answer() {
        use super::RuntimeFetchFailed;
        let out = " ✖ install failed: 3 packages couldn't be fetched - node_modules and bit.lock are unchanged\n   @teambit/a@1.0.0: http://r/@teambit%2Fa responded with HTTP 429 Too Many Requests (retry after 2 s)\n   @teambit/b@1.0.0: http://r/@teambit%2Fb responded with HTTP 429 Too Many Requests\n   @teambit/c@1.0.0: http://r/@teambit%2Fc: timed out reading the response\n";
        let f = RuntimeFetchFailed::parse(out, "the core templates", "http://r".into(), false).unwrap();
        assert_eq!((f.failed, f.not_found, f.transient, f.rate_limited), (3, 0, 3, 2));
        let line = f.to_string();
        assert!(line.starts_with("the core templates couldn't be installed from http://r: 3 packages couldn't be fetched (2 rate-limited (HTTP 429), 1 not answered, or answered with an error) - the registry is unreachable or erroring: try again later; see "), "{line}");
        // (all of them rate-limited: said so)
        let limited = " ✖ install failed: 1 package couldn't be fetched - node_modules and bit.lock are unchanged\n   @teambit/a@1.0.0: http://r/@teambit%2Fa responded with HTTP 429 Too Many Requests\n";
        let line = RuntimeFetchFailed::parse(limited, "x", "http://r".into(), false).unwrap().to_string();
        assert!(line.contains("(1 rate-limited (HTTP 429)) - the registry is rate-limiting this machine: try again later; see "), "{line}");
        assert!(!line.contains("not answered"), "{line}");
    }
    /// A child that exits leaving a process behind holding its pipes is done when it exits, not when that process
    /// closes them; one that never exits is stopped at the limit.
    #[cfg(unix)]
    #[test]
    fn a_runtime_install_step_never_waits_past_its_child() {
        use std::time::{Duration, Instant};
        let lines = std::sync::Mutex::new(Vec::new());
        let on_line = |l: &str| lines.lock().unwrap().push(l.to_string());
        let started = Instant::now();
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "echo out; echo phase >&2; sleep 60 & exit 0"]);
        let (status, out, err) = super::run_streaming(&mut cmd, &on_line, Duration::from_secs(30)).unwrap();
        assert!(status.is_some_and(|s| s.success()));
        assert!(started.elapsed() < Duration::from_secs(10), "waited {:?}", started.elapsed());
        assert_eq!((out.as_str(), err.as_str()), ("out\n", "phase\n"));
        assert_eq!(*lines.lock().unwrap(), vec!["phase".to_string()]);
        let started = Instant::now();
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "exec sleep 60"]);
        let (status, _, _) = super::run_streaming(&mut cmd, &|_| {}, Duration::from_secs(1)).unwrap();
        assert!(status.is_none());
        assert!(started.elapsed() < Duration::from_secs(10), "waited {:?}", started.elapsed());
        // stopped at the limit with what it started
        let pid_file = std::env::temp_dir().join(format!("bitx-runtime-step-{}", std::process::id()));
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", &format!("sleep 60 & echo $! > '{}'; wait", pid_file.display())]);
        let (status, _, _) = super::run_streaming(&mut cmd, &|_| {}, Duration::from_secs(1)).unwrap();
        assert!(status.is_none());
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let _ = std::fs::remove_file(&pid_file);
        std::thread::sleep(Duration::from_millis(200));
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the step's sleep (pid {pid}) outlived it");
    }

    /// Another process holding a runtime project's lock is waited for, not forever: past the limit the wait fails,
    /// naming the holder's pid (which the holder writes into the lock file).
    #[test]
    fn a_held_runtime_lock_is_waited_for_a_bounded_time() {
        assert_eq!(super::held_for(std::time::Duration::from_secs(15 * 60)), "15 minutes");
        assert_eq!(super::held_for(std::time::Duration::from_secs(45)), "45 seconds");
        let dir = std::env::temp_dir().join(format!("bitx-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("some-runtime");
        let held = super::lock_project(&project, "a test runtime").unwrap();
        // (the holder's pid, for whoever waits - but Windows locks the file's bytes: no one reads it there)
        if !cfg!(windows) {
            assert_eq!(std::fs::read_to_string(dir.join("some-runtime.lock")).unwrap().trim(), std::process::id().to_string());
        }
        // (the limit as a parameter: an environment variable would reach every other test of this process)
        let started = std::time::Instant::now();
        let e = super::lock_project_within(&project, "a test runtime", std::time::Duration::from_secs(1)).unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
        let msg = format!("{e:#}");
        assert!(msg.contains("for 1 second -"), "{msg}");
        // (Windows locks the file's bytes: the waiter can't read the pid there)
        assert!(msg.contains("has held") && (cfg!(windows) || msg.contains(&format!("pid {}", std::process::id()))), "{msg}");
        drop(held);
        assert!(super::lock_project(&project, "a test runtime").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A proxy that answers (here: tunnels, then speaks garbage - as a TLS-inspecting proxy whose CA this machine
    /// doesn't trust looks) is online: only failing to connect to the proxy is offline.
    #[test]
    fn a_proxy_that_answers_is_online_whatever_its_tls() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
                let _ = c.write_all(b"HTTP/1.1 200 Connection established\r\n\r\nnot a TLS handshake at all\r\n");
            }
        });
        let tls = ureq::tls::TlsConfig::builder().build();
        assert!(reachable_through("https://registry.example.invalid/", &format!("http://127.0.0.1:{port}"), tls.clone()));
        // a proxy nothing listens on: offline
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        assert!(!reachable_through("https://registry.example.invalid/", &format!("http://127.0.0.1:{closed_port}"), tls));
    }

    /// A registry with a self-signed certificate (its CA only in .npmrc's cafile) is online: the check is a
    /// connection, not a TLS handshake with the system's roots.
    #[test]
    fn a_registry_with_its_own_ca_is_online() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("bitx-offline-check-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join(".npmrc"), format!("registry=https://127.0.0.1:{port}/\n@teambit:registry=https://127.0.0.1:{port}/\ncafile=/nonexistent/corp-ca.pem\n")).unwrap();
        std::thread::spawn(move || for _c in l.incoming() {});
        assert_eq!(registry_unreachable(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    /// The default preview's React: one version for react and react-dom, at the major the prebuilt preview
    /// runtime's inline jsx-runtime creates elements for; its ~/.bitx install named by the package version.
    #[test]
    fn default_preview_host() {
        let pinned = |name: &str| DEFAULT_PREVIEW_HOST.iter().find_map(|s| s.strip_prefix(&format!("{name}@"))).unwrap_or_else(|| panic!("{name} is pinned"));
        assert_eq!(pinned("react"), pinned("react-dom"));
        assert!(pinned("react").starts_with("19."), "the preview runtime's elements are React 19's");
        assert!(DEFAULT_PREVIEW_PROJECT.starts_with(&format!("default-preview-{}-", DEFAULT_PREVIEW.1)));
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-runtime-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A stand-in install: the project's one package, after `delay` (an install takes a while)
    fn fake_install(dir: &Path, delay: std::time::Duration) -> Result<()> {
        std::thread::sleep(delay);
        std::fs::create_dir_all(dir.join("node_modules/pkg"))?;
        std::fs::write(dir.join("node_modules/pkg/package.json"), "{}")?;
        Ok(())
    }

    fn pkg_ready(p: &Path) -> bool {
        p.join("node_modules/pkg/package.json").exists()
    }

    /// The embedded release lockfile is Bit's release bundle's, for the pinned version: Bit itself at its root, the
    /// release's own overrides (one harmony), and the versions it shipped.
    #[test]
    fn the_release_lock_is_the_pinned_bits() {
        assert_eq!(RELEASE_LOCK.0, crate::install::bit_runtime_version());
        let mut text = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(RELEASE_LOCK.1), &mut text).unwrap();
        assert!(text.contains(&format!("'@teambit/bit':\n        specifier: {0}\n        version: {0}", RELEASE_LOCK.0)), "Bit {} at the root", RELEASE_LOCK.0);
        assert!(text.contains("'@teambit/harmony': 0.4.12"));
        assert!(text.contains("junit-report-builder@3.2.1:"));
        let dir = scratch("release-lock");
        std::fs::write(dir.join(crate::install::pnpm_lock::PNPM_LOCK), &text).unwrap();
        let seeded = crate::install::pnpm_lock::seed(&dir).unwrap();
        assert!(seeded["resolved"].as_object().unwrap().len() > 3000);
        assert!(seeded["resolved"].as_object().unwrap().contains_key("junit-report-builder@3.2.1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Bitx processes asking for the same runtime project at once (an IDE's and a terminal's): one installs it, the
    /// others wait for it and use its install - never two installs into one directory, never a half-installed one
    /// seen. (Threads stand in for processes: the lock is a file lock, held per open file.)
    #[test]
    fn concurrent_installers_install_once() {
        let rt = scratch("concurrent");
        let project = rt.join("default-preview-9.9.9");
        let installs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handles: Vec<_> = (0..6)
            .map(|_| {
                let (project, installs) = (project.clone(), installs.clone());
                std::thread::spawn(move || {
                    let install = |tmp: &Path| {
                        installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        // (no other install sees the project before it's complete)
                        assert!(!tmp.exists() || !pkg_ready(tmp));
                        fake_install(tmp, std::time::Duration::from_millis(300))
                    };
                    ensure_project(&project, "the test project", &pkg_ready, &|| {}, &install, &|_| Ok(())).unwrap()
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), project);
        }
        assert_eq!(installs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(pkg_ready(&project) && project.join(LAST_USED_MARKER).exists());
        // nothing left next to it but its lock
        let names: Vec<String> = std::fs::read_dir(&rt).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        std::fs::remove_dir_all(&rt).unwrap();
    }

    /// A first install that fails on the registry (a 503, a timeout) is tried again in a fresh directory and
    /// succeeds; one that fails on what won't change (a package that doesn't exist) fails at once, saying what
    /// didn't install, where, and why - and leaves nothing that looks installed.
    #[test]
    fn a_transient_failure_is_retried_and_a_lasting_one_explained() {
        let rt = scratch("retry");
        let project = rt.join("bit-9.9.9");
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let flaky = |tmp: &Path| {
            if tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                // part of it installed, then the registry gave out
                std::fs::create_dir_all(tmp.join("node_modules/half")).unwrap();
                return Err(anyhow!("bitx install @teambit/bit@9.9.9 failed:\nhttps://registry.npmjs.org/@teambit%2Fx responded with HTTP 503"));
            }
            fake_install(tmp, std::time::Duration::ZERO)
        };
        let started = std::time::Instant::now();
        ensure_project(&project, "Bit 9.9.9's runtime", &pkg_ready, &|| {}, &flaky, &|_| Ok(())).unwrap();
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(started.elapsed() >= std::time::Duration::from_secs(2), "a pause before the retry");
        assert!(pkg_ready(&project) && !project.join("node_modules/half").exists());

        let other = rt.join("generators-9.9.9");
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let missing = |_: &Path| {
            tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(anyhow!("bitx install x failed:\n@bitdev/x@9: HTTP 404 Not Found"))
        };
        let err = format!("{:#}", ensure_project(&other, "the core templates", &pkg_ready, &|| {}, &missing, &|_| Ok(())).unwrap_err());
        assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(err.contains("installing the core templates into") && err.contains("generators-9.9.9") && err.contains("HTTP 404"), "{err}");
        assert!(!other.exists());
        assert!(std::fs::read_dir(&rt).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".tmp-")));
        std::fs::remove_dir_all(&rt).unwrap();
    }

    /// Every link (symlink, junction) under `dir` that doesn't resolve to a path inside `within`
    fn links_escaping(dir: &Path, within: &Path) -> Vec<PathBuf> {
        let within = crate::platform::canonicalize(within).unwrap();
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            let link = std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) || std::fs::read_link(&p).is_ok();
            if link {
                if !crate::platform::canonicalize(&p).is_ok_and(|t| t.starts_with(&within)) {
                    out.push(p);
                }
            } else if p.is_dir() {
                out.extend(links_escaping(&p, &within));
            }
        }
        out
    }

    /// The links an install makes inside the project - absolute ones too, as every directory link on Windows is (a
    /// junction) - resolve inside the finished project: it's installed where it stays, never moved after (a project
    /// installed in a temporary directory and renamed kept junctions into the gone directory: the core templates
    /// didn't load on Windows, "Cannot find module").
    #[test]
    fn links_made_by_the_install_resolve_in_the_finished_project() {
        let rt = scratch("links");
        let project = rt.join("generators-9.9.9");
        let install = |dir: &Path| {
            let real = dir.join("node_modules/.pnpm/pkg@1.0.0/node_modules/pkg");
            std::fs::create_dir_all(&real)?;
            std::fs::write(real.join("package.json"), "{}")?;
            crate::platform::link_dir_absolute(&real, &dir.join("node_modules/pkg"))?;
            crate::platform::link_dir(&real, &dir.join("node_modules/.pnpm/node_modules/pkg"))?;
            Ok(())
        };
        ensure_project(&project, "the test project", &pkg_ready, &|| {}, &install, &|_| Ok(())).unwrap();
        assert!(pkg_ready(&project), "the package resolves through its link");
        assert_eq!(links_escaping(&project, &project), Vec::<PathBuf>::new());
        std::fs::remove_dir_all(&rt).unwrap();
    }

    /// An install that was interrupted (marked as being installed, never marked complete) isn't used, even when what
    /// `ready` checks is there: it's installed again. A project an earlier bitx installed (no markers at all) that is
    /// ready is used as it is.
    #[test]
    fn an_interrupted_install_is_redone_and_an_earlier_one_kept() {
        let rt = scratch("markers");
        let interrupted = rt.join("bit-9.9.9");
        fake_install(&interrupted, std::time::Duration::ZERO).unwrap();
        std::fs::write(interrupted.join(INSTALLING_MARKER), "").unwrap();
        std::fs::write(interrupted.join("leftover"), "").unwrap();
        assert!(install_in_progress(&interrupted));
        let installs = std::sync::atomic::AtomicUsize::new(0);
        let install = |dir: &Path| {
            installs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            fake_install(dir, std::time::Duration::ZERO)
        };
        ensure_project(&interrupted, "the test project", &pkg_ready, &|| {}, &install, &|_| Ok(())).unwrap();
        assert_eq!(installs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!interrupted.join("leftover").exists() && interrupted.join(COMPLETE_MARKER).exists() && !interrupted.join(INSTALLING_MARKER).exists());
        assert!(!install_in_progress(&interrupted));

        let earlier = rt.join("default-preview-9.9.9");
        fake_install(&earlier, std::time::Duration::ZERO).unwrap();
        ensure_project(&earlier, "the test project", &pkg_ready, &|| {}, &install, &|_| Ok(())).unwrap();
        assert_eq!(installs.load(std::sync::atomic::Ordering::SeqCst), 1, "a complete earlier install isn't redone");
        std::fs::remove_dir_all(&rt).unwrap();
    }

    /// What an earlier bitx left incomplete in the project's place (an install that was interrupted, made in place)
    /// is replaced whole by a complete install.
    #[test]
    fn an_incomplete_project_is_replaced() {
        let rt = scratch("incomplete");
        let project = rt.join("default-preview-9.9.9");
        std::fs::create_dir_all(project.join("node_modules/.pnpm/leftover")).unwrap();
        ensure_project(&project, "the test project", &pkg_ready, &|| {}, &|tmp| fake_install(tmp, std::time::Duration::ZERO), &|_| Ok(())).unwrap();
        assert!(pkg_ready(&project) && !project.join("node_modules/.pnpm/leftover").exists());
        std::fs::remove_dir_all(&rt).unwrap();
    }

    /// A runtime installed without the harmony override: a UI package linked to harmony 0.4.6 next to Bit's 0.4.12
    /// (two `SlotRegistry` classes in one type check). Healed once: every link goes to Bit's copy, the override is
    /// recorded for the runtime's next install, and harmony's own directories stay.
    #[cfg(unix)]
    #[test]
    fn the_runtime_has_one_harmony() {
        use std::os::unix::fs::symlink;
        let project = std::env::temp_dir().join(format!("bitx-runtime-harmony-{}", uuid::Uuid::new_v4().simple()));
        let pnpm = project.join("node_modules/.pnpm");
        let harmony = |v: &str| {
            let d = pnpm.join(format!("@teambit+harmony@{v}/node_modules/@teambit/harmony"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("package.json"), format!(r#"{{"name":"@teambit/harmony","version":"{v}"}}"#)).unwrap();
        };
        harmony("0.4.12");
        harmony("0.4.6");
        std::fs::create_dir_all(project.join("node_modules/@teambit")).unwrap();
        symlink("../.pnpm/@teambit+harmony@0.4.12/node_modules/@teambit/harmony", project.join("node_modules/@teambit/harmony")).unwrap();
        let menu = pnpm.join("@teambit+ui-foundation.ui.menu@0.0.502/node_modules/@teambit");
        std::fs::create_dir_all(&menu).unwrap();
        symlink("../../../@teambit+harmony@0.4.6/node_modules/@teambit/harmony", menu.join("harmony")).unwrap();
        std::fs::write(project.join(crate::workspace::WORKSPACE_JSONC), "{\n  \"teambit.dependencies/dependency-resolver\": {}\n}\n").unwrap();

        single_harmony(&project).unwrap();
        let version = |p: &Path| -> String {
            let pj: serde_json::Value = serde_json::from_slice(&std::fs::read(p.join("package.json")).unwrap()).unwrap();
            pj["version"].as_str().unwrap().to_string()
        };
        assert_eq!(version(&menu.join("harmony")), "0.4.12");
        assert!(std::fs::read_link(menu.join("harmony")).unwrap().is_relative());
        assert_eq!(version(&pnpm.join("@teambit+harmony@0.4.6/node_modules/@teambit/harmony")), "0.4.6", "a package directory is never replaced");
        let config = crate::workspace::jsonc::parse(&std::fs::read_to_string(project.join(crate::workspace::WORKSPACE_JSONC)).unwrap()).unwrap();
        assert_eq!(config["teambit.dependencies/dependency-resolver"]["overrides"]["@teambit/harmony"], "0.4.12");
        assert_eq!(std::fs::read_to_string(project.join("node_modules").join(SINGLE_HARMONY_MARKER)).unwrap(), "0.4.12");
        // (healed once: a link changed after is left alone)
        std::fs::remove_file(menu.join("harmony")).unwrap();
        symlink("../../../@teambit+harmony@0.4.6/node_modules/@teambit/harmony", menu.join("harmony")).unwrap();
        single_harmony(&project).unwrap();
        assert_eq!(version(&menu.join("harmony")), "0.4.6");
        std::fs::remove_dir_all(&project).unwrap();
    }

    /// Bit's release lockfile in place: one `@teambit/generator` version in two directories named by their peers,
    /// Bit's root linking one and a peer cycle's `install` the other. Every link to the root's version goes to the
    /// root's copy; another version, and a package's own directory, stay.
    #[cfg(unix)]
    #[test]
    fn the_runtime_has_one_copy_of_each_teambit_version() {
        use std::os::unix::fs::symlink;
        let project = std::env::temp_dir().join(format!("bitx-runtime-copies-{}", uuid::Uuid::new_v4().simple()));
        let nm = project.join("node_modules");
        let pnpm = nm.join(".pnpm");
        let package = |dir: &str, name: &str, v: &str| {
            let d = pnpm.join(dir).join("node_modules/@teambit").join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("package.json"), format!(r#"{{"name":"@teambit/{name}","version":"{v}"}}"#)).unwrap();
        };
        package("@teambit+generator@1.0.1259_@teambit+legacy@2.1.0_react@19.3.0", "generator", "1.0.1259");
        package("@teambit+generator@1.0.1259_@teambit+legacy@2.1.0_868f132a", "generator", "1.0.1259");
        package("@teambit+generator@1.0.1200", "generator", "1.0.1200");
        package("@teambit+install@1.0.1258_7018579e", "install", "1.0.1258");
        package("@teambit+old@1.0.0", "old", "1.0.0");
        std::fs::create_dir_all(nm.join("@teambit")).unwrap();
        symlink("../.pnpm/@teambit+generator@1.0.1259_@teambit+legacy@2.1.0_react@19.3.0/node_modules/@teambit/generator", nm.join("@teambit/generator")).unwrap();
        let cycle = pnpm.join("@teambit+install@1.0.1258_7018579e/node_modules/@teambit");
        symlink("../../../@teambit+generator@1.0.1259_@teambit+legacy@2.1.0_868f132a/node_modules/@teambit/generator", cycle.join("generator")).unwrap();
        let old = pnpm.join("@teambit+old@1.0.0/node_modules/@teambit");
        symlink("../../../@teambit+generator@1.0.1200/node_modules/@teambit/generator", old.join("generator")).unwrap();

        single_teambit_copies(&nm).unwrap();
        let root = crate::platform::canonicalize(nm.join("@teambit/generator")).unwrap();
        assert_eq!(crate::platform::canonicalize(cycle.join("generator")).unwrap(), root);
        assert!(std::fs::read_link(cycle.join("generator")).unwrap().is_relative());
        let kept = crate::platform::canonicalize(old.join("generator")).unwrap();
        assert!(kept.to_string_lossy().contains("@teambit+generator@1.0.1200"), "another version stays");
        assert!(!std::fs::symlink_metadata(pnpm.join("@teambit+generator@1.0.1259_@teambit+legacy@2.1.0_868f132a/node_modules/@teambit/generator")).unwrap().file_type().is_symlink(), "a package directory is never replaced");
        assert_eq!(std::fs::read_to_string(nm.join(SINGLE_COPIES_MARKER)).unwrap(), SINGLE_COPIES_REV);
        // (a runtime with nothing to relink is left exactly as it is: no marker)
        std::fs::remove_file(nm.join(SINGLE_COPIES_MARKER)).unwrap();
        single_teambit_copies(&nm).unwrap();
        assert!(!nm.join(SINGLE_COPIES_MARKER).exists());
        std::fs::remove_dir_all(&project).unwrap();
    }
}
