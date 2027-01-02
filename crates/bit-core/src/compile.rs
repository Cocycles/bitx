//! `bitx compile`: workspace components → `node_modules/<pkg>/dist`, natively (SWC), configured by each
//! component's env. The env isn't executed: its compiler setup is read from the installed env package
//! (`compiler()` → TypescriptCompiler + tsconfig chain / Babel / MDX), like legacy's TypescriptCompiler
//! `transpileFile` (one file at a time, no type check) and BabelCompiler.

use std::collections::{BTreeMap, HashMap, HashSet};
use crate::program::BIT;
use crate::platform::Canonical;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::deps::detect::component_package_name;
use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::files::{component_files, ComponentFile, WorkspaceIgnore};
use crate::workspace::Workspace;

/// The TypeScript a TypescriptCompiler compiles with, as legacy's: the one the env hands it, else the compiler package's
/// own `require('typescript')`.
#[derive(Debug, Clone, PartialEq)]
pub enum TsFrom {
    /// Bit's core React/Node envs (and the aspect-style envs built on them): ReactEnv's createTsCjsCompiler passes the
    /// `typescript` @teambit/react requires
    Core,
    /// an env passing its own `typescript` (`TypescriptCompiler.from({ typescript, … })`): resolved from its env file
    Env(PathBuf),
    /// an env that doesn't: @teambit/typescript.typescript-compiler's own, resolved from the env file
    Compiler(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CompilerKind {
    /// TypescriptCompiler: tsconfig compilerOptions (merged through `extends`), `esm` forces ES modules, `ts` the
    /// TypeScript it compiles with
    Typescript { options: Value, esm: bool, ts: TsFrom },
    /// the core aspect env's Babel setup: CJS (lazy), legacy decorators + metadata, node 16
    BabelAspect,
    /// MDXMultiCompiler: run by the env's own compilers in the env host (MDX v1 + its Babel config)
    Mdx,
    /// a no-op compiler (js-env's NoopCompiler): sources are copied to dist as they are
    Copy,
    /// BabelCompiler with the env's Babel config: run by the env's own BabelCompiler in the env host
    Babel { config: PathBuf },
    /// any other compiler the env's compiler() returns (VueCompiler, an Angular multi-compiler, a framework's own
    /// TypeScript compiler): the env's compiler instance itself, run in the env host on the whole component
    Env,
    /// the env provides no compiler (teambit.harmony/empty-env): nothing to compile, the component is skipped
    NoCompiler,
    /// no compiler bitx can run
    Unsupported(String),
    /// an env file whose compiler() bitx couldn't make out (a tsconfig or Babel config it can't find): asked through
    /// the env host, and a component it still can't compile is a compile error - never skipped quietly
    Unreadable(String),
}

#[derive(Debug, Clone)]
pub struct Profile {
    /// what to show: the compiler and its config source
    pub label: String,
    pub kind: CompilerKind,
    /// the env package, for running its own compilers in the env host
    pub env_dir: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct CompileReport {
    pub components: usize,
    pub compiled: usize,
    pub up_to_date: usize,
    pub files: usize,
    pub copied: usize,
    pub errors: Vec<(ComponentId, String)>,
    pub unsupported: Vec<(ComponentId, String)>,
    /// components not compiled because their env provides no compiler, with legacy's reason
    pub skipped: Vec<(ComponentId, String)>,
    /// files compiled by the env's own compilers (env host) instead of SWC
    pub host_files: usize,
    /// env → (profile label, components)
    pub envs: BTreeMap<String, (String, usize)>,
    /// the components of `unsupported` that have no compiler because an env isn't installed, with that env's id: on
    /// it, or on a workspace env that couldn't be built because its env is one of them ([`envs_not_installed`])
    pub env_not_installed: Vec<(ComponentId, String)>,
    pub ms: u128,
}

struct Target {
    id: ComponentId,
    root_dir: String,
    package_name: String,
    env: Option<(String, String)>,
}

pub(crate) const CACHE: &str = ".bitx-compile.json";
/// bump when transpile output changes, to invalidate cached dists
const COMPILER_REV: u32 = 10;

pub fn compile(ws: &Workspace, only: &[String], force: bool) -> Result<CompileReport> {
    compile_with(ws, only, force, &crate::env_host::EnvHost::for_workspace(ws))
}

/// Load the compilers the workspace's components use into `host` (Node and the env's Babel/MDX packages; a
/// trivial file through each, as [`emit`] sends them): a watch's first edit is compiled at once, not seconds later.
/// Errors are left to the compiles themselves.
pub fn warm_host(ws: &Workspace, host: &crate::env_host::EnvHost) {
    let (Ok(repo), Ok(bitmap)) = (Repository::open(&ws.scope_path), ws.bitmap()) else { return };
    let nm = ws.root.join("node_modules");
    // (a crate, a Python project, a Java module: its own toolchain's, never a JavaScript env's - no Node, no Bit runtime)
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| e.root_dir() != "." && e.is_available_on_current_lane() && crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_none()).collect();
    let targets = make_targets(ws, &repo, &entries, &[]);
    // (one job per compiler: envs of different versions often share one package)
    let mut sent = std::collections::HashSet::new();
    for p in make_profiles(ws, &nm, &entries, &targets).values() {
        // (Babel reads only scripts; MDX's own compiler loads with an .mdx)
        let files: &[(&str, &str)] = match p.kind {
            CompilerKind::Mdx => &[("bitx-warm.tsx", "export const bitx = 1;"), ("bitx-warm.mdx", "# bitx")],
            _ => &[("bitx-warm.tsx", "export const bitx = 1;")],
        };
        for (file, content) in files {
            if let Some(job) = host_job(p, file, &ws.root, content.to_string()).filter(|j| sent.insert(j.to_string())) {
                let _ = host.call(job);
            }
        }
    }
}

/// The env host's job compiling `rel` with an MDX or Babel profile (None for other compilers).
fn host_job(profile: &Profile, rel: &str, component_dir: &Path, content: String) -> Option<Value> {
    match &profile.kind {
        CompilerKind::Mdx => Some(json!({ "type": "mdx", "envDir": profile.env_dir, "file": rel, "componentDir": component_dir, "content": content })),
        CompilerKind::Babel { config } => Some(json!({ "type": "babel", "envDir": profile.env_dir, "babelConfig": config, "babelFallbackDir": aspect_runtime_dir(), "file": rel, "componentDir": component_dir, "content": content })),
        _ => None,
    }
}

/// `compile` on a running env host: a watcher keeps its own between compiles, so an edit doesn't wait for Node to
/// start and load the env's compiler again (most of a one-file recompile). The host restarts when a compiled
/// component is an env (its compiler setup may have changed with it).
pub fn compile_with(ws: &Workspace, only: &[String], force: bool, host: &crate::env_host::EnvHost) -> Result<CompileReport> {
    let t0 = Instant::now();
    let mut report = CompileReport::default();
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let nm = ws.root.join("node_modules");
    // (a component deleted locally has no files to compile: its package, if installed, is its scope's. The root's
    // package.json is the repository's tooling, but a crate, Python project or Java module at the root - a
    // single-project repository's, a Cargo workspace's root crate - is a component its toolchain compiles)
    let root_core = crate::core_envs::for_dir(&ws.root, &ws.root).is_some();
    let entries: Vec<_> = bitmap.available_on_lane().filter(|e| e.root_dir() != "." || root_core).collect();
    let all_dirs: Vec<String> = entries.iter().map(|e| e.root_dir().to_string()).collect();
    let targets = make_targets(ws, &repo, &entries, only);
    report.components = targets.len();
    // (each component's env, for its compile error in bitx.log)
    let env_of: HashMap<String, String> = targets.iter().map(|t| (t.id.to_string(), t.env.as_ref().map(|(e, v)| format!("{e}@{v}")).unwrap_or_else(|| "no env".into()))).collect();
    // manifest mode: a package with its own build script builds itself (bitx build runs it) - its output is its
    // own dist/, linked as it is; compiling it here would put an env's output in its place
    // (a .bitmap component imported from a manifest-mode repository with its own package.json too)
    let (targets, own_build): (Vec<Target>, Vec<Target>) = targets.into_iter().partition(|t| !crate::package_script::builds_itself(&ws.root, &t.root_dir));
    report.components -= own_build.len();
    // crates, Python projects, Java modules: built by their core env's toolchain, once per env, not by the JS
    // pipeline (a missing toolchain fails its components, not the rest of the workspace)
    let mut targets = targets;
    for env in crate::core_envs::all() {
        let (mine, rest): (Vec<Target>, Vec<Target>) = targets.into_iter().partition(|t| crate::core_envs::for_dir(&ws.root, &ws.root.join(&t.root_dir)).is_some_and(|e| e.toolchain() == env.toolchain()));
        targets = rest;
        if mine.is_empty() {
            continue;
        }
        let dirs: Vec<String> = mine.iter().map(|t| t.root_dir.clone()).collect();
        let failed = env.compile(ws, &dirs).unwrap_or_else(|e| dirs.iter().map(|d| (d.clone(), format!("{e:#}"))).collect());
        for t in &mine {
            if let Some((_, why)) = failed.iter().find(|(d, _)| *d == t.root_dir) {
                report.errors.push((t.id.clone(), why.clone()));
            }
        }
        report.compiled += mine.len() - failed.len();
        report.envs.insert(env.toolchain().name().into(), (env.compile_label(ws).into(), mine.len()));
    }

    // workspace envs first: their components' compiler setup is read from the envs' compiled dist. And what the envs
    // load from the workspace with them - the env one extends, a tester or compiler component it uses, theirs in turn:
    // loading an env whose dependency has no dist yet fails ("no env file", "Cannot find package"), so a fresh clone
    // or install compiled them only on the next run
    let ws_env_ids: Vec<String> = {
        let mut ids: Vec<String> = targets
            .iter()
            .filter_map(|t| t.env.as_ref().map(|(e, _)| e.clone()))
            .filter(|e| targets.iter().any(|t| t.id.to_string() == *e))
            .collect();
        ids.sort();
        ids.dedup();
        envs_workspace_closure(ws, &targets, &all_dirs, ids)
    };
    // only when that pass is smaller than this one: an env that is its own env (bit's teambit.harmony/node, an env
    // component on itself) or envs on each other would ask for the same pass again, forever ("thread 'main' has
    // overflowed its stack") - they compile in this pass, together
    let envs_first = if ws_env_ids.is_empty() || ws_env_ids.len() >= targets.len() { None } else { Some(compile_with(ws, &ws_env_ids, force, host)?) };
    let targets: Vec<Target> = targets.into_iter().filter(|t| envs_first.is_none() || !ws_env_ids.contains(&t.id.to_string())).collect();

    // dist goes into the component's own linked package only: one that is still the installed package (imported a
    // moment ago, its link not made yet - a watcher compiles a new component as soon as .bitmap names it) is
    // linked first
    let unlinked: Vec<String> = targets.iter().filter(|t| !is_component_link_dir(&nm, &t.package_name)).map(|t| t.id.to_string()).collect();
    let link_error = if unlinked.is_empty() { None } else { crate::install::link(ws, &unlinked, None).err().map(|e| format!(" ({e:#})")) };

    let mut profiles = make_profiles(ws, &nm, &entries, &targets);
    // an env whose compiler() bitx found nowhere in its class chain (one it couldn't follow) is asked itself: a
    // component its env can compile is never skipped as having no compiler
    // and the package directory an env's own compiler writes into (legacy's compiler.getDistDir(): a VS Code
    // extension's esbuild compiler writes `out`), when it isn't `dist`
    let mut dist_dirs: HashMap<(String, String), String> = HashMap::new();
    for ((env, version), p) in profiles.iter_mut() {
        // (and one whose compiler bitx can't read - a tsconfig it can't find: the env answers for itself)
        let unread = matches!(p.kind, CompilerKind::NoCompiler | CompilerKind::Unreadable(_));
        let Some(main) = p.env_dir.as_deref().filter(|_| unread || p.kind == CompilerKind::Env).and_then(env_main_file) else { continue };
        if let Ok(r) = host.call(json!({ "type": "env-compiler-probe", "envId": env, "envVersion": version, "envMain": main, "rootDir": ws.root })) {
            if r["compiler"].as_bool() == Some(true) {
                if unread {
                    p.kind = CompilerKind::Env;
                    p.label = "the env's own compiler (env host)".into();
                }
                if let Some(d) = r["distDir"].as_str().filter(|d| *d != "dist") {
                    dist_dirs.insert((env.clone(), version.clone()), d.to_string());
                }
            }
        }
    }
    let profiles = profiles;
    // each component's directory by id, for an env's compiler asking the workspace for one (workspace.componentDir)
    let component_dirs: serde_json::Map<String, Value> = entries.iter().map(|e| (e.id().to_string(), json!(e.root_dir()))).collect();

    let cache_path = nm.join(CACHE);
    let cache: HashMap<String, String> = fs::read(&cache_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let new_cache = Mutex::new(cache.clone());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let counters = Mutex::new((0usize, 0usize, 0usize, 0usize)); // compiled, up to date, files, copied
    let errors = Mutex::new(Vec::new());
    let unsupported = Mutex::new(Vec::new());
    let skipped = Mutex::new(Vec::new());
    let host_files = std::sync::atomic::AtomicUsize::new(0);

    crate::progress::phase("compiling components", targets.len());
    targets.par_iter().for_each(|t| {
        let _tick = TickOnDrop;
        let profile = match &t.env {
            Some(k) => profiles.get(k).cloned(),
            None => None,
        }
        .unwrap_or_else(|| Profile { label: "?".into(), kind: CompilerKind::Unsupported("no env".into()), env_dir: None });
        if let CompilerKind::Unsupported(why) = &profile.kind {
            unsupported.lock().unwrap().push((t.id.clone(), why.clone()));
            return;
        }
        if let CompilerKind::Unreadable(why) = &profile.kind {
            errors.lock().unwrap().push((t.id.clone(), format!("bitx couldn't determine its env's compiler, nor could the env host: {why}")));
            return;
        }
        if profile.kind == CompilerKind::NoCompiler {
            let env = t.env.as_ref().map(|(e, _)| e.as_str()).unwrap_or_default();
            skipped.lock().unwrap().push((t.id.clone(), format!("the env \"{env}\" provides no compiler")));
            return;
        }
        let res = (|| -> Result<Option<(usize, usize)>> {
            let prefix = format!("{}/", t.root_dir);
            let nested: Vec<String> = all_dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
            let mut files = component_files(&ignore, &t.root_dir, &nested)?;
            let src_root = ws.root.join(&t.root_dir);
            let pkg_dir = nm.join(&t.package_name);
            if !is_component_link_dir(&nm, &t.package_name) {
                return Err(anyhow!(
                    "node_modules/{} isn't this component's linked package (an installed package, or a link into node_modules/.pnpm), and linking it failed{}: not compiled, so nothing is written into the installed package - run {BIT} link {}",
                    t.package_name,
                    link_error.as_deref().unwrap_or(""),
                    t.id
                ));
            }
            let dist_dir = t.env.as_ref().and_then(|k| dist_dirs.get(k)).map(String::as_str).unwrap_or("dist");
            let dist = pkg_dir.join(dist_dir);
            // cache key: compiler profile + every file's path and content
            let mut h = format!("rev{COMPILER_REV}\n{:?}\n", profile.kind);
            if let CompilerKind::Babel { config } = &profile.kind {
                // the env's Babel config is part of the compiler
                h.push_str(&crate::hash::sha1_hex(&fs::read(config).unwrap_or_default()));
                h.push('\n');
            }
            if profile.kind == CompilerKind::Env {
                // the env's own compiler: its env file stands for its setup
                let main = profile.env_dir.as_deref().and_then(env_main_file).map(|m| fs::read(m).unwrap_or_default()).unwrap_or_default();
                h.push_str(&crate::hash::sha1_hex(&main));
                h.push('\n');
            }
            // (a file renamed or removed between the listing and its read - an editor's or an agent's rename while
            // `bitx start` watches - lists them once more; still gone, the error names it)
            let setup = h;
            let mut tries = 0;
            let (h, contents) = loop {
                let mut h = setup.clone();
                let mut contents = Vec::with_capacity(files.len());
                let mut gone = None;
                for f in &files {
                    let bytes = match fs::read(&f.abs) {
                        Ok(b) => b,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            gone = Some(f.relative_path.clone());
                            break;
                        }
                        Err(e) => return Err(e).with_context(|| format!("reading {}", f.relative_path)),
                    };
                    h.push_str(&f.relative_path);
                    h.push(':');
                    h.push_str(&crate::hash::sha1_hex(&bytes));
                    h.push('\n');
                    contents.push(bytes);
                }
                match gone {
                    None => break (h, contents),
                    Some(file) if tries > 0 => return Err(anyhow!("{file} was renamed or deleted while compiling")),
                    Some(_) => {
                        tries += 1;
                        files = component_files(&ignore, &t.root_dir, &nested)?;
                    }
                }
            };
            let key = crate::hash::sha1_hex(h.as_bytes());
            // (and its output still there: a legacy install or compile rewrites node_modules/<package>, and a dist
            // missing a file - an app's .bit-app.js - left `bitx run` with no app to start)
            // (an env's own compiler decides its outputs: an Angular library's compile leaves dist empty)
            if !force && cache.get(&t.package_name) == Some(&key) && dist.is_dir() && (profile.kind == CompilerKind::Env || outputs_present(&dist, &files)) {
                return Ok(None);
            }
            // the package may have been replaced since it was checked: an install elsewhere linking the installed
            // package back while this compiled. Looked at again before each write into it, so nothing goes through
            // the installed package's link
            let still_linked = || {
                anyhow::ensure!(
                    is_component_link_dir(&nm, &t.package_name),
                    "node_modules/{} was replaced while compiling (no longer this component's linked package): not compiled, so nothing is written into the installed package - run {BIT} link {}",
                    t.package_name,
                    t.id
                );
                Ok(())
            };
            still_linked()?;
            // the package's file links follow the component's files: a removed source file leaves no dangling link
            // (a dev server or tsc would trip over it), a new one is linked
            prune_package_links(&pkg_dir, &src_root, &files, dist_dir);
            let tmp = pkg_dir.join(format!(".dist-{}", uuid::Uuid::new_v4().simple()));
            let swapped = (|| -> Result<(usize, usize)> {
                let (n_files, n_copied) = if profile.kind == CompilerKind::Env {
                    let env = t.env.as_ref().map(|(e, v)| (e.as_str(), v.as_str())).unwrap_or_default();
                    emit_env(&profile, env, &t.id, &files, &src_root, &pkg_dir, &tmp, ws, &component_dirs, host, &host_files)?
                } else {
                    emit(&profile, &t.root_dir, &files, &contents, &src_root, &tmp, &host, &host_files)?
                };
                fs::create_dir_all(&tmp)?;
                still_linked()?;
                // a dist that's a link (to another package's build) is replaced, never synced through
                if fs::symlink_metadata(&dist).is_ok_and(|m| m.file_type().is_symlink()) {
                    crate::platform::remove_link(&dist);
                }
                if dist.is_dir() {
                    // only what changed is replaced: an unchanged output keeps its file (and mtime), so a dev server
                    // watching dist rebuilds just the modules that changed (an untouched composition file would
                    // otherwise force a full reload instead of a hot update)
                    sync_dir(&tmp, &dist)?;
                } else {
                    if dist.exists() {
                        fs::remove_file(&dist)?;
                    }
                    // another bitx compiling the same component (a watcher and an import's compile) may have put its
                    // dist there meanwhile: a directory isn't renamed over, its files are synced instead
                    if let Err(e) = fs::rename(&tmp, &dist) {
                        anyhow::ensure!(dist.is_dir(), "writing {}: {e}", dist.display());
                        sync_dir(&tmp, &dist)?;
                    }
                }
                Ok((n_files, n_copied))
            })();
            // never leave the temp output behind, whatever happened
            let _ = fs::remove_dir_all(&tmp);
            let (n_files, n_copied) = swapped?;
            new_cache.lock().unwrap().insert(t.package_name.clone(), key);
            Ok(Some((n_files, n_copied)))
        })();
        let mut c = counters.lock().unwrap();
        match res {
            Ok(Some((f, cp))) => {
                c.0 += 1;
                c.2 += f;
                c.3 += cp;
            }
            Ok(None) => c.1 += 1,
            Err(e) => errors.lock().unwrap().push((t.id.clone(), format!("{e:#}"))),
        }
    });

    let (compiled, up_to_date, files, copied) = counters.into_inner().unwrap();
    // legacy root components (opt-in): their injected copies of the components get the new dist
    if compiled > 0 {
        crate::install::roots::refresh_dists(ws, &targets.iter().map(|t| t.package_name.clone()).collect::<Vec<_>>())?;
    }
    report.compiled += compiled;
    report.up_to_date = up_to_date;
    report.files = files;
    report.copied = copied;
    report.errors.extend(errors.into_inner().unwrap());
    report.unsupported = unsupported.into_inner().unwrap();
    report.skipped = skipped.into_inner().unwrap();
    report.skipped.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    report.host_files = host_files.into_inner();
    report.errors.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    report.unsupported.sort_by(|a, b| a.0.to_string().cmp(&b.0.to_string()));
    for t in &targets {
        let Some(k) = &t.env else { continue };
        let label = profiles.get(k).map(|p| p.label.clone()).unwrap_or_default();
        report.envs.entry(k.0.clone()).or_insert_with(|| (label, 0)).1 += 1;
    }
    if nm.is_dir() {
        fs::write(&cache_path, serde_json::to_vec(&new_cache.into_inner().unwrap())?)?;
    }
    // an env compiled: the host's loaded compilers may be its previous version
    if report.compiled > 0 && targets.iter().any(|t| env_main_file(&nm.join(&t.package_name)).is_some()) {
        host.restart();
    }
    // (this pass's: the envs' own pass logged its)
    for line in compile_error_lines(&report.errors, &env_of) {
        crate::progress::log_file(&line);
    }
    if let Some(first) = envs_first {
        report.compiled += first.compiled;
        report.up_to_date += first.up_to_date;
        report.files += first.files;
        report.copied += first.copied;
        report.host_files += first.host_files;
        report.errors.extend(first.errors);
        report.unsupported.extend(first.unsupported);
        report.skipped.extend(first.skipped);
        for (env, (label, n)) in first.envs {
            report.envs.entry(env).or_insert_with(|| (label, 0)).1 += n;
        }
    }
    report.env_not_installed = envs_not_installed(&report.unsupported);
    report.ms = t0.elapsed().as_millis();
    if report.compiled > 0 && nm.is_dir() {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = fs::write(nm.join(LAST), serde_json::to_vec(&serde_json::json!({ "by": compiled_by(), "at": at }))?);
    }
    Ok(report)
}

/// `envs` with the workspace components they import (by package name), and theirs in turn: what has to be compiled
/// before the envs can be loaded. Only components among `targets` (this pass's), sorted.
fn envs_workspace_closure(ws: &Workspace, targets: &[Target], all_dirs: &[String], envs: Vec<String>) -> Vec<String> {
    if envs.is_empty() {
        return envs;
    }
    let by_package: HashMap<&str, &Target> = targets.iter().map(|t| (t.package_name.as_str(), t)).collect();
    let Ok(ignore) = WorkspaceIgnore::new(&ws.root, false) else { return envs };
    let mut seen: std::collections::BTreeSet<String> = envs.iter().cloned().collect();
    let mut queue: Vec<String> = envs;
    while let Some(id) = queue.pop() {
        let Some(t) = targets.iter().find(|t| t.id.to_string() == id) else { continue };
        let prefix = format!("{}/", t.root_dir);
        let nested: Vec<String> = all_dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
        let Ok(files) = component_files(&ignore, &t.root_dir, &nested) else { continue };
        for f in files {
            let Ok(src) = fs::read_to_string(&f.abs) else { continue };
            for spec in crate::deps::scan_file(&f.relative_path, &src).unwrap_or_default() {
                if let Some(dep) = by_package.get(crate::deps::package_name(&spec)) {
                    let dep_id = dep.id.to_string();
                    if seen.insert(dep_id.clone()) {
                        queue.push(dep_id);
                    }
                }
            }
        }
    }
    seen.into_iter().collect()
}

/// A compile's errors for bitx.log, one line per env (`env_of`: component id → env): how many failed, and the first few
/// with their error's first line. One the process logged before as it is (a watch compiling the same broken file
/// again) isn't logged again.
fn compile_error_lines(errors: &[(ComponentId, String)], env_of: &HashMap<String, String>) -> Vec<String> {
    static LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let lines = group_compile_errors(errors, env_of);
    let mut logged = LOGGED.lock().unwrap_or_else(|p| p.into_inner());
    let logged = logged.get_or_insert_with(HashSet::new);
    lines.into_iter().filter(|l| logged.insert(l.clone())).collect()
}

/// How many components of a compile error list it names in full, per env.
const COMPILE_ERRORS_NAMED: usize = 5;

fn group_compile_errors(errors: &[(ComponentId, String)], env_of: &HashMap<String, String>) -> Vec<String> {
    let mut by_env: BTreeMap<&str, Vec<&(ComponentId, String)>> = BTreeMap::new();
    for e in errors {
        let env = env_of.get(&e.0.to_string()).map(String::as_str).unwrap_or("unknown env");
        by_env.entry(env).or_default().push(e);
    }
    by_env
        .into_iter()
        .map(|(env, list)| {
            let n = list.len();
            let mut line = format!("compile: {n} component{} with {env} failed to compile", if n == 1 { "" } else { "s" });
            for (id, why) in list.iter().take(COMPILE_ERRORS_NAMED) {
                let first = why.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("failed");
                line.push_str(&format!("\n  {id}: {}", crate::progress::clip(first, 300)));
            }
            if n > COMPILE_ERRORS_NAMED {
                line.push_str(&format!("\n  … and {} more", n - COMPILE_ERRORS_NAMED));
            }
            line
        })
        .collect()
}

const LAST: &str = ".bitx-compile-last.json";

/// Who's compiling, from the command this process runs (the watcher, `bitx run`, an install).
fn compiled_by() -> String {
    match std::env::args().nth(1).as_deref() {
        Some("watch") => "the watcher".into(),
        Some(cmd @ ("run" | "start" | "install" | "test" | "compile" | "build" | "snap" | "tag")) => format!("bitx {cmd}"),
        _ => "bitx".into(),
    }
}

/// When the workspace last compiled something and what did it: (by, unix seconds).
pub fn last_compile(ws: &Workspace) -> Option<(String, u64)> {
    let v: serde_json::Value = serde_json::from_slice(&fs::read(ws.root.join("node_modules").join(LAST)).ok()?).ok()?;
    Some((v["by"].as_str()?.to_string(), v["at"].as_u64()?))
}

/// Whether `e` is one of the components `only` names: by id, name, id suffix, or directory (relative to the
/// workspace root or the current directory, `./` prefixed or not - legacy's `compile nested/comp1`).
fn select(ws: &Workspace, e: &crate::workspace::BitMapEntry, only: &[String]) -> bool {
    only.is_empty()
        || only.iter().any(|o| e.id().to_string() == *o || e.id().name == *o || e.id().to_string().ends_with(&format!("/{o}")) || crate::show::find_entry(ws, std::slice::from_ref(e), o).is_some())
}

/// Every workspace component (available on the current lane) with its rootDir and env (id, version), as
/// compile finds them.
pub(crate) fn component_envs(ws: &Workspace) -> Result<Vec<(ComponentId, String, Option<(String, String)>)>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    // (a crate, a Python project, a Java module: its own toolchain's, never a JavaScript env's - no Node, no Bit runtime)
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| e.root_dir() != "." && e.is_available_on_current_lane() && crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_none()).collect();
    Ok(make_targets(ws, &repo, &entries, &[]).into_iter().map(|t| (t.id, t.root_dir, t.env)).collect())
}

/// What to compile: each selected component with its package name and env (stored, else configured).
fn make_targets(ws: &Workspace, repo: &Repository, entries: &[&crate::workspace::BitMapEntry], only: &[String]) -> Vec<Target> {
    // the workspace context for never-snapped components' envs: built once, on the first one
    let all: Vec<crate::workspace::BitMapEntry> = entries.iter().map(|x| (*x).clone()).collect();
    let config = std::sync::OnceLock::new();
    let ctx = std::sync::OnceLock::new();
    let ctx = || ctx.get_or_init(|| crate::fs_version::WorkspaceContext::new(&ws.root, &all, config.get_or_init(|| ws.config().ok().flatten()).as_ref()));
    entries
        .par_iter()
        .filter(|e| select(ws, e, only))
        .map(|e| {
            let id = e.id();
            let version = ModelComponent::load(repo, &id).ok().flatten().and_then(|m| m.resolve(e.version())).and_then(|h| Version::load(repo, &h).ok().flatten());
            // (the workspace's current name first, as install links it)
            let package_name = crate::deps::detect::workspace_package_name(&id).or_else(|| version.as_ref().and_then(crate::install::recorded_package_name)).unwrap_or_else(|| component_package_name(&id));
            let env = match &version {
                // (an env version .bitmap sets for it - `bitx env set x env@<version>`, not snapped yet - over the
                // stored one: the version install lays out for it and Bit's runtime loads)
                // then the env legacy's calculateEnv loads for it: its config's env (the envs aspect's `env`, from
                // .bitmap, component.json, the Version and the variants), not the env data the Version recorded - an
                // env that didn't load when it was snapped left Bit's default env there (teambit.harmony/node) while
                // its config names the team's env
                Some(v) => bitmap_env_version(e).or_else(|| calculated_env(ws, ctx(), e, v)).or_else(|| crate::install::env_with_version(v)).or_else(|| v.env().map(|e| (e.split('@').next().unwrap_or(&e).to_string(), String::new()))),
                // never snapped: the env the workspace configures for it (variants / component config), else legacy's default
                None => Some(configured_env(ctx(), e).unwrap_or_else(|| ("teambit.harmony/node".to_string(), String::new()))),
            };
            Target { id, root_dir: e.root_dir().to_string(), package_name, env }
        })
        .collect()
}

/// Whether `env` (`id` or `id@version`) answers legacy's `environment.getCompiler?.()` - what legacy's MissingDists
/// asks (compiler's addMissingDistsIssue): Bit's core envs (react, node, aspect, mdx and the envs composed of them)
/// and the envs built on them (`react.compose(...)`, a class extending a core env) have it; a harmony-style env
/// (`*.bit-env.js` with `compiler()`) and the empty env don't. An env legacy can't load (not installed, or failing)
/// leaves its components on teambit.harmony/node, which has one. Memoized per workspace and env for the process.
pub fn env_has_compiler(ws: &Workspace, env: &str) -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), bool>>> = OnceLock::new();
    let key = (ws.root.clone(), env.to_string());
    if let Some(v) = CACHE.get_or_init(Default::default).lock().unwrap().get(&key) {
        return *v;
    }
    let has = env_has_get_compiler(ws, env);
    CACHE.get_or_init(Default::default).lock().unwrap().insert(key, has);
    has
}

/// Core packages whose env class implements getCompiler (2.2.164: react.env, node.env, aspect.env, mdx.env).
const GET_COMPILER_PACKAGES: [&str; 4] = ["@teambit/react", "@teambit/node", "@teambit/aspect", "@teambit/mdx"];

fn env_has_get_compiler(ws: &Workspace, env: &str) -> bool {
    let (cid, version) = ComponentId::parse(env);
    let id = cid.to_string();
    if id == "teambit.harmony/empty-env" {
        return false;
    }
    // the other core envs: react, node, react-native, aspect, envs' env, core-aspect-env, mdx, readme
    if id.starts_with("teambit.") && crate::deps::core_aspects::is_core_aspect_id(&id) {
        return true;
    }
    let nm = ws.root.join("node_modules");
    let (pid, _) = ComponentId::parse_scoped(&id);
    let pkg = component_package_name(&pid);
    let version = version.unwrap_or_default();
    let in_ws = ws.bitmap().ok().and_then(|b| b.entries.iter().find(|e| e.id().to_string() == id).map(|e| e.root_dir().to_string()));
    let dir = match in_ws {
        Some(root) => nm.join(&pkg).canonical().unwrap_or_else(|_| ws.root.join(root)),
        None => match find_package_version(&nm, &pkg, &version).or_else(|| find_package_version(&nm, &pkg, "")) {
            Some(d) => d,
            None => return true,
        },
    };
    dir_has_get_compiler(&dir, 0)
}

/// An env package's env class has getCompiler: its env file defines it (or transforms a core env), or it extends a
/// class that does; an aspect-style env (a `*.main.runtime.js` provider composing a core env) has it.
fn dir_has_get_compiler(dir: &Path, depth: usize) -> bool {
    let Some(main) = env_main_file(dir) else { return true };
    let Ok(src) = fs::read_to_string(&main) else { return true };
    if LEGACY_STYLE_MARKERS.iter().any(|m| src.contains(m)) {
        return true;
    }
    match parent_env_package(&src) {
        Some(parent) if GET_COMPILER_PACKAGES.contains(&parent.as_str()) => true,
        Some(parent) if depth < 4 => resolve_package(dir, &parent).is_some_and(|d| dir_has_get_compiler(&d, depth + 1)),
        _ => false,
    }
}

/// One compiler profile per env version.
fn make_profiles(ws: &Workspace, nm: &Path, entries: &[&crate::workspace::BitMapEntry], targets: &[Target]) -> HashMap<(String, String), Profile> {
    let ws_envs: HashMap<String, String> = entries.iter().map(|e| (e.id().to_string(), e.root_dir().to_string())).collect();
    let mut profiles: HashMap<(String, String), Profile> = HashMap::new();
    for t in targets {
        let Some(key) = t.env.clone() else { continue };
        if !profiles.contains_key(&key) {
            let p = env_profile(ws, nm, &key.0, &key.1, &ws_envs).unwrap_or_else(|e| Profile { label: "?".into(), kind: CompilerKind::Unsupported(format!("{e:#}")), env_dir: None });
            profiles.insert(key, p);
        }
    }
    profiles
}

/// The env and its version a .bitmap entry's config sets (`teambit.envs/envs: { env }` and that env's `<id>@<version>`
/// entry, as `bitx env set x env@1.0.0` writes them). None when it sets no env, or none with a version.
fn bitmap_env_version(e: &crate::workspace::BitMapEntry) -> Option<(String, String)> {
    let config = e.config()?;
    let env = config.get("teambit.envs/envs")?["env"].as_str()?;
    let env = env.split('@').next().unwrap_or(env);
    config.keys().find_map(|k| k.split_once('@').filter(|(id, v)| *id == env && !v.is_empty()).map(|(id, v)| (id.to_string(), v.to_string())))
}

/// A snapped component's env as legacy calculates it on load (envs.calculateEnv): the env its merged config names
/// (with the version its extension entry pins), else the first env among its aspects - what `status` resolves, and a
/// snap records. None: the same env the Version recorded (its stored env and version are used), or an env that isn't
/// installed - legacy can't load it either and falls back, as the Version recorded.
fn calculated_env(ws: &Workspace, ctx: &crate::fs_version::WorkspaceContext, e: &crate::workspace::BitMapEntry, v: &Version) -> Option<(String, String)> {
    let bare = |s: &str| s.split('@').next().unwrap_or(s).to_string();
    let recorded = v.env().map(|e| bare(&e));
    // (the Version consistent with itself and nothing on the workspace side to change it: the stored env, no load)
    let configured = v.value["extensions"].as_array().into_iter().flatten().find(|x| ext_id(x).as_deref() == Some(crate::fs_version::ENVS_ASPECT)).and_then(|x| x["config"]["env"].as_str()).map(bare);
    if configured.is_some() && configured == recorded && !ctx.may_set_env(e) {
        return None;
    }
    let (_, issues) = crate::fs_version::from_filesystem(ctx, e, &[], &Default::default(), v).ok()?;
    let env = issues.env?;
    let (id, version) = match env.split_once('@') {
        Some((id, ver)) => (id.to_string(), ver.to_string()),
        None => (env, String::new()),
    };
    if Some(&id) == recorded.as_ref() {
        return None;
    }
    // an exported env that isn't installed: legacy can't load it, its components stay on the env the Version recorded
    let nm = ws.root.join("node_modules");
    let workspace_env = ctx.components.contains_key(&ctx.parse_id(&id).0);
    if !crate::env_policy::is_core_env(&id) && !workspace_env {
        let pkg = component_package_name(&ComponentId::parse_scoped(&id).0);
        find_package_version(&nm, &pkg, &version).or_else(|| find_package_version(&nm, &pkg, ""))?;
    }
    Some((id, version))
}

/// A new component's env from the workspace config (`teambit.envs/envs` in its variants), as (id, version).
fn configured_env(ctx: &crate::fs_version::WorkspaceContext, e: &crate::workspace::BitMapEntry) -> Option<(String, String)> {
    let probe = Version { hash: String::new(), value: json!({ "extensions": [] }) };
    let (_, issues) = crate::fs_version::from_filesystem(ctx, e, &[], &Default::default(), &probe).ok()?;
    let env = issues.env?;
    Some(match env.split_once('@') {
        Some((id, v)) => (id.to_string(), v.to_string()),
        None => (env, String::new()),
    })
}

/// Counts a component as done however its compile ends.
struct TickOnDrop;
impl Drop for TickOnDrop {
    fn drop(&mut self) {
        crate::progress::tick();
    }
}

/// Files the compiler transpiles (TypescriptCompiler.isFileSupported with compileJs/compileJsx; Babel likewise).
fn supported(kind: &CompilerKind, rel: &str) -> bool {
    if rel.ends_with(".d.ts") {
        return false;
    }
    match kind {
        CompilerKind::Typescript { .. } | CompilerKind::BabelAspect => {
            [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx"].iter().any(|e| rel.ends_with(e))
        }
        CompilerKind::Mdx | CompilerKind::Babel { .. } | CompilerKind::Copy | CompilerKind::Env | CompilerKind::NoCompiler | CompilerKind::Unsupported(_) | CompilerKind::Unreadable(_) => false,
    }
}

/// Transpile (or copy) a component's files into `out`, with its env's compiler: SWC natively, the env's
/// own compilers in the env host for MDX and for files SWC refuses. Returns (transpiled, copied).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit(
    profile: &Profile,
    label: &str,
    files: &[crate::workspace::files::ComponentFile],
    contents: &[Vec<u8>],
    src_root: &Path,
    out: &Path,
    host: &crate::env_host::EnvHost,
    host_files: &std::sync::atomic::AtomicUsize,
) -> Result<(usize, usize)> {
    let tmp = out;
    let (mut n_files, mut n_copied) = (0, 0);
    for (f, bytes) in files.iter().zip(contents) {
        let rel = &f.relative_path;
        let src = || String::from_utf8_lossy(bytes).to_string();
        let outputs: Option<Vec<(String, String)>> = match &profile.kind {
            CompilerKind::Mdx if mdx_candidate(rel) => {
                let job = host_job(profile, rel, src_root, src()).expect("an mdx job");
                let r = host.call(job).with_context(|| format!("{}/{rel}", label))?;
                host_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                host_outputs(&r)
            }
            CompilerKind::Babel { .. } => {
                let job = host_job(profile, rel, src_root, src()).expect("a babel job");
                let r = host.call(job).with_context(|| format!("{}/{rel}", label))?;
                if r["copy"].as_bool() != Some(true) {
                    host_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                host_outputs(&r)
            }
            // the env's own compiler, as legacy compiles: SWC's output isn't the same (its CommonJS exports are
            // getters, which `jest.spyOn` of a module export can't redefine; TypeScript and Babel assign them)
            CompilerKind::Typescript { options, esm, ts } if profile.env_dir.is_some() && supported(&profile.kind, rel) => {
                let mut options = options.clone();
                if *esm {
                    options["module"] = json!("ESNext");
                }
                let (ts_dir, ts_own) = typescript_source(ts, profile.env_dir.as_deref()).unzip();
                let job = json!({ "type": "ts", "envDir": profile.env_dir, "tsFallbackDir": react_runtime_dir(), "tsDir": ts_dir, "tsOwn": ts_own, "file": rel, "componentDir": src_root, "content": src(), "options": options });
                let r = host.call(job).with_context(|| format!("{}/{rel}", label))?;
                host_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                host_outputs(&r)
            }
            CompilerKind::BabelAspect if profile.env_dir.is_some() && supported(&profile.kind, rel) => {
                let dir = profile.env_dir.as_ref().unwrap();
                let job = json!({ "type": "babel", "envDir": dir, "babelOptionsFrom": dir.join("dist").join("babel").join("babel-config.js"), "file": rel, "componentDir": src_root, "content": src() });
                let r = host.call(job).with_context(|| format!("{}/{rel}", label))?;
                if r["copy"].as_bool() != Some(true) {
                    host_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                host_outputs(&r)
            }
            // no env compiler to run (Bit's runtime not installed): SWC, configured like it
            kind if supported(kind, rel) => match transpile(kind, rel, &src(), &src_root) {
                Ok((code, map)) => {
                    let out_rel = js_path(rel);
                    let base = Path::new(&out_rel).file_name().unwrap().to_string_lossy().to_string();
                    Some(match map {
                        Some(m) => vec![(out_rel.clone(), format!("{}\n//# sourceMappingURL={base}.map", code.trim_end())), (format!("{out_rel}.map"), m)],
                        None => vec![(out_rel, code)],
                    })
                }
                // SWC refused the file (e.g. syntax TypeScript tolerates): the env's own TypeScript
                Err(swc_err) => match (kind, &profile.env_dir) {
                    (CompilerKind::Typescript { options, esm, ts }, Some(dir)) => {
                        let mut options = options.clone();
                        if *esm {
                            options["module"] = json!("ESNext");
                        }
                        let (ts_dir, ts_own) = typescript_source(ts, Some(dir)).unzip();
                        let job = json!({ "type": "ts", "envDir": dir, "tsDir": ts_dir, "tsOwn": ts_own, "file": rel, "componentDir": src_root, "content": src(), "options": options });
                        let r = host.call(job).map_err(|e| anyhow!("{}/{rel}: {swc_err:#}\n(env TypeScript fallback failed too: {e:#})", label))?;
                        host_files.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        host_outputs(&r)
                    }
                    _ => return Err(swc_err.context(format!("{}/{rel}", label))),
                },
            },
            _ => None,
        };
        match outputs {
            Some(outs) => {
                for (out_rel, text) in outs {
                    let out = tmp.join(&out_rel);
                    fs::create_dir_all(out.parent().unwrap())?;
                    fs::write(&out, text)?;
                }
                n_files += 1;
            }
            None => {
                let out = tmp.join(rel);
                fs::create_dir_all(out.parent().unwrap())?;
                fs::write(&out, bytes)?;
                n_copied += 1;
            }
        }
    }
    Ok((n_files, n_copied))
}

/// A component through its env's own compiler in the env host (legacy's ComponentCompiler with that compiler): the
/// host writes its outputs into `out`. Returns (transpiled, copied).
#[allow(clippy::too_many_arguments)]
fn emit_env(
    profile: &Profile,
    (env, env_version): (&str, &str),
    id: &ComponentId,
    files: &[ComponentFile],
    src_root: &Path,
    pkg_dir: &Path,
    out: &Path,
    ws: &Workspace,
    component_dirs: &serde_json::Map<String, Value>,
    host: &crate::env_host::EnvHost,
    host_files: &std::sync::atomic::AtomicUsize,
) -> Result<(usize, usize)> {
    let main = profile.env_dir.as_deref().and_then(env_main_file).ok_or_else(|| anyhow!("{id}: the env {env} has no env file to load its compiler from"))?;
    fs::create_dir_all(out)?;
    let files: Vec<Value> = files.iter().map(|f| json!({ "path": f.abs, "relative": f.relative_path })).collect();
    let job = json!({
        "type": "env-compile",
        "envId": env,
        "envVersion": env_version,
        "envMain": main,
        "rootDir": ws.root,
        "componentId": id.to_string(),
        "componentDir": src_root,
        "componentDirs": component_dirs,
        "packageDir": pkg_dir,
        "files": files,
        "out": out,
    });
    let r = host.call(job).with_context(|| format!("{id}: the env {env}'s compiler"))?;
    let transpiled = r["transpiled"].as_u64().unwrap_or(0) as usize;
    host_files.fetch_add(transpiled, std::sync::atomic::Ordering::Relaxed);
    Ok((transpiled, r["copied"].as_u64().unwrap_or(0) as usize))
}

/// Bit's React env in the installed runtime (not installing it): the TypeScript an aspect env built on it compiles with
fn react_runtime_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| crate::ui::runtime::bit_core_if_installed().and_then(|r| find_package_version(&r, "@teambit/react", ""))).clone()
}

/// Whether a compiler() body hands TypescriptCompiler its own TypeScript (`TypescriptCompiler.from({ typescript, … })`,
/// `typescript: ts`, Babel's `typescript: _typescript().default`): legacy compiles with that one, not the compiler
/// package's.
fn passes_own_typescript(body: &str) -> bool {
    let Some(i) = body.find("TypescriptCompiler") else { return false };
    let rest = &body[i..];
    rest.match_indices("typescript").any(|(k, _)| {
        let before = rest[..k].chars().next_back();
        let after = rest[k + "typescript".len()..].trim_start().chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.' || c == '/' || c == '@' || c == '-' || c == '\'' || c == '"')
            && matches!(after, Some(',' | '}' | ':'))
    })
}

/// Where a TypescriptCompiler's TypeScript resolves from, and whether that's the env's own `typescript` (true) or the
/// compiler package's (false). Core envs: the `typescript` @teambit/react requires (their env dir, else the React env in
/// Bit's runtime).
pub(crate) fn typescript_source(ts: &TsFrom, env_dir: Option<&Path>) -> Option<(PathBuf, bool)> {
    match ts {
        TsFrom::Core => {
            let react = env_dir.filter(|d| package_name(d).as_deref() == Some("@teambit/react")).map(Path::to_path_buf).or_else(react_runtime_dir)?;
            Some((react, true))
        }
        TsFrom::Env(d) => Some((d.clone(), true)),
        TsFrom::Compiler(d) => Some((d.clone(), false)),
    }
}

/// Bit's aspect env in the installed runtime (not installing it): whose BabelCompiler an aspect env on Bit's own Babel
/// aspect compiles with
fn aspect_runtime_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| crate::ui::runtime::bit_core_if_installed().and_then(|r| find_package_version(&r, "@teambit/aspect", ""))).clone()
}

/// Files the MDX env's compilers may transpile (the rest is copied without asking the host).
fn mdx_candidate(rel: &str) -> bool {
    !rel.ends_with(".d.ts") && [".ts", ".tsx", ".js", ".jsx", ".mdx", ".md"].iter().any(|e| rel.ends_with(e))
}

/// `{"outputs": [{path, text}]}` → files; `{"copy": true}` → None (copied as is)
fn host_outputs(r: &Value) -> Option<Vec<(String, String)>> {
    if r["copy"].as_bool() == Some(true) {
        return None;
    }
    Some(
        r["outputs"]
            .as_array()?
            .iter()
            .filter_map(|o| Some((o["path"].as_str()?.to_string(), o["text"].as_str()?.to_string())))
            .collect(),
    )
}

/// `a/b.tsx` → `a/b.js`, `x.mts` → `x.mjs` (replaceFileExtToJs)
/// Whether each of a component's source files (TypeScript and JavaScript) has its output in `dist`: transpiled
/// (`a/b.tsx` → `a/b.js`) or copied as is.
fn outputs_present(dist: &Path, files: &[ComponentFile]) -> bool {
    files
        .iter()
        .map(|f| f.relative_path.as_str())
        .filter(|rel| !rel.ends_with(".d.ts") && [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx"].iter().any(|e| rel.ends_with(e)))
        .all(|rel| dist.join(js_path(rel)).is_file() || dist.join(rel).is_file())
}

fn js_path(rel: &str) -> String {
    let Some((stem, ext)) = rel.rsplit_once('.') else { return rel.to_string() };
    let new_ext = match ext {
        "mts" => "mjs",
        "cts" => "cjs",
        _ => "js",
    };
    format!("{stem}.{new_ext}")
}

fn transpile(kind: &CompilerKind, rel: &str, src: &str, src_root: &Path) -> Result<(String, Option<String>)> {
    let is_ts = [".ts", ".tsx", ".mts", ".cts"].iter().any(|e| rel.ends_with(e));
    let jsx = rel.ends_with(".tsx") || rel.ends_with(".jsx") || rel.ends_with(".js");
    let parser = if is_ts {
        json!({ "syntax": "typescript", "tsx": rel.ends_with(".tsx"), "decorators": true })
    } else {
        json!({ "syntax": "ecmascript", "jsx": jsx, "decorators": true })
    };
    let opts = match kind {
        CompilerKind::Typescript { options, esm, .. } => swc_options_from_tsconfig(options, *esm, parser),
        CompilerKind::BabelAspect => json!({
            "env": { "targets": { "node": "16" } },
            "jsc": {
                "parser": parser,
                // like Babel's TS preset + class-properties: parameter properties are assigned before field
                // initializers run (native class fields would run first and see them undefined)
                "transform": { "legacyDecorator": true, "decoratorMetadata": true, "useDefineForClassFields": false, "react": { "runtime": "classic" } },
            },
            "module": { "type": "commonjs", "lazy": true, "exportInteropAnnotation": true },
            "sourceMaps": true,
        }),
        CompilerKind::Mdx | CompilerKind::Babel { .. } | CompilerKind::Copy | CompilerKind::Env | CompilerKind::NoCompiler | CompilerKind::Unsupported(_) | CompilerKind::Unreadable(_) => return Err(anyhow!("no native compiler")),
    };
    run_swc(opts, rel, src, src_root)
}

/// tsconfig compilerOptions → SWC options (what ts.transpileModule would do with them).
fn swc_options_from_tsconfig(o: &Value, esm: bool, parser: Value) -> Value {
    let s = |k: &str| o[k].as_str().map(|v| v.to_ascii_lowercase());
    let target = match s("target").as_deref() {
        Some("es3") => "es3",
        Some("es5") => "es5",
        Some("es6") | Some("es2015") => "es2015",
        Some(t @ ("es2016" | "es2017" | "es2018" | "es2019" | "es2020" | "es2021" | "es2022")) => t,
        Some("esnext") | Some("latest") => "esnext",
        Some(_) => "es2022",
        None => "es5",
    }
    .to_string();
    let cjs = if esm {
        false
    } else {
        match s("module").as_deref() {
            Some("commonjs") | Some("umd") | Some("amd") => true,
            Some(_) => false,
            None => target == "es3" || target == "es5",
        }
    };
    let react = match s("jsx").as_deref() {
        Some("react-jsx") => json!({ "runtime": "automatic", "importSource": o["jsxImportSource"].as_str().unwrap_or("react") }),
        Some("react-jsxdev") => json!({ "runtime": "automatic", "development": true, "importSource": o["jsxImportSource"].as_str().unwrap_or("react") }),
        _ => json!({
            "runtime": "classic",
            "pragma": o["jsxFactory"].as_str().unwrap_or("React.createElement"),
            "pragmaFrag": o["jsxFragmentFactory"].as_str().unwrap_or("React.Fragment"),
        }),
    };
    // ES2015-2017: tsc lowers object spread inline (Object.assign), SWC to module-level helpers, which
    // jest.mock() factories reject ("Invalid variable access: _object_spread_props"). Object spread is
    // ES2018, which every Node version Bit supports runs: SWC keeps it native from there.
    let swc_target = if matches!(target.as_str(), "es2015" | "es2016" | "es2017") { "es2018" } else { target.as_str() };
    let es2022_plus = matches!(target.as_str(), "es2022" | "esnext");
    let define_fields = o["useDefineForClassFields"].as_bool().unwrap_or(es2022_plus);
    let mut module = json!({ "type": if cjs { "commonjs" } else { "es6" } });
    // CommonJS whose named exports Node's cjs-module-lexer can see (an ES module importing it gets them, as with
    // tsc's __exportStar / exports.x output)
    if cjs {
        module["exportInteropAnnotation"] = json!(true);
    }
    if cjs && o["esModuleInterop"].as_bool() != Some(true) {
        module["noInterop"] = json!(false);
    }
    json!({
        "jsc": {
            "parser": parser,
            "target": swc_target,
            "transform": {
                "legacyDecorator": o["experimentalDecorators"].as_bool().unwrap_or(false),
                "decoratorMetadata": o["emitDecoratorMetadata"].as_bool().unwrap_or(false),
                "useDefineForClassFields": define_fields,
                "react": react,
            },
        },
        "module": module,
        "sourceMaps": o["sourceMap"].as_bool().unwrap_or(false) || o["inlineSourceMap"].as_bool().unwrap_or(false),
    })
}

fn run_swc(mut opts: Value, rel: &str, src: &str, src_root: &Path) -> Result<(String, Option<String>)> {
    opts["filename"] = json!(rel);
    opts["swcrc"] = json!(false);
    // helpers inline, like tsc without importHelpers (no @swc/helpers dependency)
    opts["jsc"]["externalHelpers"] = json!(false);
    opts["configFile"] = json!(false);
    // a URL in the map: forward slashes on Windows too
    opts["sourceRoot"] = json!(src_root.to_string_lossy().replace('\\', "/"));
    // the component-relative path, as legacy's TypescriptCompiler (transpileModule with fileName = the file's
    // path in the component, sourceRoot = the component dir): `nested/foo.ts`
    opts["sourceFileName"] = json!(rel);
    let options: swc::config::Options = serde_json::from_value(opts).context("swc options")?;
    let cm: Arc<swc_common::SourceMap> = Default::default();
    let compiler = swc::Compiler::new(cm.clone());
    let fm = cm.new_source_file(swc_common::FileName::Real(PathBuf::from(rel)).into(), src.to_string());
    swc_common::GLOBALS.set(&Default::default(), || {
        swc::try_with_handler(cm.clone(), Default::default(), |handler| compiler.process_js_file(fm, handler, &options))
            .map(|out| (out.code, out.map.map(|m| with_source(m, rel))))
            .map_err(|e| anyhow!("{}", e.to_pretty_string()))
    })
}

/// A source map that names its one source even when it has no mappings (an empty file): SWC leaves `sources`
/// empty then, tsc doesn't.
fn with_source(map: String, rel: &str) -> String {
    match serde_json::from_str::<Value>(&map) {
        Ok(mut v) if v["sources"].as_array().is_some_and(|s| s.is_empty()) => {
            v["sources"] = json!([rel]);
            v.to_string()
        }
        _ => map,
    }
}

// ---- reading an env's compiler setup -------------------------------------------------------------

/// Why a component has no compiler when its env isn't installed ([`env_profile`])
fn not_installed(env: &str, version: &str) -> String {
    format!("{env}@{version}{}", not_installed_suffix())
}

fn not_installed_suffix() -> String {
    format!(" is not installed (run {BIT} install)")
}

/// What's said of an env whose package is built but has no env file (`*.bit-env.js`): an older aspect-based env bitx
/// can't load natively yet - no command changes that.
pub const NO_ENV_FILE_NOTE: &str = "an aspect-based env with no env file, which bitx can't load natively yet";

/// Whether the env package in `dir` is built (a `dist`) but has no env file: an older aspect-based env bitx can't load
/// ([`NO_ENV_FILE_NOTE`]), not a workspace env waiting for its compile (no `dist` yet).
pub fn built_without_env_file(dir: &Path) -> bool {
    dir.join("dist").is_dir() && env_main_file(dir).is_none()
}

/// The components of `unsupported` (component, why) left without a compiler because their env's package is built with
/// no env file ([`built_without_env_file`]), each with that env's id (its package's `componentId`, else its package
/// name).
pub fn envs_without_env_file(unsupported: &[(ComponentId, String)]) -> Vec<(ComponentId, String)> {
    unsupported
        .iter()
        .filter_map(|(id, why)| {
            let dir = Path::new(why.strip_prefix("no env file in ")?);
            if !built_without_env_file(dir) {
                return None;
            }
            let pkg: Value = serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
            let env = match (pkg["componentId"]["scope"].as_str(), pkg["componentId"]["name"].as_str()) {
                (Some(scope), Some(name)) => format!("{scope}/{name}"),
                _ => pkg["name"].as_str()?.to_string(),
            };
            Some((id.clone(), env))
        })
        .collect()
}

/// The components of `unsupported` (component, why) left without a compiler by an env that isn't installed, each with
/// that env's id (no version): the components on it, and those on a workspace env that has no env file - not built,
/// as its own env is one that isn't installed - and so on down such a chain.
pub fn envs_not_installed(unsupported: &[(ComponentId, String)]) -> Vec<(ComponentId, String)> {
    let suffix = not_installed_suffix();
    // each component's root cause, when it's an env that isn't installed
    let mut root: Vec<Option<String>> = unsupported
        .iter()
        .map(|(_, why)| why.strip_suffix(&suffix).map(|e| e.rsplit_once('@').map_or(e, |(n, _)| if n.is_empty() { e } else { n }).to_string()))
        .collect();
    // a workspace env not built because its env isn't installed: its components' "no env file in <its package>"
    loop {
        let known: Vec<(String, String)> = unsupported.iter().zip(&root).filter_map(|((id, _), r)| r.as_ref().map(|r| (crate::deps::detect::component_package_name(id), r.clone()))).collect();
        let mut changed = false;
        for (i, (_, why)) in unsupported.iter().enumerate() {
            if root[i].is_some() {
                continue;
            }
            let Some(dir) = why.strip_prefix("no env file in ") else { continue };
            let dir = dir.replace('\\', "/");
            if let Some((_, r)) = known.iter().find(|(pkg, _)| dir.ends_with(&format!("/{pkg}"))) {
                root[i] = Some(r.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    unsupported.iter().zip(root).filter_map(|((id, _), r)| r.map(|r| (id.clone(), r))).collect()
}

fn env_profile(ws: &Workspace, nm: &Path, env: &str, version: &str, ws_envs: &HashMap<String, String>) -> Result<Profile> {
    match env {
        // EnvEnv (envs' env) is the aspect env with other packaging: the same compiler
        "teambit.harmony/aspect" | "teambit.harmony/envs/core-aspect-env" | "teambit.envs/env" => {
            // Bit's aspect env (its BabelCompiler and Babel options), the workspace's or the installed runtime's
            let aspect = find_package_version(nm, "@teambit/aspect", "").or_else(|| crate::ui::runtime::bit_core_if_installed().and_then(|r| find_package_version(&r, "@teambit/aspect", "")));
            let env_dir = aspect.filter(|d| d.join("dist").join("babel").join("babel-config.js").is_file());
            return Ok(Profile { label: "babel (core aspect)".into(), kind: CompilerKind::BabelAspect, env_dir })
        }
        "teambit.harmony/empty-env" => return Ok(Profile { label: "no compiler (empty env)".into(), kind: CompilerKind::NoCompiler, env_dir: None }),
        "teambit.react/react" | "teambit.harmony/node" | "teambit.react/react-native" => {
            let node = env == "teambit.harmony/node";
            // the env's own TypeScript: Bit's runtime's, the workspace's or the installed one in ~/.bitx
            let react = nm.join("@teambit/react");
            let env_dir = react.join("package.json").exists().then(|| react.canonical().unwrap_or(react)).or_else(|| crate::ui::runtime::bit_core_if_installed().and_then(|r| find_package_version(&r, "@teambit/react", "")));
            return Ok(Profile { label: core_label(node).into(), kind: CompilerKind::Typescript { options: core_options(node), esm: false, ts: TsFrom::Core }, env_dir });
        }
        _ => {}
    }
    // an env id always names its scope, dotted or not (`remote-scope/react-based-env`, a scope directory remote)
    let (id, _) = ComponentId::parse_scoped(env);
    let pkg = component_package_name(&id);
    let dir = match ws_envs.get(env) {
        Some(root) => nm.join(&pkg).canonical().unwrap_or_else(|_| ws.root.join(root)),
        None => find_package_version(nm, &pkg, version).or_else(|| find_package_version(nm, &pkg, "")).ok_or_else(|| anyhow!(not_installed(env, version)))?,
    };
    // (an old aspect env asking its Babel compiler for a build task, `babelCompiler.createTask()`, which Bit 2.2.164's
    // compilers no longer have, is compiled with its own Babel too: bitx's runtime scripts give the compiler that
    // method back - shimBabelCreateTask, deps_cache_guard.js - so the env loads and builds as its own, not as
    // teambit.harmony/node's TypeScript)
    // an env file bitx can't read is still the env's: kept as unreadable, so its own compiler is asked through the
    // env host (a package with no env file at all stays unsupported, skipped as before)
    let has_env_file = env_main_file(&dir).is_some();
    let mut p = env_dir_profile(&dir, 0).unwrap_or_else(|e| {
        let why = format!("{e:#}");
        // (a compiler it names whose config bitx can't find - "TypescriptCompiler without a tsconfig")
        let unreadable = has_env_file && why.contains(" without a ");
        Profile { label: "?".into(), kind: if unreadable { CompilerKind::Unreadable(why) } else { CompilerKind::Unsupported(why) }, env_dir: None }
    });
    p.env_dir = Some(dir);
    Ok(p)
}

/// What the build's declaration step needs of each component its env compiles with TypeScript: (id, rootDir, package
/// name, the env's compiler options). Components with another compiler (Babel, MDX, none) aren't listed.
pub(crate) fn typescript_targets(ws: &Workspace, only: &[String]) -> Result<Vec<(ComponentId, String, String, Value, Option<(PathBuf, bool)>)>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let nm = ws.root.join("node_modules");
    // (a crate, a Python project, a Java module: its own toolchain's, never a JavaScript env's - no Node, no Bit runtime)
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| e.root_dir() != "." && e.is_available_on_current_lane() && crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_none()).collect();
    let targets = make_targets(ws, &repo, &entries, only);
    let profiles = make_profiles(ws, &nm, &entries, &targets);
    Ok(targets
        .into_iter()
        .filter_map(|t| match t.env.as_ref().and_then(|k| profiles.get(k)).map(|p| &p.kind) {
            Some(CompilerKind::Typescript { options, ts, .. }) => {
                let env_dir = t.env.as_ref().and_then(|k| profiles.get(k)).and_then(|p| p.env_dir.clone());
                Some((t.id, t.root_dir, t.package_name, options.clone(), typescript_source(ts, env_dir.as_deref())))
            }
            _ => None,
        })
        .collect())
}

/// Each component's compiler as its env configures it, for a build that runs the env's own compiler: (component,
/// rootDir, package name, the TypeScript options - None for another compiler, with its label -, the env package).
pub(crate) fn env_compilers(ws: &Workspace, only: &[String]) -> Result<Vec<EnvCompiler>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let nm = ws.root.join("node_modules");
    // (a crate, a Python project, a Java module: its own toolchain's, never a JavaScript env's - no Node, no Bit runtime)
    let entries: Vec<_> = bitmap.entries.iter().filter(|e| e.root_dir() != "." && e.is_available_on_current_lane() && crate::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_none()).collect();
    let targets = make_targets(ws, &repo, &entries, only);
    let profiles = make_profiles(ws, &nm, &entries, &targets);
    Ok(targets
        .into_iter()
        .map(|t| {
            let profile = t.env.as_ref().and_then(|k| profiles.get(k));
            let ts = match profile.map(|p| &p.kind) {
                Some(CompilerKind::Typescript { ts, .. }) => typescript_source(ts, profile.and_then(|p| p.env_dir.as_deref())),
                _ => None,
            };
            let (typescript, label) = match profile.map(|p| &p.kind) {
                Some(CompilerKind::Typescript { options, .. }) => (Some(options.clone()), None),
                Some(CompilerKind::NoCompiler) => (None, None),
                Some(_) => (None, profile.map(|p| p.label.clone())),
                None => (None, Some("no compiler found for its env".to_string())),
            };
            EnvCompiler { id: t.id, root_dir: t.root_dir, package: t.package_name, typescript, ts, other: label, env_dir: profile.and_then(|p| p.env_dir.clone()) }
        })
        .collect())
}

/// A component's compiler as its env configures it (`env_compilers`).
pub(crate) struct EnvCompiler {
    pub id: ComponentId,
    pub root_dir: String,
    pub package: String,
    /// TypescriptCompiler's options (the env's tsconfig chain)
    pub typescript: Option<Value>,
    /// where its TypeScript resolves from, and whether it's the env's own (`typescript_source`)
    pub ts: Option<(PathBuf, bool)>,
    /// another compiler (its label): not run by a build of env compilers yet
    pub other: Option<String>,
    pub env_dir: Option<PathBuf>,
}

/// `node_modules/.pnpm/<pkg>@<version>[_peers]/node_modules/<pkg>`, or the root link when it is that version.
pub(crate) fn find_package_version(nm: &Path, pkg: &str, version: &str) -> Option<PathBuf> {
    let root = nm.join(pkg);
    if version.is_empty() || package_version(&root).as_deref() == Some(version) {
        if root.join("package.json").exists() {
            return root.canonical().ok();
        }
    }
    let prefix = format!("{}@{version}", pkg.replace('/', "+"));
    let mut found: Vec<PathBuf> = fs::read_dir(nm.join(".pnpm"))
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n == prefix || n.starts_with(&format!("{prefix}_")) || n.starts_with(&format!("{prefix}("))
        })
        .map(|e| e.path().join("node_modules").join(pkg))
        .filter(|p| p.join("package.json").exists())
        .collect();
    found.sort();
    found.into_iter().next().and_then(|p| p.canonical().ok())
}

fn package_version(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

fn env_dir_profile(dir: &Path, depth: usize) -> Result<Profile> {
    if depth > 6 {
        return Err(anyhow!("env inheritance too deep at {}", dir.display()));
    }
    let Some(main) = env_main_file(dir) else {
        return legacy_style_profile(dir).unwrap_or_else(|| Err(anyhow!("no env file in {}", dir.display())));
    };
    let src = fs::read_to_string(&main)?;
    let own_tsconfig = dir.join("config/tsconfig.json");
    let name = package_name(dir).unwrap_or_default();
    if let Some(body) = method_body(&src, "compiler()") {
        // `compiler() { return this.getCJSbabelCompilerHandler(…) }`: the env's own methods it calls, inlined
        let body = with_this_calls(&src, &body, 3);
        if body.contains("NoopCompiler") {
            return Ok(Profile { label: "copy (no-op compiler)".into(), kind: CompilerKind::Copy, env_dir: None });
        }
        if body.contains("MDX") || body.contains("Mdx") {
            return Ok(Profile { label: "mdx (env's own compilers, env host)".into(), kind: CompilerKind::Mdx, env_dir: None });
        }
        if body.contains("TypescriptCompiler") {
            let esm = body.contains("esm: true");
            let tsconfig = explicit_tsconfig(&body, &main, dir).or_else(|| own_tsconfig.exists().then(|| own_tsconfig.clone()));
            let tsconfig = match tsconfig {
                Some(t) => t,
                None => return Err(anyhow!("{name}: TypescriptCompiler without a tsconfig")),
            };
            let options = tsconfig_options(&tsconfig)?;
            let from = main.parent().unwrap_or(dir).to_path_buf();
            let ts = if passes_own_typescript(&body) { TsFrom::Env(from) } else { TsFrom::Compiler(from) };
            return Ok(Profile { label: format!("typescript ({})", short_path(&tsconfig, &name)), kind: CompilerKind::Typescript { options, esm, ts }, env_dir: None });
        }
        if body.contains("BabelCompiler") {
            // the config the compiler is given, ahead of any other Babel config in the env file (e.g. its tester's)
            return Ok(match babel_config_in(&body, &main).or_else(|| babel_config(&src, &main, dir)) {
                Some(config) => Profile { label: format!("babel ({}, env host)", short_path(&config, &name)), kind: CompilerKind::Babel { config }, env_dir: None },
                None => Profile { label: "babel".into(), kind: CompilerKind::Unreadable("BabelCompiler without a babel config bitx can find".into()), env_dir: None },
            });
        }
        // another compiler (VueCompiler.from(…), a framework's own): the env's compiler instance, run as it is - unless
        // it's a harmony-style env's core compiler with transformers, read below
        if !LEGACY_STYLE_MARKERS.iter().any(|m| body.contains(m)) {
            return Ok(Profile { label: format!("{} (env's own, env host)", compiler_name(&body)), kind: CompilerKind::Env, env_dir: None });
        }
    }
    if let Some(p) = legacy_style_profile(dir) {
        return p;
    }
    // inherited compiler(): the parent env's, with the tsconfig this env sets on the property the parent's compiler()
    // reads (`tsconfigPath = require.resolve('./config/tsconfig.json')`) when it overrides it. A `config/tsconfig.json`
    // alone isn't an override: the parent resolves its own `./config/tsconfig.json`, and the file may be what this
    // env's build task uses (#246)
    // no compiler() and no env to inherit one from: the env provides no compiler (legacy skips its components)
    let Some(parent) = parent_env_package(&src) else {
        return Ok(Profile { label: "no compiler".into(), kind: CompilerKind::NoCompiler, env_dir: None });
    };
    let parent_dir = resolve_package(dir, &parent).ok_or_else(|| anyhow!("{name}: parent env {parent} not resolvable"))?;
    let mut p = if parent == "@teambit/react" || parent == "@teambit/node" {
        let node = parent == "@teambit/node";
        Profile { label: core_label(node).into(), kind: CompilerKind::Typescript { options: core_options(node), esm: false, ts: TsFrom::Core }, env_dir: None }
    } else {
        env_dir_profile(&parent_dir, depth + 1)?
    };
    if let CompilerKind::Typescript { esm, ts, .. } = &p.kind {
        let own = inherited_tsconfig_property(&parent_dir, 0).and_then(|prop| tsconfig_override(&src, &prop, &main, dir));
        if let Some(own) = own {
            let esm = *esm || src.contains("esm: true");
            p = Profile { label: format!("typescript ({})", short_path(&own, &name)), kind: CompilerKind::Typescript { options: tsconfig_options(&own)?, esm, ts: ts.clone() }, env_dir: None };
        }
    }
    Ok(p)
}

/// The property the compiler() an env inherits takes its tsconfig from (`tsconfig: this.tsconfigPath`), which an env
/// extending it overrides to compile with its own: the first compiler() up the env chain from `dir` (an env without
/// one inherits its parent's). None when that compiler() names its tsconfig with a path (`require.resolve('./…')`): no
/// property of the child's is read then, as in legacy. `tsconfigPath` (ReactEnv's, NodeEnv's) when the chain can't be
/// read.
fn inherited_tsconfig_property(dir: &Path, depth: usize) -> Option<String> {
    const DEFAULT: &str = "tsconfigPath";
    let Some(main) = env_main_file(dir) else { return Some(DEFAULT.into()) };
    let Ok(src) = fs::read_to_string(&main) else { return Some(DEFAULT.into()) };
    let Some(body) = method_body(&src, "compiler()") else {
        // no compiler() of its own: its parent's
        let next = parent_env_package(&src).and_then(|p| resolve_package(dir, &p));
        return match next {
            Some(parent) if depth < 6 => inherited_tsconfig_property(&parent, depth + 1),
            _ => Some(DEFAULT.into()),
        };
    };
    let body = with_this_calls(&src, &body, 3);
    let Some(at) = body.find("tsconfig:") else { return Some(DEFAULT.into()) };
    let rest = &body[at + "tsconfig:".len()..];
    let expr = rest[..rest.find([',', '}', '\n']).unwrap_or(rest.len())].trim();
    match expr.strip_prefix("this.") {
        Some(prop) if !prop.is_empty() && prop.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') => Some(prop.to_string()),
        Some(_) => Some(DEFAULT.into()),
        // a path the compiler() names itself: nothing of the child's is read
        None if path_literal(expr).is_some() => None,
        None => Some(DEFAULT.into()),
    }
}

/// The tsconfig an env's source `src` (its main file `main`, in package `dir`) sets on `prop`, overriding its parent's:
/// `this.<prop> = …`, a class field `<prop> = …`, `[Object.]defineProperty(this, "<prop>", …)` (Babel's
/// `_defineProperty` - also on loose mode's `_this` and as transform-runtime's `(0, _defineProperty2.default)` -
/// and TypeScript's `useDefineForClassFields` output with `value: …`), or a getter `get <prop>()` returning it - each
/// a path `require.resolve('./…')`, `join(__dirname, …)` or a literal names. Comments and strings don't count.
fn tsconfig_override(src: &str, prop: &str, main: &Path, dir: &Path) -> Option<PathBuf> {
    let src = without_comments(src);
    // (the same text with string contents blanked, byte for byte: what's code, and what isn't)
    let code = blank_strings(&src);
    let found = |rel: &str| {
        let rel = rel.trim_start_matches("./");
        [main.parent()?.join(rel), dir.join(rel)].into_iter().find(|p| p.exists())
    };
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    // a value up to the end of its statement
    let statement = |s: &str| s[..s.find([';', '\n']).unwrap_or(s.len())].to_string();
    let mut from = 0;
    while let Some(k) = src[from..].find(prop) {
        let at = from + k;
        from = at + prop.len();
        let before = &src[..at];
        let after = &src[from..];
        if before.ends_with(ident) || after.starts_with(ident) {
            continue;
        }
        let in_string = code.as_bytes()[at] == b' ';
        let line = before[before.rfind('\n').map(|p| p + 1).unwrap_or(0)..].trim();
        let rest = after.trim_start();
        let value = if in_string {
            // only as `defineProperty(this, "x", …)`'s name
            define_property_value(&src, &code, at, from)
        } else if let Some(v) = rest.strip_prefix('=').filter(|v| !v.starts_with('=')) {
            // `this.x = …`, or a class field `x = …` (TypeScript's modifiers before it, right in a class body) - not a
            // local `const x = …` or `x = …`
            let field = line.split_whitespace().all(|w| matches!(w, "public" | "protected" | "private" | "readonly" | "override" | "static"));
            (line.ends_with("this.") || (field && !line.contains("static") && in_class_body(&code, at))).then(|| statement(v))
        } else if line.ends_with("get") && rest.starts_with("()") {
            // a getter: what it returns
            let body = &rest[rest.find('{')? + 1..];
            body.find("return").map(|r| statement(&body[r + "return".len()..]))
        } else {
            None
        };
        if let Some(p) = value.as_deref().and_then(path_literal).and_then(|rel| found(&rel)) {
            return Some(p);
        }
    }
    None
}

/// `src` with its comments blanked (`//` to the line's end, `/* … */`), strings and template literals kept.
fn without_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != q && b[i] != b'\n' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                out.push_str(&src[start..i]);
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..].find("*/").map(|p| i + 2 + p + 2).unwrap_or(b.len());
                // (newlines kept: a statement after the comment stays on its own line)
                out.extend(src[i..end].chars().filter(|c| *c == '\n'));
                i = end;
            }
            _ => {
                let start = i;
                i += 1;
                while i < b.len() && !matches!(b[i], b'\'' | b'"' | b'`' | b'/') {
                    i += 1;
                }
                out.push_str(&src[start..i]);
            }
        }
    }
    out
}

/// `src` (comments already gone) with every string and template literal's contents blanked to spaces, the quotes
/// kept - the same length, so a position in one is the same in the other.
fn blank_strings(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in src.chars() {
        match quote {
            Some(q) if escaped || (c != q && c != '\n') => {
                escaped = !escaped && c == '\\';
                out.extend(std::iter::repeat_n(' ', c.len_utf8()));
            }
            Some(_) => {
                quote = None;
                out.push(c);
            }
            None => {
                if matches!(c, '\'' | '"' | '`') {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}

/// Whether position `at` of `code` (strings blanked) is right in a class body: the innermost brace open there is one
/// a `class …` header opens - not a method's, a function's or a block's.
fn in_class_body(code: &str, at: usize) -> bool {
    let b = code.as_bytes();
    let mut depth = 0usize;
    for i in (0..at).rev() {
        match b[i] {
            b'}' => depth += 1,
            b'{' if depth > 0 => depth -= 1,
            b'{' => {
                let head = &code[..i];
                let head = &head[head.rfind(['{', '}', ';']).map(|p| p + 1).unwrap_or(0)..];
                return head.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|w| w == "class");
            }
            _ => {}
        }
    }
    false
}

/// The value a `defineProperty(this, "<prop>", <value>)` call sets, the name's quotes at `at - 1` and `end` of `src`
/// (`code`: it with strings blanked): Babel's `_defineProperty(this|_this, …)` or transform-runtime's
/// `(0, _defineProperty2.default)(this, …)`, its third argument; `Object.defineProperty(this, …, { value: … })`, the
/// descriptor's `value`. The arguments end where the call's parentheses close.
fn define_property_value(src: &str, code: &str, at: usize, end: usize) -> Option<String> {
    let quote = src[..at].chars().next_back().filter(|c| *c == '"' || *c == '\'')?;
    if !src[end..].starts_with(quote) {
        return None;
    }
    let callee = src[..at - 1].trim_end().strip_suffix(',')?.trim_end();
    let callee = callee.strip_suffix("this")?;
    let callee = callee.strip_suffix('_').unwrap_or(callee).trim_end().strip_suffix('(')?.trim_end();
    let callee = callee.strip_suffix(')').unwrap_or(callee);
    let callee = callee.strip_suffix(".default").unwrap_or(callee);
    let name = &callee[callee.rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).map(|p| p + 1).unwrap_or(0)..];
    if !name.trim_start_matches('_').starts_with("defineProperty") {
        return None;
    }
    // the rest of the call's arguments, to its closing parenthesis
    let start = end + 1;
    let mut depth = 1usize;
    let close = code[start..].find(|c: char| {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        depth == 0
    })?;
    let (args, args_code) = (&src[start..start + close], &code[start..start + close]);
    Some(match args_code.find("value:") {
        Some(v) => args[v + "value:".len()..].to_string(),
        None => args.to_string(),
    })
}

/// What a harmony-style env's compiler setup calls (its core env's compiler, with tsconfig transformers).
const LEGACY_STYLE_MARKERS: [&str; 6] = ["getCompiler(", "overrideTsConfig(", "mergeTsConfig(", "transformTsConfig", "useTypescript(", "overrideCompiler("];

/// The compiler a compiler() body names (`VueCompiler.from(…)` → VueCompiler), for the profile's label.
fn compiler_name(body: &str) -> String {
    let word = |i: usize| -> String {
        let start = body[..i].rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).map(|p| p + 1).unwrap_or(0);
        body[start..i].to_string()
    };
    body.match_indices("Compiler").map(|(i, _)| word(i + "Compiler".len())).find(|w| w.len() > "Compiler".len() && w.chars().next().is_some_and(|c| c.is_ascii_uppercase())).unwrap_or_else(|| "compiler".into())
}

/// Harmony-style envs (before env classes): the core react/node compiler with tsconfig transformers —
/// `getCompiler([c => c.mergeTsConfig(tsconfig)])`, `overrideTsConfig(tsconfig)`, `setTarget('ES2017')`,
/// `compilerOptions.module = 'es2020'`, where `tsconfig = require('./typescript/tsconfig')`.
fn legacy_style_profile(dir: &Path) -> Option<Result<Profile>> {
    let dist = dir.join("dist");
    let mut files: Vec<PathBuf> = Vec::new();
    for d in [dist.clone(), dist.join("typescript")] {
        if let Ok(rd) = fs::read_dir(&d) {
            files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "js")));
        }
    }
    files.sort();
    let sources: Vec<(PathBuf, String)> = files.into_iter().filter_map(|p| fs::read_to_string(&p).ok().map(|s| (p, s))).collect();
    if !sources.iter().any(|(_, s)| LEGACY_STYLE_MARKERS.iter().any(|m| s.contains(m))) {
        return None;
    }
    Some((|| -> Result<Profile> {
        // the env's compiler replaced by Babel's (`react.overrideCompiler(babel.createCompiler({ babelTransformOptions:
        // config }))`, config = require('./babel.config.json')): Bit's BabelCompiler with that config, as legacy compiles
        for (path, src) in &sources {
            if !(src.contains("overrideCompiler(") && src.contains("createCompiler(") && src.contains("babelTransformOptions")) {
                continue;
            }
            let found = ["require('./", "require(\"./"].iter().find_map(|pat| {
                let mut rest = src.as_str();
                while let Some(i) = rest.find(pat) {
                    let lit = &rest[i + "require(".len()..];
                    let end = lit[1..].find(['\'', '"']).map(|e| e + 1)?;
                    let rel = &lit[1..end];
                    rest = &lit[end..];
                    if rel.contains("babel") {
                        let base = path.parent()?.join(rel);
                        let hit = ["", ".json", ".js", ".cjs"].iter().map(|e| PathBuf::from(format!("{}{e}", base.display()))).find(|p| p.is_file());
                        if hit.is_some() {
                            return hit;
                        }
                    }
                }
                None
            });
            if let Some(config) = found {
                return Ok(Profile { label: format!("babel ({}, env host)", config.file_name().unwrap_or_default().to_string_lossy()), kind: CompilerKind::Babel { config }, env_dir: None });
            }
        }

        // envs composed on the node env compile to CommonJS (react's getTsCjsCompiler)
        let node = sources.iter().any(|(_, s)| s.contains("require(\"@teambit/node\")") || s.contains("node.compose("));
        let mut opts = core_options(node);
        let obj = opts.as_object_mut().unwrap();
        for (path, src) in &sources {
            // tsconfig files the env merges in
            let mut rest = src.as_str();
            while let Some(i) = rest.find("require('./typescript/tsconfig").or_else(|| rest.find("require(\"./typescript/tsconfig")) {
                // from the quote: the path is what's between it and the closing one (`./typescript/tsconfig`)
                let lit = &rest[i + "require(".len()..];
                let Some(end) = lit[1..].find(['\'', '"']).map(|e| e + 1) else { break };
                let rel = &lit[1..end];
                rest = &lit[end..];
                let mut p = path.parent().unwrap().join(rel);
                if p.extension().is_none() {
                    p.set_extension("json");
                }
                if let Ok(o) = tsconfig_options(&p) {
                    for (k, v) in o.as_object().into_iter().flatten() {
                        obj.insert(k.clone(), v.clone());
                    }
                }
            }
            // programmatic tweaks
            if let Some(i) = src.find("setTarget(") {
                if let Some(t) = leading_literal(&src[i + 10..]) {
                    obj.insert("target".into(), json!(t));
                }
            }
            let mut rest = src.as_str();
            while let Some(i) = rest.find("compilerOptions.") {
                let tail = &rest[i + 16..];
                let key: String = tail.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                let after = tail[key.len()..].trim_start();
                if let Some(v) = after.strip_prefix('=').filter(|a| !a.starts_with('=')).and_then(leading_literal) {
                    obj.insert(key.clone(), json!(v));
                } else if let Some(v) = after.strip_prefix('=').map(str::trim_start) {
                    if v.starts_with("true") || v.starts_with("false") {
                        obj.insert(key.clone(), json!(v.starts_with("true")));
                    }
                }
                rest = &tail[key.len()..];
            }
        }
        let esm = sources.iter().any(|(_, s)| s.contains("esm: true"));
        Ok(Profile { label: format!("{} + env transformers", core_label(node)), kind: CompilerKind::Typescript { options: opts, esm, ts: TsFrom::Core }, env_dir: None })
    })())
}

/// The core react env's compiler options (`@teambit/react/dist/typescript/tsconfig.json`), built in so
/// compiling never needs Bit's runtime installed. CommonJS for react too: its getCompiler() is
/// createTsCjsCompiler, whose CJS transformer runs before the env's own transformers.
fn core_options(_node: bool) -> Value {
    json!({
        "lib": ["es2019", "DOM", "ES6", "DOM.Iterable"],
        "target": "es2015",
        "module": "CommonJS",
        "jsx": "react",
        "declaration": true,
        "sourceMap": true,
        "experimentalDecorators": true,
        "skipLibCheck": true,
        "moduleResolution": "node",
        "esModuleInterop": true,
        "resolveJsonModule": true,
        "allowJs": true,
        "outDir": "./dist",
    })
}

fn core_label(node: bool) -> &'static str {
    if node { "typescript (core node tsconfig, cjs)" } else { "typescript (core react tsconfig, cjs)" }
}

fn leading_literal(s: &str) -> Option<String> {
    let s = s.trim_start();
    let q = s.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let end = s[1..].find(q)?;
    Some(s[1..1 + end].to_string())
}

fn short_path(p: &Path, pkg: &str) -> String {
    let s = p.to_string_lossy();
    match s.rfind(&format!("{pkg}/")) {
        Some(i) => s[i..].to_string(),
        None => s.to_string(),
    }
}

fn package_name(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
    v["name"].as_str().map(String::from)
}

/// The global type files an env hands its TypescriptCompiler (`types: resolveTypes(__dirname, ['./types'])` in its
/// compiler()): each listed directory's `**/*.d.ts`, from the env's compiled main file's directory - a duplicate file
/// name keeping the last, as the compiler does. Inherited from the parent env when this one has no compiler(); None
/// when the compiler gets no `types` (legacy then writes its compiler package's `global-types`).
pub(crate) fn env_compiler_types(dir: &Path) -> Option<Vec<PathBuf>> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, out);
            } else if p.to_string_lossy().ends_with(".d.ts") {
                out.push(p);
            }
        }
    }
    let mut dir = dir.to_path_buf();
    for _ in 0..6 {
        let main = env_main_file(&dir)?;
        let src = fs::read_to_string(&main).ok()?;
        let Some(body) = method_body(&src, "compiler()") else {
            let parent = parent_env_package(&src)?;
            dir = resolve_package(&dir, &parent)?;
            continue;
        };
        // directly, or through a method of the env's (`types: this.getTypes()`, which returns
        // `resolveTypes(this.envCurrentPath, ['./types'])`, the env file's directory as with __dirname)
        let through = || {
            let after = &body[body.find("types: this.")? + "types: this.".len()..];
            let method = &after[..after.find('(')?];
            method_body(&src, &format!("{method}()"))
        };
        let body = if body.contains("resolveTypes") { body.clone() } else { through()? };
        let at = body.find("resolveTypes")?;
        let call = &body[at..];
        let list = &call[call.find('[')? + 1..call.find(']')?];
        let base = main.parent()?;
        let mut files = Vec::new();
        // an entry is a string, or a field of the env's (`this.tsTypesPath`, set as `this.tsTypesPath = './types'`
        // or compiled `_defineProperty(this, "tsTypesPath", './types')`)
        let field = |name: &str| -> Option<String> {
            let quoted = |rest: &str| -> Option<String> {
                let rest = rest.trim_start();
                let q = rest.chars().next().filter(|c| matches!(c, '\'' | '"' | '`'))?;
                Some(rest[1..][..rest[1..].find(q)?].to_string())
            };
            [format!("this.{name} = "), format!("{name} = ")].iter().find_map(|pat| src.find(pat.as_str()).and_then(|i| quoted(&src[i + pat.len()..]))).or_else(|| {
                let pat = format!("\"{name}\",");
                src.find(&pat).and_then(|i| quoted(&src[i + pat.len()..]))
            })
        };
        for item in list.split(',').map(str::trim).filter(|r| !r.is_empty()) {
            let rel = match item.strip_prefix("this.") {
                Some(name) => field(name)?,
                None => item.trim_matches(|c| c == '\'' || c == '"' || c == '`').to_string(),
            };
            walk(&base.join(rel), &mut files);
        }
        // a duplicate file name: the last one kept (TypescriptCompiler's removeDuplicatedTypes)
        let mut kept: Vec<PathBuf> = Vec::new();
        for f in files {
            kept.retain(|k| k.file_name() != f.file_name());
            kept.push(f);
        }
        return Some(kept);
    }
    None
}

pub(crate) fn env_main_file(dir: &Path) -> Option<PathBuf> {
    let find = |d: &Path| -> Option<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(d).ok()?.flatten().map(|e| e.path()).collect();
        files.sort();
        files.into_iter().find(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            (n.ends_with(".bit-env.js") || n.ends_with(".bit-env.mjs") || n.ends_with(".env.js")) && !n.ends_with(".map")
        })
    };
    // compiled, else a plain-JS env whose own env compiles nothing (it runs from its source, as legacy loads it)
    find(&dir.join("dist")).or_else(|| find(dir))
}

/// The Babel config a BabelCompiler env passes (`babelConfig: require.resolve("./config/babel.config.cjs")`,
/// directly or through a property), resolved from the env's main file; else the env's `config/babel.config.*`.
fn babel_config(src: &str, main: &Path, dir: &Path) -> Option<PathBuf> {
    babel_config_in(src, main).or_else(|| {
        ["dist/config", "config"]
            .iter()
            .flat_map(|d| ["babel.config.cjs", "babel.config.js", "babel.config.mjs", "babel.config.json", ".babelrc"].map(|f| dir.join(d).join(f)))
            .find(|p| p.is_file())
    })
}

/// The first `resolve('./…babel…')` in `text` that is a file, relative to the env's main file; the extension
/// may be left to Node's resolution (`require.resolve('./config/cjs.babel.config')`).
fn babel_config_in(text: &str, main: &Path) -> Option<PathBuf> {
    let base = main.parent()?;
    let mut rest = text;
    while let Some(i) = rest.find("resolve(") {
        rest = &rest[i + "resolve(".len()..];
        let Some(q) = rest.chars().next() else { break };
        if q == '"' || q == '\'' || q == '`' {
            if let Some(end) = rest[1..].find(q) {
                let spec = &rest[1..1 + end];
                if spec.contains("babel") && spec.starts_with('.') {
                    let p = base.join(spec.trim_start_matches("./"));
                    let found = ["", ".js", ".cjs", ".mjs", ".json"].iter().map(|ext| PathBuf::from(format!("{}{ext}", p.display()))).find(|c| c.is_file());
                    if found.is_some() {
                        return found;
                    }
                }
            }
        }
    }
    None
}

/// `body` followed by the bodies of the env's own methods it calls (`this.name(…)`), `depth` levels deep.
fn with_this_calls(src: &str, body: &str, depth: usize) -> String {
    let mut out = body.to_string();
    if depth == 0 {
        return out;
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find("this.") {
        rest = &rest[i + "this.".len()..];
        let len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(rest.len());
        let name = &rest[..len];
        if len == 0 || !rest[len..].starts_with('(') || seen.contains(&name) {
            continue;
        }
        seen.push(name);
        if let Some(inner) = named_method_body(src, name) {
            out.push('\n');
            out.push_str(&with_this_calls(src, &inner, depth - 1));
        }
    }
    out
}

/// The `{ … }` body of the class method `name`, whatever its parameters (`name(a = 'x', b) { … }`).
fn named_method_body(src: &str, name: &str) -> Option<String> {
    let sig = format!("{name}(");
    let mut from = 0;
    while let Some(i) = src[from..].find(&sig) {
        let at = from + i;
        from = at + sig.len();
        let line_start = src[..at].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let prefix = src[line_start..at].trim();
        if !(prefix.is_empty() || prefix == "async" || prefix == "public") {
            continue;
        }
        // the parameter list's closing paren, then the body
        let mut depth = 0;
        let mut close = None;
        for (j, c) in src[at + name.len()..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(at + name.len() + j + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else { continue };
        if !src[close..].trim_start().starts_with('{') {
            continue;
        }
        return method_body(&src[line_start..], &src[at..close]);
    }
    None
}

/// The `{ … }` body of a class method like `compiler()`.
pub(crate) fn method_body(src: &str, sig: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = src[from..].find(sig) {
        let at = from + i;
        let line_start = src[..at].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let mut prefix = src[line_start..at].trim();
        // a comment ending right before the method (`/* … */ compiler() {`, or a JSDoc's `*/`)
        if let Some(p) = prefix.strip_suffix("*/") {
            prefix = p.rfind("/*").map(|i| p[..i].trim()).unwrap_or("");
        }
        let after = src[at + sig.len()..].trim_start();
        if (prefix.is_empty() || prefix == "async" || prefix == "public") && after.starts_with('{') {
            let open = at + sig.len() + src[at + sig.len()..].find('{')?;
            let mut depth = 0;
            for (j, c) in src[open..].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            let body = &src[open + 1..open + j];
                            // strip comment lines
                            return Some(body.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n"));
                        }
                    }
                    _ => {}
                }
            }
            return None;
        }
        from = at + sig.len();
    }
    None
}

/// `tsconfig: require.resolve('./config/tsconfig.json')` (relative to the env file, else the package root), or
/// `tsconfig: this.tsconfigPath` with the property set elsewhere in the env file - a class field or the constructor
/// (`this.tsconfigPath = cjsRequire.resolve('./config/tsconfig.base.json')`, `join(__dirname, 'config/…')`).
fn explicit_tsconfig(body: &str, main: &Path, dir: &Path) -> Option<PathBuf> {
    let found = |rel: &str| {
        let rel = rel.trim_start_matches("./");
        [main.parent()?.join(rel), dir.join(rel)].into_iter().find(|p| p.exists())
    };
    let i = body.find("tsconfig:")?;
    let rest = &body[i + "tsconfig:".len()..];
    let expr = rest[..rest.find([',', '}', '\n']).unwrap_or(rest.len())].trim();
    if let Some(rel) = path_literal(expr) {
        return found(&rel);
    }
    // a property: its assignment in the env file (the full source: compiler() is a part of it)
    let prop = expr.strip_prefix("this.")?;
    if prop.is_empty() || !prop.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
        return None;
    }
    let src = fs::read_to_string(main).ok()?;
    let mut from = 0;
    while let Some(k) = src[from..].find(prop) {
        let at = from + k;
        from = at + prop.len();
        let before = &src[..at];
        let whole_word = !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$');
        let after = src[from..].trim_start();
        if !whole_word || !after.starts_with('=') || after.starts_with("==") {
            continue;
        }
        // `this.x = …` or a class field `x = …`
        let line_start = before.rfind('\n').map(|p| p + 1).unwrap_or(0);
        let lead = before[line_start..].trim();
        if !(lead.is_empty() || lead == "this." || lead.ends_with("this.")) {
            continue;
        }
        let value = &after[1..];
        let value = &value[..value.find([';', '\n']).unwrap_or(value.len())];
        if let Some(p) = path_literal(value).and_then(|rel| found(&rel)) {
            return Some(p);
        }
    }
    // a class field compiled by Babel: `_defineProperty(this, "tsconfigPath", require.resolve('…'))`
    for q in ['"', '\''] {
        let key = format!("defineProperty)(this, {q}{prop}{q},");
        let key2 = format!("defineProperty(this, {q}{prop}{q},");
        for k in [key, key2] {
            if let Some(at) = src.find(&k) {
                let value = &src[at + k.len()..];
                let value = &value[..value.find('\n').unwrap_or(value.len())];
                if let Some(p) = path_literal(value).and_then(|rel| found(&rel)) {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// The path an expression names: `require.resolve('x')` / `cjsRequire.resolve("x")`, `join(__dirname, 'x')` (any
/// base: the env file's directory), or a string literal.
fn path_literal(expr: &str) -> Option<String> {
    let lit = |s: &str| -> Option<String> {
        let s = s.trim_start();
        let quote = s.chars().next().filter(|c| *c == '\'' || *c == '"' || *c == '`')?;
        let end = s[1..].find(quote)?;
        Some(s[1..1 + end].to_string())
    };
    if let Some(q) = expr.find("resolve(") {
        return lit(&expr[q + "resolve(".len()..]);
    }
    // (`join(…)`, `path.join(…)`, and Babel's `(0, _path().join)(…)`)
    if let Some((q, len)) = expr.find("join(").map(|q| (q, "join(".len())).or_else(|| expr.find("join)(").map(|q| (q, "join)(".len()))) {
        let args = &expr[q + len..];
        let parts: Vec<String> = args.split(',').skip(1).map_while(|a| lit(a.trim_end_matches(')'))).collect();
        return (!parts.is_empty()).then(|| parts.join("/"));
    }
    lit(expr).filter(|p| p.ends_with(".json"))
}

/// The package a env class extends: `extends _x().Name` → `function _x() { const data = require("pkg")`,
/// or `extends Name` → `import { Name } from 'pkg'`.
pub(crate) fn parent_env_package(src: &str) -> Option<String> {
    // `class X extends Y` (not an " extends " in a comment)
    let mut expr = String::new();
    let mut from = 0;
    while let Some(k) = src[from..].find("class ") {
        let after = &src[from + k + "class ".len()..];
        let name_len = after.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(after.len());
        let rest = after[name_len..].trim_start();
        if name_len > 0 {
            if let Some(e) = rest.strip_prefix("extends ") {
                expr = e.trim_start().chars().take_while(|c| !c.is_whitespace() && *c != '{').collect();
                break;
            }
        }
        from += k + "class ".len();
    }
    if expr.is_empty() {
        return None;
    }
    if let Some(fname) = expr.split("()").next().filter(|f| f.starts_with('_') && expr.contains("()")) {
        let marker = format!("function {fname}() {{");
        let j = src.find(&marker)?;
        let tail = &src[j..(j + 300).min(src.len())];
        let r = tail.find("require(\"").map(|k| k + 9).or_else(|| tail.find("require('").map(|k| k + 9))?;
        let end = tail[r..].find(['"', '\''])?;
        return Some(tail[r..r + end].to_string());
    }
    let class = expr.trim();
    for line in src.lines() {
        let mut l = line.trim();
        // the end of a comment before the import (`*/ import { X } from 'pkg'`)
        if let Some(i) = l.find("*/") {
            l = l[i + 2..].trim_start();
        }
        let names = l.split("from").next().unwrap_or("");
        if l.starts_with("import ") && names.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|w| w == class) {
            let q = l.rfind(['\'', '"'])?;
            let start = l[..q].rfind(['\'', '"'])? + 1;
            return Some(l[start..q].to_string());
        }
    }
    None
}

/// Node resolution of a package directory from `from` (walking up node_modules from its real path, as Node does: a
/// linked package finds its dependencies beside it in the store, not under the link).
pub(crate) fn resolve_package(from: &Path, pkg: &str) -> Option<PathBuf> {
    let real = from.canonical().unwrap_or_else(|_| from.to_path_buf());
    for dir in real.ancestors() {
        let cand = dir.join("node_modules").join(pkg);
        if cand.join("package.json").exists() {
            return Some(cand.canonical().unwrap_or(cand));
        }
    }
    None
}

/// A tsconfig's compilerOptions, merged through `extends` (base first).
fn tsconfig_options(path: &Path) -> Result<Value> {
    let mut chain = Vec::new();
    let mut cur = Some(path.to_path_buf());
    while let Some(p) = cur.take() {
        if chain.len() > 10 {
            break;
        }
        let v = crate::workspace::jsonc::parse(&fs::read_to_string(&p).with_context(|| p.display().to_string())?)?;
        if let Some(ext) = v["extends"].as_str() {
            let base = p.parent().unwrap();
            cur = if ext.starts_with('.') {
                let mut t = base.join(ext);
                if t.extension().is_none() {
                    t.set_extension("json");
                }
                Some(t)
            } else {
                let (pkg, sub) = split_package(ext);
                resolve_package(base, &pkg).map(|d| d.join(if sub.is_empty() { "tsconfig.json".to_string() } else { sub }))
            };
        }
        chain.push(v);
    }
    let mut merged = serde_json::Map::new();
    for v in chain.iter().rev() {
        if let Some(o) = v["compilerOptions"].as_object() {
            for (k, val) in o {
                merged.insert(k.clone(), val.clone());
            }
        }
    }
    Ok(Value::Object(merged))
}

fn split_package(spec: &str) -> (String, String) {
    let parts: Vec<&str> = spec.splitn(if spec.starts_with('@') { 3 } else { 2 }, '/').collect();
    if spec.starts_with('@') && parts.len() >= 2 {
        (format!("{}/{}", parts[0], parts[1]), parts.get(2).unwrap_or(&"").to_string())
    } else {
        (parts[0].to_string(), parts.get(1).unwrap_or(&"").to_string())
    }
}

#[cfg(test)]
mod tests {
    /// A compile's errors in bitx.log: one line per env, the first few components with their error's first line.
    #[test]
    fn compile_errors_are_logged_per_env() {
        let id = |s: &str| crate::models::ComponentId::parse(s).0;
        let mut errors = vec![(id("acme.ui/button"), "\n  SyntaxError: Unexpected token (3:4)\n    at parse".to_string()), (id("acme.docs/intro"), "mdx: bad attribute".to_string())];
        for i in 0..6 {
            errors.push((id(&format!("acme.ui/c{i}")), format!("error {i}")));
        }
        let mut env_of: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        env_of.insert(errors[0].0.to_string(), "teambit.react/react-env@1.0.132".into());
        env_of.insert(errors[1].0.to_string(), "teambit.mdx/mdx-env@2.0.83".into());
        for e in &errors[2..] {
            env_of.insert(e.0.to_string(), "teambit.react/react-env@1.0.132".into());
        }
        let lines = super::group_compile_errors(&errors, &env_of);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], format!("compile: 1 component with teambit.mdx/mdx-env@2.0.83 failed to compile\n  {}: mdx: bad attribute", errors[1].0));
        assert!(lines[1].starts_with(&format!("compile: 7 components with teambit.react/react-env@1.0.132 failed to compile\n  {}: SyntaxError: Unexpected token (3:4)\n", errors[0].0)), "{}", lines[1]);
        assert!(lines[1].ends_with("\n  … and 2 more"), "{}", lines[1]);
        // a watch compiling the same broken file again: logged once
        let once = super::compile_error_lines(&errors[..1], &env_of);
        assert_eq!(once.len(), 1);
        assert!(super::compile_error_lines(&errors[..1], &env_of).is_empty());
        assert!(super::group_compile_errors(&[], &env_of).is_empty());
    }

    /// An env handing TypescriptCompiler its own TypeScript compiles with that one (resolved from its env file), one
    /// that doesn't with the compiler package's - as legacy's TypescriptCompiler takes `options.typescript ?? ts`.
    #[test]
    fn the_typescript_an_env_compiles_with() {
        for body in [
            "compiler() {\n    return TypescriptCompiler.from({ tsconfig: this.tsconfigPath, typescript, types: [] });\n  }",
            "compiler() {\n    return TypescriptCompiler.from({\n      typescript: ts,\n      tsconfig: require.resolve('./config/tsconfig.json'),\n    });\n  }",
            "compiler() {\n    return _ts().TypescriptCompiler.from({ tsconfig: x, typescript: _typescript().default });\n  }",
            "compiler() {\n    return TypescriptCompiler.from({ tsconfig: x, typescript })\n  }",
        ] {
            assert!(super::passes_own_typescript(body), "{body}");
        }
        for body in [
            "compiler() {\n    return TypescriptCompiler.from({ tsconfig: require.resolve('./config/tsconfig.json') });\n  }",
            "compiler() {\n    return _typescript().TypescriptCompiler.from({ types: (0, _typescript().resolveTypes)(__dirname, ['./types']) });\n  }",
            "compiler() {\n    return TypescriptCompiler.from({ tsconfig: '@teambit/typescript/tsconfig.json' });\n  }",
        ] {
            assert!(!super::passes_own_typescript(body), "{body}");
        }
        let dir = std::env::temp_dir().join(format!("bitx-env-ts-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("dist/config")).unwrap();
        std::fs::write(dir.join("dist/config/tsconfig.json"), r#"{ "compilerOptions": { "target": "es2017" } }"#).unwrap();
        std::fs::write(dir.join("package.json"), r#"{ "name": "@acme/envs.my-env", "version": "1.0.0" }"#).unwrap();
        for (passes, want_own) in [(", typescript", true), ("", false)] {
            std::fs::write(dir.join("dist/my.bit-env.js"), format!("export class MyEnv {{\n  compiler() {{\n    return TypescriptCompiler.from({{ tsconfig: require.resolve('./config/tsconfig.json'){passes} }});\n  }}\n}}\n")).unwrap();
            let p = super::env_dir_profile(&dir, 0).unwrap();
            let super::CompilerKind::Typescript { ts, .. } = &p.kind else { panic!("{:?}", p.kind) };
            let (from, own) = super::typescript_source(ts, Some(&dir)).unwrap();
            assert_eq!((from, own), (dir.join("dist"), want_own));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A tsconfig the env's compiler() takes from a property set elsewhere in the env file - in the constructor, as
    /// a class field, or a Babel-compiled field - is the env's tsconfig, as legacy loads it.
    #[test]
    fn env_tsconfig_from_a_property() {
        let cases = [
            "constructor() {\n    this.tsconfigPath = cjsRequire.resolve('./config/tsconfig.base.json');\n  }\n  compiler() {\n    return TypescriptCompiler.from({ tsconfig: this.tsconfigPath, typescript });\n  }",
            "tsconfigPath = require.resolve('./config/tsconfig.base.json');\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfigPath,\n    });\n  }",
            "constructor() {\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.base.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({ tsconfig: this.tsconfigPath });\n  }",
        ];
        for body in cases {
            let dir = std::env::temp_dir().join(format!("bitx-env-tsconfig-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(dir.join("dist/config")).unwrap();
            std::fs::write(dir.join("dist/config/tsconfig.base.json"), r#"{ "compilerOptions": { "target": "es2017", "jsx": "react-jsx" } }"#).unwrap();
            std::fs::write(dir.join("package.json"), r#"{ "name": "@acme/envs.my-env", "version": "1.0.0" }"#).unwrap();
            std::fs::write(dir.join("dist/my.bit-env.js"), format!("export class MyEnv {{\n  {body}\n}}\n")).unwrap();
            let p = super::env_dir_profile(&dir, 0).unwrap_or_else(|e| panic!("{e:#}\n{body}"));
            assert!(matches!(p.kind, super::CompilerKind::Typescript { .. }), "{}: {body}", p.label);
            assert!(p.label.contains("tsconfig.base.json"), "{}", p.label);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// #246: an env extending one whose compiler() reads `this.tsconfigPath`, without a compiler() of its own,
    /// compiles with the parent's tsconfig - its own `config/tsconfig.json` (for its build task, say) isn't the
    /// compiler's. Only overriding the property (`tsconfigPath = require.resolve('./config/tsconfig.json')`) makes it so.
    #[test]
    fn an_inherited_compiler_keeps_the_parent_s_tsconfig_unless_overridden() {
        let ws = std::env::temp_dir().join(format!("bitx-env-inherit-{}", uuid::Uuid::new_v4().simple()));
        let parent = ws.join("node_modules/@acme/envs.base-env");
        std::fs::create_dir_all(parent.join("dist/config")).unwrap();
        std::fs::write(parent.join("package.json"), r#"{ "name": "@acme/envs.base-env", "version": "1.0.0" }"#).unwrap();
        std::fs::write(parent.join("dist/config/tsconfig.json"), r#"{ "compilerOptions": { "target": "es2020" } }"#).unwrap();
        std::fs::write(
            parent.join("dist/base-env.bit-env.js"),
            "class BaseEnv {\n  constructor() {\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfigPath,\n    });\n  }\n}\nexports.BaseEnv = BaseEnv;\n",
        )
        .unwrap();
        let child = ws.join("my-env");
        std::fs::create_dir_all(child.join("dist/config")).unwrap();
        std::fs::create_dir_all(child.join("config")).unwrap();
        for f in ["config/tsconfig.json", "dist/config/tsconfig.json"] {
            std::fs::write(child.join(f), r#"{ "compilerOptions": { "target": "es6" } }"#).unwrap();
        }
        let env = |body: &str| {
            std::fs::write(child.join("dist/my-env.bit-env.js"), format!("import {{ BaseEnv }} from '@acme/envs.base-env';\nexport class MyEnv extends BaseEnv {{\n{body}\n  build() {{\n    return Pipeline.from([TypescriptTask.from({{ tsconfig: require.resolve('./config/tsconfig.json') }})]);\n  }}\n}}\n")).unwrap();
            let p = super::env_dir_profile(&child, 0).unwrap();
            let CompilerKind::Typescript { options, .. } = p.kind else { panic!("{}", p.label) };
            options["target"].as_str().unwrap_or_default().to_string()
        };
        assert_eq!(env(""), "es2020");
        assert_eq!(env("  tsconfigPath = require.resolve('./config/tsconfig.json');"), "es6");
        assert_eq!(env("  constructor() {\n    super();\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }"), "es6");
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// A parent env, a child env (compiled dist), and what the child's compiler resolves to.
    fn review_inherit(parent_env: &str, child_body: &str, grand: Option<&str>) -> String {
        let ws = std::env::temp_dir().join(format!("bitx-env-review-{}", uuid::Uuid::new_v4().simple()));
        let mk = |dir: &std::path::Path, pkg: &str, file: &str, src: &str, target: &str| {
            std::fs::create_dir_all(dir.join("dist/config")).unwrap();
            std::fs::create_dir_all(dir.join("config")).unwrap();
            std::fs::write(dir.join("package.json"), format!(r#"{{ "name": "{pkg}", "version": "1.0.0" }}"#)).unwrap();
            for f in ["config/tsconfig.json", "dist/config/tsconfig.json"] {
                std::fs::write(dir.join(f), format!(r#"{{ "compilerOptions": {{ "target": "{target}" }} }}"#)).unwrap();
            }
            std::fs::write(dir.join("dist").join(file), src).unwrap();
        };
        if let Some(g) = grand {
            mk(&ws.join("node_modules/@acme/envs.grand-env"), "@acme/envs.grand-env", "grand-env.bit-env.js", g, "es2022");
        }
        mk(&ws.join("node_modules/@acme/envs.base-env"), "@acme/envs.base-env", "base-env.bit-env.js", parent_env, "es2020");
        let child = ws.join("my-env");
        mk(&child, "@acme/envs.my-env", "my-env.bit-env.js", &format!("import {{ BaseEnv }} from '@acme/envs.base-env';\nexport class MyEnv extends BaseEnv {{\n{child_body}\n}}\n"), "es6");
        let p = super::env_dir_profile(&child, 0).unwrap();
        let _ = std::fs::remove_dir_all(&ws);
        let CompilerKind::Typescript { options, .. } = p.kind else { panic!("{}", p.label) };
        options["target"].as_str().unwrap_or_default().to_string()
    }

    const REVIEW_CHILD_FIELD: &str = "  constructor() {\n    super();\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }";

    /// #246: the parent's compiler() names its tsconfig with a literal, not a property: the child's `tsconfigPath`
    /// (every `bit create react-env` template has one) is never read, in legacy - the parent's file compiles.
    #[test]
    fn review_parent_literal_tsconfig_ignores_child_field() {
        let parent = "class BaseEnv {\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: require.resolve('./config/tsconfig.json'),\n    });\n  }\n}\nexports.BaseEnv = BaseEnv;\n";
        assert_eq!(review_inherit(parent, "", None), "es2020");
        assert_eq!(review_inherit(parent, REVIEW_CHILD_FIELD, None), "es2020");
    }

    /// #246: a parent compiler() reading another property (`this.tsconfig`): the child's `tsconfigPath` isn't it.
    #[test]
    fn review_parent_other_property() {
        let parent = "class BaseEnv {\n  constructor() {\n    _defineProperty(this, \"tsconfig\", require.resolve('./config/tsconfig.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfig,\n    });\n  }\n}\nexports.BaseEnv = BaseEnv;\n";
        assert_eq!(review_inherit(parent, REVIEW_CHILD_FIELD, None), "es2020");
        assert_eq!(review_inherit(parent, "  constructor() {\n    super();\n    _defineProperty(this, \"tsconfig\", require.resolve('./config/tsconfig.json'));\n  }", None), "es6");
    }

    /// #246: the property read two levels up (the parent env has no compiler() of its own; the grandparent's reads
    /// `this.tsconfig`): the child overriding `tsconfig` compiles with its own.
    #[test]
    fn review_grandparent_property() {
        let grand = "class GrandEnv {\n  constructor() {\n    _defineProperty(this, \"tsconfig\", require.resolve('./config/tsconfig.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfig,\n    });\n  }\n}\nexports.GrandEnv = GrandEnv;\n";
        let parent = "import { GrandEnv } from '@acme/envs.grand-env';\nexport class BaseEnv extends GrandEnv {\n  name = 'base';\n}\n";
        assert_eq!(review_inherit(parent, "", Some(grand)), "es2022");
        assert_eq!(review_inherit(parent, "  constructor() {\n    super();\n    _defineProperty(this, \"tsconfig\", require.resolve('./config/tsconfig.json'));\n  }", Some(grand)), "es6");
    }

    /// #246: overrides in other shapes JS honours: a getter, TypeScript's useDefineForClassFields output.
    #[test]
    fn review_override_shapes() {
        let parent = "class BaseEnv {\n  constructor() {\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfigPath,\n    });\n  }\n}\nexports.BaseEnv = BaseEnv;\n";
        let mut fails = vec![];
        for (what, body) in [
            ("this.x =", "  constructor() {\n    super();\n    this.tsconfigPath = require.resolve('./config/tsconfig.json');\n  }"),
            ("native field", "  tsconfigPath = require.resolve('./config/tsconfig.json');"),
            ("esm field", "  tsconfigPath = require.resolve(\"./config/tsconfig.json\");"),
            ("join", "  constructor() {\n    super();\n    this.tsconfigPath = (0, _path().join)(__dirname, 'config', 'tsconfig.json');\n  }"),
            ("Object.defineProperty", "  constructor() {\n    super(...arguments);\n    Object.defineProperty(this, \"tsconfigPath\", {\n      enumerable: true,\n      configurable: true,\n      writable: true,\n      value: require.resolve('./config/tsconfig.json')\n    });\n  }"),
            ("getter", "  get tsconfigPath() {\n    return require.resolve('./config/tsconfig.json');\n  }"),
        ] {
            let got = review_inherit(parent, body, None);
            if got != "es6" {
                fails.push(format!("{what}: {got}"));
            }
        }
        // not overrides
        for (what, body) in [
            ("local const", "  build() {\n    const tsconfigPath = require.resolve('./config/tsconfig.json');\n    return Pipeline.from([TypescriptTask.from({ tsconfig: tsconfigPath })]);\n  }"),
            ("comparison", "  check() {\n    return this.tsconfigPath == require.resolve('./config/tsconfig.json');\n  }"),
            ("block comment", "  /*\n  tsconfigPath = require.resolve('./config/tsconfig.json');\n  */"),
        ] {
            let got = review_inherit(parent, body, None);
            if got != "es2020" {
                fails.push(format!("FALSE POSITIVE {what}: {got}"));
            }
        }
        assert!(fails.is_empty(), "{fails:#?}");
    }

    /// #246: more compiled override shapes (transform-runtime's helper, loose mode's `_this`, a later `value:` past the
    /// call), and near-misses that aren't overrides (a local's reassignment, a string mentioning it).
    #[test]
    fn review2_override_shapes() {
        let parent = "class BaseEnv {\n  constructor() {\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }\n  compiler() {\n    return TypescriptCompiler.from({\n      tsconfig: this.tsconfigPath,\n    });\n  }\n}\nexports.BaseEnv = BaseEnv;\n";
        let mut fails = vec![];
        for (what, body) in [
            // @babel/plugin-transform-runtime helper
            ("runtime helper", "  constructor() {\n    super();\n    (0, _defineProperty2.default)(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }"),
            // Babel field, then later an Object.defineProperty with value: and a `});`
            ("babel then later value:", "  constructor() {\n    super();\n    _defineProperty(this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }\n  meta() {\n    return Object.defineProperty({}, 'x', { value: require.resolve('./other.json') });\n  }"),
            // Babel loose with _this
            ("_this", "  constructor() {\n    var _this = super() || this;\n    _defineProperty(_this, \"tsconfigPath\", require.resolve('./config/tsconfig.json'));\n  }"),
        ] {
            let got = review_inherit(parent, body, None);
            if got != "es6" {
                fails.push(format!("{what}: {got}"));
            }
        }
        for (what, body) in [
            ("local reassignment", "  build() {\n    let tsconfigPath;\n    tsconfigPath = require.resolve('./config/tsconfig.json');\n    return tsconfigPath;\n  }"),
            ("string mention", "  describe() {\n    return \"tsconfigPath = require.resolve('./config/tsconfig.json')\";\n  }"),
        ] {
            let got = review_inherit(parent, body, None);
            if got != "es2020" {
                fails.push(format!("FALSE POSITIVE {what}: {got}"));
            }
        }
        assert!(fails.is_empty(), "{fails:#?}");
    }

    /// An aspect-style env whose provider asks its Babel compiler for a build task (`babelCompiler.createTask()`, a
    /// method Bit 2.2.164's compilers no longer have, which bitx's runtime scripts give back) compiles with its own
    /// Babel config, as one that doesn't ask - not with teambit.harmony/node's TypeScript.
    #[test]
    fn an_old_env_asking_for_its_babel_task_compiles_with_its_own_babel() {
        let provider = |extra: &str| format!("const babelConfig = require('./babel.config.json');\nclass MyEnv {{\n  static async provider([react, envs, babel]) {{\n    const babelCompiler = babel.createCompiler({{\n      babelTransformOptions: babelConfig\n    }});\n    return envs.compose(react.compose([react.overrideCompiler(babelCompiler){extra}]));\n  }}\n}}\n");
        let dir = std::env::temp_dir().join(format!("bitx-old-env-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("dist/babel.config.json"), r#"{ "presets": ["@babel/preset-react"] }"#).unwrap();
        for extra in [", react.overrideCompilerTasks([babelCompiler.createTask()])", ""] {
            std::fs::write(dir.join("dist/my-env.main.runtime.js"), provider(extra)).unwrap();
            let profile = super::env_dir_profile(&dir, 0).unwrap();
            let super::CompilerKind::Babel { config } = profile.kind else { panic!("{extra}: {:?}", profile.kind) };
            assert_eq!(config, dir.join("dist/babel.config.json"), "{extra}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_compiler_types_forms() {
        let cases = [
            "compiler() {\n    return TypescriptCompiler.from({\n      types: resolveTypes(__dirname, ['./types']),\n    });\n  }",
            "getTypes() {\n        return resolveTypes(this.envCurrentPath, ['./types']);\n    }\n    compiler() {\n        return TypescriptCompiler.from({\n            types: this.getTypes(),\n        });\n    }",
            "constructor() {\n    _defineProperty(this, \"tsTypesPath\", './types');\n  }\n  compiler() {\n    return _typescript().TypescriptCompiler.from({\n      types: (0, _typescript().resolveTypes)(__dirname, [this.tsTypesPath])\n    });\n  }",
        ];
        for body in cases {
            let dir = std::env::temp_dir().join(format!("bitx-env-types-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(dir.join("dist/types/nested")).unwrap();
            std::fs::write(dir.join("dist/my.bit-env.js"), format!("export class MyEnv {{\n  {body}\n}}\n")).unwrap();
            std::fs::write(dir.join("dist/types/style.d.ts"), "").unwrap();
            std::fs::write(dir.join("dist/types/nested/asset.d.ts"), "").unwrap();
            let names: Vec<String> = super::env_compiler_types(&dir).unwrap().iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
            assert_eq!(names, ["asset.d.ts", "style.d.ts"], "{body}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// An env whose `compiler()` reaches BabelCompiler through its own helper methods (as node-babel-mocha's
    /// `this.getCJSbabelCompilerHandler(…)`), with its tester's Babel config earlier in the file than the compiler's.
    #[test]
    fn babel_compiler_through_env_methods() {
        let dir = std::env::temp_dir().join(format!("bitx-babel-env-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("dist/config")).unwrap();
        std::fs::write(dir.join("dist/config/mocha.babel.config.js"), "").unwrap();
        std::fs::write(dir.join("dist/config/cjs.babel.config.js"), "").unwrap();
        let env = "class NodeBabelMocha {\n  compiler() {\n    return this.getCJSbabelCompilerHandler('dist', '.js', false);\n  }\n  tester() {\n    return _defender2().MochaTester.from({\n      babelConfig: require.resolve('./config/mocha.babel.config.js')\n    });\n  }\n  getCJSbabelCompilerOptions(distDir = 'dist/cjs', targetExtension = '.cjs') {\n    return _objectSpread({}, { distDir, babelConfig: require.resolve('./config/cjs.babel.config'), targetExtension });\n  }\n  getCJSbabelCompilerHandler(distDir = 'dist/cjs', targetExtension = '.cjs', concatDistDir = true) {\n    const opts = this.getCJSbabelCompilerOptions(distDir, targetExtension, concatDistDir);\n    return _compilation().BabelCompiler.from(opts);\n  }\n}\n";
        std::fs::write(dir.join("dist/node-babel-mocha.bit-env.js"), env).unwrap();
        let profile = super::env_dir_profile(&dir, 0).unwrap();
        let super::CompilerKind::Babel { config } = profile.kind else { panic!("{:?}", profile.kind) };
        assert!(config.ends_with("dist/config/cjs.babel.config.js"), "{}", config.display());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parent_env_after_comments() {
        let esm = "/**\n * this env extends the Bit official Harmony environment.\n */ import { HarmonyEnv } from '@bitdev/harmony.harmony-env';\nimport { StarterList } from '@teambit/generator';\nexport class SymphonyEnv extends HarmonyEnv {\n}";
        assert_eq!(parent_env_package(esm).as_deref(), Some("@bitdev/harmony.harmony-env"));
        let cjs = "class AttReact extends _reactreactenv().ReactEnv {}\nfunction _reactreactenv() {\n    const data = require(\"@teambit/react.react-env\");\n}";
        assert_eq!(parent_env_package(cjs).as_deref(), Some("@teambit/react.react-env"));
    }

    use super::*;
    #[test]
    fn helpers() {
        assert_eq!(js_path("a/b.tsx"), "a/b.js");
        assert_eq!(js_path("x.mts"), "x.mjs");
        assert_eq!(split_package("@teambit/react.v17.react-env/config/tsconfig.json"), ("@teambit/react.v17.react-env".into(), "config/tsconfig.json".into()));
        let src = "class A extends _node().NodeEnv {\n  compiler() {\n    // x\n    return _ts().TypescriptCompiler.from({ tsconfig: this.tsconfigPath });\n  }\n}\nfunction _node() {\n  const data = require(\"@teambit/node.node\");\n}";
        assert!(method_body(src, "compiler()").unwrap().contains("TypescriptCompiler"));
        assert_eq!(parent_env_package(src).as_deref(), Some("@teambit/node.node"));
        assert_eq!(parent_env_package("import { ReactRspackEnv } from '@teambit/rspack.envs.react-env';\nexport class CloudReact extends ReactRspackEnv {").as_deref(), Some("@teambit/rspack.envs.react-env"));
    }
    /// A Harmony-style env composed on the node env with `overrideTsConfig(require('./typescript/tsconfig'))` (as
    /// teambit.dot-symphony/envs/symphony-node): its tsconfig's emitDecoratorMetadata reaches SWC, so typegoose-style
    /// `@prop()` properties get their `design:type` metadata, which loads under Node with reflect-metadata.
    #[test]
    fn env_tsconfig_emits_decorator_metadata() {
        let dir = std::env::temp_dir().join(format!("bitx-decorator-env-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dist/typescript")).unwrap();
        fs::write(dir.join("package.json"), r#"{"name":"@x/node-env","version":"0.0.2","main":"dist/index.js"}"#).unwrap();
        fs::write(
            dir.join("dist/node.extension.js"),
            "function _node() { const data = require(\"@teambit/node\"); return data; }\nconst tsconfig = require('./typescript/tsconfig');\nclass NodeExtension {\n  static async provider([node, envs]) {\n    const nodeEnv = node.compose([node.overrideTsConfig(tsconfig), node.overrideBuildTsConfig(tsconfig)]);\n  }\n}\n",
        )
        .unwrap();
        fs::write(dir.join("dist/typescript/tsconfig.json"), r#"{"compilerOptions":{"emitDecoratorMetadata":true,"experimentalDecorators":true}}"#).unwrap();
        let profile = env_dir_profile(&dir, 0).unwrap();
        let CompilerKind::Typescript { options, esm, .. } = profile.kind else { panic!("{:?}", profile.kind) };
        assert_eq!(options["emitDecoratorMetadata"], true, "{options}");
        let src = "function prop(): PropertyDecorator { return (target, key) => { (target.constructor as any).props = [...((target.constructor as any).props || []), [key, Reflect.getMetadata('design:type', target, key).name]]; }; }\nexport class Lane {\n  @prop()\n  public laneId: string;\n  @prop()\n  public deleted?: boolean;\n}\n";
        let parser = json!({ "syntax": "typescript", "tsx": false, "decorators": true });
        let (code, _) = run_swc(swc_options_from_tsconfig(&options, esm, parser), "lanes.ts", src, &dir).unwrap();
        assert!(code.contains("design:type"), "{code}");
        // run under Node with reflect-metadata (Bit's runtime has it), when both are on this machine
        let runtime = crate::platform::home_dir().join(".bitx/runtime");
        let reflect = fs::read_dir(&runtime).into_iter().flatten().flatten().map(|e| e.path().join("node_modules/.pnpm/node_modules/reflect-metadata")).find(|p| p.join("package.json").exists());
        if let (Some(reflect), Some(node)) = (reflect, crate::platform::which("node")) {
            fs::write(dir.join("lanes.js"), &code).unwrap();
            let script = format!("require({:?}); const {{ Lane }} = require({:?}); console.log(JSON.stringify(Lane.props));", reflect.to_string_lossy(), dir.join("lanes.js").to_string_lossy());
            let out = std::process::Command::new(node).args(["-e", &script]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), r#"[["laneId","String"],["deleted","Boolean"]]"#, "{}", String::from_utf8_lossy(&out.stderr));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn swc_tsx_esm() {
        let opts = swc_options_from_tsconfig(&json!({"target":"es2017","module":"esnext","jsx":"react-jsx","sourceMap":true}), false, json!({"syntax":"typescript","tsx":true}));
        let (code, map) = run_swc(opts, "a.tsx", "import type { X } from './x';\nexport const A = (p: X) => <div>{p}</div>;", Path::new("/w/a")).unwrap();
        assert!(code.contains("react/jsx-runtime"), "{code}");
        assert!(!code.contains("./x"));
        assert!(map.is_some());
    }
}

// ---- what `bitx build` builds ----------------------------------------------------------------------

/// What `bitx build` builds when no component is named (legacy's default): the new and modified components, the
/// workspace components depending on them (through workspace components only), and the workspace dependencies of
/// those (built as well: there's no registry to take them from, like legacy's self-hosted capsules).
pub fn build_selection(ws: &Workspace) -> Result<Vec<ComponentId>> {
    let report = crate::status::status(ws)?;
    let deps: HashMap<&ComponentId, &Vec<ComponentId>> = report.components.iter().map(|c| (&c.id, &c.fs_component_deps)).collect();
    let mut set: std::collections::HashSet<ComponentId> = report.components.iter().filter(|c| c.is_new || c.is_modified()).map(|c| c.id.clone()).collect();
    loop {
        let dependents: Vec<ComponentId> = report.components.iter().filter(|c| !set.contains(&c.id) && c.fs_component_deps.iter().any(|d| set.contains(d))).map(|c| c.id.clone()).collect();
        if dependents.is_empty() {
            break;
        }
        set.extend(dependents);
    }
    let mut stack: Vec<ComponentId> = set.iter().cloned().collect();
    while let Some(id) = stack.pop() {
        for d in deps.get(&id).copied().into_iter().flatten() {
            if deps.contains_key(d) && set.insert(d.clone()) {
                stack.push(d.clone());
            }
        }
    }
    let mut out: Vec<ComponentId> = set.into_iter().collect();
    out.sort_by_key(|id| id.to_string());
    Ok(out)
}

/// Whether `node_modules/<package>` is a workspace component's own linked package: a real directory (reached through
/// no link) whose generated package.json carries `_bit_local`, as bitx's and legacy's component linking write it.
/// Not a link into `.pnpm`, not an installed package's copy: their files are the installed package's (on Linux, hard
/// links into the machine's package store), so nothing may be compiled or linked into them.
pub(crate) fn is_component_link_dir(nm: &Path, package: &str) -> bool {
    let dir = nm.join(package);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    match (dir.canonical(), nm.canonical()) {
        (Ok(real), Ok(nm_real)) if real == nm_real.join(package) => {}
        _ => return false,
    }
    let pj = dir.join("package.json");
    fs::symlink_metadata(&pj).is_ok_and(|m| m.is_file()) && fs::read(&pj).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| v["_bit_local"] == true)
}

/// Make `to` hold exactly `from`'s files: changed or new files are moved in, identical ones are left as they are,
/// files `from` doesn't have are removed.
fn sync_dir(from: &Path, to: &Path) -> Result<()> {
    let mut keep = std::collections::HashSet::new();
    for entry in walkdir_files(from)? {
        let rel = entry.strip_prefix(from).unwrap().to_path_buf();
        let target = to.join(&rel);
        keep.insert(rel);
        if fs::read(&target).ok() == fs::read(&entry).ok() && target.is_file() {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        if target.is_dir() {
            fs::remove_dir_all(&target)?;
        }
        fs::rename(&entry, &target)?;
    }
    for old in walkdir_files(to)? {
        if !keep.contains(old.strip_prefix(to).unwrap()) {
            // another bitx compiling the same component (bitx start and bitx watch both running) may have removed
            // it already: gone is what's wanted
            if let Err(e) = fs::remove_file(&old) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e.into());
                }
            }
        }
    }
    Ok(())
}

/// The links in a component's package directory (`node_modules/<pkg>/<file>` → its source file) made to match its
/// files: links to files the component no longer has are removed, new files are linked. dist (and the env compiler's
/// own dist dir, `dist_dir`), node_modules and package.json are the package's own and stay.
fn prune_package_links(pkg_dir: &Path, src_root: &Path, files: &[crate::workspace::files::ComponentFile], dist_dir: &str) {
    let dist_top = dist_dir.split('/').next().unwrap_or("dist");
    let wanted: std::collections::HashSet<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    let mut stack = vec![pkg_dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let Ok(rel) = path.strip_prefix(pkg_dir) else { continue };
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            if d == pkg_dir && (rel_s == "dist" || rel_s == dist_top || rel_s == "node_modules" || rel_s == "package.json" || rel_s.starts_with(".dist-")) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                // only links into this component's source: anything else isn't ours to remove
                let points_here = fs::read_link(&path).is_ok_and(|t| t.starts_with(src_root));
                if points_here && !wanted.contains(rel_s.as_str()) {
                    let _ = crate::platform::remove_symlink(&path);
                }
            } else if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    for f in files.iter().filter(|f| f.relative_path != "package.json") {
        let at = pkg_dir.join(&f.relative_path);
        if fs::symlink_metadata(&at).is_err() {
            if let Some(parent) = at.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = crate::platform::link_file(&f.abs, &at);
        }
    }
}

pub(crate) fn walkdir_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d)? {
            let e = e?;
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod env_not_installed_tests {
    use super::*;

    /// A built env package with no env file (an older aspect-based env) is named by its componentId; one without its
    /// build (a workspace env not compiled yet) and one with an env file aren't.
    #[test]
    fn components_on_a_built_env_without_an_env_file() {
        let base = std::env::temp_dir().join(format!("bitx-no-env-file-{}", uuid::Uuid::new_v4().simple()));
        let old = base.join("old-env");
        fs::create_dir_all(old.join("dist")).unwrap();
        fs::write(old.join("dist/old.main.runtime.js"), "").unwrap();
        fs::write(old.join("package.json"), r#"{ "name": "@acme/envs.old", "componentId": { "scope": "acme.envs", "name": "old" } }"#).unwrap();
        let unbuilt = base.join("unbuilt-env");
        fs::create_dir_all(&unbuilt).unwrap();
        fs::write(unbuilt.join("package.json"), r#"{ "name": "@acme/envs.unbuilt" }"#).unwrap();
        let modern = base.join("modern-env");
        fs::create_dir_all(modern.join("dist")).unwrap();
        fs::write(modern.join("dist/modern.bit-env.js"), "").unwrap();
        assert!(built_without_env_file(&old) && !built_without_env_file(&unbuilt) && !built_without_env_file(&modern));
        let id = |s: &str| ComponentId::parse_scoped(s).0;
        let why = |d: &Path| format!("no env file in {}", d.display());
        let unsupported = vec![(id("acme.design/a"), why(&old)), (id("acme.design/b"), why(&unbuilt)), (id("acme.design/c"), "a Vue compiler".to_string())];
        assert_eq!(envs_without_env_file(&unsupported), vec![(id("acme.design/a"), "acme.envs/old".to_string())]);
        let _ = fs::remove_dir_all(&base);
    }

    /// Components with no compiler because an env isn't installed: on it, and on a workspace env that couldn't be
    /// built because its own env is that one (its package has no env file) - attributed to the missing env; any
    /// other reason stays a compiler bitx lacks.
    #[test]
    fn components_on_a_missing_env_and_on_a_workspace_env_built_on_it() {
        let id = |s: &str| ComponentId::parse_scoped(s).0;
        let ws_env = id("acme.design/envs/my-env");
        let pkg = crate::deps::detect::component_package_name(&ws_env);
        let unsupported = vec![
            (ws_env.clone(), not_installed("bitdev.node/node-env", "5.0.3")),
            (id("acme.design/button"), format!("no env file in /ws/node_modules/{pkg}")),
            (id("acme.design/card"), format!("no env file in C:\\ws\\node_modules\\{}", pkg.replace('/', "\\"))),
            (id("acme.design/readme"), not_installed("bitdev.general/readme-env", "2.0.2")),
            (id("acme.design/other"), "a compiler bitx doesn't know".to_string()),
        ];
        let got = envs_not_installed(&unsupported);
        let envs: Vec<(String, String)> = got.iter().map(|(c, e)| (c.to_string(), e.clone())).collect();
        assert_eq!(
            envs,
            vec![
                (ws_env.to_string(), "bitdev.node/node-env".to_string()),
                (id("acme.design/button").to_string(), "bitdev.node/node-env".to_string()),
                (id("acme.design/card").to_string(), "bitdev.node/node-env".to_string()),
                (id("acme.design/readme").to_string(), "bitdev.general/readme-env".to_string()),
            ]
        );
    }
}
