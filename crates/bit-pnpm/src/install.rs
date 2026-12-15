//! pnpm 12's engine, run in process for `bitx install` when workspace.jsonc asks for pnpm. Ported from pnpm's
//! `pnpm/crates/napi` install (MIT, github.com/pnpm/pnpm, rev 6b5b8ac53a): the Rust behind the binding Bit
//! uses, called directly - the same in-memory projects and options, without the Node layer, JS hooks or renderer.

mod options;
pub(super) mod overlay;
mod validation;

pub use options::{
    InstallOptions, NetworkConfigInput, NodeApiProject, PackageExtensionInput, ProxyConfigInput,
};
pub(crate) use overlay::install_http_client;

use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use indexmap::IndexMap;
use pnpm_hooks::PnpmfileHooks;
use pnpm_lockfile::{LazyLockfile, MaybeLazyLockfile};
use pnpm_network::{NoProxySetting, ProxyConfig, ThrottledClient, TlsConfig};
use pnpm_package_manager::{
    DepsRequiringBuildSink, Install, ProjectMutation, RebuildOptions, ResolvedPackages,
    UpdateSeedPolicy,
};
use pnpm_package_manifest::{DependencyGroup, PackageManifest};
use pnpm_tarball::MemCache;

use crate::{
    config::{ConfigOverlay, resolve_config},
    engine_error,
    error::{invalid_manifest_error, to_engine_error, unsupported_option_error},
};

/// Run the install: the projects in memory, pnpm's engine resolving, fetching and linking. On its own thread
/// with a large stack, like pacquet's CLI (the synchronous install chain is deep).
pub fn install(options: InstallOptions) -> engine_error::Result<String> {
    pnpm_package_manager::configure_rayon_pool();
    crate::log::begin();
    let started = std::time::Instant::now();
    let result = std::thread::Builder::new()
        .name("bitx-pnpm-install".to_string())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || run_install_inner(&options, None, EngineMode::Install(None)))
        .map_err(|error| {
            engine_error::Error::from_reason(format!("failed to spawn install thread: {error}"))
        })?
        .join()
        .map_err(|_| engine_error::Error::from_reason("install worker thread panicked"))
        .and_then(|r| r);
    crate::log::end(started.elapsed(), result.is_ok());
    result
}

/// Which engine operation [`run_install_inner`] performs. Every mode shares
/// the same `State` / `Install` construction. The mode selects the
/// fresh-resolve (`install`) versus frozen rebuild path, and carries the
/// per-mode payload the engine needs.
#[allow(dead_code)] // Rebuild and PeerIssues: engine modes not wired to a command yet
enum EngineMode {
    /// Plain install, with the out-slot for `returnListOfDepsRequiringBuild`
    /// when the embedder asked for the list.
    Install(Option<DepsRequiringBuildSink>),
    Rebuild(RebuildOptions),
    /// Peer-issue query: a `dry_run` fresh resolve that writes nothing
    /// and collects the per-importer peer-dependency issues into the
    /// sink. Mirrors v11's `getPeerDependencyIssues` (`dryRun: true`,
    /// `forceFullResolution: true`).
    PeerIssues(pnpm_package_manager::PeerIssuesSink),
}

impl EngineMode {
    /// A peer-issue query exists to resolve, so it never takes a
    /// repeat-install short-circuit. An install takes them: the
    /// workspace-state check compares the caller's in-memory manifests by
    /// content (see [`InstallShape::configure`]), and the post-verification
    /// "nothing to materialize" return works from the lockfile alone.
    fn disable_optimistic_repeat_install(&self) -> bool {
        matches!(self, Self::PeerIssues(_))
    }

    fn peer_issues_sink(&self) -> Option<pnpm_package_manager::PeerIssuesSink> {
        match self {
            Self::PeerIssues(sink) => Some(Arc::clone(sink)),
            Self::Install(_) | Self::Rebuild(_) => None,
        }
    }

    fn deps_requiring_build_sink(&self) -> Option<DepsRequiringBuildSink> {
        match self {
            Self::Install(sink) => sink.as_ref().map(Arc::clone),
            Self::Rebuild(_) | Self::PeerIssues(_) => None,
        }
    }
}

/// The install-shape decisions the engine mode and the caller's options
/// settle between them.
struct InstallShape {
    lockfile_only: bool,
    frozen_lockfile: bool,
    prefer_frozen_lockfile: Option<bool>,
    update_seed_policy: UpdateSeedPolicy,
    mutation: ProjectMutation,
}

impl InstallShape {
    fn new(options: &InstallOptions, mode: &EngineMode) -> Self {
        let ignore_package_manifest = ignores_package_manifest(options, mode);
        let update_requested = updates_everything(options, mode, ignore_package_manifest);
        InstallShape {
            lockfile_only: is_lockfile_only(options, mode, ignore_package_manifest),
            frozen_lockfile: is_frozen(options, mode, update_requested, ignore_package_manifest),
            prefer_frozen_lockfile: prefers_frozen(options, mode, update_requested),
            update_seed_policy: if update_requested {
                UpdateSeedPolicy::drop_all()
            } else {
                UpdateSeedPolicy::KeepAll
            },
            mutation: project_mutation(mode, ignore_package_manifest),
        }
    }
    /// In-memory manifests are checked by content, never by mtime. Peer
    /// queries resolve without writes and report through their dedicated
    /// sink.
    fn configure<'a>(
        self,
        install: Install<'a, Vec<DependencyGroup>>,
        options: &InstallOptions,
        mode: &EngineMode,
        pnpmfile_hook: Option<Arc<dyn PnpmfileHooks>>,
        lockfile_path: &'a Path,
    ) -> Install<'a, Vec<DependencyGroup>> {
        Install {
            lockfile_policy: pnpm_package_manager::InstallLockfilePolicy {
                frozen: self.frozen_lockfile,
                prefer_frozen: self.prefer_frozen_lockfile,
                ignore_manifest_check: options.ignore_package_manifest == Some(true),
                disable_optimistic_repeat: mode.disable_optimistic_repeat_install(),
                // The repeat-install fast path keys off `package.json` mtimes
                // by default. NAPI installs use caller-supplied manifests
                // that can change without touching `package.json` (which may
                // not exist at all), so every manifest is compared against
                // the lockfile by content instead; a repeat install with
                // unchanged manifests still returns "Already up to date"
                // before any install setup runs.
                ..install.lockfile_policy
            },
            execution: pnpm_package_manager::InstallExecution {
                skip_runtimes: false,
                mutation: self.mutation,
                lockfile_only: self.lockfile_only,
                // A peer-issue query resolves without writing anything;
                // the sink presence suppresses the CLI dry-run report.
                dry_run: matches!(mode, EngineMode::PeerIssues(_)),
                ..install.execution
            },
            resolution: pnpm_package_manager::ResolutionInputs {
                update_seed_policy: self.update_seed_policy,
                peer_issues_sink: mode.peer_issues_sink(),
                deps_requiring_build_sink: mode.deps_requiring_build_sink(),
                ..install.resolution
            },
            context: pnpm_package_manager::InstallInvocation {
                lockfile_path: Some(lockfile_path),
                ..install.context
            },
            projects: pnpm_package_manager::InstallProjects {
                supported_architectures: None,
                pnpmfile_hook_override: pnpmfile_hook,
                workspace_projects_override: build_workspace_projects_override(&options.projects),
                ..install.projects
            },
            ..install
        }
    }
}

/// `ignorePackageManifest` is pnpm's "install from the lockfile, ignore the
/// project manifests" mode — the shape the `pnpm fetch` handler passes in
/// both stacks. The install takes the frozen path against the lockfile
/// alone (the manifest ↔ lockfile freshness gate is skipped via
/// `ignore_manifest_check`), and `virtualStoreOnly` — forced in
/// [`build_overlay`] — suppresses all post-import linking: importer symlinks,
/// `.bin` entries, hoisting, and project lifecycle scripts. Confined to the
/// install path: a rebuild runs against an already-materialized
/// `node_modules` and must keep its own frozen shape even when the caller
/// reuses install options that carry the flag.
fn ignores_package_manifest(options: &InstallOptions, mode: &EngineMode) -> bool {
    matches!(mode, EngineMode::Install(_)) && options.ignore_package_manifest == Some(true)
}

/// `update: true` re-resolves the whole graph to the highest in-range
/// version — pnpm's `update: true` / `depth: Infinity`. The binding takes no
/// package selectors, so an update always targets every dependency
/// (`UpdateSeedPolicy::drop_all()`); `depth` is only pnpm's direct-vs-any-depth
/// selector toggle, which has no effect without selectors and is accepted for
/// API compatibility only. Mirrors `pnpm_package_manager::Update`, which
/// forces `prefer_frozen_lockfile: false` and a non-frozen path so the
/// re-resolution is not short-circuited by the auto-frozen / repeat-install
/// fast paths. `ignorePackageManifest` contradicts an update — it installs
/// exactly what the lockfile records — and wins, matching pnpm, where it
/// forces the headless path.
fn updates_everything(
    options: &InstallOptions,
    mode: &EngineMode,
    ignore_package_manifest: bool,
) -> bool {
    matches!(mode, EngineMode::Install(_))
        && options.update == Some(true)
        && !ignore_package_manifest
}

/// `enableModulesDir: false` ("do not create a `node_modules` directory") is
/// not a lockfile-only install: the engine reads it from the config, skips
/// `node_modules` yet fetches the registry packages the host can install into
/// the store, and leaves a
/// rebuild alone. `ignorePackageManifest` overrides `lockfileOnly`: it
/// materializes the virtual store from the lockfile, which the lockfile-only
/// short-circuit would skip entirely (the TS fetch handler forces
/// `enableModulesDir: true` for the same reason).
fn is_lockfile_only(
    options: &InstallOptions,
    mode: &EngineMode,
    ignore_package_manifest: bool,
) -> bool {
    matches!(mode, EngineMode::Install(_))
        && !ignore_package_manifest
        && options.lockfile_only.unwrap_or(false)
}

/// A rebuild takes the frozen path against the already-materialized
/// `node_modules`, and re-runs dependency build scripts rather than the
/// root project's own lifecycle scripts.
fn is_frozen(
    options: &InstallOptions,
    mode: &EngineMode,
    update_requested: bool,
    ignore_package_manifest: bool,
) -> bool {
    match mode {
        EngineMode::Install(_) => {
            ignore_package_manifest
                || (!update_requested && options.frozen_lockfile.unwrap_or(false))
        }
        EngineMode::Rebuild(_) => true,
        // Peer issues need a full fresh resolve — never frozen.
        EngineMode::PeerIssues(_) => false,
    }
}

fn prefers_frozen(
    options: &InstallOptions,
    mode: &EngineMode,
    update_requested: bool,
) -> Option<bool> {
    if update_requested || matches!(mode, EngineMode::PeerIssues(_)) {
        Some(false)
    } else {
        options.prefer_frozen_lockfile
    }
}

/// An `ignorePackageManifest` install materializes what the lockfile
/// records without installing any project's manifest — `NoInstall`, the
/// mutation both stacks' fetch handlers use.
fn project_mutation(mode: &EngineMode, ignore_package_manifest: bool) -> ProjectMutation {
    if matches!(mode, EngineMode::Install(_)) && !ignore_package_manifest {
        ProjectMutation::InstallWorkspace
    } else {
        ProjectMutation::NoInstall
    }
}

fn run_install_inner(
    options: &InstallOptions,
    pnpmfile_hook: Option<Arc<dyn PnpmfileHooks>>,
    mode: EngineMode,
) -> engine_error::Result<String> {
    reject_non_object_manifests(&options.projects)?;
    let dir = PathBuf::from(&options.dir);
    let manifest = PackageManifest::from_value(
        dir.join("package.json"),
        root_manifest_value(options, &dir)?,
    );

    reject_unsupported_install_options(options)?;
    let config = resolve_config(
        &dir,
        &build_overlay(options, ignores_package_manifest(options, &mode))?,
    )
    .map_err(|error| to_engine_error(&error))?;

    let http_client = install_http_client(config)?;
    let lazy_lockfile = if config.lockfile {
        LazyLockfile::deferred(dir.clone(), config.wanted_lockfile_selection())
    } else {
        LazyLockfile::disabled()
    };
    let resolved_packages = ResolvedPackages::new();
    let lockfile_path = dir.join(config.wanted_lockfile_name());
    let shape = InstallShape::new(options, &mode);

    multi_thread_runtime()?
        .block_on(async {
            let install = Install::new(
                Arc::new(MemCache::new()),
                &resolved_packages,
                (&http_client, Arc::clone(&http_client)),
                config,
                &manifest,
                MaybeLazyLockfile::Lazy(&lazy_lockfile),
                dependency_groups(options),
            );
            let install = shape.configure(install, options, &mode, pnpmfile_hook, &lockfile_path);
            match mode {
                EngineMode::Install(_) | EngineMode::PeerIssues(_) => {
                    install.run::<crate::log::LogReporter>().await
                }
                EngineMode::Rebuild(rebuild) => {
                    install
                        .run_rebuild::<crate::log::LogReporter>(rebuild)
                        .await
                }
            }
        })
        .map_err(|error| to_engine_error(&error))?;

    Ok(PathBuf::from(config.store_dir.clone())
        .display()
        .to_string())
}

/// The root importer is the project at `dir`; any others are siblings. A
/// lone project takes the plain (non-workspace) install path; multiple
/// importers are handed to the engine via `workspace_projects_override`.
fn root_manifest_value(
    options: &InstallOptions,
    dir: &Path,
) -> engine_error::Result<serde_json::Value> {
    options
        .projects
        .iter()
        .find(|project| Path::new(&project.root_dir) == dir)
        .map(|project| project.manifest.clone())
        .ok_or_else(|| {
            engine_error::Error::from_reason(format!(
                "install options had no project entry for the install dir {}",
                options.dir,
            ))
        })
}

fn dependency_groups(options: &InstallOptions) -> Vec<DependencyGroup> {
    let mut groups = vec![DependencyGroup::Prod, DependencyGroup::Dev];
    if options.include_optional_deps != Some(false) {
        groups.push(DependencyGroup::Optional);
    }
    groups
}

fn multi_thread_runtime() -> engine_error::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            engine_error::Error::from_reason(format!("failed to build tokio runtime: {error}"))
        })
}

use overlay::{build_overlay, build_workspace_projects_override};
use validation::{reject_non_object_manifests, reject_unsupported_install_options};
