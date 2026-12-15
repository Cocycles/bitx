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
    let mut out: BTreeMap<String, Vec<u8>> =
        files_under(&h.path(&format!("build/{comp}/artifacts/preview")))
            .into_iter()
            .map(|(k, v)| (format!("artifacts/preview/{k}"), v))
            .collect();
    for (k, v) in files_under(&h.path(&format!("build/{comp}/dist"))) {
        if k.starts_with("preview-") {
            out.insert(format!("dist/{k}"), v);
        }
    }
    assert!(
        out.keys().any(|k| k.starts_with("artifacts/preview/")),
        "no preview bundle for {comp}: {:?}",
        out.keys().collect::<Vec<_>>()
    );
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
            let Some(sep) = rest.chars().next().filter(|c| *c == '-' || *c == '_') else {
                continue;
            };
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
    files
        .iter()
        .map(|(k, v)| (norm(k), norm(&String::from_utf8_lossy(v))))
        .collect()
}

/// [`without_timestamps`], and webpack's module ids renumbered by first appearance. Two uncached builds' bundles
/// differ in more than the timestamp now and then: webpack's deterministic module ids hash each module's name into a
/// 3-digit space, and the entry module's name has the link file's timestamp - when its id collides with another
/// module's, one of them moves (about 0.2% of builds for comp1's three modules). What the cache promises is the first
/// build's bytes; what an uncached build writes is the same bundle up to these.
fn without_build_variance(files: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, String> {
    without_timestamps(files)
        .into_iter()
        .map(|(k, v)| (k, renumber_module_ids(&v)))
        .collect()
}

/// A bundle with each webpack module id (a `{123(`/`,123(` module key, a `__webpack_require__(123)` call) as `<mN>`,
/// N its order of first appearance.
fn renumber_module_ids(js: &str) -> String {
    let b = js.as_bytes();
    let mut ids: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit()
            || (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'$'))
        {
            out.push(js[i..].chars().next().unwrap());
            i += js[i..].chars().next().unwrap().len_utf8();
            continue;
        }
        let end = i + b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        let (prev, next) = (
            if i > 0 { b[i - 1] } else { 0 },
            b.get(end).copied().unwrap_or(0),
        );
        let key = (prev == b'{' || prev == b',') && next == b'(';
        let call = prev == b'('
            && next == b')'
            && js[..i - 1]
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .ends_with("__webpack_require__");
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
    assert!(
        renumber_module_ids(a).contains("m.x=10"),
        "other numbers stay"
    );
    assert_ne!(
        renumber_module_ids(a),
        renumber_module_ids(&a.replace("m.x=10", "m.x=11"))
    );
}

fn reused(out: &str, task: &str) -> Option<String> {
    let at = out.find(&format!("bitx: {task} reused its cached results for "))?;
    Some(out[at..].lines().next().unwrap().to_string())
}

/// comp1 -> comp2 on the node env, each with a composition (its preview bundles the component's code).
fn preview_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/{c}.composition.js"),
            &format!("const comp = require('./index');\nexport const Basic = () => comp();\n"),
        );
    }
    h.bit("install");
    h
}

#[test]
fn a_second_build_reuses_the_preview_bundles_byte_for_byte() {
    let h = preview_ws();
    let first = h.bit("build --dir build");
    assert!(
        first.contains("GeneratePreview") && reused(&first, "GeneratePreview").is_none(),
        "{first}"
    );
    let cold = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];

    let second = h.bit("build --dir build");
    assert_eq!(reused(&second, "GeneratePreview").as_deref(), Some(&*format!("bitx: GeneratePreview reused its cached results for 2 of 2 components (teambit.harmony/node)")), "{second}");
    let warm = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];
    assert_eq!(
        warm, cold,
        "the reused bundles are the files the first build wrote"
    );

    // and what an uncached build writes, up to legacy's own build-to-build variance (its link-file timestamp and the
    // module ids webpack derives from it)
    let uncached = h.run_with("build --dir build", NO_CACHE);
    assert!(
        uncached.ok && reused(&uncached.out, "GeneratePreview").is_none(),
        "{}",
        uncached.out
    );
    for (i, c) in ["comp1", "comp2"].iter().enumerate() {
        assert_eq!(
            without_build_variance(&preview_output(&h, c)),
            without_build_variance(&cold[i]),
            "{c}"
        );
    }
}

#[test]
fn changing_a_file_invalidates_the_envs_preview_bundles() {
    let h = preview_ws();
    h.bit("build --dir build");
    let bundle = |c: &str| {
        preview_output(&h, c)
            .into_iter()
            .filter(|(k, _)| k.starts_with("artifacts/"))
            .map(|(_, v)| String::from_utf8_lossy(&v).to_string())
            .collect::<String>()
    };
    // a component's bundle depends on the others compiled with it (the exports the bundler mangles, its chunks): one
    // component changing bundles the env's components again, as an uncached build does
    h.write("comp1/index.js", "const comp2 = require('@cache-scope/comp2');\nmodule.exports = () => 'comp1 changed and ' + comp2();\n");
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
    assert!(
        bundle("comp1").contains("comp1 changed"),
        "comp1's bundle was made from its new code"
    );
    let rebuilt = [preview_output(&h, "comp1"), preview_output(&h, "comp2")];
    // and those bundles are what the next build reuses
    let again = h.bit("build --dir build");
    assert!(
        reused(&again, "GeneratePreview").is_some_and(|l| l.contains("2 of 2")),
        "{again}"
    );
    assert_eq!(
        [preview_output(&h, "comp1"), preview_output(&h, "comp2")],
        rebuilt
    );

    // a dependency changing (its dist is an input of its dependents' bundles) does too
    h.write(
        "comp2/index.js",
        "module.exports = () => 'comp2 changed';\n",
    );
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
    assert!(bundle("comp1").contains("comp2 changed") && bundle("comp2").contains("comp2 changed"));
}

// ---------------------------------------------------------------- a teambit.defender/linter task in the build

/// A stand-in env whose build lints (a LinterTask: the run's totals decide whether a component's output is an error
/// or a warning), logging the components each lint run gets, and writing what the task gave each component.
const LINT_ENV: &str = r#"// @ts-nocheck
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
      return { component: c, output: `${c.id.toStringWithoutVersion()}: ${e} error(s), ${w} warning(s)`, totalErrorCount: e, totalFatalErrorCount: 0, totalFixableErrorCount: 0, totalFixableWarningCount: 0, totalWarningCount: w, isClean: !e && !w, results: [{ filePath: 'index.js', errorCount: e, warningCount: w }] };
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
    let h = Helper::with_remote(R);
    h.write("lint-env/lint-env.bit-env.ts", LINT_ENV);
    h.write(
        "lint-env/index.ts",
        "export { LintEnv } from './lint-env.bit-env';\n",
    );
    h.bit("add lint-env");
    h.bit("env set lint-env teambit.envs/env");
    h.write(
        "comp1/index.js",
        "// LINT_WARNING\nmodule.exports = () => 'comp1';\n",
    );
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

/// What the lint task gave each component in the last build (its report in the build's capsules).
fn lint_reports(h: &Helper) -> BTreeMap<String, Value> {
    let caches = h
        .root
        .join("home")
        .join(if cfg!(windows) {
            "AppData/Local"
        } else {
            "Library/Caches"
        })
        .join("bitx")
        .join("capsules");
    let root = fs::read_dir(&caches)
        .unwrap()
        .flatten()
        .find(|e| e.file_type().unwrap().is_dir())
        .unwrap()
        .path();
    ["comp1", "comp2"]
        .iter()
        .map(|c| {
            (
                c.to_string(),
                serde_json::from_slice(
                    &fs::read(root.join(c).join("artifacts/lint/report.json")).unwrap(),
                )
                .unwrap(),
            )
        })
        .collect()
}

fn lint_runs(h: &Helper) -> Vec<String> {
    fs::read_to_string(h.path("lint-runs.log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_build_lints_only_the_components_that_changed_and_reports_what_an_uncached_lint_does() {
    let h = lint_build_ws();
    let first = h.run("build --dir build");
    assert_eq!(
        lint_runs(&h),
        [format!("{R}/comp1,{R}/comp2")],
        "{}",
        first.out
    );
    let cold = lint_reports(&h);
    assert_eq!(
        cold["comp1"]["warnings"],
        json!([format!("{R}/comp1: 0 error(s), 1 warning(s)")]),
        "{cold:?}"
    );

    // nothing changed: the linter doesn't run, the task gives every component the same result
    let second = h.run("build --dir build");
    assert_eq!(
        lint_runs(&h).len(),
        1,
        "the linter ran again: {}",
        second.out
    );
    assert!(
        reused(&second.out, "StandInLint").is_some_and(|l| l.contains("2 of 2")),
        "{}",
        second.out
    );
    assert_eq!(lint_reports(&h), cold);

    // comp2 gets a lint error: only comp2 is linted, and comp1's cached warning becomes an error of the task, as the
    // run's totals now have an error - as an uncached build reports it
    h.write(
        "comp2/index.js",
        "// LINT_ERROR\nmodule.exports = () => 'comp2';\n",
    );
    let third = h.run("build --dir build");
    assert_eq!(
        lint_runs(&h).last().map(String::as_str),
        Some(&*format!("{R}/comp2")),
        "{}",
        third.out
    );
    let cached = lint_reports(&h);
    assert_eq!(
        cached["comp1"]["errors"],
        json!([format!("{R}/comp1: 0 error(s), 1 warning(s)")]),
        "{cached:?}"
    );
    let uncached = h.run_with("build --dir build", NO_CACHE);
    assert_eq!(
        lint_runs(&h).last().map(String::as_str),
        Some(&*format!("{R}/comp1,{R}/comp2")),
        "{}",
        uncached.out
    );
    assert_eq!(
        lint_reports(&h),
        cached,
        "the cached build's lint results are an uncached build's"
    );
    assert_eq!(third.ok, uncached.ok);
}

// ---------------------------------------------------------------- bitx lint

/// `lint --json` without its timing.
fn lint_json(h: &Helper, env: &[(&str, &str)]) -> Value {
    let r = h.run_with("lint --json", env);
    let start = r
        .out
        .find('{')
        .unwrap_or_else(|| panic!("no JSON:\n{}", r.out));
    let mut v: Value =
        serde_json::from_str(&r.out[start..]).unwrap_or_else(|e| panic!("{e}\n{}", r.out));
    v.as_object_mut().unwrap().remove("duration");
    v
}

/// The lint results bitx reused in its last run, from its log.
fn lint_reused(h: &Helper) -> Option<String> {
    let log = fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    let last_run = log.rsplit("] bitx ").next().unwrap_or_default().to_string();
    last_run
        .lines()
        .find(|l| l.contains("components' results reused"))
        .map(|l| l.trim().to_string())
}

#[test]
fn lints_cached_results_are_an_uncached_lints_including_after_an_edit() {
    let h = Helper::new();
    h.write(
        "comp1/index.js",
        "module.exports = () => undefinedVariable;\n",
    );
    h.write("comp2/index.js", "module.exports = () => 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    for c in ["comp1", "comp2"] {
        h.bit(&format!("envs set {c} teambit.react/react"));
    }
    let cold = lint_json(&h, &[]);
    assert!(lint_reused(&h).is_none());
    assert!(
        cold["lintResults"]["totalErrorCount"].as_u64().unwrap() >= 1,
        "{cold}"
    );
    let warm = lint_json(&h, &[]);
    assert!(
        lint_reused(&h).is_some_and(|l| l.contains("2 of 2")),
        "{:?}",
        lint_reused(&h)
    );
    assert_eq!(warm, cold);
    assert_eq!(lint_json(&h, NO_CACHE), cold);

    // comp2 gets an error, comp1 is fixed: each is linted again, both as an uncached run reports them
    h.write(
        "comp2/index.js",
        "module.exports = () => anotherUndefined;\n",
    );
    let edited = lint_json(&h, &[]);
    assert!(
        lint_reused(&h).is_some_and(|l| l.contains("1 of 2")),
        "{:?}",
        lint_reused(&h)
    );
    assert_eq!(edited, lint_json(&h, NO_CACHE));
    assert_ne!(edited, cold);
    h.write("comp1/index.js", "module.exports = () => 1;\n");
    let fixed = lint_json(&h, &[]);
    assert_eq!(fixed, lint_json(&h, NO_CACHE));
    assert_eq!(
        fixed["lintResults"]["totalComponentsWithErrorCount"], 1,
        "{fixed}"
    );
}

#[test]
fn clear_cache_drops_the_task_cache() {
    let h = preview_ws();
    h.bit("build --dir build");
    let tasks = h.root.join("home/.bitx/cache/tasks");
    assert!(
        fs::read_dir(&tasks).is_ok_and(|mut d| d.next().is_some()),
        "the build cached its preview bundles"
    );
    h.bit("clear-cache");
    assert!(
        fs::read_dir(&tasks).map(|d| d.count()).unwrap_or(0) == 0,
        "clear-cache left the task cache"
    );
    let out = h.bit("build --dir build");
    assert!(reused(&out, "GeneratePreview").is_none(), "{out}");
}
