//! `cocycles.build`: compile, type check, lint, format, test, validate, the build pipeline and sign.
//!
//! The tools themselves (compilers, linters, testers) are env services (docs/harmony-2.md, rule 2); these
//! capabilities select the units, ask bit-core to run their env's tools and report.
//!
//! Read or write: running a unit's tools writes only what isn't the workspace's tracked state (dist under
//! `node_modules`, the compile cache, capsules outside the workspace, test snapshots) - so compile, type check, lint,
//! test, validate and build are reads. What rewrites source files is a write (`format.run`, `lint.fix`); what records
//! or publishes versions is a sensitive write (`sign.run`).
//!
//! Each output carries, besides its serializable summary, bit-core's own report in a `core` field (never serialized):
//! the CLI's hand-written views print from it, exactly as they did before these capabilities.

use crate::scope::Host;
use crate::units::Workspace;
use bit_core::models::ComponentId;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

fn ids_of(ids: &[ComponentId]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

fn pairs(v: &[(ComponentId, String)]) -> Vec<Problem> {
    v.iter().map(|(id, why)| Problem { id: id.to_string(), message: why.clone() }).collect()
}

/// A unit and what went wrong with it.
#[derive(Serialize, JsonSchema)]
pub struct Problem {
    pub id: String,
    pub message: String,
}

// ---------------------------------------------------------------------------------------------------------------
// compile

/// Compiling and type checking: units' sources → their dist, by each unit's env.
pub struct Compile {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct CompileInput {
    /// unit ids or patterns (default: every unit whose sources changed since its last compile)
    pub ids: Vec<String>,
    /// compile even what's up to date
    pub force: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Compiled {
    pub components: usize,
    pub compiled: usize,
    pub up_to_date: usize,
    /// files transpiled
    pub files: usize,
    /// assets copied
    pub copied: usize,
    /// files compiled by the env's own compiler (the env host)
    pub host_files: usize,
    /// units that failed to compile, with the compiler's error
    pub errors: Vec<Problem>,
    /// units no compiler bitx can run is configured for
    pub unsupported: Vec<Problem>,
    /// units whose env provides no compiler
    pub skipped: Vec<Problem>,
    /// env → components compiled with it
    pub envs: BTreeMap<String, usize>,
    pub ms: u128,
    #[serde(skip)]
    pub core: bit_core::compile::CompileReport,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TypecheckInput {
    /// a unit id or pattern (default: the new and modified units)
    pub pattern: Option<String>,
    /// every unit, not only the new and modified ones
    pub unmodified: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct TypeChecked {
    /// the units checked (empty: none selected, nothing ran)
    pub components: Vec<String>,
    pub files: usize,
    pub ts_version: String,
    pub diagnostics: Vec<TypeDiagnostic>,
    #[serde(skip)]
    pub core: Option<bit_core::check_types::CheckReport>,
}

#[derive(Serialize, JsonSchema)]
pub struct TypeDiagnostic {
    /// workspace-relative
    pub file: String,
    pub line: u64,
    pub column: u64,
    /// `error`, `warning`…
    pub category: String,
    /// the TypeScript code (`TS<code>`)
    pub code: u64,
    pub message: String,
}

impl Compile {
    pub fn compile(&self, input: CompileInput, p: &Progress) -> anyhow::Result<Compiled> {
        p.step("compiling")?;
        bit_core::progress::mark("compile: finding what changed");
        let r = bit_core::compile::compile(self.workspace.core(), &input.ids, input.force)?;
        Ok(Compiled {
            components: r.components,
            compiled: r.compiled,
            up_to_date: r.up_to_date,
            files: r.files,
            copied: r.copied,
            host_files: r.host_files,
            errors: pairs(&r.errors),
            unsupported: pairs(&r.unsupported),
            skipped: pairs(&r.skipped),
            envs: r.envs.iter().map(|(env, (_, n))| (env.clone(), *n)).collect(),
            ms: r.ms,
            core: r,
        })
    }

    /// Type check the selected units. Nothing selected: no check runs (and no progress step is reported).
    pub fn typecheck(&self, input: TypecheckInput, p: &Progress) -> anyhow::Result<TypeChecked> {
        let ws = self.workspace.core();
        let ids = bit_core::check_types::select(ws, input.pattern.as_deref(), input.unmodified)?;
        if ids.is_empty() {
            return Ok(TypeChecked { components: Vec::new(), files: 0, ts_version: String::new(), diagnostics: Vec::new(), core: None });
        }
        p.step("checking types")?;
        let r = bit_core::check_types::check(ws, &ids)?;
        Ok(TypeChecked {
            components: ids_of(&r.components),
            files: r.files,
            ts_version: r.ts_version.clone(),
            diagnostics: r
                .diagnostics
                .iter()
                .map(|d| TypeDiagnostic { file: d.file.clone(), line: d.line, column: d.col, category: d.category.clone(), code: d.code, message: d.text.clone() })
                .collect(),
            core: Some(r),
        })
    }
}

impl Capability for Compile {
    const ID: &'static str = "cocycles.build/compile";
    const ALIASES: &'static [&'static str] = &["teambit.compilation/compiler", "teambit.typescript/typescript"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Compile { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("compile.run", Self::compile);
        api.read("typecheck.run", Self::typecheck);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// quality

/// Lint, format and validate (type check, lint and test in sequence).
pub struct Quality {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LintInput {
    /// a unit id or pattern (default: every unit)
    pub pattern: Option<String>,
    /// only the new and modified units
    pub changed: bool,
    /// fix what the linter can (rewrites source files)
    pub fix: bool,
    /// with `fix`: only these fix types (`problem`, `suggestion`, `layout`, `directive`)
    pub fix_types: Option<Vec<String>>,
}

/// `lint.run`'s input: linting without fixing.
#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LintRunInput {
    /// a unit id or pattern (default: every unit)
    pub pattern: Option<String>,
    /// only the new and modified units
    pub changed: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Linted {
    /// the units selected (empty: none, nothing ran)
    pub components: Vec<String>,
    pub results: Vec<LintResult>,
    pub errors: usize,
    pub warnings: usize,
    pub fixable: usize,
    /// units no linter ran for, and why
    pub skipped: Vec<Problem>,
    /// an env whose linter failed its whole batch, and why
    pub failures: Vec<Problem>,
    /// the selected ids and bit-core's report; `None` when nothing was selected
    #[serde(skip)]
    pub core: Option<(Vec<ComponentId>, bit_core::defender::DefenderReport)>,
}

#[derive(Serialize, JsonSchema)]
pub struct LintResult {
    pub id: String,
    pub env: String,
    pub errors: usize,
    pub warnings: usize,
    pub fixable: usize,
    /// the linter's formatted output
    pub output: String,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct FormatInput {
    /// a unit id or pattern (default: every unit)
    pub pattern: Option<String>,
    /// only the new and modified units
    pub changed: bool,
    /// only report the files that aren't formatted; change nothing
    pub check: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Formatted {
    /// the units selected (empty: none, nothing ran)
    pub components: Vec<String>,
    /// per unit, the files that weren't formatted (formatted now, unless `check`)
    pub unformatted: Vec<Unformatted>,
    pub failures: Vec<Problem>,
    #[serde(skip)]
    pub core: Option<(Vec<ComponentId>, bit_core::defender::DefenderReport)>,
}

#[derive(Serialize, JsonSchema)]
pub struct Unformatted {
    pub id: String,
    pub files: Vec<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ValidateInput {
    /// a unit id or pattern (default: the new and modified units)
    pub pattern: Option<String>,
    /// every unit, not only the new and modified ones
    pub unmodified: bool,
    /// stop at the first failing check
    pub fail_fast: bool,
    /// checks to leave out: `check-types`, `lint`, `test`
    pub skip_tasks: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Validated {
    /// the units validated (empty: none selected, nothing ran)
    pub components: Vec<String>,
    /// the checks that ran, in order
    pub checks: Vec<CheckResult>,
    pub failed: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct CheckResult {
    /// `check-types`, `lint` or `test`
    pub task: String,
    pub failed: bool,
    /// what it found, as `bitx validate` prints it
    pub message: String,
}

fn failures(r: &bit_core::defender::DefenderReport) -> Vec<Problem> {
    r.error_messages.iter().map(|(env, m)| Problem { id: env.clone(), message: m.clone() }).collect()
}

/// The tasks `validate.run` knows, in the order they run.
pub const VALIDATE_TASKS: [&str; 3] = ["check-types", "lint", "test"];

impl Quality {
    pub fn lint(&self, input: LintInput, p: &Progress) -> anyhow::Result<Linted> {
        let ws = self.workspace.core();
        let ids = bit_core::defender::select(ws, input.pattern.as_deref(), input.changed)?;
        if ids.is_empty() {
            return Ok(Linted { components: Vec::new(), results: Vec::new(), errors: 0, warnings: 0, fixable: 0, skipped: Vec::new(), failures: Vec::new(), core: None });
        }
        p.step("linting")?;
        let r = bit_core::defender::run(ws, &bit_core::defender::Tool::Lint { fix: input.fix, fix_types: input.fix_types }, &ids)?;
        let (errors, warnings, fixable) = r.results.iter().fold((0, 0, 0), |a, c| (a.0 + c.errors, a.1 + c.warnings, a.2 + c.fixable));
        Ok(Linted {
            components: ids_of(&ids),
            results: r
                .results
                .iter()
                .map(|c| LintResult { id: c.id.clone(), env: c.env.clone(), errors: c.errors, warnings: c.warnings, fixable: c.fixable, output: c.output.clone() })
                .collect(),
            errors,
            warnings,
            fixable,
            skipped: pairs(&r.skipped),
            failures: failures(&r),
            core: Some((ids, r)),
        })
    }

    fn lint_run(&self, input: LintRunInput, p: &Progress) -> anyhow::Result<Linted> {
        self.lint(LintInput { pattern: input.pattern, changed: input.changed, fix: false, fix_types: None }, p)
    }

    fn lint_fix(&self, input: LintInput, p: &Progress) -> anyhow::Result<Linted> {
        self.lint(LintInput { fix: true, ..input }, p)
    }

    pub fn format(&self, input: FormatInput, p: &Progress) -> anyhow::Result<Formatted> {
        let ws = self.workspace.core();
        let ids = bit_core::defender::select(ws, input.pattern.as_deref(), input.changed)?;
        if ids.is_empty() {
            return Ok(Formatted { components: Vec::new(), unformatted: Vec::new(), failures: Vec::new(), core: None });
        }
        p.step("formatting")?;
        let r = bit_core::defender::run(ws, &bit_core::defender::Tool::Format { check: input.check }, &ids)?;
        Ok(Formatted {
            components: ids_of(&ids),
            unformatted: r.results.iter().filter(|c| !c.unformatted.is_empty()).map(|c| Unformatted { id: c.id.clone(), files: c.unformatted.clone() }).collect(),
            failures: failures(&r),
            core: Some((ids, r)),
        })
    }

    /// Type check, lint and test the same units, in sequence. The testers' output is kept out of the process's
    /// stdout (each runner's results are read from its JSON).
    pub fn validate(&self, input: ValidateInput, p: &Progress) -> anyhow::Result<Validated> {
        let invalid: Vec<&str> = input.skip_tasks.iter().map(String::as_str).filter(|t| !VALIDATE_TASKS.contains(t)).collect();
        if !invalid.is_empty() {
            return Err(harmony::Error::invalid_input(format!("unknown skip-tasks: {}. available tasks: {}", invalid.join(", "), VALIDATE_TASKS.join(", "))).into());
        }
        let ids = self.validate_select(input.pattern.as_deref(), input.unmodified)?;
        let mut out = Validated { components: ids_of(&ids), checks: Vec::new(), failed: false };
        if ids.is_empty() {
            return Ok(out);
        }
        for task in VALIDATE_TASKS.iter().filter(|t| !input.skip_tasks.iter().any(|s| s == *t)) {
            p.step(task)?;
            // (an env that can't run its tests: said before the check's own summary)
            let mut notes = String::new();
            let mut r = validate_check(self.workspace.core(), task, &ids, false, &mut |n| notes.push_str(&format!("{n}\n")), p)?;
            r.message.insert_str(0, &notes);
            let failed = r.failed;
            out.failed |= failed;
            out.checks.push(r);
            if failed && input.fail_fast {
                break;
            }
        }
        Ok(out)
    }

    /// The units `validate.run` checks: the pattern's, else the new and modified ones (every one with `unmodified`).
    pub fn validate_select(&self, pattern: Option<&str>, unmodified: bool) -> anyhow::Result<Vec<ComponentId>> {
        bit_core::check_types::select(self.workspace.core(), pattern, unmodified && pattern.is_none())
    }

    /// One of `validate.run`'s checks (`check-types`, `lint` or `test`) on `ids`, as a terminal runs it: the testers'
    /// output goes to the process's stdout, and an env that can't run its tests is told to `note` when the run
    /// reaches it (it isn't in the message). A failing check is `failed`, not an error.
    pub fn validate_check(&self, task: &str, ids: &[ComponentId], note: &mut dyn FnMut(String), p: &Progress) -> anyhow::Result<CheckResult> {
        validate_check(self.workspace.core(), task, ids, true, note, p)
    }
}

/// One validate check. `streamed`: the testers' output to the process's stdout; else kept out of it (each runner's
/// results read from its JSON).
fn validate_check(ws: &bit_core::workspace::Workspace, task: &str, ids: &[ComponentId], streamed: bool, note: &mut dyn FnMut(String), p: &Progress) -> anyhow::Result<CheckResult> {
    let (failed, message) = match task {
        // a type checker that can't run fails this check, not the call (legacy catches tsserver's errors)
        "check-types" => match bit_core::check_types::check(ws, ids) {
            Err(e) => (true, format!("type checking failed: {e:#}")),
            Ok(r) => {
                let mut files: Vec<&str> = r.diagnostics.iter().map(|d| d.file.as_str()).collect();
                files.dedup();
                let lines: String = r.diagnostics.iter().map(|d| format!("{}({},{}): {} TS{}: {}\n", d.file, d.line, d.col, d.category, d.code, d.text)).collect();
                (!files.is_empty(), if files.is_empty() { "no type errors found".into() } else { format!("{lines}found errors in {} files", files.len()) })
            }
        },
        "lint" => {
            let r = bit_core::defender::run(ws, &bit_core::defender::Tool::Lint { fix: false, fix_types: None }, ids)?;
            let (errors, warnings) = r.results.iter().fold((0, 0), |a, c| (a.0 + c.errors, a.1 + c.warnings));
            let mut message: String = r.results.iter().filter(|c| c.errors > 0).map(|c| format!("{}\n{}\n\n", c.id, c.output.trim_end())).collect();
            for (env, m) in &r.error_messages {
                message.push_str(&format!("linting failed ({env}): {m}\n\n"));
            }
            message.push_str(&if errors > 0 {
                format!("found {errors} error(s) and {warnings} warning(s)")
            } else if warnings > 0 {
                format!("found {warnings} warning(s), no errors")
            } else {
                "no linting issues found".into()
            });
            (errors > 0 || !r.errors.is_empty(), message)
        }
        "test" => {
            let names = ids_of(ids);
            let groups = bit_core::test_runner::plan(ws, &names, true)?;
            if groups.iter().any(|g| matches!(g.runner, bit_core::test_runner::Runner::Jest { .. })) {
                bit_core::compile::compile(ws, &[], false)?;
            }
            let mut failed = false;
            for g in &groups {
                p.check()?;
                if let bit_core::test_runner::Runner::Unsupported(why) = &g.runner {
                    note(format!("{}: not run ({why})", g.label));
                    continue;
                }
                failed |= !if streamed { bit_core::test_runner::run(ws, g, None)? } else { bit_core::test_runner::run_legacy_json(ws, g, None)?.0 };
            }
            (failed, if failed { "tests failed".to_string() } else { format!("all tests passed for {} component(s)", ids.len()) })
        }
        other => return Err(harmony::Error::invalid_input(format!("unknown validate task: {other}. available tasks: {}", VALIDATE_TASKS.join(", "))).into()),
    };
    Ok(CheckResult { task: task.to_string(), failed, message })
}

impl Capability for Quality {
    const ID: &'static str = "cocycles.build/quality";
    const ALIASES: &'static [&'static str] = &["teambit.defender/linter", "teambit.defender/formatter", "teambit.defender/validator"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Quality { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("validate.run", Self::validate);
        api.read("lint.run", Self::lint_run);
        api.write("lint.fix", Self::lint_fix);
        api.write("format.run", Self::format);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// test

/// Running units' tests with their env's tester.
pub struct Test {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TestInput {
    /// unit ids, patterns or spec files (default: the new and modified units)
    pub patterns: Vec<String>,
    /// every unit, not only the new and modified ones
    pub unmodified: bool,
    /// only the units on this env (with or without its version)
    pub env: Option<String>,
    /// also collect per-spec-file results (for a JUnit report)
    pub junit: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Tested {
    /// the units selected
    pub selected: Vec<String>,
    /// per env run, legacy's `{ data: { components: [{ componentId, results, errors }], errors }, error? }`
    pub runs: Vec<Value>,
    /// a test failed, or a runner couldn't run
    pub failed: bool,
    /// per env that couldn't run: `{ envId, message }`
    pub env_errors: Vec<Value>,
    #[serde(skip)]
    pub core: TestRun,
}

/// What the CLI's views need beyond the summary.
#[derive(Default)]
pub struct TestRun {
    pub groups: Vec<bit_core::test_runner::Group>,
    pub selected: Vec<ComponentId>,
    /// the components of the env runs that couldn't run
    pub affected: Vec<String>,
    /// per spec file results, with `junit`
    pub file_results: Vec<bit_core::test_runner::FileResult>,
}

/// The test groups an `--env` filter keeps: an env group whose env is the given id (with or without its version).
pub fn env_filter(groups: Vec<bit_core::test_runner::Group>, env: Option<&str>) -> Vec<bit_core::test_runner::Group> {
    let Some(env) = env else { return groups };
    let bare = |s: &str| s.rsplit_once('@').filter(|(i, _)| !i.is_empty()).map(|(i, _)| i.to_string()).unwrap_or_else(|| s.to_string());
    groups.into_iter().filter(|g| g.label == env || bare(&g.label) == bare(env)).collect()
}

impl Test {
    /// Run the tests, the testers' output silenced: each env's results as legacy's `bit test --json` has them. A
    /// failing test is `failed`, not an error.
    pub fn test(&self, input: TestInput, p: &Progress) -> anyhow::Result<Tested> {
        let ws = self.workspace.core();
        let (groups, selected) = bit_core::test_runner::plan_selected(ws, &input.patterns, input.unmodified)?;
        let groups = env_filter(groups, input.env.as_deref());
        let mut out = Tested { selected: ids_of(&selected), runs: Vec::new(), failed: false, env_errors: Vec::new(), core: TestRun::default() };
        if groups.is_empty() {
            out.core = TestRun { groups, selected, ..Default::default() };
            return Ok(out);
        }
        if groups.iter().any(|g| matches!(g.runner, bit_core::test_runner::Runner::Jest { .. })) {
            p.step("compiling")?;
            // (compile errors are the run's: legacy's json shows only the results)
            let _ = bit_core::compile::compile(ws, &[], false);
        }
        let mut affected: Vec<String> = Vec::new();
        let mut file_results: Vec<bit_core::test_runner::FileResult> = Vec::new();
        let results_file = std::env::temp_dir().join(format!("bitx-test-results-{}.json", std::process::id()));
        for (i, g) in groups.iter().enumerate() {
            p.step(&format!("testing {}", g.label))?;
            p.count("env runs", i, groups.len());
            let ids: Vec<String> = g.components.iter().map(|c| c.id.to_string()).collect();
            if let bit_core::test_runner::Runner::Unsupported(why) = &g.runner {
                // (the JSON's message names the env, as before: the human line has it as its label)
                let message = format!("{}: {why}", g.label);
                out.runs.push(json!({ "data": { "components": [], "errors": [] }, "error": { "message": message } }));
                out.env_errors.push(json!({ "envId": g.label, "message": message }));
                affected.extend(ids);
                continue;
            }
            let _ = std::fs::remove_file(&results_file);
            let ran = bit_core::test_runner::run_legacy_json(ws, g, input.junit.then_some(results_file.as_path()));
            if input.junit {
                file_results.extend(std::fs::read(&results_file).ok().and_then(|b| serde_json::from_slice::<Vec<bit_core::test_runner::FileResult>>(&b).ok()).unwrap_or_default());
                let _ = std::fs::remove_file(&results_file);
            }
            match ran {
                Ok((ok, tests, output)) => {
                    out.failed |= !ok;
                    let components: Vec<Value> = match tests {
                        Some(t) => t["components"].as_array().cloned().unwrap_or_default(),
                        // a runner without per-test results (a package's test script, a core env's): each component with
                        // its pass/fail as one result
                        None => g
                            .components
                            .iter()
                            .map(|c| {
                                let errors = if ok { json!([]) } else { json!([{ "message": output.trim() }]) };
                                json!({ "componentId": c.id.to_string(), "results": { "testFiles": [], "success": ok }, "errors": errors })
                            })
                            .collect(),
                    };
                    let errors: Vec<Value> = components.iter().flat_map(|c| c["errors"].as_array().cloned().unwrap_or_default()).collect();
                    out.runs.push(json!({ "data": { "components": components, "errors": errors } }));
                }
                Err(e) => {
                    out.failed = true;
                    out.runs.push(json!({ "data": { "components": [], "errors": [] }, "error": { "message": format!("{e:#}") } }));
                    out.env_errors.push(json!({ "envId": g.label, "message": format!("{e:#}") }));
                    affected.extend(ids);
                }
            }
        }
        out.core = TestRun { groups, selected, affected, file_results };
        Ok(out)
    }

    /// The test groups `patterns` select (unit ids, patterns or spec files; default: the new and modified units, every
    /// one with `unmodified`), only `env`'s with an env (with or without its version).
    pub fn plan(&self, patterns: &[String], unmodified: bool, env: Option<&str>) -> anyhow::Result<Vec<bit_core::test_runner::Group>> {
        Ok(env_filter(bit_core::test_runner::plan(self.workspace.core(), patterns, unmodified)?, env))
    }

    /// Compile what's stale when a group runs Jest (it runs compiled code, and a test can load its workspace
    /// dependencies' too). No Jest group: nothing compiles and no step is reported.
    pub fn compile_for(&self, groups: &[bit_core::test_runner::Group], p: &Progress) -> anyhow::Result<()> {
        if groups.iter().any(|g| matches!(g.runner, bit_core::test_runner::Runner::Jest { .. })) {
            p.step("compiling")?;
            bit_core::compile::compile(self.workspace.core(), &[], false)?;
        }
        Ok(())
    }

    /// One group's tests as a terminal runs them: the tester's output to the process's stdout (`captured`: kept out of
    /// it), and its per spec file results. A failing test is `ok: false`, not an error.
    pub fn run_group(&self, g: &bit_core::test_runner::Group, captured: bool) -> anyhow::Result<GroupRun> {
        let ws = self.workspace.core();
        let results_file = std::env::temp_dir().join(format!("bitx-test-results-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&results_file);
        // (every run's results: what a failure says - its failed tests, or spec files that couldn't run)
        let ok = if captured { bit_core::test_runner::run_captured(ws, g, Some(&results_file))?.0 } else { bit_core::test_runner::run(ws, g, Some(&results_file))? };
        let file_results = std::fs::read(&results_file).ok().and_then(|b| serde_json::from_slice::<Vec<bit_core::test_runner::FileResult>>(&b).ok()).unwrap_or_default();
        let _ = std::fs::remove_file(&results_file);
        Ok(GroupRun { ok, file_results })
    }
}

/// [`Test::run_group`]'s outcome.
pub struct GroupRun {
    /// every test passed
    pub ok: bool,
    /// per spec file results
    pub file_results: Vec<bit_core::test_runner::FileResult>,
}

impl Capability for Test {
    const ID: &'static str = "cocycles.build/test";
    const ALIASES: &'static [&'static str] = &["teambit.defender/tester"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Test { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("test.run", Self::test);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// pipeline

/// The build pipeline: each unit built on its own in its capsule, as CI and Ripple build it.
pub struct Pipeline {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BuildInput {
    /// unit ids or patterns (default: the new and modified units, with their dependents)
    pub ids: Vec<String>,
    /// every unit, when no ids are given
    pub unmodified: bool,
    /// only these tasks: a task's name, its aspect id or `<aspect>:<name>`
    pub tasks: Vec<String>,
    /// tasks to leave out, the same forms
    pub skip_tasks: Vec<String>,
    /// no tester task
    pub skip_tests: bool,
    /// the tester's and linter's failures don't fail the build
    pub loose: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Built {
    /// the units the env pipeline built
    pub components: Vec<String>,
    /// units not built here, and why (crates, Python and Java projects and packages with their own build script
    /// build through `bitx build`)
    pub not_built: Vec<Problem>,
    /// the tasks as they ran, in order
    pub tasks: Vec<BuildTask>,
    /// a task failed
    pub failed: bool,
    pub ms: u128,
}

#[derive(Serialize, JsonSchema)]
pub struct BuildTask {
    /// `<aspect>:<name>`
    pub task: String,
    pub env: Option<String>,
    /// why it didn't run, when it didn't
    pub skipped: Option<String>,
    /// the units it failed on, with their errors
    pub errors: Vec<Problem>,
}

impl Pipeline {
    /// The build pipeline on workspace components in the workspace's capsules, then the capsules copied to
    /// `out/<component>`; the tasks as they ran. A task that threw comes back as bit-core's error, unchanged.
    pub fn run_in(&self, out: &Path, ids: &[ComponentId], opts: &bit_core::build_pipeline::PipelineOptions, p: &Progress) -> anyhow::Result<bit_core::local_build::BuildReport> {
        let ws = self.workspace.core();
        p.step("preparing capsules")?;
        // (`--reuse-capsules`: the capsules root as the last build left it, its files as they are now)
        let (build_root, capsules, compile_only) = if bit_core::build_pipeline::reusing() {
            bit_core::build_pipeline::reuse_root(ws, ids)?
        } else {
            let build_root = bit_core::build_pipeline::prepare_root(ws)?;
            let capsules = bit_core::build_pipeline::workspace_capsules(ws, ids, &build_root.dir)?;
            let compile_only = bit_core::build_pipeline::link_root_node_modules(ws, &build_root.dir, &capsules)?;
            bit_core::build_pipeline::record_build(&build_root.dir, &capsules, &compile_only)?;
            (build_root, capsules, compile_only)
        };
        let root = &build_root.dir;
        let started = std::time::Instant::now();
        p.step("building")?;
        let run = bit_core::build_pipeline::run(ws, &capsules, &compile_only, root, opts);
        // what built, even when a task failed (its output is what there is to look at)
        bit_core::build_pipeline::mirror_capsules(&capsules, out)?;
        Ok(bit_core::local_build::BuildReport { tasks: run?.tasks, ms: started.elapsed().as_millis(), ..Default::default() })
    }

    /// `build.run`: the env build pipeline on the selected units, output under the workspace's capsules root.
    pub fn build(&self, input: BuildInput, p: &Progress) -> anyhow::Result<Built> {
        let ws = self.workspace.core();
        let bitmap = ws.bitmap()?;
        let available: Vec<bit_core::workspace::BitMapEntry> = bitmap.available_on_lane().cloned().collect();
        let selected: Vec<ComponentId> = if !input.ids.is_empty() {
            let mut matched = Vec::new();
            for i in &input.ids {
                let found = bit_core::deprecation::matching_any(ws, &available, i)?;
                if found.is_empty() && !bit_core::pattern::is_pattern(i) {
                    return Err(harmony::Error::not_found(format!("component \"{i}\" was not found in the workspace")).into());
                }
                matched.extend(found);
            }
            matched.dedup();
            matched
        } else if input.unmodified {
            available.iter().map(|e| e.id()).collect()
        } else {
            bit_core::compile::build_selection(ws)?
        };
        let mut not_built = Vec::new();
        let mut js = Vec::new();
        for e in available.iter().filter(|e| selected.contains(&e.id())) {
            if bit_core::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir())).is_some() {
                not_built.push(Problem { id: e.id().to_string(), message: "built by its core env: run `bitx build`".into() });
            } else if bit_core::package_script::builds_itself(&ws.root, e.root_dir()) {
                not_built.push(Problem { id: e.id().to_string(), message: "built by its own build script: run `bitx build`".into() });
            } else {
                js.push(e.id());
            }
        }
        let mut out = Built { components: ids_of(&js), not_built, tasks: Vec::new(), failed: false, ms: 0 };
        if js.is_empty() {
            return Ok(out);
        }
        let opts = bit_core::build_pipeline::PipelineOptions { skip_tests: input.skip_tests, skip_tasks: input.skip_tasks, tasks: input.tasks, loose: input.loose, ..Default::default() };
        let dir = bit_core::build_pipeline::capsules_root(ws).join("build");
        let r = match self.run_in(&dir, &js, &opts, p) {
            Ok(r) => r,
            Err(e) => match e.downcast_ref::<bit_core::build_pipeline::PipelineThrew>() {
                Some(threw) => {
                    out.failed = true;
                    bit_core::local_build::BuildReport { tasks: threw.tasks.clone(), ..Default::default() }
                }
                None => return Err(e),
            },
        };
        out.ms = r.ms;
        for t in &r.tasks {
            let errors: Vec<Problem> = t.components.iter().flat_map(|(id, errs)| errs.iter().map(move |m| Problem { id: id.to_string(), message: m.clone() })).collect();
            out.failed |= !errors.is_empty();
            out.tasks.push(BuildTask { task: format!("{}:{}", t.aspect, t.name), env: t.env.clone(), skipped: t.skipped.clone(), errors });
        }
        Ok(out)
    }

    /// What `bitx build` builds, before anything builds: `ids` and patterns matched against the workspace's
    /// components (a name matching none is bit-core's error, unchanged); without ids, what the last build built with
    /// `--reuse-capsules`, else the new and modified components with their dependents, else (`unmodified`) every one.
    pub fn select(&self, ids: &[String], unmodified: bool) -> anyhow::Result<BuildSelection> {
        let ws = self.workspace.core();
        bit_core::progress::mark("build: selecting the components");
        if ids.is_empty() && bit_core::build_pipeline::reusing() {
            return Ok(BuildSelection::Ids(bit_core::build_pipeline::last_build_ids(ws)?.iter().map(|id| id.to_string()).collect()));
        }
        if ids.is_empty() && !unmodified {
            let selection: Vec<String> = bit_core::compile::build_selection(ws)?.iter().map(|id| id.to_string()).collect();
            return Ok(if selection.is_empty() { BuildSelection::NothingChanged } else { BuildSelection::Ids(selection) });
        }
        if ids.is_empty() {
            return Ok(BuildSelection::Ids(Vec::new()));
        }
        let bitmap = ws.bitmap()?;
        // (the workspace's components: a soft-removed one has nothing to build - legacy's getAllIdsAvailableOnLane)
        let available: Vec<bit_core::workspace::BitMapEntry> = bitmap.available_on_lane().cloned().collect();
        let mut matched: Vec<String> = Vec::new();
        for i in ids {
            let found = bit_core::deprecation::matching_any(ws, &available, i)?;
            if found.is_empty() {
                if bit_core::pattern::is_pattern(i) {
                    return Ok(BuildSelection::NoMatch(i.clone()));
                }
                anyhow::bail!("component \"{i}\" was not found in the workspace");
            }
            matched.extend(found.into_iter().map(|id| id.to_string()));
        }
        matched.dedup();
        Ok(BuildSelection::Ids(matched))
    }

    /// How `bitx build` builds the selected components (`ids` empty: every one): each by its core env, its own build
    /// script or the env pipeline; or nothing to build.
    pub fn plan(&self, ids: &[String]) -> anyhow::Result<BuildPlan> {
        let ws = self.workspace.core();
        let bitmap = ws.bitmap()?;
        // the workspace's components (legacy's getAllIdsAvailableOnLane): a soft-removed one (`bitx delete`, its files
        // gone) isn't built - its capsule would have no dist for the others' previews to load
        let selected: Vec<bit_core::workspace::BitMapEntry> = bitmap
            .available_on_lane()
            .filter(|e| ids.is_empty() || ids.iter().any(|i| e.id().to_string() == *i || e.name() == i.as_str() || e.id().to_string().ends_with(&format!("/{i}"))))
            .cloned()
            .collect();
        // crates, Python projects, Java modules: each built on its own by its core env (wheel, jar, cargo build)
        let core_env = |e: &bit_core::workspace::BitMapEntry| bit_core::core_envs::for_dir(&ws.root, &ws.root.join(e.root_dir()));
        let (core, js): (Vec<&bit_core::workspace::BitMapEntry>, Vec<&bit_core::workspace::BitMapEntry>) = selected.iter().partition(|e| core_env(e).is_some());
        let core: Vec<CoreBuild> = bit_core::core_envs::all()
            .into_iter()
            .map(|env| CoreBuild {
                env,
                env_id: bit_core::core_envs::env_id(env.toolchain()),
                dirs: core.iter().filter(|e| core_env(e).is_some_and(|c| c.toolchain() == env.toolchain())).map(|e| (e.root_dir().to_string(), e.name().to_string())).collect(),
            })
            .filter(|b| !b.dirs.is_empty())
            .collect();
        // manifest mode: a package with its own build script builds with it, as its repo does; the rest through their
        // envs (and a .bitmap component imported from a manifest-mode repository with its own package.json)
        let (scripted, js): (Vec<&bit_core::workspace::BitMapEntry>, Vec<&bit_core::workspace::BitMapEntry>) = js.into_iter().partition(|e| bit_core::package_script::builds_itself(&ws.root, e.root_dir()));
        // a package that isn't published and has no build script - the repo's own tooling (a build helper, test utils) -
        // has nothing to build, as `pnpm -r build` skips it; a published one without a script builds through its env
        // (and a Java build's workspace-root component - the root pom or Gradle settings, the build logic its modules
        // share - has nothing of its own to build: its modules' builds build with it, and no env pipeline (Bit's
        // runtime) loads for it)
        let java_root = |e: &bit_core::workspace::BitMapEntry| bit_core::workspace::manifest::is_java_root(&ws.root, e.root_dir(), e.main_file());
        let (js, unbuilt): (Vec<&bit_core::workspace::BitMapEntry>, Vec<&bit_core::workspace::BitMapEntry>) = if ws.is_manifest_mode() {
            js.into_iter().partition(|e| {
                !java_root(e)
                    && std::fs::read(ws.root.join(e.root_dir()).join("package.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_none_or(|pj| bit_core::workspace::manifest::publishes(&pj))
            })
        } else {
            js.into_iter().partition(|e| !java_root(e))
        };
        let (java_roots, unbuilt): (Vec<&bit_core::workspace::BitMapEntry>, Vec<&bit_core::workspace::BitMapEntry>) = unbuilt.into_iter().partition(|e| java_root(e));
        let owned = |v: Vec<&bit_core::workspace::BitMapEntry>| v.into_iter().cloned().collect::<Vec<_>>();
        Ok(BuildPlan { core, scripted: owned(scripted), js: owned(js), java_roots: owned(java_roots), unbuilt: owned(unbuilt), selected })
    }

    /// Where `bitx build` puts its output without `--dir`: outside the workspace's own files, as legacy builds in its
    /// capsules (manifest mode: with the other tools' caches - a repo's own build/ folder is often its output or
    /// source).
    pub fn default_out(&self) -> std::path::PathBuf {
        let ws = self.workspace.core();
        if ws.is_manifest_mode() {
            ws.root.join("node_modules").join(".cache").join("bitx").join("build")
        } else {
            bit_core::build_pipeline::capsules_root(ws).join("build")
        }
    }

    /// One core env's build of its components, laid out together in one isolated workspace (what CI and Ripple
    /// build, reusing what the repository compiled), into `out`; each component's outcome to `done` as it finishes.
    pub fn build_core(&self, b: &CoreBuild, out: &Path, done: &mut dyn FnMut(bit_core::core_envs::Built)) -> anyhow::Result<()> {
        b.env.build(self.workspace.core(), &b.dirs, out, done)
    }

    /// How many packages' own scripts [`Pipeline::run_scripts`] runs at once.
    pub fn script_jobs(&self) -> usize {
        bit_core::package_script::jobs()
    }

    /// Packages with their own build script (`dirs`, absolute), each built with it as npm runs it, then its own test
    /// script when it has one (unless `skip_tests`; a failed build skips its test); up to `jobs` at once, a package
    /// after the workspace packages it depends on. Each package's steps go to `done` as it finishes.
    pub fn run_scripts(&self, dirs: &[std::path::PathBuf], jobs: usize, skip_tests: bool, done: impl FnMut(&Path, Vec<ScriptStep>)) {
        let root = self.workspace.core().root.clone();
        let run_package = |dir: &Path| -> Vec<ScriptStep> {
            let mut out = Vec::new();
            let mut steps = vec!["build"];
            if !skip_tests && bit_core::package_script::script(dir, "test").is_some() {
                steps.push("test");
            }
            for step in steps {
                let line = bit_core::package_script::script(dir, step).unwrap_or_default();
                let r = bit_core::package_script::run(&root, dir, step);
                let ok = r.as_ref().is_ok_and(|r| r.ok);
                out.push((step, line, r));
                if !ok {
                    break;
                }
            }
            out
        };
        bit_core::progress::phase("package scripts", dirs.len());
        let mut done = done;
        bit_core::package_script::run_parallel(dirs, jobs, run_package, |dir, results| {
            bit_core::progress::tick();
            done(dir, results)
        });
    }
}

/// A package script's step: `build` or `test`, its script line, and how it ran.
pub type ScriptStep = (&'static str, String, anyhow::Result<bit_core::package_script::ScriptRun>);

/// [`Pipeline::select`]'s answer.
pub enum BuildSelection {
    /// no ids, and no new or modified components
    NothingChanged,
    /// a pattern that matches no component
    NoMatch(String),
    /// the components to build (empty: every one)
    Ids(Vec<String>),
}

/// [`Pipeline::plan`]'s answer: the selected components, by how each builds.
pub struct BuildPlan {
    /// every selected component
    pub selected: Vec<bit_core::workspace::BitMapEntry>,
    /// per core env (in [`bit_core::core_envs::all`]'s order), its components
    pub core: Vec<CoreBuild>,
    /// packages with their own build script
    pub scripted: Vec<bit_core::workspace::BitMapEntry>,
    /// built by the env pipeline
    pub js: Vec<bit_core::workspace::BitMapEntry>,
    /// a Java build's workspace-root component: built with its modules
    pub java_roots: Vec<bit_core::workspace::BitMapEntry>,
    /// not published, no build script: nothing to build
    pub unbuilt: Vec<bit_core::workspace::BitMapEntry>,
}

/// A core env and the components it builds (`(root dir, name)`).
pub struct CoreBuild {
    pub env: &'static dyn bit_core::core_envs::CoreEnv,
    pub env_id: String,
    pub dirs: Vec<(String, String)>,
}

impl Capability for Pipeline {
    const ID: &'static str = "cocycles.build/pipeline";
    const ALIASES: &'static [&'static str] = &["teambit.pipelines/builder"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Pipeline { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("build.run", Self::build);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// sign

/// Signing: building versions recorded in a scope (Ripple's step) and recording their build status, then
/// optionally pushing them. Runs in a bare scope, so it doesn't depend on the workspace.
pub struct Sign {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SignInput {
    /// `scope/name@version` ids to sign
    pub ids: Vec<String>,
    /// the lane the versions are on (`scope/name`)
    pub lane: Option<String>,
    /// export the signed versions to their remote scopes
    pub push: bool,
    /// sign even versions already signed successfully
    pub rebuild: bool,
    /// keep the signed versions in this scope only
    pub save_locally: bool,
    /// sign in the components' original scope
    pub original_scope: bool,
    /// only these tasks
    pub tasks: Vec<String>,
    /// keep the build's workspace
    pub keep_workspace: bool,
    /// reuse the capsules of a previous sign
    pub reuse_capsules: bool,
    /// skip the tasks bitx can't run instead of failing
    pub partial: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Signed {
    /// `id@hash` signed (empty: nothing left to sign)
    pub signed: Vec<String>,
    /// already signed successfully, or skipped
    pub skipped: Vec<String>,
    /// `succeed` or `failed`; absent when nothing was signed
    pub build_status: Option<String>,
    /// the build's error, when it failed
    pub error: Option<String>,
    /// packages published (`name@version`)
    pub published: Vec<String>,
    /// `None`: nothing to sign
    #[serde(skip)]
    pub core: Option<bit_core::sign::SignReport>,
}

impl Sign {
    pub fn sign(&self, input: SignInput, p: &Progress) -> anyhow::Result<Signed> {
        p.step("signing")?;
        let opts = bit_core::sign::SignOptions {
            lane: input.lane,
            push: input.push,
            rebuild: input.rebuild,
            save_locally: input.save_locally,
            original_scope: input.original_scope,
            tasks: input.tasks,
            keep_workspace: input.keep_workspace,
            reuse_capsules: input.reuse_capsules,
            partial: input.partial,
            no_modified_log: false,
        };
        let r = bit_core::sign::sign(&self.host.cwd, &bit_core::remote::Remote::new_at(&self.host.cwd), &input.ids, &opts)?;
        Ok(match r {
            None => Signed { signed: Vec::new(), skipped: Vec::new(), build_status: None, error: None, published: Vec::new(), core: None },
            Some(r) => Signed {
                signed: r.signed.iter().map(|(id, h)| format!("{id}@{h}")).collect(),
                skipped: ids_of(&r.skipped),
                build_status: Some(r.build_status.clone()),
                error: r.error.clone(),
                published: r.published.clone(),
                core: Some(r),
            },
        })
    }
}

impl Capability for Sign {
    const ID: &'static str = "cocycles.build/sign";
    const ALIASES: &'static [&'static str] = &["teambit.scope/sign"];
    type Deps = (Host,);
    type Config = Value;
    fn new((host,): (Arc<Host>,), _: Value) -> Result<Self> {
        Ok(Sign { host })
    }
    fn api(api: &mut Api<Self>) {
        api.sensitive_write("sign.run", Self::sign);
    }
}
