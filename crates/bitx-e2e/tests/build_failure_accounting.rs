//! A task Bit's builder fails ("has failed", the tasks depending on it skipped) is a failure everywhere bitx reports
//! the build: its error printed under its component, the task counted failed in the env's summary and the totals, the
//! pipeline's closing line, the exit code, and `ci verify` / `ci pr --build`, which export nothing. Stand-in envs,
//! offline: comp1 is on app-env, whose compile task (a teambit.compilation/compiler task, as a TypeScript compile)
//! type-checks the source of the components it depends on, like a TypeScript compile following a package's `types`
//! to its `.ts` source; comp2 is on lib-env, whose compile copies its files and checks nothing. A type error in
//! comp2's source is comp1's compile failure - lib-env's own compile never reports it.

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "fail-scope";

/// lib-env: a compile task that copies and checks nothing (an env serving TypeScript source as is).
const LIB_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

class CopyCompile {
  readonly aspectId = 'teambit.compilation/compiler';
  readonly name = 'CopyCompile';
  readonly description = 'copies the sources to dist';
  async execute(context: any) {
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c: any) => {
      fs.mkdirSync(path.join(c.path, 'dist'), { recursive: true });
      fs.copyFileSync(path.join(c.path, 'index.js'), path.join(c.path, 'dist', 'index.js'));
      return { component: c.component };
    });
    return { componentsResults };
  }
}

export class LibEnv {
  name = 'lib-env';
  build() {
    return { compute: () => [new CopyCompile()] };
  }
}

export default new LibEnv();
"#;

/// app-env: a compile task type-checking its components and the in-build components they depend on (a diagnostic
/// is `<file>(1,1): error TS…`, on the component compiled, as a TypeScript compile puts them), and a task after it.
/// A source saying `TYPE_ERROR` has a type error; one saying `SILENT_FAIL` makes the compile fail its component with
/// an empty error.
const APP_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

class TypeCheckCompile {
  readonly aspectId = 'teambit.compilation/compiler';
  readonly name = 'TypeCheckCompile';
  readonly description = 'type-checks and compiles';
  async execute(context: any) {
    const network = context.capsuleNetwork;
    const seeders = [...network.seedersCapsules];
    const others = [...network.graphCapsules].filter((g: any) => !seeders.some((s: any) => s.path === g.path));
    const componentsResults = seeders.map((c: any) => {
      const errors: any[] = [];
      const src = (dir: string) => (fs.existsSync(path.join(dir, 'index.js')) ? fs.readFileSync(path.join(dir, 'index.js'), 'utf8') : '');
      for (const dir of [c.path, ...others.map((o: any) => o.path)]) {
        if (src(dir).includes('TYPE_ERROR')) errors.push(`${path.join(dir, 'index.js')}(1,1): error TS2322: Type 'string' is not assignable to type 'number'.`);
      }
      if (src(c.path).includes('SILENT_FAIL')) errors.push(new Error(''));
      if (!errors.length) {
        fs.mkdirSync(path.join(c.path, 'dist'), { recursive: true });
        fs.copyFileSync(path.join(c.path, 'index.js'), path.join(c.path, 'dist', 'index.js'));
      }
      return { component: c.component, errors };
    });
    return { componentsResults };
  }
}

class AfterCompile {
  readonly aspectId = 'fail-scope/app-env';
  readonly name = 'AfterCompile';
  readonly description = 'runs on the compiled output';
  readonly dependencies = ['teambit.compilation/compiler'];
  async execute(context: any) {
    return { componentsResults: context.capsuleNetwork.seedersCapsules.map((c: any) => ({ component: c.component })) };
  }
}

export class AppEnv {
  name = 'app-env';
  build() {
    return { compute: () => [new TypeCheckCompile(), new AfterCompile()] };
  }
}

export default new AppEnv();
"#;

const COMP2_OK: &str = "module.exports = () => 'comp2';\n";

/// A workspace with both envs (compiled, installed), comp1 (app-env) depending on comp2 (lib-env).
fn two_envs_ws() -> Helper {
    let h = Helper::with_remote(R);
    for (env, class, code) in [("lib-env", "LibEnv", LIB_ENV), ("app-env", "AppEnv", APP_ENV)] {
        h.write(&format!("{env}/{env}.bit-env.ts"), code);
        h.write(&format!("{env}/index.ts"), &format!("export {{ {class} }} from './{env}.bit-env';\n"));
        h.bit(&format!("add {env}"));
        h.bit(&format!("env set {env} teambit.envs/env"));
    }
    h.populate_in(R, 2);
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/app-env"));
    h.bit(&format!("env set comp2 {R}/lib-env"));
    h.bit("install");
    h
}

/// `bitx build` of both components, every task shown (as in CI).
fn build(h: &Helper, env: &[(&str, &str)]) -> Run {
    let mut all = vec![("BITX_BUILD_OUTPUT", "all")];
    all.extend_from_slice(env);
    h.run_with("build --unmodified", &all)
}

/// A failed build as bitx must report it: the error under its component, the compile counted failed (and its
/// dependent skipped, not passed), the pipeline's line and the exit code saying so.
fn assert_failed(r: &Run, error: &str) {
    assert!(!r.ok, "the build passed:\n{}", r.out);
    assert!(r.out.contains("has failed"), "{}", r.out);
    assert!(r.out.contains(error), "the error isn't printed:\n{}", r.out);
    assert!(r.out.contains(&format!("component: {R}/comp1")), "{}", r.out);
    assert!(r.out.contains("Failed task 1: \"teambit.compilation/compiler:TypeCheckCompile\""), "{}", r.out);
    assert!(r.out.contains(" 1 failed. "), "the failure isn't counted:\n{}", r.out);
    assert!(r.out.contains("Failed in") && !r.out.contains("Succeeded in"), "the pipeline's line says it succeeded:\n{}", r.out);
}

/// comp2's type error, found by comp1's compile (lib-env's compile checks nothing), fails comp1's compile: printed,
/// counted, exit 1 - with the task cache on, run after run - and the build passes once it's fixed.
#[test]
fn a_type_error_another_envs_compile_doesnt_check_fails_the_build_run_after_run() {
    let h = two_envs_ws();
    h.write("comp2/index.js", "// TYPE_ERROR\nmodule.exports = () => 'comp2';\n");
    let first = build(&h, &[]);
    assert_failed(&first, "error TS2322: Type 'string' is not assignable to type 'number'.");
    // (the env joins the capsule's path with node's `path`: `\` on Windows)
    assert!(first.out.contains("comp2/index.js(1,1)") || first.out.contains("comp2\\index.js(1,1)"), "the diagnostic names comp2's file:\n{}", first.out);
    // a failed run leaves nothing a later one replays as a success
    let second = build(&h, &[]);
    assert_failed(&second, "error TS2322");
    let uncached = build(&h, &[("BITX_TASK_CACHE", "0")]);
    assert_failed(&uncached, "error TS2322");

    h.write("comp2/index.js", COMP2_OK);
    let fixed = build(&h, &[]);
    assert!(fixed.ok, "{}", fixed.out);
    assert!(fixed.out.contains(" 0 failed. 0 skipped."), "{}", fixed.out);
    assert!(fixed.out.contains("Succeeded in"), "{}", fixed.out);
}

/// A compile that fails its component with an error saying nothing still fails the build, with a reason.
#[test]
fn a_compile_failing_without_a_message_is_counted_failed_with_a_reason() {
    let h = two_envs_ws();
    h.write("comp1/index.js", "// SILENT_FAIL\nconst comp2 = require('@fail-scope/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();\n");
    let r = build(&h, &[]);
    assert_failed(&r, "the task failed this component without an error message");
}

// ---------------------------------------------------------------- ci verify and ci pr --build

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn remote_lanes(h: &Helper) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(h.root.join(R).join("index.json")) else { return Vec::new() };
    let v: Value = serde_json::from_str(&text).unwrap();
    v["lanes"].as_array().into_iter().flatten().filter_map(|l| l["id"]["name"].as_str().map(String::from)).collect()
}

/// `ci verify` fails on the type error; `ci pr --build` fails, rolls back and exports nothing.
#[test]
fn ci_verify_and_ci_pr_build_fail_on_the_compile_failure_and_export_nothing() {
    let h = two_envs_ws();
    h.bit("tag -m initial");
    h.bit("export");
    h.write(".gitignore", ".bit/\nnode_modules/\nbuild/\n");
    let origin = h.root.join("origin.git");
    Command::new("git").args(["init", "-q", "--bare", "-b", "main"]).arg(&origin).output().unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "feature/type-error"]);
    h.write("comp2/index.js", "// TYPE_ERROR\nmodule.exports = () => 'comp2';\n");
    git(&h, &["commit", "-q", "-am", "feat: a type error"]);

    let verify = h.run("ci verify");
    assert!(!verify.ok, "ci verify passed:\n{}", verify.out);
    assert!(verify.out.contains("error TS2322"), "{}", verify.out);
    // the error names the workspace's file, not the build's capsule
    assert!(verify.out.contains("comp2/index.js(1,1): error TS2322"), "{}", verify.out);
    assert!(!verify.out.lines().any(|l| l.contains("/capsules/") && l.contains("error TS2322")), "{}", verify.out);

    let r = h.run("ci pr --build");
    assert!(!r.ok, "ci pr --build passed:\n{}", r.out);
    assert!(r.out.contains("Failed task 1: \"teambit.compilation/compiler:TypeCheckCompile\"") && r.out.contains("error TS2322"), "{}", r.out);
    assert!(remote_lanes(&h).is_empty(), "nothing exported");
}

// ---------------------------------------------------------------- ci verify runs the tester inside the build

/// gated-env: a compile that fails every component, the tester (depending on the compile, as an env's tester does)
/// and a task after it that throws when it runs - as a linter whose plugin the failed setup left out. Legacy's
/// pipeline skips every task after a failure once a task depending on the failed one comes up: the tester.
const GATED_ENV: &str = r#"const fs = require('fs');
const path = require('path');
const says = (c: any, what: string) => fs.existsSync(path.join(c.path, 'index.js')) && fs.readFileSync(path.join(c.path, 'index.js'), 'utf8').includes(what);

class FailingCompile {
  readonly aspectId = 'teambit.compilation/compiler';
  readonly name = 'FailingCompile';
  readonly description = 'fails a component whose source says COMPILE_FAILS';
  async execute(context: any) {
    return { componentsResults: context.capsuleNetwork.seedersCapsules.map((c: any) => ({ component: c.component, errors: says(c, 'COMPILE_FAILS') ? [new Error('GATED_COMPILE_FAILED')] : [] })) };
  }
}

class GateTest {
  readonly aspectId = 'teambit.defender/tester';
  readonly name = 'GateTest';
  readonly description = 'fails a test (as Jest reports one) of a component whose source says TEST_FAILS';
  readonly dependencies = ['teambit.compilation/compiler'];
  async execute(context: any) {
    return { componentsResults: context.capsuleNetwork.seedersCapsules.map((c: any) => ({ component: c.component, errors: says(c, 'TEST_FAILS') ? [new Error('  ● comp1 › GATED_TEST_FAILED\n\n    expect(received).toBe(expected)\n\n    Expected: 2\n    Received: 1\n')] : [] })) };
  }
}

class ThrowingLint {
  readonly aspectId = 'teambit.defender/linter';
  readonly name = 'ThrowingLint';
  readonly description = 'throws when it runs after a failed compile';
  async execute(context: any) {
    if (context.capsuleNetwork.seedersCapsules.some((c: any) => says(c, 'COMPILE_FAILS'))) throw new Error('GATED_LINT_THREW');
    return { componentsResults: context.capsuleNetwork.seedersCapsules.map((c: any) => ({ component: c.component })) };
  }
}

export class GatedEnv {
  name = 'gated-env';
  build() {
    return { compute: () => [new FailingCompile(), new GateTest(), new ThrowingLint()] };
  }
}

export default new GatedEnv();
"#;

/// A workspace with gated-env (compiled, installed) and comp1 on it.
fn gated_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.write("gated-env/gated-env.bit-env.ts", GATED_ENV);
    h.write("gated-env/index.ts", "export { GatedEnv } from './gated-env.bit-env';\n");
    h.bit("add gated-env");
    h.bit("env set gated-env teambit.envs/env");
    h.populate_in(R, 1);
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/gated-env"));
    h.bit("install");
    h
}

/// `ci verify` of a workspace whose env's compile fails: its build runs the tester task, as legacy's `ci verify`
/// does, so the tasks after the failure are skipped (none throws) and the pipeline's summary counts them.
#[test]
fn ci_verify_runs_the_tester_in_the_build_so_a_failed_compile_skips_the_rest() {
    let h = gated_ws();
    h.write("comp1/index.js", "// COMPILE_FAILS\nmodule.exports = () => 'comp1';\n");
    let r = h.run_with("ci verify", &[("BITX_BUILD_OUTPUT", "all")]);
    assert!(!r.ok, "ci verify passed:\n{}", r.out);
    assert!(r.out.contains("GATED_COMPILE_FAILED"), "the compile's error isn't reported:\n{}", r.out);
    assert!(!r.out.contains("GATED_LINT_THREW") && !r.out.contains("the pipeline stopped"), "a task after the failed compile ran:\n{}", r.out);
    assert!(r.out.contains("task \"teambit.defender/tester:GateTest\" has skipped due to \"teambit.compilation/compiler:FailingCompile\" failure"), "{}", r.out);
    let summary = r.out.lines().find(|l| l.contains("Total ") && l.contains(" skipped.")).unwrap_or_else(|| panic!("no pipeline summary:\n{}", r.out));
    assert!(summary.contains(" 1 failed. ") && !summary.contains(" 0 skipped."), "the summary doesn't count the skipped tasks: {summary}\n{}", r.out);
}

/// The same failed compile, every component's tests run by its own test script (their envs' testers leave them out): the tester is
/// still skipped for the failed compile it depends on - said so - and so is every task after it (none throws).
#[test]
fn ci_verify_skips_a_script_tested_envs_tester_after_a_failed_compile() {
    let h = gated_ws();
    h.write("comp1/index.js", "// COMPILE_FAILS\nmodule.exports = () => 'comp1';\n");
    h.write("comp1/index.spec.js", "it('runs', () => {});\n");
    h.write("comp1/package.json", r#"{ "scripts": { "test": "node -e 0" } }"#);
    // (the env component too: no other env's tester runs - one would mark the failed compile for the builder first,
    // and the tasks after it would be skipped whatever gated-env's tester did)
    h.write("gated-env/index.spec.js", "it('runs', () => {});\n");
    h.write("gated-env/package.json", r#"{ "scripts": { "test": "node -e 0" } }"#);
    let r = h.run_with("ci verify", &[("BITX_BUILD_OUTPUT", "all")]);
    assert!(!r.ok, "ci verify passed:\n{}", r.out);
    assert!(r.out.contains("GATED_COMPILE_FAILED"), "{}", r.out);
    assert!(!r.out.contains("GATED_LINT_THREW") && !r.out.contains("the pipeline stopped"), "a task after the failed compile ran:\n{}", r.out);
    assert!(r.out.contains("task \"teambit.defender/tester:GateTest\" has skipped due to \"teambit.compilation/compiler:FailingCompile\" failure"), "{}", r.out);
    assert!(!r.out.contains("own test scripts run instead"), "the tester's skip isn't the failed compile's:\n{}", r.out);
}

/// A build failing on its tester task only: `ci verify` says the tests failed (the pull request's comment and the
/// job summary show it), from the pipeline's results - the tests run once, in the build.
#[test]
fn ci_verify_reports_the_pipelines_test_failure() {
    let h = gated_ws();
    h.write("comp1/index.js", "// TEST_FAILS\nmodule.exports = () => 'comp1';\n");
    let r = h.run_with("ci verify", &[("BITX_BUILD_OUTPUT", "all")]);
    assert!(!r.ok, "ci verify passed:\n{}", r.out);
    assert!(r.out.contains("GATED_TEST_FAILED"), "{}", r.out);
    assert!(r.out.contains("error: tests failed: 1 failed test in fail-scope/gated-env"), "the failure doesn't say which tests failed:\n{}", r.out);
    assert!(!r.out.contains("🧪"), "the tests ran again after the build:\n{}", r.out);
}
