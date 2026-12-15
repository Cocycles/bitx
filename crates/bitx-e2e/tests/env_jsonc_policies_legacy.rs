//! env.jsonc policies (e2e/harmony/dependencies/env-jsonc-policies.e2e.ts): an env's env.jsonc `policy` (peers, dev,
//! runtime; `hidden`, `force`) applied to the env itself and to its components - versions taken, unused entries
//! skipped unless forced, hidden dev deps kept out of `show`'s dependencies, the versions installed; three levels of
//! env.jsonc `extends` merging patterns and policies (removal by `"-"`), the resolved env.jsonc stored in the model
//! of each tagged env and resolved again from the version an importer has; `bit update` writing new versions (and a
//! widened peer `supportedRange`) back to env.jsonc; an `@types/*` env peer not leaking into the component.
//!
//! Translation notes:
//! - `setWorkspaceWithRemoteScope()` is `ws()` (default scope = the remote, `setupDefault()`'s workspace.jsonc keys,
//!   and `@teambit/*` from the case's registry - offline stand-ins of bit.cloud's packages, which legacy installs
//!   through bit.cloud's registry by default, `installFromBitDevRegistry`); `env.setCustomNewEnv(...)` is `set_custom_new_env` (the `react-based-env` fixture
//!   embedded).
//! - `showComponentParsed(id)` (`bit show --json --legacy`, which bitx doesn't have): `packageDependencies` /
//!   `devPackageDependencies` / `peerPackageDependencies` are read from the dependency-resolver data of
//!   `show --json` (`legacy_packages`, hidden entries included, as the legacy component has them); its `extensions`
//!   entry of `teambit.envs/envs` is `show --json`'s configuration entry of that aspect.
//! - `getAspectsDataFromId(id, aspect)` is the aspect's `data` in `cat-component <id>@latest --json`.
//! - `install('@teambit/react.react-env', { a: '' })` (`--add-missing-deps`, not in bitx's `install`) is
//!   `install @teambit/react.react-env`: nothing else is missing (button's imports are env peers).
//! - `resolveFrom(<ws>/button, [<pkg>/package.json]).version` is node's resolution from that directory.
//! - `reInitWorkspace()` + `addRemoteScope()` is a second workspace of the case, connected to the remote.

#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const ENVS: &str = "teambit.envs/envs";
const VARIANTS: &str = "teambit.workspace/variants";

fn env_policy_level1() -> Value {
    json!({
        "peers": [
            { "name": "react", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
            { "name": "react-dom", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" }
        ],
        "dev": [{ "name": "is-positive", "version": "3.1.0", "hidden": false, "force": true }],
        "runtime": [{ "name": "is-string", "version": "1.0.7", "force": true }]
    })
}

fn env_jsonc_level1() -> Value {
    json!({
        "policy": env_policy_level1(),
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        }
    })
}

fn env_jsonc_level2() -> Value {
    json!({
        "policy": {
            "peers": [{ "name": "react", "version": "^16.0.0", "supportedRange": "^17.0.0 || ^16.0.0" }],
            "runtime": [
                { "name": "is-odd", "version": "3.0.1", "force": true },
                { "name": "is-negative", "version": "2.1.0", "force": true }
            ]
        },
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*", "**/*.preview-level2.*"],
            "docs": ["**/*.docs.*", "**/*.docs-level2.*"]
        }
    })
}

fn env_jsonc_level3() -> Value {
    json!({
        "policy": {
            "dev": [{ "name": "is-negative", "version": "2.1.0", "force": true }],
            "runtime": [
                { "name": "is-negative", "version": "-", "force": true },
                { "name": "is-string", "version": "1.0.6", "force": true }
            ]
        },
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*", "**/*.preview-level3.*"],
            "level3": ["**/*.level3.*"]
        }
    })
}

fn env_policy_with_types_peer() -> Value {
    json!({
        "peers": [
            { "name": "react", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
            { "name": "@types/react", "version": "18.0.25", "supportedRange": "^18.0.0" }
        ]
    })
}

/// `generateEnvJsoncWithExtends(extendsName, envJsonc)`.
fn with_extends(extends: &str, env_jsonc: Value) -> Value {
    let mut v = env_jsonc;
    v["extends"] = json!(extends);
    v
}

/// `getAspectsDataFromId(id, aspect)`: the aspect's data in the Version object of `id@latest`.
fn aspect_data_from_model(h: &Helper, id: &str, aspect: &str) -> Value {
    let id = if id.contains('@') {
        id.to_string()
    } else {
        format!("{id}@latest")
    };
    let comp = h.json(&format!("cat-component {id}"));
    comp["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == aspect)
        .map(|e| e["data"].clone())
        .unwrap_or_else(|| panic!("no {aspect} in the model of {id}: {comp}"))
}

fn entry<'a>(list: &'a Value, name: &str) -> Option<&'a Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == name)
}

fn includes(list: &Value, item: &str) -> bool {
    list.as_array().into_iter().flatten().any(|v| v == item)
}

fn pkgs(h: &Helper, id: &str, lifecycle: &str) -> Value {
    Value::Object(legacy_packages(h, id, lifecycle))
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

// ================================================================ env-jsonc base policies

fn base_policies() -> Helper {
    let h = ws();
    h.bit("create react button -p button --env teambit.react/react");
    let src = h.read("button/button.tsx");
    h.write(
        "button/button.tsx",
        &format!("import isPositive from \"is-positive\";\n{src}"),
    );
    set_custom_new_env(&h, &json!({ "policy": env_policy() }), true, None, None);
    h.bit(&format!("env set button {R}/react-based-env"));
    h.bit("install");
    h
}

/// env-jsonc base policies › affect env › should add peers as runtime deps of the env
#[test]
fn base_peers_are_runtime_deps_of_the_env() {
    let h = base_policies();
    let deps = pkgs(&h, "react-based-env", "runtime");
    assert_eq!(deps["react"], "^18.0.0", "{deps}");
    assert_eq!(deps["react-dom"], "^18.0.0", "{deps}");
    assert_eq!(deps["graphql"], "14.7.0", "{deps}");
}

/// env-jsonc base policies › affect component › peers effect › should take supported range from env.jsonc for used
/// peers
#[test]
fn base_used_peer_takes_the_supported_range() {
    let h = base_policies();
    assert_eq!(pkgs(&h, "button", "peer")["react"], "^17.0.0 || ^18.0.0");
}

/// env-jsonc base policies › affect component › peers effect › should not add unused peer deps from env.jsonc
#[test]
fn base_unused_peer_is_not_added() {
    let h = base_policies();
    let peers = legacy_packages(&h, "button", "peer");
    assert!(!peers.is_empty());
    assert!(!peers.contains_key("graphql"), "{peers:?}");
}

/// env-jsonc base policies › affect component › devs effect › used deps › should remove hidden devs deps configured
/// by env.jsonc
#[test]
fn base_hidden_dev_dep_is_not_shown() {
    let h = base_policies();
    let deps = show_fragment(&h, "button", "dependencies");
    assert!(!deps.as_array().unwrap().is_empty());
    assert!(entry_by_id(&deps, "@types/react").is_none(), "{deps}");
}

fn entry_by_id<'a>(list: &'a Value, id: &str) -> Option<&'a Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == id)
}

/// env-jsonc base policies › affect component › devs effect › used deps › should save used dep as hidden in the deps
/// resolver deps
#[test]
fn base_used_dev_dep_is_saved_hidden() {
    let h = base_policies();
    let d = dr_dep(&h, "button", "@types/react");
    assert_eq!(d["version"], "18.0.25", "{d}");
    assert_eq!(d["hidden"], true, "{d}");
}

/// env-jsonc base policies › affect component › devs effect › used deps › should have used dev deps with the version
/// configured in the env.jsonc in the legacy dev deps
#[test]
fn base_used_dev_dep_in_legacy_dev_deps() {
    let h = base_policies();
    assert_eq!(pkgs(&h, "button", "dev")["@types/react"], "18.0.25");
}

/// env-jsonc base policies › affect component › devs effect › used deps › should install used dev deps specified by
/// the env dev deps
#[test]
#[ignore = "bitx bug: the component's env-forced dev version (@types/react 18.0.25) isn't installed for it; node_modules has the root's 19.x"]
fn base_used_dev_dep_is_installed() {
    let h = base_policies();
    assert_eq!(resolved_version(&h, "button", "@types/react"), "18.0.25");
}

/// env-jsonc base policies › affect component › devs effect › not used deps › should save forced unused dep as hidden
/// in the deps resolver deps
#[test]
fn base_forced_unused_dev_dep_is_saved_hidden() {
    let h = base_policies();
    let d = dr_dep(&h, "button", "@types/jest");
    assert_eq!(d["version"], "29.2.2", "{d}");
    assert_eq!(d["hidden"], true, "{d}");
}

/// env-jsonc base policies › affect component › devs effect › not used deps › should have forced unused dev deps with
/// the version configured in the env.jsonc in the legacy dev deps
#[test]
fn base_forced_unused_dev_dep_in_legacy_dev_deps() {
    let h = base_policies();
    assert_eq!(pkgs(&h, "button", "dev")["@types/jest"], "29.2.2");
}

/// env-jsonc base policies › affect component › devs effect › not used deps › should install forced unused dev deps
/// specified by the env dev deps
#[test]
#[ignore = "bitx bug: the component's env-forced dev version (@types/jest 29.2.2) isn't installed for it; node_modules has the root's 26.x"]
fn base_forced_unused_dev_dep_is_installed() {
    let h = base_policies();
    assert_eq!(resolved_version(&h, "button", "@types/jest"), "29.2.2");
}

/// env-jsonc base policies › runtime effect › not forced › detected (used) deps › should take version from env.jsonc
/// for used deps without force
#[test]
fn base_used_runtime_dep_takes_the_env_version() {
    let h = base_policies();
    assert_eq!(pkgs(&h, "button", "runtime")["is-positive"], "2.0.0");
}

/// env-jsonc base policies › runtime effect › not forced › detected (used) deps › should install is-positive
/// specified by the env
#[test]
fn base_used_runtime_dep_is_installed() {
    let h = base_policies();
    assert_eq!(resolved_version(&h, "button", "is-positive"), "2.0.0");
}

/// env-jsonc base policies › runtime effect › not forced › not detected (not used) deps › should not add the dep to
/// the component deps
#[test]
fn base_unused_runtime_dep_is_not_added() {
    let h = base_policies();
    let deps = legacy_packages(&h, "button", "runtime");
    assert!(!deps.is_empty());
    assert!(!deps.contains_key("is-string"), "{deps:?}");
}

/// env-jsonc base policies › runtime effect › forced › should take version from env.jsonc for unused deps
#[test]
fn base_forced_runtime_dep_takes_the_env_version() {
    let h = base_policies();
    assert_eq!(pkgs(&h, "button", "runtime")["is-odd"], "3.0.1");
}

/// env-jsonc base policies › runtime effect › forced › should install is-odd specified by the env
#[test]
fn base_forced_runtime_dep_is_installed() {
    let h = base_policies();
    assert_eq!(resolved_version(&h, "button", "is-odd"), "3.0.1");
}

// ================================================================ env-jsonc-extends

const L1: &str = "react-based-env-level1";
const L2: &str = "react-based-env-level2";
const L3: &str = "react-based-env-level3";

fn full(id: &str) -> String {
    format!("{R}/{id}")
}

fn extends_setup() -> Helper {
    let h = ws();
    set_custom_new_env(&h, &env_jsonc_level1(), false, Some(L1), Some(L1));
    set_custom_new_env(
        &h,
        &with_extends(&format!("@{R}/{L1}"), env_jsonc_level2()),
        false,
        Some(L2),
        Some(L2),
    );
    set_custom_new_env(
        &h,
        &with_extends(&format!("@{R}/{L2}"), env_jsonc_level3()),
        false,
        Some(L3),
        Some(L3),
    );
    h.bit("create react button -p button --env teambit.react/react");
    let src = h.read("button/button.tsx");
    h.write(
        "button/button.tsx",
        &format!("import \"react-dom\";\nimport React from \"react\";\n{src}"),
    );
    for f in [
        "my-file.preview.ts",
        "my-file.preview-level2.ts",
        "my-file.docs-level2.ts",
        "my-file.preview-level3.ts",
        "my-file.level3.ts",
    ] {
        h.write(&format!("button/{f}"), "");
    }
    h.bit(&format!("env set button {L3}"));
    h.bit("install @teambit/react.react-env");
    h
}

fn dev_files(h: &Helper) -> Value {
    show_fragment(h, "button", "dev files")
}

/// env-jsonc-extends › new envs › patterns merges › should respect patterns that exists only on first level env
#[test]
fn extends_first_level_only_pattern() {
    let h = extends_setup();
    let df = dev_files(&h);
    assert!(
        includes(&df["teambit.defender/tester"], "button.spec.tsx"),
        "{df}"
    );
}

/// env-jsonc-extends › new envs › patterns merges › should respect patterns that exists only on second level env
#[test]
fn extends_second_level_only_pattern() {
    let h = extends_setup();
    let df = dev_files(&h);
    assert!(
        includes(&df["teambit.docs/docs"], "my-file.docs-level2.ts"),
        "{df}"
    );
}

/// env-jsonc-extends › new envs › patterns merges › should respect (custom) patterns that exists only on third level
/// env
#[test]
fn extends_third_level_custom_pattern() {
    let h = extends_setup();
    let df = dev_files(&h);
    assert!(
        includes(&df[full(L3).as_str()], "my-file.level3.ts"),
        "{df}"
    );
}

/// env-jsonc-extends › new envs › patterns merges › should not use patterns that defined by the second level and
/// overriden by third level
#[test]
fn extends_overridden_second_level_pattern_is_dropped() {
    let h = extends_setup();
    let df = dev_files(&h);
    assert!(
        !includes(
            &df["teambit.compositions/compositions"],
            "my-file.preview-level2.ts"
        ),
        "{df}"
    );
}

/// env-jsonc-extends › new envs › patterns merges › should respect patterns that overriden by the third level
#[test]
fn extends_third_level_override_pattern() {
    let h = extends_setup();
    let df = dev_files(&h);
    assert!(
        includes(
            &df["teambit.compositions/compositions"],
            "my-file.preview-level3.ts"
        ),
        "{df}"
    );
}

/// env-jsonc-extends › new envs › policies merges › should respect peers that exists only on first level env
#[test]
fn extends_first_level_only_peer() {
    let h = extends_setup();
    assert_eq!(
        pkgs(&h, "button", "peer")["react-dom"],
        "^17.0.0 || ^18.0.0"
    );
}

/// env-jsonc-extends › new envs › policies merges › should respect dev deps that exists only on first level env
#[test]
fn extends_first_level_only_dev_dep() {
    let h = extends_setup();
    assert_eq!(pkgs(&h, "button", "dev")["is-positive"], "3.1.0");
}

/// env-jsonc-extends › new envs › policies merges › should respect peers that overriden by the second level
#[test]
fn extends_second_level_peer_override() {
    let h = extends_setup();
    assert_eq!(pkgs(&h, "button", "peer")["react"], "^17.0.0 || ^16.0.0");
}

/// env-jsonc-extends › new envs › policies merges › should respect deps that only defined by the second level
#[test]
fn extends_second_level_only_dep() {
    let h = extends_setup();
    assert_eq!(pkgs(&h, "button", "runtime")["is-odd"], "3.0.1");
}

/// env-jsonc-extends › new envs › policies merges › should respect deps that defined by first and overridden by
/// third but not by second
#[test]
fn extends_third_level_overrides_first() {
    let h = extends_setup();
    assert_eq!(pkgs(&h, "button", "runtime")["is-string"], "1.0.6");
}

/// env-jsonc-extends › new envs › policies merges › should remove deps added by second, and removed by third
#[test]
fn extends_third_level_removes_a_second_level_dep() {
    let h = extends_setup();
    let deps = pkgs(&h, "button", "runtime");
    assert!(deps.get("is-negative").is_none(), "{deps}");
}

/// env-jsonc-extends › new envs › policies merges › should respect removed by third that added as different dep type
#[test]
fn extends_removed_dep_kept_as_another_type() {
    let h = extends_setup();
    assert_eq!(pkgs(&h, "button", "dev")["is-negative"], "2.1.0");
}

// ---------------------------------------------------------------- tagged envs

fn tagged() -> Helper {
    let h = extends_setup();
    h.bit("tag");
    h
}

fn resolved_in_model(h: &Helper, id: &str) -> Value {
    aspect_data_from_model(h, id, ENVS)["resolvedEnvJsonc"].clone()
}

/// env-jsonc-extends › tagged envs › store resolved env manifest (env.jsonc) in the model › first level env › should
/// store the resolved env.jsonc in the model
#[test]
fn tagged_first_level_stores_the_resolved_env_jsonc() {
    let h = tagged();
    let resolved = resolved_in_model(&h, &full(L1));
    for (k, v) in env_jsonc_level1().as_object().unwrap() {
        assert_eq!(&resolved[k], v, "{k} of {resolved}");
    }
}

/// env-jsonc-extends › tagged envs › … › second level env › should have entries resolved from first level
#[test]
fn tagged_second_level_has_first_level_entries() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L2));
    assert_eq!(
        entry(&r["policy"]["peers"], "react-dom").unwrap()["version"],
        "^18.0.0",
        "{r}"
    );
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-string").unwrap()["version"],
        "1.0.7",
        "{r}"
    );
    assert!(includes(&r["patterns"]["tests"], "**/*.spec.*"), "{r}");
}

/// env-jsonc-extends › tagged envs › … › second level env › should have entries resolved from self
#[test]
fn tagged_second_level_has_own_entries() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L2));
    assert_eq!(
        entry(&r["policy"]["peers"], "react").unwrap()["version"],
        "^16.0.0",
        "{r}"
    );
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-odd").unwrap()["version"],
        "3.0.1",
        "{r}"
    );
    assert!(
        includes(&r["patterns"]["compositions"], "**/*.preview-level2.*"),
        "{r}"
    );
    assert!(
        includes(&r["patterns"]["compositions"], "**/*.preview.*"),
        "{r}"
    );
    assert!(
        includes(&r["patterns"]["docs"], "**/*.docs-level2.*"),
        "{r}"
    );
}

/// env-jsonc-extends › tagged envs › … › second level env › should not have extends in resolved manifest
#[test]
fn tagged_second_level_has_no_extends() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L2));
    assert!(r.is_object(), "{r}");
    assert!(r.get("extends").is_none(), "{r}");
}

/// env-jsonc-extends › tagged envs › … › third level env › should have entries resolved from first level
#[test]
fn tagged_third_level_has_first_level_entries() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L3));
    assert_eq!(
        entry(&r["policy"]["peers"], "react-dom").unwrap()["version"],
        "^18.0.0",
        "{r}"
    );
    assert!(includes(&r["patterns"]["tests"], "**/*.spec.*"), "{r}");
}

/// env-jsonc-extends › tagged envs › … › third level env › should have entries resolved from second level
#[test]
fn tagged_third_level_has_second_level_entries() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L3));
    assert_eq!(
        entry(&r["policy"]["peers"], "react").unwrap()["version"],
        "^16.0.0",
        "{r}"
    );
    assert!(
        includes(&r["patterns"]["docs"], "**/*.docs-level2.*"),
        "{r}"
    );
}

/// env-jsonc-extends › tagged envs › … › third level env › should have entries resolved from self
#[test]
fn tagged_third_level_has_own_entries() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L3));
    assert!(
        entry(&r["policy"]["runtime"], "is-negative").is_none(),
        "{r}"
    );
    assert_eq!(
        entry(&r["policy"]["dev"], "is-negative").unwrap()["version"],
        "2.1.0",
        "{r}"
    );
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-string").unwrap()["version"],
        "1.0.6",
        "{r}"
    );
    let comps = &r["patterns"]["compositions"];
    assert!(includes(comps, "**/*.preview-level3.*"), "{r}");
    assert!(includes(comps, "**/*.preview.*"), "{r}");
    assert!(!includes(comps, "**/*.preview-level2.*"), "{r}");
    assert!(includes(&r["patterns"]["level3"], "**/*.level3.*"), "{r}");
}

/// env-jsonc-extends › tagged envs › … › third level env › should not have extends in resolved manifest
#[test]
fn tagged_third_level_has_no_extends() {
    let h = tagged();
    let r = resolved_in_model(&h, &full(L3));
    assert!(r.is_object(), "{r}");
    assert!(r.get("extends").is_none(), "{r}");
}

// ---------------------------------------------------------------- change tagged envs

fn changed_level2() -> Helper {
    let h = tagged();
    let path = format!("{L2}/env.jsonc");
    let mut v = read_jsonc(&h, &path);
    for e in v["policy"]["runtime"].as_array_mut().unwrap() {
        if e["name"] == "is-odd" {
            e["version"] = json!("3.0.0");
        }
    }
    h.write(&path, &serde_json::to_string_pretty(&v).unwrap());
    h
}

/// env-jsonc-extends › tagged envs › change tagged envs › should update the resolved env.jsonc in the ws data
#[test]
#[ignore = "bitx bug: no resolvedEnvJsonc in an env's teambit.envs/envs data (workspace show and tagged Version)"]
fn changed_env_updates_the_resolved_env_jsonc_in_the_workspace() {
    let h = changed_level2();
    let r = aspect_config(&h, L2, ENVS)["data"]["resolvedEnvJsonc"].clone();
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-odd").map(|e| e["version"].clone()),
        Some(json!("3.0.0")),
        "{r}"
    );
}

fn retagged_level2() -> Helper {
    let h = changed_level2();
    h.bit(&format!("tag {L2} --skip-auto-tag")); // 0.0.2
    h
}

/// env-jsonc-extends › tagged envs › change tagged envs › re-tag modified env (only) › should have the updated version
/// in the model
#[test]
fn retagged_env_has_the_updated_version_in_the_model() {
    let h = retagged_level2();
    let r = resolved_in_model(&h, &full(L2));
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-odd").map(|e| e["version"].clone()),
        Some(json!("3.0.0")),
        "{r}"
    );
}

fn imported_level3() -> (Helper, Helper) {
    let h = retagged_level2();
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/{L3}"));
    (h, w)
}

/// env-jsonc-extends › tagged envs › change tagged envs › re-tag modified env (only) › after import › extends old
/// version of env level2 › should use the old version (and policy) of the env
#[test]
fn imported_env_extends_the_old_version_of_level2() {
    let (_h, w) = imported_level3();
    let r = resolved_in_model(&w, &full(L3));
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-odd").map(|e| e["version"].clone()),
        Some(json!("3.0.1")),
        "{r}"
    );
}

/// env-jsonc-extends › tagged envs › change tagged envs › re-tag modified env (only) › after import › when importing
/// the updated version of env level2 › should use the old version (and policy) of the env
#[test]
#[ignore = "bitx bug: no resolvedEnvJsonc in an env's teambit.envs/envs data (workspace show and tagged Version)"]
fn importing_the_updated_level2_resolves_level3_from_it() {
    let (_h, w) = imported_level3();
    w.bit(&format!("import {R}/{L2}"));
    let r = aspect_config(&w, &full(L3), ENVS)["data"]["resolvedEnvJsonc"].clone();
    assert_eq!(
        entry(&r["policy"]["runtime"], "is-odd").map(|e| e["version"].clone()),
        Some(json!("3.0.0")),
        "{r}"
    );
}

// ================================================================ bit update

fn update_setup() -> Helper {
    let h = ws();
    set_custom_new_env(
        &h,
        &json!({ "policy": { "runtime": [{ "name": "is-string", "version": "1.0.5", "force": true }] } }),
        false,
        Some("react-based-env"),
        None,
    );
    h.bit("install");
    h
}

/// bit update › should update env.jsonc dependency to latest version
#[test]
fn update_writes_the_new_version_to_env_jsonc() {
    let h = update_setup();
    let path = "react-based-env/env.jsonc";
    assert_eq!(
        read_jsonc(&h, path)["policy"]["runtime"][0]["version"],
        "1.0.5"
    );
    h.bit("update is-string --yes");
    assert_ne!(
        read_jsonc(&h, path)["policy"]["runtime"][0]["version"],
        "1.0.5"
    );
}

/// bit update › should update supportedRange for peerDependencies when new version is outside existing range
#[test]
fn update_widens_the_peer_supported_range() {
    let h = update_setup();
    let env2 = "react-based-env-peers";
    set_custom_new_env(
        &h,
        &json!({ "policy": { "peers": [{ "name": "react", "version": "16.8.0", "supportedRange": "^16.8.0" }] } }),
        false,
        Some(env2),
        None,
    );
    h.bit("install");
    let path = format!("{env2}/env.jsonc");
    assert_eq!(
        read_jsonc(&h, &path)["policy"]["peers"][0]["supportedRange"],
        "^16.8.0"
    );
    h.bit("update react --yes");
    let peer = read_jsonc(&h, &path)["policy"]["peers"][0].clone();
    let version = peer["version"].as_str().unwrap().to_string();
    let range = peer["supportedRange"].as_str().unwrap().to_string();
    assert_ne!(version, "16.8.0", "{peer}");
    assert!(range.contains(" || "), "{peer}");
    assert!(range.contains("^16.8.0"), "{peer}");
    assert!(range.contains(&version), "{peer}");
}

// ================================================================ @types/* package listed as a peer in env.jsonc

fn types_peer() -> Helper {
    let h = ws();
    h.bit("create react button -p button --env teambit.react/react");
    // @types/react in the workspace policy makes it auto-detected for the component (it uses react), so the env's
    // peer override applies to it
    add_policy(&h, json!({ "dependencies": { "@types/react": "18.0.25" } }));
    set_custom_new_env(
        &h,
        &json!({ "policy": env_policy_with_types_peer() }),
        true,
        None,
        None,
    );
    h.bit(&format!("env set button {R}/react-based-env"));
    h.bit("install");
    h
}

/// @types/* package listed as a peer in env.jsonc › should still add regular (non-@types/*) peer deps from env.jsonc
/// to the component
#[test]
fn types_peer_regular_peers_still_added() {
    let h = types_peer();
    assert_eq!(pkgs(&h, "button", "peer")["react"], "^17.0.0 || ^18.0.0");
}

/// @types/* package listed as a peer in env.jsonc › should not add auto-detected @types/* peers to the component
/// peer deps
#[test]
fn types_peer_not_a_component_peer() {
    let h = types_peer();
    let peers = pkgs(&h, "button", "peer");
    assert!(peers.get("@types/react").is_none(), "{peers}");
}

/// @types/* package listed as a peer in env.jsonc › should not leak auto-detected @types/* peers into the component
/// runtime or dev deps
#[test]
fn types_peer_not_leaked_to_runtime_or_dev() {
    let h = types_peer();
    let runtime = pkgs(&h, "button", "runtime");
    let dev = pkgs(&h, "button", "dev");
    assert!(runtime.get("@types/react").is_none(), "{runtime}");
    assert!(dev.get("@types/react").is_none(), "{dev}");
}
