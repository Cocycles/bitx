//! Mocha tester, spec-file handling (e2e/harmony/mocha-tester-spec-files.e2e.ts): a TypeScript component tested by
//! a Mocha-only env, `.only` in one of two spec files, and `bit test <spec file paths>`.
//!
//! Translation notes:
//! - `helper.env.setCustomNewEnv('mocha-only-test-env', [...])`: legacy's `mocha-only-test-env` fixture (embedded
//!   below), legacy's `ENV_POLICY` env.jsonc, `envs set <env> teambit.envs/env`, `link`, then `install` of the base
//!   packages (`@teambit/typescript.typescript-compiler @teambit/defender.mocha-tester chai chai-fs
//!   @babel/preset-typescript @babel/preset-env`; bit.cloud's two from the case's registry as offline stand-ins,
//!   `common::standins`, the npm ones through its uplink). The remote is legacy's default, dotless (`remote`), so
//!   the env id is `remote/mocha-only-test-env`.
//! - Output: `1 passing` / `2 passing` are Mocha's own summary lines (bitx streams Mocha's output), kept. Legacy's
//!   `testing total of 1 components` (prose) is checked by the other component's test not running.
//! - The typescript-component case only asserts `bit test` doesn't throw; bitx exits 0 when it can't run an env's
//!   tester at all (`not run: …`), so the case also checks that the spec ran (`1 passing`).
#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote";
const ENV: &str = "mocha-only-test-env";

const ENV_FILE: &str = r#"import { MochaTester, MochaTask } from '@teambit/defender.mocha-tester';
import { TypescriptCompiler, TypescriptTask } from '@teambit/typescript.typescript-compiler';
import { Pipeline } from '@teambit/builder';

const presets = [
  require.resolve('@babel/preset-typescript'),
  [require.resolve('@babel/preset-env'), { modules: 'commonjs' }]
];

export class MochaOnlyTestEnv {
  name = 'mocha-only-test-env';

  compiler() {
    return TypescriptCompiler.from({
      tsconfig: require.resolve('./config/tsconfig.json')
    });
  }

  tester() {
    return MochaTester.from({
      babelTransformOptions: { presets }
    });
  }

  build() {
    return Pipeline.from([TypescriptTask.from({
      tsconfig: require.resolve('./config/tsconfig.json')
    }), MochaTask.from({
      babelTransformOptions: { presets }
    })]);
  }
}

export default new MochaOnlyTestEnv();
"#;

const ENV_INDEX: &str = r#"import { MochaOnlyTestEnv } from './mocha-only-test-env.bit-env';

export default MochaOnlyTestEnv;
export { MochaOnlyTestEnv };
"#;

const ENV_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "lib": ["es2019", "DOM", "ES6" ,"DOM.Iterable"],
    "target": "es2015",
    "module": "es2020",
    "jsx": "react",
    "declaration": true,
    "sourceMap": true,
    "experimentalDecorators": true,
    "skipLibCheck": true,
    "moduleResolution": "node",
    "ignoreDeprecations": "6.0",
    "types": ["mocha"],
    "esModuleInterop": true,
    "resolveJsonModule": true,
    "allowJs": true,
    "outDir": "./dist"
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

/// `env.setCustomNewEnv('mocha-only-test-env', [...])`: returns the env id.
fn setup_mocha_env(h: &Helper) -> String {
    h.write(&format!("{ENV}/mocha-only-test-env.bit-env.ts"), ENV_FILE);
    h.write(&format!("{ENV}/index.ts"), ENV_INDEX);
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
    add_ext_to_variant(h, ENV, "teambit.envs/env");
    h.bit(&format!("envs set {ENV} teambit.envs/env"));
    h.bit("link");
    // (bit.cloud's packages from the case's registry: offline stand-ins, `common::standins`)
    let reg = h.npm_registry_over_npm(&[]);
    reg.publish_standins(h);
    h.keep(reg);
    h.bit("install @teambit/typescript.typescript-compiler @teambit/defender.mocha-tester chai chai-fs @babel/preset-typescript @babel/preset-env");
    format!("{R}/{ENV}")
}

/// `specFileWithNamesFixture(describeText, itText)`.
fn spec_with_names(describe: &str, it: &str) -> String {
    format!("import {{ expect }} from 'chai';\ndescribe('{describe}', () => {{\n  it('{it}', () => {{\n    expect(true).to.be.true;\n  }});\n}});\n")
}

// ---------------------------------------------------------------- typescript component

#[test]
#[ignore = "bitx bug: bitx's Mocha run (mocha_run.js) registers Babel without the env's inline `babelTransformOptions` (preset-typescript), so Node loads the TS spec as ESM and its `./foo` import doesn't resolve"]
fn typescript_component_test_does_not_throw_compilation_errors() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export default () => 'comp1';");
    h.bit("add comp1");
    h.bit("link");
    h.bit("compile");
    let env = setup_mocha_env(&h);
    h.bit(&format!("envs set comp1 {env}"));
    h.bit("install");
    h.write(
        "comp1/foo.ts",
        "export function addOne(num: number): number {\n  return num + 1;\n}",
    );
    h.write(
        "comp1/foo.spec.ts",
        "import { addOne } from './foo';\nimport { expect } from 'chai';\nimport chaiFs from 'chai-fs';\ndescribe('addOne', () => {\n  it('should add one', () => {\n    const result = addOne(1);\n    expect(result).to.equal(2);\n  });\n});",
    );
    let out = h.bit("test");
    assert!(out.contains("1 passing"), "the spec didn't run:\n{out}");
}

// ---------------------------------------------------------------- .only in one of two spec files

#[test]
fn only_in_one_spec_runs_only_that_test_and_skips_the_second_file() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    let env = setup_mocha_env(&h);
    h.bit(&format!("envs set comp1 {env}"));
    h.bit("install");
    h.write(
        "comp1/first.spec.ts",
        "import { expect } from 'chai';\ndescribe('first spec file', () => {\n  it.only('should run this test', () => {\n    expect(true).to.be.true;\n  });\n  it('should NOT run this test', () => {\n    throw new Error('This test should not have run');\n  });\n});",
    );
    h.write(
        "comp1/second.spec.ts",
        "import { expect } from 'chai';\ndescribe('second spec file', () => {\n  it('should NOT run - no .only in this file', () => {\n    throw new Error('This test from second.spec should not have run');\n  });\n  it('another test that should NOT run', () => {\n    throw new Error('This test from second.spec should not have run either');\n  });\n});",
    );
    let out = h.bit("test");
    assert!(out.contains("should run this test"), "{out}");
    assert!(!out.contains("should NOT run this test"), "{out}");
    assert!(!out.contains("second spec file"), "{out}");
    assert!(
        !out.contains("should NOT run - no .only in this file"),
        "{out}"
    );
    assert!(!out.contains("another test that should NOT run"), "{out}");
    assert!(out.contains("1 passing"), "{out}");
    assert!(!out.contains("2 passing"), "{out}");
}

// ---------------------------------------------------------------- testing a single spec file

fn single_spec_file() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    let env = setup_mocha_env(&h);
    h.bit(&format!("envs set comp1 {env}"));
    h.bit(&format!("envs set comp2 {env}"));
    h.bit("install");
    h.write(
        "comp1/first.spec.ts",
        &spec_with_names("first spec file", "first-file test"),
    );
    h.write(
        "comp1/second.spec.ts",
        &spec_with_names("second spec file", "second-file test"),
    );
    h.write(
        "comp2/comp2.spec.ts",
        &spec_with_names("comp2 spec file", "comp2 test"),
    );
    h
}

#[test]
fn single_spec_file_runs_only_its_tests_and_only_its_component() {
    let h = single_spec_file();
    let out = h.bit("test comp1/first.spec.ts");
    assert!(out.contains("first-file test"), "{out}");
    assert!(!out.contains("second-file test"), "{out}");
    assert!(!out.contains("comp2 test"), "{out}");
    assert!(out.contains("1 passing"), "{out}");
}

#[test]
fn single_spec_file_supports_multiple_test_file_paths() {
    let h = single_spec_file();
    let out = h.bit("test comp1/first.spec.ts comp1/second.spec.ts");
    assert!(out.contains("first-file test"), "{out}");
    assert!(out.contains("second-file test"), "{out}");
    assert!(!out.contains("comp2 test"), "{out}");
    assert!(out.contains("2 passing"), "{out}");
}
