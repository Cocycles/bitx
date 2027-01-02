//! `bitx test`: each component's tests, run by its own runner — the package's `scripts.test` when it has
//! one, else its env's tester (`tester()` in the env: Vitest, Jest or Mocha with the env's config) — without
//! loading Bit.
//! Components on the same env run in one tester process; spec files are the env's tester dev patterns. Python
//! projects run with pytest from the workspace's .venv (its own test file patterns), all in one process.

use std::collections::BTreeMap;
use crate::program::BIT;
use crate::platform::Canonical;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use crate::compile::{method_body, parent_env_package};
use crate::node_resolve::{env_main_file, resolve_package};
use crate::models::{ComponentId, Version};
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::Workspace;

#[derive(Debug, Clone)]
pub enum Runner {
    /// the package's own `scripts.test`, run in its directory
    Script(String),
    /// the env's Vitest: `vitest run --config <config>`, on the source spec files
    Vitest { bin: PathBuf, config: PathBuf },
    /// the env's Jest (Bit's JestTester): the compiled spec files in node_modules/<package>/dist
    Jest { jest: PathBuf, config: PathBuf, snapshot_resolver: Option<PathBuf> },
    /// the env's Mocha (Bit's MochaTester): the source spec files through @babel/register with the env's config
    Mocha { mocha: PathBuf, register: PathBuf, config: Option<PathBuf>, babel_config: Option<PathBuf> },
    /// a core env's own test runner (pytest, Maven / Gradle test)
    CoreEnv(crate::toolchain::Toolchain),
    /// the env's own tester class (one bitx has no native runner for: a framework's Vitest tester that prepares the
    /// framework per component), run through the env as legacy's TesterService runs it (env_tester_run.cjs)
    EnvTester { env_id: String, env_version: String, env_main: PathBuf },
    /// a tester bitx can't run natively yet
    Unsupported(String),
}

pub struct TestComponent {
    pub id: ComponentId,
    pub root_dir: String,
    /// spec files, relative to the workspace root
    pub specs: Vec<String>,
}

/// Components run together: the same runner (env + config, or one package's script).
pub struct Group {
    pub label: String,
    pub runner: Runner,
    pub components: Vec<TestComponent>,
}

impl Group {
    /// Why its runner can't run, said of its label (the reason itself doesn't name it): `the env <id>'s tester can't
    /// run here: …` for an env's group (an env id names its scope), `<label> can't run here: …` for a core env's tool
    /// (`pytest`, `cargo test`) or a package's script.
    pub fn cant_run(&self, why: &str) -> String {
        if self.label.contains('/') && !self.label.contains(' ') {
            format!("the env {}'s tester can't run here: {why}", self.label)
        } else {
            format!("{} can't run here: {why}", self.label)
        }
    }
}

/// What `bitx test` would run, like legacy `bit test`: with no arguments the new and modified components
/// (`unmodified`: every component); arguments are component patterns (ids, names, `scope/*`, `scope/**`)
/// or spec file paths (only those files run). Components without spec files are left out.
pub fn plan(ws: &Workspace, args: &[String], unmodified: bool) -> Result<Vec<Group>> {
    Ok(plan_selected(ws, args, unmodified)?.0)
}

/// [`plan`], and every component the arguments select - those without spec files too (legacy's components to test,
/// what `test --json --summary` counts). Spec file paths are relative to the caller's directory
/// ([`Workspace::caller_dir`]).
pub fn plan_selected(ws: &Workspace, args: &[String], unmodified: bool) -> Result<(Vec<Group>, Vec<ComponentId>)> {
    let cwd = ws.caller_dir().unwrap_or_else(|| ws.root.clone());
    let (file_args, pattern_args): (Vec<&String>, Vec<&String>) = args.iter().partition(|a| cwd.join(a).is_file());
    if !file_args.is_empty() && !pattern_args.is_empty() {
        let non_files: Vec<&str> = pattern_args.iter().map(|a| a.as_str()).collect();
        bail!("unable to mix test-file paths with component patterns. the following are not files: {}", non_files.join(", "));
    }
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    // spec files given by path: (as given, relative to the workspace root, the rootDir of the component owning it)
    let ws_root = ws.root.canonical().unwrap_or_else(|_| ws.root.clone());
    let mut given: Vec<(&str, String, String)> = Vec::new();
    for a in &file_args {
        let rel = cwd.join(a).canonical().ok().and_then(|p| p.strip_prefix(&ws_root).ok().map(|r| r.to_string_lossy().replace('\\', "/")));
        let owner = rel.as_ref().and_then(|rel| root_dirs.iter().filter(|d| *d == "." || rel.starts_with(&format!("{d}/"))).max_by_key(|d| if *d == "." { 0 } else { d.len() }));
        match (rel, owner) {
            (Some(rel), Some(owner)) => given.push((a.as_str(), rel, owner.clone())),
            _ => bail!("the file \"{a}\" does not belong to any component in this workspace, unable to test it"),
        }
    }
    let files: Vec<String> = given.iter().map(|(_, rel, _)| rel.clone()).collect();
    // component patterns: comma-separated lists too (`"a, b"`, `"**, !x"`), like the other commands
    let patterns: Vec<String> = pattern_args.iter().map(|a| a.trim().to_string()).filter(|p| !p.is_empty()).collect();
    let changed = patterns.is_empty() && files.is_empty() && !unmodified;
    let repo = Repository::open(&ws.scope_path).ok();
    let report = crate::status::status(ws)?;
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let config = ws.config()?;
    let ctx = crate::fs_version::WorkspaceContext::new(&ws.root, &bitmap.entries, config.as_ref());
    let matches = |id: &ComponentId| {
        // with spec files given, every component is a candidate and only those files run
        patterns.is_empty() || patterns.iter().any(|p| crate::models::matches_pattern(id, p))
    };
    // (legacy idsByPattern: a pattern matching no workspace component is an error, not "nothing to test")
    if !patterns.is_empty() && !report.components.iter().any(|st| matches(&st.id)) {
        return Err(crate::pattern::no_match(&patterns.join(", ")));
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut selected: Vec<ComponentId> = Vec::new();
    // by default the new and modified components and their workspace dependents, transitively (legacy's
    // getComponentsByUserInput with includeDependents: a change is tested where it's used too)
    let dependents: std::collections::BTreeSet<ComponentId> = if changed {
        let seeds: Vec<ComponentId> = report.components.iter().filter(|st| st.is_new || st.is_modified()).map(|st| st.id.clone()).collect();
        // (a component pending import isn't loaded: its dependents only count for `impact`, not here)
        let pending: std::collections::HashSet<&ComponentId> = report.components.iter().filter(|st| st.import_pending).map(|st| &st.id).collect();
        crate::impact::workspace_dependents(&report, &seeds).into_keys().filter(|id| !pending.contains(id)).collect()
    } else {
        Default::default()
    };
    for st in report.components.iter().filter(|st| matches(&st.id) && (!changed || st.is_new || st.is_modified() || dependents.contains(&st.id))) {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == st.id) else { continue };
        // (the workspace's components only, as build selects them - legacy's getAllIdsAvailableOnLane: a soft-removed
        // one, or one only on another lane, has nothing here to test)
        if entry.is_soft_removed() || !entry.is_available_on_current_lane() {
            continue;
        }
        // (spec files given by path: only their components, as legacy's getComponentsByTestFiles)
        if files.is_empty() || given.iter().any(|(_, _, owner)| owner == entry.root_dir()) {
            selected.push(st.id.clone());
        }
        let dir = ws.root.join(entry.root_dir());
        let version = repo.as_ref().and_then(|r| {
            let m = crate::models::ModelComponent::load(r, &st.id).ok().flatten()?;
            Version::load(r, &m.resolve(entry.version())?).ok().flatten()
        });
        let env = st.issues.env.clone().or_else(|| version.as_ref().and_then(|v| v.env()));
        // a core env that runs its components' tests (pytest, Maven / Gradle test)
        let core = crate::core_envs::for_dir(&ws.root, &dir).filter(|e| e.test_patterns().is_some());
        // spec files: the core env's test files, else the env's tester patterns (as recorded, else what the env
        // records on a snap)
        let mut patterns = match core.and_then(|e| e.test_patterns()) {
            Some(p) => p.iter().map(|p| p.to_string()).collect(),
            None => tester_patterns(version.as_ref()),
        };
        if patterns.is_empty() {
            if let (Some(r), Some(e)) = (&repo, &env) {
                let data = crate::env_aspects::for_new_component(&ws.root, r, &ctx.components, &st.id, e, entry.main_file());
                if let Some((_, d)) = data.iter().find(|(n, _)| *n == crate::deps::core_aspects::DEV_FILES_ASPECT) {
                    patterns = d["devPatterns"]["teambit.defender/tester"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
                }
            }
        }
        if patterns.is_empty() {
            patterns = vec!["**/*.spec.*".into(), "**/*.test.*".into()];
        }
        let set = if core.is_some() { crate::fs_version::strict_globset(&patterns) } else { crate::fs_version::dev_globset(&patterns) };
        let prefix = format!("{}/", entry.root_dir());
        let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix) && d.len() > prefix.len()).cloned().collect();
        // (a core env component whose manifest turns its tests off: none of its files run here)
        let tests_off = core.is_some_and(|e| e.tests_off(&dir));
        let all_specs: Vec<String> = component_files(&ignore, entry.root_dir(), &nested)?
            .into_iter()
            .filter(|_| !tests_off)
            .filter(|f| set.is_match(&f.relative_path) || core.is_some_and(|e| e.is_test_file(&f.relative_path, &f.abs)))
            .map(|f| f.relative_path)
            // (the workspace root's: not a test of a component in a folder under it - one bit.lock doesn't list yet,
            // a `components` glob's - which runs with its own component)
            .filter(|f| entry.root_dir() != "." || !root_dirs.iter().any(|d| d != "." && f.starts_with(&format!("{d}/"))))
            .collect();
        // (those its own test runner runs: a Python project's, not a nested project's, under its `testpaths`)
        // a file given by path must be one of its component's spec files (legacy getComponentsByTestFiles) - any
        // of them: one its runner leaves out by itself (outside its testpaths) runs when asked for, as pytest runs it
        for (arg, rel, _) in given.iter().filter(|(_, _, owner)| owner == entry.root_dir()) {
            let in_comp = if entry.root_dir() == "." { rel.as_str() } else { &rel[prefix.len()..] };
            if !all_specs.iter().any(|s| s == in_comp) {
                let suggestion = if all_specs.is_empty() {
                    format!("the component \"{}\" has no test files", st.id)
                } else {
                    format!("the test files of \"{}\" are: {}", st.id, all_specs.join(", "))
                };
                bail!("the file \"{arg}\" is not a recognized test file. {suggestion}");
            }
        }
        let all_specs = match core {
            Some(e) if files.is_empty() => {
                let (selected, note) = e.select_tests(&dir, all_specs, &st.id.to_string());
                if let Some(n) = note {
                    eprintln!(" ℹ {n}");
                }
                selected
            }
            _ => all_specs,
        };
        // (the workspace root's component: its files' paths are the workspace's)
        let in_ws = |f: String| if entry.root_dir() == "." { f } else { format!("{prefix}{f}") };
        let specs: Vec<String> = all_specs.into_iter().map(in_ws).filter(|f| files.is_empty() || files.contains(f)).collect();
        if specs.is_empty() {
            continue;
        }
        let comp = TestComponent { id: st.id.clone(), root_dir: entry.root_dir().to_string(), specs };
        // the package's own test script wins
        let script = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|pj| pj["scripts"]["test"].as_str().map(String::from));
        let (key, label, runner) = match script {
            _ if core.is_some() => {
                let env = core.unwrap();
                let runner = match env.test_ready(ws) {
                    Ok(()) => Runner::CoreEnv(env.toolchain()),
                    Err(why) => Runner::Unsupported(format!("{why:#}")),
                };
                (format!("core:{}", env.toolchain().name()), env.test_label(ws), runner)
            }
            Some(s) => (format!("script:{}", st.id), format!("{} · its test script", st.id), Runner::Script(s)),
            None => {
                let env = env.clone().unwrap_or_else(|| "teambit.harmony/node".into());
                let runner = env_runner(ws, &env);
                (format!("env:{env}"), env.clone(), runner)
            }
        };
        groups.entry(key).or_insert_with(|| Group { label, runner, components: Vec::new() }).components.push(comp);
    }
    Ok((groups.into_values().collect(), selected))
}

thread_local! {
    /// set by `run_captured`: the testers' output goes here instead of the terminal
    static CAPTURE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// PATH for a package's script, as npm runs one: node_modules/.bin of its folder and every folder above it up to the
/// workspace root (a nested package reaches its parents' tools), then the PATH it was given
pub fn script_path(root: &Path, dir: &Path) -> Result<std::ffi::OsString> {
    let mut bins = Vec::new();
    let mut at = Some(dir);
    while let Some(d) = at {
        bins.push(d.join("node_modules").join(".bin"));
        if d == root || !d.starts_with(root) {
            break;
        }
        at = d.parent();
    }
    Ok(std::env::join_paths(bins.into_iter().chain(std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default()))?)
}

/// A tester's run: streamed to the terminal, or kept for `run_captured` (in a build, also its output's lines as they're
/// printed: `build_output`).
pub(crate) fn exec(cmd: &mut Command) -> std::io::Result<std::process::ExitStatus> {
    if CAPTURE.with(|c| c.borrow().is_none()) {
        return crate::diag::proc::status(cmd);
    }
    let out = crate::build_output::output(cmd, "tester")?;
    CAPTURE.with(|c| {
        if let Some(buf) = c.borrow_mut().as_mut() {
            buf.push_str(&String::from_utf8_lossy(&out.stdout));
            buf.push_str(&String::from_utf8_lossy(&out.stderr));
        }
    });
    Ok(out.status)
}

/// `run` with the testers' output kept instead of streamed (a build shows it only when a test fails): (passed, output).
pub fn run_captured(ws: &Workspace, group: &Group, results: Option<&Path>) -> Result<(bool, String)> {
    CAPTURE.with(|c| *c.borrow_mut() = Some(String::new()));
    let r = run(ws, group, results);
    let output = CAPTURE.with(|c| c.borrow_mut().take()).unwrap_or_default();
    Ok((r?, output))
}

/// Run one group, its output streamed. `Ok(true)` when every test passed. With `results`, the tester writes its
/// per-file results there as JSON (an array of [`FileResult`]): Jest, Vitest, Mocha and an env's own tester (not a
/// package's script, nor a core env's runner).
pub fn run(ws: &Workspace, group: &Group, results: Option<&Path>) -> Result<bool> {
    if let Some(r) = results {
        let _ = std::fs::remove_file(crash_file(r));
    }
    let status = run_tester(ws, group, results)?;
    if let (Some(r), Some(code)) = (results, status) {
        if code != 0 {
            write_unreported(group, r, code, &ws.root);
        }
        let _ = std::fs::remove_file(crash_file(r));
    }
    Ok(status.is_none_or(|c| c == 0))
}

/// Where a tester's runner script writes why its run failed before it reported any spec file (its error's message):
/// beside the results file.
fn crash_file(results: &Path) -> PathBuf {
    let mut name = results.as_os_str().to_owned();
    name.push(".crash");
    PathBuf::from(name)
}

/// A tester run that failed before it reported any spec file (no results written: the env's Jest config failing to
/// load, a Babel version check, a crash): each of its spec files reported as one that couldn't run, with why - the
/// runner's error when it said, else its exit code - as legacy's tester reports a run that threw (each file an error),
/// so `--junit`'s report and the summary count them as failures rather than as files without tests.
fn write_unreported(group: &Group, results: &Path, code: i32, ws_root: &Path) {
    if !matches!(group.runner, Runner::Vitest { .. } | Runner::Jest { .. } | Runner::Mocha { .. } | Runner::EnvTester { .. }) {
        return;
    }
    if std::fs::read(results).ok().and_then(|b| serde_json::from_slice::<Vec<FileResult>>(&b).ok()).is_some() {
        return;
    }
    let said = std::fs::read_to_string(crash_file(results)).ok().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    let why = match said {
        Some(m) => format!("the tester failed before it ran this spec file: {}", m.chars().take(4000).collect::<String>()),
        None if code < 0 => format!("the tester was ended by a signal ({}) before it reported this spec file (its output is in the log)", -code),
        None => format!("the tester exited with code {code} before it reported this spec file (its output is in the log)"),
    };
    let files: Vec<Value> = group
        .components
        .iter()
        .flat_map(|c| &c.specs)
        .map(|s| serde_json::json!({ "path": ws_root.join(s).to_string_lossy(), "error": why, "tests": [], "unreported": true }))
        .collect();
    let _ = std::fs::write(results, Value::Array(files).to_string());
}

/// [`run`]'s tester: its exit code (the signal's number negated when a signal ended it), None for a group nothing ran for (a tester bitx can't
/// run) or whose runner says only whether it passed (a core env's).
fn run_tester(ws: &Workspace, group: &Group, results: Option<&Path>) -> Result<Option<i32>> {
    crate::progress::mark(format!("test: {} ({} components)", group.label, group.components.len()));
    // (only the env's testers need Node: a Python-only workspace may not have it)
    let node = || crate::env_host::node_binary().ok_or_else(|| anyhow!(crate::tools::missing(crate::tools::Tool::Node, &format!("{BIT} test (it runs the env's tester)"))));
    let status = match &group.runner {
        Runner::CoreEnv(t) => {
            let components: Vec<(String, Vec<String>)> = group.components.iter().map(|c| (c.root_dir.clone(), c.specs.clone())).collect();
            return crate::core_envs::of(*t).test(ws, &components, false).map(|r| Some(if r.passed { 0 } else { 1 }));
        }
        Runner::Vitest { bin, config } => {
            // Bit's VitestTester config (globals, jsdom, …) merged with the env's, like legacy
            let specs: Vec<&String> = group.components.iter().flat_map(|c| &c.specs).collect();
            let script = crate::platform::bitx_dir().join("vitest-run.mjs");
            std::fs::create_dir_all(script.parent().unwrap())?;
            std::fs::write(&script, include_str!("vitest_run.mjs"))?;
            // the vitest package: <dir>/<bin>
            let vitest_dir = bin.ancestors().find(|d| d.join("package.json").is_file()).map(|d| d.to_path_buf()).unwrap_or_else(|| bin.clone());
            let mut cmd = crate::env_host::node_command(&node()?);
            results_env(results, &mut cmd);
            legacy_json_env(ws, group, &mut cmd)?;
            exec(cmd.arg(&script).arg(&vitest_dir).arg(config).arg(&ws.root).args(specs).current_dir(&ws.root))?
        }
        Runner::Jest { jest, config, snapshot_resolver } => {
            // the source spec files, like legacy's TesterService (patterns resolved in the component dirs),
            // transformed by the env's Jest config; imports of other components resolve to their packages
            let specs: Vec<String> = group.components.iter().flat_map(|c| c.specs.iter().map(|s| ws.root.join(s).to_string_lossy().to_string())).collect();
            let script = crate::platform::bitx_dir().join("jest-run.cjs");
            std::fs::create_dir_all(script.parent().unwrap())?;
            std::fs::write(&script, include_str!("jest_run.js"))?;
            // every component's source dir is a root, like legacy's workspace root: their __mocks__ (manual
            // mocks of node modules, e.g. __mocks__/styled-jsx/css.js) apply, without crawling node_modules
            let mut source_roots: Vec<String> = ws
                .bitmap()?
                .entries
                .iter()
                // (only directories on disk: Jest refuses a missing root - a deleted component's, `bitx delete`)
                .filter(|e| e.root_dir() != "." && ws.root.join(e.root_dir()).is_dir())
                .map(|e| ws.root.join(e.root_dir()).to_string_lossy().to_string())
                .collect();
            // (a component tested elsewhere - sign's capsule-shaped copy - is a root too)
            for c in &group.components {
                let dir = ws.root.join(&c.root_dir).to_string_lossy().to_string();
                if !source_roots.contains(&dir) {
                    source_roots.push(dir);
                }
            }
            // Bit's local snapshot resolver (the jest tester assigns it): x.spec.ts → __snapshots__/x.spec.js.snap
            let resolver = snapshot_resolver.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            let mut cmd = crate::env_host::node_command(&node()?);
            cmd.arg(&script).arg(jest).arg(config).arg(&ws.root).arg(resolver).args(specs).env("BITX_JEST_SOURCE_ROOTS", source_roots.join("\n")).current_dir(&ws.root);
            results_env(results, &mut cmd);
            legacy_json_env(ws, group, &mut cmd)?;
            exec(&mut cmd)?
        }
        Runner::Mocha { mocha, register, config, babel_config } => {
            let script = crate::platform::bitx_dir().join("mocha-run.cjs");
            std::fs::create_dir_all(script.parent().unwrap())?;
            std::fs::write(&script, include_str!("mocha_run.js"))?;
            let components: Vec<Value> = group
                .components
                .iter()
                .map(|c| serde_json::json!({ "id": c.id.to_string(), "componentDir": ws.root.join(&c.root_dir).to_string_lossy(), "specs": c.specs.iter().map(|s| ws.root.join(s).to_string_lossy().to_string()).collect::<Vec<_>>() }))
                .collect();
            let opt = |p: &Option<PathBuf>| p.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            let mut cmd = crate::env_host::node_command(&node()?);
            results_env(results, &mut cmd);
            legacy_json_env(ws, group, &mut cmd)?;
            exec(
                cmd
                .arg(&script)
                .arg(mocha)
                .arg(register)
                .arg(opt(config))
                .arg(opt(babel_config))
                .arg(&ws.root)
                .env("BITX_MOCHA_COMPONENTS", serde_json::to_string(&components)?)
                .current_dir(&ws.root),
            )?
        }
        Runner::Script(script) => {
            let c = &group.components[0];
            let dir = ws.root.join(&c.root_dir);
            let mut cmd = crate::platform::shell(script);
            // no terminal input: a tester that watches when it has one (vitest) runs once and exits
            exec(cmd.current_dir(&dir).env("PATH", script_path(&ws.root, &dir)?).stdin(std::process::Stdio::null()))?
        }
        Runner::EnvTester { env_id, env_version, env_main } => {
            let script = crate::platform::bitx_dir().join("env-tester-run.cjs");
            std::fs::create_dir_all(script.parent().unwrap())?;
            std::fs::write(&script, include_str!("env_tester_run.cjs"))?;
            let components: Vec<Value> = group
                .components
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "id": c.id.to_string(),
                        "componentDir": ws.root.join(&c.root_dir),
                        "specs": c.specs.iter().map(|s| ws.root.join(s)).collect::<Vec<_>>(),
                    })
                })
                .collect();
            let job = serde_json::json!({ "envId": env_id, "envVersion": env_version, "envMain": env_main, "rootDir": ws.root, "components": components });
            let mut cmd = crate::env_host::node_command(&node()?);
            // Bit's core aspects an env's tester imports (`@teambit/tester`'s Tests): the installed runtime's
            if let Some(nm) = crate::ui::runtime::bit_core_if_installed() {
                cmd.env("BITX_BIT_RUNTIME_NM", nm);
            }
            results_env(results, &mut cmd);
            legacy_json_env(ws, group, &mut cmd)?;
            exec(cmd.arg(&script).env("BITX_ENV_TESTER", job.to_string()).current_dir(&ws.root))?
        }
        Runner::Unsupported(_) => return Ok(None),
    };
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    Ok(Some(status.code().unwrap_or_else(|| signal.map(|s| -s).unwrap_or(-1))))
}

thread_local! {
    /// set by `run_legacy_json`: where the tester writes legacy's Tests for `bitx test --json`
    static LEGACY_JSON: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Where the tester writes its per spec file results ([`FileResult`]s), when asked for them.
fn results_env(results: Option<&Path>, cmd: &mut Command) {
    if let Some(results) = results {
        cmd.env("BITX_TEST_RESULTS", results).env("BITX_TEST_CRASH", crash_file(results));
    }
}

/// The tester's env for `test --json` (see [`run_legacy_json`]): the file to write legacy's Tests to, and the
/// components with their spec files (absolute).
fn legacy_json_env(ws: &Workspace, group: &Group, cmd: &mut Command) -> Result<()> {
    let Some(file) = LEGACY_JSON.with(|f| f.borrow().clone()) else { return Ok(()) };
    let components: Vec<Value> =
        group.components.iter().map(|c| serde_json::json!({ "id": c.id.to_string(), "componentDir": ws.root.join(&c.root_dir).to_string_lossy(), "specs": c.specs.iter().map(|s| ws.root.join(s).to_string_lossy().to_string()).collect::<Vec<_>>() })).collect();
    cmd.env("BITX_TEST_LEGACY_JSON", file).env("BITX_TEST_COMPONENTS", serde_json::to_string(&components)?);
    Ok(())
}

/// `run` for `bitx test --json`: the tester's output kept (legacy silences it), and its results as legacy's Tests
/// (`{ components: [{ componentId, results: { testFiles, success, start, … }, errors }] }`) when the tester reports
/// them (Jest, Mocha, an env's own tester; else None): (passed, Tests, output).
pub fn run_legacy_json(ws: &Workspace, group: &Group, results: Option<&Path>) -> Result<(bool, Option<Value>, String)> {
    let file = std::env::temp_dir().join(format!("bitx-test-legacy-{}-{}.json", std::process::id(), group.label.replace(['/', '@', ':', ' '], "_")));
    let _ = std::fs::remove_file(&file);
    LEGACY_JSON.with(|f| *f.borrow_mut() = Some(file.clone()));
    let r = run_captured(ws, group, results);
    LEGACY_JSON.with(|f| *f.borrow_mut() = None);
    let tests = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let _ = std::fs::remove_file(&file);
    let (ok, output) = r?;
    Ok((ok, tests, output))
}

/// One spec file's results as the tester reported them (legacy's TestsFiles): what `bitx test --junit` writes.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct FileResult {
    /// the spec file, absolute
    pub path: String,
    /// when the run started (ISO 8601)
    pub start: Option<String>,
    /// the file couldn't run (a syntax error, a suite without tests)
    pub error: Option<String>,
    pub tests: Vec<CaseResult>,
    /// written by bitx for a run that failed before the tester reported anything (see `write_unreported`): its error
    /// is the run's, not the file's - the tester's output says more
    #[serde(default)]
    pub unreported: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CaseResult {
    pub name: String,
    pub status: String,
    /// milliseconds
    pub duration: f64,
    pub failure: Option<String>,
}

/// The results as JUnit XML, legacy's testsResultsToJUnitFormat (junit-report-builder): a suite per component,
/// a case per test (classname = the spec file's name), a file that couldn't run as a case with an error.
pub fn junit_xml(groups: &[Group], results: &[FileResult], ws_root: &Path) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n");
    for c in groups.iter().flat_map(|g| &g.components) {
        // compared resolved: the tester may report a symlinked root's real path (/var → /private/var)
        let real = |p: &Path| p.canonical().unwrap_or_else(|_| p.to_path_buf());
        let specs: Vec<PathBuf> = c.specs.iter().map(|s| real(&ws_root.join(s))).collect();
        let files: Vec<&FileResult> = results.iter().filter(|r| specs.contains(&real(Path::new(&r.path)))).collect();
        // (classname, name, error, failure, skipped, seconds)
        let mut cases: Vec<(String, String, Option<String>, Option<String>, bool, Option<f64>)> = Vec::new();
        for f in &files {
            let file = Path::new(&f.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if let Some(e) = &f.error {
                cases.push((file.clone(), file.clone(), Some(e.clone()), None, false, None));
            }
            for t in &f.tests {
                let skipped = t.status == "skipped" || t.status == "pending";
                cases.push((file.clone(), t.name.clone(), None, t.failure.clone(), skipped, (t.duration > 0.0).then(|| t.duration / 1000.0)));
            }
        }
        let count = |f: &dyn Fn(&(String, String, Option<String>, Option<String>, bool, Option<f64>)) -> bool| cases.iter().filter(|c| f(c)).count();
        let timestamp = files.iter().find_map(|f| f.start.clone()).map(|t| format!(" timestamp=\"{}\"", xml_attr(&t))).unwrap_or_default();
        xml.push_str(&format!(
            "  <testsuite name=\"{}\"{timestamp} tests=\"{}\" failures=\"{}\" errors=\"{}\" skipped=\"{}\"",
            xml_attr(&c.id.to_string()),
            cases.len(),
            count(&|c| c.3.is_some()),
            count(&|c| c.2.is_some()),
            count(&|c| c.4),
        ));
        if cases.is_empty() {
            xml.push_str("/>\n");
            continue;
        }
        xml.push_str(">\n");
        for (classname, name, error, failure, skipped, time) in &cases {
            let time = time.map(|t| format!(" time=\"{t}\"")).unwrap_or_default();
            let mut children = Vec::new();
            if let Some(f) = failure {
                children.push(format!("<failure message=\"{}\"/>", xml_attr(&strip_ansi(f))));
            }
            if let Some(e) = error {
                children.push(format!("<error message=\"{}\"/>", xml_attr(&strip_ansi(e))));
            }
            if *skipped {
                children.push("<skipped/>".to_string());
            }
            let open = format!("    <testcase classname=\"{}\" name=\"{}\"{time}", xml_attr(classname), xml_attr(name));
            if children.is_empty() {
                xml.push_str(&format!("{open}/>\n"));
            } else {
                xml.push_str(&format!("{open}>\n{}    </testcase>\n", children.iter().map(|c| format!("      {c}\n")).collect::<String>()));
            }
        }
        xml.push_str("  </testsuite>\n");
    }
    xml.push_str("</testsuites>");
    xml
}

/// An XML attribute value, escaped as xmlbuilder escapes it.
pub(crate) fn xml_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;").replace('\t', "&#x9;").replace('\n', "&#xA;").replace('\r', "&#xD;")
}

/// Text without terminal colour codes (`ESC[…m`).
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The tester patterns a stored version recorded (`teambit.component/dev-files`).
fn tester_patterns(version: Option<&Version>) -> Vec<String> {
    let Some(v) = version else { return vec![] };
    v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| crate::models::ext_id(e).as_deref() == Some(crate::deps::core_aspects::DEV_FILES_ASPECT))
        .map(|e| e["data"]["devPatterns"]["teambit.defender/tester"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// The env's tester, from its `tester()` (inherited from the env it extends when it doesn't define one). Why it can't
/// run doesn't name the env again: it's the group's label, which every report prints beside it.
fn env_runner(ws: &Workspace, env: &str) -> Runner {
    if crate::deps::core_aspects::is_core_env(env) {
        return core_runner(ws, env, None);
    }
    // an env id always names its scope, dotted or not (legacy's default remote names have no dot)
    let (id, ver) = ComponentId::parse_scoped(env);
    let pkg = crate::deps::detect::component_package_name(&id);
    let nm = ws.root.join("node_modules");
    let Some(dir) = crate::node_resolve::find_package_version(&nm, &pkg, ver.as_deref().unwrap_or("")).or_else(|| crate::node_resolve::find_package_version(&nm, &pkg, "")) else {
        return Runner::Unsupported(format!("not installed (run {BIT} install)"));
    };
    if let Some(runner) = tester_of(&dir, 0) {
        // an env's own tester: the env itself is loaded (its tester() may be inherited)
        if let Runner::EnvTester { .. } = runner {
            // (an aspect-based env's core tester first, as before)
            if let Some((core, config)) = aspect_env_tester(&dir) {
                return core_runner(ws, core, config);
            }
            let Some(env_main) = env_main_file(&dir) else { return Runner::Unsupported("no env file to run its tester from".into()) };
            return Runner::EnvTester { env_id: id.to_string(), env_version: ver.unwrap_or_default(), env_main };
        }
        return runner;
    }
    match aspect_env_tester(&dir) {
        Some((core, config)) => core_runner(ws, core, config),
        None => Runner::Unsupported("no tester bitx can run".into()),
    }
}

/// A core env's Jest tester (`core`, for an env on it): the react env's CJS Jest setup
/// (ReactEnv.createCjsJestTester), with the node env's config for the node env (NodeEnv.getTester: React's CJS
/// config in a node test environment), or `config` when the env overrides it.
/// @teambit/react comes from the workspace, else Bit's runtime in ~/.bitx (installed once, like the core envs' linter
/// and formatter): the node and react envs' components don't get Bit's framework linked into the workspace.
fn core_runner(ws: &Workspace, core: &str, config: Option<PathBuf>) -> Runner {
    let ws_react = ws.root.join("node_modules").join("@teambit").join("react");
    let react = if ws_react.join("package.json").exists() {
        ws_react
    } else {
        match crate::ui::runtime::bit_core() {
            Ok(nm) => nm.join("@teambit").join("react"),
            Err(e) => return Runner::Unsupported(format!("its Jest tester needs Bit's runtime: {e:#}")),
        }
    };
    // @teambit/node beside the @teambit/react in use (the workspace's, else the runtime's), before following its link
    // into the store
    let node = react.parent().map(|p| p.join("node"));
    let node_config = || {
        let node = node.as_ref()?;
        ["dist/jest/jest.config.js", "jest/jest.config.js"].iter().map(|p| node.join(p)).find(|p| p.is_file())
    };
    let react = react.canonical().unwrap_or(react);
    let react_config = || ["jest/jest.cjs.config.js", "dist/jest/jest.cjs.config.js"].iter().map(|p| react.join(p)).find(|p| p.is_file());
    let config = config.or_else(|| if core == "teambit.harmony/node" { node_config() } else { None }).or_else(react_config);
    let jest = resolve_package(&react, "jest");
    let snapshot_resolver = resolve_package(&react, "@teambit/defender.jest-tester")
        .map(|t| t.join("dist").join("config").join("custom-resolver").join("snapshotResolverLocal.js"))
        .filter(|p| p.exists());
    match (config, jest) {
        (Some(config), Some(jest)) => Runner::Jest { jest, config, snapshot_resolver },
        _ => Runner::Unsupported(format!("its Jest tester needs Bit's runtime installed (run {BIT} install)")),
    }
}

/// An aspect-based env's tester (Harmony-style, before env classes): an aspect whose provider registers an env
/// built on a core env — `envs.registerEnv(node.compose([node.overrideTsConfig(tsconfig), …]))`,
/// `envs.merge(new MyEnv(react.reactEnv), react.reactEnv)` — read from its main runtime (`*.main.runtime.js`,
/// `*.extension.js`) without running it. The tester is the core env's: (the core env id, the Jest config the env
/// passes to `overrideJestConfig`, if any).
fn aspect_env_tester(dir: &Path) -> Option<(&'static str, Option<PathBuf>)> {
    let dist = dir.join("dist");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dist)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_str().is_some_and(|n| n.ends_with(".main.runtime.js") || n.ends_with(".extension.js"))))
        .collect();
    files.sort();
    // (commented-out code isn't the env's: a template's `// react.overrideJestConfig(...)` left as a hint)
    let (file, src) = files.into_iter().filter_map(|p| std::fs::read_to_string(&p).ok().map(|s| (p, without_comments(&s)))).find(|(_, s)| s.contains("registerEnv("))?;
    let requires = |pkg: &str| src.contains(&format!("require(\"{pkg}\")")) || src.contains(&format!("require('{pkg}')")) || src.contains(&format!("from '{pkg}'")) || src.contains(&format!("from \"{pkg}\""));
    // the core env it's built on: named by its env property when it merges one, else by the core aspect it depends on
    // (the node env before react: the node env is built on react's)
    let core = if src.contains(".nodeEnv") {
        "teambit.harmony/node"
    } else if src.contains(".reactEnv") {
        "teambit.react/react"
    } else if requires("@teambit/node") {
        "teambit.harmony/node"
    } else if requires("@teambit/react") {
        "teambit.react/react"
    } else {
        return None;
    };
    Some((core, override_jest_config(&src, &file, dir)))
}

/// JavaScript source without its comments (`//` to the end of the line, `/* */`), strings and template literals kept.
fn without_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    if n == '\n' {
                        out.push('\n');
                    }
                    prev = n;
                }
            }
            ('"' | '\'' | '`', _) => {
                quote = Some(c);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// `overrideJestConfig(require.resolve('./jest.config'))` — or of a variable set to one — in an aspect-based env.
fn override_jest_config(src: &str, file: &Path, dir: &Path) -> Option<PathBuf> {
    let i = src.find("overrideJestConfig(")?;
    let arg = src[i + "overrideJestConfig(".len()..].split(')').next()?.trim();
    let line = if arg.contains("resolve(") {
        format!("{arg})")
    } else {
        // a variable (`const jestConfig = require.resolve('…')`)
        let name = arg.rsplit('.').next()?;
        src.lines().find(|l| l.contains(&format!("{name} = ")) && l.contains("resolve("))?.to_string()
    };
    let q = line.find("resolve(")?;
    let lit = line[q + 8..].trim_start();
    let quote = lit.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let rel = &lit[1..1 + lit[1..].find(quote)?];
    [file.parent()?.join(rel), dir.join(rel)]
        .into_iter()
        .flat_map(|base| ["", ".js", ".cjs"].map(|ext| PathBuf::from(format!("{}{ext}", base.display()))))
        .find(|p| p.is_file())
}

fn tester_of(dir: &Path, depth: usize) -> Option<Runner> {
    if depth > 5 {
        return None;
    }
    let main = env_main_file(dir)?;
    let src = std::fs::read_to_string(&main).ok()?;
    // the tester exactly (`VitestTester.from(…)`), not a framework's own tester class named after it
    // (`NuxtjsVitestTester`), which bitx's runner for the standard one would misconfigure
    let names = |body: &str, class: &str| {
        body.match_indices(class).any(|(i, _)| !body[..i].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') && !body[i + class.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    match method_body(&src, "tester()") {
        Some(body) if names(&body, "VitestTester") => {
            let config = config_path(&body, &src, &main, dir, "vitestConfigPath")?;
            let vitest = resolve_package(dir, "vitest")?;
            let pj: Value = serde_json::from_slice(&std::fs::read(vitest.join("package.json")).ok()?).ok()?;
            let bin = pj["bin"].as_str().or_else(|| pj["bin"]["vitest"].as_str())?;
            Some(Runner::Vitest { bin: vitest.join(bin), config })
        }
        Some(body) if names(&body, "JestTester") => {
            let config = config_path(&body, &src, &main, dir, "jestConfigPath")?;
            let tester = resolve_package(dir, "@teambit/defender.jest-tester");
            // the env's own jest, else the tester package's dependency (an isolated install doesn't hoist it to the
            // env), as MochaTester's mocha
            let jest = resolve_package(dir, "jest").or_else(|| resolve_package(tester.as_ref()?, "jest"))?;
            let snapshot_resolver = tester
                .map(|t| t.join("dist").join("config").join("custom-resolver").join("snapshotResolverLocal.js"))
                .filter(|p| p.exists());
            Some(Runner::Jest { jest, config, snapshot_resolver })
        }
        Some(body) if names(&body, "MochaTester") => {
            // mocha and @babel/register: the tester package's own dependencies
            let tester = resolve_package(dir, "@teambit/defender.mocha-tester")?;
            Some(Runner::Mocha {
                mocha: resolve_package(&tester, "mocha")?,
                register: resolve_package(&tester, "@babel/register")?,
                config: config_path(&body, &src, &main, dir, "mochaConfigPath"),
                babel_config: config_path(&body, &src, &main, dir, "babelConfig"),
            })
        }
        Some(_) => Some(Runner::EnvTester { env_id: String::new(), env_version: String::new(), env_main: main }),
        // not defined here: the env it extends
        None => {
            let parent = parent_env_package(&src)?;
            tester_of(&resolve_package(dir, &parent)?, depth + 1)
        }
    }
}

/// The tester's config file: `config: require.resolve('…')` in `tester()`, or the env's `<prop> = …resolve('…')`.
fn config_path(body: &str, src: &str, main: &Path, dir: &Path, prop: &str) -> Option<PathBuf> {
    let resolved_literal = |s: &str| -> Option<String> {
        let q = s.find("resolve(")?;
        let lit = s[q + 8..].trim_start();
        let quote = lit.chars().next().filter(|c| *c == '\'' || *c == '"')?;
        let end = lit[1..].find(quote)?;
        Some(lit[1..1 + end].to_string())
    };
    let rel = body
        .find("config:")
        .and_then(|i| {
            let line = body[i..].lines().next()?;
            if line.contains("resolve(") { resolved_literal(line) } else { None }
        })
        .or_else(|| {
            // `prop = …resolve('…')`, Babel's `_defineProperty(this, "prop", …resolve('…'))`, or `prop: …resolve('…')`
            // in the tester's options
            [format!("{prop} = "), format!("\"{prop}\", "), format!("{prop}: ")]
                .iter()
                .filter_map(|k| src.find(k.as_str()))
                .find_map(|i| src[i..].lines().next().filter(|l| l.contains("resolve(")).and_then(resolved_literal))
        })?;
    // like require.resolve: the path as is, else with Node's extensions
    [main.parent()?.join(&rel), dir.join(&rel)]
        .into_iter()
        .flat_map(|base| ["", ".js", ".cjs", ".mjs", "/index.js"].map(|ext| PathBuf::from(format!("{}{ext}", base.display()))))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cant_run_is_worded_per_label() {
        let g = |label: &str| Group { label: label.into(), runner: Runner::Unsupported(String::new()), components: Vec::new() };
        assert_eq!(g("acme.envs/node@1.0.0").cant_run("no tester bitx can run"), "the env acme.envs/node@1.0.0's tester can't run here: no tester bitx can run");
        assert_eq!(g("pytest").cant_run("no .venv"), "pytest can't run here: no .venv");
        assert_eq!(g("acme.ui/button · its test script").cant_run("x"), "acme.ui/button · its test script can't run here: x");
    }
    /// A run that failed before it reported anything: each spec file an error with the runner's message (else its exit
    /// code), in the JUnit report; a run that reported, or one that passed, is left as it reported.
    #[test]
    fn a_run_that_reported_nothing_has_each_spec_file_as_an_error() {
        let dir = std::env::temp_dir().join(format!("bitx-unreported-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let jest = Runner::Jest { jest: "jest".into(), config: "c.js".into(), snapshot_resolver: None };
        let comp = |name: &str, specs: &[&str]| TestComponent { id: ComponentId::new("acme.ui", name), root_dir: name.into(), specs: specs.iter().map(|s| s.to_string()).collect() };
        let group = Group { label: "acme.envs/react".into(), runner: jest, components: vec![comp("a", &["a/a.spec.tsx", "a/b.spec.tsx"]), comp("b", &["b/b.spec.tsx"])] };
        let results = dir.join("results.json");
        std::fs::write(crash_file(&results), "Requires Babel \"^7.22.0\", but was loaded with \"7.20.2\"\n").unwrap();
        write_unreported(&group, &results, 1, &dir);
        let read: Vec<FileResult> = serde_json::from_slice(&std::fs::read(&results).unwrap()).unwrap();
        assert_eq!(read.len(), 3);
        assert!(read.iter().all(|f| f.unreported && f.tests.is_empty() && f.error.as_deref().is_some_and(|e| e.ends_with("Requires Babel \"^7.22.0\", but was loaded with \"7.20.2\""))), "{read:?}");
        let xml = junit_xml(std::slice::from_ref(&group), &read, &dir);
        assert!(xml.contains("<testsuite name=\"acme.ui/a\" tests=\"2\" failures=\"0\" errors=\"2\" skipped=\"0\">"), "{xml}");
        assert!(xml.contains("<testsuite name=\"acme.ui/b\" tests=\"1\" failures=\"0\" errors=\"1\" skipped=\"0\">"), "{xml}");
        assert!(xml.contains("<testcase classname=\"b.spec.tsx\" name=\"b.spec.tsx\">"), "{xml}");
        // without the runner's message: its exit code
        let _ = std::fs::remove_file(&results);
        let _ = std::fs::remove_file(crash_file(&results));
        write_unreported(&group, &results, 134, &dir);
        let read: Vec<FileResult> = serde_json::from_slice(&std::fs::read(&results).unwrap()).unwrap();
        assert!(read[0].error.as_deref().unwrap().contains("exited with code 134"), "{read:?}");
        // ended by a signal (SIGKILL): said so, not as an exit code
        let _ = std::fs::remove_file(&results);
        write_unreported(&group, &results, -9, &dir);
        let read: Vec<FileResult> = serde_json::from_slice(&std::fs::read(&results).unwrap()).unwrap();
        assert!(read[0].error.as_deref().unwrap().contains("ended by a signal (9)"), "{read:?}");
        // a run that reported keeps its results
        std::fs::write(&results, "[]").unwrap();
        write_unreported(&group, &results, 1, &dir);
        assert_eq!(std::fs::read_to_string(&results).unwrap(), "[]");
        // a package's own test script reports nothing per file: left alone
        let script = Group { label: "acme.ui/a · its test script".into(), runner: Runner::Script("npm test".into()), components: vec![comp("a", &["a/a.spec.tsx"])] };
        let _ = std::fs::remove_file(&results);
        write_unreported(&script, &results, 1, &dir);
        assert!(!results.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commented_out_code_is_not_read() {
        let src = "// react.overrideJestConfig(require.resolve('./jest/jest.config')),\nconst u = 'http://x'; /* block\n overrideJestConfig( */ env.registerEnv(a);\n";
        let s = super::without_comments(src);
        assert!(!s.contains("overrideJestConfig"), "{s}");
        assert!(s.contains("'http://x'") && s.contains("registerEnv(a)"), "{s}");
        assert_eq!(s.lines().count(), src.lines().count());
    }
}
