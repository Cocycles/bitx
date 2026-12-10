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
