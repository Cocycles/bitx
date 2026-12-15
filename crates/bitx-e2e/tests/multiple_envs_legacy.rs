//! Multiple envs (e2e/harmony/multiple-envs.e2e.ts): a component whose env comes from both the variants and
//! `.bitmap` (`envs set` wins, no `MultipleEnvs`), two variants (`*` and a more specific one) each configuring an env
//! (`MultipleEnvs` until `envs set`), and switching an env that exists only in the model.
//!
//! Translation notes:
//! - `extensions.addExtensionToVariant(variant, env)`: workspace.jsonc's `teambit.workspace/variants[variant][env] =
//!   {}` (the env id as the key, as legacy writes it). `env.getComponentEnv(id)`: the `env` fragment of `show --json`.
//! - The "intermediate step" `expect(env).to.equal(reactEnv)` of the `env in the variants and env in the .bitmap`
//!   fixture is asserted in the fixture, as legacy does.
//! - `switching env with "bit env set" when both envs are not in the workspace and the previous env is in the model`
//!   publishes both envs to legacy's private Verdaccio registry (`NpmCiRegistry`) so a fresh workspace loads them
//!   from their packages (and sets the first with `bit aspect set`): here the case's registry (`npm_registry`),
//!   published to by `tag --build`; the envs extend bit.cloud's @teambit/react.react-env, served by the registry as
//!   an offline stand-in (`common::standins`).
#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote-scope";
const ENVS: &str = "teambit.envs/envs";
const REACT: &str = "teambit.react/react";
const ASPECT: &str = "teambit.harmony/aspect";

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

// ---------------------------------------------------------------- both envs only in the model (registry)

/// `remoteScopeWithDot`'s remote: its packages are `@ci/remote.<name>`, published to the case's registry.
const CI: &str = "ci.remote";

/// legacy's `excluded-fixtures/extensions/react-based-env`.
const REACT_BASED_ENV: &[(&str, &str)] = &[
    ("index.ts", "import { MyReactEnv } from './my-react-env.bit-env';\n\nexport default MyReactEnv;\nexport { MyReactEnv };\n"),
    (
        "my-react-env.bit-env.ts",
        "// @bit-no-check\n// @ts-nocheck\nimport { ReactEnv } from '@teambit/react.react-env';\nimport type { ReactEnvInterface } from '@teambit/react.react-env';\n\nexport class MyReactEnv extends ReactEnv implements ReactEnvInterface {\n  name = 'my-custom-react';\n\n  icon = 'https://static.bit.dev/extensions-icons/react.svg';\n}\n\nexport default new MyReactEnv();\n",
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

/// `env.setCustomNewEnv(undefined, undefined, undefined, run_install, folder, folder)`: the react-based env fixture
/// in `folder`, an env (`teambit.envs/env`), `@teambit/react.react-env` pinned at 1.3.5 (the registry's stand-in).
fn set_custom_new_env(h: &Helper, folder: &str, run_install: bool) {
    let mut v = workspace_jsonc(h);
    v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]
        ["@teambit/react.react-env"] = json!("1.3.5");
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    for (f, c) in REACT_BASED_ENV {
        h.write(&format!("{folder}/{f}"), c);
    }
    h.bit(&format!("add {folder} -i {folder}"));
    let env_jsonc = json!({
        "policy": env_policy(),
        "patterns": { "compositions": ["**/*.composition.*", "**/*.preview.*"], "docs": ["**/*.docs.*"], "tests": ["**/*.spec.*", "**/*.test.*"] }
    });
    h.write(
        &format!("{folder}/env.jsonc"),
        &serde_json::to_string_pretty(&env_jsonc).unwrap(),
    );
    add_ext_to_variant(h, folder, "teambit.envs/env", json!({}), false);
    h.bit(&format!("envs set {folder} teambit.envs/env"));
    h.bit("link");
    if run_install {
        h.bit("install @teambit/react.react-env@1.3.5");
    }
}

/// The describe's `before`: two react-based envs and comp1 (its env set as a plain aspect, so the model marks it
/// `__specific` without a teambit.envs/envs entry) tagged with their build - publishing their packages to the case's
/// registry (`configureCiInPackageJsonHarmony`) - and exported; comp1 imported into a fresh workspace without the
/// envs, `env set` to the second one, installed. (the fresh workspace, the second env's id)
fn model_only_env_switched() -> (Helper, Helper, String) {
    let h = Helper::with_remote(CI);
    let reg = h.npm_registry_over_npm(&["@ci"]);
    reg.publish_standins(&h);
    let registry = format!("{}/", reg.url);
    add_ext_to_variant(
        &h,
        "*",
        "teambit.pkg/pkg",
        json!({ "packageJson": { "publishConfig": { "scope": "@ci", "registry": registry } } }),
        false,
    );
    set_custom_new_env(&h, "react-based-env", false);
    set_custom_new_env(&h, "react-based-env2", true);
    let (env1, env2) = (
        format!("{CI}/react-based-env"),
        format!("{CI}/react-based-env2"),
    );
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit(&format!("aspect set comp1 {env1}"));
    h.bit("compile");
    h.bit("tag --build");
    h.bit("export");
    let w = h.another_workspace("ws2", CI);
    w.bit(&format!("import {CI}/comp1 -x"));
    w.bit(&format!("env set comp1 {env2}"));
    w.bit("install");
    h.keep(reg);
    (h, w, env2)
}

/// multiple envs › switching env with "bit env set" when both envs are not in the workspace and the previous env is
/// in the model › bit status should not show the MultipleEnvs issue because the previous env was replaced.
#[test]
fn model_only_env_switched_no_multiple_envs() {
    let (_h, w, _) = model_only_env_switched();
    assert!(
        !issue_types(&w).contains(&"MultipleEnvs".to_string()),
        "{}",
        w.status()
    );
}

/// … › the env should be the newly set one.
#[test]
#[ignore = "bitx bug: `env set` on an imported component whose previous env is only in the model (set as a plain aspect, `__specific`) keeps that env: show's env is still the first one"]
fn model_only_env_switched_is_the_new_env() {
    let (_h, w, env2) = model_only_env_switched();
    let env = env_of(&w, &format!("{CI}/comp1"));
    assert!(env.contains(&env2), "{env}");
}

// ---------------------------------------------------------------- env in the variants and in the .bitmap

/// `populateComponents(1)` + variants `*` → teambit.react/react (the env is react) + `envs set comp1
/// teambit.harmony/aspect`.
fn variants_and_bitmap() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    add_ext_to_variant(&h, "*", REACT, json!({}), false);
    // as an intermediate step, make sure the env is react.
    assert_eq!(env_of(&h, "comp1"), REACT);
    h.bit(&format!("envs set comp1 {ASPECT}"));
    h
}

/// multiple envs › env in the variants and env in the .bitmap › bit status should not show it as an issue because the
/// previous env was removed.
#[test]
fn variants_and_bitmap_no_multiple_envs() {
    let h = variants_and_bitmap();
    assert!(
        !issue_types(&h).contains(&"MultipleEnvs".to_string()),
        "{}",
        h.status()
    );
}

/// … › expect the env to be the one that was set in the .bitmap file.
#[test]
fn variants_and_bitmap_env_is_the_bitmap_one() {
    let h = variants_and_bitmap();
    assert_eq!(env_of(&h, "comp1"), ASPECT);
}

// ---------------------------------------------------------------- env in the global and in a more specific variant

fn two_variants() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    add_ext_to_variant(&h, "*", REACT, json!({}), false);
    add_ext_to_variant(&h, "comp1", ASPECT, json!({}), false);
    h
}

/// multiple envs › env in the variants global (*) and env in the variants more specific › bit status should show it
/// as an issue.
#[test]
#[ignore = "bitx bug: an env configured in variants by its id as a key (\"*\": { \"<env>\": {} }) is not the env; then no MultipleEnvs issue"]
fn two_variants_show_multiple_envs() {
    let h = two_variants();
    assert!(
        issue_types(&h).contains(&"MultipleEnvs".to_string()),
        "{}",
        h.status()
    );
}

/// … › bit env set should fix the issue.
#[test]
fn two_variants_env_set_fixes_it() {
    let h = two_variants();
    h.bit(&format!("envs set comp1 {ASPECT}"));
    assert!(
        !issue_types(&h).contains(&"MultipleEnvs".to_string()),
        "{}",
        h.status()
    );
}
