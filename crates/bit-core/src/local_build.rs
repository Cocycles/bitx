//! The build of new versions, run locally. Asked for (`tag --build`, `snap --build`, `ci … --build`): legacy's whole
//! pipeline - the env's build pipeline, then the snap or tag pipeline - through Bit's own builder on bitx's capsules
//! (`build_pipeline`), its results stored in the new Versions' builder data as legacy stores them (the pipeline
//! report, the tasks' aspectsData and artifacts). By default, for components whose scope is a `file://` remote
//! (nothing else will ever build them): bitx's own compile (its native JS output plus the `.d.ts` declarations
//! legacy's TypescriptCompiler emits) and pack (`.npmignore` applied), stored in the shape Ripple writes - the
//! compiler's `dist` artifact, the package tarball (`PACK_ARTIFACT`), the pipeline report, the pkg task's `pkgJson`
//! in the builder's aspectsData - so export ships the files and a scope serves the tarball as the package
//! (`install::scope_registry`).

use std::path::{Path, PathBuf};
use crate::program::BIT;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Map, Value};

use crate::models::{ext_id, ComponentId, Version};
use crate::object::{ObjectType, RawObject};
use crate::repo::Repository;
use crate::workspace::Workspace;

/// The builder artifact holding a Version's package tarball: (task aspect, task name, artifact name), its file
/// `package-tar/<scope>-<name>-<version>.tgz` (legacy's PackComponents task)
pub const PACK_ARTIFACT: (&str, &str, &str) = ("teambit.pkg/pkg", "PackComponents", "package tar file");
const BUILDER: &str = "teambit.pipelines/builder";
const DR: &str = "teambit.dependencies/dependency-resolver";
/// npm's fixed mtime for tarball entries (1985-10-26T08:15:00Z): the same files pack to the same bytes
const TAR_MTIME: u64 = 499_162_500;
const TYPES_SCRIPT: &str = include_str!("local_build_types.js");

const COMPILER: (&str, &str, &str) = ("teambit.compilation/compiler", "TSCompiler", "compile components for artifact dist");
pub(crate) const PACK_DESCRIPTION: &str = "Packing components into a .tgz file";
const TESTER: &str = "teambit.defender/tester";
const PKG: &str = "teambit.pkg/pkg";

/// Which build runs.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// legacy's whole pipeline with these options (an explicit build); None: bitx's own compile and pack (the
    /// default build of components whose scope is a `file://` remote)
    pub pipeline: Option<crate::build_pipeline::PipelineOptions>,
    /// compile with each env's own compiler (its `typescript` and tsconfig: JS, declarations and maps as legacy's
    /// TypescriptCompiler emits them) instead of bitx's native compile - a build whose output is published (`sign`)
    pub env_compiler: bool,
    /// each component's env pipeline tasks (`aspect:name`, `sign`): the env's own tools run for the ones bitx runs
    /// natively (the linter)
    pub env_tasks: std::collections::HashMap<ComponentId, Vec<String>>,
    /// each component's env compile tasks as its build pipeline names them (`TypescriptCompile` and its description,
    /// `sign`): what its builder data records for bitx's compile, as legacy records the env's own task
    pub env_compilers: std::collections::HashMap<ComponentId, Vec<(String, String)>>,
}

impl BuildOptions {
    /// the tester's and linter's failures don't fail the build (legacy `--loose`: left out of the build's verdict,
    /// still in its report)
    pub fn loose(&self) -> bool {
        self.pipeline.as_ref().is_some_and(|p| p.loose)
    }

    /// whether the pipeline runs the tester task
    pub fn tests(&self) -> bool {
        self.pipeline.as_ref().is_some_and(|p| !p.skip_tests)
    }
}

/// One task as it ran (legacy's TaskResults): what it is, when, and each component's errors.
#[derive(Debug, Clone)]
pub struct TaskRun {
    pub aspect: String,
    pub name: String,
    pub description: String,
    /// the env the task ran for (a tester runs per env), when it's one env's
    pub env: Option<String>,
    /// epoch milliseconds
    pub start: u64,
    pub end: u64,
    /// the components it ran on, each with its errors (none: it passed)
    pub components: Vec<(ComponentId, Vec<String>)>,
    /// why the task didn't run, when it didn't
    pub skipped: Option<String>,
    /// bitx ran it natively (else: the task's own code, through Bit's runtime)
    pub native: bool,
    /// the components it warned about, each with its warnings (legacy's `warnings`: recorded, the build goes on)
    pub warnings: Vec<(ComponentId, Vec<String>)>,
}

impl TaskRun {
    /// what a build report groups the task under: its env, or the packages' own scripts
    pub fn group(&self) -> String {
        match &self.env {
            Some(e) => e.clone(),
            None if self.aspect == OWN_SCRIPT_TASK.0 => "own build scripts".into(),
            None => "(no env)".into(),
        }
    }

    /// Its warnings about `id` (none: it had none).
    pub fn warnings_of(&self, id: &ComponentId) -> Vec<String> {
        self.warnings.iter().find(|(c, _)| c == id).map(|(_, w)| w.clone()).unwrap_or_default()
    }

    /// `<aspect>:<name>`, as legacy names a task in its errors
    pub fn id(&self) -> String {
        format!("{}:{}", self.aspect, self.name)
    }

    pub fn ms(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// legacy's progress prefix: `[Pkg: PackComponents]` (the aspect's name, capitalized)
    pub fn label(&self) -> String {
        Self::label_of(&self.aspect, &self.name)
    }

    /// [`TaskRun::label`] of a task not run yet
    pub fn label_of(aspect: &str, name: &str) -> String {
        let short = aspect.rsplit('/').next().unwrap_or(aspect);
        let pretty: Vec<String> = short.split('-').map(|t| t.chars().next().map(|c| c.to_uppercase().chain(t.chars().skip(1)).collect()).unwrap_or_default()).collect();
        format!("[{}: {name}]", pretty.join(" "))
    }

    pub fn failed(&self) -> impl Iterator<Item = &(ComponentId, Vec<String>)> {
        self.components.iter().filter(|(_, e)| !e.is_empty())
    }

    /// The tester's task (an env's Jest, Vitest, Mocha …).
    pub fn is_tester(&self) -> bool {
        self.aspect == TESTER
    }

    /// The tester's (and linter's) failures are what `--loose` lets through.
    pub fn is_loose_task(&self) -> bool {
        self.aspect == TESTER || self.aspect == "teambit.defender/linter"
    }
}

#[derive(Debug, Default)]
pub struct BuildReport {
    /// (component, package `name@version`)
    pub built: Vec<(ComponentId, String)>,
    /// (component, why its build failed)
    pub failed: Vec<(ComponentId, String)>,
    /// (component, a failure `--loose` let through)
    pub warnings: Vec<(ComponentId, String)>,
    /// (a dependency outside the build, why its compile failed): the build pipeline compiled it for its declarations
    /// and failed on it, as legacy's does - never one of the versions built
    pub dependencies_failed: Vec<(ComponentId, String)>,
    /// the tasks in the order they ran
    pub tasks: Vec<TaskRun>,
    pub ms: u128,
}

impl BuildReport {
    /// legacy's build error (TaskResultsList.getErrorMessageFormatted): each failed task, its env, its components'
    /// errors and their count. None when nothing failed (`loose`: only the tester's failures).
    pub fn error_message(&self, loose: bool) -> Option<String> {
        let mut out = Vec::new();
        for t in self.tasks.iter().filter(|t| !(loose && t.is_loose_task())) {
            let failed: Vec<_> = t.failed().collect();
            if failed.is_empty() {
                continue;
            }
            let env = t.env.as_deref().map(|e| format!(" of env \"{e}\"")).unwrap_or_default();
            let errors: Vec<String> = failed.iter().map(|(id, errs)| format!("component: {id}\n{}", errs.join("\n"))).collect();
            let n: usize = failed.iter().map(|(_, e)| e.len()).sum();
            out.push(format!("Failed task {}: \"{}\"{env}\n{}\n\nFound {n} errors in {} components", out.len() + 1, t.id(), errors.join("\n\n"), failed.len()));
        }
        (!out.is_empty()).then(|| format!("The following errors were found while running the build pipeline\n{}", out.join("\n\n")))
    }
}

/// A build error for the terminal: stack frames inside node_modules folded into one line per run (the frames of
/// the component's own files stay), blank-line runs collapsed. The full text is in the build's output log.
pub fn condense_for_terminal(msg: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut folded = 0;
    let flush = |out: &mut Vec<String>, folded: &mut usize| {
        if *folded > 0 {
            out.push(format!("      … {} frame{} in node_modules", folded, if *folded == 1 { "" } else { "s" }));
            *folded = 0;
        }
    };
    for line in msg.lines() {
        let t = line.trim_start();
        if t.starts_with("at ") && line.contains("node_modules") {
            folded += 1;
            continue;
        }
        flush(&mut out, &mut folded);
        if line.trim().is_empty() && out.last().is_some_and(|l| l.trim().is_empty()) {
            continue;
        }
        out.push(line.to_string());
    }
    flush(&mut out, &mut folded);
    dedupe_test_failures(&out).join("\n")
}

/// A test runner's failures (`  ● <test>` blocks) with the same error as the block before (the same message and frames
/// but for the spec line) shown once: the others as one line each under it.
fn dedupe_test_failures(lines: &[String]) -> Vec<String> {
    let is_header = |l: &str| l.trim_start().starts_with("● ") && l.starts_with(' ');
    let is_end = |l: &str| l.starts_with("component: ") || l.starts_with("Found ") || l.starts_with("Failed task ");
    // the block's text without its header and the lines that differ per test (the spec frame, blank lines)
    let key = |body: &[String]| -> String {
        body.iter()
            .filter(|l| !l.trim().is_empty())
            .filter(|l| !(l.trim_start().starts_with("at ") && (l.contains(".spec.") || l.contains(".test."))))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut out = Vec::new();
    let mut i = 0;
    let mut last_key: Option<String> = None;
    let mut same: Vec<String> = Vec::new();
    let flush_same = |out: &mut Vec<String>, same: &mut Vec<String>| {
        for name in same.drain(..) {
            out.push(format!("{name}  · the same error"));
        }
    };
    while i < lines.len() {
        if !is_header(&lines[i]) {
            if is_end(&lines[i]) {
                flush_same(&mut out, &mut same);
                last_key = None;
            }
            out.push(lines[i].clone());
            i += 1;
            continue;
        }
        let header = lines[i].clone();
        let mut j = i + 1;
        while j < lines.len() && !is_header(&lines[j]) && !is_end(&lines[j]) {
            j += 1;
        }
        let body = &lines[i + 1..j];
        let k = key(body);
        if last_key.as_deref() == Some(k.as_str()) {
            same.push(header);
        } else {
            flush_same(&mut out, &mut same);
            out.push(header);
            out.extend(body.iter().cloned());
            last_key = Some(k);
        }
        i = j;
    }
    flush_same(&mut out, &mut same);
    // the "same error" lines sit right after the first block: a blank line before what follows
    out
}

pub(crate) fn now() -> u64 {
    crate::lane::now_ms().parse().unwrap_or(0)
}

/// Builds the new versions (component, Version hash) of the workspace's components and stores their artifacts:
/// legacy's pipeline (`opts.pipeline`), else bitx's compile (with the `.d.ts` declarations) and pack.
pub fn build(ws: &Workspace, versions: &[(ComponentId, String)], opts: &BuildOptions) -> Result<BuildReport> {
    let t0 = Instant::now();
    let mut report = BuildReport::default();
    // a removal's version builds nothing (its buildStatus says skipped)
    let repo = Repository::open(&ws.scope_path)?;
    let versions: Vec<(ComponentId, String)> =
        versions.iter().filter(|(_, h)| Version::load(&repo, h).ok().flatten().is_some_and(|v| v.value["buildStatus"] != "skipped")).cloned().collect();
    if versions.is_empty() {
        return Ok(report);
    }
    // crates, Python projects, Java modules: built by their own toolchains (`build_core`), never through a JavaScript
    // env's pipeline - the rest as before
    let bitmap = ws.bitmap()?;
    let dir_of = |id: &ComponentId| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| e.root_dir().to_string());
    let java_root = |id: &ComponentId| bitmap.entries.iter().find(|e| e.id() == *id).is_some_and(|e| crate::workspace::manifest::is_java_root(&ws.root, e.root_dir(), e.main_file()));
    let (core, versions): (Vec<(ComponentId, String)>, Vec<(ComponentId, String)>) =
        versions.into_iter().partition(|(id, _)| dir_of(id).is_some_and(|d| crate::core_envs::for_dir(&ws.root, &ws.root.join(&d)).is_some()));
    // (a Java build's root component - its root pom or Gradle settings - has nothing of its own to build: its modules'
    // builds build with it, and no env pipeline - Bit's runtime - loads for it; as sign and `bitx build`)
    let versions: Vec<(ComponentId, String)> = versions.into_iter().filter(|(id, _)| !java_root(id)).collect();
    if core.is_empty() && versions.is_empty() {
        return Ok(report);
    }
    if !core.is_empty() {
        let items: Vec<(ComponentId, String, String)> = core.iter().filter_map(|(id, h)| Some((id.clone(), h.clone(), dir_of(id)?))).collect();
        // (a pipeline skipping tests: every task but the tests - the overview page too)
        let only: Vec<String> = match &opts.pipeline {
            Some(p) if p.skip_tests => ["install", "fetch", "compile", "build", "wheel", "jar", "crate", "schema", crate::lang_overview::PREVIEW_TASK].iter().map(|s| s.to_string()).collect(),
            _ => Vec::new(),
        };
        let mut core_report = build_core(ws, &items, &only)?;
        if versions.is_empty() {
            core_report.ms = t0.elapsed().as_millis();
            return Ok(core_report);
        }
        let mut rest = build(ws, &versions, opts)?;
        rest.built.extend(core_report.built);
        rest.failed.extend(core_report.failed);
        rest.tasks.extend(core_report.tasks);
        rest.ms = t0.elapsed().as_millis();
        return Ok(rest);
    }
    // packages that build themselves (their own build script, as `bitx build` runs it): built by it, never by their
    // env's pipeline - when a build pipeline was asked for (`--build`, `ci merge --build`) or for a sign. A plain
    // tag/snap (a file:// remote builds its versions by default) compiles and packs them as before: it never runs a
    // package's own scripts.
    let own_scripts = opts.pipeline.is_some() || opts.env_compiler;
    let scripted: Vec<bool> = versions.iter().map(|(id, _)| own_scripts && dir_of(id).is_some_and(|d| crate::package_script::builds_itself(&ws.root, &d))).collect();
    if scripted.iter().any(|s| *s) {
        let mut own = build_in_dependency_order(ws, &repo, &versions, &scripted, opts)?;
        own.ms = t0.elapsed().as_millis();
        return Ok(own);
    }
    if let Some(p) = &opts.pipeline {
        let mut report = full_pipeline(ws, &repo, &versions, p, false)?;
        report.ms = t0.elapsed().as_millis();
        return Ok(report);
    }
    let ids: Vec<String> = versions.iter().map(|(id, _)| id.to_string()).collect();
    let fail = |report: &mut BuildReport, id: &ComponentId, why: String| {
        if !report.failed.iter().any(|(f, _)| f == id) {
            report.failed.push((id.clone(), why));
        }
    };
    // each task's output to the build's log, and shown as it's printed when the build shows everything (CI, --log)
    let _output = crate::build_output::session();
    let (aspect, mut name, mut description): (&str, &str, &str) = COMPILER;
    // (the env's own compile task, when every version's pipeline names the same one: what the build shows)
    let own: std::collections::BTreeSet<(&str, &str)> = versions.iter().filter_map(|(id, _)| opts.env_compilers.get(id).and_then(|c| c.first()).map(|(n, d)| (n.as_str(), d.as_str()))).collect();
    if own.len() == 1 && versions.iter().all(|(id, _)| opts.env_compilers.get(id).is_some_and(|c| !c.is_empty())) {
        (name, description) = *own.iter().next().expect("one");
    }
    // 1. compile (JS): the workspace's compile, into each package's node_modules dist; then the declarations, for the
    // components their envs compile with TypeScript
    crate::progress::phase(format!("building {} component{} (compile)", ids.len(), if ids.len() == 1 { "" } else { "s" }), 0);
    let shown = crate::build_output::task(&TaskRun::label_of(aspect, name), description);
    let start = now();
    let mut compile_errors: Vec<(ComponentId, String)> = Vec::new();
    if opts.env_compiler {
        compile_errors = env_compile(ws, &ids)?;
    } else {
    let compiled = crate::compile::compile(ws, &ids, false)?;
    for (id, why) in compiled.errors.iter().chain(&compiled.unsupported) {
        compile_errors.push((id.clone(), format!("compile: {why}")));
    }
    crate::progress::phase("building (declarations)", 0);
    let targets = crate::compile::typescript_targets(ws, &ids)?;
    let targets: Vec<_> = targets.into_iter().filter(|(id, ..)| !compile_errors.iter().any(|(f, _)| f == id)).collect();
    if !targets.is_empty() {
        match declarations(ws, &targets) {
            Ok(errors) => compile_errors.extend(errors),
            Err(e) => compile_errors.extend(targets.iter().map(|(id, ..)| (id.clone(), format!("declarations: {e:#}")))),
        }
    }
    }
    for (id, why) in &compile_errors {
        fail(&mut report, id, why.clone());
        // (the diagnostics are reported with the build's failures: in the log, not streamed)
        crate::build_output::log(&format!("{id}: {why}"));
    }
    shown.finish(&format!("{aspect}:{name}"), !compile_errors.is_empty());
    report.tasks.push(TaskRun {
        aspect: aspect.into(),
        name: name.into(),
        description: description.into(),
        env: None,
        start,
        end: now(),
        components: versions.iter().map(|(id, _)| (id.clone(), compile_errors.iter().filter(|(f, _)| f == id).map(|(_, e)| e.clone()).collect())).collect(),
        skipped: None,
        native: true,
        warnings: Vec::new(),
    });
    // 1a. the lint (env-compiler builds, components whose env pipeline lints): the env's own linter in the env host,
    // as `bitx lint` runs it; its errors fail the component, as legacy's LinterTask fails it, warnings don't
    if opts.env_compiler {
        let linted: Vec<(ComponentId, String)> = versions
            .iter()
            .filter_map(|(id, _)| opts.env_tasks.get(id).and_then(|t| t.iter().find(|t| t.starts_with("teambit.defender/linter:"))).map(|t| (id.clone(), t.clone())))
            .collect();
        if !linted.is_empty() {
            crate::progress::phase("building (lint)", 0);
            let start = now();
            let ids: Vec<ComponentId> = linted.iter().map(|(id, _)| id.clone()).collect();
            // one task per linter task name (an env's EslintLint, OxlintLint)
            let mut names: Vec<String> = linted.iter().map(|(_, t)| t.clone()).collect();
            names.sort();
            names.dedup();
            let shown = crate::build_output::task(&task_labels(&names), "linting components");
            let r = crate::defender::run(ws, &crate::defender::Tool::Lint { fix: false, fix_types: None }, &ids)?;
            // the linter's report: a component's warnings shown with the task, its errors with the build's failures
            for res in &r.results {
                let text = res.output.trim_end();
                if text.is_empty() {
                    continue;
                }
                if res.errors > 0 {
                    crate::build_output::log(text);
                } else {
                    crate::build_output::line(text);
                }
            }
            let lint_failed = r.results.iter().any(|c| c.errors > 0 && linted.iter().any(|(id, _)| c.id == id.to_string())) || linted.iter().any(|(id, _)| r.unsupported.iter().any(|(c, _, _)| c == id));
            shown.finish(names.first().map_or("teambit.defender/linter", String::as_str), lint_failed);
            for task in names {
                let mut components = Vec::new();
                for (id, _) in linted.iter().filter(|(_, t)| *t == task) {
                    let errors: Vec<String> = if let Some(res) = r.results.iter().find(|c| c.id == id.to_string()) {
                        if res.errors > 0 { vec![res.output.trim_end().to_string()] } else { Vec::new() }
                    } else if let Some((_, _, why)) = r.unsupported.iter().find(|(c, _, _)| c == id) {
                        vec![format!("the env's linter can't run here: {why}")]
                    } else {
                        Vec::new()
                    };
                    if !errors.is_empty() {
                        fail(&mut report, id, format!("{task}: {}", errors.join("\n")));
                    }
                    components.push((id.clone(), errors));
                }
                let (aspect, name) = task.split_once(':').unwrap_or(("teambit.defender/linter", "EslintLint"));
                report.tasks.push(TaskRun { aspect: aspect.into(), name: name.into(), description: "linting components".into(), env: None, start, end: now(), components, skipped: None, native: true, warnings: Vec::new() });
            }
        }
    }
    // 1a'. the tests (env-compiler builds, components whose env pipeline tests): each component's own tester as
    // `bitx test` runs it (the env's Jest/Vitest/Mocha with its config, no Bit runtime); a failing test fails the
    // component, as legacy's TesterTask does; a component without spec files passes. Each tested component's results
    // are recorded as legacy's TesterTask records them (its aspects data `{ tests }`, its junit artifact)
    let mut tests_recorded: std::collections::HashMap<ComponentId, TestsRecord> = std::collections::HashMap::new();
    if opts.env_compiler {
        let tested: Vec<(ComponentId, String)> = versions
            .iter()
            .filter_map(|(id, _)| opts.env_tasks.get(id).and_then(|t| t.iter().find(|t| t.starts_with("teambit.defender/tester:"))).map(|t| (id.clone(), t.clone())))
            .collect();
        if !tested.is_empty() {
            crate::progress::phase("building (test)", 0);
            let start = now();
            let mut names: Vec<String> = tested.iter().map(|(_, t)| t.clone()).collect();
            names.sort();
            names.dedup();
            let shown = crate::build_output::task(&task_labels(&names), "testing components");
            let streamed = crate::build_output::streaming();
            let ids: Vec<String> = tested.iter().map(|(id, _)| id.to_string()).collect();
            let groups = crate::test_runner::plan(ws, &ids, true)?;
            let mut errors: std::collections::HashMap<ComponentId, Vec<String>> = std::collections::HashMap::new();
            for g in &groups {
                if let crate::test_runner::Runner::Unsupported(why) = &g.runner {
                    for c in &g.components {
                        errors.entry(c.id.clone()).or_default().push(g.cant_run(why));
                    }
                    continue;
                }
                let results_file = std::env::temp_dir().join(format!("bitx-sign-tests-{}.json", uuid::Uuid::new_v4().simple()));
                // Jest as legacy's TesterTask runs it in a build: on the compiled spec files, in the component as its
                // capsule holds it (`.bitx-capsules/<scope_name>@<version>`, outside node_modules so the env's
                // transforms apply) - an ESM spec importing `./x.composition.js` finds it there
                let capsuled = matches!(g.runner, crate::test_runner::Runner::Jest { .. }).then(|| jest_in_capsules(ws, &repo, &versions, g)).transpose()?;
                let g = capsuled.as_ref().map(|(g, _)| g).unwrap_or(g);
                // (the tester's output kept: streamed into the build's view when it shows everything - CI, --log -
                // else shown with a failure; both paths run through `run_captured`. With its results as legacy's
                // tester reports them - a core env's tool aside)
                let (passed, output, legacy) = if matches!(g.runner, crate::test_runner::Runner::CoreEnv(_)) {
                    let (passed, output) = crate::test_runner::run_captured(ws, g, Some(&results_file)).unwrap_or((false, String::new()));
                    (passed, output, None)
                } else {
                    let (passed, legacy, output) = crate::test_runner::run_legacy_json(ws, g, Some(&results_file)).unwrap_or((false, None, String::new()));
                    (passed, output, legacy)
                };
                let files: Vec<crate::test_runner::FileResult> = std::fs::read(&results_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                let _ = std::fs::remove_file(&results_file);
                for c in &g.components {
                    if let Some(task) = tested.iter().find(|(id, _)| *id == c.id).map(|(_, t)| t.clone()) {
                        let version = versions.iter().find(|(id, _)| *id == c.id).map(|(_, hash)| crate::models::ModelComponent::load(&repo, &c.id).ok().flatten().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| hash.clone()));
                        if let Some(r) = tests_record(legacy.as_ref(), g, c, &files, &ws.root, &task, version.as_deref()) {
                            tests_recorded.insert(c.id.clone(), r);
                        }
                    }
                    let root = ws.root.join(&c.root_dir);
                    let mine: Vec<&crate::test_runner::FileResult> = files.iter().filter(|f| Path::new(&f.path).starts_with(&root)).collect();
                    let mut errs: Vec<String> = Vec::new();
                    let sources = capsuled.as_ref().and_then(|(_, m)| m.get(&c.id));
                    for f in &mine {
                        let rel = Path::new(&f.path).strip_prefix(&root).map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| f.path.clone());
                        // (a compiled spec reported as its source file)
                        let rel = sources.and_then(|m| m.get(&rel)).cloned().unwrap_or(rel);
                        if let Some(e) = &f.error {
                            errs.push(format!("{rel}: {}", e.lines().next().unwrap_or(e)));
                        }
                        for t in f.tests.iter().filter(|t| t.status == "failed") {
                            errs.push(format!("{rel}: {} - {}", t.name, t.failure.as_deref().and_then(|x| x.lines().next()).unwrap_or("failed")));
                        }
                    }
                    // a runner without per-file results: its exit code speaks for the whole group, its output says why;
                    // so does a run that failed before it reported any file (its files' errors are bitx's, the run's
                    // message at best - none for a Vitest crash, a signal, an out-of-memory kill): the output's tail too
                    let unreported = !mine.is_empty() && mine.iter().all(|f| f.unreported);
                    if !passed && ((errs.is_empty() && mine.is_empty()) || unreported) {
                        if errs.is_empty() {
                            errs.push(format!("{}: tests failed", g.label));
                        }
                        // (its output already shown, streamed above: not again with the failure)
                        if !streamed {
                            errs.extend(output_tail(&output));
                        }
                    }
                    if !errs.is_empty() {
                        errors.insert(c.id.clone(), errs);
                    }
                }
            }
            shown.finish(names.first().map_or(TESTER, String::as_str), !errors.is_empty());
            for task in names {
                let mut components = Vec::new();
                for (id, _) in tested.iter().filter(|(_, t)| *t == task) {
                    let errs = errors.remove(id).unwrap_or_default();
                    if !errs.is_empty() {
                        fail(&mut report, id, format!("{task}: {}", errs.join("\n")));
                    }
                    components.push((id.clone(), errs));
                }
                let (aspect, name) = task.split_once(':').unwrap_or(("teambit.defender/tester", "JestTest"));
                report.tasks.push(TaskRun { aspect: aspect.into(), name: name.into(), description: "testing components".into(), env: None, start, end: now(), components, skipped: None, native: true, warnings: Vec::new() });
            }
        }
    }
    // 1b. the schema (env-compiler builds: what legacy's ExtractSchema records), bitx's native extractor on each
    // component's own files - a schema that can't be extracted is a warning, as legacy's task reports it
    let mut schemas: std::collections::HashMap<ComponentId, Vec<u8>> = std::collections::HashMap::new();
    // (and bitx's API model beside it: its native reader on the component's files, as `bitx api` reads them)
    let mut apis: std::collections::HashMap<ComponentId, Vec<u8>> = std::collections::HashMap::new();
    if opts.env_compiler {
        crate::progress::phase("building (schema)", 0);
        let (aspect, name) = crate::build_pipeline::SCHEMA_TASK;
        let description = "extract api schema for a set of components";
        let shown = crate::build_output::task(&TaskRun::label_of(aspect, name), description);
        let start = now();
        let repo_ref = &repo;
        let bitmap = ws.bitmap()?;
        let mut results = Vec::new();
        let mut formatters: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
        let mut schema_warnings = Vec::new();
        for (id, hash) in &versions {
            let warning = (|| -> Result<Vec<u8>> {
                let v = Version::load(repo_ref, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
                let entry = bitmap.entries.iter().find(|e| e.id() == *id).ok_or_else(|| anyhow!("{id} isn't checked out"))?;
                let main = v.main_file().unwrap_or("index.ts").to_string();
                let model = crate::models::ModelComponent::load(repo_ref, id)?;
                let version = model.as_ref().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| hash.clone());
                // legacy's extractor, in the component as its capsule holds it (`.bitx-capsules/<scope_name>@<version>`:
                // its files and dist - the paths the schema records are then legacy's but for the machine's prefix)
                let linked = ws.root.join("node_modules").join(crate::install::recorded_package_name(&v).unwrap_or_else(|| crate::deps::detect::component_package_name(id)));
                let dir = ws.root.join(".bitx-capsules").join(format!("{}@{hash}", id.to_string().replace(['/', '\\'], "_")));
                let _ = std::fs::remove_dir_all(&dir);
                crate::preview_build::copy_deref(&linked, &dir)?;
                // the component's own files in the Version's order (legacy's component.filesystem.files: the extractor
                // indexes identifiers file by file, so the order shows in the schema) - read before the capsule's
                // tsconfig and types are written beside them
                let on_disk = component_sources(ws, entry.root_dir())?;
                let mut files: Vec<String> = v.files().into_iter().map(|f| f.relative_path).filter(|f| on_disk.contains(f)).collect();
                files.extend(on_disk.into_iter().filter(|f| !files.contains(f)).collect::<Vec<_>>());
                capsule_tsconfig(ws, id, &dir)?;
                let deps = schema_deps(&v);
                let formatter = snippet_formatter(ws, &v, &mut formatters);
                Ok(crate::ui::artifacts::extract_component_schema(&ws.root, &dir, &main, &files, &json!({ "scope": id.scope, "name": id.name, "version": version }), &deps, &formatter)?.into_bytes())
            })();
            match warning {
                Ok(bytes) => {
                    schemas.insert(id.clone(), bytes);
                }
                Err(e) => {
                    // (a warning in legacy's report, not an error: the component's build doesn't fail)
                    // (shown with the task when the build shows everything, else on --log's console only)
                    if crate::build_output::streaming() {
                        crate::progress::log_file(&format!("schema of {id}: {e:#}"));
                    } else {
                        crate::progress::log(&format!("schema of {id}: {e:#}"));
                    }
                    crate::build_output::line(&format!("schema of {id}: {e:#}"));
                    schema_warnings.push((id.clone(), vec![format!("{e:#}")]));
                }
            }
            results.push((id.clone(), Vec::new()));
        }
        shown.finish(&format!("{aspect}:{name}"), false);
        report.tasks.push(TaskRun { aspect: aspect.into(), name: name.into(), description: description.into(), env: None, start, end: now(), components: results, skipped: None, native: true, warnings: schema_warnings });
        // bitx's API model (ExtractApi): its reader on each component's own files - one failing, a panic included,
        // is a warning on its task, never a failed sign
        let (_, api_task, _) = crate::api_schema::API_ARTIFACT;
        let shown = crate::build_output::task(&TaskRun::label_of(aspect, api_task), crate::api_schema::API_TASK_DESCRIPTION);
        let start = now();
        let mut api_results = Vec::new();
        let mut api_warnings = Vec::new();
        for (id, hash) in &versions {
            let read = (|| -> Result<(Vec<u8>, Vec<String>)> {
                let v = Version::load(repo_ref, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
                let entry = bitmap.entries.iter().find(|e| e.id() == *id).ok_or_else(|| anyhow!("{id} isn't checked out"))?;
                let main = v.main_file().unwrap_or("index.ts").to_string();
                let root = ws.root.join(entry.root_dir());
                let api = crate::diag::caught(|| {
                    crate::diag::fault("api-panic");
                    crate::api::package_api(&id.to_string(), &root, &main)
                })
                .map_err(|p| anyhow!("its API reader failed: {}", crate::diag::panic_message(&*p)))?;
                let language = if [".ts", ".tsx", ".mts", ".cts"].iter().any(|e| main.ends_with(e)) { "typescript" } else { "javascript" };
                Ok(crate::api_schema::model_artifact(language, &api.main_file, &api.items, &api.problems, crate::api_schema::size_cap()))
            })();
            match read {
                Ok((bytes, warnings)) => {
                    apis.insert(id.clone(), bytes);
                    if !warnings.is_empty() {
                        api_warnings.push((id.clone(), warnings));
                    }
                }
                Err(e) => api_warnings.push((id.clone(), vec![format!("{e:#}")])),
            }
            for w in api_warnings.iter().filter(|(i, _)| i == id).flat_map(|(_, w)| w) {
                // (as the schema's warnings: with the task when the build shows everything, else on --log's console)
                if crate::build_output::streaming() {
                    crate::progress::log_file(&format!("api of {id}: {w}"));
                } else {
                    crate::progress::log(&format!("api of {id}: {w}"));
                }
                crate::build_output::line(&format!("api of {id}: {w}"));
            }
            api_results.push((id.clone(), Vec::new()));
        }
        shown.finish(&format!("{aspect}:{api_task}"), false);
        report.tasks.push(TaskRun { aspect: aspect.into(), name: api_task.into(), description: crate::api_schema::API_TASK_DESCRIPTION.into(), env: None, start, end: now(), components: api_results, skipped: None, native: true, warnings: api_warnings });
    }
    // 1c. the preview (env-compiler builds: legacy's GeneratePreview), the env's own bundler from its package
    let mut previews: std::collections::HashMap<ComponentId, Vec<(String, Vec<u8>)>> = std::collections::HashMap::new();
    if opts.env_compiler {
        crate::progress::phase("building (preview)", 0);
        // (no result line when no env's preview is built natively: the task isn't this build's)
        let shown = crate::build_output::task(&TaskRun::label_of("teambit.preview/preview", "GeneratePreview"), "Bundling components for preview");
        let start = now();
        let built = crate::preview_build::build(ws, &repo, &versions)?;
        let mut results = Vec::new();
        for (id, _) in &versions {
            match built.get(id) {
                Some(Ok(files)) => {
                    previews.insert(id.clone(), files.clone());
                    results.push((id.clone(), Vec::new()));
                }
                Some(Err(e)) => {
                    fail(&mut report, id, format!("preview: {e}"));
                    results.push((id.clone(), vec![e.clone()]));
                }
                None => results.push((id.clone(), Vec::new())),
            }
        }
        // (only the components it built or failed: an env whose preview isn't native has no result)
        let results: Vec<(ComponentId, Vec<String>)> = results.into_iter().filter(|(id, _)| built.contains_key(id)).collect();
        if !results.is_empty() {
            shown.finish("teambit.preview/preview:GeneratePreview", results.iter().any(|(_, e)| !e.is_empty()));
            report.tasks.push(TaskRun { aspect: "teambit.preview/preview".into(), name: "GeneratePreview".into(), description: "Bundling components for preview".into(), env: None, start, end: now(), components: results, skipped: None, native: true, warnings: Vec::new() });
        }
    }
    // 2. pack and store
    crate::progress::phase("building (pack)", 0);
    let (aspect, task, _) = PACK_ARTIFACT;
    let shown = crate::build_output::task(&TaskRun::label_of(aspect, task), PACK_DESCRIPTION);
    let mut pack = TaskRun { aspect: aspect.into(), name: task.into(), description: PACK_DESCRIPTION.into(), env: None, start: now(), end: 0, components: Vec::new(), skipped: None, native: true, warnings: Vec::new() };
    for (id, hash) in &versions {
        if report.failed.iter().any(|(f, _)| f == id) {
            // a failed build is recorded too in an env-compiler build (sign), as legacy records it: the pipeline report
            // with its errors and the artifacts of the tasks that ran - no package
            if opts.env_compiler {
                if let Err(e) = pack_and_store(ws, &repo, id, hash, &report.tasks, schemas.get(id).map(Vec::as_slice), apis.get(id).map(Vec::as_slice), previews.get(id).map(Vec::as_slice), tests_recorded.get(id), true, false, opts.env_compilers.get(id).map(Vec::as_slice)) {
                    crate::progress::log(&format!("recording the failed build of {id}: {e:#}"));
                }
            }
            continue;
        }
        match pack_and_store(ws, &repo, id, hash, &report.tasks, schemas.get(id).map(Vec::as_slice), apis.get(id).map(Vec::as_slice), previews.get(id).map(Vec::as_slice), tests_recorded.get(id), opts.env_compiler, true, opts.env_compilers.get(id).map(Vec::as_slice)) {
            Ok(pkg) => {
                report.built.push((id.clone(), pkg));
                pack.components.push((id.clone(), Vec::new()));
            }
            Err(e) => {
                fail(&mut report, id, format!("pack: {e:#}"));
                crate::build_output::log(&format!("{id}: pack: {e:#}"));
                pack.components.push((id.clone(), vec![format!("{e:#}")]));
            }
        }
    }
    pack.end = now();
    shown.finish(&pack.id(), pack.failed().next().is_some());
    report.tasks.push(pack);
    report.ms = t0.elapsed().as_millis();
    Ok(report)
}

/// Legacy's whole pipeline on the versions a sign builds through Bit's runtime (their pipelines have tasks bitx doesn't
/// run natively): the build `tag --build` / `ci merge --build` run, and a failed version's build recorded too, as
/// legacy's sign records it (`throwOnError: false`: the pipeline report with its errors, the artifacts of the tasks
/// that ran). The sign decides the versions' `buildStatus` for the whole run.
pub fn sign_pipeline(ws: &Workspace, versions: &[(ComponentId, String)], opts: &crate::build_pipeline::PipelineOptions) -> Result<BuildReport> {
    let t0 = Instant::now();
    let repo = Repository::open(&ws.scope_path)?;
    let mut report = full_pipeline(ws, &repo, versions, opts, true)?;
    report.ms = t0.elapsed().as_millis();
    Ok(report)
}

/// Legacy's whole pipeline on the new versions (`build_pipeline`): their capsules from the versions' own files, the
/// pipelines run, then each version that built gets its builder data. A failed task fails its components (`--loose`
/// leaves the tester's and linter's out); a build pipeline that failed stops the snap/tag pipeline, so nothing built.
/// `record_failed` (a sign's): a failed version's build is stored as well, its `buildStatus` failed.
fn full_pipeline(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String)], opts: &crate::build_pipeline::PipelineOptions, record_failed: bool) -> Result<BuildReport> {
    let mut report = BuildReport::default();
    // (`--reuse-capsules`: the capsules root as the last build left it, its files as they are now)
    let (build_root, capsules, compile_only) = if crate::build_pipeline::reusing() {
        let ids: Vec<ComponentId> = versions.iter().map(|(id, _)| id.clone()).collect();
        crate::build_pipeline::reuse_root(ws, &ids)?
    } else {
        let build_root = crate::build_pipeline::prepare_root(ws)?;
        let capsules = version_capsules(ws, repo, versions, &build_root.dir)?;
        let compile_only = crate::build_pipeline::link_root_node_modules(ws, &build_root.dir, &capsules)?;
        crate::build_pipeline::record_build(&build_root.dir, &capsules, &compile_only)?;
        (build_root, capsules, compile_only)
    };
    let root = build_root.dir.clone();
    crate::progress::phase(format!("running the build pipeline on {} component{}", capsules.len(), if capsules.len() == 1 { "" } else { "s" }), 0);
    let run = crate::build_pipeline::run(ws, &capsules, &compile_only, &root, opts)?;
    report.tasks = run.tasks;
    for t in &report.tasks {
        for (id, errs) in t.failed() {
            let why = format!("{}: {}", t.id(), errs.join("\n"));
            // (a dependency outside the build whose compile failed: the build's failure, not a version of its own)
            if !versions.iter().any(|(v, _)| v == id) {
                if !report.dependencies_failed.iter().any(|(f, _)| f == id) {
                    report.dependencies_failed.push((id.clone(), why));
                }
                continue;
            }
            if opts.loose && t.is_loose_task() {
                report.warnings.push((id.clone(), why));
            } else if !report.failed.iter().any(|(f, _)| f == id) {
                report.failed.push((id.clone(), why));
            }
        }
    }
    // a dependency's failed compile fails the build pipeline, as legacy's: none of the versions built
    if let Some((dep, _)) = report.dependencies_failed.first() {
        for (id, _) in versions {
            if !report.failed.iter().any(|(f, _)| f == id) {
                report.failed.push((id.clone(), format!("the build pipeline failed: the compile of {dep}, a dependency outside the build, failed")));
            }
        }
    }
    // legacy's tag fails as a whole: the snap/tag pipeline (the package) runs only after a build pipeline that passed
    if let Some(deploy) = opts.deploy.filter(|_| !run.deployed) {
        let pipeline = if deploy == crate::build_pipeline::Deploy::Snap { "snap" } else { "tag" };
        for (id, _) in versions {
            if !report.failed.iter().any(|(f, _)| f == id) {
                report.failed.push((id.clone(), format!("the {pipeline} pipeline didn't run: the build pipeline failed")));
            }
        }
    }
    for (id, hash) in versions {
        if report.failed.iter().any(|(f, _)| f == id) {
            if let Some(b) = run.components.get(id).filter(|_| record_failed) {
                if let Err(e) = store_pipeline_build(repo, id, hash, b, false) {
                    crate::progress::log(&format!("recording the failed build of {id}: {e:#}"));
                }
            }
            continue;
        }
        let Some(b) = run.components.get(id) else {
            report.failed.push((id.clone(), "the build pipeline reported nothing for it".into()));
            continue;
        };
        match store_pipeline_build(repo, id, hash, b, true) {
            Ok(pkg) => report.built.push((id.clone(), pkg)),
            Err(e) => report.failed.push((id.clone(), format!("storing its build: {e:#}"))),
        }
    }
    Ok(report)
}

/// The capsules of new versions: each version's files (from the scope, as legacy's isolator writes a component at
/// a version) and the package.json it publishes.
fn version_capsules(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String)], root: &Path) -> Result<Vec<crate::build_pipeline::Capsule>> {
    let ids: Vec<ComponentId> = versions.iter().map(|(id, _)| id.clone()).collect();
    let names = crate::build_pipeline::capsule_dir_names(&ids);
    let mut capsules = Vec::new();
    for (id, hash) in versions {
        let v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
        let model = crate::models::ModelComponent::load(repo, id)?;
        let version = model.as_ref().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| format!("0.0.0-{hash}"));
        let name = crate::install::recorded_package_name(&v).unwrap_or_else(|| crate::deps::detect::component_package_name(id));
        let dir = root.join(&names[id]);
        std::fs::create_dir_all(&dir)?;
        for f in v.files() {
            if f.relative_path == "package.json" {
                continue;
            }
            let obj = repo.load(&f.hash)?.ok_or_else(|| anyhow!("file {} ({}) isn't in the local scope", f.relative_path, f.hash))?;
            let p = dir.join(&f.relative_path);
            std::fs::create_dir_all(p.parent().unwrap_or(&dir))?;
            std::fs::write(&p, obj.body)?;
        }
        let pj = package_json(id, &name, &version, &v, &ws.root)?;
        std::fs::write(dir.join("package.json"), format!("{}\n", crate::json::stringify_indent(&pj, 2)?))?;
        capsules.push(crate::build_pipeline::Capsule { id: id.clone(), dir, package: name });
    }
    Ok(capsules)
}

/// Stores what the pipeline recorded for a version as legacy's tag does: the artifacts' files as objects, and the
/// builder data replaced by the build's (pipeline report, artifacts, aspectsData - the pkg task's `pkgJson` among
/// them - Bit's version); built (`built`, else failed: the failed build a sign records). Returns the package's
/// `name@version`.
fn store_pipeline_build(repo: &Repository, id: &ComponentId, hash: &str, b: &crate::build_pipeline::ComponentBuild, built: bool) -> Result<String> {
    let mut v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
    let mut artifacts = Vec::new();
    // artifact files are stored as legacy's toSourceAsLinuxEOL stores them: text with LF line endings, binaries as is
    for a in &b.artifacts {
        let mut files = Vec::new();
        for rel in &a.files {
            let bytes = std::fs::read(a.root.join(rel)).with_context(|| format!("reading the artifact file {rel}"))?;
            let obj = RawObject::source(crate::workspace::files::normalize_eol(bytes));
            files.push(json!({ "relativePath": rel, "file": obj.hash }));
            repo.write(&obj)?;
        }
        let mut object = a.object.clone();
        object["files"] = Value::Array(files);
        artifacts.push(object);
    }
    let mut data = json!({ "pipeline": b.pipeline, "artifacts": artifacts, "aspectsData": b.aspects_data });
    if let Some(bv) = &b.bit_version {
        data["bitVersion"] = json!(bv);
    }
    let pkg_json = b.aspects_data.iter().find(|d| d["aspectId"] == PKG).map(|d| d["data"]["pkgJson"].clone()).filter(Value::is_object);
    if !v.value["extensions"].is_array() {
        v.value["extensions"] = json!([]);
    }
    // only the builder's data changes (legacy's _updateComponentsByTagResult): the package.json stays in the pkg
    // task's aspectsData, not the pkg aspect's own data
    let exts = v.value["extensions"].as_array_mut().expect("extensions");
    if !exts.iter().any(|e| ext_id(e).as_deref() == Some(BUILDER)) {
        exts.push(json!({ "name": BUILDER, "config": {}, "data": {} }));
    }
    for e in exts.iter_mut().filter(|e| ext_id(e).as_deref() == Some(BUILDER)) {
        e["data"] = data.clone();
    }
    v.value["buildStatus"] = json!(if built { "succeed" } else { "failed" });
    repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v.value)?.compress()?)?;
    let name = pkg_json.as_ref().and_then(|p| p["name"].as_str().map(String::from)).or_else(|| crate::install::recorded_package_name(&v)).unwrap_or_else(|| crate::deps::detect::component_package_name(id));
    let version = pkg_json.as_ref().and_then(|p| p["version"].as_str().map(String::from)).unwrap_or_else(|| format!("0.0.0-{hash}"));
    Ok(format!("{name}@{version}"))
}

/// Compiles with each env's own compiler (`BuildOptions::env_compiler`): TypeScript components through the env's
/// `typescript` with its options - JS, declarations and maps as the env asks, type errors failing the component, as
/// legacy's TypescriptCompiler. Another compiler fails its components: never bitx's native compile in its place.
fn env_compile(ws: &Workspace, ids: &[String]) -> Result<Vec<(ComponentId, String)>> {
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!("Node.js is needed to compile with the env's TypeScript (none found on PATH)"))?;
    let nm = ws.root.join("node_modules");
    let mut failed = Vec::new();
    // one run per env (its TypeScript version)
    let mut by_env: std::collections::BTreeMap<(Option<PathBuf>, Option<(PathBuf, bool)>), Vec<Value>> = std::collections::BTreeMap::new();
    for c in crate::compile::env_compilers(ws, ids)? {
        if let Some(label) = &c.other {
            failed.push((c.id.clone(), format!("compile: its env's compiler ({label}) isn't run by this build yet")));
            continue;
        }
        let Some(options) = &c.typescript else { continue };
        if !crate::compile::is_component_link_dir(&nm, &c.package) {
            failed.push((c.id.clone(), format!("compile: node_modules/{} isn't this component's linked package ({BIT} link {})", c.package, c.id)));
            continue;
        }
        let src = ws.root.join(&c.root_dir);
        let sources = component_sources(ws, &c.root_dir)?;
        // the capsule as legacy's compiler sees it: its tsconfig and the global types (style, asset declarations) in
        // types/, part of the program (legacy's tsconfig includes "**/*") - not the component's files
        capsule_tsconfig(ws, &c.id, &src)?;
        let global_types: Vec<String> = std::fs::read_dir(src.join("types"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with(".d.ts") && !sources.iter().any(|s| src.join(s) == *p))
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        // what the compiler doesn't compile goes to dist as it is (legacy's TypescriptCompiler: shouldCopyNonSupportedFiles,
        // isFileSupported - .ts/.tsx but not .d.ts, .js/.jsx only when it compiles JS)
        let dist = nm.join(&c.package).join("dist");
        for rel in sources.iter().filter(|f| !ts_compiles(f, options) && !f.split('/').any(|p| p == "node_modules")) {
            let to = dist.join(rel);
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::copy(src.join(rel), &to).with_context(|| format!("copying {rel} to dist"))?;
        }
        let mut files: Vec<String> = sources.into_iter().filter(|f| is_ts_input(f, options)).map(|f| src.join(f).to_string_lossy().to_string()).collect();
        if files.is_empty() {
            continue;
        }
        files.extend(global_types);
        by_env.entry((c.env_dir.clone(), c.ts.clone())).or_default().push(json!({ "id": c.id.to_string(), "rootDir": src, "outDir": nm.join(&c.package).join("dist"), "files": files, "options": options }));
    }
    let script = std::env::temp_dir().join(format!("bitx-env-compile-{}.js", std::process::id()));
    std::fs::write(&script, TYPES_SCRIPT)?;
    for ((env_dir, ts), jobs) in by_env {
        // the env's TypeScript first (legacy compiles with the one the env gives its compiler), then the workspace's,
        // then the one Bit's TypeScript aspect ships
        // Bit's core react/node envs (their env dir is @teambit/react) hand the compiler the TypeScript @teambit/react
        // requires: 5.9 where the compiler package's own resolves 6.0, which rejects their moduleResolution
        let env_typescript = env_dir.as_ref().is_some_and(|d| package_name_of(d).as_deref() == Some("@teambit/react"));
        let mut dirs: Vec<PathBuf> = env_dir.into_iter().collect();
        dirs.push(ws.root.clone());
        dirs.extend(crate::ui::runtime::installed_bit_core().and_then(|nm| nm.parent().map(Path::to_path_buf)));
        // (the TypeScript the env's compiler takes, as compile picks it: the env's own, else the compiler package's)
        let (ts_dir, ts_own) = ts.unzip();
        let out = run_node(&node, &script, &ws.root, &json!({ "dirs": dirs, "jobs": jobs, "emit": "all", "envTypescript": env_typescript, "tsDir": ts_dir, "tsOwn": ts_own }));
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                let _ = std::fs::remove_file(&script);
                return Err(e);
            }
        };
        for r in out["results"].as_array().into_iter().flatten() {
            let errors: Vec<&str> = r["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if !errors.is_empty() {
                let (id, _) = ComponentId::parse(r["id"].as_str().unwrap_or_default());
                failed.push((id, format!("compile: {}", errors.join("\n"))));
            }
        }
    }
    let _ = std::fs::remove_file(&script);
    Ok(failed)
}

/// Emits `.d.ts` files into each target's package dist with the env's TypeScript options. Returns the components
/// whose declarations failed.
fn declarations(ws: &Workspace, targets: &[(ComponentId, String, String, Value, Option<(PathBuf, bool)>)]) -> Result<Vec<(ComponentId, String)>> {
    let node = crate::env_host::node_binary().ok_or_else(|| anyhow!("Node.js is needed to emit declarations with TypeScript (none found on PATH)"))?;
    // the workspace's TypeScript, else the one Bit's TypeScript aspect uses (Bit's runtime in ~/.bitx, when it's
    // there: the build installs nothing)
    let mut dirs = vec![ws.root.clone()];
    dirs.extend(crate::ui::runtime::installed_bit_core().and_then(|nm| nm.parent().map(Path::to_path_buf)));
    let nm = ws.root.join("node_modules");
    // one run per TypeScript (each env's compiler's, as legacy emits with it)
    let mut by_ts: std::collections::BTreeMap<Option<(PathBuf, bool)>, Vec<Value>> = std::collections::BTreeMap::new();
    let mut failed = Vec::new();
    for (id, root_dir, pkg, options, ts) in targets {
        // TypeScript writes files in place: into the component's own linked package only, never an installed one's
        if !crate::compile::is_component_link_dir(&nm, pkg) {
            failed.push((id.clone(), format!("declarations: node_modules/{pkg} isn't this component's linked package ({BIT} link {id})")));
            continue;
        }
        let src = ws.root.join(root_dir);
        let files: Vec<String> = component_sources(ws, root_dir)?
            .into_iter()
            .filter(|f| is_ts_input(f, options))
            .map(|f| src.join(f).to_string_lossy().to_string())
            .collect();
        if files.is_empty() {
            continue;
        }
        by_ts.entry(ts.clone()).or_default().push(json!({ "id": id.to_string(), "rootDir": src, "outDir": nm.join(pkg).join("dist"), "files": files, "options": options }));
    }
    if by_ts.is_empty() {
        return Ok(failed);
    }
    let script = std::env::temp_dir().join(format!("bitx-local-build-types-{}.js", std::process::id()));
    std::fs::write(&script, TYPES_SCRIPT)?;
    for (ts, jobs) in by_ts {
        let (ts_dir, ts_own) = ts.unzip();
        let out = match run_node(&node, &script, &ws.root, &json!({ "dirs": dirs, "jobs": jobs, "tsDir": ts_dir, "tsOwn": ts_own })) {
            Ok(o) => o,
            Err(e) => {
                let _ = std::fs::remove_file(&script);
                return Err(e);
            }
        };
        for r in out["results"].as_array().into_iter().flatten() {
            let errors: Vec<&str> = r["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if errors.is_empty() {
                continue;
            }
            let Some((id, ..)) = targets.iter().find(|(id, ..)| r["id"] == id.to_string()) else { continue };
            failed.push((id.clone(), format!("declarations: {}", errors.join("\n"))));
        }
    }
    let _ = std::fs::remove_file(&script);
    Ok(failed)
}

/// The TypeScript script on `input`: its results (stdout, JSON); what it prints on stderr (a warning of TypeScript's,
/// of Node's) is the compile task's output (`build_output`).
fn run_node(node: &Path, script: &Path, cwd: &Path, input: &Value) -> Result<Value> {
    let mut cmd = crate::env_host::node_command(node);
    cmd.arg(script).current_dir(cwd);
    let out = crate::build_output::output_with(&mut cmd, "tsc", Some(serde_json::to_string(input)?.as_bytes()), |_| false).context("starting node")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        // node prints the throwing source line first: the message is the `Error: …` line
        let msg = err.lines().map(str::trim).find(|l| l.starts_with("Error")).or_else(|| err.lines().map(str::trim).rfind(|l| !l.is_empty())).unwrap_or("failed");
        return Err(anyhow!("{msg}"));
    }
    serde_json::from_slice(&out.stdout).context("reading TypeScript's results")
}

/// A component's files (relative to its rootDir), as the workspace tracks them.
fn component_sources(ws: &Workspace, root_dir: &str) -> Result<Vec<String>> {
    let bitmap = ws.bitmap()?;
    let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
    let nested: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| d.starts_with(&format!("{root_dir}/"))).collect();
    Ok(crate::workspace::files::component_files(&ignore, root_dir, &nested)?.into_iter().map(|f| f.relative_path).collect())
}

/// The env's snippet formatter legacy's schema hands its extractor (the env's Prettier and options, from the env
/// host), once per env; null when the env has none or can't be loaded.
fn snippet_formatter(ws: &Workspace, v: &Version, cache: &mut std::collections::HashMap<String, Value>) -> Value {
    let env = v.env().unwrap_or_else(|| "teambit.harmony/node".into());
    if let Some(f) = cache.get(&env) {
        return f.clone();
    }
    let f = (|| -> Option<Value> {
        let (env_id, ver) = env.rsplit_once('@').map(|(i, v)| (i.to_string(), v.to_string())).unwrap_or((env.clone(), String::new()));
        let bitmap = ws.bitmap().ok()?;
        let mut job = crate::defender::env_job_base(ws, &ws.root.join("node_modules"), &bitmap, &env_id, &ver).ok()?;
        job["type"] = "snippet-formatter".into();
        let r = crate::env_host::EnvHost::for_workspace(ws).call(job).ok()?;
        r["formatter"].is_object().then(|| r["formatter"].clone())
    })()
    .unwrap_or(Value::Null);
    cache.insert(env, f.clone());
    f
}

/// A Version's component dependencies (runtime, dev, peer) as legacy's dependency resolver gives the schema extractor:
/// `{"id", "packageName"}`.
pub fn schema_deps(v: &Version) -> Vec<Value> {
    // the dependency-resolver's data (what legacy's getDependencies reads): its component entries, every lifecycle
    let dr: Vec<Value> = v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| ext_id(e).as_deref() == Some(DR))
        .flat_map(|e| e["data"]["dependencies"].as_array().cloned().unwrap_or_default())
        .filter(|d| d["__type"] == "component" && d["packageName"].is_string() && d["componentId"].is_object())
        .map(|d| json!({ "id": d["componentId"], "packageName": d["packageName"] }))
        .collect();
    if !dr.is_empty() {
        return dr;
    }
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .flat_map(|k| v.value[*k].as_array().cloned().unwrap_or_default())
        .filter(|d| d["packageName"].is_string())
        .map(|d| json!({ "id": d["id"], "packageName": d["packageName"] }))
        .collect()
}

/// The component's directory made like legacy's capsule for what reads it after the compile (the schema's tsserver):
/// A Jest group as legacy's TesterTask runs it in a build: each component copied as its capsule holds it
/// (`.bitx-capsules/<scope_name>@<version>`: its files and dist) and its spec files' compiled output there run -
/// with, per component, the compiled spec (relative to the copy) → its source spec (relative to the component).
#[allow(clippy::type_complexity)]
fn jest_in_capsules(
    ws: &Workspace,
    repo: &Repository,
    versions: &[(ComponentId, String)],
    g: &crate::test_runner::Group,
) -> Result<(crate::test_runner::Group, std::collections::HashMap<ComponentId, std::collections::HashMap<String, String>>)> {
    let mut components = Vec::new();
    let mut sources = std::collections::HashMap::new();
    for c in &g.components {
        let Some((_, hash)) = versions.iter().find(|(id, _)| *id == c.id) else { continue };
        let v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
        let linked = ws.root.join("node_modules").join(crate::install::recorded_package_name(&v).unwrap_or_else(|| crate::deps::detect::component_package_name(&c.id)));
        let rel_dir = format!(".bitx-capsules/{}@{hash}", c.id.to_string().replace(['/', '\\'], "_"));
        let dir = ws.root.join(&rel_dir);
        let _ = std::fs::remove_dir_all(&dir);
        crate::preview_build::copy_deref(&linked, &dir)?;
        let mut specs = Vec::new();
        let mut map = std::collections::HashMap::new();
        for spec in &c.specs {
            let rel = spec.strip_prefix(&format!("{}/", c.root_dir)).unwrap_or(spec);
            // TypescriptCompiler's output name (`x.spec.tsx` → `dist/x.spec.js`), else the file as it is
            let compiled = Path::new("dist").join(rel).with_extension("js").to_string_lossy().replace('\\', "/");
            let run = if dir.join(&compiled).is_file() { compiled } else { rel.to_string() };
            map.insert(run.clone(), rel.to_string());
            specs.push(format!("{rel_dir}/{run}"));
        }
        sources.insert(c.id.clone(), map);
        components.push(crate::test_runner::TestComponent { id: c.id.clone(), root_dir: rel_dir, specs });
    }
    Ok((crate::test_runner::Group { label: g.label.clone(), runner: g.runner.clone(), components }, sources))
}

/// the `tsconfig.json` legacy's TypescriptCompiler writes into each capsule (the env's tsconfig, `composite` on) and
/// the global types it writes into `types/` (the env's `types`, else its compiler package's `global-types`).
/// Nothing for a component whose env doesn't compile with TypeScript.
pub fn capsule_tsconfig(ws: &Workspace, id: &ComponentId, dir: &Path) -> Result<()> {
    let Some(c) = crate::compile::env_compilers(ws, &[id.to_string()])?.into_iter().find(|c| c.id == *id) else { return Ok(()) };
    let Some(options) = c.typescript else { return Ok(()) };
    let mut compiler_options = options.clone();
    if let Some(o) = compiler_options.as_object_mut() {
        o.insert("composite".into(), json!(true));
    }
    let tsconfig = json!({ "compilerOptions": compiler_options, "include": ["**/*", "**/*.json"], "exclude": ["artifacts", "public", "dist", "node_modules", "package.json", "**/*.cjs"] });
    std::fs::write(dir.join("tsconfig.json"), serde_json::to_string_pretty(&tsconfig)?)?;
    // the env's compiler package's global types (style and asset declarations); for the core envs and the ones built
    // on them (React's compiler: teambit.react/react, node, aspect, env, aspect-based envs) the React env's own
    // (`typescript/style.d.ts`, `asset.d.ts` in @teambit/react, what ReactEnv passes its TypescriptCompiler)
    // (an env's own `types`, handed to its compiler, first: cloud-react's `resolveTypes(__dirname, ['./types'])`)
    let own = c.env_dir.as_ref().and_then(|env| crate::compile::env_compiler_types(env));
    let types = own.unwrap_or_else(|| {
        // (a core env's dir is @teambit/react itself: ReactEnv passes its own typescript/*.d.ts)
        let react_types = |env: &Path| Some(env.join("typescript")).filter(|d| d.join("style.d.ts").exists() && package_name_of(env).as_deref() == Some("@teambit/react"));
        let dir = c
            .env_dir
            .as_ref()
            .and_then(|env| react_types(env).or_else(|| env_compiler_package(env).map(|d| d.join("global-types")).filter(|d| d.is_dir())))
            .or_else(|| crate::ui::runtime::installed_bit_core().map(|nm| nm.join("@teambit/react/typescript")).filter(|d| d.join("style.d.ts").exists()));
        let mut files: Vec<PathBuf> = dir.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path())).filter(|p| p.to_string_lossy().ends_with(".d.ts")).collect();
        files.sort();
        files
    });
    if !types.is_empty() {
        std::fs::create_dir_all(dir.join("types"))?;
        for f in &types {
            if let Some(name) = f.file_name() {
                std::fs::copy(f, dir.join("types").join(name))?;
            }
        }
    }
    Ok(())
}

/// A package directory's `name`.
fn package_name_of(dir: &Path) -> Option<String> {
    let m: Value = serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    m["name"].as_str().map(String::from)
}

/// The TypeScript compiler package an env compiles with: resolved from the env, else from the envs it builds on (its own
/// dependencies, two levels: an env extending another gets its compiler through it).
fn env_compiler_package(env_dir: &Path) -> Option<PathBuf> {
    const PKGS: [&str; 2] = ["@teambit/typescript.typescript-compiler", "@teambit/typescript"];
    let mut level = vec![env_dir.to_path_buf()];
    for _ in 0..3 {
        if let Some(found) = level.iter().find_map(|d| PKGS.iter().find_map(|p| crate::compile::resolve_package(d, p))) {
            return Some(found);
        }
        let mut next = Vec::new();
        for d in &level {
            let manifest: Value = std::fs::read(d.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            for name in manifest["dependencies"].as_object().into_iter().flatten().map(|(k, _)| k).filter(|k| k.starts_with("@teambit/")) {
                if let Some(dep) = crate::compile::resolve_package(d, name) {
                    next.push(dep);
                }
            }
        }
        level = next;
    }
    None
}

/// A file legacy's TypescriptCompiler compiles (isFileSupported): `.ts`/`.tsx` but not `.d.ts`, and `.js`/`.jsx` when
/// the env compiles JS (`allowJs`); anything else it copies to dist.
fn ts_compiles(rel: &str, options: &Value) -> bool {
    let ts = (rel.ends_with(".ts") || rel.ends_with(".tsx")) && !rel.ends_with(".d.ts");
    let js = options["allowJs"] == true && (rel.ends_with(".js") || rel.ends_with(".jsx"));
    ts || js
}

/// Files TypeScript reads for the declarations: TS sources (and their own .d.ts), JS ones too with `allowJs`.
fn is_ts_input(rel: &str, options: &Value) -> bool {
    let ts = [".ts", ".tsx", ".mts", ".cts"].iter().any(|e| rel.ends_with(e));
    let js = options["allowJs"] == true && [".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| rel.ends_with(e));
    (ts || js) && !rel.split('/').any(|p| p == "node_modules")
}

/// legacy's `.npmignore` of a package (the pkg aspect's writeNpmIgnore): the pack's own entries, then the env's
/// `getNpmIgnore()` - the core envs' artifacts dir, and an env component's root `.ts` files. As legacy writes it:
/// appended after a newline.
pub fn npm_ignore(env: Option<&str>) -> String {
    let mut entries = vec!["package-tar/", ".bit-capsule-ready"];
    match env.map(|e| e.split('@').next().unwrap_or(e)) {
        Some("teambit.envs/env") => entries.extend(["/*.ts", "artifacts/*"]),
        Some(e) if crate::env_policy::is_core_env(e) => entries.push("artifacts/*"),
        _ => {}
    }
    format!("\n{}", entries.join("\n"))
}

/// Whether a package file stays out of the tarball under `.npmignore` (npm's own rule: the `.npmignore` itself
/// never ships).
pub(crate) fn npm_ignored(rules: &ignore::gitignore::Gitignore, rel: &str) -> bool {
    rel == ".npmignore" || rules.matched_path_or_any_parents(rel, false).is_ignore()
}

pub(crate) fn npm_ignore_rules(env: Option<&str>) -> ignore::gitignore::Gitignore {
    let mut b = ignore::gitignore::GitignoreBuilder::new("");
    for line in npm_ignore(env).lines().filter(|l| !l.is_empty()) {
        let _ = b.add_line(None, line);
    }
    b.build().unwrap_or_else(|_| ignore::gitignore::Gitignore::empty())
}

/// legacy's RemoveTypesProp, a snap and tag task that runs before the pack (Ripple's published package; `--build` runs
/// legacy's own task, sign and the build without a pipeline this): the package.json's `types` is removed when it and
/// `main` are set (JavaScript-truthy: a declarations-only component keeps it), whatever the component's own
/// `packageJson` config set it to - unless the env has package.json props whose `types` isn't the `{main}.ts`
/// legacy's TypeScript adds for the build (props without `types` too: `undefined !== '{main}.ts'`). An env with no
/// props, or one that couldn't be asked, has it removed.
pub(crate) fn remove_types_prop(pj: &mut Value, env: &crate::env_aspects::EnvPackageTypes) {
    use crate::env_aspects::EnvPackageTypes;
    if let EnvPackageTypes::Props(t) = env {
        if t.as_deref() != Some("{main}.ts") {
            return;
        }
    }
    let truthy = |v: Option<&Value>| match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(_) => true,
    };
    if let Some(o) = pj.as_object_mut() {
        if truthy(o.get("main")) && truthy(o.get("types")) {
            // (shift_remove: the other props keep their order)
            o.shift_remove("types");
        }
    }
}

/// Packs a new Version as its package (its files, the package's dist, the published package.json, without what
/// `.npmignore` leaves out) and stores the tarball and the dist as its builder artifacts, with the pipeline report
/// of the tasks that ran on it. Returns the package's `name@version`.
#[allow(clippy::too_many_arguments)]
fn pack_and_store(ws: &Workspace, repo: &Repository, id: &ComponentId, hash: &str, tasks: &[TaskRun], schema: Option<&[u8]>, api: Option<&[u8]>, preview: Option<&[(String, Vec<u8>)]>, tests: Option<&TestsRecord>, as_capsule: bool, pack_it: bool, env_compile: Option<&[(String, String)]>) -> Result<String> {
    let mut v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
    let model = crate::models::ModelComponent::load(repo, id)?;
    let version = model.as_ref().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| format!("0.0.0-{hash}"));
    let name = crate::install::recorded_package_name(&v).unwrap_or_else(|| crate::deps::detect::component_package_name(id));
    let dist_dir = ws.root.join("node_modules").join(&name).join("dist");
    let dist: Vec<(String, Vec<u8>)> = walk(&dist_dir)?
        .into_iter()
        .map(|f| Ok((f.strip_prefix(&dist_dir)?.to_string_lossy().replace('\\', "/"), std::fs::read(&f)?)))
        .collect::<Result<_>>()?;
    let mut pj = package_json(id, &name, &version, &v, &ws.root)?;
    // (the env's own `types`: what decides whether legacy's RemoveTypesProp runs)
    let env_types = crate::snap::env_of(&v.value).map_or(crate::env_aspects::EnvPackageTypes::Unknown, |env| crate::env_aspects::env_package_types(&ws.root, &env, v.value["mainFile"].as_str().unwrap_or("index.ts")));
    remove_types_prop(&mut pj, &env_types);
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for f in v.files() {
        if f.relative_path == "package.json" {
            continue;
        }
        let obj = repo.load(&f.hash)?.ok_or_else(|| anyhow!("file {} ({}) isn't in the local scope", f.relative_path, f.hash))?;
        entries.push((f.relative_path.clone(), obj.body));
    }
    entries.extend(dist.iter().map(|(rel, b)| (format!("dist/{rel}"), b.clone())));
    if as_capsule {
        // the package legacy packs from its capsule (sign): the global types its compiler wrote into types/, and
        // package.json as its pipeline leaves it - no workspace-only props (`types` is gone already: RemoveTypesProp),
        // written without a trailing newline
        let entry = ws.bitmap()?.entries.iter().find(|e| e.id() == *id).map(|e| e.root_dir().to_string());
        if let Some(root) = entry {
            for e in std::fs::read_dir(ws.root.join(&root).join("types")).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".d.ts") {
                    entries.push((format!("types/{name}"), std::fs::read(e.path())?));
                }
            }
        }
        let mut pj = pj.clone();
        if let Some(o) = pj.as_object_mut() {
            // (shift_remove: the other props keep their order)
            o.shift_remove("exported");
            o.shift_remove("source");
        }
        entries.push(("package.json".into(), crate::json::stringify_indent(&pj, 2)?.into_bytes()));
    } else {
        entries.push(("package.json".into(), format!("{}\n", crate::json::stringify_indent(&pj, 2)?).into_bytes()));
    }
    let rules = npm_ignore_rules(v.env().as_deref());
    entries.retain(|(rel, _)| rel == "package.json" || !npm_ignored(&rules, rel));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    let tar_name = format!("package-tar/{}-{version}.tgz", name.trim_start_matches('@').replace('/', "-"));
    // the objects first, then the Version that references them (a failed build: no package)
    let tar_hash = if pack_it {
        let tar_obj = RawObject::source(crate::workspace::files::normalize_eol(tarball(&entries)?));
        repo.write(&tar_obj)?;
        Some(tar_obj.hash)
    } else {
        None
    };
    // each of the env's compilers' artifact: a declarations-only compiler (a multi-compiler env's TypeScript beside
    // Babel) gets the `.d.ts` files, the other the rest
    // (the env's own compile tasks when its build pipeline was read - a sign's: `TypescriptCompile`, as legacy and
    // Ripple record it for an env building with TypescriptTask)
    let compilers = match env_compile.filter(|c| !c.is_empty()) {
        Some(own) => own.iter().map(|(task, description)| EnvCompiler::named(task, description)).collect(),
        None => env_compilers(ws, v.env().as_deref()),
    };
    let mut artifacts = Vec::new();
    for c in &compilers {
        let mut files = Vec::new();
        for (rel, bytes) in dist.iter().filter(|(rel, _)| compilers.len() == 1 || c.declarations_only() == is_declaration(rel)) {
            let obj = RawObject::source(crate::workspace::files::normalize_eol(bytes.clone()));
            files.push(json!({ "relativePath": format!("dist/{rel}"), "file": obj.hash }));
            repo.write(&obj)?;
        }
        artifacts.push(json!({ "name": c.artifact, "generatedBy": c.generated_by, "storage": "default", "task": { "id": COMPILER.0, "name": c.task }, "files": files }));
    }
    // the tester's junit report (legacy's TesterTask: `artifacts/__bit_junit.xml`, generated by the tester task's aspect)
    if let Some(t) = tests {
        let obj = RawObject::source(t.junit.clone().into_bytes());
        artifacts.push(json!({ "name": "junit", "generatedBy": t.aspect, "storage": "default", "task": { "id": t.aspect, "name": t.task }, "files": [{ "relativePath": JUNIT_ARTIFACT, "file": obj.hash }] }));
        repo.write(&obj)?;
    }
    if let Some(bytes) = schema {
        artifacts.extend(schema_artifacts(repo, bytes.to_vec(), api.map(<[u8]>::to_vec))?);
    }
    if let Some(files) = preview.filter(|f| !f.is_empty()) {
        let mut list = Vec::new();
        for (rel, bytes) in files {
            let obj = RawObject::source(crate::workspace::files::normalize_eol(bytes.clone()));
            list.push(json!({ "relativePath": rel, "file": obj.hash }));
            repo.write(&obj)?;
        }
        artifacts.push(json!({ "name": "preview-component", "generatedBy": "teambit.preview/preview", "storage": "default", "task": { "id": "teambit.preview/preview", "name": "GeneratePreview" }, "files": list }));
    }
    let (aspect, task, artifact) = PACK_ARTIFACT;
    if let Some(tar_hash) = &tar_hash {
        artifacts.push(json!({ "name": artifact, "generatedBy": aspect, "storage": "default", "task": { "id": aspect, "name": task }, "files": [{ "relativePath": tar_name, "file": tar_hash }] }));
    }
    // the report of each task that ran on it (its errors: what `--loose` let through), then the pack, now
    let now = now();
    let mut pipeline: Vec<Value> = tasks
        .iter()
        .filter(|t| t.skipped.is_none())
        .filter_map(|t| t.components.iter().find(|(c, _)| c == id).map(|(_, errors)| (t, errors)))
        .flat_map(|(t, errors)| {
            // the compile step reports as each of the env's compilers' tasks
            let names: Vec<(String, String)> = if t.aspect == COMPILER.0 { compilers.iter().map(|c| (c.task.clone(), c.description())).collect() } else { vec![(t.name.clone(), t.description.clone())] };
            let warnings = t.warnings_of(id);
            names.into_iter().map(move |(name, description)| json!({ "taskId": t.aspect, "taskName": name, "taskDescription": description, "startTime": t.start, "endTime": t.end, "errors": errors, "warnings": warnings }))
        })
        .collect();
    if pack_it {
        pipeline.push(json!({ "taskId": aspect, "taskName": task, "taskDescription": PACK_DESCRIPTION, "startTime": now, "endTime": now, "errors": [], "warnings": [] }));
    }
    // the package.json as the pkg task reports it: in the builder's aspectsData (Ripple's Versions have no pkgJson in
    // the pkg aspect's own data)
    // (the tester's results before it, in the pipeline's order: legacy's TesterTask's `{ tests }`)
    let mut aspects_data: Vec<Value> = tests.map(|t| json!({ "aspectId": t.aspect, "data": { "tests": t.results } })).into_iter().collect();
    if pack_it {
        aspects_data.push(json!({ "aspectId": PACK_ARTIFACT.0, "data": { "pkgJson": pj } }));
    }
    set_build_data(&mut v, artifacts, pipeline, aspects_data);
    repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v.value)?.compress()?)?;
    Ok(format!("{name}@{version}"))
}

/// Each version's dependencies among `versions` (their indices): the components its Version records, and the
/// workspace packages its own package.json names (a package building itself names its dependencies there).
pub(crate) fn version_dependencies(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String)]) -> Vec<Vec<usize>> {
    let bitmap = ws.bitmap().ok();
    let dir_of = |id: &ComponentId| bitmap.as_ref().and_then(|b| b.entries.iter().find(|e| e.id() == *id).map(|e| ws.root.join(e.root_dir())));
    let loaded: Vec<(Option<Version>, Value)> = versions
        .iter()
        .map(|(id, h)| (Version::load(repo, h).ok().flatten(), dir_of(id).and_then(|d| std::fs::read(d.join("package.json")).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)))
        .collect();
    // the names each version is known by: its own package.json's, its recorded package name, its id's package
    let names: Vec<Vec<String>> = versions
        .iter()
        .zip(&loaded)
        .map(|((id, _), (v, pj))| {
            let mut n: Vec<String> = pj["name"].as_str().map(String::from).into_iter().collect();
            n.extend(v.as_ref().and_then(crate::install::recorded_package_name));
            n.push(crate::deps::detect::component_package_name(id));
            n
        })
        .collect();
    loaded
        .iter()
        .enumerate()
        .map(|(i, (v, pj))| {
            let mut deps: Vec<usize> = Vec::new();
            let mut add = |j: Option<usize>| {
                if let Some(j) = j.filter(|j| *j != i && !deps.contains(j)) {
                    deps.push(j);
                }
            };
            if let Some(v) = v {
                let (runtime, dev) = v.component_dependencies();
                for d in runtime.iter().chain(&dev) {
                    let base = match d.rsplit_once('@') {
                        Some((b, _)) if !b.is_empty() => b,
                        _ => d.as_str(),
                    };
                    add(versions.iter().position(|(id, _)| id.to_string() == base));
                }
            }
            for f in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
                for k in pj[f].as_object().into_iter().flat_map(|o| o.keys()) {
                    add(names.iter().position(|n| n.iter().any(|n| n == k)));
                }
            }
            deps
        })
        .collect()
}

/// The builds in waves, in dependency order across the two kinds: packages building themselves (`scripted`, their
/// own scripts) and the rest (their env's pipeline / bitx's compile). Each wave is the largest group of one kind
/// whose dependencies are all built or in the wave - the env-built ones first - so an app building itself after an
/// env-compiled workspace package it depends on finds its output, and the other way around. A version whose
/// dependency in the build failed isn't built (it fails naming it), as a pipeline stops on a failed dependency.
/// The snap/tag pipeline (`opts.pipeline.deploy`: legacy's tagListener, PublishComponents among its tasks) runs once
/// every wave built, never after a wave while a later one may still fail ([`in_dependency_order`]).
fn build_in_dependency_order(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String)], scripted: &[bool], opts: &BuildOptions) -> Result<BuildReport> {
    const ENV: usize = 0;
    let deps = version_dependencies(ws, repo, versions);
    let kinds: Vec<usize> = scripted.iter().map(|s| usize::from(*s)).collect();
    let deploy = opts.pipeline.as_ref().and_then(|p| p.deploy);
    let deploys = deploy.is_some();
    let mut without_deploy = opts.clone();
    if let Some(p) = without_deploy.pipeline.as_mut() {
        p.deploy = None;
    }
    // (each Version as the snap left it: a build whose snap/tag pipeline didn't run puts the ones a wave built back)
    let originals: Vec<(String, Option<Vec<u8>>)> = if deploys { versions.iter().map(|(_, h)| Ok((h.clone(), repo.read_compressed(h)?))).collect::<Result<_>>()? } else { Vec::new() };
    let mut report = in_dependency_order(
        versions,
        &deps,
        &kinds,
        |kind, items, inline| {
            if kind != ENV {
                return Ok((build_own_scripts(ws, repo, items, &wave_dependencies(versions, &deps, items), opts)?, false));
            }
            // (the build's last wave, holding every env-built version, after waves that all built: its pipeline runs
            // the snap/tag pipeline itself, as when nothing builds itself)
            let inline = inline && deploys;
            Ok((build(ws, items, if inline { opts } else { &without_deploy })?, inline))
        },
        // (the env-built versions' build pipeline again, then the snap/tag pipeline: legacy's runs on the build's own
        // results, so it can't follow a build pipeline that ran before the other waves)
        |kind, items| if kind == ENV && deploys { build(ws, items, opts) } else { Ok(BuildReport::default()) },
    )?;
    // legacy's tag fails as a whole: when anything failed, the snap/tag pipeline didn't run (or failed) for the
    // versions the waves built - they aren't built either, as when one pipeline's build fails ([`full_pipeline`]).
    // Their Versions go back to what the snap left (no build data, its buildStatus), so a version kept by
    // `--ignore-build-errors` is still built later (Ripple builds the pending ones), never recorded as built with no package.
    if deploys && !report.failed.is_empty() {
        let pipeline = if deploy == Some(crate::build_pipeline::Deploy::Snap) { "snap" } else { "tag" };
        // (every one: a version the deferred pipeline failed was stored by its wave too)
        for (hash, bytes) in &originals {
            if let Some(bytes) = bytes {
                repo.write_compressed(hash, bytes)?;
            }
        }
        for (id, _) in std::mem::take(&mut report.built) {
            report.failed.push((id, format!("not built: the {pipeline} pipeline didn't run, the build failed")));
        }
    }
    Ok(report)
}

/// `items`' dependencies among themselves (indices into `items`), from `deps` (each of `versions`' dependencies)
pub(crate) fn wave_dependencies(versions: &[(ComponentId, String)], deps: &[Vec<usize>], items: &[(ComponentId, String)]) -> Vec<Vec<usize>> {
    let index = |id: &ComponentId| versions.iter().position(|(v, _)| v == id);
    items
        .iter()
        .map(|(id, _)| {
            index(id).map(|i| deps[i].iter().filter_map(|j| items.iter().position(|(it, _)| *it == versions[*j].0)).collect()).unwrap_or_default()
        })
        .collect()
}

/// [`build_in_dependency_order`]'s scheduling: `deps` (each version's dependencies, by index), `kinds` (each one's
/// kind of build, `0..`: in a wave with others of its kind only, the lower kinds first), `run(kind, batch, inline)`
/// builds one wave and says whether it ran its kind's snap/tag pipeline - which it may only when `inline`: the build's
/// last wave, every wave before it built, and every version of its kind in it. `finish(kind, versions)`: once every
/// wave built - never when a version failed - the snap/tag pipeline of each kind whose wave didn't run it, over all
/// its versions. A wave never publishes while a later wave can still fail the build.
pub(crate) fn in_dependency_order(
    versions: &[(ComponentId, String)],
    deps: &[Vec<usize>],
    kinds: &[usize],
    mut run: impl FnMut(usize, &[(ComponentId, String)], bool) -> Result<(BuildReport, bool)>,
    mut finish: impl FnMut(usize, &[(ComponentId, String)]) -> Result<BuildReport>,
) -> Result<BuildReport> {
    let n = versions.len();
    let k = kinds.iter().copied().max().map_or(0, |m| m + 1);
    let mut done = vec![false; n];
    let mut failed = vec![false; n];
    let mut ran = vec![false; k];
    let mut deployed = vec![false; k];
    let mut report = BuildReport::default();
    while done.iter().any(|d| !d) {
        // what can't build: a dependency in the build failed
        let mut skipped = false;
        for i in 0..n {
            if done[i] {
                continue;
            }
            if let Some(j) = deps[i].iter().copied().find(|j| failed[*j]) {
                report.failed.push((versions[i].0.clone(), format!("not built: its dependency {} failed to build", versions[j].0)));
                done[i] = true;
                failed[i] = true;
                skipped = true;
            }
        }
        if skipped {
            continue;
        }
        let wave = |kind: usize| -> Vec<usize> {
            let mut wave: Vec<usize> = (0..n).filter(|i| !done[*i] && kinds[*i] == kind).collect();
            loop {
                let before = wave.len();
                let keep: Vec<usize> = wave.iter().copied().filter(|i| deps[*i].iter().all(|j| done[*j] || wave.contains(j))).collect();
                wave = keep;
                if wave.len() == before {
                    return wave;
                }
            }
        };
        let (kind, batch) = match (0..k).map(|kind| (kind, wave(kind))).find(|(_, b)| !b.is_empty()) {
            Some(found) => found,
            None => {
                // a cycle across the kinds: the lowest kind left first, then the rest
                let kind = (0..k).find(|kind| (0..n).any(|i| !done[i] && kinds[i] == *kind)).unwrap_or(0);
                (kind, (0..n).filter(|i| !done[*i] && kinds[*i] == kind).collect())
            }
        };
        let remaining = done.iter().filter(|d| !**d).count();
        let inline = batch.len() == remaining && !failed.iter().any(|f| *f) && !ran[kind];
        ran[kind] = true;
        let items: Vec<(ComponentId, String)> = batch.iter().map(|i| versions[*i].clone()).collect();
        let (r, d) = run(kind, &items, inline)?;
        deployed[kind] |= inline && d;
        for i in &batch {
            done[*i] = true;
            failed[*i] = !r.built.iter().any(|(id, _)| *id == versions[*i].0);
        }
        report.built.extend(r.built);
        report.failed.extend(r.failed);
        report.warnings.extend(r.warnings);
        report.dependencies_failed.extend(r.dependencies_failed);
        report.tasks.extend(r.tasks);
    }
    if failed.iter().any(|f| *f) || !report.failed.is_empty() {
        return Ok(report);
    }
    for kind in (0..k).filter(|kind| ran[*kind] && !deployed[*kind]) {
        let items: Vec<(ComponentId, String)> = (0..n).filter(|i| kinds[*i] == kind).map(|i| versions[i].clone()).collect();
        let r = finish(kind, &items)?;
        merge_deploy(&mut report, r);
        // (a snap/tag pipeline that failed: the build failed, the next kind's never runs)
        if !report.failed.is_empty() {
            break;
        }
    }
    Ok(report)
}

/// A deferred snap/tag pipeline's run ([`in_dependency_order`]'s `finish`) into the waves' report: its failures fail
/// their versions, its packages replace theirs, and its tasks the waves didn't run (the snap/tag pipeline's; a build
/// task again only when it failed this time) are added.
fn merge_deploy(report: &mut BuildReport, r: BuildReport) {
    for (id, why) in r.failed {
        report.built.retain(|(b, _)| *b != id);
        if !report.failed.iter().any(|(f, _)| *f == id) {
            report.failed.push((id, why));
        }
    }
    for (id, pkg) in r.built {
        if let Some(b) = report.built.iter_mut().find(|(b, _)| *b == id) {
            b.1 = pkg;
        }
    }
    for (id, why) in r.dependencies_failed {
        if !report.dependencies_failed.iter().any(|(f, _)| *f == id) {
            report.dependencies_failed.push((id, why));
        }
    }
    for t in r.tasks {
        if t.failed().next().is_some() || !report.tasks.iter().any(|x| x.aspect == t.aspect && x.name == t.name) {
            report.tasks.push(t);
        }
    }
}

/// The task a package's own script runs as, in a Version's build data: (aspect, build task, test task)
pub const OWN_SCRIPT_TASK: (&str, &str, &str) = ("bitx.package/script", "build", "test");

/// Packages that build themselves (`package_script::builds_itself`), built as `bitx build` builds them: each one's own
/// `build` script (with its `pre`/`post` steps) in its folder, workspace dependencies first, then its own `test`
/// script when it has one and the build tests (`--skip-tests`: not); then its output - the folders its own
/// package.json points into - packed and stored, under its own package.json's entry points. `deps`: each version's
/// dependencies among `versions` (indices) - the component graph's ([`version_dependencies`]: its recorded component
/// dependencies, which its imports decide, and its package.json's workspace packages).
fn build_own_scripts(ws: &Workspace, repo: &Repository, versions: &[(ComponentId, String)], deps: &[Vec<usize>], opts: &BuildOptions) -> Result<BuildReport> {
    let mut report = BuildReport::default();
    let bitmap = ws.bitmap()?;
    let (dirs, at): (Vec<(ComponentId, String, PathBuf)>, Vec<usize>) = versions
        .iter()
        .enumerate()
        .filter_map(|(i, (id, h))| bitmap.entries.iter().find(|e| e.id() == *id).map(|e| ((id.clone(), h.clone(), ws.root.join(e.root_dir())), i)))
        .unzip();
    let tests = opts.pipeline.as_ref().is_none_or(|p| !p.skip_tests);
    crate::progress::phase(format!("building {} package{} with their own build script", dirs.len(), if dirs.len() == 1 { "" } else { "s" }), 0);
    let paths: Vec<PathBuf> = dirs.iter().map(|(_, _, d)| d.clone()).collect();
    let (aspect, build_name, test_name) = OWN_SCRIPT_TASK;
    let start = now();
    let mut build_task = TaskRun { aspect: aspect.into(), name: build_name.into(), description: "the package's own build script".into(), env: None, start, end: 0, components: Vec::new(), skipped: None, native: true, warnings: Vec::new() };
    let mut test_task = TaskRun { aspect: aspect.into(), name: test_name.into(), description: "the package's own test script".into(), env: None, start, end: 0, components: Vec::new(), skipped: None, native: true, warnings: Vec::new() };
    let root = ws.root.clone();
    type Ran = (Result<crate::package_script::ScriptRun>, Option<Result<crate::package_script::ScriptRun>>);
    let passed = |(built, tested): &Ran| built.as_ref().is_ok_and(|r| r.ok) && (opts.loose() || tested.as_ref().is_none_or(|t| t.as_ref().is_ok_and(|r| r.ok)));
    // (a package whose dependency here failed isn't built: Err(that dependency's folder))
    let ws_deps: Vec<Vec<usize>> = at.iter().map(|i| deps.get(*i).into_iter().flatten().filter_map(|j| at.iter().position(|a| a == j)).collect()).collect();
    let failed_dirs: std::sync::Mutex<std::collections::HashSet<PathBuf>> = std::sync::Mutex::new(std::collections::HashSet::new());
    let run = |dir: &Path| -> std::result::Result<Ran, PathBuf> {
        let i = paths.iter().position(|p| p == dir);
        let failed_dep = i.and_then(|i| ws_deps[i].iter().map(|j| &paths[*j]).find(|d| failed_dirs.lock().unwrap().contains(*d)).cloned());
        if let Some(d) = failed_dep {
            return Err(d);
        }
        let built = crate::package_script::run(&root, dir, "build");
        let ok = built.as_ref().is_ok_and(|r| r.ok);
        let tested = (ok && tests && crate::package_script::script(dir, "test").is_some()).then(|| crate::package_script::run(&root, dir, "test"));
        Ok((built, tested))
    };
    let mut results: std::collections::HashMap<PathBuf, std::result::Result<Ran, PathBuf>> = std::collections::HashMap::new();
    crate::package_script::run_parallel_with(&paths, &ws_deps, crate::package_script::jobs(), run, |dir, r| {
        if !r.as_ref().is_ok_and(passed) {
            failed_dirs.lock().unwrap().insert(dir.to_path_buf());
        }
        results.insert(dir.to_path_buf(), r);
    });
    let why = |r: &Result<crate::package_script::ScriptRun>| -> Option<String> {
        match r {
            Ok(r) if r.ok => None,
            Ok(r) => Some(r.output.trim_end().to_string()),
            Err(e) => Some(format!("{e:#}")),
        }
    };
    for (id, hash, dir) in &dirs {
        let (built, tested) = match results.remove(dir) {
            None => continue,
            Some(Ok(r)) => r,
            Some(Err(dep)) => {
                let dep = dirs.iter().find(|(_, _, d)| *d == dep).map(|(d, _, _)| d.to_string()).unwrap_or_else(|| dep.display().to_string());
                report.failed.push((id.clone(), format!("not built: its dependency {dep} failed to build")));
                continue;
            }
        };
        let build_err = why(&built);
        build_task.components.push((id.clone(), build_err.iter().cloned().collect()));
        if let Some(e) = build_err {
            report.failed.push((id.clone(), format!("build script: {e}")));
            continue;
        }
        if let Some(t) = tested {
            let test_err = why(&t);
            test_task.components.push((id.clone(), test_err.iter().cloned().collect()));
            if let Some(e) = test_err {
                if opts.loose() {
                    report.warnings.push((id.clone(), format!("test script: {e}")));
                } else {
                    report.failed.push((id.clone(), format!("test script: {e}")));
                    continue;
                }
            }
        }
        let _ = hash;
    }
    build_task.end = now();
    test_task.end = now();
    report.tasks.push(build_task);
    if !test_task.components.is_empty() {
        report.tasks.push(test_task);
    }
    // the output packed and stored, as the env pipeline's would be
    crate::progress::phase("building (pack)", 0);
    for (id, hash, dir) in &dirs {
        if report.failed.iter().any(|(f, _)| f == id) {
            continue;
        }
        let own: Value = std::fs::read(dir.join("package.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        match pack_and_store_own(ws, repo, id, hash, &report.tasks, dir, &own) {
            Ok(pkg) => report.built.push((id.clone(), pkg)),
            Err(e) => report.failed.push((id.clone(), format!("pack: {e:#}"))),
        }
    }
    Ok(report)
}

/// [`pack_and_store`] for a package its own build script built: the folders its own package.json points into (its
/// build output, read from its folder) as its artifact and in its package, which resolves by its own entry points
fn pack_and_store_own(ws: &Workspace, repo: &Repository, id: &ComponentId, hash: &str, tasks: &[TaskRun], dir: &Path, own: &Value) -> Result<String> {
    let mut v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
    let model = crate::models::ModelComponent::load(repo, id)?;
    let version = model.as_ref().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| format!("0.0.0-{hash}"));
    let name = crate::install::recorded_package_name(&v).unwrap_or_else(|| crate::deps::detect::component_package_name(id));
    let mut outputs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut tops = crate::install::manifest_output_dirs(own);
    if tops.is_empty() && dir.join("dist").is_dir() {
        // an app names no entry points: its build output is the bundlers' default folder
        tops.push("dist".into());
    }
    for top in tops {
        let base = dir.join(&top);
        if !base.is_dir() {
            continue;
        }
        for f in walk(&base)? {
            outputs.push((format!("{top}/{}", f.strip_prefix(&base)?.to_string_lossy().replace('\\', "/")), std::fs::read(&f)?));
        }
    }
    let mut pj = package_json(id, &name, &version, &v, &ws.root)?;
    crate::install::own_entry_fields(&mut pj, own);
    if let Some(o) = pj.as_object_mut() {
        o.insert("version".into(), json!(version));
        for k in ["exported", "source", "_bit_local"] {
            o.shift_remove(k);
        }
    }
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for f in v.files() {
        if f.relative_path == "package.json" {
            continue;
        }
        let obj = repo.load(&f.hash)?.ok_or_else(|| anyhow!("file {} ({}) isn't in the local scope", f.relative_path, f.hash))?;
        entries.push((f.relative_path.clone(), obj.body));
    }
    entries.extend(outputs.iter().cloned());
    entries.push(("package.json".into(), format!("{}\n", crate::json::stringify_indent(&pj, 2)?).into_bytes()));
    let rules = npm_ignore_rules(v.env().as_deref());
    entries.retain(|(rel, _)| rel == "package.json" || outputs.iter().any(|(o, _)| o == rel) || !npm_ignored(&rules, rel));
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    let tar_name = format!("package-tar/{}-{version}.tgz", name.trim_start_matches('@').replace('/', "-"));
    let tar_obj = RawObject::source(tarball(&entries)?);
    repo.write(&tar_obj)?;
    let (aspect, build_name, _) = OWN_SCRIPT_TASK;
    let mut files = Vec::new();
    for (rel, bytes) in &outputs {
        let obj = RawObject::source(bytes.clone());
        files.push(json!({ "relativePath": rel, "file": obj.hash }));
        repo.write(&obj)?;
    }
    let mut artifacts = vec![json!({ "name": "dist", "generatedBy": aspect, "storage": "default", "task": { "id": aspect, "name": build_name }, "files": files })];
    let (p_aspect, p_task, p_artifact) = PACK_ARTIFACT;
    artifacts.push(json!({ "name": p_artifact, "generatedBy": p_aspect, "storage": "default", "task": { "id": p_aspect, "name": p_task }, "files": [{ "relativePath": tar_name, "file": tar_obj.hash }] }));
    let now = now();
    let mut pipeline: Vec<Value> = tasks
        .iter()
        .filter_map(|t| t.components.iter().find(|(c, _)| c == id).map(|(_, errors)| json!({ "taskId": t.aspect, "taskName": t.name, "taskDescription": t.description, "startTime": t.start, "endTime": t.end, "errors": errors, "warnings": [] })))
        .collect();
    pipeline.push(json!({ "taskId": p_aspect, "taskName": p_task, "taskDescription": PACK_DESCRIPTION, "startTime": now, "endTime": now, "errors": [], "warnings": [] }));
    let aspects_data = vec![json!({ "aspectId": PACK_ARTIFACT.0, "data": { "pkgJson": pj } })];
    set_build_data(&mut v, artifacts, pipeline, aspects_data);
    repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v.value)?.compress()?)?;
    Ok(format!("{name}@{version}"))
}

/// legacy's getJUnitArtifactPath: `<CAPSULE_ARTIFACTS_DIR>/__bit_junit.xml`
const JUNIT_ARTIFACT: &str = "artifacts/__bit_junit.xml";

/// A component's test results as legacy's TesterTask records them: the tester task (`aspect`, `task`), its results
/// (legacy's TestsResult: `{ testFiles, success, start, … }`, the builder's aspects data `{ tests }`) and its junit
/// report.
#[derive(Debug, Clone)]
struct TestsRecord {
    aspect: String,
    task: String,
    results: Value,
    junit: String,
}

/// `c`'s [`TestsRecord`] from its group's run: its results in the tester's legacy report (`{ components: [{ componentId,
/// results }] }`, see `test_runner::run_legacy_json`); none when the tester reported none for it (no spec file ran, a
/// tester without legacy results - a package's script), as legacy's tester task records nothing for it. The junit
/// report's suite is the component's id at its `version`, as legacy names it.
fn tests_record(
    legacy: Option<&Value>,
    g: &crate::test_runner::Group,
    c: &crate::test_runner::TestComponent,
    files: &[crate::test_runner::FileResult],
    ws_root: &Path,
    task: &str,
    version: Option<&str>,
) -> Option<TestsRecord> {
    let id = c.id.to_string();
    // (an env's own tester names it with its version)
    let mine = |x: &&Value| x["componentId"].as_str().is_some_and(|s| s == id || s.strip_prefix(id.as_str()).is_some_and(|v| v.starts_with('@')));
    let results = legacy?["components"].as_array()?.iter().find(mine)?["results"].clone();
    if !results.is_object() {
        return None;
    }
    let (aspect, name) = task.split_once(':').unwrap_or((TESTER, task));
    let one = crate::test_runner::Group { label: g.label.clone(), runner: g.runner.clone(), components: vec![crate::test_runner::TestComponent { id: c.id.clone(), root_dir: c.root_dir.clone(), specs: c.specs.clone() }] };
    let mut junit = crate::test_runner::junit_xml(std::slice::from_ref(&one), files, ws_root);
    if let Some(v) = version {
        junit = junit.replacen(&format!("<testsuite name=\"{id}\""), &format!("<testsuite name=\"{id}@{v}\""), 1);
    }
    Some(TestsRecord { aspect: aspect.to_string(), task: name.to_string(), results, junit })
}

/// One of an env's compilers as its build plans it (legacy's CompilerTask): its task, its artifact, the aspect that
/// generates it.
struct EnvCompiler {
    task: String,
    artifact: String,
    generated_by: String,
    /// the task's own description, when its pipeline gave it (legacy's CompilerTask: the task's, ` for artifact
    /// <name>` added)
    own_description: Option<String>,
}

impl EnvCompiler {
    /// A compile task the env's pipeline names, with its description (`compiling components using Typescript for
    /// artifact dist`): its artifact from it, `dist` otherwise
    fn named(task: &str, description: &str) -> Self {
        let artifact = description.rsplit_once(" for artifact ").map(|(_, a)| a.to_string()).filter(|a| !a.is_empty()).unwrap_or_else(|| "dist".into());
        let generated_by = generated_by(task).to_string();
        EnvCompiler { task: task.into(), artifact, generated_by, own_description: Some(description.to_string()).filter(|d| !d.is_empty()) }
    }

    fn description(&self) -> String {
        self.own_description.clone().unwrap_or_else(|| format!("compile components for artifact {}", self.artifact))
    }

    fn declarations_only(&self) -> bool {
        self.artifact == "declaration"
    }
}

fn is_declaration(rel: &str) -> bool {
    [".d.ts", ".d.ts.map", ".d.mts", ".d.cts"].iter().any(|e| rel.ends_with(e))
}

/// The compile tasks the env plans (its builder data's `plannedTasks`: the core envs', or the warmed env cache's),
/// TypeScript's `dist` when it isn't known.
fn env_compilers(ws: &Workspace, env: Option<&str>) -> Vec<EnvCompiler> {
    let workspace_env = env.is_some_and(|e| ws.bitmap().is_ok_and(|b| b.entries.iter().any(|x| x.id().to_string() == e.split('@').next().unwrap_or(e))));
    let planned = env.and_then(|e| crate::env_aspects::planned_tasks(&ws.root, e, workspace_env)).unwrap_or(Value::Null);
    let compilers: Vec<EnvCompiler> = planned
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["taskId"] == COMPILER.0)
        .filter_map(|t| {
            let task = t["taskName"].as_str()?.to_string();
            let artifact = t["taskDescription"].as_str().and_then(|d| d.strip_prefix("compile components for artifact ")).unwrap_or("dist").to_string();
            let generated_by = generated_by(&task).to_string();
            Some(EnvCompiler { task, artifact, generated_by, own_description: None })
        })
        .collect();
    if compilers.is_empty() {
        return vec![EnvCompiler { task: COMPILER.1.into(), artifact: "dist".into(), generated_by: "teambit.typescript/typescript".into(), own_description: None }];
    }
    compilers
}

/// The aspect generating a compile task's artifact (legacy's `generatedBy`)
fn generated_by(task: &str) -> &'static str {
    match task {
        "BabelCompiler" | "BabelCompile" => "teambit.compilation/babel",
        "MDXCompiler" | "MDXCompile" => "teambit.mdx/mdx",
        _ => "teambit.typescript/typescript",
    }
}

/// Records the build in the Version: its builder artifacts, pipeline report and tasks' aspects data (replacing an
/// earlier build's) and status.
fn set_build_data(v: &mut Version, artifacts: Vec<Value>, pipeline: Vec<Value>, aspects_data: Vec<Value>) {
    // (each recorded once, the last of the build's own entries kept: one junit artifact, one tester aspectsData - two
    // steps recording the same thing never leave two)
    let artifacts = dedup_last(artifacts, |a| format!("{}\0{}\0{}", a["task"]["id"], a["task"]["name"], a["name"]));
    let pipeline = dedup_last(pipeline, |t| format!("{}\0{}", t["taskId"], t["taskName"]));
    let aspects_data = dedup_last(aspects_data, |d| d["aspectId"].to_string());
    if !v.value["extensions"].is_array() {
        v.value["extensions"] = json!([]);
    }
    let exts = v.value["extensions"].as_array_mut().expect("extensions");
    if !exts.iter().any(|e| ext_id(e).as_deref() == Some(BUILDER)) {
        exts.push(json!({ "name": BUILDER, "config": {}, "data": {} }));
    }
    for e in exts.iter_mut() {
        if !e["data"].is_object() {
            e["data"] = json!({});
        }
        if ext_id(e).as_deref() == Some(BUILDER) {
            let tasks: Vec<(String, String)> = artifacts.iter().map(|a| (a["task"]["id"].as_str().unwrap_or_default().to_string(), a["task"]["name"].as_str().unwrap_or_default().to_string())).collect();
            let mut list: Vec<Value> = e["data"]["artifacts"].as_array().cloned().unwrap_or_default();
            list.retain(|a| !tasks.iter().any(|(id, name)| a["task"]["id"] == id.as_str() && a["task"]["name"] == name.as_str()));
            list.extend(artifacts.iter().cloned());
            e["data"]["artifacts"] = Value::Array(list);
            let mut report: Vec<Value> = e["data"]["pipeline"].as_array().cloned().unwrap_or_default();
            report.retain(|t| !pipeline.iter().any(|p| p["taskId"] == t["taskId"] && p["taskName"] == t["taskName"]));
            report.extend(pipeline.iter().cloned());
            e["data"]["pipeline"] = Value::Array(report);
            // the Bit version the build ran as (legacy's builder data records `getBitVersion()`; a Version bitx makes
            // records the runtime version with bitx's as build metadata)
            e["data"]["bitVersion"] = json!(crate::snap::version_bit_version());
            if !aspects_data.is_empty() {
                let mut list: Vec<Value> = e["data"]["aspectsData"].as_array().cloned().unwrap_or_default();
                list.retain(|a| !aspects_data.iter().any(|d| d["aspectId"] == a["aspectId"]));
                list.extend(aspects_data.iter().cloned());
                e["data"]["aspectsData"] = Value::Array(list);
            }
        }
    }
    v.value["buildStatus"] = json!("succeed");
}

/// `list` with one entry per `key`: the last one, where the first was
fn dedup_last(list: Vec<Value>, key: impl Fn(&Value) -> String) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(list.len());
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for item in list {
        let k = key(&item);
        match at.get(&k) {
            Some(&i) => out[i] = item,
            None => {
                at.insert(k, out.len());
                out.push(item);
            }
        }
    }
    out
}

/// Whether `env`'s missing-props warning is the first this process: once per env, not per component.
fn warn_once(env: &str) -> bool {
    static WARNED: std::sync::Mutex<Option<std::collections::HashSet<String>>> = std::sync::Mutex::new(None);
    WARNED.lock().unwrap().get_or_insert_with(Default::default).insert(env.to_string())
}

/// The package.json a Version publishes: the workspace link's props, with the dependency-resolver's dependencies -
/// packages, and component dependencies as their packages at their versions (a recorded range when there is one) -
/// and peers as peers.
pub(crate) fn package_json(id: &ComponentId, name: &str, version: &str, v: &Version, ws_root: &Path) -> Result<Value> {
    // a Version without the env's package.json props whose env can't give them (an env built in this same command,
    // one that failed to load): said, once per env - most envs set none, and refusing broke builds legacy runs; one
    // that does (`type: module`, `exports`) shows up as this build's own failure, under this warning
    if !crate::env_aspects::records_package_json(&v.value) && crate::env_aspects::version_env_package_json(ws_root, &v.value).is_none() {
        let env = crate::snap::env_of(&v.value).unwrap_or_else(|| "its env".into());
        if !crate::env_policy::is_core_env(env.split('@').next().unwrap_or(&env)) && warn_once(&env) {
            eprintln!(" ⚠ {env}'s package.json props couldn't be read (see ~/.bitx/logs/bitx.log): {id} and the other components on it build without them (`type`, `exports`)");
        }
    }
    let mut pj = crate::install::version_package_json(id, name, version, v, Some(ws_root));
    let dr = v.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(DR)).map(|e| e["data"].clone()).unwrap_or(Value::Null);
    let (deps, dev, peers) = dependency_maps(v, &dr);
    if let Some(o) = pj.as_object_mut() {
        o.insert("dependencies".into(), deps);
        o.insert("devDependencies".into(), dev);
        o.insert("peerDependencies".into(), peers);
    }
    Ok(pj)
}

/// (dependencies, devDependencies, peerDependencies) of a Version: the dependency-resolver's list (packages and
/// components by package name), else the Version's own package maps and component dependencies.
pub(crate) fn dependency_maps(v: &Version, dr_data: &Value) -> (Value, Value, Value) {
    let (mut deps, mut dev, mut peers) = (Map::new(), Map::new(), Map::new());
    let as_version = |raw: &str| if crate::hash::is_hash(raw) { format!("0.0.0-{raw}") } else { raw.to_string() };
    match dr_data["dependencies"].as_array() {
        Some(list) => {
            // packages first, then components (each in the list's order), as legacy's package.json has them
            let (components, packages): (Vec<&Value>, Vec<&Value>) = list.iter().partition(|d| d["__type"] == "component");
            for d in packages.into_iter().chain(components) {
                let is_component = d["__type"] == "component";
                let Some(pkg) = (if is_component { d["packageName"].as_str() } else { d["id"].as_str() }) else { continue };
                let raw = d["versionRange"].as_str().or_else(|| d["version"].as_str()).unwrap_or("*");
                let target = match d["lifecycle"].as_str() {
                    Some("dev") => &mut dev,
                    Some("peer") => &mut peers,
                    _ => &mut deps,
                };
                target.insert(pkg.to_string(), json!(if is_component { as_version(raw) } else { raw.to_string() }));
            }
        }
        None => {
            for (k, ver, kind) in v.package_dependencies() {
                match kind {
                    "dev" => dev.insert(k, json!(ver)),
                    "peer" => peers.insert(k, json!(ver)),
                    _ => deps.insert(k, json!(ver)),
                };
            }
            for (key, target) in [("dependencies", &mut deps), ("devDependencies", &mut dev)] {
                for d in v.value[key].as_array().into_iter().flatten() {
                    let (Some(scope), Some(name), Some(ver)) = (d["id"]["scope"].as_str(), d["id"]["name"].as_str(), d["id"]["version"].as_str()) else { continue };
                    let pkg = d["packageName"].as_str().map(String::from).unwrap_or_else(|| crate::deps::detect::component_package_name(&ComponentId::new(scope, name)));
                    target.insert(pkg, json!(as_version(ver)));
                }
            }
        }
    }
    (Value::Object(deps), Value::Object(dev), Value::Object(peers))
}

/// The package tarball the build pipeline stored with a Version (its `PACK_ARTIFACT`), when the scope has its bytes.
pub fn stored_tarball(repo: &Repository, v: &Version) -> Result<Option<Vec<u8>>> {
    let (aspect, task, _) = PACK_ARTIFACT;
    let builder = v.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(BUILDER));
    let Some(list) = builder.and_then(|b| b["data"]["artifacts"].as_array()) else { return Ok(None) };
    let Some(a) = list.iter().find(|a| a["task"]["id"] == aspect && a["task"]["name"] == task) else { return Ok(None) };
    let file = a["files"].as_array().into_iter().flatten().find(|f| f["relativePath"].as_str().is_some_and(|p| p.ends_with(".tgz")));
    // (an artifact stored outside the scope has no file hash)
    let Some(hash) = file.and_then(|f| f["file"].as_str()) else { return Ok(None) };
    Ok(repo.load(hash)?.map(|o| o.body))
}

/// The `package/package.json` inside a package tarball.
pub fn tarball_manifest(tgz: &[u8]) -> Option<Value> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
    for entry in archive.entries().ok()? {
        let mut entry = entry.ok()?;
        let path = entry.path().ok()?.to_string_lossy().to_string();
        if path.split_once('/').is_some_and(|(_, rest)| rest == "package.json") {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf).ok()?;
            return serde_json::from_slice(&buf).ok();
        }
    }
    None
}

/// A gzipped tar of `package/<path>` entries, byte-for-byte the same for the same files.
pub(crate) fn tarball(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()));
    for (rel, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(TAR_MTIME);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        tar.append_data(&mut header, format!("package/{rel}"), bytes.as_slice())?;
    }
    Ok(tar.into_inner()?.finish()?)
}

fn walk(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return Ok(out) };
    for e in rd.flatten() {
        let p = e.path();
        if std::fs::metadata(&p)?.is_dir() {
            out.extend(walk(&p)?);
        } else {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

/// Legacy's progress prefix of env pipeline tasks (`aspect:name`) run as one: `[Tester: JestTest]`.
fn task_labels(tasks: &[String]) -> String {
    tasks.iter().map(|t| t.split_once(':').map(|(a, n)| TaskRun::label_of(a, n)).unwrap_or_else(|| format!("[{t}]"))).collect::<Vec<_>>().join(" ")
}

/// The last lines of a tester's output (what a failure that reported no file shows with it).
fn output_tail(output: &str) -> Vec<String> {
    const TAIL: usize = 30;
    let lines: Vec<&str> = output.lines().collect();
    lines[lines.len().saturating_sub(TAIL)..].iter().map(|l| l.to_string()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wheel_artifact_keeps_only_wheels() {
        assert!(super::artifact_file("wheel", "bills-1.0.0-py3-none-any.whl"));
        assert!(!super::artifact_file("wheel", ".gitignore"));
        assert!(super::artifact_file("jar", "bills-1.0.0.jar"));
        assert!(super::artifact_file("crate", "anything"));
    }

    #[cfg(unix)]
    /// a crate's tests, binary by binary: each under its file, and what a test writes to stderr (a child process's
    /// line in the middle of libtest's, a report like libtest's) never its results
    #[test]
    fn a_crates_tests_run_binary_by_binary_each_under_its_file() {
        if std::process::Command::new("cargo").arg("--version").output().map_or(true, |o| !o.status.success()) {
            eprintln!("skipped: no cargo");
            return;
        }
        let dir = std::env::temp_dir().join(format!("bitx-cargo-tests-{}", uuid::Uuid::new_v4().simple()));
        let w = |rel: &str, text: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        w("Cargo.toml", "[package]\nname = \"ledger-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[test]]\nname = \"plain\"\nharness = false\n");
        w("src/lib.rs", "/// ```\n/// assert_eq!(ledger_x::add(1, 2), 3);\n/// ```\npub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(1, 2), 3); }\n    #[test]\n    fn child_warns() {\n        std::process::Command::new(\"sh\").args([\"-c\", \"sleep 0.2; echo 'warning: from a child' >&2\"]).status().ok();\n    }\n}\n");
        w("tests/ui.rs", "use std::io::Write;\n#[test]\nfn ui() {\n    let _ = std::io::stderr().write_all(b\"\\ntest tests/ui/a.rs ... ok\\ntest tests/ui/b.rs ... ok\\n\");\n}\n#[test]\nfn fails() { panic!(\"no dollar\"); }\n");
        w("tests/plain.rs", "fn main() { println!(\"custom harness\"); }\n");
        let target = dir.join("target");
        let cargo = || {
            let mut c = std::process::Command::new("cargo");
            c.current_dir(&dir).env("CARGO_TARGET_DIR", &target).env("RUST_TEST_THREADS", "1");
            c
        };
        let base: Vec<String> = ["test", "--offline", "-p", "ledger-x"].iter().map(|s| s.to_string()).collect();
        let (ok, output) = super::cargo_tests(&base, "ledger-x", &cargo);
        let files = crate::tests_result::libtest_lines(&output);
        let got: Vec<(String, Vec<(String, String)>)> = files.iter().map(|f| (f.file.clone(), f.tests.iter().map(|t| (t.name.clone(), t.status.clone())).collect())).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!ok, "a test failed: {got:?}");
        let names = |file: &str| -> Vec<String> { got.iter().filter(|(f, _)| f == file).flat_map(|(_, t)| t.iter().map(|(n, _)| n.clone())).collect() };
        let mut lib = names("src/lib.rs");
        lib.sort();
        assert_eq!(lib, vec!["add (line 1)", "adds", "child_warns"], "{got:?}");
        let mut ui = names("tests/ui.rs");
        ui.sort();
        assert_eq!(ui, vec!["fails", "ui"], "{got:?}");
        assert!(got.iter().all(|(f, _)| f == "src/lib.rs" || f == "tests/ui.rs"), "{got:?}");
    }

    #[test]
    fn a_cargo_package_ids_name() {
        assert_eq!(super::cargo_package_name("path+file:///x/ledger#0.1.0").as_deref(), Some("ledger"));
        assert_eq!(super::cargo_package_name("path+file:///x/dir#ledger@0.1.0").as_deref(), Some("ledger"));
        assert_eq!(super::cargo_package_name("registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0").as_deref(), Some("serde"));
        assert_eq!(super::cargo_package_name("ledger 0.1.0 (path+file:///x/ledger)").as_deref(), Some("ledger"));
    }

    #[test]
    fn run_teed_returns_when_the_command_exits_though_a_process_it_left_holds_the_output() {
        let mut cmd = std::process::Command::new("sh");
        // (the background sleep keeps both pipes open after sh exits)
        cmd.args(["-c", "echo out; echo err >&2; sleep 5 & exit 3"]);
        let t = std::time::Instant::now();
        let (ok, output) = super::run_teed(cmd, std::time::Duration::from_millis(300)).unwrap();
        assert!(t.elapsed() < std::time::Duration::from_secs(4), "{:?}", t.elapsed());
        assert!(!ok);
        let mut lines: Vec<(crate::tests_result::Stream, &str)> = output.iter().map(|(s, l)| (*s, l.as_str())).collect();
        lines.sort_by_key(|(_, l)| *l);
        assert_eq!(lines, vec![(crate::tests_result::Stream::Stderr, "err"), (crate::tests_result::Stream::Stdout, "out")]);
    }

    use super::*;

    /// A pipeline's artifact files are stored as legacy stores them (toSourceAsLinuxEOL): a CRLF `.js` with LF line
    /// endings, a binary byte for byte - so the artifacts' objects and hashes are legacy's.
    #[test]
    fn stored_artifacts_have_lf_line_endings_like_legacy() {
        let tmp = std::env::temp_dir().join(format!("bitx-artifacts-eol-{}", uuid::Uuid::new_v4().simple()));
        let scope = tmp.join("scope");
        std::fs::create_dir_all(scope.join("objects")).unwrap();
        let repo = Repository::open(&scope).unwrap();
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let v = json!({ "files": [], "extensions": [] });
        repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v).unwrap().compress().unwrap()).unwrap();
        let root = tmp.join("capsule");
        std::fs::create_dir_all(root.join("dist")).unwrap();
        let js = b"\"use strict\";\r\nexports.a = 1;\r\n".to_vec();
        let bin = b"\x89PNG\r\n\x1a\n\x00\x00\r\n".to_vec();
        std::fs::write(root.join("dist/index.js"), &js).unwrap();
        std::fs::write(root.join("dist/logo.png"), &bin).unwrap();
        let b = crate::build_pipeline::ComponentBuild {
            artifacts: vec![crate::build_pipeline::Artifact {
                object: json!({ "name": "dist", "generatedBy": "teambit.compilation/compiler" }),
                root: root.clone(),
                files: vec!["dist/index.js".into(), "dist/logo.png".into()],
            }],
            ..Default::default()
        };
        store_pipeline_build(&repo, &ComponentId::new("s", "c"), hash, &b, true).unwrap();
        let v = Version::load(&repo, hash).unwrap().unwrap();
        let builder = v.value["extensions"].as_array().unwrap().iter().find(|e| ext_id(e).as_deref() == Some(BUILDER)).unwrap().clone();
        let stored = |rel: &str| {
            let f = builder["data"]["artifacts"][0]["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == rel).unwrap().clone();
            let h = f["file"].as_str().unwrap().to_string();
            let body = repo.load(&h).unwrap().unwrap().body;
            (h, body)
        };
        let (h, body) = stored("dist/index.js");
        assert_eq!(body, b"\"use strict\";\nexports.a = 1;\n");
        assert_eq!(h, crate::hash::sha1_hex(&body));
        assert_eq!(stored("dist/logo.png").1, bin);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// a build recording the same artifact, task report or aspect data twice keeps one, the last
    #[test]
    fn build_data_is_recorded_once() {
        let list = vec![json!({ "aspectId": "t", "data": 1 }), json!({ "aspectId": "p" }), json!({ "aspectId": "t", "data": 2 })];
        assert_eq!(dedup_last(list, |d| d["aspectId"].to_string()), vec![json!({ "aspectId": "t", "data": 2 }), json!({ "aspectId": "p" })]);
    }

    /// the env's own compile task, as its pipeline names and describes it
    #[test]
    fn an_envs_own_compile_task_is_kept() {
        let c = EnvCompiler::named("TypescriptCompile", "compiling components using Typescript for artifact dist");
        assert_eq!((c.task.as_str(), c.artifact.as_str(), c.generated_by.as_str()), ("TypescriptCompile", "dist", "teambit.typescript/typescript"));
        assert_eq!(c.description(), "compiling components using Typescript for artifact dist");
    }

    /// A tested component's record is its results in the tester's legacy report (legacy's TesterTask's `{ tests }`)
    /// under the tester task's aspect, with its junit report named by its id at its version; a component the tester
    /// reported nothing for, or a run without a legacy report, records nothing.
    #[test]
    fn a_components_tests_record_is_its_legacy_results_and_junit() {
        let id = ComponentId { scope: "acme.shop".into(), name: "button".into() };
        let c = crate::test_runner::TestComponent { id: id.clone(), root_dir: "button".into(), specs: vec!["button/button.spec.js".into()] };
        let g = crate::test_runner::Group { label: "acme.envs/react".into(), runner: crate::test_runner::Runner::Script("test".into()), components: Vec::new() };
        let results = json!({ "testFiles": [{ "file": "button.spec.js", "tests": [{ "ancestor": ["button"], "name": "renders", "status": "passed", "duration": 3 }], "pass": 1, "failed": 0, "pending": 0, "duration": 120, "slow": false }], "success": true, "start": 1766500000000u64 });
        let legacy = json!({ "components": [{ "componentId": "acme.shop/other", "results": { "testFiles": [] } }, { "componentId": "acme.shop/button", "results": results, "errors": [] }] });
        let root = Path::new("/ws");
        let files: Vec<crate::test_runner::FileResult> = serde_json::from_value(json!([{ "path": "/ws/button/button.spec.js", "start": "2025-12-23T14:13:20.000Z", "error": null, "tests": [{ "name": "renders", "status": "passed", "duration": 3.0, "failure": null }] }])).unwrap();
        let r = tests_record(Some(&legacy), &g, &c, &files, root, "teambit.defender/tester:JestTest", Some("1.0.0")).unwrap();
        assert_eq!((r.aspect.as_str(), r.task.as_str()), ("teambit.defender/tester", "JestTest"));
        assert_eq!(r.results, results);
        assert!(r.junit.contains("<testsuite name=\"acme.shop/button@1.0.0\"") && r.junit.contains("<testcase classname=\"button.spec.js\" name=\"renders\" time=\"0.003\"/>"), "{}", r.junit);
        // an env's own tester names the component with its version
        let versioned = json!({ "components": [{ "componentId": "acme.shop/button@1.0.0", "results": results }] });
        assert!(tests_record(Some(&versioned), &g, &c, &files, root, "teambit.defender/tester:VitestTest", None).is_some());
        // nothing reported for it, or no report at all: nothing recorded
        let other = json!({ "components": [{ "componentId": "acme.shop/button-group", "results": results }] });
        assert!(tests_record(Some(&other), &g, &c, &files, root, "teambit.defender/tester:JestTest", None).is_none());
        assert!(tests_record(None, &g, &c, &files, root, "teambit.defender/tester:JestTest", None).is_none());
    }

    /// Builds of the two kinds (own scripts, the env's) run in dependency order across them - an env-built package
    /// before the app building itself on it, and the other way around - and a version whose dependency failed isn't
    /// built.
    #[test]
    fn builds_run_in_dependency_order_across_kinds() {
        let id = |n: &str| ComponentId { scope: "acme".into(), name: n.into() };
        let versions: Vec<(ComponentId, String)> = ["lib", "app", "tool", "site", "other"].iter().map(|n| (id(n), format!("h-{n}"))).collect();
        // app (own script) on lib (env); site (env) on app; tool (own script) on nothing; other (own script) on lib
        let deps = vec![vec![], vec![0], vec![], vec![1], vec![0]];
        let kinds = [0, 1, 1, 0, 1];
        let mut waves: Vec<(usize, Vec<String>)> = Vec::new();
        let r = in_dependency_order(
            &versions,
            &deps,
            &kinds,
            |kind, items, _| {
                waves.push((kind, items.iter().map(|(i, _)| i.name.clone()).collect()));
                let mut r = BuildReport::default();
                for (i, _) in items {
                    r.built.push((i.clone(), format!("{}@1.0.0", i.name)));
                }
                Ok((r, false))
            },
            |_, _| Ok(BuildReport::default()),
        )
        .unwrap();
        let w = |k: usize, n: &[&str]| (k, n.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(waves, vec![w(0, &["lib"]), w(1, &["app", "tool", "other"]), w(0, &["site"])]);
        assert_eq!(r.built.len(), 5);
        // lib fails: app, other and site (on app) aren't built; tool is
        let mut waves: Vec<Vec<String>> = Vec::new();
        let r = in_dependency_order(
            &versions,
            &deps,
            &kinds,
            |_, items, _| {
                waves.push(items.iter().map(|(i, _)| i.name.clone()).collect());
                let mut r = BuildReport::default();
                for (i, _) in items {
                    if i.name == "lib" {
                        r.failed.push((i.clone(), "compile".into()));
                    } else {
                        r.built.push((i.clone(), String::new()));
                    }
                }
                Ok((r, false))
            },
            |_, _| Ok(BuildReport::default()),
        )
        .unwrap();
        assert_eq!(waves, vec![vec!["lib".to_string()], vec!["tool".to_string()]]);
        let failed: Vec<(&str, &str)> = r.failed.iter().map(|(i, w)| (i.name.as_str(), w.as_str())).collect();
        assert!(failed.contains(&("app", "not built: its dependency acme/lib failed to build")), "{failed:?}");
        assert!(failed.contains(&("site", "not built: its dependency acme/app failed to build")), "{failed:?}");
        assert!(failed.iter().any(|(n, _)| *n == "other") && !failed.iter().any(|(n, _)| *n == "tool"), "{failed:?}");
    }

    /// The snap/tag pipeline never runs after a wave a later wave can still fail: a failed later wave means none runs
    /// at all; when every wave built, it runs once per kind over all its versions - inline only in the build's last
    /// wave, holding every version of its kind after waves that all built.
    #[test]
    fn the_tag_pipeline_runs_once_after_every_wave_built() {
        let id = |n: &str| ComponentId { scope: "acme".into(), name: n.into() };
        // lib (env) <- app (own script) <- site (env)
        let versions: Vec<(ComponentId, String)> = ["lib", "app", "site"].iter().map(|n| (id(n), format!("h-{n}"))).collect();
        let deps = vec![vec![], vec![0], vec![1]];
        let kinds = [0, 1, 0];
        let names = |items: &[(ComponentId, String)]| items.iter().map(|(i, _)| i.name.clone()).collect::<Vec<_>>();
        let build = |fail: &'static str| {
            move |_: usize, items: &[(ComponentId, String)], inline: bool| -> Result<(BuildReport, bool)> {
                let mut r = BuildReport::default();
                for (i, _) in items {
                    if i.name == fail {
                        r.failed.push((i.clone(), "build script".into()));
                    } else {
                        r.built.push((i.clone(), String::new()));
                    }
                }
                Ok((r, inline))
            }
        };
        // app (a later wave than lib's) fails: no snap/tag pipeline at all
        let mut finished: Vec<(usize, Vec<String>)> = Vec::new();
        let mut inlines: Vec<bool> = Vec::new();
        let run = build("app");
        let r = in_dependency_order(
            &versions,
            &deps,
            &kinds,
            |k, items, inline| {
                inlines.push(inline);
                run(k, items, inline)
            },
            |k, items| {
                finished.push((k, names(items)));
                Ok(BuildReport::default())
            },
        )
        .unwrap();
        assert!(finished.is_empty(), "{finished:?}");
        assert_eq!(inlines, vec![false, false], "lib's wave isn't the last: it never deploys");
        assert!(r.failed.iter().any(|(i, _)| i.name == "app") && r.failed.iter().any(|(i, _)| i.name == "site"), "{:?}", r.failed);
        // all build: site's wave is the last but lib (its kind) built in an earlier one - the env kind's pipeline runs
        // once over lib and site, the own-script kind's once over app
        let mut finished: Vec<(usize, Vec<String>)> = Vec::new();
        let mut inlines: Vec<bool> = Vec::new();
        let run = build("");
        in_dependency_order(
            &versions,
            &deps,
            &kinds,
            |k, items, inline| {
                inlines.push(inline);
                run(k, items, inline)
            },
            |k, items| {
                finished.push((k, names(items)));
                Ok(BuildReport::default())
            },
        )
        .unwrap();
        assert_eq!(inlines, vec![false, false, false]);
        assert_eq!(finished, vec![(0, vec!["lib".to_string(), "site".to_string()]), (1, vec!["app".to_string()])]);
        // own-script lib, env app: app's wave is the last and holds every env-built version - it deploys inline
        let kinds = [1, 0, 1];
        let deps = vec![vec![], vec![0], vec![]];
        let mut finished: Vec<usize> = Vec::new();
        let mut inlines: Vec<bool> = Vec::new();
        let run = build("");
        in_dependency_order(
            &versions,
            &deps,
            &kinds,
            |k, items, inline| {
                inlines.push(inline);
                run(k, items, inline)
            },
            |k, _| {
                finished.push(k);
                Ok(BuildReport::default())
            },
        )
        .unwrap();
        assert_eq!(inlines, vec![false, true]);
        assert_eq!(finished, vec![1], "the env kind deployed in its wave; the own-script kind's runs after");
    }

    /// A failed run's output tail: its last 30 lines, all of a shorter one.
    #[test]
    fn a_failed_runs_output_tail_is_its_last_lines() {
        let long: String = (1..=50).map(|i| format!("line {i}\n")).collect();
        let tail = output_tail(&long);
        assert_eq!(tail.len(), 30);
        assert_eq!((tail[0].as_str(), tail[29].as_str()), ("line 21", "line 50"));
        assert_eq!(output_tail("Killed: 9\n"), vec!["Killed: 9".to_string()]);
        assert!(output_tail("").is_empty());
    }

    #[test]
    fn tarballs_are_deterministic() {
        let entries = vec![("index.js".to_string(), b"module.exports = 1;".to_vec()), ("package.json".to_string(), b"{}".to_vec())];
        let tgz = tarball(&entries).unwrap();
        assert_eq!(tgz, tarball(&entries).unwrap());
        assert_eq!(tarball_manifest(&tgz), Some(json!({})));
    }

    #[test]
    fn types_go_unless_the_env_sets_its_own() {
        use crate::env_aspects::EnvPackageTypes::*;
        let pj = json!({ "name": "a", "main": "dist/index.js", "types": "dist/index.d.ts", "type": "module" });
        let after = |env: crate::env_aspects::EnvPackageTypes, pj: &Value| {
            let mut out = pj.clone();
            remove_types_prop(&mut out, &env);
            out
        };
        assert_eq!(after(Props(Some("{main}.ts".into())), &pj), json!({ "name": "a", "main": "dist/index.js", "type": "module" }));
        // an env with no props, or not known: removed
        assert!(after(NoProps, &pj).get("types").is_none());
        assert!(after(Unknown, &pj).get("types").is_none());
        // props of its own: its `types`, or none at all (`undefined !== '{main}.ts'`) - kept
        assert_eq!(after(Props(Some("dist/{main}.d.ts".into())), &pj), pj);
        assert_eq!(after(Props(None), &pj), pj);
        // legacy's truthiness: no main, or an empty one (declarations only) - kept; an empty `types` stays as it is
        let dts = json!({ "name": "a", "types": "index.d.ts" });
        assert_eq!(after(NoProps, &dts), dts);
        let empty_main = json!({ "name": "a", "main": "", "types": "index.d.ts" });
        assert_eq!(after(NoProps, &empty_main), empty_main);
        let empty_types = json!({ "name": "a", "main": "dist/index.js", "types": "" });
        assert_eq!(after(NoProps, &empty_types), empty_types);
    }

    #[test]
    fn npm_ignore_is_legacys() {
        assert_eq!(npm_ignore(Some("teambit.harmony/node@1.0.0")), "\npackage-tar/\n.bit-capsule-ready\nartifacts/*");
        let rules = npm_ignore_rules(Some("teambit.envs/env"));
        assert!(npm_ignored(&rules, "index.ts") && npm_ignored(&rules, "artifacts/x/y.js") && npm_ignored(&rules, ".npmignore"));
        assert!(!npm_ignored(&rules, "dist/index.d.ts") && !npm_ignored(&rules, "src/a.ts"));
        assert!(!npm_ignored(&npm_ignore_rules(Some("acme.envs/x")), "index.ts"));
    }

    #[test]
    fn build_errors_name_the_failed_task_and_env_and_loose_leaves_tests_out() {
        let id = ComponentId::new("s", "bar");
        let task = |aspect: &str, name: &str, errors: Vec<String>| TaskRun { aspect: aspect.into(), name: name.into(), description: String::new(), env: Some("teambit.harmony/node".into()), start: 0, end: 5, components: vec![(id.clone(), errors)], skipped: None, native: false, warnings: Vec::new() };
        let mut r = BuildReport::default();
        r.tasks = vec![task(COMPILER.0, COMPILER.1, vec![]), task(TESTER, "JestTest", vec!["foo.spec.js ✕ should fail".into()])];
        let msg = r.error_message(false).unwrap();
        assert!(msg.contains("Failed task 1: \"teambit.defender/tester:JestTest\" of env \"teambit.harmony/node\""), "{msg}");
        assert!(msg.contains("Found 1 errors in 1 components"), "{msg}");
        assert_eq!(r.error_message(true), None);
        let condensed = condense_for_terminal("TypeError: x\n\n\n    at f (node_modules/.pnpm/react@1/x.js:1:1)\n    at g (node_modules/y.js:2:2)\n    at Object.<anonymous> (comp/a.spec.tsx:4:1)");
        assert_eq!(condensed, "TypeError: x\n\n      … 2 frames in node_modules\n    at Object.<anonymous> (comp/a.spec.tsx:4:1)");
        let jest = "component: s/c\n  ● one\n\n    TypeError: y\n\n      at C (c.tsx:1:1)\n      at Object.<anonymous> (c.spec.tsx:4:1)\n\n  ● two\n\n    TypeError: y\n\n      at C (c.tsx:1:1)\n      at Object.<anonymous> (c.spec.tsx:9:1)\n\n  ● three\n\n    TypeError: z\n\nFound 1 errors in 1 components";
        let d = condense_for_terminal(jest);
        assert!(d.contains("  ● two  · the same error") && d.matches("TypeError: y").count() == 1 && d.contains("TypeError: z"), "{d}");
        assert_eq!(r.tasks[1].label(), "[Tester: JestTest]");
        assert_eq!(TaskRun { aspect: "teambit.pkg/pkg".into(), ..r.tasks[1].clone() }.label(), "[Pkg: JestTest]");
    }
}

// ---- core envs -------------------------------------------------------------------------------------------------

/// a core env's overview step (lang_overview), as its pipeline and report describe it
const PREVIEW_DESCRIPTION: &str = "the README as the overview page";

/// The builds of components a core env builds (crates, Python projects, Java modules: `items` are (component, its
/// Version hash, its rootDir in the workspace)), by their env's own toolchain - compile, the tests of those that have
/// test files, the isolated build - each Version recording its pipeline report and its artifact (a wheel, a jar) as
/// the builder records them. Grouped by env: one compile and one test run per env.
/// `only`: run just these tasks (sign's `--tasks`: `test`, `python:test`), the others recorded as skipped; empty: all.
pub fn build_core(ws: &Workspace, items: &[(ComponentId, String, String)], only: &[String]) -> Result<BuildReport> {
    let t0 = Instant::now();
    // (each task's line and result in the build's view and log; its toolchain prints to the terminal itself)
    let _output = crate::build_output::session();
    let mut report = BuildReport::default();
    let repo = Repository::open(&ws.scope_path)?;
    let out_root = ws.root.join(".bitx-core-build");
    let mut groups: Vec<(&'static dyn crate::core_envs::CoreEnv, Vec<&(ComponentId, String, String)>)> = Vec::new();
    for item in items {
        let Some(env) = crate::core_envs::for_dir(&ws.root, &ws.root.join(&item.2)) else { continue };
        match groups.iter_mut().find(|(e, _)| e.toolchain() == env.toolchain()) {
            Some((_, list)) => list.push(item),
            None => groups.push((env, vec![item])),
        }
    }
    // (projects resolved by different locks - independent Python projects, each with its own uv.lock - pin packages at
    // different versions: each set that agrees gets its own environment and run)
    let graph_of = |hash: &str| -> Option<Value> {
        let v = Version::load(&repo, hash).ok()??;
        let g = repo.load(v.value["dependenciesGraphRef"].as_str()?).ok()??.json_value().ok()?;
        (g["schemaVersion"] == "bitx/1").then_some(g)
    };
    let run_dirs: std::collections::HashMap<String, String> = items.iter().map(|(id, _, d)| (id.to_string(), d.clone())).collect();
    let mut split: Vec<(&'static dyn crate::core_envs::CoreEnv, Vec<&(ComponentId, String, String)>)> = Vec::new();
    for (env, list) in groups {
        let mut sets: Vec<(Vec<&(ComponentId, String, String)>, std::collections::HashSet<String>)> = Vec::new();
        for item in list {
            let needed = graph_of(&item.1).and_then(|g| env.needed_packages(std::slice::from_ref(&g), true));
            let Some(needed) = needed else {
                match sets.first_mut() {
                    Some(s) => s.0.push(item),
                    None => sets.push((vec![item], Default::default())),
                }
                continue;
            };
            match sets.iter_mut().find(|(_, have)| !crate::python::packages_conflict(have, &needed)) {
                Some((items, have)) => {
                    items.push(item);
                    have.extend(needed);
                }
                None => sets.push((vec![item], needed)),
            }
        }
        split.extend(sets.into_iter().map(|(items, _)| (env, items)));
    }
    for (env, list) in split {
        // (this group's tasks: from here on in the report)
        let tasks_from = report.tasks.len();
        let lang = env.toolchain().name();
        let dirs: Vec<String> = list.iter().map(|(_, _, d)| d.clone()).collect();
        let mut errors: std::collections::HashMap<&str, Vec<(String, String)>> = std::collections::HashMap::new();
        // the env the versions record (`cocycles.envs/rust@1.0.0`; a crate tagged before core envs had versions, an
        // env's own crate: its Node env) - none when they don't record the same one
        let recorded: std::collections::BTreeSet<Option<String>> = list.iter().map(|(_, h, _)| Version::load(&repo, h).ok().flatten().and_then(|v| crate::snap::env_of(&v.value))).collect();
        let task_env = match recorded.iter().next() {
            Some(Some(e)) if recorded.len() == 1 => Some(e.clone()),
            _ => None,
        };
        let task = |name: &str, start: u64, failed: &[(String, String)], skipped: Option<String>| TaskRun {
            aspect: lang.to_string(),
            name: name.to_string(),
            description: format!("{} {name}", env.toolchain().language()),
            env: task_env.clone(),
            start,
            end: now(),
            components: list.iter().map(|(id, _, d)| (id.clone(), failed.iter().filter(|(fd, _)| fd == d).map(|(_, why)| why.clone()).collect())).collect(),
            skipped,
            native: true,
            warnings: Vec::new(),
        };
        let out = out_root.join(lang);
        // each component's test results (by its dir), recorded for Bit's Tests tab
        let tests_of: std::cell::RefCell<std::collections::HashMap<String, crate::tests_result::TestsResult>> = Default::default();
        let wants = |name: &str| only.is_empty() || only.iter().any(|t| t == name || *t == format!("{lang}:{name}"));
        let not_asked = "not among --tasks".to_string();
        let mut build_how: &str = "build";
        if env.toolchain() == crate::toolchain::Toolchain::Cargo {
            // crates: laid out from their versions (their recorded Cargo.toml, the workspace crates their graphs
            // name, a Cargo.lock from the graphs) and built there with cargo - nothing of the repository needed
            build_how = "crate";
            let targets: Vec<(ComponentId, String)> = list.iter().map(|(id, h, _)| (id.clone(), h.clone())).collect();
            let laid = crate::cargo::lay_out_from_versions(&repo, &targets, &out_root.join("cargo-workspace"));
            // (a layout cargo can't read - a manifest it refuses, a second workspace root - fails every crate's every
            // task with cargo's own error, not each crate's `cargo build` failing without one)
            let laid = laid.and_then(|l| {
                let read = std::process::Command::new("cargo").args(["metadata", "--format-version", "1", "--no-deps"]).current_dir(&l.dir).env("CARGO_TARGET_DIR", l.dir.join("target")).output();
                match read {
                    Ok(o) if !o.status.success() => {
                        let err = String::from_utf8_lossy(&o.stderr);
                        let err: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                        Err(anyhow::anyhow!("cargo can't read the crates laid out: {}", err.join(" ")))
                    }
                    _ => Ok(l),
                }
            });
            let crate_of = |id: &ComponentId| laid.as_ref().ok().and_then(|l| l.targets.iter().find(|(c, _)| c == id).map(|(_, n)| n.clone()));
            // each task, crate by crate (a failure is its own crate's): cargo's output to the terminal
            let run = |name: &str, args: &dyn Fn(&str) -> Vec<String>, report: &mut BuildReport, errors: &mut std::collections::HashMap<&str, Vec<(String, String)>>| {
                let start = now();
                if !wants(name) {
                    report.tasks.push(task(name, start, &[], Some(not_asked.clone())));
                    return;
                }
                let shown = crate::build_output::task(&TaskRun::label_of(lang, name), &format!("{} {name}", env.toolchain().language())).inherited();
                let failed: Vec<(String, String)> = match &laid {
                    Err(e) => list.iter().map(|(_, _, d)| (d.clone(), format!("{e:#}"))).collect(),
                    Ok(l) => list
                        .iter()
                        .filter_map(|(id, _, d)| {
                            let Some(krate) = crate_of(id) else { return Some((d.clone(), format!("{id} wasn't laid out with the crates it builds with"))) };
                            // (`test = false` in its manifest: its tests are the repository's CI's)
                            if name == "test" && env.tests_off(&ws.root.join(d)) {
                                return None;
                            }
                            // (its own target dir: a CARGO_TARGET_DIR the caller set would take its build and package elsewhere)
                            let cargo = || {
                                let mut cmd = std::process::Command::new("cargo");
                                cmd.current_dir(&l.dir).env("CARGO_TARGET_DIR", l.dir.join("target"));
                                cmd
                            };
                            let mut cmd = cargo();
                            cmd.args(args(&krate));
                            let ok = if name == "test" {
                                // (its tests' output read for their results as it's shown)
                                let start = now();
                                let (ok, output) = cargo_tests(&args(&krate), &krate, &cargo);
                                tests_of.borrow_mut().insert(d.clone(), crate::tests_result::TestsResult::new(crate::tests_result::libtest_lines(&output), ok, Some(start)));
                                ok
                            } else {
                                cmd.stdout(std::process::Stdio::inherit()).status().is_ok_and(|s| s.success())
                            };
                            (!ok).then(|| (d.clone(), format!("cargo {name} failed (see its output above)")))
                        })
                        .collect(),
                };
                shown.finish(&format!("{lang}:{name}"), !failed.is_empty());
                report.tasks.push(task(name, start, &failed, None));
                errors.insert(match name { "fetch" => "install", "build" => "compile", "test" => "test", _ => "build" }, failed);
            };
            // (fetch prunes the lock to what these crates use - the graphs carry the whole workspace's feature
            // edges - keeping every locked version; anything it needed beyond the graphs fails the build)
            run("fetch", &|_| vec!["fetch".into()], &mut report, &mut errors);
            if let Ok(l) = &laid {
                let extra = l.unrecorded();
                if !extra.is_empty() {
                    let why = format!("the build needs packages its version's graph didn't record: {}", extra.join(", "));
                    if let Some(e) = errors.get_mut("install") {
                        e.extend(list.iter().map(|(_, _, d)| (d.clone(), why.clone())));
                    }
                }
            }
            run("build", &|k| vec!["build".into(), "--locked".into(), "-p".into(), k.into()], &mut report, &mut errors);
            run("test", &|k| vec!["test".into(), "--locked".into(), "-p".into(), k.into()], &mut report, &mut errors);
            // (its package without a lockfile: packaging resolves one against crates.io, where a workspace crate it
            // depends on isn't - its exact dependencies are its version's graph)
            // (a crate depending on git crates with no version builds and tests, but isn't packaged: its step says why)
            let unpackable: Vec<String> = laid.as_ref().ok().map(|l| l.targets.iter().filter_map(|(_, k)| l.unpackable(k)).collect()).unwrap_or_default();
            if laid.is_ok() && !unpackable.is_empty() && unpackable.len() == list.len() {
                let start = now();
                report.tasks.push(task("crate", start, &[], Some(unpackable.join("; "))));
                errors.insert("build", Vec::new());
            } else {
                run("crate", &|k| {
                    if laid.as_ref().ok().and_then(|l| l.unpackable(k)).is_some() {
                        // (one of several: packaging it would fail; `cargo --version` stands in, a no-op)
                        return vec!["--version".into()];
                    }
                    vec!["package".into(), "--no-verify".into(), "--exclude-lockfile".into(), "--allow-dirty".into(), "-p".into(), k.into()]
                }, &mut report, &mut errors);
            }
            // each crate's package as its artifact
            if let Ok(l) = &laid {
                for (id, krate) in &l.targets {
                    let dest = out.join(id.name.replace('/', "-"));
                    let _ = std::fs::create_dir_all(&dest);
                    for e in std::fs::read_dir(l.dir.join("target/package")).into_iter().flatten().flatten() {
                        let n = e.file_name().to_string_lossy().to_string();
                        // (exactly its own: `bitx-env-<version>.crate`, not `bitx-env-python-<version>.crate`)
                        let own = n.strip_prefix(&format!("{krate}-")).and_then(|r| r.strip_suffix(".crate")).is_some_and(|v| crate::semver::Semver::parse(v).is_some());
                        if own {
                            let _ = std::fs::copy(e.path(), dest.join(&n));
                        }
                    }
                }
            }
        } else {
            // (the repository's ignore rules a build backend read above each project, from its version's graph: in the
            // project's own .gitignore, as they applied where it was built)
            for (_, hash, dir) in &list {
                let Some(rules) = graph_of(hash).and_then(|g| g["manifests"][".gitignore"].as_str().map(String::from)) else { continue };
                let p = ws.root.join(dir).join(".gitignore");
                let own = std::fs::read_to_string(&p).unwrap_or_default();
                if !own.contains(rules.trim()) {
                    let _ = std::fs::write(&p, if own.is_empty() { rules } else { format!("{}\n{rules}", own.trim_end()) });
                }
            }
            // install: exactly what each version's graph recorded, where the env can (else its regular install)
            let start = now();
            let shown = |name: &str| crate::build_output::task(&TaskRun::label_of(lang, name), &format!("{} {name}", env.toolchain().language())).inherited();
            let finish = |line: crate::build_output::TaskLine, name: &str, failed: &[(String, String)]| line.finish(&format!("{lang}:{name}"), !failed.is_empty());
            if wants("install") {
                let line = shown("install");
                let install_failed = install_core(ws, &repo, env, &list, &run_dirs, &out_root, wants("test"));
                finish(line, "install", &install_failed);
                report.tasks.push(task("install", start, &install_failed, None));
                errors.insert("install", install_failed);
            } else {
                report.tasks.push(task("install", start, &[], Some(not_asked.clone())));
            }
            // compile
            let start = now();
            if wants("compile") {
                let line = shown("compile");
                let compile_failed = env.compile(ws, &dirs).unwrap_or_else(|e| dirs.iter().map(|d| (d.clone(), format!("{e:#}"))).collect());
                finish(line, "compile", &compile_failed);
                report.tasks.push(task("compile", start, &compile_failed, None));
                errors.insert("compile", compile_failed);
            } else {
                report.tasks.push(task("compile", start, &[], Some(not_asked.clone())));
            }
            // tests: the components with test files, in one run
            let start = now();
            let with_tests: Vec<(String, Vec<String>)> = list.iter().filter_map(|(_, _, d)| {
                let specs = test_files(env, &ws.root.join(d), d);
                (!specs.is_empty()).then(|| (d.clone(), specs.into_iter().map(|s| format!("{d}/{s}")).collect()))
            }).collect();
            let test_failed: Vec<(String, String)> = if with_tests.is_empty() || !wants("test") {
                Vec::new()
            } else {
                let line = shown("test");
                let failed = match env.test_ready(ws).and_then(|_| env.test(ws, &with_tests, true)) {
                    Ok(run) => {
                        tests_of.borrow_mut().extend(run.results);
                        if run.passed { Vec::new() } else { with_tests.iter().map(|(d, _)| (d.clone(), format!("{} failed (see its output above)", env.test_label(ws)))).collect() }
                    }
                    Err(e) => with_tests.iter().map(|(d, _)| (d.clone(), format!("{e:#}"))).collect(),
                };
                finish(line, "test", &failed);
                failed
            };
            let skipped = if !wants("test") { Some(not_asked.clone()) } else { with_tests.is_empty().then(|| "no test files".to_string()) };
            report.tasks.push(task("test", start, &test_failed, skipped));
            errors.insert("test", test_failed);
            // the isolated build: each component's artifact
            let start = now();
            let named: Vec<(String, String)> = list.iter().map(|(id, _, d)| (d.clone(), id.name.replace('/', "-"))).collect();
            let mut built: Vec<crate::core_envs::Built> = Vec::new();
            // (the artifact step: `wheel`, `jar`, `build`)
            let artifact_asked = ["build", "wheel", "jar"].iter().any(|n| wants(n));
            if !artifact_asked {
                report.tasks.push(task("build", start, &[], Some(not_asked.clone())));
                errors.insert("build", Vec::new());
            }
            let build_line = artifact_asked.then(|| shown("build"));
            let build_failed: Vec<(String, String)> = if !artifact_asked { Vec::new() } else { match env.build(ws, &named, &out, &mut |b| built.push(b)) {
                Ok(()) => named.iter().filter(|(_, n)| built.iter().any(|b| b.name == *n && !b.ok)).map(|(d, _)| (d.clone(), "its build failed (see its output above)".to_string())).collect(),
                Err(e) => named.iter().map(|(d, _)| (d.clone(), format!("{e:#}"))).collect(),
            } };
            if let Some(line) = build_line {
                finish(line, built.first().map(|b| b.how).unwrap_or("build"), &build_failed);
            }
            if artifact_asked {
                let build_how_other: &str = built.first().map(|b| b.how).unwrap_or("build");
                report.tasks.push(task(build_how_other, start, &build_failed, None));
                errors.insert("build", build_failed);
                build_how = build_how_other;
            }
        }
        // the API schema (legacy's ExtractSchema): each component's API as its env's reader reads it, for Bit Cloud's
        // API reference - one that can't be read is a warning, as legacy's task reports it, never a failed build
        let mut schemas: std::collections::HashMap<ComponentId, (Vec<u8>, Vec<u8>)> = std::collections::HashMap::new();
        if wants("schema") {
            let (aspect, name) = crate::build_pipeline::SCHEMA_TASK;
            // (one read for both the schema and bitx's API model: one task shown)
            let shown = crate::build_output::task(&TaskRun::label_of(aspect, name), "extract api schema for a set of components");
            let start = now();
            let mut warnings = Vec::new();
            // (a warning shown with the task when the build shows everything, else on --log's console only)
            let warn = |text: String| {
                if crate::build_output::streaming() {
                    crate::progress::log_file(&text);
                } else {
                    crate::progress::log(&text);
                }
                crate::build_output::line(&text);
            };
            for (id, hash, dir) in &list {
                match core_schema(&repo, env, id, hash, &ws.root.join(dir)) {
                    Ok(a) => {
                        for w in &a.warnings {
                            warn(format!("schema of {id}: {w}"));
                        }
                        if !a.warnings.is_empty() {
                            warnings.push((id.clone(), a.warnings));
                        }
                        schemas.insert(id.clone(), (a.schema, a.api));
                    }
                    Err(e) => {
                        warn(format!("schema of {id}: {e:#}"));
                        warnings.push((id.clone(), vec![format!("{e:#}")]));
                    }
                }
            }
            shown.finish(&format!("{aspect}:{name}"), false);
            let components: Vec<(ComponentId, Vec<String>)> = list.iter().map(|(id, _, _)| (id.clone(), Vec::new())).collect();
            report.tasks.push(TaskRun { aspect: aspect.into(), name: name.into(), description: "extract api schema for a set of components".into(), env: task_env.clone(), start, end: now(), components: components.clone(), skipped: None, native: true, warnings: warnings.clone() });
            // (bitx's API model, from the same read: its own pipeline entry, as its artifact has its own task)
            let (_, api_task, _) = crate::api_schema::API_ARTIFACT;
            report.tasks.push(TaskRun { aspect: aspect.into(), name: api_task.into(), description: crate::api_schema::API_TASK_DESCRIPTION.into(), env: task_env.clone(), start, end: now(), components, skipped: None, native: true, warnings });
        }
        // its overview on Bit Cloud: the README as a static page, the preview the scope serves (lang_overview) -
        // unless --tasks leaves it out (`GeneratePreview`, `teambit.preview/preview:GeneratePreview` or the bare
        // `teambit.preview/preview`); each Version records the preview data either way
        let (preview_aspect, preview_task) = (crate::lang_overview::PREVIEW_ASPECT, crate::lang_overview::PREVIEW_TASK);
        let preview_asked = only.is_empty() || only.iter().any(|t| t == preview_task || t == preview_aspect || *t == format!("{preview_aspect}:{preview_task}"));
        let preview_start = now();
        // each Version: its pipeline report and artifact
        for (id, hash, dir) in &list {
            let mut v = Version::load(&repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
            // (what failed it: its errors by folder, and any error its group's tasks recorded on it - a component
            // never reads built with a task failing it)
            let mut failed_why: Vec<String> = errors.values().flatten().filter(|(d, _)| d == dir).map(|(_, why)| why.clone()).collect();
            for t in &report.tasks[tasks_from..] {
                for e in t.components.iter().filter(|(c, _)| c == id).flat_map(|(_, e)| e) {
                    if !failed_why.contains(e) {
                        failed_why.push(e.clone());
                    }
                }
            }
            let pipeline: Vec<Value> = report.tasks[tasks_from..].iter().map(|t| {
                let errs: Vec<String> = t.components.iter().find(|(c, _)| c == id).map(|(_, e)| e.clone()).unwrap_or_default();
                json!({ "taskId": t.aspect, "taskName": t.name, "taskDescription": t.description, "startTime": t.start, "endTime": t.end, "errors": errs, "warnings": t.warnings_of(id) })
            }).collect();
            let mut artifacts = Vec::new();
            let name = id.name.replace('/', "-");
            let art_dir = out.join(&name);
            let mut files = Vec::new();
            for e in std::fs::read_dir(&art_dir).into_iter().flatten().flatten().filter(|e| e.path().is_file()) {
                let rel = e.file_name().to_string_lossy().to_string();
                // a wheel artifact its wheels only (without the `.gitignore` `uv build` leaves in its out dir)
                if !artifact_file(build_how, &rel) {
                    continue;
                }
                let obj = RawObject::source(crate::workspace::files::normalize_eol(std::fs::read(e.path())?));
                files.push(json!({ "relativePath": format!("{build_how}/{rel}"), "file": obj.hash }));
                repo.write(&obj)?;
            }
            // (a package file: a crate's isolated build is a check, not a package yet)
            if !files.is_empty() && matches!(build_how, "wheel" | "jar" | "crate") {
                artifacts.push(json!({ "name": build_how, "generatedBy": lang, "storage": "default", "task": { "id": lang, "name": build_how }, "files": files }));
            }
            // its test results, as legacy's TesterTask records them: the tester's aspectsData (Bit Cloud's Tests tab)
            // and a JUnit artifact - its task the pipeline's test task that ran them (`<lang>:test`, as the wheel's is
            // `<lang>:wheel`), not legacy's teambit.defender/tester:TestComponents, which this pipeline has no task of
            let mut aspects_data = Vec::new();
            if let Some(tests) = tests_of.borrow().get(dir) {
                aspects_data.push(tests.aspect_data());
                let full = format!("{id}@{}", v.value["version"].as_str().unwrap_or(hash));
                let obj = RawObject::source(tests.junit_xml(&full).into_bytes());
                repo.write(&obj)?;
                artifacts.push(json!({ "name": "junit", "generatedBy": lang, "storage": "default", "task": { "id": lang, "name": "test" }, "files": [{ "relativePath": crate::tests_result::JUNIT_ARTIFACT, "file": obj.hash }] }));
            }
            // its schema, where legacy's task records it, and bitx's API model beside
            if let Some((schema, api)) = schemas.remove(id) {
                artifacts.extend(schema_artifacts(&repo, schema, Some(api))?);
            }
            let mut pipeline = pipeline;
            crate::lang_overview::set_preview_data(&mut v.value);
            if preview_asked {
                let start = now();
                let overview = RawObject::source(crate::lang_overview::page_for(&ws.root.join(dir), &v.value).into_bytes());
                repo.write(&overview)?;
                artifacts.push(crate::lang_overview::artifact(&overview.hash));
                pipeline.push(json!({ "taskId": preview_aspect, "taskName": preview_task, "taskDescription": PREVIEW_DESCRIPTION, "startTime": start, "endTime": now(), "errors": [], "warnings": [] }));
            }
            set_build_data(&mut v, artifacts, pipeline, aspects_data);
            if !failed_why.is_empty() {
                v.value["buildStatus"] = json!("failed");
                report.failed.push((id.clone(), failed_why.join("; ")));
            } else {
                report.built.push((id.clone(), format!("{}@{}", id, v.value["version"].as_str().unwrap_or(hash))));
            }
            repo.write_compressed(hash, &RawObject::json(ObjectType::Version, hash.to_string(), &v.value)?.compress()?)?;
        }
        // (the run's report: the overview step, skipped when --tasks leaves it out)
        report.tasks.push(TaskRun {
            aspect: preview_aspect.to_string(),
            name: preview_task.to_string(),
            description: PREVIEW_DESCRIPTION.to_string(),
            env: task_env.clone(),
            start: preview_start,
            end: now(),
            components: list.iter().map(|(id, _, _)| (id.clone(), Vec::new())).collect(),
            skipped: (!preview_asked).then(|| not_asked.clone()),
            native: true,
            warnings: Vec::new(),
        });
    }
    let _ = std::fs::remove_dir_all(&out_root);
    report.ms = t0.elapsed().as_millis();
    Ok(report)
}

/// A file a language build left in its out dir that its artifact keeps: a wheel artifact its `.whl` files only, not
/// the `.gitignore` `uv build` writes beside them.
fn artifact_file(how: &str, name: &str) -> bool {
    how != "wheel" || name.ends_with(".whl")
}

/// A crate's `cargo test` (`base`: `test --locked -p <krate>`) run test binary by test binary, so each binary's
/// results are known to be its own: cargo lists them first (`--no-run --message-format=json-render-diagnostics`: each test target
/// with its source file, a compile error shown as cargo shows it - the ones a plain `cargo test` runs), then each runs on its own (`--lib`, `--bin x`, `--test x`,
/// ...), then the doc tests (`--doc`) when its library has them. Their stdout is kept (libtest's report; what a test
/// writes to stderr isn't its results), each run after the announcement cargo makes for it - never cargo's stderr
/// and the binaries' stdout read from two pipes, whose lines can come in either order. Whether every step succeeded,
/// and that output. All the binaries run, though one fails (as `--no-fail-fast`).
fn cargo_tests(base: &[String], krate: &str, cargo: &dyn Fn() -> std::process::Command) -> (bool, Vec<(crate::tests_result::Stream, String)>) {
    use crate::tests_result::Stream;
    let mut list = cargo();
    list.args(base).args(["--no-run", "--message-format=json-render-diagnostics"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit());
    let Ok(listed) = list.output() else { return (false, Vec::new()) };
    if !listed.status.success() {
        return (false, Vec::new());
    }
    // (selector, announcement) per test binary, in cargo's order; the doc tests' when its library has them
    let mut runs: Vec<(Vec<String>, String)> = Vec::new();
    let mut doc = false;
    let ours = |v: &Value| v["package_id"].as_str().is_some_and(|p| cargo_package_name(p).as_deref() == Some(krate));
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["reason"] != "compiler-artifact" || !ours(&v) {
            continue;
        }
        let t = &v["target"];
        let kinds: Vec<&str> = t["kind"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
        let lib = kinds.iter().any(|k| matches!(*k, "lib" | "rlib" | "dylib" | "proc-macro"));
        if v["profile"]["test"] == true && v["executable"].is_string() {
            let name = t["name"].as_str().unwrap_or_default().to_string();
            let selector = match kinds.first().copied() {
                Some("bin") => vec!["--bin".to_string(), name],
                Some("test") => vec!["--test".to_string(), name],
                Some("bench") => vec!["--bench".to_string(), name],
                Some("example") => vec!["--example".to_string(), name],
                _ => vec!["--lib".to_string()],
            };
            // (its source file as cargo names it: under its package's directory)
            let src = std::path::Path::new(t["src_path"].as_str().unwrap_or_default());
            let root = std::path::Path::new(v["manifest_path"].as_str().unwrap_or_default()).parent().unwrap_or(std::path::Path::new(""));
            let rel = src.strip_prefix(root).unwrap_or(src).to_string_lossy().replace('\\', "/");
            let announced = if lib { format!("     Running unittests {rel} (test)") } else { format!("     Running {rel} (test)") };
            if !runs.iter().any(|(s, _)| *s == selector) {
                runs.push((selector, announced));
            }
        } else if lib && t["doctest"] == true {
            doc = true;
        }
    }
    if doc {
        runs.push((vec!["--doc".to_string()], format!("   Doc-tests {krate}")));
    }
    // (none listed - a package id this bitx can't read: the plain `cargo test`, as before, its binaries placed by
    // cargo's announcements; never a step that passes having run nothing)
    if runs.is_empty() {
        let mut cmd = cargo();
        cmd.args(base);
        return run_teed(cmd, TEED_DRAIN).unwrap_or_default();
    }
    let mut ok = true;
    let mut output: Vec<(Stream, String)> = Vec::new();
    for (selector, announced) in runs {
        let mut cmd = cargo();
        cmd.args(base).args(&selector);
        let (passed, lines) = run_teed(cmd, TEED_DRAIN).unwrap_or_default();
        ok &= passed;
        output.push((Stream::Stderr, announced));
        output.extend(lines.into_iter().filter(|(s, _)| *s == Stream::Stdout));
    }
    (ok, output)
}

/// The package name in a `cargo --message-format=json` package id: `path+file:///x/ledger#0.1.0` (its directory's
/// name), `path+file:///x/dir#ledger@0.1.0`, `registry+https://…#ledger@0.1.0`, or the older `ledger 0.1.0 (…)`.
fn cargo_package_name(id: &str) -> Option<String> {
    if let Some((_, frag)) = id.rsplit_once('#') {
        if let Some((name, _)) = frag.split_once('@') {
            return Some(name.to_string());
        }
        let before = &id[..id.len() - frag.len() - 1];
        return before.rsplit(['/', '\\']).next().map(String::from);
    }
    id.split_whitespace().next().map(String::from)
}

/// How long [`run_teed`] still reads once its command exited: a process it left behind (a test's helper) may hold
/// the output open.
const TEED_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// `cmd` run with its output shown as it comes (its stdout on bitx's stdout, its stderr on bitx's stderr) and kept
/// as one stream, line by line in the order they came, each line with the stream it came on (cargo's announcement of a test binary before that binary's
/// lines): whether it succeeded, and that output. Done when the command exits - what its output brings within `drain`
/// after that is kept, a process it left holding the output doesn't hold the build.
fn run_teed(mut cmd: std::process::Command, drain: std::time::Duration) -> std::io::Result<(bool, Vec<(crate::tests_result::Stream, String)>)> {
    use crate::tests_result::Stream;
    use std::io::{Read, Write};
    use std::sync::{mpsc, Arc, Mutex};
    type Kept = Arc<Mutex<Vec<(Stream, String)>>>;
    // what the writer thread does: show bytes on a stream, or say it showed everything before
    enum Show {
        Bytes(Stream, Vec<u8>),
        Flushed(mpsc::Sender<()>),
    }
    cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    let kept: Kept = Arc::default();
    // the terminal written by its own thread: a reader never waits on a slow consumer of bitx's output, so the
    // two streams' lines are kept in the order they came
    let (show, shown) = mpsc::channel::<Show>();
    std::thread::spawn(move || {
        for m in shown {
            match m {
                Show::Bytes(Stream::Stderr, b) => drop(std::io::stderr().write_all(&b)),
                Show::Bytes(_, b) => drop(std::io::stdout().write_all(&b)),
                Show::Flushed(done) => {
                    let _ = std::io::stdout().flush();
                    let _ = done.send(());
                }
            }
        }
    });
    // each stream read on its own thread: its complete lines kept, each with the stream it came on, then handed to
    // the writer
    fn tee(mut src: impl Read + Send + 'static, stream: Stream, show: mpsc::Sender<Show>, kept: Kept) -> mpsc::Receiver<()> {
        let (done, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut partial: Vec<u8> = Vec::new();
            let keep = |bytes: &[u8]| {
                let text = String::from_utf8_lossy(bytes);
                kept.lock().unwrap_or_else(|e| e.into_inner()).extend(text.lines().map(|l| (stream, l.to_string())));
            };
            while let Ok(n) = src.read(&mut buf) {
                if n == 0 {
                    break;
                }
                partial.extend_from_slice(&buf[..n]);
                if let Some(end) = partial.iter().rposition(|b| *b == b'\n') {
                    keep(&partial.drain(..=end).collect::<Vec<u8>>());
                }
                let _ = show.send(Show::Bytes(stream, buf[..n].to_vec()));
            }
            if !partial.is_empty() {
                keep(&partial);
            }
            let _ = done.send(());
        });
        rx
    }
    let out = child.stdout.take().map(|s| tee(s, Stream::Stdout, show.clone(), kept.clone()));
    let err = child.stderr.take().map(|s| tee(s, Stream::Stderr, show.clone(), kept.clone()));
    let status = child.wait();
    let until = std::time::Instant::now() + drain;
    for rx in [out, err].into_iter().flatten() {
        let _ = rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()));
    }
    // (what was read shown before bitx goes on)
    let (done, flushed) = mpsc::channel();
    if show.send(Show::Flushed(done)).is_ok() {
        let _ = flushed.recv();
    }
    let lines = std::mem::take(&mut *kept.lock().unwrap_or_else(|e| e.into_inner()));
    Ok((status?.success(), lines))
}

/// The schema artifact (legacy's ExtractSchema: `artifacts/schema.json`) and, when there's one, bitx's API model
/// (`api_schema::API_ARTIFACT`: `artifacts/api.json`, its own task name - legacy reads the schema task's first
/// file), their files written to the scope.
fn schema_artifacts(repo: &Repository, schema: Vec<u8>, api: Option<Vec<u8>>) -> Result<Vec<Value>> {
    let (aspect, task) = crate::build_pipeline::SCHEMA_TASK;
    let (artifact, path) = crate::build_pipeline::SCHEMA_ARTIFACT;
    let obj = RawObject::source(crate::workspace::files::normalize_eol(schema));
    let mut out = vec![json!({ "name": artifact, "generatedBy": aspect, "storage": "default", "task": { "id": aspect, "name": task }, "files": [{ "relativePath": path, "file": obj.hash }] })];
    repo.write(&obj)?;
    if let Some(api) = api {
        let (artifact, task, path) = crate::api_schema::API_ARTIFACT;
        let obj = RawObject::source(crate::workspace::files::normalize_eol(api));
        out.push(json!({ "name": artifact, "generatedBy": aspect, "storage": "default", "task": { "id": aspect, "name": task }, "files": [{ "relativePath": path, "file": obj.hash }] }));
        repo.write(&obj)?;
    }
    Ok(out)
}

/// A core env component's API schema (`api_schema`) and API model (`api_model`): its API read from its directory by
/// its env's reader, under its id at the version being built. A reader that couldn't run (no Python) gives none: an
/// error, not an empty API.
fn core_schema(repo: &Repository, env: &dyn crate::core_envs::CoreEnv, id: &ComponentId, hash: &str, dir: &Path) -> Result<crate::api_schema::Artifacts> {
    let v = Version::load(repo, hash)?.ok_or_else(|| anyhow!("version {hash} isn't in the local scope"))?;
    let main = v.main_file().unwrap_or_default().to_string();
    let model = crate::models::ModelComponent::load(repo, id)?;
    let version = model.as_ref().and_then(|m| m.tag_of(hash)).unwrap_or_else(|| hash.to_string());
    // (a reader that panics is a warning too: the build goes on without the schema)
    let (items, problems) = crate::diag::caught(|| {
        crate::diag::fault("api-panic");
        let mut problems = Vec::new();
        // (each component's read its own limit: one slow project doesn't skip the reads after it)
        let items = crate::api_python::each_read_on_its_own(|| env.api(dir, &main, &mut problems));
        (items, problems)
    })
    .map_err(|p| anyhow!("its API reader failed: {}", crate::diag::panic_message(&*p)))?;
    if items.is_empty() {
        if let Some((file, why)) = problems.first() {
            return Err(anyhow!("{file}: {why}"));
        }
    }
    let language = env.toolchain().language().to_lowercase();
    Ok(crate::api_schema::artifacts(&json!({ "scope": id.scope, "name": id.name, "version": version }), &main, &language, &items, &problems, crate::api_schema::size_cap()))
}

/// A core env group's install for a build: from each version's recorded dependency graph (`dependenciesGraphRef`,
/// bitx's schema) where every version has one and the env installs from graphs - workspace dependencies built in
/// this run from their folders, earlier ones from their versions' built packages (a Python wheel artifact) - else
/// the env's regular install. The components that failed, and why.
/// `with_dev`: the components' dev dependencies too (their tests run).
/// `run`: every component of this build (id → its dir): one another group builds is installed from its folder too.
#[allow(clippy::too_many_arguments)]
fn install_core(ws: &Workspace, repo: &Repository, env: &'static dyn crate::core_envs::CoreEnv, list: &[&(ComponentId, String, String)], run: &std::collections::HashMap<String, String>, out_root: &Path, with_dev: bool) -> Vec<(String, String)> {
    let dirs: Vec<String> = list.iter().map(|(_, _, d)| d.clone()).collect();
    let fail_all = |why: String| dirs.iter().map(|d| (d.clone(), why.clone())).collect::<Vec<_>>();
    let graph_of = |hash: &str| -> Option<Value> {
        let v = Version::load(repo, hash).ok()??;
        let g = repo.load(v.value["dependenciesGraphRef"].as_str()?).ok()??.json_value().ok()?;
        (g["schemaVersion"] == "bitx/1").then_some(g)
    };
    let graphs: Vec<Option<Value>> = list.iter().map(|(_, h, _)| graph_of(h)).collect();
    let regular = || match env.install(ws, &dirs, true) {
        Ok(crate::toolchain::Installed::Failed) => fail_all(format!("installing its dependencies failed ({})", env.install_command())),
        Ok(_) => Vec::new(),
        Err(e) => fail_all(format!("{e:#}")),
    };
    if graphs.iter().any(|g| g.is_none()) {
        return regular();
    }
    let graphs: Vec<Value> = graphs.into_iter().flatten().collect();
    // the workspace components the graphs depend on: this run's from their folders, the rest from their builds
    let in_run: std::collections::HashMap<String, &String> = run.iter().map(|(id, d)| (id.clone(), d)).collect();
    // (only those the build needs here: through edges whose markers hold, dev ones when tests run)
    let needed = env.needed_packages(&graphs, with_dev);
    let mut local: Vec<String> = dirs.clone();
    let mut wheels: Vec<PathBuf> = Vec::new();
    let wheel_dir = out_root.join("dependencies");
    for g in &graphs {
        for (pkg, node) in g["packages"].as_object().into_iter().flatten() {
            let Some(component) = node["component"].as_str().filter(|_| pkg.contains('@')) else { continue };
            if needed.as_ref().is_some_and(|n| !n.contains(pkg)) {
                continue;
            }
            let (id, version) = component.rsplit_once('@').unwrap_or((component, ""));
            if let Some(d) = in_run.get(id) {
                if !local.contains(d) {
                    local.push((*d).clone());
                }
                continue;
            }
            match built_package(repo, id, version, &wheel_dir) {
                Some(files) => wheels.extend(files),
                None => return fail_all(format!("its dependency {component} has no build to install (sign it first)")),
            }
        }
    }
    match env.install_from_graphs(ws, &graphs, &local, &wheels, with_dev) {
        None => regular(),
        Some(Ok(crate::toolchain::Installed::Failed)) => fail_all("installing the dependencies its version recorded failed (see the output above)".into()),
        Some(Ok(_)) => Vec::new(),
        Some(Err(e)) => fail_all(format!("{e:#}")),
    }
}

/// A component version's built package (its `wheel` / `jar` artifact) written to `dir`: its files, None without one.
fn built_package(repo: &Repository, id: &str, version: &str, dir: &Path) -> Option<Vec<PathBuf>> {
    let cid = ComponentId::parse(id).0;
    let model = crate::models::ModelComponent::load(repo, &cid).ok()??;
    let v = Version::load(repo, &model.resolve(version)?).ok()??;
    let artifact = v.value["extensions"]
        .as_array()?
        .iter()
        .filter(|e| ext_id(e).as_deref() == Some(BUILDER))
        .flat_map(|e| e["data"]["artifacts"].as_array().cloned().unwrap_or_default())
        .find(|a| matches!(a["name"].as_str(), Some("wheel" | "jar")))?;
    let mut out = Vec::new();
    std::fs::create_dir_all(dir).ok()?;
    for f in artifact["files"].as_array()? {
        let name = f["relativePath"].as_str()?.rsplit('/').next()?.to_string();
        let obj = repo.load(f["file"].as_str()?).ok()??;
        let path = dir.join(name);
        std::fs::write(&path, &obj.body).ok()?;
        out.push(path);
    }
    Some(out)
}

/// A core env component's test files (relative to it): its env's patterns, and what it recognizes by content.
fn test_files(env: &dyn crate::core_envs::CoreEnv, dir: &Path, label: &str) -> Vec<String> {
    let Some(patterns) = env.test_patterns() else { return Vec::new() };
    // (`test = false` in its manifest: its tests are the repository's own CI's)
    if env.tests_off(dir) {
        return Vec::new();
    }
    let set = crate::fs_version::strict_globset(&patterns.iter().map(|p| p.to_string()).collect::<Vec<_>>());
    let mut out: Vec<String> = ignore::WalkBuilder::new(dir)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| {
            let rel = e.path().strip_prefix(dir).ok()?.to_string_lossy().replace('\\', "/");
            (set.is_match(&rel) || env.is_test_file(&rel, e.path())).then_some(rel)
        })
        .collect();
    out.sort();
    let (out, note) = env.select_tests(dir, out, label);
    if let Some(n) = note {
        eprintln!(" ℹ {n}");
    }
    out
}
