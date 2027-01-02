//! `bitx sign` (legacy `teambit.scope/sign`, what Ripple CI runs on every build): completes the build of components
//! that were snapped or tagged without one. From a bare scope (never a workspace, as legacy refuses), it imports the
//! components (the "seeders"), leaves out those already built (`buildStatus` succeed, unless `--rebuild`) or
//! skipped, builds their versions natively where their whole pipeline runs natively - never loading Bit's runtime: each
//! env's own compiler run as a plain process (its TypeScript with its tsconfig, output as legacy's TypescriptCompiler
//! emits it), then bitx's pack - and the others (a pipeline with a task bitx doesn't run natively: an env's preview, an
//! app's build) through Bit's runtime, their whole pipeline as `bitx build` and `ci merge --build` run it. It records
//! the result on each Version as legacy's SignMain does: the builder data (pipeline report, aspects data, artifacts), the
//! `buildStatus` - `failed` for all of them when any task failed, as legacy decides it for the whole run - and a
//! `modified` log entry `sign. buildStatus: <status>`.
//!
//! The build runs in a workspace of its own (`<scope>/tmp/sign-<id>`, removed after) whose local scope is the bare
//! scope: the seeders checked out there, their packages installed from their recorded dependency graphs, and the
//! versions built by bitx's build of new versions (`local_build`, with the envs' own compilers).
//!
//! What's kept: like legacy, the bare scope's Versions are left as they were unless `--save-locally` (or the
//! pushed objects are the original scope's own, `--original-scope`): the signed Versions are what `--push` sends.

use std::path::{Path, PathBuf};
use crate::program::BIT;
use crate::platform::Canonical;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

use crate::models::{ComponentId, ModelComponent, Version};
use crate::object::{ObjectType, RawObject};
use crate::remote::Remote;
use crate::repo::Repository;
use crate::workspace::Workspace;

#[derive(Debug, Default, Clone)]
pub struct SignOptions {
    /// the lane the components are on (legacy `--lane`): fetched from the lane's scope
    pub lane: Option<String>,
    /// export the signed Versions (legacy `--push`)
    pub push: bool,
    /// sign components already built successfully (legacy `--rebuild`, not with `--push`)
    pub rebuild: bool,
    /// keep the signed Versions in this scope (legacy `--save-locally`)
    pub save_locally: bool,
    /// the scope is the components' own (legacy `--original-scope`): nothing is imported, a push writes here
    pub original_scope: bool,
    /// only these tasks (legacy `--tasks`)
    pub tasks: Vec<String>,
    /// keep the build's workspace (for debugging, or to rebuild in it with `reuse_capsules`)
    pub keep_workspace: bool,
    /// legacy `--reuse-capsules`: build in the workspace the last `keep_workspace` sign kept, as it is - nothing checked
    /// out, installed or rewritten (the seeders' objects are still fetched), no task cache - and keep it. With none
    /// kept: a warning, and signed as without it
    pub reuse_capsules: bool,
    /// run the tasks bitx supports and skip the rest, the build recorded as failed (local benchmarking and tests;
    /// never pushed to bit.cloud)
    pub partial: bool,
    /// the Versions recorded without the `modified` entry a sign adds (`sign. buildStatus: <status>`): the build of a
    /// version made in this run (update-dependencies, `_tag`), which legacy records with no modified log
    pub no_modified_log: bool,
}

#[derive(Debug, Default)]
pub struct SignReport {
    /// (component, its Version hash) signed
    pub signed: Vec<(ComponentId, String)>,
    /// already signed successfully, or skipped
    pub skipped: Vec<ComponentId>,
    /// `succeed` or `failed`
    pub build_status: String,
    /// the build's error (legacy's formatted pipeline error), when it failed
    pub error: Option<String>,
    /// the packages the tag pipeline published (`name@version`)
    pub published: Vec<String>,
    /// the signed Versions as signed, for `--push`: each with its version as legacy names it (as it was asked for, else
    /// the tag of a tagged version, a snap's hash)
    pub objects: Vec<(ComponentId, String, RawObject)>,
    /// the build's workspace, when kept
    pub workspace: Option<PathBuf>,
    /// the build's tasks as they ran (each with its components' errors), in order
    pub tasks: Vec<crate::local_build::TaskRun>,
    /// each signed component's env (`id@version`)
    pub envs: Vec<(ComponentId, String)>,
    /// the tasks bitx skipped (`--partial`), per component
    pub unsupported: Vec<(ComponentId, Vec<String>)>,
    /// the steps before the build: (name, milliseconds, what it did)
    pub phases: Vec<(String, u128, String)>,
    /// the build's milliseconds
    pub build_ms: u128,
}

pub const SUCCEED: &str = "succeed";
pub const FAILED: &str = "failed";
const SKIPPED: &str = "skipped";

/// A bare scope (a scope directory, no workspace): `scope.json` and `objects`, no `workspace.jsonc`/`.bitmap`.
pub fn is_bare_scope(dir: &Path) -> bool {
    dir.join("scope.json").is_file() && dir.join("objects").is_dir() && !dir.join("workspace.jsonc").exists() && !dir.join(".bitmap").exists()
}

/// Signs `ids` (`scope/name@version`; none: every component of the scope, as legacy) from the bare scope at
/// `scope_dir`. None when there's nothing to sign.
pub fn sign(scope_dir: &Path, remote: &Remote, ids: &[String], opts: &SignOptions) -> Result<Option<SignReport>> {
    if !is_bare_scope(scope_dir) {
        bail!("sign command is not available from a workspace, please create a new bare-scope and run it from there");
    }
    if opts.push && opts.rebuild {
        bail!("you can not use --push and --rebuild together");
    }
    if opts.save_locally && opts.push && opts.original_scope {
        bail!("no need to use --save-locally when pushing to the original scope, it is done automatically");
    }
    let lane = match opts.lane.as_deref() {
        Some(l) => Some(crate::heads::LaneId::parse(l).ok_or_else(|| anyhow!("--lane expects <scope>/<lane-name>, got \"{l}\""))?),
        None => None,
    };

    // the tools sign runs don't nag about their browsers data (Browserslist's "caniuse-lite is outdated")
    std::env::set_var("BROWSERSLIST_IGNORE_OLD_DATA", "1");
    // the build workspace installed as legacy installs its capsules (install::capsule_install): Bit's core aspects
    // linked for every component (types only: nothing loads them), the components' own peers installed
    if std::env::var_os("BITX_INSTALL_CAPSULES").is_none() {
        std::env::set_var("BITX_INSTALL_CAPSULES", "1");
    }
    let repo = Repository::open(scope_dir)?;
    // the workspace a kept sign leaves is named in `<build root>/.bitx-last-sign`: `--reuse-capsules` builds in it again
    let last = build_root(scope_dir).join(LAST_SIGN);
    let kept = opts.reuse_capsules.then(|| std::fs::read_to_string(&last).ok().map(|s| PathBuf::from(s.trim())).filter(|d| d.join(".bitmap").is_file())).flatten();
    // no kept workspace (legacy's command line passes the flag out of habit): said in one line, and signed as without it
    let fallback;
    let opts = if opts.reuse_capsules && kept.is_none() {
        eprintln!("⚠ --reuse-capsules is ignored: there's no kept sign workspace in {} to reuse (sign with --keep-workspace first), so this sign builds in a new one", last.parent().unwrap_or(&last).display());
        fallback = SignOptions { reuse_capsules: false, ..opts.clone() };
        &fallback
    } else {
        opts
    };
    let ws_dir = if let Some(dir) = kept {
        crate::task_cache::disable();
        // (sign draws no live line: printed as is, before its summary)
        eprintln!(" ◇ reusing the sign workspace {} as the last sign left it: nothing checked out, installed or rewritten, no task cache", dir.display());
        dir
    } else {
        build_root(scope_dir).join(format!("sign-{}", uuid::Uuid::new_v4().simple()))
    };
    let keep = opts.keep_workspace || opts.reuse_capsules;
    let result = sign_in(scope_dir, &repo, remote, ids, opts, &ws_dir, lane.as_ref());
    if !keep {
        discard(&ws_dir);
    } else if !opts.reuse_capsules {
        let _ = std::fs::write(&last, ws_dir.to_string_lossy().as_bytes());
    }
    let mut result = result?;
    if let Some(r) = result.as_mut() {
        r.workspace = keep.then(|| ws_dir.clone());
    }
    Ok(result)
}

/// The file in the build root naming the workspace the last kept sign left (see [`SignOptions::reuse_capsules`]). (not
/// `sign-*`: that's the build workspaces' and their trash's names, which tools listing the build root look for)
const LAST_SIGN: &str = ".bitx-last-sign";

fn sign_in(scope_dir: &Path, repo: &Repository, remote: &Remote, ids: &[String], opts: &SignOptions, ws_dir: &Path, lane: Option<&crate::heads::LaneId>) -> Result<Option<SignReport>> {
    let reuse = opts.reuse_capsules;
    let ws = if reuse { Workspace::find(ws_dir)? } else { build_workspace(scope_dir, ws_dir)? };
    // 1. the seeders' objects, into the bare scope (the workspace's local scope)
    let mut phases: Vec<(String, u128, String)> = Vec::new();
    let t_import = std::time::Instant::now();
    // (a lane's snaps (legacy `--lane`): the Lane object from the lane's scope, and everything its components and
    // their hidden dependents reference - the snaps live in the lane's scope, not the components' own)
    let mut lane_heads: Vec<String> = Vec::new();
    if let (Some(lane), false) = (lane, opts.original_scope) {
        crate::progress::phase(format!("importing the lane {lane} (the seeders of the sign)"), 0);
        let fetched = crate::import::fetch_lane(repo, remote, lane, true, true).with_context(|| format!("importing the lane {lane}"))?;
        // (a component deleted on the lane has nothing to build or sign: left out, as before isDeleted entries were kept)
        lane_heads = fetched.components.iter().filter(|(_, head)| !crate::import::head_is_deleted(repo, head)).map(|(id, head)| format!("{id}@{head}")).collect();
        // seeders the lane doesn't point at (earlier snaps of it): their objects from the lane's scope
        let missing: Vec<String> = ids.iter().filter_map(|s| s.rsplit_once('@').map(|(_, h)| h.to_string())).filter(|h| crate::hash::is_hash(h) && !repo.has(h)).collect();
        if !missing.is_empty() {
            crate::import::fetch_objects_into(repo, remote, &lane.scope, Some(&lane.to_string()), &missing).context("importing the lane's components to sign")?;
        }
    } else if !opts.original_scope && !ids.is_empty() {
        crate::progress::phase(format!("importing {} component{} (the seeders of the sign)", ids.len(), plural(ids.len())), 0);
        let fetch = crate::import::ImportOptions { objects_only: true, ..Default::default() };
        crate::import::import(&ws, remote, ids, &fetch).context("importing the components to sign")?;
    }
    // 2. which to sign (on a lane without ids: its components, as the lane has them)
    let wanted: Vec<String> = if !ids.is_empty() {
        ids.to_vec()
    } else if lane.is_some() && !lane_heads.is_empty() {
        lane_heads.clone()
    } else {
        repo.read_index()?.components.iter().filter(|c| !c.is_symlink).map(|c| c.id()).collect()
    };
    let mut report = SignReport::default();
    let mut versions: Vec<(ComponentId, String, String)> = Vec::new();
    for s in &wanted {
        let (id, ver) = ComponentId::parse(s);
        let model = ModelComponent::load(repo, &id)?.ok_or_else(|| anyhow!("component {id} isn't in the scope"))?;
        // the stored component's id: a scope without a dot (`my-scope/comp`) parses as part of the name
        let id = model.id();
        let hash = match ver.as_deref() {
            Some(v) => model.resolve(v).ok_or_else(|| anyhow!("version {v} of {id} isn't in the scope"))?,
            None => model.head().ok_or_else(|| anyhow!("{id} has no versions"))?,
        };
        let v = Version::load(repo, &hash)?.ok_or_else(|| anyhow!("the Version {hash} of {id} isn't in the scope"))?;
        match v.value["buildStatus"].as_str() {
            Some(SKIPPED) => report.skipped.push(id),
            Some(SUCCEED) if !opts.rebuild => report.skipped.push(id),
            // (named as asked for - `id@1.0.0`, a snap's hash; else the head's tag, or its hash)
            _ => {
                let named = ver.filter(|v| !v.is_empty() && v != "latest").unwrap_or_else(|| model.tag_of(&hash).unwrap_or_else(|| hash.clone()));
                versions.push((id, named, hash))
            }
        }
    }
    if versions.is_empty() {
        return Ok(Some(report).filter(|r| !r.skipped.is_empty()));
    }
    // 3. the build's workspace: the seeders checked out, their packages installed
    crate::progress::phase(format!("checking out {} component{} to build", versions.len(), plural(versions.len())), 0);
    let mut checkout: Vec<String> = versions.iter().map(|(id, v, _)| format!("{id}@{v}")).collect();
    // Java modules: checked out where they are in their repository (Maven's parent paths and Gradle's project paths
    // are its), with the workspace modules they build with, under the root build their graphs recorded
    let mut java_files: Vec<(String, String)> = Vec::new();
    let mut path_per_id: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (id, _, hash) in &versions {
        let Some(g) = Version::load(repo, hash)?.and_then(|v| v.value["dependenciesGraphRef"].as_str().map(String::from)).and_then(|r| repo.load(&r).ok().flatten()).and_then(|o| o.json_value().ok()) else { continue };
        let Some((files, modules)) = crate::java::graph_layout(&g) else { continue };
        for (component, dir) in modules {
            let bare = component.split('@').next().unwrap_or(&component).to_string();
            // (under `repo/`: the build's tree holds the repository's files only - not the workspace's own, which a
            // license check over the tree (Apache RAT) would refuse)
            let dir = crate::java::contained_path(&dir).ok_or_else(|| anyhow!("{id}: its version's graph names a module folder outside the layout: {dir}"))?;
            path_per_id.insert(bare.clone(), if dir == "." { JAVA_TREE.to_string() } else { format!("{JAVA_TREE}/{dir}") });
            if component.contains('@') && bare != id.to_string() && !checkout.iter().any(|c| c.split('@').next() == Some(bare.as_str())) {
                checkout.push(component);
            }
        }
        for f in files {
            if !java_files.iter().any(|(k, _)| *k == f.0) {
                java_files.push(f);
            }
        }
    }
    let as_in_repository = !java_files.is_empty();
    let write = crate::import::ImportOptions { override_local: true, path_per_id, as_in_repository, lane_snaps: lane.is_some(), ..Default::default() };
    if reuse {
        // (the kept workspace's files as they are: each component to build must be checked out there already)
        let bitmap = ws.bitmap()?;
        let missing: Vec<String> = versions.iter().filter(|(id, _, _)| !bitmap.entries.iter().any(|e| e.id() == *id)).map(|(id, _, _)| id.to_string()).collect();
        if !missing.is_empty() {
            bail!("--reuse-capsules: the kept sign workspace {} doesn't have {} - sign without --reuse-capsules first", ws.root.display(), missing.join(", "));
        }
    } else {
        crate::import::import(&ws, remote, &checkout, &write).context("checking out the components to build")?;
    }
    if !java_files.is_empty() && !reuse {
        let tree = ws.root.join(JAVA_TREE);
        crate::java::lay_out_root(&tree, &java_files)?;
        // (the workspace-root component carries the repository's bitx files: not the build's)
        for f in ["workspace.jsonc", crate::workspace::manifest::LOCK, crate::workspace::BITMAP] {
            let _ = std::fs::remove_file(tree.join(f));
        }
    }
    // the workspace components a version's bitx graph builds with (a crate's path dependencies) that this run doesn't
    // sign: their versions' objects, so the isolated build can lay them out
    let mut graph_deps: Vec<String> = Vec::new();
    for (_, _, hash) in &versions {
        let Some(g) = Version::load(repo, hash)?.and_then(|v| v.value["dependenciesGraphRef"].as_str().map(String::from)).and_then(|r| repo.load(&r).ok().flatten()).and_then(|o| o.json_value().ok()) else { continue };
        if g["schemaVersion"] != "bitx/1" {
            continue;
        }
        for node in g["packages"].as_object().into_iter().flatten().map(|(_, n)| n) {
            if let Some(c) = node["component"].as_str().filter(|c| c.contains('@')) {
                if !checkout.iter().any(|x| x == c) && !graph_deps.iter().any(|x| x == c) {
                    graph_deps.push(c.to_string());
                }
            }
        }
    }
    if !graph_deps.is_empty() {
        let fetch = crate::import::ImportOptions { objects_only: true, ..Default::default() };
        crate::import::import(&ws, remote, &graph_deps, &fetch).context("importing the components the versions build with")?;
    }
    phases.push(("import".into(), t_import.elapsed().as_millis(), format!("{} component{}", versions.len(), plural(versions.len()))));
    let t_install = std::time::Instant::now();
    // (only core env components to build - crates, Python projects, Java modules: no JavaScript install; their own
    // builds install what they need. A Java build's workspace-root component is thousands of files to scan for none)
    let only_core = {
        let bitmap = ws.bitmap()?;
        versions.iter().all(|(id, _, _)| bitmap.entries.iter().find(|e| e.id() == *id).is_some_and(|e| crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_some()))
    };
    // the envs' peers installed for their components, as legacy's sign installs its capsules (installPeersFromEnvs):
    // an env's test runner's types (`@types/jest`) and the like, which the components' own dependencies don't name.
    // Read before the install (an env not installed yet from the package store), so one install plans the components'
    // dependencies and the envs' peers together - not an install, then another one for the peers it found
    let mut peers = env_peers(&ws, repo, &versions)?;
    // (a peer the versions' dependency graphs record - the env root a snap resolved - at the graph's version: the
    // build installs what the snap did, never a newer version the range now allows)
    let pins = graph_pins(repo, &versions);
    for (name, version) in peers.iter_mut() {
        if let Some(pinned) = pins.get(name.as_str()) {
            *version = pinned.clone();
        }
    }
    if !peers.is_empty() && !reuse {
        add_root_policy(&ws, &peers)?;
    }
    // the versions the snap recorded (its dependency graph): the build is the one the developer built and tested, and
    // the same on every run - a version without a recorded graph resolves its ranges now. (legacy resolves every range
    // at build time, so its artifacts drift with the registry; a parity check counts that drift as legacy's)
    // (core env components aren't installed here: their build installs them from each version's graph)
    // (`--reuse-capsules`: node_modules as the kept workspace has it, hand edits included)
    let installed = if only_core || reuse {
        crate::install::InstallReport::default()
    } else {
        crate::install::SKIP_CORE_ENV_INSTALLS.store(true, std::sync::atomic::Ordering::Relaxed);
        let installed = crate::install::install(&ws, remote, false, false, false, false);
        crate::install::SKIP_CORE_ENV_INSTALLS.store(false, std::sync::atomic::Ordering::Relaxed);
        installed.context("installing the components' dependencies")?
    };
    // an install that couldn't fetch a package laid nothing out: the build would run against an empty node_modules
    if installed.fetch_failed {
        bail!("installing the components' dependencies failed:\n  {}", installed.failures.join("\n  "));
    }
    // packages the install couldn't resolve (a component dependency's version with no package, a package not
    // published): the build would fail late on each import of theirs (TS2307), or build against nothing - the sign
    // stops here, naming them. (`--partial` builds what it can: they're reported, as before)
    if !installed.unresolved.is_empty() && !opts.partial {
        let mut names = installed.unresolved.clone();
        names.sort();
        names.dedup();
        const SHOWN: usize = 50;
        let more = names.len().saturating_sub(SHOWN);
        let mut lines: Vec<String> = names.iter().take(SHOWN).map(|n| format!("  {n}")).collect();
        if more > 0 {
            lines.push(format!("  … and {more} more"));
        }
        bail!("installing the components' dependencies left {} package{} unresolved - the build can't run without them:\n{}", names.len(), plural(names.len()), lines.join("\n"));
    }
    let thousands = |n: usize| n.to_string().as_bytes().rchunks(3).rev().map(|c| std::str::from_utf8(c).unwrap_or_default()).collect::<Vec<_>>().join(",");
    phases.push(("install".into(), t_install.elapsed().as_millis(), format!("{} packages · {} from the store · {} downloaded", thousands(installed.packages), thousands(installed.packages_cached), thousands(installed.packages_downloaded))));
    // crates, Python projects, Java modules: built by their core env (compile, tests, the isolated build), not the
    // JavaScript pipeline
    let bitmap = ws.bitmap()?;
    let dir_of = |id: &ComponentId| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| e.root_dir().to_string());
    let (core_versions, js_versions): (Vec<_>, Vec<_>) =
        versions.iter().cloned().partition(|(id, _, _)| dir_of(id).is_some_and(|d| crate::core_envs::for_dir(&ws.root, &ws.root.join(&d)).is_some()));
    // a version recorded with a core env newer than this bitx's: built with this one's, and said
    for (id, _, hash) in &core_versions {
        if let Some(why) = Version::load(repo, hash)?.and_then(|v| crate::snap::env_of(&v.value)).and_then(|e| crate::core_envs::newer_than_this_bitx(&e)) {
            crate::ui::console::get().line(&format!(" ⚠ {id}: {why}"));
        }
    }
    // (a Java build's workspace-root component - its root pom or Gradle settings - has nothing of its own to build:
    // its modules' builds build with it. Not the env pipeline: its env's tasks would refuse the sign)
    let (_java_roots, js_versions): (Vec<_>, Vec<_>) = js_versions.into_iter().partition(|(id, _, _)| bitmap.entries.iter().find(|e| e.id() == *id).is_some_and(|e| crate::workspace::manifest::is_java_root(&ws.root, e.root_dir(), e.main_file())));
    // the components' whole pipelines: those with a task bitx doesn't run natively are built through Bit's runtime -
    // their whole pipeline, as `bitx build` and `ci merge --build` run it. `--partial` builds them natively instead,
    // skipping those tasks (the build recorded as failed: a build that skipped one is never recorded as one)
    // (a package building with its own build script: built by it, as `bitx build` builds it - never its env's
    // pipeline, natively or through Bit's runtime)
    let (scripted_versions, js_versions): (Vec<_>, Vec<_>) = js_versions.into_iter().partition(|(id, _, _)| dir_of(id).is_some_and(|d| crate::package_script::builds_itself(&ws.root, &d)));
    let (unsupported, pipelines) = unsupported_tasks(&ws, repo, &js_versions)?;
    let (runtime_versions, native_versions): (Vec<_>, Vec<_>) = if opts.partial { (Vec::new(), js_versions.clone()) } else { js_versions.iter().cloned().partition(|(id, _, _)| unsupported.iter().any(|(u, _)| u == id)) };
    let skipped_tasks: Vec<(ComponentId, Vec<String>)> = if opts.partial { unsupported.clone() } else { Vec::new() };
    // 4. the build. Native where the whole pipeline is: each env's own compiler (its TypeScript and tsconfig) as a
    // plain process, then bitx's pack; the rest through Bit's runtime. A sign replaces the version's build data, as
    // legacy's does.
    // (`--tasks`: only those tasks, for components a core env builds - a crate, a Python project, a Java module;
    // a JavaScript pipeline doesn't take it yet)
    if !opts.tasks.is_empty() && !js_versions.is_empty() {
        bail!("{BIT} sign --tasks isn't supported for JavaScript components yet: {}", js_versions.iter().map(|(id, _, _)| id.to_string()).collect::<Vec<_>>().join(", "));
    }
    let originals: Vec<(String, Vec<u8>)> =
        versions.iter().map(|(_, _, h)| Ok((h.clone(), repo.read_compressed(h)?.ok_or_else(|| anyhow!("the Version {h} vanished"))?))).collect::<Result<_>>()?;
    // (a build that couldn't run at all - Bit's runtime unavailable, say - leaves the Versions as they were)
    let restore = || -> Result<()> {
        for (hash, bytes) in &originals {
            repo.write_compressed(hash, bytes)?;
        }
        Ok(())
    };
    for (_, _, hash) in &versions {
        clear_build_data(repo, hash)?;
    }
    let t_build = std::time::Instant::now();
    let env_compilers: std::collections::HashMap<ComponentId, Vec<(String, String)>> = pipelines.iter().map(|(id, _, c)| (id.clone(), c.clone())).collect();
    let env_tasks: std::collections::HashMap<ComponentId, Vec<String>> = pipelines.into_iter().map(|(id, t, _)| (id, t)).collect();
    // every version in one dependency order across how each builds (`local_build::in_dependency_order`): natively with
    // its env's compiler (0), with its own build script (1), through Bit's runtime (2), by its core env (3) - a version
    // builds after the ones it depends on, whichever way they build, and isn't built when one of them failed. Bit's
    // runtime's snap/tag pipeline runs once every version built, never while a later build can still fail the sign.
    let built = (|| -> Result<crate::local_build::BuildReport> {
        let mut order: Vec<(ComponentId, String)> = Vec::new();
        let mut kinds: Vec<usize> = Vec::new();
        for (kind, list) in [&native_versions, &scripted_versions, &runtime_versions, &core_versions].into_iter().enumerate() {
            for (id, _, h) in list {
                order.push((id.clone(), h.clone()));
                kinds.push(kind);
            }
        }
        if order.is_empty() {
            return Ok(crate::local_build::BuildReport::default());
        }
        let deps = crate::local_build::version_dependencies(&ws, repo, &order);
        let native = crate::local_build::BuildOptions { pipeline: None, env_compiler: true, env_tasks, env_compilers };
        let runtime_of = |items: &[(ComponentId, String)]| -> Vec<(ComponentId, String, String)> { runtime_versions.iter().filter(|(id, _, _)| items.iter().any(|(i, _)| i == id)).cloned().collect() };
        crate::local_build::in_dependency_order(
            &order,
            &deps,
            &kinds,
            |kind, items, inline| match kind {
                0 | 1 => Ok((crate::local_build::build(&ws, items, &native)?, false)),
                2 => Ok((runtime_build(&ws, repo, &runtime_of(items), &unsupported, inline)?, inline)),
                _ => {
                    let items: Vec<(ComponentId, String, String)> = items.iter().filter_map(|(id, h)| Some((id.clone(), h.clone(), dir_of(id)?))).collect();
                    Ok((crate::local_build::build_core(&ws, &items, &opts.tasks)?, false))
                }
            },
            // (Bit's runtime's builds again, then their snap/tag pipeline: it runs on the build's own results)
            |kind, items| if kind == 2 { runtime_build(&ws, repo, &runtime_of(items), &unsupported, true) } else { Ok(crate::local_build::BuildReport::default()) },
        )
    })();
    let build = match built {
        Ok(b) => b,
        Err(e) => {
            restore()?;
            return Err(e);
        }
    };
    report.build_ms = t_build.elapsed().as_millis();
    report.tasks = build.tasks.clone();
    report.phases = phases;
    report.unsupported = skipped_tasks.clone();
    for (id, _, hash) in &versions {
        let env = Version::load(repo, hash)?.and_then(|v| v.env()).unwrap_or_else(|| "teambit.harmony/node".into());
        report.envs.push((id.clone(), env));
    }
    // 5. the result on every Version: legacy decides the status for the whole run
    let status = if build.failed.is_empty() && skipped_tasks.is_empty() { SUCCEED } else { FAILED };
    // (a failure no task reports - the snap/tag pipeline that didn't run, a build the pipeline reported nothing for:
    // its reason)
    report.error = build.error_message(false).or_else(|| (!build.failed.is_empty()).then(|| build.failed.iter().map(|(id, why)| format!("{id}: {why}")).collect::<Vec<_>>().join("\n")));
    if !skipped_tasks.is_empty() {
        let lines: Vec<String> = skipped_tasks.iter().map(|(id, tasks)| format!("  {id}: {}", tasks.join(", "))).collect();
        let skipped = format!("--partial: these tasks were skipped (bitx doesn't run them natively yet):\n{}", lines.join("\n"));
        report.error = Some(match report.error.take() {
            Some(e) => format!("{e}\n\n{skipped}"),
            None => skipped,
        });
    }
    report.published = build.built.iter().map(|(_, p)| p.clone()).collect();
    let who = crate::lane::Identity::load(scope_dir);
    for (id, named, hash) in &versions {
        let obj = signed_version(repo, hash, status, (!opts.no_modified_log).then_some(&who))?;
        repo.write_compressed(hash, &obj.compress()?)?;
        report.objects.push((id.clone(), named.clone(), obj));
        report.signed.push((id.clone(), hash.clone()));
    }
    report.build_status = status.to_string();
    // 6. --push: to the components' scopes (into this one with --original-scope: written above). A --partial build
    // (tasks skipped) never reaches bit.cloud: only a scope directory or a self-hosted scope server (tests)
    if opts.push && (opts.partial || !opts.tasks.is_empty()) {
        let flag = if opts.partial { "--partial" } else { "--tasks" };
        for (id, _, _) in &report.objects {
            if matches!(crate::export::resolve_target_in(scope_dir, &id.scope)?, crate::export::Target::Hub) {
                bail!("{flag} skipped build tasks: its builds are never pushed to bit.cloud ({id})");
            }
        }
    }
    if opts.push && !opts.original_scope {
        // (a lane's: to the lane's scope, where its snaps live, as legacy exports them)
        let lane_scope = lane.map(|l| l.scope.as_str());
        crate::export::push_signed(scope_dir, remote, repo, &report.objects, lane_scope).context("pushing the signed versions")?;
    }
    // like legacy, the scope keeps its Versions as they were unless asked (the signed ones are in the report)
    if !(opts.save_locally || (opts.push && opts.original_scope)) {
        for (hash, bytes) in &originals {
            repo.write_compressed(hash, bytes)?;
        }
    }
    Ok(Some(report))
}

/// The versions whose pipelines have tasks bitx doesn't run natively (`unsupported`, named in an error that stops the
/// build), built through Bit's runtime as legacy's sign builds them (`tagListener`): the env's build pipeline, then
/// the snap pipeline for a snap or the tag pipeline for a tag - each version's build data recorded on it
/// (`local_build::sign_pipeline`, what `ci merge --build` stores on a tag), a failed one's too.
/// `deploy`: with the snap/tag pipeline (else the build pipeline only: the sign runs it once every build passed).
fn runtime_build(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String, String)], unsupported: &[(ComponentId, Vec<String>)], deploy: bool) -> Result<crate::local_build::BuildReport> {
    use crate::build_pipeline::Deploy;
    let mut snaps: Vec<(ComponentId, String)> = Vec::new();
    let mut tags: Vec<(ComponentId, String)> = Vec::new();
    for (id, _, hash) in versions {
        let tagged = ModelComponent::load(repo, id)?.and_then(|m| m.tag_of(hash)).is_some();
        if tagged { &mut tags } else { &mut snaps }.push((id.clone(), hash.clone()));
    }
    let mut out = crate::local_build::BuildReport::default();
    for (deploy_kind, group) in [(Deploy::Snap, snaps), (Deploy::Tag, tags)] {
        if group.is_empty() {
            continue;
        }
        // (the components' own aspects loaded first, as legacy's sign loads them: an app type an aspect of theirs
        // registers, which the sign's workspace doesn't configure)
        let pipeline = crate::build_pipeline::PipelineOptions { deploy: Some(deploy_kind).filter(|_| deploy), load_component_aspects: true, ..Default::default() };
        let r = crate::local_build::sign_pipeline(ws, &group, &pipeline).with_context(|| {
            let lines: Vec<String> = unsupported.iter().filter(|(id, _)| group.iter().any(|(g, _)| g == id)).map(|(id, tasks)| format!("  {id}: {}", tasks.join(", "))).collect();
            format!("{BIT} sign builds these components through Bit's runtime (their pipelines have tasks it doesn't run natively), and that build couldn't run:\n{}", lines.join("\n"))
        })?;
        let mut r = r;
        apps_not_built(repo, &group, &mut r)?;
        out.built.extend(r.built);
        out.failed.extend(r.failed);
        out.warnings.extend(r.warnings);
        out.dependencies_failed.extend(r.dependencies_failed);
        out.tasks.extend(r.tasks);
    }
    Ok(out)
}

/// An app (its Version records the app: `teambit.harmony/application`'s `appName`) that build_application ran for and
/// didn't build - no result of the task names it: its app type wasn't registered - fails its build, the task's row
/// saying why. Recorded as built, the version would have no app build and a `succeed` status.
fn apps_not_built(repo: &Repository, versions: &[(ComponentId, String)], r: &mut crate::local_build::BuildReport) -> Result<()> {
    const APPLICATION: &str = "teambit.harmony/application";
    for (id, hash) in versions {
        let Some(v) = Version::load(repo, hash)? else { continue };
        let Some(app) = v.value["extensions"].as_array().into_iter().flatten().find(|e| crate::models::ext_id(e).as_deref() == Some(APPLICATION)).map(|e| e["data"].clone()).filter(|d| d["appName"].is_string()) else {
            continue;
        };
        if r.failed.iter().any(|(f, _)| f == id) {
            continue;
        }
        let Some(task) = r.tasks.iter_mut().find(|t| t.aspect == APPLICATION && t.name == "build_application" && t.skipped.is_none()) else { continue };
        if task.components.iter().any(|(c, _)| c == id) {
            continue;
        }
        let why = format!(
            "build_application built nothing for the app \"{}\" (type \"{}\"): Bit's runtime has no such app type - the aspect registering it wasn't loaded",
            app["appName"].as_str().unwrap_or_default(),
            app["type"].as_str().unwrap_or("?")
        );
        task.components.push((id.clone(), vec![why.clone()]));
        r.built.retain(|(b, _)| b != id);
        r.failed.push((id.clone(), format!("{APPLICATION}:build_application: {why}")));
    }
    Ok(())
}

/// The tasks of each component's build pipeline that bitx doesn't run natively: the env's own pipeline (read from the
/// env through the env host, never Bit's runtime) and the tasks Bit's aspects add - the preview (every build), an app's
/// build (an app's Version records its name). The compiler, linter and tester (the env's own), the schema and the
/// package run natively.
/// Also each component's env pipeline tasks (`aspect:name`), for the build to run the ones bitx runs natively, and its
/// env's compile tasks (name, description), which its build data records.
#[allow(clippy::type_complexity)]
fn unsupported_tasks(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String, String)]) -> Result<(Vec<(ComponentId, Vec<String>)>, Vec<(ComponentId, Vec<String>, Vec<(String, String)>)>)> {
    const COMPILER: &str = "teambit.compilation/compiler";
    let bitmap = ws.bitmap()?;
    let nm = ws.root.join("node_modules");
    let host = crate::env_host::EnvHost::new();
    let mut by_env: std::collections::HashMap<String, Result<(Vec<String>, Vec<(String, String)>, bool), String>> = std::collections::HashMap::new();
    let mut out = Vec::new();
    let mut pipelines: Vec<(ComponentId, Vec<String>, Vec<(String, String)>)> = Vec::new();
    for (id, _, hash) in versions {
        let version = Version::load(repo, hash)?.ok_or_else(|| anyhow!("the Version {hash} vanished"))?;
        // an app records its name on the Version (teambit.harmony/application): its build is the app type's
        let is_app = version.value["extensions"].as_array().into_iter().flatten().any(|e| crate::models::ext_id(e).as_deref() == Some("teambit.harmony/application") && e["data"]["appName"].is_string());
        let env = version.env().unwrap_or_else(|| "teambit.harmony/node".into());
        let pipeline = by_env
            .entry(env.clone())
            .or_insert_with(|| {
                let (env_id, ver) = env.rsplit_once('@').map(|(i, v)| (i.to_string(), v.to_string())).unwrap_or((env.clone(), String::new()));
                let mut job = crate::defender::env_job_base(ws, &nm, &bitmap, &env_id, &ver).map_err(|why| format!("the env's build pipeline ({why})"))?;
                let preview_native = crate::preview_build::env_supported(&job);
                job["type"] = "build-tasks".into();
                let first = |e: &str| e.lines().next().unwrap_or(e).trim().to_string();
                let r = host.call(job).map_err(|e| format!("the env's build pipeline can't be read ({})", first(&format!("{e:#}"))))?;
                if let Some(e) = r["error"].as_str() {
                    return Err(format!("the env's build pipeline can't be read ({})", first(e)));
                }
                let Some(tasks) = r["tasks"].as_array() else {
                    return Err(format!("the env's build pipeline ({})", r["why"].as_str().unwrap_or("it can't be read")));
                };
                let names: Vec<String> = tasks.iter().filter(|t| t["aspectId"] != COMPILER).map(|t| format!("{}:{}", t["aspectId"].as_str().unwrap_or("?"), t["name"].as_str().unwrap_or("?"))).collect();
                // the env's compile tasks (bitx compiles natively): their names and descriptions, for the build data
                let compilers: Vec<(String, String)> = tasks.iter().filter(|t| t["aspectId"] == COMPILER).filter_map(|t| Some((t["name"].as_str()?.to_string(), t["description"].as_str().unwrap_or_default().to_string()))).collect();
                Ok((names, compilers, preview_native))
            })
            .clone();
        let mut missing = Vec::new();
        let mut preview_native = false;
        match pipeline {
            Err(why) => missing.push(why),
            Ok((env_tasks, compilers, native)) => {
                // the linter and the tester run natively (the env's own, without Bit's runtime)
                missing.extend(env_tasks.iter().filter(|t| !t.starts_with("teambit.defender/linter:") && !t.starts_with("teambit.defender/tester:")).cloned());
                pipelines.push((id.clone(), env_tasks, compilers));
                preview_native = native;
            }
        }
        // what Bit's aspects add to every build: the schema (legacy's own extractor, vendored: the same schema apart
        // from the machine's capsule path and what legacy resolves fresh), the preview (legacy's preview aspect runs it
        // for every env), the package (legacy's files, but its preview link leftover - dist/preview-<ms>.js, absolute
        // paths into its capsule - left out)
        if !preview_native {
            missing.push("teambit.preview/preview:GeneratePreview (its env's preview isn't built natively yet)".into());
        }
        if is_app {
            missing.push("teambit.harmony/application:build_application".into());
        }
        // (a component whose whole pipeline runs natively isn't listed)
        if !missing.is_empty() {
            out.push((id.clone(), missing));
        }
    }
    Ok((out, pipelines))
}

/// What legacy installs at its capsules' root for the envs the signed versions use: their env.jsonc `peers` at
/// `version` and the env package's own dependencies (core envs shipped inside Bit: their built-in policy's peers).
fn env_peers(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String, String)]) -> Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen_envs = std::collections::BTreeSet::new();
    for (_, _, hash) in versions {
        let Some(version) = Version::load(repo, hash)? else { continue };
        let Some(env) = version.env() else { continue };
        if !seen_envs.insert(env.clone()) {
            continue;
        }
        // (scoped: a scope without a dot, `my-scope/env`, is the scope's, as the env's package is named)
        let (env_id, mut env_ver) = ComponentId::parse_scoped(&env);
        // (the envs aspect's data names the env without its version: the env's own extension entry has it)
        if env_ver.is_none() {
            env_ver = crate::install::env_with_version(&version).map(|(_, v)| v);
        }
        let mut add = |name: &str, version: &str| {
            if !name.is_empty() && !version.is_empty() && !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), version.to_string()));
            }
        };
        if crate::env_policy::is_core_env(&env_id.to_string()) {
            if let Some(p) = crate::env_policy::core_env_policy(&env_id.to_string()) {
                for (name, v) in p["peerDependencies"].as_object().into_iter().flatten() {
                    add(name, v.as_str().unwrap_or_default());
                }
            }
            continue;
        }
        let pkg = crate::deps::detect::component_package_name(&env_id);
        // (before the install: the store's copy of the env, fetched from the registry)
        let Some(dir) = crate::install::package_dir_before_install(ws, &pkg, env_ver.as_deref().unwrap_or("")) else {
            crate::progress::log(&format!("sign: the env {env} isn't readable before the install: its peers aren't installed"));
            continue;
        };
        let dir_of = |name: &str, version: &str| crate::install::package_dir_before_install(ws, name, version);
        if let Some(config) = crate::install::env_jsonc_from_store(&dir, &dir_of) {
            for e in config["policy"]["peers"].as_array().into_iter().flatten() {
                add(e["name"].as_str().unwrap_or_default(), e["version"].as_str().unwrap_or_default());
            }
        }
        // the env's own dependencies, at the capsules' root as legacy installs them (its tooling: @types/node, the
        // test runner, the bundler - what its tsconfig's `types` and its tasks reach from a capsule)
        let manifest: Value = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        for (name, spec) in manifest["dependencies"].as_object().into_iter().flatten() {
            add(name, spec.as_str().unwrap_or_default());
        }
    }
    Ok(out)
}

/// The versions the seeders' dependency graphs pin a package name to: a root edge's neighbour first (what the
/// component itself resolves), else a package the graphs have at one version only (an env root's peer, say).
fn graph_pins(repo: &Repository, versions: &[(ComponentId, String, String)]) -> std::collections::HashMap<String, String> {
    let mut direct: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut any: std::collections::HashMap<String, std::collections::BTreeSet<String>> = std::collections::HashMap::new();
    for (_, _, hash) in versions {
        let Some(graph) = Version::load(repo, hash).ok().flatten().and_then(|v| v.value["dependenciesGraphRef"].as_str().map(String::from)).and_then(|r| repo.load(&r).ok().flatten()).and_then(|o| o.json_value().ok()) else {
            continue;
        };
        for (key, p) in graph["packages"].as_object().into_iter().flatten() {
            if p.get("component").is_none() {
                if let Some((name, version)) = crate::install::parse_node_id(key) {
                    any.entry(name).or_default().insert(version);
                }
            }
        }
        for e in graph["edges"].as_array().into_iter().flatten().filter(|e| e["id"] == ".") {
            for n in e["neighbours"].as_array().into_iter().flatten() {
                if let (Some(name), Some((_, version))) = (n["name"].as_str(), n["id"].as_str().and_then(crate::install::parse_node_id)) {
                    direct.entry(name.to_string()).or_insert(version);
                }
            }
        }
    }
    for (name, vs) in any {
        if vs.len() == 1 {
            direct.entry(name).or_insert_with(|| vs.into_iter().next().unwrap_or_default());
        }
    }
    direct
}

/// `packages` (`name`, `version`) added to the build workspace's root dependencies (its dependency-resolver policy),
/// where the workspace doesn't name them already.
fn add_root_policy(ws: &Workspace, packages: &[(String, String)]) -> Result<()> {
    let path = ws.root.join("workspace.jsonc");
    let mut config: Value = crate::workspace::jsonc::parse(&std::fs::read_to_string(&path)?)?;
    let dr = &mut config["teambit.dependencies/dependency-resolver"];
    if !dr.is_object() {
        *dr = json!({});
    }
    if !dr["policy"].is_object() {
        dr["policy"] = json!({});
    }
    if !dr["policy"]["dependencies"].is_object() {
        dr["policy"]["dependencies"] = json!({});
    }
    let deps = dr["policy"]["dependencies"].as_object_mut().expect("dependencies");
    for (name, version) in packages {
        deps.entry(name.clone()).or_insert_with(|| json!(version));
    }
    std::fs::write(&path, serde_json::to_string_pretty(&config)?)?;
    Ok(())
}

/// The Version `hash` without the builder's data (artifacts, pipeline report, aspects data): what the sign builds
/// replaces it.
fn clear_build_data(repo: &Repository, hash: &str) -> Result<()> {
    let mut v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("the Version {hash} vanished"))?.value;
    for e in v["extensions"].as_array_mut().into_iter().flatten() {
        if crate::models::ext_id(e).as_deref() == Some("teambit.pipelines/builder") {
            e["data"] = json!({});
        }
    }
    repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v)?.compress()?)
}

/// The Version `hash` as signed: its `buildStatus`, and the `modified` log entry legacy's enrichComp adds (`who`: none
/// for a version made in the same run, which legacy saves without one).
fn signed_version(repo: &Repository, hash: &str, status: &str, who: Option<&crate::lane::Identity>) -> Result<RawObject> {
    let mut v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("the Version {hash} vanished"))?.value;
    v["buildStatus"] = json!(status);
    let Some(who) = who else {
        return RawObject::json(ObjectType::Version, hash.to_string(), &v);
    };
    let mut log = Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert("date".into(), bitx_time::now_ms().into());
    log.insert("message".into(), format!("sign. buildStatus: {status}").into());
    if !v["modified"].is_array() {
        v["modified"] = json!([]);
    }
    v["modified"].as_array_mut().expect("modified").push(Value::Object(log));
    RawObject::json(ObjectType::Version, hash.to_string(), &v)
}

/// Where the builds' workspaces go: legacy's capsules root when the config sets one (`capsules_root_base_dir`, Ripple
/// sets it to its capsules volume) with its build-capsules directory (`capsules_build_components_base_dir`, relative to
/// the root), else the scope's own `tmp`.
pub fn build_root(scope_dir: &Path) -> PathBuf {
    let cfg = crate::global_config::GlobalConfig::load();
    let clean = |v: String| v.trim().trim_matches('\'').trim_matches('"').to_string();
    match cfg.get("capsules_root_base_dir").map(clean).filter(|v| !v.is_empty()) {
        Some(root) => {
            let root = PathBuf::from(root);
            match cfg.get("capsules_build_components_base_dir").map(clean).filter(|v| !v.is_empty()) {
                Some(base) => root.join(base),
                None => root,
            }
        }
        None => scope_dir.join("tmp"),
    }
}

/// The build's workspace at `dir`: its local scope is the bare scope (`.bit` links to it), so what it imports lands
/// there and the versions it builds are the scope's.
/// Where a sign lays out the repository of the Java modules it builds, in its workspace.
const JAVA_TREE: &str = "repo";

pub(crate) fn build_workspace(scope_dir: &Path, dir: &Path) -> Result<Workspace> {
    std::fs::create_dir_all(dir)?;
    let scope_real = scope_dir.canonical()?;
    crate::platform::link_dir_absolute(&scope_real, &dir.join(".bit"))?;
    // the scope's dependency-resolver config (Ripple writes its overrides and allowScripts into scope.jsonc)
    // (nothing new is created in it: its default scope is only there to make it a workspace)
    // (it takes every core env's components: a Python project or a Java module checked out here builds as one)
    let mut config = json!({ "teambit.workspace/workspace": { "name": "sign", "defaultScope": "bitx-sign", "languages": crate::toolchain::INIT_LANGUAGES } });
    if let Some(dr) = scope_jsonc(scope_dir).and_then(|c| c.get("teambit.dependencies/dependency-resolver").cloned()) {
        config["teambit.dependencies/dependency-resolver"] = dr;
    }
    std::fs::write(dir.join("workspace.jsonc"), serde_json::to_string_pretty(&config)?)?;
    std::fs::write(dir.join(".bitmap"), "/* THIS IS A BIT-AUTO-GENERATED FILE. DO NOT EDIT. */\n\n{\n    \"$schema-version\": \"17.0.0\"\n}\n")?;
    Ok(Workspace { root: dir.canonical()?, scope_path: scope_real, caller_dir: None })
}

/// The bare scope's `scope.jsonc` (comments allowed), when it has one.
fn scope_jsonc(scope_dir: &Path) -> Option<Value> {
    let src = std::fs::read_to_string(scope_dir.join("scope.jsonc")).ok()?;
    // Ripple appends objects to it (`echo '{...}' >> scope.jsonc`): the last complete object wins over earlier ones
    let mut merged = Map::new();
    let mut found = false;
    let stripped = crate::workspace::jsonc::strip(&src);
    let mut stream = serde_json::Deserializer::from_str(&stripped).into_iter::<Value>();
    for v in stream.by_ref() {
        let Ok(Value::Object(o)) = v else { break };
        found = true;
        for (k, v) in o {
            merged.insert(k, v);
        }
    }
    found.then_some(Value::Object(merged))
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The build's workspace removed without waiting: moved aside (`tmp/sign-trash-<id>`) and deleted by a background
/// `rm -rf` - its install's thousands of files take far longer to delete than the build took (a CI pod discards it
/// anyway). Without a background remover (Windows), removed here.
pub(crate) fn discard(dir: &Path) {
    // BITX_SIGN_KEEP=1: the build's workspace kept, to look into a build
    if std::env::var_os("BITX_SIGN_KEEP").is_some() {
        eprintln!("the build's workspace: {}", dir.display());
        return;
    }
    let Some(parent) = dir.parent() else { return };
    let trash = parent.join(format!("sign-trash-{}", uuid::Uuid::new_v4().simple()));
    if std::fs::rename(dir, &trash).is_err() {
        let _ = std::fs::remove_dir_all(dir);
        return;
    }
    #[cfg(unix)]
    {
        use std::process::{Command, Stdio};
        if Command::new("rm").arg("-rf").arg(&trash).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok() {
            return;
        }
    }
    let _ = std::fs::remove_dir_all(&trash);
}
