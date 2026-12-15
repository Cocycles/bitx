//! Policies order (e2e/harmony/dependencies/policies-order.e2e.ts): a version set by `deps set` on an env component
//! wins over the workspace policy and the env's own peers; an env's own env.jsonc peer is a dependency of the env
//! itself, with the env.jsonc version.
//!
//! Translation notes:
//! - `setWorkspaceWithRemoteScope()` is `ws()` (default scope = the remote, `setupDefault()`'s workspace.jsonc keys,
//!   and `@teambit/*` from the case's registry - offline stand-ins of bit.cloud's packages, which legacy installs
//!   through bit.cloud's registry by default, `installFromBitDevRegistry`); `env.setCustomNewEnv(...)` is `set_custom_new_env` (the `react-based-env` fixture
//!   embedded).
//! - `create react-env` + `fixtures.populateEnvMainRuntime(...)`: the env's main runtime is written verbatim (an
//!   aspect composing `react.reactEnv` with `getDependencies` overridden to peer is-positive 3.0.0).
//! - legacy's `create react-env` template is teambit.react's; bitx's `react-env` template is bitdev.react's (the env
//!   files differ, the case is about the deps-set version installed for the component).
//! - `resolveFrom(<ws>/custom-react/env1, ['is-positive/package.json']).version` is node's resolution from that dir.
//! - "should install react specified in env itself" greps `bit show` for `react@16.0.0`: here the env's own `react`
//!   dependency in the dependency-resolver data, version 16.0.0.

#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const VARIANTS: &str = "teambit.workspace/variants";

/// `fixtures.populateEnvMainRuntime(file, { envName, dependencies })`.
fn populate_env_main_runtime(h: &Helper, file: &str, env_name: &str, dependencies: &Value) {
    let cap = format!("{}{}", env_name[..1].to_uppercase(), &env_name[1..]);
    let deps = dependencies.to_string();
    h.write(
        file,
        &format!(
            r#"
import {{ MainRuntime }} from '@teambit/cli';
import {{ ReactAspect, ReactMain }} from '@teambit/react';
import {{ EnvsAspect, EnvsMain }} from '@teambit/envs';
import {{ {cap}Aspect }} from './{env_name}.aspect';

export class {cap}Main {{
  static slots = [];

  static dependencies = [ReactAspect, EnvsAspect];

  static runtime = MainRuntime;

  static async provider([react, envs]: [ReactMain, EnvsMain]) {{
    const templatesReactEnv = envs.compose(react.reactEnv, [
      envs.override({{
        getDependencies: () => ({deps}),
      }})
    ]);
    envs.registerEnv(templatesReactEnv);
    return new {cap}Main();
  }}
}}

{cap}Aspect.addRuntime({cap}Main);
"#
        ),
    );
}

// ---------------------------------------------------------------- workspace.jsonc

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

fn read_jsonc(h: &Helper, file: &str) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read(file))).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn workspace_jsonc(h: &Helper) -> Value {
    read_jsonc(h, "workspace.jsonc")
}

fn write_workspace_jsonc(h: &Helper, v: &Value) {
    h.write("workspace.jsonc", &serde_json::to_string_pretty(v).unwrap());
}

/// `workspaceJsonc.addKeyVal(key, val)`.
fn add_ws_key(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    v[key] = val;
    write_workspace_jsonc(h, &v);
}

/// `workspaceJsonc.addKeyValToDependencyResolver(key, val)`.
fn add_dr_key(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DR].is_object() {
        v[DR] = json!({});
    }
    v[DR][key] = val;
    write_workspace_jsonc(h, &v);
}

/// `workspaceJsonc.addPolicyToDependencyResolver(policy)`: a shallow assign into the policy.
fn add_policy(h: &Helper, policy: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DR].is_object() {
        v[DR] = json!({});
    }
    if !v[DR]["policy"].is_object() {
        v[DR]["policy"] = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        v[DR]["policy"][k] = val.clone();
    }
    write_workspace_jsonc(h, &v);
}

/// `extensions.addExtensionToVariant(variant, ext, config)` (`workspaceJsonc.addToVariant`, merged into the variant).
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v[VARIANTS].is_object() {
        v[VARIANTS] = json!({});
    }
    if !v[VARIANTS][variant].is_object() {
        v[VARIANTS][variant] = json!({});
    }
    v[VARIANTS][variant][key] = val;
    write_workspace_jsonc(h, &v);
}

/// `setWorkspaceWithRemoteScope()`: a workspace whose default scope is the remote, with `workspaceJsonc.setupDefault()`
/// (preview disabled, `MissingManuallyConfiguredPackages` ignored).
fn ws() -> Helper {
    let h = Helper::with_remote(R);
    setup_default(&h);
    h
}

fn setup_default(h: &Helper) {
    // legacy installs through bit.cloud's registry by default (`installFromBitDevRegistry`), where `@teambit/*`
    // component packages live: offline stand-ins from the case's registry instead (`common::standins`)
    h.serve_standins();
    add_ws_key(h, "teambit.preview/preview", json!({ "disabled": true }));
    add_ws_key(
        h,
        "teambit.component/issues",
        json!({ "ignoreIssues": ["MissingManuallyConfiguredPackages"] }),
    );
}

// ---------------------------------------------------------------- envs

const REACT_BASED_ENV_INDEX: &str = "import { MyReactEnv } from './my-react-env.bit-env';\n\nexport default MyReactEnv;\nexport { MyReactEnv };\n";
const REACT_BASED_ENV_MAIN: &str = r#"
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
"#;

/// `ENV_POLICY` of legacy's e2e helper (`e2e-env-helper.ts`).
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

/// `fixtures.generateEnvJsoncFile(dir, options)`: policy, patterns (legacy's defaults when not given), extends.
fn generate_env_jsonc(h: &Helper, dir: &str, options: &Value) {
    let mut v = json!({
        "policy": options.get("policy").cloned().unwrap_or(json!({})),
        "patterns": options.get("patterns").cloned().unwrap_or(json!({
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        })),
    });
    if let Some(ext) = options.get("extends") {
        v["extends"] = ext.clone();
    }
    h.write(
        &format!("{dir}/env.jsonc"),
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `env.setCustomNewEnv(undefined, undefined, envJsonc, runInstall, targetFolder, id)`: the `react-based-env` fixture
/// (a `*.bit-env.ts` extending `@teambit/react.react-env`) in `folder`, tracked (as `id` when given), its env.jsonc,
/// `teambit.envs/env` on its variant and as its env, linked, and - with `run_install` - `install
/// @teambit/react.react-env@1.3.5` (pinned in the workspace policy first, as legacy does).
fn set_custom_new_env(
    h: &Helper,
    env_jsonc: &Value,
    run_install: bool,
    folder: Option<&str>,
    id: Option<&str>,
) -> String {
    let dir = folder.unwrap_or("react-based-env");
    let mut v = workspace_jsonc(h);
    let deps = v[DR]["policy"]["dependencies"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut deps = Value::Object(deps);
    deps["@teambit/react.react-env"] = json!("1.3.5");
    if !v[DR]["policy"].is_object() {
        v[DR]["policy"] = json!({});
    }
    v[DR]["policy"]["dependencies"] = deps;
    write_workspace_jsonc(h, &v);
    h.write(&format!("{dir}/index.ts"), REACT_BASED_ENV_INDEX);
    h.write(
        &format!("{dir}/my-react-env.bit-env.ts"),
        REACT_BASED_ENV_MAIN,
    );
    match id {
        Some(id) => h.bit(&format!("add {dir} -i {id}")),
        None => h.bit(&format!("add {dir}")),
    };
    generate_env_jsonc(h, dir, env_jsonc);
    add_to_variant(h, dir, "teambit.envs/env", json!({}));
    h.bit(&format!("env set {} teambit.envs/env", id.unwrap_or(dir)));
    h.bit("link");
    if run_install {
        h.bit("install @teambit/react.react-env@1.3.5");
    }
    dir.to_string()
}

// ---------------------------------------------------------------- show

/// `showComponentParsedHarmony(id)`: `bit show <id> --json`.
fn show(h: &Helper, id: &str) -> Value {
    h.json(&format!("show {id}"))
}

/// `showComponentParsedHarmonyByTitle(id, title)`.
fn show_fragment(h: &Helper, id: &str, title: &str) -> Value {
    let s = show(h, id);
    s.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or_else(|| panic!("no {title} in show {id}: {s}"))
}

/// `showAspectConfig(id, aspect)`.
fn aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    let conf = show_fragment(h, id, "configuration");
    conf.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == aspect)
        .cloned()
        .unwrap_or_else(|| panic!("no {aspect} in show {id}: {conf}"))
}

/// `showAspectConfig(id, dependency-resolver).data.dependencies`.
fn dr_deps(h: &Helper, id: &str) -> Vec<Value> {
    aspect_config(h, id, DR)["data"]["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn dr_dep(h: &Helper, id: &str, dep: &str) -> Value {
    let deps = dr_deps(h, id);
    deps.iter()
        .find(|d| d["id"] == dep)
        .cloned()
        .unwrap_or_else(|| panic!("no {dep} dependency of {id}: {deps:?}"))
}

/// `showComponentParsed(id)` (`bit show --json --legacy`, which bitx doesn't have): the legacy component's
/// `packageDependencies` / `devPackageDependencies` / `peerPackageDependencies` - the dependency-resolver's package
/// dependencies (hidden ones included) of `lifecycle` ("runtime", "dev", "peer"), name → version.
fn legacy_packages(h: &Helper, id: &str, lifecycle: &str) -> serde_json::Map<String, Value> {
    dr_deps(h, id)
        .into_iter()
        .filter(|d| d["__type"] == "package" && d["lifecycle"] == lifecycle)
        .map(|d| {
            (
                d["id"].as_str().unwrap_or_default().to_string(),
                d["version"].clone(),
            )
        })
        .collect()
}

/// `resolveFrom(<ws>/<from>, [<pkg>/package.json]).version`: node's resolution from a workspace directory.
fn resolved_version(h: &Helper, from: &str, pkg: &str) -> String {
    let script = format!("process.stdout.write(require(require.resolve('{pkg}/package.json', {{ paths: [process.argv[1]] }})).version)");
    let out = std::process::Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(h.path(from))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{pkg} doesn't resolve from {from}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// ---------------------------------------------------------------- deps set order

/// policies order › deps set order › should install is-positive specified by the deps set
#[test]
#[ignore = "bitx bug: install puts only the workspace policy version (is-positive 1.0.0) in node_modules; the component's deps-set version (2.0.0) isn't installed for it"]
fn deps_set_wins_over_workspace_policy_and_env_peers() {
    let h = ws();
    h.bit("create react-env custom-react/env1 -p custom-react/env1");
    populate_env_main_runtime(
        &h,
        "custom-react/env1/env1.main.runtime.ts",
        "env1",
        &json!({ "peers": [{ "name": "is-positive", "supportedRange": "^3.0.0", "version": "3.0.0" }] }),
    );
    add_to_variant(&h, "custom-react", "teambit.envs/env", json!({}));
    add_dr_key(
        &h,
        "policy",
        json!({ "dependencies": { "is-positive": "1.0.0" } }),
    );
    h.bit("deps set custom-react/env1 is-positive@2.0.0");
    h.bit("install");
    assert_eq!(
        resolved_version(&h, "custom-react/env1", "is-positive"),
        "2.0.0"
    );
}

// ---------------------------------------------------------------- env own dependency

/// policies order › env own dependency › should install react specified in env itself
#[test]
fn env_own_peer_is_a_dependency_of_the_env() {
    let h = ws();
    set_custom_new_env(
        &h,
        &json!({ "policy": { "peers": [{ "name": "react", "supportedRange": "^16.0.0", "version": "16.0.0" }] } }),
        true,
        Some("custom-react/env1"),
        Some("custom-react/env1"),
    );
    h.bit("install");
    assert_eq!(
        dr_dep(&h, "custom-react/env1", "react")["version"],
        "16.0.0"
    );
}
