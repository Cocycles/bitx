//! Forked env with "+" dependency markers (e2e/harmony/dependencies/forked-env-missing-deps.e2e.ts, a regression
//! test for teambit/bit#10150): an env whose dependency-resolver config has `"is-positive": "+"` (resolve the version
//! from the workspace) for one of its env.jsonc peers is tagged and exported; forked into a fresh workspace (the
//! config copied verbatim), `status` must report no `MissingManuallyConfiguredPackages` issue, nor any other.
//!
//! Translation notes:
//! - `setWorkspaceWithRemoteScope()` is `ws()` (default scope = the remote, `setupDefault()`'s workspace.jsonc keys,
//!   and `@teambit/*` from the case's registry - offline stand-ins of bit.cloud's packages, which legacy installs
//!   through bit.cloud's registry by default, `installFromBitDevRegistry`); `env.setCustomNewEnv(...)` is `set_custom_new_env` (the `react-based-env` fixture
//!   embedded).
//! - `reInitWorkspace({ disableMissingManuallyConfiguredPackagesIssue: false })` + `addRemoteScope()`: a second
//!   workspace of the case connected to the remote, with the default scope and preview keys of `reInitWorkspace` but
//!   the issue left enabled.
//! - `tagAllWithoutBuild()` is `tag` (bitx's tag doesn't build).
//! - `expectStatusToNotHaveIssue(name)` / `expectStatusToNotHaveIssues()`: the issue types in `status --json`.

#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const VARIANTS: &str = "teambit.workspace/variants";
const ENV_NAME: &str = "react-based-env";

fn write_bitmap(h: &Helper, b: &Value) {
    let text = h.read(".bitmap");
    let header = &text[..text.find('{').unwrap()];
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(b).unwrap()),
    );
}

/// Every issue type in `status --json`.
fn all_issues(h: &Helper) -> Vec<String> {
    let status = h.status();
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// the describe's `before`: the source workspace tags and exports the env, a fresh one forks it.
fn forked() -> (Helper, Helper) {
    let h = ws();
    let env_policy = json!({ "peers": [{ "name": "is-positive", "version": "3.1.0", "supportedRange": "^3.0.0" }] });
    set_custom_new_env(&h, &json!({ "policy": env_policy }), true, None, None);
    h.bit("install is-positive@3.1.0");
    let mut b = h.bitmap();
    b[ENV_NAME]["config"][DR] = json!({ "policy": { "dependencies": { "is-positive": "+" } } });
    write_bitmap(&h, &b);
    h.bit("tag");
    h.bit("export");

    let w = h.another_workspace("ws2", R);
    w.serve_standins();
    add_ws_key(&w, "teambit.preview/preview", json!({ "disabled": true }));
    w.bit(&format!("fork {R}/{ENV_NAME} my-forked-env"));
    (h, w)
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

/// forked env with "+" dependency markers › fork an env whose dep-resolver config has "+" entries for env peer
/// packages › bit status should not have MissingManuallyConfiguredPackages issue for the forked env
#[test]
fn forked_env_has_no_missing_manually_configured_packages() {
    let (_h, w) = forked();
    let issues = all_issues(&w);
    assert!(
        !issues
            .iter()
            .any(|i| i == "MissingManuallyConfiguredPackages"),
        "{}",
        w.status()
    );
}

/// forked env with "+" dependency markers › fork an env whose dep-resolver config has "+" entries for env peer
/// packages › bit status should not have any component issues
#[test]
fn forked_env_has_no_issues() {
    let (_h, w) = forked();
    assert!(all_issues(&w).is_empty(), "{}", w.status());
}
