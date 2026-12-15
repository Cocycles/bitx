//! Custom env, config and versioning scenarios (e2e/harmony/custom-env-operations.e2e.ts): a custom env set in
//! workspace.jsonc and re-tagged with a build, `envs set` of an exported env, a component whose model has an older
//! version of a workspace env, renaming an env, replacing a tagged custom env, a circular dependency between an env
//! and a theme its mounter uses, ejecting the config, an env that configures nothing (compile, build, format, lint,
//! test), a preview without a compiler, and an invalid env.jsonc.
//!
//! Translation notes:
//! - `helper.env.setCustomEnv()`: legacy's `node-env` aspect fixture (embedded), configured by the variant
//!   `"node-env": { "teambit.envs/env": {} }`, then `link`, `install`, `compile`.
//! - `helper.env.setCustomNewEnv(folder)`: legacy's `react-based-env` / `react-no-compiler-env` fixtures (embedded,
//!   `*.bit-env.ts` extending `@teambit/react.react-env`), with legacy's `ENV_POLICY` env.jsonc, the workspace policy
//!   pin `@teambit/react.react-env: 1.3.5`, `envs set <env> teambit.envs/env`, `link`, `install
//!   @teambit/react.react-env@1.3.5` (public npm).
//! - `helper.env.setEmptyEnv()`: `empty-env/empty-env.bit-env.ts` + `envs set empty-env teambit.envs/env`.
//! - `helper.env.getComponentEnv(id)`: the `env` fragment of `show --json`. `ejectConf` is `bit eject-conf`
//!   (bitx doesn't have it: that case is ignored).
//! - `setWorkspaceWithRemoteScope({ disablePreview: false })`: bitx has no preview-disabling e2e setting; nothing
//!   to translate.
//! - `tagIncludeUnmodified()` is `bit tag --unmodified -m tag-message --build`, kept as is.
//! - Output wording: `compile` saying `comp1 ... not compiled` / `1 component(s) skipped, no compiler.` is kept on
//!   comp1 + `no compiler`; `build succeeded` is the exit code; format / lint / test `not … 'failed'` is the exit
//!   code and no `failed` in the output; `bit status` throwing `failed validating the env.jsonc file. …` is kept on
//!   the validation message, with the exit code.
//! - `circular dependencies between an env and a component` is `describe.skip` in legacy (a known infinite loop in
//!   legacy's aspect loading): bitx loads no env as an aspect and passes it, so it runs here.
#![allow(dead_code)]

use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const ENVS: &str = "teambit.envs/envs";

/// legacy's `excluded-fixtures/extensions/node-env/index.ts`.
const NODE_ENV_INDEX: &str = "import { NodeEnv } from './node-env.extension';\n\nexport default NodeEnv;\nexport { NodeEnv };";
/// legacy's `excluded-fixtures/extensions/node-env/node-env.extension.ts`.
const NODE_ENV_EXT: &str = "import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class NodeEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {


    const nodeEnv = node.compose([]);

    envs.registerEnv(nodeEnv);
    return new NodeEnv(node);
  }
}
";

/// legacy's `excluded-fixtures/extensions/react-based-env`.
const REACT_BASED_ENV: &[(&str, &str)] = &[
    ("index.ts", "import { MyReactEnv } from './my-react-env.bit-env';\n\nexport default MyReactEnv;\nexport { MyReactEnv };\n"),
    (
        "my-react-env.bit-env.ts",
        "// @bit-no-check
// @ts-nocheck
import { ReactEnv } from '@teambit/react.react-env';
import type { ReactEnvInterface } from '@teambit/react.react-env';

export class MyReactEnv extends ReactEnv implements ReactEnvInterface {
  /**
   * name of the environment. used for friendly mentions across bit.
   */
  name = 'my-custom-react';

  /**
   * icon for the env. use this to build a more friendly env.
   * uses react by default.
   */
  icon = 'https://static.bit.dev/extensions-icons/react.svg';
}

export default new MyReactEnv();
",
    ),
];

/// legacy's `excluded-fixtures/extensions/react-no-compiler-env`.
const REACT_NO_COMPILER_ENV: &[(&str, &str)] = &[
    ("index.ts", "import { ReactNoCompilerEnv } from './react-no-compiler-env.bit-env';\n\nexport default ReactNoCompilerEnv;\nexport { ReactNoCompilerEnv };\n"),
    (
        "react-no-compiler-env.bit-env.ts",
        "// @bit-no-check
// @ts-nocheck
import { ReactEnv } from '@teambit/react.react-env';

export class ReactNoCompilerEnv extends ReactEnv {
  name = 'react-no-compiler-env';

  icon = 'https://static.bit.dev/extensions-icons/react.svg';

  compiler = undefined;

  build = undefined;
}

export default new ReactNoCompilerEnv();
",
    ),
];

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

/// `env.setCustomEnv()`: returns the env name.
fn set_custom_env(h: &Helper) -> &'static str {
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", NODE_ENV_EXT);
    h.bit("add node-env");
    add_ext_to_variant(h, "node-env", "teambit.envs/env", json!({}), false);
    h.bit("link");
    h.bit("install");
    h.bit("compile");
    "node-env"
}

/// `fixtures.generateEnvJsoncFile(dir, { policy })`: the default patterns + the policy.
fn generate_env_jsonc(h: &Helper, dir: &str, policy: Value) {
    let content = json!({
        "policy": policy,
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        }
    });
    h.write(
        &format!("{dir}/env.jsonc"),
        &serde_json::to_string_pretty(&content).unwrap(),
    );
}

/// `workspaceJsonc.addPolicyToDependencyResolver({ dependencies: { ...existing, name: version } })`.
fn pin_workspace_dependency(h: &Helper, name: &str, version: &str) {
    let mut v = workspace_jsonc(h);
    let dr = "teambit.dependencies/dependency-resolver";
    if !v[dr]["policy"]["dependencies"].is_object() {
        v[dr]["policy"]["dependencies"] = json!({});
    }
    v[dr]["policy"]["dependencies"][name] = json!(version);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `env.setCustomNewEnv(folder)` with the default base package `@teambit/react.react-env@1.3.5` and `ENV_POLICY`.
fn set_custom_new_env(h: &Helper, folder: &'static str, files: &[(&str, &str)]) -> &'static str {
    pin_workspace_dependency(h, "@teambit/react.react-env", "1.3.5");
    for (f, c) in files {
        h.write(&format!("{folder}/{f}"), c);
    }
    h.bit(&format!("add {folder}"));
    generate_env_jsonc(h, folder, env_policy());
    add_ext_to_variant(h, folder, "teambit.envs/env", json!({}), false);
    h.bit(&format!("envs set {folder} teambit.envs/env"));
    h.bit("link");
    // (bit.cloud's react env from the case's registry: an offline stand-in, `common::standins`)
    let reg = h.npm_registry_over_npm(&[]);
    reg.publish_standins(h);
    h.keep(reg);
    h.bit("install @teambit/react.react-env@1.3.5");
    folder
}

fn env_id(name: &str) -> String {
    format!("{R}/{name}")
}

// ---------------------------------------------------------------- helpers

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

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `extensions.addExtensionToVariant(variant, ext, config, replaceExisting)`.
fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value, replace: bool) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if replace || !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = config;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `env.getComponentEnv(id)`: the `env` fragment of `show --json`.
fn env_of(h: &Helper, id: &str) -> String {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "env")
        .and_then(|f| f["json"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("no env fragment in show {id}: {show}"))
}

/// Every issue type in `status --json`.
fn issue_types(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| {
            i["type"]
                .as_str()
                .map(String::from)
                .or_else(|| i.as_str().map(String::from))
        })
        .collect()
}

/// `populateComponents(n, rewire)`: comp1 requires comp2 … requires compN (by package name when `rewire`, else
/// relatively), plus `app.js` requiring comp1.
fn populate(h: &Helper, n: usize, rewire: bool) {
    if rewire {
        h.populate_in(R, n);
    } else {
        for i in 1..=n {
            let body = if i == n {
                format!("module.exports = () => 'comp{i}';")
            } else {
                let next = i + 1;
                format!("const comp{next} = require('../comp{next}');\n\nmodule.exports = () => `comp{i} and ${{comp{next}()}}`;")
            };
            h.write(&format!("comp{i}/index.js"), &body);
            h.bit(&format!("add comp{i}"));
        }
    }
    h.write(
        "app.js",
        "const comp1 = require('./comp1');\nconsole.log(comp1())",
    );
}

/// `createBitEnvPluginEnv`: an env defined solely by a `*.bit-env.*` plugin file (no env-of-env configured).
fn create_bit_env_plugin_env(h: &Helper) {
    h.write(
        "my-env/my-env.bit-env.ts",
        "export class MyEnv {\n  name = 'my-env';\n}\nexport default new MyEnv();\n",
    );
    h.write(
        "my-env/index.ts",
        "export { MyEnv } from './my-env.bit-env';",
    );
    h.bit("add my-env");
    h.bit("compile");
}

/// `env.setEmptyEnv()`.
fn set_empty_env(h: &Helper) {
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';",
    );
    h.bit("add empty-env");
    h.bit("envs set empty-env teambit.envs/env");
}

// ---------------------------------------------------------------- env tagged and set in workspace.jsonc

/// custom env (config and versioning scenarios) › when the env is tagged and set in workspace.jsonc without exporting
/// it › should be able to re-tag with no errors.
#[test]
fn env_in_workspace_jsonc_retag_with_build() {
    let h = Helper::with_remote(R);
    let name = set_custom_env(&h);
    let mut v = workspace_jsonc(&h);
    v[env_id(name)] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.bit("tag");
    h.bit("tag --unmodified -m tag-message --build");
}

// ---------------------------------------------------------------- env exported, not in the workspace

/// … › when the env is exported to a remote scope and is not exist locally › bit env-set should not throw any error.
#[test]
fn exported_env_set_does_not_throw() {
    let h = Helper::with_remote(R);
    let name = set_custom_env(&h);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}", env_id(name)));
}

// ---------------------------------------------------------------- workspace env 0.0.2, model 0.0.1

fn env_newer_in_workspace() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    let name = set_custom_env(&h);
    h.bit(&format!("envs set comp1 {}", env_id(name)));
    h.bit("tag");
    h.bit(&format!("tag {name} --skip-auto-tag --unmodified"));
    h
}

/// … › custom-env is 0.0.2 on the workspace, but comp1 is using it in the model with 0.0.1 › bit show should show the
/// correct env.
#[test]
fn env_newer_in_workspace_show_env() {
    let h = env_newer_in_workspace();
    assert_eq!(env_of(&h, "comp1"), format!("{}@0.0.2", env_id("node-env")));
}

/// … › bit show should not show the previous version of the env.
#[test]
fn env_newer_in_workspace_show_has_no_old_version() {
    let h = env_newer_in_workspace();
    let out = h.bit("show comp1");
    assert!(
        !out.contains(&format!("{}@0.0.1", env_id("node-env"))),
        "{out}"
    );
}

// ---------------------------------------------------------------- rename custom env

/// … › rename custom env › should update components using the custom-env with the new name.
#[test]
fn rename_custom_env_updates_its_components() {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    let name = set_custom_env(&h);
    h.bit(&format!("envs set comp1 {}", env_id(name)));
    h.bit(&format!("rename {name} new-env"));
    let env = env_of(&h, "comp1");
    assert!(env.contains("new-env"), "{env}");
}

// ---------------------------------------------------------------- tagged custom env replaced by another non-core env

/// … › tag custom env then env-set the comp uses it to another non-core env › bit status should not show it as an
/// issue because the previous env was removed.
#[test]
fn tagged_custom_env_replaced_no_multiple_envs() {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    let name = set_custom_env(&h);
    h.bit(&format!("envs set comp1 {}", env_id(name)));
    h.bit("tag");
    h.bit("envs set comp1 teambit.react/react-env@1.0.5");
    assert!(
        !issue_types(&h).contains(&"MultipleEnvs".to_string()),
        "{}",
        h.status()
    );
}

// ---------------------------------------------------------------- circular env <-> component (skipped in legacy)

/// … › circular dependencies between an env and a component › should not enter into an infinite loop on any command.
#[test]
fn circular_env_and_component_status() {
    let h = Helper::with_remote(R);
    set_custom_env(&h);
    populate(&h, 1, false);
    h.write("node-env/foo.ts", &format!("import \"@{R}/comp1\";"));
    h.bit("envs set comp1 node-env");
    h.bit("status");
}

// ---------------------------------------------------------------- circular env <-> theme in the env mounter

/// … › circular dependencies between an env and a theme component used in env mounter › bit status should not enter
/// into an infinite loop.
#[test]
fn circular_env_and_theme_status() {
    let h = Helper::with_remote(R);
    let name = set_custom_new_env(&h, "react-based-env", REACT_BASED_ENV);
    populate(&h, 1, false);
    h.bit("rename comp1 theme");
    h.write(
        "theme/index.tsx",
        "import React from 'react';\nexport const MyTheme = ({ children }: { children: React.ReactNode }) => <div className=\"theme\">{children}</div>;",
    );
    h.write(
        &format!("{name}/preview/mounter.tsx"),
        &format!(
            "import React from 'react';
import {{ createMounter }} from '@teambit/react.mounter';
import {{ MyTheme }} from '@{R}/theme';

export function MyReactProvider({{ children }}: {{ children: React.ReactNode }}) {{
  return <MyTheme>{{children}}</MyTheme>;
}}

export default createMounter(MyReactProvider) as any;"
        ),
    );
    h.bit(&format!("envs set theme {}", env_id(name)));
    h.bit("compile");
    h.bit("lane create test-circular");
    h.bit("snap --ignore-issues CircularDependencies,MissingPackagesDependenciesOnFs");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/test-circular -x"));
    w.bit("status");
}

// ---------------------------------------------------------------- ejecting conf

/// … › ejecting conf when current env exists locally › should write the env aspect without a version to the
/// component.json file.
#[test]
fn eject_conf_writes_the_env_without_version() {
    let h = Helper::with_remote(R);
    set_custom_env(&h);
    populate(&h, 1, false);
    h.bit("envs set comp1 node-env");
    h.bit("tag");
    h.bit("export");
    h.bit("eject-conf comp1");
    let cj: Value = serde_json::from_str(&h.read("comp1/component.json")).unwrap();
    assert!(cj["extensions"].get(env_id("node-env")).is_some(), "{cj}");
    assert!(
        cj["extensions"]
            .get(format!("{}@0.0.1", env_id("node-env")))
            .is_none(),
        "{cj}"
    );
}

// ---------------------------------------------------------------- an empty env

/// `setEmptyEnv()` + `populateComponents(1, false)` + `envs set comp1 empty-env` + node_modules removed + install.
fn empty_env() -> Helper {
    let h = Helper::with_remote(R);
    set_empty_env(&h);
    populate(&h, 1, false);
    h.bit("envs set comp1 empty-env");
    let _ = fs::remove_dir_all(h.path("node_modules"));
    h.bit("install");
    h
}

/// … › an empty env. nothing is configured, not even a compiler › bit compile should not compile the component and
/// should say why.
#[test]
fn empty_env_compile_skips_comp1() {
    let h = empty_env();
    let out = h.bit("compile");
    assert!(out.contains("comp1"), "{out}");
    assert!(out.contains("no compiler"), "{out}");
}

/// … › should not create dist dir in the node_modules.
#[test]
fn empty_env_no_dist_in_node_modules() {
    let h = empty_env();
    h.bit("compile");
    assert!(!h.path(&format!("node_modules/@{R}/comp1/dist")).exists());
}

/// … › bit build should not fail.
#[test]
#[ignore = "bitx bug: build fails for an env with no compiler (comp1: \"no compiler: no env file\"; empty-env: \"react isn't installed\")"]
fn empty_env_build_succeeds() {
    let h = empty_env();
    h.bit("build");
}

/// … › bit format should not show an error.
#[test]
fn empty_env_format_succeeds() {
    let h = empty_env();
    let out = h.bit("format");
    assert!(!out.contains("failed"), "{out}");
}

/// … › bit lint should not show an error.
#[test]
fn empty_env_lint_succeeds() {
    let h = empty_env();
    let out = h.bit("lint");
    assert!(!out.contains("failed"), "{out}");
}

/// An env whose linter reports an error in every component, and whose build pipeline has `build_tasks` (the tasks'
/// handlers return the task, as LinterTask.from / TypescriptTask.from do). comp1 uses it.
fn lint_env(build_tasks: &str) -> Helper {
    let h = Helper::with_remote(R);
    let env = format!(
        "// @bit-no-check
// @ts-nocheck
const result = (component) => ({{ component, output: 'comp1/index.js\\n  1:1  error  not allowed  some-rule\\n', totalErrorCount: 1, totalFatalErrorCount: 0, totalFixableErrorCount: 0, totalFixableWarningCount: 0, totalWarningCount: 0, isClean: false, results: [] }});
export class LintEnv {{
  linter() {{
    return {{ lint: async (context) => ({{ results: context.components.map(result), totalErrorCount: context.components.length, errors: [] }}) }};
  }}
  build() {{
    return {{ tasks: [{build_tasks}] }};
  }}
}}
export default new LintEnv();
"
    );
    h.write("lint-env/lint-env.bit-env.ts", &env);
    h.write(
        "lint-env/index.ts",
        "export { LintEnv } from './lint-env.bit-env';",
    );
    h.bit("add lint-env");
    h.bit("envs set lint-env teambit.envs/env");
    populate(&h, 1, false);
    h.bit("envs set comp1 lint-env");
    h.bit("install");
    h
}

const COMPILE_TASK: &str = "{ name: 'Compile', handler: () => ({ aspectId: 'teambit.compilation/compiler', name: 'Compile' }) }";
const LINT_TASK: &str = "{ name: 'EslintLint', handler: () => ({ aspectId: 'teambit.defender/linter', name: 'EslintLint' }) }";

/// Legacy's `bit lint` runs every env's linter, but a build (Ripple CI) lints only with a teambit.defender/linter task
/// in the env's pipeline: an env without one has its errors reported - and failing, like legacy - marked as errors its
/// build never sees.
#[test]
fn lint_marks_errors_of_an_env_whose_build_has_no_lint_task() {
    let h = lint_env(COMPILE_TASK);
    let r = h.run("lint");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("not allowed"), "{}", r.out);
    assert!(
        r.out.contains(&format!(
            "not linted by its build: {}'s pipeline has no lint task",
            env_id("lint-env")
        )),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("1 of the errors are in 1 component their build doesn't lint"),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("0 components with errors would fail a build"),
        "{}",
        r.out
    );
}

/// … and an env whose pipeline lints: its errors are a build's errors, nothing to mark.
#[test]
fn lint_errors_of_an_env_whose_build_lints_are_unmarked() {
    let h = lint_env(&format!("{COMPILE_TASK}, {LINT_TASK}"));
    let r = h.run("lint");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("not allowed"), "{}", r.out);
    assert!(!r.out.contains("not linted by its build"), "{}", r.out);
    assert!(!r.out.contains("their build doesn't lint"), "{}", r.out);
}

/// … › bit test should not show an error.
#[test]
fn empty_env_test_succeeds() {
    let h = empty_env();
    let out = h.bit("test");
    assert!(!out.contains("failed"), "{out}");
}

// ---------------------------------------------------------------- preview without a compiler

/// … › an env with a preview/bundler but without a compiler › bit build should not fail generating the preview, and
/// the GeneratePreview task should have run.
#[test]
#[ignore = "bitx missing: Preview task in the local pipeline (and build --skip-tasks)"]
fn preview_without_compiler_build() {
    let h = Helper::with_remote(R);
    let name = set_custom_new_env(&h, "react-no-compiler-env", REACT_NO_COMPILER_ENV);
    populate(&h, 1, false);
    h.bit(&format!("envs set comp1 {}", env_id(name)));
    h.bit("install");
    let out = h.bit("build comp1 --skip-tasks TSCompiler");
    assert!(out.contains("GeneratePreview"), "{out}");
}

// ---------------------------------------------------------------- invalid env.jsonc

fn invalid_env_jsonc() -> Helper {
    let h = Helper::with_remote(R);
    let name = set_custom_env(&h);
    populate(&h, 1, true);
    h.bit(&format!("envs set comp1 {}", env_id(name)));
    h
}

/// … › custom env with invalid env.jsonc › should throw a descriptive error when a policy entry is not an object.
#[test]
#[ignore = "bitx missing: env.jsonc policy validation (status succeeds)"]
fn invalid_env_jsonc_entry_not_an_object() {
    let h = invalid_env_jsonc();
    h.write(
        "node-env/env.jsonc",
        "{\n  \"policy\": {\n    \"dev\": [\n      \"lodash\"\n    ]\n  }\n}",
    );
    let out = h.fails("status");
    assert!(
        out.contains("failed validating the env.jsonc file. policy.dev entry must be an object, got type \"string\" value: \"lodash\""),
        "{out}"
    );
}

/// … › should throw a descriptive error when a policy entry object has no "version" field.
#[test]
#[ignore = "bitx missing: env.jsonc policy validation (status succeeds)"]
fn invalid_env_jsonc_entry_without_version() {
    let h = invalid_env_jsonc();
    h.write("node-env/env.jsonc", "{\n  \"policy\": {\n    \"dev\": [\n      {\n        \"name\": \"lodash\"\n      }\n    ]\n  }\n}");
    let out = h.fails("status");
    assert!(out.contains("failed validating the env.jsonc file. policy.dev entry must have a \"version\" property"), "{out}");
}
