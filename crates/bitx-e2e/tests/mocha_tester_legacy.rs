//! Mocha tester (e2e/harmony/mocha-tester.e2e.ts): a component on a Mocha-only env, with no spec file, a passing, a
//! failing and an erroring spec, through `bit test` and `bit build`.
//!
//! Translation notes:
//! - `helper.env.setCustomNewEnv('mocha-only-test-env', [...], { policy })`: legacy's `mocha-only-test-env` fixture
//!   (embedded below), legacy's `ENV_POLICY` env.jsonc with `@types/jest` swapped for `@types/mocha` + `@types/chai`,
//!   `envs set <env> teambit.envs/env`, `link`, then `install` of the base packages. bit.cloud's two
//!   (`@teambit/typescript.typescript-compiler`, `@teambit/defender.mocha-tester`) come from the case's registry as
//!   offline stand-ins (`common::standins`), the npm ones through its uplink. The remote is legacy's default, dotless
//!   (`remote`).
//! - Legacy runs the describes in sequence on one workspace (spec file overwritten); each case here sets up its own.
//! - `no tests found` (prose) is checked as `test` succeeding without running Mocha (no `passing` / `failing`).
//!   `1 failing`, `✔ should pass` and `SomeError` are Mocha's own output (bitx streams it), kept. "Non-zero exit"
//!   is the exit code.
//! - `bit build` runs the env's tester task (bitx's native Mocha run) after compiling, its output streamed.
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

/// legacy's `ENV_POLICY` (e2e-env-helper.ts) with `@types/jest` replaced by `@types/mocha` and `@types/chai`, as the
/// suite passes it.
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
            { "name": "@types/mocha", "version": "^10.0.0", "hidden": true, "force": true },
            { "name": "@types/chai", "version": "^5.2.3", "hidden": true, "force": true }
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

const PASSING: &str = "import { expect } from 'chai';\ndescribe('test', () => {\n  it('should pass', () => {\n    expect(true).to.be.true;\n  });\n});\n";
const FAILING: &str = "import { expect } from 'chai';\ndescribe('test', () => {\n  it('should fail', () => {\n    expect(true).to.be.false;\n  });\n});\n";
const ERRORING: &str = "import { expect } from 'chai';\ndescribe('test', () => {\n    throw new Error('SomeError');\n  it('should not reach here', () => {\n    expect(true).to.be.true;\n  });\n});\n";

/// `component that use Mocha as a tester`: comp1 on the Mocha env, with `spec` as comp1/comp1.spec.ts when given.
fn mocha_component(spec: Option<&str>) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    let env = setup_mocha_env(&h);
    h.bit(&format!("envs set comp1 {env}"));
    h.bit("install");
    if let Some(s) = spec {
        h.write("comp1/comp1.spec.ts", s);
    }
    h
}

fn passed(out: &str) -> bool {
    out.contains("✔ should pass") || out.contains("√ should pass")
}

// ---------------------------------------------------------------- without any test file

#[test]
fn no_test_file_test_does_not_throw_and_finds_no_tests() {
    let h = mocha_component(None);
    let out = h.bit("test");
    assert!(
        !out.contains("passing") && !out.contains("failing"),
        "{out}"
    );
}

#[test]
fn no_test_file_build_does_not_fail() {
    let h = mocha_component(None);
    h.bit("build");
}

// ---------------------------------------------------------------- a passing test

#[test]
fn passing_test_shows_the_passing_test_via_mocha() {
    let h = mocha_component(Some(PASSING));
    let out = h.bit("test");
    assert!(passed(&out), "{out}");
}

#[test]
fn passing_build_shows_the_passing_test_via_mocha() {
    let h = mocha_component(Some(PASSING));
    let out = h.bit("build");
    assert!(passed(&out), "{out}");
}

// ---------------------------------------------------------------- a failing test

#[test]
fn failing_test_exits_non_zero_and_shows_the_failure() {
    let h = mocha_component(Some(FAILING));
    let out = h.fails("test");
    assert!(out.contains("1 failing"), "{out}");
}

/// bitx: in CI the failed test is annotated at its spec file with its assertion, and the run's failure names it (what
/// the pull request's comment and check say); one annotation, not the group's "see the log".
#[test]
fn failing_test_in_ci_names_the_test_and_its_assertion() {
    let h = mocha_component(Some(FAILING));
    let r = h.run_with("test", &[("GITHUB_ACTIONS", "true")]);
    assert!(!r.ok, "{}", r.out);
    let note = r
        .out
        .lines()
        .find(|l| l.starts_with("::error file=comp1/comp1.spec.ts"))
        .unwrap_or_else(|| panic!("no annotation at the spec file:\n{}", r.out));
    assert!(
        note.contains("title=Test failed · should fail · ")
            && note.contains("AssertionError: expected true to be false"),
        "{note}"
    );
    assert!(!r.out.contains("its output is in the log"), "{}", r.out);
    assert!(r.out.contains("1 component · 1 failed test"), "{}", r.out);
}

/// bitx: a plain `throw new Error(…)` and a node:assert failure - errors whose message and stack aren't own enumerable
/// props, lost in a JSON copy ("Error: undefined", no line) - are annotated at their line with their message.
#[test]
fn a_plain_error_and_a_node_assert_failure_keep_their_message_and_line() {
    let h = mocha_component(Some("import assert from 'assert';\ndescribe('test', () => {\n  it('throws', () => {\n    throw new Error('boom');\n  });\n  it('asserts', () => {\n    assert.strictEqual(1, 2);\n  });\n});\n"));
    let r = h.run_with("test", &[("GITHUB_ACTIONS", "true")]);
    assert!(!r.ok, "{}", r.out);
    let note = |title: &str| {
        r.out
            .lines()
            .find(|l| l.starts_with("::error file=comp1/comp1.spec.ts,line=") && l.contains(title))
            .unwrap_or_else(|| {
                panic!(
                    "no annotation at a line of the spec for {title}:\n{}",
                    r.out
                )
            })
            .to_string()
    };
    let thrown = note("title=Test failed · throws · ");
    assert!(thrown.ends_with("::Error: boom"), "{thrown}");
    let asserted = note("title=Test failed · asserts · ");
    assert!(
        asserted.contains("::AssertionError") && asserted.contains("strictly equal"),
        "{asserted}"
    );
    assert!(!r.out.contains("Error: undefined"), "{}", r.out);
    assert!(r.out.contains("1 component · 2 failed tests"), "{}", r.out);
}

#[test]
fn failing_build_shows_the_failure() {
    let h = mocha_component(Some(FAILING));
    let out = h.run("build").out;
    assert!(out.contains("1 failing"), "{out}");
}

// ---------------------------------------------------------------- an errored test

#[test]
fn errored_test_exits_non_zero_and_shows_the_error() {
    let h = mocha_component(Some(ERRORING));
    let out = h.fails("test");
    assert!(out.contains("SomeError"), "{out}");
}

#[test]
fn errored_build_shows_the_error() {
    let h = mocha_component(Some(ERRORING));
    let out = h.run("build").out;
    assert!(out.contains("SomeError"), "{out}");
}
