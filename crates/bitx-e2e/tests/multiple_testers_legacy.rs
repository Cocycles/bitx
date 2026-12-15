//! Multiple testers (e2e/harmony/multiple-testers.e2e.ts): an env whose `tester()` is a `MultiTester` of two
//! `JestTester`s with different `resolveSpecPaths` patterns, so `bit test` (and the build's `MultiTesterTask`) runs
//! the spec files in separate Jest runs.
//!
//! Translation notes:
//! - `helper.env.setCustomNewEnv('multi-jest-testers-env', [...])`: legacy's `multi-jest-testers-env` fixture
//!   (embedded below), legacy's `ENV_POLICY` env.jsonc, the workspace policy pin `@teambit/react.react-env: 1.3.5`
//!   (setCustomNewEnv adds it for envs extending react-env), `envs set <env> teambit.envs/env`, `link`, then
//!   `install @teambit/react.react-env @teambit/typescript.typescript-compiler @teambit/defender.jest-tester
//!   @teambit/defender.testers.multi-tester` (bit.cloud's packages: offline stand-ins from the case's registry,
//!   `common::standins`). The remote is legacy's default, dotless (`remote`).
//! - `Test Suites: 1 passed` and `✓ <it text>` are Jest's own output (bitx streams the tester's output), kept.
//! - The `bit build` describe (the build pipeline's `MultiTesterTask`): bitx's build runs the env's build pipeline in
//!   Bit's builder, the stand-in MultiTesterTask with it. `bit test` is bitx's native run (one Jest run of the env's
//!   dev patterns): no MultiTester.
#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote";
const ENV: &str = "multi-jest-testers-env";

const ENV_INDEX: &str = r#"import { MultiJestTesterEnv } from './multi-jest-tester-env.bit-env';

export default MultiJestTesterEnv;
export { MultiJestTesterEnv };
"#;

const ENV_FILE: &str = r#"// @bit-no-check

import {
  TypescriptTask,
} from '@teambit/typescript.typescript-compiler';
import { resolve } from 'path';
import { Pipeline } from "@teambit/builder";
import { Tester, TesterContext } from '@teambit/tester';
import { EnvHandler } from '@teambit/envs';
import { Component } from '@teambit/component';
// @ts-ignore
import { ReactEnv } from '@teambit/react.react-env';
// @ts-ignore
import type { ReactEnvInterface } from '@teambit/react.react-env';
import { JestTester } from '@teambit/defender.jest-tester';
// @ts-ignore
import {MultiTester, MultiTesterTask} from '@teambit/defender.testers.multi-tester';

function generateResolveSpecPathsFunc(pattern: string) {
  return (component: Component, context: TesterContext) => {
    const componentPatternValue = context.patterns.get(component);
    if (!componentPatternValue) return [] as string[];
    const [, patternEntry] = componentPatternValue;
    return [resolve(patternEntry.componentDir, pattern)]
  }
}

export class MultiJestTesterEnv extends ReactEnv implements ReactEnvInterface {
  name = 'multi-jest-tester';

  icon = 'https://static.bit.dev/extensions-icons/react.svg';

  protected jestConfigPath = require.resolve('./config/jest.config');
  protected tsconfigPath = require.resolve('./config/tsconfig.json');

  tester(): EnvHandler<Tester> {
    return MultiTester.fromTesterHandlers({
      testers: [
        JestTester.from({
          config: this.jestConfigPath,
          resolveSpecPaths: generateResolveSpecPathsFunc('**/*.custom-pattern-1.spec.+(js|ts|jsx|tsx)')
        }),
        JestTester.from({
          config: this.jestConfigPath,
          resolveSpecPaths: generateResolveSpecPathsFunc('**/*.custom-pattern-2.spec.+(js|ts|jsx|tsx)')
        })
      ]
    });
  }

  build() {
    return Pipeline.from([
      TypescriptTask.from({
        tsconfig: this.tsconfigPath,
      }),
      MultiTesterTask.fromTesterHandlers({
        testers: [
          JestTester.from({
            config: this.jestConfigPath,
            resolveSpecPaths: generateResolveSpecPathsFunc('**/*.custom-pattern-1.spec.+(js|ts|jsx|tsx)')
          }),
          JestTester.from({
            config: this.jestConfigPath,
            resolveSpecPaths: generateResolveSpecPathsFunc('**/*.custom-pattern-2.spec.+(js|ts|jsx|tsx)')
          })
        ]
      })
    ]);
  }
}

export default new MultiJestTesterEnv();
"#;

const JEST_CONFIG: &str = r#"// @bit-no-check
const { jestConfig } = require('@teambit/react.react-env');
module.exports = {
  ...jestConfig,
};
"#;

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

/// legacy's `ENV_POLICY` (e2e-env-helper.ts).
fn env_policy() -> Value {
    json!({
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
    })
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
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
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// `extensions.addExtensionToVariant(variant, ext)`.
fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v["teambit.workspace/variants"][variant][ext] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `env.setCustomNewEnv('multi-jest-testers-env', [...])`: returns the env id.
fn setup_env(h: &Helper) -> String {
    let mut v = workspace_jsonc(h);
    v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]
        ["@teambit/react.react-env"] = json!("1.3.5");
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.write(&format!("{ENV}/index.ts"), ENV_INDEX);
    h.write(&format!("{ENV}/multi-jest-tester-env.bit-env.ts"), ENV_FILE);
    h.write(&format!("{ENV}/config/jest.config.js"), JEST_CONFIG);
    h.write(&format!("{ENV}/config/tsconfig.json"), ENV_TSCONFIG);
    h.bit(&format!("add {ENV}"));
    let env_jsonc = json!({
        "policy": env_policy(),
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        }
    });
    h.write(
        &format!("{ENV}/env.jsonc"),
        &serde_json::to_string_pretty(&env_jsonc).unwrap(),
    );
    let mut v = workspace_jsonc(h);
    v["teambit.workspace/variants"][ENV]["teambit.envs/env"] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.bit(&format!("envs set {ENV} teambit.envs/env"));
    h.bit("link");
    h.serve_standins();
    h.bit("install @teambit/react.react-env @teambit/typescript.typescript-compiler @teambit/defender.jest-tester @teambit/defender.testers.multi-tester");
    format!("{R}/{ENV}")
}

/// `specFilePassingFixture(describeText, itText)`.
fn spec(describe: &str, it: &str) -> String {
    format!("describe('{describe}', () => {{\n  it('{it}', () => {{\n    expect(true).toBeTruthy();\n  }});\n}});\n")
}

/// `2 jest testers with different resolve pattern`.
fn two_jest_testers() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/comp1.spec.ts", &spec("test", "should pass"));
    h.write(
        "comp1/comp1.custom-pattern-1.spec.ts",
        &spec("custom-pattern-1 describe text", "custom-pattern-1 it text"),
    );
    h.write(
        "comp1/comp1.custom-pattern-2.spec.ts",
        &spec("custom-pattern-2 describe text", "custom-pattern-2 it text"),
    );
    let env = setup_env(&h);
    h.bit(&format!("envs set comp1 {env}"));
    h.bit("install");
    h
}

fn separate_runs(out: &str) -> usize {
    out.matches("Test Suites: 1 passed").count()
}

// ---------------------------------------------------------------- bit test

#[test]
#[ignore = "bitx missing: MultiTester in bit test (bitx test runs one Jest run on the env's tester dev patterns, all 3 spec files, not verbose: the testers' resolveSpecPaths are env code it doesn't run); bit build runs it (the env's MultiTesterTask in Bit's builder)"]
fn test_runs_spec_files_in_separate_runs() {
    let h = two_jest_testers();
    let out = h.bit("test");
    assert_eq!(separate_runs(&out), 2, "{out}");
}

#[test]
#[ignore = "bitx missing: MultiTester in bit test (bitx test runs one Jest run on the env's tester dev patterns, all 3 spec files, not verbose: the testers' resolveSpecPaths are env code it doesn't run); bit build runs it (the env's MultiTesterTask in Bit's builder)"]
fn test_runs_and_passes_the_custom_pattern_1_spec() {
    let h = two_jest_testers();
    let out = h.bit("test");
    assert!(out.contains("comp1.custom-pattern-1.spec"), "{out}");
    assert!(jest_has(&out, "✓ custom-pattern-1 it text"), "{out}");
}

#[test]
#[ignore = "bitx missing: MultiTester in bit test (bitx test runs one Jest run on the env's tester dev patterns, all 3 spec files, not verbose: the testers' resolveSpecPaths are env code it doesn't run); bit build runs it (the env's MultiTesterTask in Bit's builder)"]
fn test_runs_and_passes_the_custom_pattern_2_spec() {
    let h = two_jest_testers();
    let out = h.bit("test");
    assert!(out.contains("comp1.custom-pattern-2.spec"), "{out}");
    assert!(jest_has(&out, "✓ custom-pattern-2 it text"), "{out}");
}

// ---------------------------------------------------------------- bit build

#[test]
fn build_test_task_runs_spec_files_in_separate_runs() {
    let h = two_jest_testers();
    let out = h.bit("build comp1");
    assert_eq!(separate_runs(&out), 2, "{out}");
}

#[test]
fn build_runs_and_passes_the_custom_pattern_1_spec() {
    let h = two_jest_testers();
    let out = h.bit("build comp1");
    assert!(out.contains("comp1.custom-pattern-1.spec"), "{out}");
    assert!(jest_has(&out, "✓ custom-pattern-1 it text"), "{out}");
}

#[test]
fn build_runs_and_passes_the_custom_pattern_2_spec() {
    let h = two_jest_testers();
    let out = h.bit("build comp1");
    assert!(out.contains("comp1.custom-pattern-2.spec"), "{out}");
    assert!(jest_has(&out, "✓ custom-pattern-2 it text"), "{out}");
}
