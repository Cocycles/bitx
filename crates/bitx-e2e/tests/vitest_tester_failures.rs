//! `bitx test` with an env's Vitest tester (`VitestTester`, run natively): a failed test's results reach bitx - in CI
//! it's annotated once at its spec file's line with its assertion (not also by Vitest's own GitHub reporter), and the
//! run's failure names it, what the pull request's comment and check say; a spec file that doesn't load is said
//! apart from a failed test; no `envFile` deprecation from the config bitx gives Vite.

use crate::common;

use common::*;
use std::process::Command;

const ENV: &str = r#"// (bitx reads the tester from the source: the env isn't loaded to run it)
const VitestTester = { from: (options) => options };
class VitestEnv {
  constructor() { this.name = 'vitest-env'; }
  tester() {
    return VitestTester.from({ config: require.resolve('./vitest.config.mjs') });
  }
}
module.exports.default = new VitestEnv();
"#;

const FAILING: &str = "it('passes', () => {\n  expect(1).toBe(1);\n});\nit('adds two', () => {\n  expect(1 + 2).toBe(4);\n});\n";

fn workspace(spec: &str) -> Helper {
    let h = Helper::new();
    h.remove("package.json");
    h.write("vitest-env/vitest-env.bit-env.js", ENV);
    h.write(
        "vitest-env/vitest.config.mjs",
        "export default { test: { environment: 'node' } };\n",
    );
    h.write(
        "vitest-env/index.js",
        "module.exports = require('./vitest-env.bit-env');\n",
    );
    h.bit("add vitest-env");
    h.bit("envs set vitest-env teambit.harmony/empty-env");
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp1/comp1.spec.js", spec);
    h.bit("add comp1");
    h.bit("envs set comp1 my-scope/vitest-env");
    h.bit("install vitest@4.1.12");
    h
}

fn github(h: &Helper) -> (Run, String) {
    let summary = h.root.join("step-summary.md");
    let r = h.run_with(
        "test",
        &[
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
        ],
    );
    let md = std::fs::read_to_string(&summary).unwrap_or_default();
    (r, md)
}

#[test]
fn a_failed_vitest_test_is_annotated_once_at_its_line_and_named() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = workspace(FAILING);
    let (r, md) = github(&h);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("vitest · 1 component · 1 spec file"),
        "the native Vitest runner: {}",
        r.out
    );
    let notes: Vec<&str> = r
        .out
        .lines()
        .filter(|l| l.starts_with("::error") && l.contains("expected 3 to be 4"))
        .collect();
    assert_eq!(
        notes.len(),
        1,
        "one annotation (Vitest's own GitHub reporter off): {}",
        r.out
    );
    assert!(
        notes[0].starts_with("::error file=comp1/comp1.spec.js,line=5,"),
        "{}",
        notes[0]
    );
    assert!(
        notes[0].contains(
            "title=Test failed · adds two · my-scope/comp1::AssertionError: expected 3 to be 4"
        ),
        "{}",
        notes[0]
    );
    assert!(!r.out.contains("its output is in the log"), "{}", r.out);
    assert!(r.out.contains("1 component · 1 failed test"), "{}", r.out);
    assert!(
        md.contains("❌ failed: 1 failed test")
            && md.contains("`comp1/comp1.spec.js:5` Test failed · adds two"),
        "{md}"
    );
    // the config bitx gives Vite asks for no .env files the way Vite 8 reads it
    assert!(!r.out.contains("envFile"), "{}", r.out);
}

#[test]
fn a_vitest_spec_file_that_does_not_load_is_said_apart_from_a_failed_test() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = workspace("import { missing } from './missing.js';\nit('uses it', () => {\n  expect(missing).toBe(1);\n});\n");
    let (r, _) = github(&h);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("1 component · 1 spec file couldn't run: no tests ran"),
        "{}",
        r.out
    );
    assert!(
        r.out
            .lines()
            .any(|l| l.starts_with("::error file=comp1/comp1.spec.js")
                && l.contains("title=Test failed · the spec file couldn't run · my-scope/comp1")),
        "{}",
        r.out
    );
}
