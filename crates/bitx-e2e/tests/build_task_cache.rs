//! The build's slow tasks keep their results between builds (bit-core's task_cache): GeneratePreview's bundles and
//! a teambit.defender/linter task's results, and `bitx lint`'s. The tasks' own code still runs on what changed - the
//! linter on the components that did, the preview on the env's components (their bundles depend on each other) -
//! and the rest gets what the task made for the same inputs before: the same files, the same results. What depends
//! on every component (a linter's totals, which decide whether a component's output is an error or a warning) is
//! recomputed over all of them. A cached run reports exactly what an uncached one (`BITX_TASK_CACHE=0`) does.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const R: &str = "cache-scope";
const NO_CACHE: &[(&str, &str)] = &[("BITX_TASK_CACHE", "0")];

/// workspace.jsonc's `teambit.workspace/workspace` gets the key `key` set to `val` (put first: a later one
/// already there isn't).
fn set_workspace_key(h: &Helper, key: &str, val: serde_json::Value) {
    let text = h.read("workspace.jsonc");
    let at = "\"teambit.workspace/workspace\": {";
    let i = text.find(at).expect("workspace.jsonc has teambit.workspace/workspace") + at.len();
    h.write("workspace.jsonc", &format!("{}\n    \"{key}\": {val},{}", &text[..i], &text[i..]));
}

/// `h` with compile reuse on (opt-in: workspace.jsonc's `compileCache`) - this file's cases cover it.
fn compile_cache_on(h: Helper) -> Helper {
    set_workspace_key(&h, "compileCache", json!(true));
    h
}

/// `h` with test reuse on (opt-in: workspace.jsonc's `testCache`) - this file's tester cases cover it.
fn test_cache_on(h: Helper) -> Helper {
    set_workspace_key(&h, "testCache", json!(true));
    h
}

/// Every file under `dir` (relative path → bytes).
fn files_under(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, rel: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let r = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &format!("{r}/"), out);
            } else {
                out.insert(r, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

/// A build's preview output for `comp`: its `artifacts/preview` files and its dist's preview link file
/// (`preview-<timestamp>.js`, whose name legacy stamps with the build process's start).
fn preview_output(h: &Helper, comp: &str) -> BTreeMap<String, Vec<u8>> {
    let mut out: BTreeMap<String, Vec<u8>> = files_under(&h.path(&format!("build/{comp}/artifacts/preview"))).into_iter().map(|(k, v)| (format!("artifacts/preview/{k}"), v)).collect();
    for (k, v) in files_under(&h.path(&format!("build/{comp}/dist"))) {
        if k.starts_with("preview-") {
            out.insert(format!("dist/{k}"), v);
        }
    }
    assert!(out.keys().any(|k| k.starts_with("artifacts/preview/")), "no preview bundle for {comp}: {:?}", out.keys().collect::<Vec<_>>());
    out
}

/// The output with each build's link-file timestamp (`preview-<digits>`, and the bundler's `preview_<digits>_…`
/// identifier for the module) as `<ts>`: two uncached builds differ in it only.
fn without_timestamps(files: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, String> {
    let norm = |s: &str| {
        let mut out = String::new();
        let mut rest = s;
        while let Some(at) = rest.find("preview") {
            out.push_str(&rest[..at + "preview".len()]);
            rest = &rest[at + "preview".len()..];
            let Some(sep) = rest.chars().next().filter(|c| *c == '-' || *c == '_') else { continue };
            out.push(sep);
            rest = &rest[1..];
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits >= 10 {
                out.push_str("<ts>");
                rest = &rest[digits..];
            }
        }
        out.push_str(rest);
        out
    };
    files.iter().map(|(k, v)| (norm(k), norm(&String::from_utf8_lossy(v)))).collect()
}

/// [`without_timestamps`], and webpack's module ids renumbered by first appearance. Two uncached builds' bundles
/// differ in more than the timestamp now and then: webpack's deterministic module ids hash each module's name into a
/// 3-digit space, and the entry module's name has the link file's timestamp - when its id collides with another
/// module's, one of them moves (about 0.2% of builds for comp1's three modules). What the cache promises is the first
/// build's bytes; what an uncached build writes is the same bundle up to these.
fn without_build_variance(files: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, String> {
    without_timestamps(files).into_iter().map(|(k, v)| (k, renumber_module_ids(&v))).collect()
}

/// A bundle with each webpack module id (a `{123(`/`,123(` module key, a `__webpack_require__(123)` call) as `<mN>`,
/// N its order of first appearance.
fn renumber_module_ids(js: &str) -> String {
    let b = js.as_bytes();
    let mut ids: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() || (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'$')) {
            out.push(js[i..].chars().next().unwrap());
            i += js[i..].chars().next().unwrap().len_utf8();
            continue;
        }
        let end = i + b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        let (prev, next) = (if i > 0 { b[i - 1] } else { 0 }, b.get(end).copied().unwrap_or(0));
        let key = (prev == b'{' || prev == b',') && next == b'(';
        let call = prev == b'(' && next == b')' && js[..i - 1].trim_end_matches(|c: char| c.is_ascii_digit()).ends_with("__webpack_require__");
        let digits = &js[i..end];
        if key || call {
            let n = ids.iter().position(|x| x == digits).unwrap_or_else(|| {
                ids.push(digits.to_string());
                ids.len() - 1
            });
            out.push_str(&format!("<m{n}>"));
        } else {
            out.push_str(digits);
        }
        i = end;
    }
    out
}

#[test]
fn module_ids_are_renumbered_by_first_appearance() {
    let a = "var __webpack_modules__={263(module2,e,__webpack_require__2){const c=__webpack_require__2(804)},804(m){m.x=10}};__webpack_require__(263)";
    let b = "var __webpack_modules__={263(module2,e,__webpack_require__2){const c=__webpack_require__2(127)},127(m){m.x=10}};__webpack_require__(263)";
    assert_eq!(renumber_module_ids(a), renumber_module_ids(b));
    assert!(renumber_module_ids(a).contains("m.x=10"), "other numbers stay");
    assert_ne!(renumber_module_ids(a), renumber_module_ids(&a.replace("m.x=10", "m.x=11")));
}

/// The build's own reuse line of `task` (not the dependencies' compile's, marked `[dependency]`).
pub(crate) fn reused(out: &str, task: &str) -> Option<String> {
    let start = format!("bitx: {task} reused its cached results for ");
    out.lines().find(|l| l.starts_with(&start)).map(String::from)
}

/// [`reused`] for one env's task: `env`'s line (a task of the same name in two envs has a line for each).
fn reused_in(out: &str, task: &str, env: &str) -> Option<String> {
    let start = format!("bitx: {task} reused its cached results for ");
    out.lines().find(|l| l.starts_with(&start) && l.ends_with(&format!("({env})"))).map(String::from)
}

/// comp1 -> comp2 on the node env, each with a composition (its preview bundles the component's code).
fn preview_ws() -> Helper {
    let h = compile_cache_on(Helper::with_remote(R));
    h.populate_in(R, 2);
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/{c}.composition.js"), &format!("const comp = require('./index');\nexport const Basic = () => comp();\n"));
    }
    h.bit("install");
    h
}

#[test]
fn a_second_build_reuses_the_preview_bundles_byte_for_byte() {
    let h = preview_ws();
    let first = h.bit("build --dir build");
    assert!(first.contains("GeneratePreview") && reused(&first, "GeneratePreview").is_none(), "{first}");
    let cold = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];

    let second = h.bit("build --dir build");
    assert_eq!(reused(&second, "GeneratePreview").as_deref(), Some(&*format!("bitx: GeneratePreview reused its cached results for 2 of 2 components (teambit.harmony/node)")), "{second}");
    let warm = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];
    assert_eq!(warm, cold, "the reused bundles are the files the first build wrote");

    // and what an uncached build writes, up to legacy's own build-to-build variance (its link-file timestamp and the
    // module ids webpack derives from it)
    let uncached = h.run_with("build --dir build", NO_CACHE);
    assert!(uncached.ok && reused(&uncached.out, "GeneratePreview").is_none(), "{}", uncached.out);
    for (i, c) in ["comp1", "comp2"].iter().enumerate() {
        assert_eq!(without_build_variance(&preview_output(&h, c)), without_build_variance(&cold[i]), "{c}");
    }
}

#[test]
fn changing_a_file_invalidates_the_envs_preview_bundles() {
    let h = preview_ws();
    h.bit("build --dir build");
    let bundle = |c: &str| preview_output(&h, c).into_iter().filter(|(k, _)| k.starts_with("artifacts/")).map(|(_, v)| String::from_utf8_lossy(&v).to_string()).collect::<String>();
    // a component's bundle depends on the others compiled with it (the exports the bundler mangles, its chunks): one
    // component changing bundles the env's components again, as an uncached build does
    h.write("comp1/index.js", "const comp2 = require('@cache-scope/comp2');\nmodule.exports = () => 'comp1 changed and ' + comp2();\n");
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
    assert!(bundle("comp1").contains("comp1 changed"), "comp1's bundle was made from its new code");
    let rebuilt = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];
    // and those bundles are what the next build reuses
    let again = h.bit("build --dir build");
    assert!(reused(&again, "GeneratePreview").is_some_and(|l| l.contains("2 of 2")), "{again}");
    assert_eq!([preview_output(&h, "comp1"), preview_output(&h, "comp2")], rebuilt);

    // a dependency changing (its dist is an input of its dependents' bundles) does too
    h.write("comp2/index.js", "module.exports = () => 'comp2 changed';\n");
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
    assert!(bundle("comp1").contains("comp2 changed") && bundle("comp2").contains("comp2 changed"));
}

// ---------------------------------------------------------------- a teambit.defender/linter task in the build

/// A stand-in env whose build lints (a LinterTask: the run's totals decide whether a component's output is an error
/// or a warning), logging the components each lint run gets, and writing what the task gave each component. Its
/// results name each file at its path in the capsule, as ESLint's do.
pub(crate) const LINT_ENV: &str = r#"// @ts-nocheck
import * as fs from 'fs';
import * as path from 'path';

/** ComponentMap's shape, as the linter reads it */
class ComponentsDirMap {
  constructor(hashMap) {
    this.hashMap = hashMap;
  }
  get components() {
    return [...this.hashMap.values()].map(([c]) => c);
  }
  get(component) {
    return this.hashMap.get(component.id.toString());
  }
  toArray() {
    return [...this.hashMap.values()];
  }
}

class StandInLinter {
  id = 'stand-in-linter';
  async lint(context) {
    const comps = context.componentsDirMap.components;
    fs.appendFileSync(path.join(process.cwd(), 'lint-runs.log'), comps.map((c) => c.id.toStringWithoutVersion()).sort().join(',') + '\n');
    const results = comps.map((c) => {
      const capsule = context.capsuleNetwork.graphCapsules.getCapsule(c.id);
      const src = fs.readFileSync(path.join(capsule.path, 'index.js'), 'utf8');
      const e = src.includes('LINT_ERROR') ? 1 : 0;
      const w = src.includes('LINT_WARNING') ? 1 : 0;
      return { component: c, output: `${c.id.toStringWithoutVersion()}: ${e} error(s), ${w} warning(s)`, totalErrorCount: e, totalFatalErrorCount: 0, totalFixableErrorCount: 0, totalFixableWarningCount: 0, totalWarningCount: w, isClean: !e && !w, results: [{ filePath: path.join(capsule.path, 'index.js'), errorCount: e, warningCount: w }] };
    });
    const sum = (k) => results.reduce((s, r) => s + r[k], 0);
    const count = (k) => results.filter((r) => r[k]).length;
    return {
      results,
      totalErrorCount: sum('totalErrorCount'), totalFatalErrorCount: 0, totalFixableErrorCount: 0, totalFixableWarningCount: 0, totalWarningCount: sum('totalWarningCount'),
      totalComponentsWithErrorCount: count('totalErrorCount'), totalComponentsWithFatalErrorCount: 0, totalComponentsWithFixableErrorCount: 0, totalComponentsWithFixableWarningCount: 0, totalComponentsWithWarningCount: count('totalWarningCount'),
      isClean: results.every((r) => r.isClean), errors: [],
    };
  }
}

/** @teambit/defender.linter-task's LinterTask */
class StandInLint {
  aspectId = 'teambit.defender/linter';
  name = 'StandInLint';
  description = 'lints with the stand-in linter';
  linter = new StandInLinter();
  async execute(context) {
    const capsules = [...context.capsuleNetwork.originalSeedersCapsules];
    const componentsDirMap = new ComponentsDirMap(new Map(capsules.map((c) => [c.component.id.toString(), [c.component, path.relative(context.capsuleNetwork.capsulesRootDir, c.path)]])));
    const linterContext = Object.assign(context, { rootDir: context.capsuleNetwork.capsulesRootDir, componentsDirMap });
    const results = await this.linter.lint(linterContext, context);
    const componentsResults = results.results.map((r) => {
      let errors = [];
      let warnings = [];
      if (results.totalErrorCount || results.totalFatalErrorCount) errors = [r.output];
      else if (results.totalWarningCount) warnings = [r.output];
      return { component: r.component, metadata: { output: r.output, results: r.results }, errors, warnings };
    });
    for (const r of componentsResults) {
      const dir = path.join(context.capsuleNetwork.graphCapsules.getCapsule(r.component.id).path, 'artifacts', 'lint');
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, 'report.json'), JSON.stringify({ errors: r.errors, warnings: r.warnings, metadata: r.metadata }));
    }
    return { componentsResults };
  }
}

export class LintEnv {
  name = 'lint-env';
  build() {
    return { compute: () => [new StandInLint()] };
  }
}

export default new LintEnv();
"#;

/// comp1 (a lint warning) and comp2 (clean), independent, on the lint env.
fn lint_build_ws() -> Helper {
    let h = compile_cache_on(Helper::with_remote(R));
    h.write("lint-env/lint-env.bit-env.ts", LINT_ENV);
    h.write("lint-env/index.ts", "export { LintEnv } from './lint-env.bit-env';\n");
    h.bit("add lint-env");
    h.bit("env set lint-env teambit.envs/env");
    h.write("comp1/index.js", "// LINT_WARNING\nmodule.exports = () => 'comp1';\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/lint-env"));
    h.bit(&format!("env set comp2 {R}/lint-env"));
    h.bit("install");
    h
}

/// What the lint task gave each component in the last build (its report in the build's capsules: the capsules root
/// of the case's workspace built last, when it moved).
fn lint_reports(h: &Helper) -> BTreeMap<String, Value> {
    let caches = h.root.join("home").join(if cfg!(windows) { "AppData/Local" } else { "Library/Caches" }).join("bitx").join("capsules");
    let written = |root: &Path| fs::metadata(root.join("comp1/artifacts/lint/report.json")).and_then(|m| m.modified()).ok();
    let root = fs::read_dir(&caches).unwrap().flatten().map(|e| e.path()).filter(|p| written(p).is_some()).max_by_key(|p| written(p)).unwrap();
    ["comp1", "comp2"].iter().map(|c| (c.to_string(), serde_json::from_slice(&fs::read(root.join(c).join("artifacts/lint/report.json")).unwrap()).unwrap())).collect()
}

fn lint_runs(h: &Helper) -> Vec<String> {
    fs::read_to_string(h.path("lint-runs.log")).unwrap_or_default().lines().map(String::from).collect()
}

#[test]
fn a_build_lints_only_the_components_that_changed_and_reports_what_an_uncached_lint_does() {
    let h = lint_build_ws();
    let first = h.run("build --dir build");
    assert_eq!(lint_runs(&h), [format!("{R}/comp1,{R}/comp2")], "{}", first.out);
    let cold = lint_reports(&h);
    assert_eq!(cold["comp1"]["warnings"], json!([format!("{R}/comp1: 0 error(s), 1 warning(s)")]), "{cold:?}");

    // nothing changed: the linter doesn't run, the task gives every component the same result
    let second = h.run("build --dir build");
    assert_eq!(lint_runs(&h).len(), 1, "the linter ran again: {}", second.out);
    assert!(reused(&second.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")), "{}", second.out);
    assert_eq!(lint_reports(&h), cold);

    // comp2 gets a lint error: only comp2 is linted, and comp1's cached warning becomes an error of the task, as the
    // run's totals now have an error - as an uncached build reports it
    h.write("comp2/index.js", "// LINT_ERROR\nmodule.exports = () => 'comp2';\n");
    let third = h.run("build --dir build");
    assert_eq!(lint_runs(&h).last().map(String::as_str), Some(&*format!("{R}/comp2")), "{}", third.out);
    let cached = lint_reports(&h);
    assert_eq!(cached["comp1"]["errors"], json!([format!("{R}/comp1: 0 error(s), 1 warning(s)")]), "{cached:?}");
    let uncached = h.run_with("build --dir build", NO_CACHE);
    assert_eq!(lint_runs(&h).last().map(String::as_str), Some(&*format!("{R}/comp1,{R}/comp2")), "{}", uncached.out);
    assert_eq!(lint_reports(&h), cached, "the cached build's lint results are an uncached build's");
    assert_eq!(third.ok, uncached.ok);
}

/// The version in each component's package.json (`node_modules/<package>/package.json`, what its capsule gets).
fn package_version(h: &Helper, comp: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("node_modules/@{R}/{comp}/package.json"))).unwrap();
    pj["version"].as_str().unwrap_or_default().to_string()
}

/// A build at other inputs doesn't evict the entries before it: a change and its revert (another branch and back)
/// reuse what the first build made. And a version bump of the components - a tag of comp1 and comp2, their versions
/// and their dependencies' - still reuses the linter's results (a lint result doesn't depend on a version), as an
/// uncached build reports them. (The env's own version is in the key: a new env version lints again.)
#[test]
fn lint_results_survive_a_revert_and_a_version_bump() {
    let h = lint_build_ws();
    h.bit("tag -m initial --skip-build");
    h.run("build -u --dir build");
    let cold = lint_reports(&h);
    h.write("comp2/index.js", "// LINT_ERROR\nmodule.exports = () => 'comp2';\n");
    h.run("build -u --dir build");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    let reverted = h.run("build -u --dir build");
    assert_eq!(lint_runs(&h).len(), 2, "the revert linted again: {:?}\n{}", lint_runs(&h), reverted.out);
    assert!(reused(&reverted.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")), "{}", reverted.out);
    assert_eq!(lint_reports(&h), cold);

    let before = package_version(&h, "comp1");
    h.bit("tag comp1 comp2 --unmodified -m bump --skip-build");
    assert_ne!(package_version(&h, "comp1"), before, "the tag gave the package a new version");
    let bumped = h.run("build -u --dir build");
    assert_eq!(lint_runs(&h).len(), 2, "the version bump linted again: {:?}\n{}", lint_runs(&h), bumped.out);
    assert!(reused(&bumped.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")), "{}", bumped.out);
    let cached = lint_reports(&h);
    let uncached = h.run_with("build -u --dir build", NO_CACHE);
    assert!(uncached.ok == bumped.ok && lint_runs(&h).len() == 3, "{}", uncached.out);
    assert_eq!(lint_reports(&h), cached, "the reused results are an uncached build's");
}

/// A preview bundle embeds its component's id with its version: a version bump bundles again, and a change and its
/// revert reuse the first build's bundles.
#[test]
fn preview_bundles_survive_a_revert_but_not_a_version_bump() {
    let h = preview_ws();
    h.bit("build -u --dir build");
    let cold = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];
    let original = h.read("comp2/index.js");
    h.write("comp2/index.js", "module.exports = () => 'comp2 on another branch';\n");
    h.bit("build -u --dir build");
    h.write("comp2/index.js", &original);
    let reverted = h.bit("build -u --dir build");
    assert!(reused(&reverted, "GeneratePreview").is_some_and(|l| l.contains("2 of 2")), "{reverted}");
    assert_eq!([preview_output(&h, "comp1"), preview_output(&h, "comp2")], cold);

    h.bit("tag -m bump --skip-build");
    let bumped = h.bit("build -u --dir build");
    assert!(reused(&bumped, "GeneratePreview").is_none(), "a version bump reused the bundles: {bumped}");
}

/// `BITX_TASK_CACHE_DIR` keeps the cache there, and a workspace moved to another path (another CI checkout path)
/// with the same cache dir reuses the lint results - their paths in the new capsules - as an uncached build there
/// reports them.
#[test]
fn a_moved_workspace_sharing_the_cache_dir_reuses_its_lint_results() {
    let h = lint_build_ws();
    let dir = h.root.join("task-cache");
    let shared = [("BITX_TASK_CACHE_DIR", dir.to_str().unwrap())];
    h.run_with("build -u --dir build", &shared);
    assert!(dir.join("build").is_dir(), "no entries in BITX_TASK_CACHE_DIR");
    assert!(!h.root.join("home/.bitx/cache/tasks").exists(), "the default cache dir was used too");
    // (as a checkout at another path is installed there: the install records its root)
    let moved = h.move_to("moved");
    moved.bit("install");
    let out = moved.run_with("build -u --dir build", &shared);
    assert!(reused(&out.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")), "{}", out.out);
    assert_eq!(lint_runs(&moved).len(), 1, "the moved workspace linted again: {}", out.out);
    let cached = lint_reports(&moved);
    assert!(cached["comp1"]["metadata"]["results"][0]["filePath"].as_str().is_some_and(|p| !p.contains(&*h.ws.to_string_lossy())), "{cached:?}");
    moved.run_with("build -u --dir build", &[("BITX_TASK_CACHE", "0"), shared[0]]);
    assert_eq!(lint_reports(&moved), cached, "the reused results are an uncached build's in the moved workspace");
}

/// `build --no-cache` runs every task, as `BITX_TASK_CACHE=0`, and stores nothing.
#[test]
fn build_no_cache_reuses_nothing() {
    let h = lint_build_ws();
    let out = h.run("build -u --dir build --no-cache");
    assert!(out.ok, "{}", out.out);
    assert!(!h.root.join("home/.bitx/cache/tasks").exists(), "--no-cache stored results");
    h.run("build -u --dir build");
    let again = h.run("build -u --dir build --no-cache");
    assert!(reused(&again.out, "StandInLint").is_none(), "{}", again.out);
    assert_eq!(lint_runs(&h).len(), 3);
}

/// A task skipped after the task it depends on failed is skipped, never served from the cache: here a linter that
/// runs after the compile (`dependencies`), the compile failing on a file outside every key.
#[test]
fn a_task_skipped_after_a_failed_compile_is_never_served_from_the_cache() {
    let h = test_cache_on(compile_cache_on(Helper::with_remote(R)));
    let compile = r#"/** a compile copying index.js to dist, failing every component while FAIL_COMPILE is in the workspace */
class FlakyCompile {
  aspectId = 'teambit.compilation/compiler';
  name = 'FlakyCompile';
  description = 'copies, or fails';
  async execute(context) {
    const fail = fs.existsSync(path.join(process.cwd(), 'FAIL_COMPILE'));
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c) => {
      if (fail) return { component: c.component, errors: ['the compile failed'] };
      fs.mkdirSync(path.join(c.path, 'dist'), { recursive: true });
      fs.copyFileSync(path.join(c.path, 'index.js'), path.join(c.path, 'dist', 'index.js'));
      return { component: c.component };
    });
    return { componentsResults };
  }
}

/** a tester logging the components each run gets, every test passing */
class StandInTester {
  id = 'stand-in-tester';
  async test(context) {
    const comps = context.patterns.toArray().map(([c]) => c);
    fs.appendFileSync(path.join(process.cwd(), 'test-runs.log'), comps.map((c) => c.id.toStringWithoutVersion()).sort().join(',') + '\n');
    return { components: comps.map((c) => ({ componentId: c.id, results: { testFiles: [{ file: 'index.spec.js', tests: [{ ancestor: [], name: 'runs', status: 'passed' }], pass: 1, failed: 0, pending: 0 }], success: true }, errors: [] })) };
  }
}

/** @teambit/tester's TesterTask: the env's tester on the components' spec files, after the compile */
class StandInTest {
  aspectId = 'teambit.defender/tester';
  name = 'StandInTest';
  description = 'tests with the stand-in tester';
  dependencies = ['teambit.compilation/compiler'];
  async execute(context) {
    const capsules = [...context.capsuleNetwork.originalSeedersCapsules];
    const patterns = new ComponentsDirMap(new Map(capsules.map((c) => [c.component.id.toString(), [c.component, { componentDir: c.path, paths: [{ path: path.join(c.path, 'index.js'), relative: 'index.js' }] }]])));
    const results = await context.env.getTester().test(Object.assign(context, { patterns, components: capsules.map((c) => c.component) }));
    return { componentsResults: results.components.map((r) => ({ component: capsules.find((c) => c.component.id.toString() === r.componentId.toString()).component, metadata: { tests: r.results } })) };
  }
}

export class LintEnv {
  tester() {
    return () => new StandInTester();
  }"#;
    let env = LINT_ENV
        .replace("export class LintEnv {", compile)
        .replace("  name = 'StandInLint';\n", "  name = 'StandInLint';\n  dependencies = ['teambit.compilation/compiler'];\n")
        .replace("[new StandInLint()]", "[new FlakyCompile(), new StandInLint(), new StandInTest()]");
    h.write("lint-env/lint-env.bit-env.ts", &env);
    h.write("lint-env/index.ts", "export { LintEnv } from './lint-env.bit-env';\n");
    h.bit("add lint-env");
    h.bit("env set lint-env teambit.envs/env");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/lint-env"));
    h.bit(&format!("env set comp2 {R}/lint-env"));
    h.bit("install");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let test_runs = || fs::read_to_string(h.path("test-runs.log")).unwrap_or_default().lines().count();
    let first = h.run_with("build -u --dir build", &all);
    assert!(first.ok && lint_runs(&h).len() == 1 && test_runs() == 1, "{}", first.out);
    let second = h.run_with("build -u --dir build", &all);
    assert!(second.ok && reused(&second.out, "StandInTest").is_some_and(|l| l.contains("2 of 2")) && test_runs() == 1, "the tests ran again: {}", second.out);
    h.write("FAIL_COMPILE", "");
    let failed = h.run_with("build -u --dir build", &all);
    assert!(!failed.ok, "{}", failed.out);
    for (task, kind) in [("StandInLint", "Linter"), ("StandInTest", "Tester")] {
        assert!(reused(&failed.out, task).is_none(), "the skipped {task} was served from the cache: {}", failed.out);
        assert!(failed.out.lines().any(|l| l.contains(&format!("[{kind}: {task}]")) && l.contains("not run: a task it depends on failed")), "{task} wasn't skipped: {}", failed.out);
    }
    assert_eq!((lint_runs(&h).len(), test_runs()), (1, 1));
    h.remove("FAIL_COMPILE");
    let fixed = h.run_with("build -u --dir build", &all);
    assert!(fixed.ok && reused(&fixed.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")) && reused(&fixed.out, "StandInTest").is_some_and(|l| l.contains("2 of 2")), "{}", fixed.out);
}

// ---------------------------------------------------------------- the env's tester in the build

/// A spec of `comp` (Jest, the node env's tester) appending the component's name to the case's test-runs.log, and
/// failing when `fail`.
fn jest_spec(h: &Helper, comp: &str, fail: bool) -> String {
    let log = h.path("test-runs.log").to_string_lossy().replace('\\', "/");
    let expect = if fail { "expect(comp()).toBe('something else')" } else { "expect(typeof comp()).toBe('string')" };
    format!("const fs = require('fs');\nconst comp = require('./index');\ndescribe('{comp}', () => {{\n  it('runs', () => {{\n    fs.appendFileSync('{log}', '{comp}\\n');\n    {expect};\n  }});\n}});\n")
}

/// comp1 -> comp2 on the node env, each with a Jest spec, test reuse on.
fn tester_ws() -> Helper {
    let h = test_cache_on(compile_cache_on(Helper::with_remote(R)));
    h.populate_in(R, 2);
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/{c}.spec.js"), &jest_spec(&h, c, false));
    }
    h.bit("install");
    h
}

/// The components whose tests ran, run after run.
fn test_runs(h: &Helper) -> Vec<String> {
    let mut runs: Vec<String> = fs::read_to_string(h.path("test-runs.log")).unwrap_or_default().lines().map(String::from).collect();
    runs.sort();
    runs
}

/// A build's junit report of `comp` without its run's timestamp and its tests' durations (they differ between any
/// two runs).
fn junit(h: &Helper, comp: &str) -> String {
    let xml = fs::read_to_string(h.path(&format!("build/{comp}/artifacts/__bit_junit.xml"))).unwrap_or_else(|e| panic!("no junit report for {comp}: {e}"));
    let mut out = String::new();
    let mut rest = xml.as_str();
    while let Some(at) = rest.find('t') {
        let attr = ["timestamp=\"", "time=\""].iter().find(|a| rest[at..].starts_with(**a));
        out.push_str(&rest[..at]);
        match attr {
            Some(a) => {
                let value_end = rest[at + a.len()..].find('"').map(|e| at + a.len() + e + 1).unwrap_or(rest.len());
                out.push_str(&format!("{a}<t>\""));
                rest = &rest[value_end..];
            }
            None => {
                out.push('t');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    // a test's `time` is left out when it took 0 ms (legacy's writer skips a falsy duration): whether it's there
    // differs between runs too
    out.replace(" time=\"<t>\"", "")
}

/// The tester task's lines of a build's report (`BITX_BUILD_OUTPUT=all`), without their durations.
fn tester_rows(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| l.contains("[Tester: "))
        .map(|l| l.rsplit_once(" · ").map(|(a, _)| a).unwrap_or(l))
        .map(|l| l.rsplit_once(" successfully in ").map(|(a, _)| a).unwrap_or(l).trim().to_string())
        .collect()
}

/// The env's tester (Jest) tests only the components whose tests' inputs changed - their capsule, the capsules they
/// reach - and the rest get the results it gave them before, its junit reports written by legacy's task from them:
/// what an uncached build reports. A change and its revert, and a version bump, reuse them too.
#[test]
fn a_build_tests_only_the_components_whose_inputs_changed_as_an_uncached_build_reports() {
    let h = tester_ws();
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && test_runs(&h) == ["comp1", "comp2"], "{:?}\n{}", test_runs(&h), cold.out);
    let cold_junit = [junit(&h, "comp1"), junit(&h, "comp2")];
    assert!(cold_junit[0].contains(&format!("{R}/comp1")) && cold_junit[0].contains("runs"), "{}", cold_junit[0]);

    let warm = h.run_with("build -u --dir build", &all);
    assert!(reused(&warm.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "{}", warm.out);
    assert_eq!(test_runs(&h).len(), 2, "the tests ran again: {}", warm.out);
    assert_eq!([junit(&h, "comp1"), junit(&h, "comp2")], cold_junit, "legacy's junit reports of the reused results");
    assert_eq!(tester_rows(&warm.out), tester_rows(&cold.out));

    // comp1 changes: only its tests run (comp2 doesn't reach it); comp2 changes: both (comp1 reaches comp2)
    let comp1 = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{comp1}\n// changed\n"));
    let leaf = h.run_with("build -u --dir build", &all);
    assert!(reused(&leaf.out, "JestTest").is_some_and(|l| l.contains("1 of 2")), "{}", leaf.out);
    assert_eq!(test_runs(&h), ["comp1", "comp1", "comp2"]);
    let comp2 = h.read("comp2/index.js");
    h.write("comp2/index.js", &format!("{comp2}\n// changed\n"));
    let dep = h.run_with("build -u --dir build", &all);
    assert!(reused(&dep.out, "JestTest").is_none(), "{}", dep.out);
    assert_eq!(test_runs(&h).len(), 5);
    let cached = [junit(&h, "comp1"), junit(&h, "comp2")];
    let uncached = h.run_with("build -u --dir build", &[all[0], ("BITX_TASK_CACHE", "0")]);
    assert_eq!([junit(&h, "comp1"), junit(&h, "comp2")], cached);
    assert_eq!(tester_rows(&uncached.out), tester_rows(&dep.out));

    // back to the first state (another branch and back): its results are still there; then a version bump
    h.write("comp1/index.js", &comp1);
    h.write("comp2/index.js", &comp2);
    let reverted = h.run_with("build -u --dir build", &all);
    assert!(reused(&reverted.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "{}", reverted.out);
    h.bit("tag -m bump --skip-build");
    let bumped = h.run_with("build -u --dir build", &all);
    assert!(reused(&bumped.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "a version bump tested again: {}", bumped.out);
    // (5 before the uncached build, which ran both)
    assert_eq!(test_runs(&h).len(), 7, "{:?}", test_runs(&h));
    // the junit report names the component at its new version, as legacy's writes it
    assert!(junit(&h, "comp1").contains(&format!("{R}/comp1@0.0.1")), "{}", junit(&h, "comp1"));
}

/// A failed test is never kept: every build runs it again and reports it as an uncached build does, while the
/// component whose tests passed is reused.
#[test]
fn a_failed_test_is_never_served_from_the_cache() {
    let h = tester_ws();
    let all = [("BITX_BUILD_OUTPUT", "all")];
    h.write("comp2/comp2.spec.js", &jest_spec(&h, "comp2", true));
    let first = h.run_with("build -u --dir build", &all);
    assert!(!first.ok, "{}", first.out);
    let second = h.run_with("build -u --dir build", &all);
    assert!(!second.ok, "{}", second.out);
    assert!(reused(&second.out, "JestTest").is_some_and(|l| l.contains("1 of 2")), "{}", second.out);
    assert_eq!(test_runs(&h), ["comp1", "comp2", "comp2"], "the failed test didn't run again");
    let cached = [junit(&h, "comp1"), junit(&h, "comp2")];
    let uncached = h.run_with("build -u --dir build", &[all[0], ("BITX_TASK_CACHE", "0")]);
    assert!(!uncached.ok);
    assert_eq!(tester_rows(&second.out), tester_rows(&uncached.out));
    assert_eq!([junit(&h, "comp1"), junit(&h, "comp2")], cached, "the cached build's junit reports are an uncached build's");
}

/// The TypeScript pre-build writes every capsule's tsconfig at once, and whether it found a dependency's by the time
/// it wrote its dependent's is a race: it references `<dep>` or `<dep>/tsconfig.json` (CI saw both). The dependent's
/// capsule - its tests' key - is the same either way: a build that changed nothing reuses them. (A preload delays the
/// pre-build's check, so on the second build it always finds the dependency's tsconfig.)
#[test]
fn a_dependents_tests_are_reused_whichever_way_the_pre_builds_tsconfig_race_went() {
    let h = tester_ws();
    // (the preload in both builds - the environment is an input of every key - delaying only once `delay.on` is there)
    let delayed = h.path("delayed.log").to_string_lossy().replace('\\', "/");
    let on = h.path("delay.on").to_string_lossy().replace('\\', "/");
    h.write(
        "delay-tsconfig-check.cjs",
        &format!(
            "const fs = require('fs');\nconst access = fs.access;\nfs.access = function (p, ...rest) {{\n  if (fs.existsSync('{on}') && typeof p === 'string' && /capsules[\\\\/][^\\\\/]+[\\\\/]comp\\d[\\\\/]tsconfig\\.json$/.test(p)) {{\n    fs.appendFileSync('{delayed}', p + '\\n');\n    return void setTimeout(() => access.call(fs, p, ...rest), 300);\n  }}\n  return access.call(fs, p, ...rest);\n}};\n"
        ),
    );
    let preload = format!("--require {}", h.path("delay-tsconfig-check.cjs").to_string_lossy().replace('\\', "/"));
    let cold = h.run_with("build -u --dir build", &[("NODE_OPTIONS", preload.as_str())]);
    assert!(cold.ok && test_runs(&h) == ["comp1", "comp2"], "{:?}\n{}", test_runs(&h), cold.out);
    h.write("delay.on", "");
    let warm = h.run_with("build -u --dir build", &[("NODE_OPTIONS", preload.as_str())]);
    assert!(!fs::read_to_string(h.path("delayed.log")).unwrap_or_default().is_empty(),"the pre-build's check wasn't delayed: {}", warm.out);
    assert!(reused(&warm.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "{}", warm.out);
    assert_eq!(test_runs(&h).len(), 2, "the tests ran again: {}", warm.out);
}

/// What a component's tests depend on beyond its runtime dependencies misses it too: a component its spec alone
/// imports (a dev dependency), and the workspace's config.
#[test]
fn a_components_tests_miss_on_its_dev_dependencies_and_the_workspace_config() {
    let h = tester_ws();
    h.write("comp3/index.js", "module.exports = () => 'comp3';\n");
    h.bit("add comp3");
    h.write("comp3/comp3.spec.js", &jest_spec(&h, "comp3", false));
    let spec = jest_spec(&h, "comp1", false).replace("const comp = require('./index');", &format!("const comp = require('./index');\nrequire('@{R}/comp3');"));
    h.write("comp1/comp1.spec.js", &spec);
    h.bit("install");
    let cold = h.run("build -u --dir build");
    assert!(cold.ok && test_runs(&h) == ["comp1", "comp2", "comp3"], "{:?}\n{}", test_runs(&h), cold.out);
    let warm = h.run("build -u --dir build");
    assert!(reused(&warm.out, "JestTest").is_some_and(|l| l.contains("3 of 3")), "{}", warm.out);

    // comp3 changes: comp1, whose spec imports it, tests again with it; comp2 doesn't
    let comp3 = h.read("comp3/index.js");
    h.write("comp3/index.js", &format!("{comp3}\n// changed\n"));
    let dev = h.run("build -u --dir build");
    assert!(reused(&dev.out, "JestTest").is_some_and(|l| l.contains("1 of 3")), "{}", dev.out);
    assert_eq!(test_runs(&h), ["comp1", "comp1", "comp2", "comp3", "comp3"]);

    // the workspace's config is every component's input
    let config = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &format!("{config}\n// changed\n"));
    let ws = h.run("build -u --dir build");
    assert!(ws.ok && reused(&ws.out, "JestTest").is_none(), "{}", ws.out);
    assert_eq!(test_runs(&h).len(), 8);
}

// ---------------------------------------------------------------- bitx lint

/// `lint --json` without its timing.
fn lint_json(h: &Helper, env: &[(&str, &str)]) -> Value {
    let r = h.run_with("lint --json", env);
    let start = r.out.find('{').unwrap_or_else(|| panic!("no JSON:\n{}", r.out));
    let mut v: Value = serde_json::from_str(&r.out[start..]).unwrap_or_else(|e| panic!("{e}\n{}", r.out));
    v.as_object_mut().unwrap().remove("duration");
    v
}

/// The lint results bitx reused in its last run, from its log.
fn lint_reused(h: &Helper) -> Option<String> {
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    let last_run = log.rsplit("] bitx ").next().unwrap_or_default().to_string();
    last_run.lines().find(|l| l.contains("components' results reused")).map(|l| l.trim().to_string())
}

#[test]
fn lints_cached_results_are_an_uncached_lints_including_after_an_edit() {
    let h = compile_cache_on(Helper::new());
    h.write("comp1/index.js", "module.exports = () => undefinedVariable;\n");
    h.write("comp2/index.js", "module.exports = () => 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    for c in ["comp1", "comp2"] {
        h.bit(&format!("envs set {c} teambit.react/react"));
    }
    let cold = lint_json(&h, &[]);
    assert!(lint_reused(&h).is_none());
    assert!(cold["lintResults"]["totalErrorCount"].as_u64().unwrap() >= 1, "{cold}");
    let warm = lint_json(&h, &[]);
    assert!(lint_reused(&h).is_some_and(|l| l.contains("2 of 2")), "{:?}", lint_reused(&h));
    assert_eq!(warm, cold);
    assert_eq!(lint_json(&h, NO_CACHE), cold);

    // comp2 gets an error, comp1 is fixed: each is linted again, both as an uncached run reports them
    h.write("comp2/index.js", "module.exports = () => anotherUndefined;\n");
    let edited = lint_json(&h, &[]);
    assert!(lint_reused(&h).is_some_and(|l| l.contains("1 of 2")), "{:?}", lint_reused(&h));
    assert_eq!(edited, lint_json(&h, NO_CACHE));
    assert_ne!(edited, cold);
    h.write("comp1/index.js", "module.exports = () => 1;\n");
    let fixed = lint_json(&h, &[]);
    assert_eq!(fixed, lint_json(&h, NO_CACHE));
    assert_eq!(fixed["lintResults"]["totalComponentsWithErrorCount"], 1, "{fixed}");
}

#[test]
fn clear_cache_drops_the_task_cache() {
    let h = preview_ws();
    h.bit("build --dir build");
    let tasks = h.root.join("home/.bitx/cache/tasks");
    assert!(fs::read_dir(&tasks).is_ok_and(|mut d| d.next().is_some()), "the build cached its preview bundles");
    h.bit("clear-cache");
    assert!(fs::read_dir(&tasks).map(|d| d.count()).unwrap_or(0) == 0, "clear-cache left the task cache");
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
}

// ---------------------------------------------------------------- the compile

/// The node env's compile task (TypeScript, a project per capsule).
const TS_COMPILE: &str = "TSCompiler";
const COMP3_TS: &str = "export const comp3 = (): string => 'comp3';\n";

/// `comp` importing `dep` by its package name, returning what its name and `dep()` make.
fn ts_importing(comp: &str, dep: &str) -> String {
    format!("import {{ {dep} }} from '@{R}/{dep}';\nexport const {comp} = () => '{comp} and ' + {dep}();\n")
}

/// comp1 -> comp2 -> comp3 in TypeScript on the node env: each one's compile reads its dependency's declarations,
/// and its own (its return type, inferred) say what they say.
fn ts_ws() -> Helper {
    let h = compile_cache_on(Helper::with_remote(R));
    h.write("comp3/index.ts", COMP3_TS);
    h.write("comp2/index.ts", &ts_importing("comp2", "comp3"));
    h.write("comp1/index.ts", &ts_importing("comp1", "comp2"));
    for c in ["comp3", "comp2", "comp1"] {
        h.bit(&format!("add {c}"));
    }
    for c in ["comp3", "comp2", "comp1"] {
        h.bit(&format!("env set {c} teambit.harmony/node"));
    }
    h.bit("install");
    h
}

/// What the compile left in `comp`'s capsule (`build/<comp>`, the last build's): its dist - but the preview's link
/// file, named for the build - and its package.json (the compile runs with its source `types` taken out, put back
/// after).
fn compile_output(h: &Helper, comp: &str) -> BTreeMap<String, Vec<u8>> {
    let mut out: BTreeMap<String, Vec<u8>> = files_under(&h.path(&format!("build/{comp}/dist"))).into_iter().filter(|(k, _)| !k.starts_with("preview-")).map(|(k, v)| (format!("dist/{k}"), v)).collect();
    assert!(out.contains_key("dist/index.js") || out.contains_key("dist/index.d.ts"), "no compile output for {comp}: {:?}", out.keys().collect::<Vec<_>>());
    out.insert("package.json".into(), fs::read(h.path(&format!("build/{comp}/package.json"))).unwrap());
    out
}

fn compile_outputs(h: &Helper, comps: &[&str]) -> Vec<BTreeMap<String, Vec<u8>>> {
    comps.iter().map(|c| compile_output(h, c)).collect()
}

/// A task kind's lines of a build's report (`BITX_BUILD_OUTPUT=all`: `Compiler`, `Tester`, …), without durations.
fn task_rows(out: &str, kind: &str) -> Vec<String> {
    out.lines()
        // (not the live line's: a task taking long enough gets one)
        .filter(|l| l.contains(&format!("[{kind}: ")) && !l.trim_start().starts_with("==>"))
        .map(|l| l.rsplit_once(" · ").map(|(a, _)| a).unwrap_or(l))
        .map(|l| l.rsplit_once(" successfully in ").map(|(a, _)| a).unwrap_or(l))
        .map(|l| l.rsplit_once(" has failed in ").map(|(a, _)| a).unwrap_or(l).trim().to_string())
        .collect()
}

/// The lines of a build's report that say how it went: every task's line, its errors and the totals (without
/// durations).
fn report(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| !l.contains("reused its cached results") && !l.contains("Completed successfully") && !l.contains("BITX_") && !l.trim().is_empty() && !l.trim_start().starts_with("==>"))
        .filter(|l| l.contains("component:") || l.contains("error") || l.contains("Total ") || l.contains("not run") || l.contains("Failed task") || l.contains("has failed"))
        .map(|l| l.rsplit_once(" · ").map(|(a, _)| a).unwrap_or(l))
        .map(|l| l.rsplit_once(" has failed in ").map(|(a, _)| a).unwrap_or(l).trim().to_string())
        .collect()
}

/// The compile reuses its output for the components whose inputs didn't change: their dist, declarations and
/// build info put back byte for byte - what an uncached build (`BITX_TASK_CACHE=0`) writes - and their package.json
/// as the build leaves it. `--no-cache` reuses nothing; a version bump (a tag of every component: its version and
/// its dependencies') still reuses it, as an uncached build at the new versions writes it.
#[test]
fn a_second_build_reuses_the_compile_output_byte_for_byte() {
    let h = ts_ws();
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let comps = ["comp1", "comp2", "comp3"];
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && reused(&cold.out, TS_COMPILE).is_none(), "{}", cold.out);
    let cold_output = compile_outputs(&h, &comps);
    assert!(String::from_utf8_lossy(&cold_output[1]["dist/index.d.ts"]).contains("comp2: () => string"), "{:?}", String::from_utf8_lossy(&cold_output[1]["dist/index.d.ts"]));

    let warm = h.run_with("build -u --dir build", &all);
    assert_eq!(reused(&warm.out, TS_COMPILE).as_deref(), Some("bitx: TSCompiler reused its cached results for 3 of 3 components (teambit.harmony/node)"), "{}", warm.out);
    assert_eq!(compile_outputs(&h, &comps), cold_output, "the reused output is the files the first build's compile wrote");
    assert_eq!(task_rows(&warm.out, "Compiler"), task_rows(&cold.out, "Compiler"));
    assert_eq!(report(&warm.out), report(&cold.out));

    let uncached = h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
    assert!(uncached.ok && reused(&uncached.out, TS_COMPILE).is_none(), "{}", uncached.out);
    assert_eq!(compile_outputs(&h, &comps), cold_output, "an uncached build writes the same files");
    let no_cache = h.run_with("build -u --dir build --no-cache", &all);
    assert!(no_cache.ok && reused(&no_cache.out, TS_COMPILE).is_none(), "--no-cache reused the compile: {}", no_cache.out);

    // a version bump: the compile's output doesn't depend on the versions in package.json
    h.bit("tag -m bump --skip-build");
    let bumped = h.run_with("build -u --dir build", &all);
    assert!(reused(&bumped.out, TS_COMPILE).is_some_and(|l| l.contains("3 of 3")), "a version bump compiled again: {}", bumped.out);
    let cached = compile_outputs(&h, &comps);
    h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
    assert_eq!(compile_outputs(&h, &comps), cached, "the reused output at the new versions is an uncached build's");
    assert!(String::from_utf8_lossy(&cached[0]["package.json"]).contains("0.0.1"), "{}", String::from_utf8_lossy(&cached[0]["package.json"]));
}

/// A component's compile reads its own capsule and the capsules it reaches (its dependencies' declarations): a
/// leaf's edit compiles only the leaf; a dependency's change compiles it and its dependents; and a change and its
/// revert (another branch and back) reuse what the first build compiled. Every build writes what an uncached one
/// does.
#[test]
fn the_compile_runs_on_the_components_whose_inputs_changed_and_their_dependents() {
    let h = ts_ws();
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let comps = ["comp1", "comp2", "comp3"];
    let check_uncached = |cached: &[BTreeMap<String, Vec<u8>>], what: &str| {
        let uncached = h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
        assert!(uncached.ok, "{}", uncached.out);
        assert_eq!(compile_outputs(&h, &comps), cached, "{what}: the cached build's output isn't an uncached build's");
    };
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok, "{}", cold.out);
    let original = compile_outputs(&h, &comps);

    // the leaf (nothing depends on it): only it compiles
    h.write("comp1/index.ts", &format!("{}export const extra = 1;\n", ts_importing("comp1", "comp2")));
    let leaf = h.run_with("build -u --dir build", &all);
    assert!(reused(&leaf.out, TS_COMPILE).is_some_and(|l| l.contains("2 of 3")), "{}", leaf.out);
    let leaf_output = compile_outputs(&h, &comps);
    assert!(String::from_utf8_lossy(&leaf_output[0]["dist/index.d.ts"]).contains("extra"), "comp1 wasn't compiled from its new code");
    check_uncached(&leaf_output, "a leaf's edit");

    // comp3's API changes (its return type): comp3 compiles, and comp2 and comp1, whose declarations follow it
    h.write("comp3/index.ts", "export const comp3 = (): number => 3;\n");
    let dep = h.run_with("build -u --dir build", &all);
    assert!(dep.ok && reused(&dep.out, TS_COMPILE).is_none(), "{}", dep.out);
    let dep_output = compile_outputs(&h, &comps);
    assert!(String::from_utf8_lossy(&dep_output[2]["dist/index.d.ts"]).contains("comp3: () => number"));
    check_uncached(&dep_output, "a dependency's API change");

    // back to the first state: everything the first build compiled is reused
    h.write("comp1/index.ts", &ts_importing("comp1", "comp2"));
    h.write("comp3/index.ts", COMP3_TS);
    let reverted = h.run_with("build -u --dir build", &all);
    assert!(reused(&reverted.out, TS_COMPILE).is_some_and(|l| l.contains("3 of 3")), "{}", reverted.out);
    assert_eq!(compile_outputs(&h, &comps), original);
}

/// A failed compile is never kept: every build compiles the failing component again - and a dependent of it, whose
/// own result may hang on it - and reports what an uncached build does, the tasks after the compile skipped alike;
/// the component that didn't change is reused. Fixed, the build passes, its compile kept.
#[test]
fn a_failed_compile_is_never_served_from_the_cache_and_skips_what_an_uncached_one_does() {
    let h = ts_ws();
    h.write("comp3/comp3.spec.ts", "import { comp3 } from './index';\nit('runs', () => { expect(comp3()).toBe('comp3'); });\n");
    h.bit("install");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok, "{}", cold.out);
    h.write("comp2/index.ts", "import { comp3 } from '@cache-scope/comp3';\nexport const comp2 = (): number => comp3();\n");
    let failed = h.run_with("build -u --dir build", &all);
    assert!(!failed.ok && failed.out.contains("TS2322"), "{}", failed.out);
    assert!(reused(&failed.out, TS_COMPILE).is_some_and(|l| l.contains("1 of 3")), "{}", failed.out);
    let again = h.run_with("build -u --dir build", &all);
    assert!(!again.ok, "{}", again.out);
    assert!(reused(&again.out, TS_COMPILE).is_some_and(|l| l.contains("1 of 3")), "the failed compile was reused: {}", again.out);
    let uncached = h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
    assert!(!uncached.ok, "{}", uncached.out);
    assert_eq!(report(&again.out), report(&uncached.out), "the cached build reports what an uncached one does");
    assert_eq!(task_rows(&again.out, "Tester"), task_rows(&uncached.out, "Tester"), "the tester is skipped alike");
    assert!(task_rows(&again.out, "Tester").iter().any(|l| l.contains("not run")), "{}", again.out);

    h.write("comp2/index.ts", &ts_importing("comp2", "comp3"));
    let fixed = h.run_with("build -u --dir build", &all);
    assert!(fixed.ok && reused(&fixed.out, TS_COMPILE).is_some_and(|l| l.contains("3 of 3")), "{}", fixed.out);
}

/// A dependency outside the build compiled only for its declarations (a workspace component the build reaches but
/// doesn't build, never exported) is an input of its dependents' compile like a build component: its change compiles
/// them again, with its new declarations, as an uncached build does - also a change of a dependency of its own.
#[test]
fn a_compile_only_dependencys_change_compiles_its_dependents_again() {
    let h = ts_ws();
    h.write("comp3/index.ts", "export const comp3 = (): number => 3;\n");
    h.write("comp2/index.ts", "import { comp3 } from '@cache-scope/comp3';\nexport const comp2 = () => comp3();\n");
    h.write("comp1/index.ts", "import { comp2 } from '@cache-scope/comp2';\nexport const comp1 = () => comp2();\n");
    h.bit("compile");
    // the build is comp1: comp2 and comp3 are compiled only for their declarations
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let cold = h.run_with("build comp1 --dir build", &all);
    assert!(cold.ok && cold.out.contains("1 component"), "{}", cold.out);
    let warm = h.run_with("build comp1 --dir build", &all);
    assert!(reused(&warm.out, TS_COMPILE).is_some_and(|l| l.contains("1 of 1")), "{}", warm.out);
    let before = compile_output(&h, "comp1");
    assert!(String::from_utf8_lossy(&before["dist/index.d.ts"]).contains("comp1: () => number"), "{}", String::from_utf8_lossy(&before["dist/index.d.ts"]));

    // only comp3 changes: comp1 reaches it through comp2
    h.write("comp3/index.ts", "export const comp3 = (): boolean => true;\n");
    h.bit("compile");
    let changed = h.run_with("build comp1 --dir build", &all);
    assert!(changed.ok, "{}", changed.out);
    assert!(reused(&changed.out, TS_COMPILE).is_none(), "comp1's compile was reused though comp3 changed: {}", changed.out);
    let cached = compile_output(&h, "comp1");
    assert!(String::from_utf8_lossy(&cached["dist/index.d.ts"]).contains("comp1: () => boolean"), "{}", String::from_utf8_lossy(&cached["dist/index.d.ts"]));
    h.run_with("build comp1 --dir build", &[all[0], NO_CACHE[0]]);
    assert_eq!(compile_output(&h, "comp1"), cached);
}

/// An env compiling with two compile tasks (Babel for the JavaScript, TypeScript for the declarations) beside the
/// node env's, their components depending on each other across them (comp1 and comp3 on the multiple-compilers
/// env, comp2 and comp4 on the node env): each env's compile reused for a component only when every compile task of
/// its env is; what every build writes is what an uncached one does; a top component's edit compiles it alone, the
/// bottom one's compiles everything.
#[test]
fn a_mixed_env_build_with_two_compile_tasks_reuses_what_didnt_change() {
    const MULTI: &str = "remote/multiple-compilers-env";
    const NODE: &str = "teambit.harmony/node";
    let h = compile_cache_on(crate::multiple_compilers_legacy::mixed_graph_ws());
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let comps = ["comp1", "comp2", "comp3", "comp4"];
    let check_uncached = |cached: &[BTreeMap<String, Vec<u8>>], what: &str| {
        let uncached = h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
        assert!(uncached.ok, "{}", uncached.out);
        assert_eq!(compile_outputs(&h, &comps), cached, "{what}: the cached build's output isn't an uncached build's");
    };
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok, "{}", cold.out);
    let cold_output = compile_outputs(&h, &comps);
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok, "{}", warm.out);
    for task in ["BabelCompiler", "TypescriptCompiler"] {
        assert!(reused_in(&warm.out, task, MULTI).is_some_and(|l| l.contains("2 of 2")), "{task}: {}", warm.out);
    }
    assert_eq!(compile_outputs(&h, &comps), cold_output);
    assert_eq!(report(&warm.out), report(&cold.out));
    // (the node env's compile can miss once here: the cold build's multiple-compilers tsc wrote comp2's and comp4's
    // dists through its project references before the node env's compile looked up, so that one's key was on
    // capsules with them - a restored compile writes its own capsules only. From here on it's the same build.)
    let again = h.run_with("build -u --dir build", &all);
    assert!(again.ok, "{}", again.out);
    for (task, env) in [("BabelCompiler", MULTI), ("TypescriptCompiler", MULTI), (TS_COMPILE, NODE)] {
        assert!(reused_in(&again.out, task, env).is_some_and(|l| l.contains("2 of 2")), "{task}: {}", again.out);
    }
    assert_eq!(compile_outputs(&h, &comps), cold_output);
    check_uncached(&cold_output, "no change");

    // the top component (the multiple-compilers env's): it alone compiles, by both its env's compile tasks
    let top = h.read("comp1/index.ts");
    h.write("comp1/index.ts", &format!("{top}\nexport const extra = 1;\n"));
    let edited = h.run_with("build -u --dir build", &all);
    assert!(edited.ok, "{}", edited.out);
    for task in ["BabelCompiler", "TypescriptCompiler"] {
        assert!(reused_in(&edited.out, task, MULTI).is_some_and(|l| l.contains("1 of 2")), "{task}: {}", edited.out);
    }
    assert!(reused_in(&edited.out, TS_COMPILE, NODE).is_some_and(|l| l.contains("2 of 2")), "{}", edited.out);
    let edited_output = compile_outputs(&h, &comps);
    assert!(String::from_utf8_lossy(&edited_output[0]["dist/index.d.ts"]).contains("extra"));
    check_uncached(&edited_output, "the top component's edit");

    // the bottom one (the node env's, every other component reaches it): everything compiles
    let bottom = h.read("comp4/index.ts");
    h.write("comp4/index.ts", &format!("{bottom}\nexport const more = 2;\n"));
    let deep = h.run_with("build -u --dir build", &all);
    assert!(deep.ok, "{}", deep.out);
    for (task, env) in [("BabelCompiler", MULTI), ("TypescriptCompiler", MULTI), (TS_COMPILE, NODE)] {
        assert!(reused_in(&deep.out, task, env).is_none(), "{task}: {}", deep.out);
    }
    check_uncached(&compile_outputs(&h, &comps), "the bottom component's edit");
}

/// A component's compile reads the `@types` packages the capsules root has, which the build dedupes over its
/// components (legacy's isolator): `reader` declares none and reads `@types/ci-matchers`' global. Built with `five`
/// (declaring 5.9.5) the root has 5.9.5 and it compiles; built with `six1` and `six2` (6.0.0, as the workspace's root)
/// the root has 6.0.0, without that global - an uncached build fails it, and so does a cached one: reader's inputs
/// are the same, the root's packages aren't.
#[test]
fn a_compile_reads_the_root_types_the_builds_components_dedupe_to() {
    let h = compile_cache_on(Helper::new_with_scope(R));
    let reg = h.npm_registry(&["@types"]);
    reg.publish_default_env_types(&h);
    for (v, name) in [("5.9.5", "ciMatchersFive"), ("6.0.0", "ciMatchersSix")] {
        reg.publish(&h, &Package::new("@types/ci-matchers", v).manifest(json!({ "types": "index.d.ts" })).file("index.d.ts", &format!("declare const {name}: number;\n")));
    }
    h.write("reader/index.ts", "export const read: number = ciMatchersFive;\n");
    for c in ["five", "six1", "six2"] {
        h.write(&format!("{c}/index.ts"), &format!("export const {c} = 1;\n"));
    }
    for c in ["reader", "five", "six1", "six2"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install @types/ci-matchers@6.0.0");
    h.bit("deps set five @types/ci-matchers@5.9.5");
    for c in ["six1", "six2"] {
        h.bit(&format!("deps set {c} @types/ci-matchers@6.0.0"));
    }
    h.bit("install");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let first = h.run_with("build reader five --dir build", &all);
    assert!(first.ok, "{}", first.out);

    let missing = "Cannot find name 'ciMatchersFive'";
    let uncached = h.run_with("build reader six1 six2 --dir build", &[all[0], NO_CACHE[0]]);
    assert!(!uncached.ok && uncached.out.contains(missing), "the uncached build with the root at 6.0.0: {}", uncached.out);
    let cached = h.run_with("build reader six1 six2 --dir build", &all);
    assert!(!cached.ok && cached.out.contains(missing), "a cached build reused reader's compile against another root: {}", cached.out);
    assert_eq!(report(&cached.out), report(&uncached.out));

    // and with five again: the first build's compile
    let again = h.run_with("build reader five --dir build", &all);
    assert!(again.ok && reused(&again.out, TS_COMPILE).is_some_and(|l| l.contains("2 of 2")), "{}", again.out);
}

/// The files a component's TypeScript program had (its build info's `fileNames`, the capsules root's path cut).
fn program_files(h: &Helper, comp: &str) -> Vec<String> {
    let info: Value = serde_json::from_slice(&compile_output(h, comp)["dist/tsconfig.tsbuildinfo"]).unwrap();
    let mut files: Vec<String> = info["fileNames"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect();
    files.sort();
    files
}

/// A component compiled again while the rest of its env's components are reused has the program an uncached build
/// gives it. TypeScript's build mode compiles an env's projects with one resolution cache: a `/// <reference
/// types>` in a package they share (here `@types/ci-dom`, every component's automatic type) is resolved once, from
/// the first project's type roots. `breader` declares `@types/ci-matchers@1.0.0` (its capsule's), `atwo` and `ctwo`
/// 2.0.0 (the capsules root's too). The build binds breader's `@types/ci-dom` to its 1.0.0 (a copy of its own: one
/// copy of a type library per compile), so neither build gives it 2.0.0 - an uncached build would, through a shared
/// `@types/ci-dom` as `atwo` resolved it, and breader compiled alone wouldn't. After an edit of breader, the cached
/// build's program, build info, output and diagnostics are an uncached build's.
#[test]
fn a_component_compiled_alone_sees_the_automatic_types_an_uncached_build_does() {
    let h = compile_cache_on(Helper::new_with_scope(R));
    let reg = h.npm_registry(&["@types"]);
    reg.publish_default_env_types(&h);
    for (v, name) in [("1.0.0", "ciMatchersOne"), ("2.0.0", "ciMatchersTwo")] {
        reg.publish(&h, &Package::new("@types/ci-matchers", v).manifest(json!({ "types": "index.d.ts" })).file("index.d.ts", &format!("declare const {name}: number;\n")));
    }
    reg.publish(&h, &Package::new("@types/ci-dom", "1.0.0").manifest(json!({ "types": "index.d.ts" })).file("index.d.ts", "/// <reference types=\"ci-matchers\" />\ndeclare const ciDom: number;\n"));
    h.write("breader/index.ts", "export const read: number = ciMatchersOne;\n");
    for c in ["atwo", "ctwo"] {
        h.write(&format!("{c}/index.ts"), &format!("export const {c} = 1;\n"));
    }
    for c in ["atwo", "breader", "ctwo"] {
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} teambit.harmony/node"));
    }
    h.bit("install @types/ci-matchers@2.0.0 @types/ci-dom@1.0.0");
    h.bit("deps set breader @types/ci-matchers@1.0.0 @types/ci-dom@1.0.0");
    for c in ["atwo", "ctwo"] {
        h.bit(&format!("deps set {c} @types/ci-matchers@2.0.0 @types/ci-dom@1.0.0"));
    }
    h.bit("install");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let build = "build atwo breader ctwo --dir build";
    let cold = h.run_with(build, &all);
    assert!(cold.ok, "{}", cold.out);

    // whether breader's program has 2.0.0 too is what an uncached build says
    h.write("breader/index.ts", "export const read: number = ciMatchersOne + 1;\n");
    let cached = h.run_with(build, &all);
    let cached_files = if cached.ok { program_files(&h, "breader") } else { vec![] };
    let cached_output = if cached.ok { compile_output(&h, "breader") } else { BTreeMap::new() };
    let uncached = h.run_with(build, &[all[0], NO_CACHE[0]]);
    let uncached_files = if uncached.ok { program_files(&h, "breader") } else { vec![] };
    let has = |v: &str| uncached_files.iter().any(|f| f.contains(&format!("ci-matchers@{v}")));
    assert!(uncached.ok && has("1.0.0") && !has("2.0.0"), "the uncached build is the case's premise:\n{}\n{uncached_files:#?}", uncached.out);
    assert_eq!(cached.ok, uncached.ok, "cached:\n{}\nuncached:\n{}", cached.out, uncached.out);
    assert_eq!(report(&cached.out), report(&uncached.out));
    assert_eq!(cached_files, uncached_files, "breader's program in the cached build isn't an uncached build's");
    assert_eq!(without_timestamps(&cached_output), without_timestamps(&compile_output(&h, "breader")));
}

/// The multiple-compilers env ([`crate::multiple_compilers_legacy::ENV_FILE`]) with a TypeScript transformer on its
/// declarations compiler that puts `marker` at the top of every file it emits JavaScript for.
fn env_with_transformer(marker: &str) -> String {
    let at = ".setShouldCopyNonSupportedFiles(false);";
    let transformers = format!("config.raw.typescriptTransformers = {{ before: [(ctx) => (sf) => ctx.factory.updateSourceFile(sf, [ctx.factory.createExpressionStatement(ctx.factory.createStringLiteral('{marker}')), ...sf.statements])] }};");
    let env = crate::multiple_compilers_legacy::ENV_FILE;
    assert!(env.contains(at));
    env.replacen(at, &format!("{at}\n      {transformers}"), 1)
}

/// comp1 and comp3 on the multiple-compilers env (`env_file`), comp2 and comp4 on `teambit.harmony/node`, each
/// importing the next.
fn mixed_graph_with(env_file: &str) -> Helper {
    use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from};
    let h = compile_cache_on(Helper::with_remote("remote"));
    populate_ts(&h, 4);
    let env = set_babel_with_ts_from(&h, env_file);
    for (c, e) in [("comp1", format!("remote/{env}")), ("comp2", "teambit.harmony/node".into()), ("comp3", format!("remote/{env}")), ("comp4", "teambit.harmony/node".into())] {
        add_ext_to_variant(&h, c, &e, json!({}));
    }
    h.bit("compile");
    h
}

/// A component whose project references reach another env's capsule: its env's TypeScript build writes that capsule's
/// outputs when it compiles first - with its own transformers (here one marking what it emits) - and the other env
/// then takes them as built. Reused, it wouldn't run: the other env would compile the capsule itself, unmarked. Their
/// compile isn't cached; every build writes what an uncached one does.
#[test]
fn a_compile_whose_project_references_cross_into_another_envs_emit_isnt_cached() {
    let marker = "emitted by the multiple-compilers env";
    let h = mixed_graph_with(&env_with_transformer(marker));
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let comps = ["comp1", "comp2", "comp3", "comp4"];
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok, "{}", cold.out);
    let cold_output = compile_outputs(&h, &comps);
    assert!(String::from_utf8_lossy(&cold_output[3]["dist/index.js"]).contains(marker), "the multiple-compilers env's build wrote comp4's dist: {}", String::from_utf8_lossy(&cold_output[3]["dist/index.js"]));
    for _ in 0..2 {
        let warm = h.run_with("build -u --dir build", &all);
        assert!(warm.ok, "{}", warm.out);
        assert_eq!(compile_outputs(&h, &comps), cold_output, "a cached build's dists aren't the uncached one's");
        for (task, env) in [("BabelCompiler", "remote/multiple-compilers-env"), ("TypescriptCompiler", "remote/multiple-compilers-env"), (TS_COMPILE, "teambit.harmony/node")] {
            assert!(reused_in(&warm.out, task, env).is_none(), "{task}: {}", warm.out);
        }
    }
    let uncached = h.run_with("build -u --dir build", &[all[0], NO_CACHE[0]]);
    assert!(uncached.ok, "{}", uncached.out);
    assert_eq!(compile_outputs(&h, &comps), cold_output);
}

/// An env that compiles with workspace code outside its own dir (a Babel plugin in the workspace's `shared/`, not a
/// component - nothing in the build's graph - putting its marker at the top of every file): the env's key is its own
/// dir's, so a change of the plugin doesn't reach it. The env's compile isn't cached; the plugin's change is in the
/// next build's dists, as uncached. (Another workspace component the env imports is in its components' keys through
/// the graph: a component depends on its env, the env on it.)
#[test]
fn an_env_compiling_with_workspace_code_outside_its_dir_isnt_cached() {
    use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from};
    let h = compile_cache_on(Helper::with_remote("remote"));
    let plugin = |marker: &str| format!("module.exports.plugin = ({{ types: t }}) => ({{ visitor: {{ Program(path) {{ path.unshiftContainer('body', t.expressionStatement(t.stringLiteral('{marker}'))); }} }} }});\n");
    h.write("shared/plugin.cjs", &plugin("plugin-one"));
    populate_ts(&h, 2);
    let babel = "const babelConfig = require('./babel.config.json');";
    let env_file = crate::multiple_compilers_legacy::ENV_FILE;
    assert!(env_file.contains(babel));
    let env_file = env_file.replacen(babel, "const babelConfig = { ...require('./babel.config.json'), plugins: [...require('./babel.config.json').plugins, require(require('path').join(process.cwd(), 'shared/plugin.cjs')).plugin] };", 1);
    let env = set_babel_with_ts_from(&h, &env_file);
    for c in ["comp1", "comp2"] {
        add_ext_to_variant(&h, c, &format!("remote/{env}"), json!({}));
    }
    h.bit("compile");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let dist = |h: &Helper| String::from_utf8_lossy(&compile_output(h, "comp1")["dist/index.js"]).to_string();
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && dist(&h).contains("plugin-one"), "{}\n{}", cold.out, dist(&h));

    h.write("shared/plugin.cjs", &plugin("plugin-two"));
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok, "{}", warm.out);
    assert!(dist(&h).contains("plugin-two"), "a cached build kept the plugin's old output: {}", dist(&h));
    for task in ["BabelCompiler", "TypescriptCompiler"] {
        assert!(reused_in(&warm.out, task, "remote/multiple-compilers-env").is_none(), "{task}: {}", warm.out);
    }
}

/// A Babel plugin putting `marker` at the top of every file it compiles (JS source).
fn marker_plugin(marker: &str) -> String {
    format!("({{ types: t }}) => ({{ visitor: {{ Program(path) {{ path.unshiftContainer('body', t.expressionStatement(t.stringLiteral('{marker}'))); }} }} }})")
}

/// comp1 -> comp2 on the multiple-compilers env, its Babel options `babel` (JS source for its `babelConfig`), the
/// workspace's Babel code given by `write` (called with a marker): a plugin Babel loads itself - not the env's
/// modules. The cold build's comp1 dist has the first marker; after `write` gives the second one, the next build's
/// has it too, the env's compile not reused.
fn babel_code_outside_the_env_isnt_reused(babel: &str, write: impl Fn(&Helper, &str)) {
    use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from};
    let h = compile_cache_on(Helper::with_remote("remote"));
    write(&h, "plugin-one");
    populate_ts(&h, 2);
    let from = "const babelConfig = require('./babel.config.json');";
    let env_file = crate::multiple_compilers_legacy::ENV_FILE;
    assert!(env_file.contains(from));
    let env = set_babel_with_ts_from(&h, &env_file.replacen(from, &format!("const babelConfig = {babel};"), 1));
    for c in ["comp1", "comp2"] {
        add_ext_to_variant(&h, c, &format!("remote/{env}"), json!({}));
    }
    h.bit("compile");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let dist = |h: &Helper| String::from_utf8_lossy(&compile_output(h, "comp1")["dist/index.js"]).to_string();
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && dist(&h).contains("plugin-one"), "{}\n{}", cold.out, dist(&h));

    write(&h, "plugin-two");
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok, "{}", warm.out);
    assert!(dist(&h).contains("plugin-two"), "a cached build kept the plugin's old output: {}", dist(&h));
    assert!(reused_in(&warm.out, "BabelCompiler", "remote/multiple-compilers-env").is_none(), "{}", warm.out);
}

/// A Babel plugin named by its path in the workspace (a string: Babel requires it, not the env).
#[test]
fn a_babel_plugin_named_by_a_workspace_path_isnt_reused() {
    babel_code_outside_the_env_isnt_reused(
        "{ ...require('./babel.config.json'), plugins: [...require('./babel.config.json').plugins, require('path').join(process.cwd(), 'shared/plugin.cjs')] }",
        |h, marker| h.write("shared/plugin.cjs", &format!("module.exports = {};\n", marker_plugin(marker))),
    );
}

/// A Babel plugin named by the package of a workspace component (linked in node_modules: its dist the workspace's
/// compile's) that nothing in the build's graph imports (`module:` - Babel takes the name as it is).
#[test]
fn a_babel_plugin_named_by_a_linked_workspace_package_isnt_reused() {
    use crate::multiple_compilers_legacy::add_ext_to_variant;
    babel_code_outside_the_env_isnt_reused("{ ...require('./babel.config.json'), plugins: [...require('./babel.config.json').plugins, 'module:@remote/env-plugin'] }", |h, marker| {
        let first = !h.path("env-plugin").exists();
        h.write("env-plugin/index.ts", &format!("const plugin: any = {};\nexport default plugin;\n", marker_plugin(marker)));
        if first {
            h.bit("add env-plugin");
            add_ext_to_variant(h, "env-plugin", "teambit.harmony/node", json!({}));
            h.bit("link");
        }
        h.bit("compile");
    });
}

/// The workspace's root Babel config as code (`babel.config.cjs`, which Babel loads for an env whose options turn
/// config files on), requiring a local helper: the config's own text doesn't change when the helper does.
#[test]
fn a_root_babel_config_requiring_a_workspace_helper_isnt_reused() {
    babel_code_outside_the_env_isnt_reused("{ ...require('./babel.config.json'), configFile: true }", |h, marker| {
        h.write("babel.config.cjs", "module.exports = { plugins: [require('./shared/helper.cjs')] };\n");
        h.write("shared/helper.cjs", &format!("module.exports = {};\n", marker_plugin(marker)));
    });
}

/// A Babel plugin the env requires by its path outside the workspace (a monorepo's sibling dir): not an installed
/// package's code, wherever it is.
#[test]
fn a_babel_plugin_the_env_requires_from_outside_the_workspace_isnt_reused() {
    babel_code_outside_the_env_isnt_reused(
        "{ ...require('./babel.config.json'), plugins: [...require('./babel.config.json').plugins, require(require('path').join(process.cwd(), '../tools/plugin.cjs'))] }",
        |h, marker| h.write("../tools/plugin.cjs", &format!("module.exports = {};\n", marker_plugin(marker))),
    );
}

/// preset-env without targets reads browserslist's config, looked for from the dir Bit runs in up: a
/// `.browserslistrc` the workspace gets is a change of every Babel compile's targets (an arrow function kept as it
/// is for a recent Chrome, made a function for the default targets).
#[test]
fn a_browserslist_config_is_an_input_of_a_babel_compile() {
    use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from};
    let h = compile_cache_on(Helper::with_remote("remote"));
    populate_ts(&h, 2);
    let env = set_babel_with_ts_from(&h, crate::multiple_compilers_legacy::ENV_FILE);
    for c in ["comp1", "comp2"] {
        add_ext_to_variant(&h, c, &format!("remote/{env}"), json!({}));
    }
    h.bit("compile");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let dist = |h: &Helper| String::from_utf8_lossy(&compile_output(h, "comp2")["dist/index.js"]).to_string();
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && !dist(&h).contains("=>"), "{}\n{}", cold.out, dist(&h));

    h.write(".browserslistrc", "last 1 chrome version\n");
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok, "{}", warm.out);
    assert!(dist(&h).contains("=>"), "a cached build kept the default targets' output: {}", dist(&h));
    assert!(reused_in(&warm.out, "BabelCompiler", "remote/multiple-compilers-env").is_none(), "{}", warm.out);
    // (and the same config again: reused)
    let again = h.run_with("build -u --dir build", &all);
    assert!(again.ok && dist(&h).contains("=>"), "{}", again.out);
    assert!(reused_in(&again.out, "BabelCompiler", "remote/multiple-compilers-env").is_some(), "{}", again.out);
}

/// TypeScript's automatic types (a compile without `types`) include every `node_modules/@types` above the capsules
/// root - here one in the home dir, the capsules root under it: another version of it is another input.
#[test]
fn types_above_the_capsules_root_are_an_input_of_a_compile() {
    let h = ts_ws();
    h.write("comp3/index.ts", "export const comp3 = (): string => ciHomeGlobal;\n");
    let types = |version: &str, name: &str| {
        h.write("../home/node_modules/@types/ci-home/package.json", &format!(r#"{{ "name": "@types/ci-home", "version": "{version}", "types": "index.d.ts" }}"#));
        h.write("../home/node_modules/@types/ci-home/index.d.ts", &format!("declare const {name}: string;\n"));
    };
    types("1.0.0", "ciHomeGlobal");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let cold = h.run_with("build comp3 --dir build", &all);
    assert!(cold.ok, "the home dir's types aren't read: {}", cold.out);

    types("2.0.0", "ciHomeOther");
    let missing = "Cannot find name 'ciHomeGlobal'";
    let uncached = h.run_with("build comp3 --dir build", &[all[0], NO_CACHE[0]]);
    assert!(!uncached.ok && uncached.out.contains(missing), "{}", uncached.out);
    let cached = h.run_with("build comp3 --dir build", &all);
    assert!(!cached.ok && cached.out.contains(missing), "a cached build reused the compile against other types: {}", cached.out);
}

/// With the cache off, none of its work runs: no workspace digest, no listing of what the capsules resolve (each
/// dumped when `BITX_TASK_CACHE_DUMP` is set).
#[test]
fn the_cache_off_does_no_cache_work() {
    let h = ts_ws();
    let dump = h.path("../dump");
    let dump_s = dump.to_string_lossy().to_string();
    let off = h.run_with("build comp3 --dir build", &[NO_CACHE[0], ("BITX_TASK_CACHE_DUMP", &dump_s)]);
    assert!(off.ok, "{}", off.out);
    let written: Vec<String> = fs::read_dir(&dump).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
    assert!(written.is_empty(), "the cache did work while off: {written:?}");
    let on = h.run_with("build comp3 --dir build", &[("BITX_TASK_CACHE_DUMP", &dump_s)]);
    assert!(on.ok && fs::read_dir(&dump).is_ok_and(|mut d| d.next().is_some()), "the dump is how this test sees the cache's work: {}", on.out);
}

/// The environment is an input of every task's key: a test reading a variable bitx knows nothing of gets its own
/// result for each value. What changes from one CI run of a commit to the next (the run's ids, tokens, the runner)
/// isn't: a second run hits.
#[test]
fn the_environment_is_an_input_of_a_tests_key() {
    let h = tester_ws();
    h.write("comp2/comp2.spec.js", "describe('comp2', () => {\n  it('reads the flag', () => {\n    expect(process.env.REVIEW_FLAG).not.toBe('bad');\n  });\n});\n");
    let all = ("BITX_BUILD_OUTPUT", "all");
    let good = h.run_with("build -u --dir build", &[all, ("REVIEW_FLAG", "good")]);
    assert!(good.ok, "{}", good.out);
    let bad = h.run_with("build -u --dir build", &[all, ("REVIEW_FLAG", "bad")]);
    assert!(!bad.ok, "a cached build passed the test the variable fails: {}", bad.out);

    let run = |id: &str| {
        let summary = h.path(&format!("../step_summary_{id}")).to_string_lossy().to_string();
        h.run_with(
            "build -u --dir build",
            &[
                all,
                ("REVIEW_FLAG", "good"),
                ("GITHUB_RUN_ID", id),
                ("GITHUB_RUN_NUMBER", id),
                ("GITHUB_RUN_ATTEMPT", id),
                ("GITHUB_SHA", &format!("{id}abc")),
                ("RUNNER_NAME", &format!("runner-{id}")),
                ("RUNNER_TRACKING_ID", &format!("github_{id}")),
                ("ACTIONS_RUNTIME_TOKEN", &format!("token-{id}")),
                ("GITHUB_OUTPUT", &summary),
                ("GITHUB_ENV", &summary),
                ("INVOCATION_ID", id),
                ("GITHUB_REF", &format!("refs/heads/branch-{id}")),
                ("GITHUB_REF_NAME", &format!("branch-{id}")),
                ("GITHUB_HEAD_REF", &format!("branch-{id}")),
                ("GITHUB_BASE_REF", &format!("base-{id}")),
                ("GITHUB_WORKFLOW_REF", &format!("org/repo/.github/workflows/ci.yml@refs/heads/branch-{id}")),
                ("GITHUB_TOKEN", &format!("ghs_{id}")),
                ("HOSTNAME", &format!("host-{id}")),
                ("CLAUDE_CODE_SESSION_ID", &format!("session-{id}")),
                // (an IDE's terminal against a plain shell's)
                ("COMMAND_MODE", if id == "101" { "unix2003" } else { "legacy" }),
                ("EDITOR", &format!("editor-{id}")),
                ("GIT_ASKPASS", &format!("/ide-{id}/askpass.sh")),
                ("LESS", &format!("-R{id}")),
                ("LOGNAME", &format!("user{id}")),
                ("MallocNanoZone", if id == "101" { "0" } else { "1" }),
                ("PAGER", &format!("pager-{id}")),
            ],
        )
    };
    let first = run("101");
    assert!(first.ok, "{}", first.out);
    let second = run("202");
    assert!(second.ok && reused(&second.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "another CI run (another branch) of the same commit missed: {}", second.out);
}

/// Two GitLab CI jobs of the same commit on two branches (each its own job and pipeline ids, job token, runner and
/// builds dir, merge request): the second hits.
#[test]
fn another_gitlab_job_of_the_same_commit_hits() {
    let h = tester_ws();
    let all = ("BITX_BUILD_OUTPUT", "all");
    let run = |id: &str| {
        let token = format!("glcbt-{id}");
        h.run_with(
            "build -u --dir build",
            &[
                all,
                ("GITLAB_CI", "true"),
                ("CI_JOB_ID", id),
                ("CI_JOB_URL", &format!("https://gitlab.example/org/repo/-/jobs/{id}")),
                ("CI_JOB_TOKEN", &token),
                ("CI_JOB_JWT_V2", &format!("jwt-{id}")),
                ("CI_JOB_STARTED_AT", &format!("2026-12-20T10:{}:00Z", &id[..2])),
                ("CI_PIPELINE_ID", id),
                ("CI_PIPELINE_IID", id),
                ("CI_PIPELINE_CREATED_AT", &format!("2026-12-20T10:{}:00Z", &id[..2])),
                ("CI_COMMIT_SHA", &format!("{id}abc")),
                ("CI_COMMIT_SHORT_SHA", id),
                ("CI_COMMIT_REF_NAME", &format!("branch-{id}")),
                ("CI_COMMIT_REF_SLUG", &format!("branch-{id}")),
                ("CI_COMMIT_BRANCH", &format!("branch-{id}")),
                ("CI_COMMIT_MESSAGE", &format!("change {id}")),
                ("CI_COMMIT_TIMESTAMP", &format!("2026-12-20T09:{}:00Z", &id[..2])),
                ("CI_MERGE_REQUEST_IID", id),
                ("CI_RUNNER_ID", id),
                ("CI_RUNNER_SHORT_TOKEN", &format!("rt{id}")),
                ("CI_CONCURRENT_ID", &id[..1]),
                ("CI_BUILDS_DIR", &format!("/builds/rt{id}/{}", &id[..1])),
                ("CI_REPOSITORY_URL", &format!("https://gitlab-ci-token:{token}@gitlab.example/org/repo.git")),
                ("CI_REGISTRY_PASSWORD", &token),
                ("GITLAB_USER_LOGIN", &format!("user-{id}")),
                ("HOSTNAME", &format!("runner-{id}-project-1-concurrent-0")),
            ],
        )
    };
    let first = run("31");
    assert!(first.ok, "{}", first.out);
    let second = run("42");
    assert!(second.ok && reused(&second.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "another GitLab job of the same commit missed: {}", second.out);

    // a variable that is keyed: a miss, and the debug log names it (never its value)
    let missed = h.run_with("build -u --dir build", &[all, ("GITLAB_CI", "true"), ("REVIEW_KEYED", "secret-looking-value"), ("BITX_TASK_CACHE_DEBUG", "1")]);
    assert!(missed.ok && reused(&missed.out, "JestTest").is_none(), "{}", missed.out);
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    let differs = log.lines().filter(|l| l.contains("differs from the nearest one seen before")).last().unwrap_or_else(|| panic!("no environment diff in the log:\n{log}"));
    assert!(differs.trim_end().ends_with(": REVIEW_KEYED"), "{differs}");
    assert!(!log.contains("secret-looking-value"), "the log has a variable's value");
}

/// What another build builds doesn't change a component's key: a build of comp2 alone, then of comp1 and comp2
/// (the capsules root links comp1 now), reuses comp2's tests.
#[test]
fn another_set_of_built_components_still_hits() {
    let h = tester_ws();
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let alone = h.run_with("build comp2 --dir build", &all);
    assert!(alone.ok, "{}", alone.out);
    let both = h.run_with("build comp1 comp2 --dir build", &all);
    assert!(both.ok && reused(&both.out, "JestTest").is_some_and(|l| l.contains("1 of 2")), "comp2 missed with comp1 in the build: {}", both.out);
}

/// A file the tester's config names by its path in the workspace - a Jest `setupFiles` entry outside every
/// component - is an input of the tests' key by its content: editing it tests again, as an uncached build would.
/// (A tester shaped as Jest's: its config file in `jestConfig`, the setup files it names run before the specs.)
#[test]
fn a_workspace_setup_file_the_testers_config_names_is_an_input_of_a_tests_key() {
    let h = test_cache_on(Helper::with_remote(R));
    let tester = r#"/** a Jest-shaped tester: its config's setupFiles run first; a component passes when they set SETUP to 'ok' */
class SetupTester {
  id = 'setup-tester';
  jestConfig = path.join(process.cwd(), 'lint-env', 'jest.config.cjs');
  async test(context) {
    const comps = context.patterns.toArray().map(([c]) => c);
    fs.appendFileSync(path.join(process.cwd(), 'test-runs.log'), comps.map((c) => c.id.toStringWithoutVersion()).sort().join(',') + '\n');
    const config = require(this.jestConfig);
    for (const f of config.setupFiles) {
      delete require.cache[require.resolve(f)];
      require(f);
    }
    const ok = globalThis.SETUP === 'ok';
    return { components: comps.map((c) => ({ componentId: c.id, results: { testFiles: [{ file: 'index.spec.js', tests: [{ ancestor: [], name: 'runs', status: ok ? 'passed' : 'failed' }], pass: ok ? 1 : 0, failed: ok ? 0 : 1, pending: 0 }], success: ok }, errors: [] })) };
  }
}

/** @teambit/tester's TesterTask: the env's tester on the components' spec files */
class StandInTest {
  aspectId = 'teambit.defender/tester';
  name = 'StandInTest';
  description = 'tests with the stand-in tester';
  async execute(context) {
    const capsules = [...context.capsuleNetwork.originalSeedersCapsules];
    const patterns = new ComponentsDirMap(new Map(capsules.map((c) => [c.component.id.toString(), [c.component, { componentDir: c.path, paths: [{ path: path.join(c.path, 'index.js'), relative: 'index.js' }] }]])));
    const results = await context.env.getTester().test(Object.assign(context, { patterns, components: capsules.map((c) => c.component) }));
    return { componentsResults: results.components.map((r) => ({ component: capsules.find((c) => c.component.id.toString() === r.componentId.toString()).component, errors: r.results.success ? [] : ['a test failed'], metadata: { tests: r.results } })) };
  }
}

export class LintEnv {
  tester() {
    return () => new SetupTester();
  }"#;
    let env = LINT_ENV.replace("export class LintEnv {", tester).replace("[new StandInLint()]", "[new StandInTest()]");
    h.write("lint-env/lint-env.bit-env.ts", &env);
    h.write("lint-env/index.ts", "export { LintEnv } from './lint-env.bit-env';\n");
    h.write("lint-env/jest.config.cjs","module.exports = { setupFiles: [require('path').join(process.cwd(), 'shared', 'setup.cjs')] };\n");
    h.write("shared/setup.cjs", "globalThis.SETUP = 'ok';\n");
    h.bit("add lint-env");
    h.bit("env set lint-env teambit.envs/env");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/lint-env"));
    h.bit("install");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let runs = || fs::read_to_string(h.path("test-runs.log")).unwrap_or_default().lines().count();
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && runs() == 1, "{}", cold.out);
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok && reused(&warm.out, "StandInTest").is_some_and(|l| l.contains("1 of 1")) && runs() == 1, "the tests ran again: {}", warm.out);

    h.write("shared/setup.cjs", "globalThis.SETUP = 'broken';\n");
    let edited = h.run_with("build -u --dir build", &all);
    assert!(!edited.ok && runs() == 2, "a cached build kept the result of the setup file's old content: {}", edited.out);
    let uncached = h.run_with("build -u --dir build", &[all[0], ("BITX_TASK_CACHE", "0")]);
    assert!(!uncached.ok, "{}", uncached.out);
    h.write("shared/setup.cjs", "globalThis.SETUP = 'ok';\n");
    let reverted = h.run_with("build -u --dir build", &all);
    assert!(reverted.ok && reused(&reverted.out, "StandInTest").is_some_and(|l| l.contains("1 of 1")), "{}", reverted.out);
}

/// Code the env loads through an installed package (a loader taking a path) - an installed copy itself, the file it
/// loads the workspace's.
#[test]
fn a_babel_plugin_an_installed_loader_loads_from_the_workspace_isnt_reused() {
    let loader = "../store/.pnpm/review-loader@1.0.0/node_modules/review-loader/index.js";
    babel_code_outside_the_env_isnt_reused(
        &format!("{{ ...require('./babel.config.json'), plugins: [...require('./babel.config.json').plugins, require(require('path').join(process.cwd(), '{loader}'))(require('path').join(process.cwd(), 'shared/plugin.cjs'))] }}"),
        move |h, marker| {
            h.write(loader, "module.exports = (file) => require(file);\n");
            h.write("shared/plugin.cjs", &format!("module.exports = {};\n", marker_plugin(marker)));
        },
    );
}

/// A tsconfig the env's extends by its path in the workspace: its content is an input (here `stripInternal`, which
/// decides whether an `@internal` declaration is in the declarations).
#[test]
fn a_tsconfig_the_env_extends_is_an_input_by_its_content() {
    use crate::multiple_compilers_legacy::{add_ext_to_variant, populate_ts, set_babel_with_ts_from};
    let h = compile_cache_on(Helper::with_remote("remote"));
    h.write("tsconfig.base.json", "{ \"compilerOptions\": { \"stripInternal\": false } }\n");
    populate_ts(&h, 2);
    let from = ".mergeTsConfig(tsconfig)";
    let env_file = crate::multiple_compilers_legacy::ENV_FILE;
    assert!(env_file.contains(from));
    let env = set_babel_with_ts_from(&h, &env_file.replacen(from, ".mergeTsConfig({ ...tsconfig, extends: require('path').join(process.cwd(), 'tsconfig.base.json') })", 1));
    h.write("comp2/index.ts", "/** @internal */\nexport const hidden = 1;\nexport default () => 'comp2';\n");
    for c in ["comp1", "comp2"] {
        add_ext_to_variant(&h, c, &format!("remote/{env}"), json!({}));
    }
    h.bit("compile");
    let all = [("BITX_BUILD_OUTPUT", "all")];
    let dts = |h: &Helper| String::from_utf8_lossy(&compile_output(h, "comp2")["dist/index.d.ts"]).to_string();
    let cold = h.run_with("build -u --dir build", &all);
    assert!(cold.ok && dts(&h).contains("hidden"), "{}\n{}", cold.out, dts(&h));

    h.write("tsconfig.base.json", "{ \"compilerOptions\": { \"stripInternal\": true } }\n");
    let warm = h.run_with("build -u --dir build", &all);
    assert!(warm.ok, "{}", warm.out);
    assert!(!dts(&h).contains("hidden"), "a cached build kept the declarations of the tsconfig's old content: {}", dts(&h));
}

/// Compile and test reuse are opt-in (lint and preview reuse are on by default). `BITX_COMPILE_CACHE=1` (or
/// workspace.jsonc's `compileCache`) turns compile reuse on, `BITX_TEST_CACHE=1` (or `testCache`) test reuse, `=0`
/// turns either off for a run, and workspace.jsonc's `taskCache: false` turns the whole cache off for a team.
#[test]
fn compile_and_test_reuse_are_opt_in_and_a_workspace_can_turn_the_cache_off() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/{c}.spec.js"), &jest_spec(&h, c, false));
    }
    h.bit("install");
    let all = ("BITX_BUILD_OUTPUT", "all");
    let cold = h.run_with("build -u --dir build", &[all]);
    assert!(cold.ok, "{}", cold.out);
    let warm = h.run_with("build -u --dir build", &[all]);
    assert!(warm.ok && reused(&warm.out, "JestTest").is_none(), "tests were reused by default: {}", warm.out);
    assert!(reused(&warm.out, TS_COMPILE).is_none() && reused(&warm.out, "BabelCompiler").is_none(), "compile output was reused by default: {}", warm.out);
    assert_eq!(test_runs(&h).len(), 4, "the tests didn't run on every build");

    // tests: the variable, then workspace.jsonc (the variable at 0 turning it off for a run)
    let opted = h.run_with("build -u --dir build", &[all, ("BITX_TEST_CACHE", "1")]);
    let again = h.run_with("build -u --dir build", &[all, ("BITX_TEST_CACHE", "1")]);
    assert!(opted.ok && again.ok && reused(&again.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "BITX_TEST_CACHE=1 didn't reuse test results: {}", again.out);
    // (workspace.jsonc is an input of every key: the first build after the edit misses)
    set_workspace_key(&h, "testCache", json!(true));
    let edited = h.run_with("build -u --dir build", &[all]);
    let config = h.run_with("build -u --dir build", &[all]);
    assert!(edited.ok && config.ok && reused(&config.out, "JestTest").is_some_and(|l| l.contains("2 of 2")), "workspace.jsonc's testCache didn't reuse test results: {}", config.out);
    let off_for_run = h.run_with("build -u --dir build", &[all, ("BITX_TEST_CACHE", "0")]);
    assert!(off_for_run.ok && reused(&off_for_run.out, "JestTest").is_none(), "BITX_TEST_CACHE=0 reused test results: {}", off_for_run.out);

    let opted = h.run_with("build -u --dir build", &[all, ("BITX_COMPILE_CACHE", "1")]);
    let again = h.run_with("build -u --dir build", &[all, ("BITX_COMPILE_CACHE", "1")]);
    assert!(opted.ok && again.ok && (reused(&again.out, TS_COMPILE).is_some() || reused(&again.out, "BabelCompiler").is_some()), "BITX_COMPILE_CACHE=1 didn't reuse compile output: {}", again.out);

    set_workspace_key(&h, "taskCache", json!(false));
    let first = h.run_with("build -u --dir build", &[all, ("BITX_COMPILE_CACHE", "1")]);
    let off = h.run_with("build -u --dir build", &[all, ("BITX_COMPILE_CACHE", "1")]);
    assert!(first.ok && off.ok && !off.out.contains("reused its cached results"), "workspace.jsonc's taskCache: false didn't turn the cache off: {}", off.out);
}
