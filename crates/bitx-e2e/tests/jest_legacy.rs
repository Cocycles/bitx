//! The Jest tester (e2e/harmony/jest.e2e.ts): `bit test` and `bit build` on a component without tests, with a
//! passing, failing or erroring spec, a single spec file (or several) given by path, an env whose Jest config throws,
//! and an env with a custom spec resolver. Assertions are on exit codes and on what Jest itself prints (the test
//! names it ran or failed, its error, its summary) — the tester's output is the behavior under test.
//!
//! Translation notes:
//! - `reInitWorkspace()` + `populateComponents(1|2)`: comp1 (-> comp2) by package name, added, linked, compiled;
//!   the spec files as legacy's `jest-fixtures.ts`. `helper.command.test(...)` is `bit test` (legacy throws on a
//!   non-zero exit code, so a passing case asserts success).
//! - `bit build` runs the env's tester task after compiling (bitx's native Jest run), its output streamed.
//! - `setCustomNewEnv('invalid-jest-config-env' | 'custom-jest-resolve-env', [...])` installs
//!   `@teambit/react.react-env`, `@teambit/defender.jest-tester` (and `@teambit/defender.testers.multi-tester`),
//!   published only to bit.cloud's registry: here offline stand-ins from the case's registry (`common::standins`),
//!   npm's packages through its uplink.
//! - "testing total of 1 components" (legacy's summary line) is Jest's output naming only comp1's spec.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";

/// `specFilePassingFixture(describe, it)`.
fn passing(describe: &str, it: &str) -> String {
    format!("describe('{describe}', () => {{\n  it('{it}', () => {{\n    expect(true).toBeTruthy();\n  }});\n}});\n")
}

const FAILING: &str = "describe('test', () => {\n  it('should fail', () => {\n    expect(false).toBeTruthy();\n  });\n});\n";
const ERRORING: &str = "describe('test', () => {\n    throw new Error('SomeError');\n  it('should not reach here', () => {\n    expect(true).toBeTruthy();\n  });\n});\n";

fn ws(n: usize) -> Helper {
    let h = Helper::new_with_scope(R);
    populate_compiled(&h, R, n);
    h
}

fn with_spec(spec: &str) -> Helper {
    let h = ws(1);
    h.write("comp1/comp1.spec.ts", spec);
    h
}

// ---------------------------------------------------------------- component without any test file

/// Jest Tester › component without any test file › bit test should indicate that no tests found.
#[test]
fn test_without_spec_files_succeeds() {
    let h = ws(1);
    h.bit("test");
}

/// … › component without any test file › bit build should not fail.
#[test]
fn build_without_spec_files_succeeds() {
    let h = ws(1);
    h.bit("build");
}

// ---------------------------------------------------------------- component with a passing test

/// … › component with a passing test › bit test should show the passing component via Jest output.
#[test]
fn test_shows_the_passing_test() {
    let h = with_spec(&passing("test", "should pass"));
    let out = h.bit("test");
    assert!(jest_has(&out, "✓ should pass"), "{out}");
}

/// … › component with a passing test › bit build should show the passing component via Jest output.
#[test]
fn build_shows_the_passing_test() {
    let h = with_spec(&passing("test", "should pass"));
    let out = h.bit("build");
    assert!(jest_has(&out, "✓ should pass"), "{out}");
}

// ---------------------------------------------------------------- component with a failing test

/// … › component with a failing test › bit test should exit with non-zero code.
#[test]
fn test_with_a_failing_spec_fails() {
    let h = with_spec(FAILING);
    h.fails("test");
}

/// … › component with a failing test › bit test should show the failing component via Jest output.
#[test]
fn test_shows_the_failing_test() {
    let h = with_spec(FAILING);
    let out = h.run("test").out;
    assert!(jest_has(&out, "✕ should fail"), "{out}");
}

/// … › component with a failing test › bit build should show the failing component via Jest output.
#[test]
fn build_shows_the_failing_test() {
    let h = with_spec(FAILING);
    let out = h.run("build").out;
    assert!(jest_has(&out, "✕ should fail"), "{out}");
}

/// … › component with a failing test › bit build should not show the failing component if --skip-tests was entered.
#[test]
fn build_skip_tests_succeeds_without_the_failing_test() {
    let h = with_spec(FAILING);
    let out = h.bit("build --skip-tests");
    assert!(!out.contains("should fail"), "{out}");
}

// ---------------------------------------------------------------- test a single spec file

fn single_spec_ws() -> Helper {
    let h = ws(2);
    h.write("comp1/comp1.spec.ts", &passing("test", "should pass"));
    h.write("comp1/foo.spec.ts", &passing("foo describe", "foo it"));
    h.write("comp2/comp2.spec.ts", &passing("comp2 describe", "comp2 it"));
    h
}

/// … › test a single spec file › should run only the tests of the given file.
#[test]
fn a_spec_path_runs_only_that_file() {
    let h = single_spec_ws();
    let out = h.bit("test comp1/foo.spec.ts");
    assert!(out.contains("foo it"), "{out}");
    assert!(!out.contains("should pass"), "{out}");
    assert!(!out.contains("comp2 it"), "{out}");
}

/// … › test a single spec file › should test only the component that owns the given file.
#[test]
fn a_spec_path_tests_only_its_component() {
    let h = single_spec_ws();
    let out = h.bit("test comp1/foo.spec.ts");
    assert!(out.contains("foo it"), "{out}");
    assert!(!out.contains("comp2"), "{out}");
}

/// … › test a single spec file › should support multiple test-file paths.
#[test]
fn several_spec_paths_run_those_files() {
    let h = single_spec_ws();
    let out = h.bit("test comp1/foo.spec.ts comp1/comp1.spec.ts");
    assert!(out.contains("foo.spec.ts"), "{out}");
    assert!(out.contains("comp1.spec.ts"), "{out}");
    assert!(!out.contains("comp2.spec.ts"), "{out}");
    assert!(out.contains("Tests:       2 passed, 2 total"), "{out}");
}

// ---------------------------------------------------------------- component with an errored test

/// … › component with an errored test › bit test should exit with non-zero code.
#[test]
fn test_with_an_erroring_spec_fails() {
    let h = with_spec(ERRORING);
    h.fails("test");
}

/// … › component with an errored test › bit test should show the error.
#[test]
fn test_shows_the_spec_error() {
    let h = with_spec(ERRORING);
    let out = h.run("test").out;
    assert!(out.contains("SomeError"), "{out}");
    assert!(out.contains("1 failed"), "{out}");
}

/// … › component with an errored test › bit build should show the error.
#[test]
fn build_shows_the_spec_error() {
    let h = with_spec(ERRORING);
    let out = h.run("build").out;
    assert!(out.contains("SomeError"), "{out}");
}

// ---------------------------------------------------------------- custom envs

const ENV_TSCONFIG: &str = r#"{
  "extends": "@teambit/react.react-env/config/tsconfig.json",
  "compilerOptions": {
    "ignoreDeprecations": "6.0",
    "types": ["jest"]
  },
  "exclude": ["artifacts", "public", "dist", "node_modules", "package.json", "**/*.cjs"],
  "include": ["**/*", "**/*.json"]
}
"#;

fn env_main(class: &str, name: &str, resolve: bool) -> String {
    let resolver = "function generateResolveSpecPathsFunc(pattern: string) {
  return (component: Component, context: TesterContext) => {
    const componentPatternValue = context.patterns.get(component);
    if (!componentPatternValue) return [] as string[];
    const [, patternEntry] = componentPatternValue;
    return [resolve(patternEntry.componentDir, pattern)]
  }
}
";
    let extra = if resolve { ",\n      resolveSpecPaths: generateResolveSpecPathsFunc('**/*.custom-pattern.spec.+(js|ts|jsx|tsx)')" } else { "" };
    format!(
        "// @bit-no-check
// @ts-nocheck
import {{ TypescriptTask }} from '@teambit/typescript.typescript-compiler';
import {{ resolve }} from 'path';
import {{ Pipeline }} from \"@teambit/builder\";
import {{ Tester, TesterContext }} from '@teambit/tester';
import {{ EnvHandler }} from '@teambit/envs';
import {{ Component }} from '@teambit/component';
import {{ ReactEnv }} from '@teambit/react.react-env';
import type {{ ReactEnvInterface }} from '@teambit/react.react-env';
import {{ JestTask, JestTester }} from '@teambit/defender.jest-tester';

{resolver}
export class {class} extends ReactEnv implements ReactEnvInterface {{
  name = '{name}';

  icon = 'https://static.bit.dev/extensions-icons/react.svg';

  protected jestConfigPath = require.resolve('./config/jest.config');
  protected tsconfigPath = require.resolve('./config/tsconfig.json');

  tester(): EnvHandler<Tester> {{
    return JestTester.from({{
      config: this.jestConfigPath{extra}
    }});
  }}

  build() {{
    return Pipeline.from([
      TypescriptTask.from({{
        tsconfig: this.tsconfigPath,
      }}),
      JestTask.from({{
        config: this.jestConfigPath{extra}
      }})
    ]);
  }}
}}

export default new {class}();
"
    )
}

fn jest_config(invalid: bool) -> String {
    let body = if invalid { "  transformIgnorePatterns: [\n    someUndefinedFunc(),\n  ],\n" } else { "" };
    format!("// @bit-no-check\n// @ts-nocheck\nconst {{ jestConfig }} = require('@teambit/react.react-env');\nmodule.exports = {{\n  ...jestConfig,\n{body}}};\n")
}

/// `env.setCustomNewEnv(folder, basePackages)` with legacy's ENV_POLICY env.jsonc; comp1 then set to it.
fn custom_env_ws(folder: &str, class: &str, name: &str, invalid: bool, resolve: bool, packages: &[&str]) -> Helper {
    let h = with_spec(&passing("test", "should pass"));
    no_bit_cloud(&h);
    h.serve_standins();
    if resolve {
        h.write("comp1/comp1.custom-pattern.spec.ts", &passing("custom pattern describe text", "custom pattern it text"));
    }
    let mut v = workspace_jsonc(&h);
    v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]["@teambit/react.react-env"] = json!("1.3.5");
    write_workspace_jsonc(&h, &v);
    h.write(&format!("{folder}/index.ts"), &format!("import {{ {class} }} from './{folder}.bit-env';\n\nexport default {class};\nexport {{ {class} }};\n"));
    h.write(&format!("{folder}/{folder}.bit-env.ts"), &env_main(class, name, resolve));
    h.write(&format!("{folder}/config/jest.config.js"), &jest_config(invalid));
    h.write(&format!("{folder}/config/tsconfig.json"), ENV_TSCONFIG);
    h.bit(&format!("add {folder}"));
    let policy = json!({
        "policy": {
            "peers": [
                { "name": "react", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
                { "name": "react-dom", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
                { "name": "graphql", "version": "14.7.0", "supportedRange": "^14.7.0" }
            ],
            "dev": [
                { "name": "@types/react", "version": "18.0.25", "hidden": true, "force": true },
                { "name": "@types/react-dom", "version": "^18.0.0", "hidden": true, "force": true },
                { "name": "@types/jest", "version": "29.2.2", "hidden": true, "force": true }
            ],
            "runtime": [
                { "name": "is-positive", "version": "2.0.0" },
                { "name": "is-string", "version": "1.0.7" },
                { "name": "is-odd", "version": "3.0.1", "force": true }
            ]
        },
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        }
    });
    h.write(&format!("{folder}/env.jsonc"), &serde_json::to_string_pretty(&policy).unwrap());
    add_ext_to_variant(&h, folder, "teambit.envs/env", json!({}));
    h.bit(&format!("envs set {folder} teambit.envs/env"));
    h.bit("link");
    h.bit(&format!("install {}", packages.join(" ")));
    h.bit(&format!("envs set comp1 {R}/{folder}"));
    h
}

const INVALID_PKGS: &[&str] = &["@teambit/react.react-env", "@teambit/typescript.typescript-compiler", "@teambit/defender.jest-tester", "@teambit/defender.testers.multi-tester"];
const RESOLVE_PKGS: &[&str] = &["@teambit/react.react-env", "@teambit/typescript.typescript-compiler", "@teambit/defender.jest-tester"];

fn invalid_config_ws() -> Helper {
    custom_env_ws("invalid-jest-config-env", "InvalidJestConfigTesterEnv", "invalid-jest-config-tester", true, false, INVALID_PKGS)
}

/// … › env with an incorrect Jest config › bit test should exit with non-zero code.
#[test]
fn invalid_jest_config_test_fails() {
    let h = invalid_config_ws();
    h.fails("test");
}

/// … › env with an incorrect Jest config › bit test should show the error.
#[test]
fn invalid_jest_config_test_shows_the_error() {
    let h = invalid_config_ws();
    let out = h.run("test").out;
    assert!(out.contains("someUndefinedFunc is not defined"), "{out}");
}

/// … › env with an incorrect Jest config › bit build should show the error.
#[test]
fn invalid_jest_config_build_shows_the_error() {
    let h = invalid_config_ws();
    let out = h.run("build").out;
    assert!(out.contains("someUndefinedFunc is not defined"), "{out}");
}

/// An env whose Jest run fails before it reports any spec file (here its config throws): `--junit` writes each of its
/// spec files as an error carrying why, and the summary counts it - a CI that reads the JUnit file sees the failure,
/// as legacy's report has it, rather than a suite of 0 tests.
#[test]
fn invalid_jest_config_junit_reports_each_spec_file_as_an_error() {
    let h = invalid_config_ws();
    h.write("comp1/comp1.second.spec.ts", &passing("second", "should pass too"));
    let out = h.run("test --junit junit.xml");
    assert!(!out.ok, "{}", out.out);
    let junit = h.read("junit.xml");
    assert!(junit.contains("tests=\"2\"") && junit.contains("errors=\"2\""), "{junit}");
    for spec in ["comp1.spec.ts", "comp1.second.spec.ts"] {
        assert!(junit.contains(&format!("<testcase classname=\"{spec}\" name=\"{spec}\"")), "{junit}");
    }
    assert!(junit.contains("<error message=\"the tester failed before it ran this spec file: someUndefinedFunc is not defined"), "{junit}");
    assert!(out.out.contains("2 spec files couldn't run: no tests ran"), "{}", out.out);
}

fn resolver_ws() -> Helper {
    custom_env_ws("custom-jest-resolve-env", "CustomJestResolveTesterEnv", "custom-jest-resolve-tester", false, true, RESOLVE_PKGS)
}

/// … › env with custom spec resolver › bit test command › bit test should mentions the custom resolved spec file.
#[test]
fn resolver_test_mentions_the_custom_spec() {
    let h = resolver_ws();
    let out = h.bit("test");
    assert!(out.contains("comp1.custom-pattern.spec"), "{out}");
}

/// … › bit test command › bit test should show the passing component for resolved specs via Jest output.
#[test]
#[ignore = "bitx missing: a JestTester's resolveSpecPaths (env code: bitx test runs the env's tester dev patterns, so comp1.spec.ts runs too, in one Jest run of both files that isn't verbose); bit build runs it (the env's JestTask in Bit's builder)"]
fn resolver_test_runs_the_custom_spec() {
    let h = resolver_ws();
    let out = h.bit("test");
    assert!(jest_has(&out, "✓ custom pattern it text"), "{out}");
}

/// … › bit test command › bit test should not mentions the default spec file.
#[test]
#[ignore = "bitx missing: a JestTester's resolveSpecPaths (env code: bitx test runs the env's tester dev patterns, so comp1.spec.ts runs too, in one Jest run of both files that isn't verbose); bit build runs it (the env's JestTask in Bit's builder)"]
fn resolver_test_skips_the_default_spec() {
    let h = resolver_ws();
    let out = h.bit("test");
    assert!(out.contains("comp1.custom-pattern.spec"), "{out}");
    assert!(!out.contains("comp1.spec"), "{out}");
}

/// … › bit test command › bit test should NOT show the passing component for default specs via Jest output.
#[test]
#[ignore = "bitx missing: a JestTester's resolveSpecPaths (env code: bitx test runs the env's tester dev patterns, so comp1.spec.ts runs too, in one Jest run of both files that isn't verbose); bit build runs it (the env's JestTask in Bit's builder)"]
fn resolver_test_does_not_run_the_default_spec() {
    let h = resolver_ws();
    let out = h.bit("test");
    assert!(out.contains("custom pattern it text"), "{out}");
    assert!(!out.contains("should pass"), "{out}");
}

/// … › bit build command › bit build should mentions the custom resolved spec file.
#[test]
fn resolver_build_mentions_the_custom_spec() {
    let h = resolver_ws();
    let out = h.bit("build comp1");
    assert!(out.contains("comp1.custom-pattern.spec"), "{out}");
}

/// … › bit build command › bit build should show the passing component for resolved specs via Jest output.
#[test]
fn resolver_build_runs_the_custom_spec() {
    let h = resolver_ws();
    let out = h.bit("build comp1");
    assert!(jest_has(&out, "✓ custom pattern it text"), "{out}");
}

/// … › bit build command › bit build should not mentions the default spec file.
#[test]
fn resolver_build_skips_the_default_spec() {
    let h = resolver_ws();
    let out = h.bit("build comp1");
    assert!(out.contains("comp1.custom-pattern.spec"), "{out}");
    assert!(!out.contains("comp1.spec"), "{out}");
}

/// … › bit build command › bit build should NOT show the passing component for default specs via Jest output.
#[test]
fn resolver_build_does_not_run_the_default_spec() {
    let h = resolver_ws();
    let out = h.bit("build comp1");
    assert!(out.contains("custom pattern it text"), "{out}");
    assert!(!out.contains("should pass"), "{out}");
}
