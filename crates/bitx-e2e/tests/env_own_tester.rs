//! `bitx test` with an env's own tester class - one bitx has no native runner for, here named after the standard one
//! (`FrameworkVitestTester`, as a framework's Vitest tester that prepares the framework per component is): it runs
//! through the env, as legacy's TesterService runs it (`env.tester()` instantiated, `test(context)` with the spec
//! files), never as the standard Vitest tester with bitx's config.

use crate::common;

use common::*;
use std::process::Command;

const ENV: &str = r#"const fs = require('fs');
class FrameworkVitestTester {
  constructor(context) { this.envId = context.envId; }
  async test(context) {
    const components = context.patterns.toArray().map(([component, entry]) => {
      const testFiles = entry.paths.map((p) => {
        const failed = fs.readFileSync(p.path, 'utf8').includes('FAIL') ? 1 : 0;
        return { file: p.relative, pass: 1 - failed, failed, pending: 0, tests: [] };
      });
      console.log(`framework tester: ${component.id.toStringWithoutVersion()} ${entry.paths.map((p) => p.relative).join(',')} on ${this.envId.toStringWithoutVersion()}`);
      return { componentId: component.id, results: { testFiles } };
    });
    return { components };
  }
}
class FrameworkEnv {
  constructor() { this.name = 'framework-env'; }
  tester() {
    return (context) => new FrameworkVitestTester(context);
  }
}
module.exports.default = new FrameworkEnv();
"#;

fn workspace() -> Helper {
    let h = Helper::new();
    h.remove("package.json");
    h.write("framework-env/framework-env.bit-env.js", ENV);
    h.write("framework-env/index.js", "module.exports = require('./framework-env.bit-env');\n");
    h.bit("add framework-env");
    h.bit("envs set framework-env teambit.harmony/empty-env");
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp1/comp1.spec.js", "// passes\n");
    h.bit("add comp1");
    h.bit("envs set comp1 my-scope/framework-env");
    h
}

#[test]
fn an_env_s_own_tester_runs_through_the_env() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = workspace();
    let r = h.run("test");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("framework tester: my-scope/comp1 comp1.spec.js on my-scope/framework-env"), "{}", r.out);
    // a failure it reports fails the run
    h.write("comp1/comp1.spec.js", "// FAIL\n");
    let r = h.run("test");
    assert!(!r.ok, "{}", r.out);
}

/// An env's own tester reporting failed tests (legacy's Tests: a test's `failureErrOrStr` with its stack): in CI each one
/// is annotated at its spec file's line, and the run's failure names it - what the pull request's comment and check say.
const FAILING_ENV: &str = r#"class FailingTester {
  async test(context) {
    const components = context.patterns.toArray().map(([component, entry]) => ({
      componentId: component.id,
      results: {
        testFiles: entry.paths.map((p) => ({
          file: p.relative,
          pass: 1,
          failed: 1,
          pending: 0,
          tests: [
            { ancestor: [], name: 'passes', status: 'passed', duration: 1 },
            { ancestor: [], name: 'adds two', status: 'failed', duration: 2, failureErrOrStr: { message: 'expected 3 to be 4', stack: `AssertionError: expected 3 to be 4\n    at Context.<anonymous> (${p.path}:3:15)\n    at node_modules/runner/index.js:1:1` } },
          ],
        })),
      },
    }));
    return { components };
  }
}
class FailingEnv {
  constructor() { this.name = 'failing-env'; }
  tester() {
    return () => new FailingTester();
  }
}
module.exports.default = new FailingEnv();
"#;

#[test]
fn an_env_s_own_tester_s_failed_test_is_named_at_its_line() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = workspace();
    h.write("framework-env/framework-env.bit-env.js", FAILING_ENV);
    let summary = h.root.join("step-summary.md");
    let r = h.run_with("test", &[("GITHUB_ACTIONS", "true"), ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap())]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("::error file=comp1/comp1.spec.js,line=3,col=15,title=Test failed · adds two · my-scope/comp1::AssertionError: expected 3 to be 4"), "{}", r.out);
    assert!(r.out.contains("1 component · 1 failed test"), "{}", r.out);
    let md = std::fs::read_to_string(&summary).unwrap();
    assert!(md.contains("❌ failed: 1 failed test") && md.contains("`comp1/comp1.spec.js:3` Test failed · adds two"), "{md}");
}

/// An env's own tester whose Tests don't serialize (a circular value): its legacy report (`test --json`, the results a
/// sign records) can't be written, which never fails a passing run.
const CIRCULAR_ENV: &str = r#"class CircularTester {
  async test(context) {
    const components = context.patterns.toArray().map(([component, entry]) => {
      const results = { testFiles: entry.paths.map((p) => ({ file: p.relative, pass: 1, failed: 0, pending: 0, tests: [{ ancestor: [], name: 'passes', status: 'passed', duration: 1 }] })) };
      results.self = results;
      return { componentId: component.id, results };
    });
    return { components };
  }
}
class CircularEnv {
  constructor() { this.name = 'circular-env'; }
  tester() {
    return () => new CircularTester();
  }
}
module.exports.default = new CircularEnv();
"#;

#[test]
fn an_env_s_own_tester_s_unserializable_results_dont_fail_the_run() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = workspace();
    h.write("framework-env/framework-env.bit-env.js", CIRCULAR_ENV);
    let r = h.run("test --json");
    assert!(r.ok, "{}", r.out);
}
