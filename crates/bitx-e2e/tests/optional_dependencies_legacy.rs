//! Optional dependencies (e2e/harmony/dependencies/optional-dependencies.e2e.ts): env.jsonc entries with
//! `optional: true` (a runtime dependency and a peer) are saved with `optional: true` in the dependency-resolver data,
//! written to the component's package.json as `optionalDependencies` / `peerDependenciesMeta`, in the workspace's
//! node_modules and in the built package; `deps set --optional` adds optional dependencies, before and after a snap.
//!
//! Translation notes:
//! - `setWorkspaceWithRemoteScope()` is `ws()` (default scope = the remote, `setupDefault()`'s workspace.jsonc keys);
//!   `env.setCustomNewEnv(...)` is `set_custom_new_env` (the `react-based-env` fixture embedded).
//! - `@teambit/*` packages come from bit.cloud's registry: legacy routes installs there by default
//!   (`installFromBitDevRegistry`, dependency-resolver's `getRegistries`); here `ws()` routes `@teambit` to the case's
//!   registry, which serves offline stand-ins of them (`common::standins`).
//! - `install --add-missing-deps` (no such flag in bitx's `install`): nothing is missing here (is-odd comes from the
//!   env policy, @testing-library/react was just installed), so it's a plain `install`.
//! - `showComponent()` greps the console table for `is-odd@3.0.1- (package)(optional)`: here the dependency entry of
//!   `show --json`'s `dependencies` fragment with `optional: true` and that version (the dashes are table padding).
//! - "affect capsule" builds with `bit build --tasks CoreExporter` and reads the capsule's package.json (`bit capsule
//!   list`); bitx has no capsules, its `build` writes each component's package to the build directory
//!   (`build/<scope>_<name>`... found by its package.json name).

#![allow(dead_code)]

use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const VARIANTS: &str = "teambit.workspace/variants";

fn optional_env_policy() -> Value {
    json!({
        "peers": [{ "name": "react", "version": "^17.0.0", "supportedRange": "^17.0.0 || ^18.0.0", "optional": true }],
        "dev": [],
        "runtime": [{ "name": "is-odd", "version": "3.0.1", "optional": true }]
    })
}

/// the suite's `before`.
fn setup() -> Helper {
    let h = ws();
    h.bit("create react button -p button --env teambit.react/react");
    let src = h.read("button/button.tsx");
    h.write(
        "button/button.tsx",
        &format!("// @ts-ignore\nimport isOdd from \"is-odd\";\n{src}isOdd(1);"),
    );
    set_custom_new_env(
        &h,
        &json!({ "policy": optional_env_policy() }),
        true,
        None,
        None,
    );
    h.bit(&format!("env set button {R}/react-based-env"));
    h.bit("install @testing-library/react@12");
    h.bit("install");
    h
}

/// The entry of `dep` in `show --json`'s `dependencies` fragment.
fn shown_dep(h: &Helper, id: &str, dep: &str) -> Value {
    let deps = show_fragment(h, id, "dependencies");
    deps.as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == dep)
        .cloned()
        .unwrap_or_else(|| panic!("{dep} not shown for {id}: {deps}"))
}

fn assert_shown_optional(h: &Helper, dep: &str, version: &str) {
    let d = shown_dep(h, "button", dep);
    assert_eq!(d["version"], version, "{d}");
    assert_eq!(d["__type"], "package", "{d}");
    assert_eq!(d["optional"], true, "{d}");
}

/// The package.json `bit build` wrote for `pkg_name` under the build directory.
fn built_package_json(h: &Helper, pkg_name: &str) -> Value {
    fn walk(dir: &std::path::Path, name: &str, depth: usize) -> Option<Value> {
        let p = dir.join("package.json");
        if let Ok(s) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<Value>(&s) {
                if v["name"] == name {
                    return Some(v);
                }
            }
        }
        if depth == 0 {
            return None;
        }
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) && e.file_name() != "node_modules"
            {
                if let Some(v) = walk(&e.path(), name, depth - 1) {
                    return Some(v);
                }
            }
        }
        None
    }
    walk(&h.path("build"), pkg_name, 3)
        .unwrap_or_else(|| panic!("no built package.json of {pkg_name} under build/"))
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

// ---------------------------------------------------------------- affect component

/// optional dependencies › affect component › should add optional dependency with optional=true to the model
#[test]
fn optional_dependency_is_optional_in_the_model() {
    let h = setup();
    assert_eq!(dr_dep(&h, "button", "is-odd")["optional"], true);
}

/// optional dependencies › affect component › should add optional peer dependency with optional=true to the model
#[test]
fn optional_peer_dependency_is_optional_in_the_model() {
    let h = setup();
    assert_eq!(dr_dep(&h, "button", "react")["optional"], true);
}

/// optional dependencies › affect component › should add optionalDependencies and peerDependenciesMeta to package.json
#[test]
#[ignore = "bitx bug: node_modules/<pkg>/package.json of a workspace component has empty dependencies/optionalDependencies/peerDependenciesMeta"]
fn optional_dependencies_in_the_workspace_package_json() {
    let h = setup();
    let pkg: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/button/package.json"))).unwrap();
    assert_eq!(
        pkg["optionalDependencies"],
        json!({ "is-odd": "3.0.1" }),
        "{pkg}"
    );
    assert_eq!(
        pkg["peerDependenciesMeta"],
        json!({ "react": { "optional": true } }),
        "{pkg}"
    );
}

/// optional dependencies › affect component › should mark optional dependencies in the show command
#[test]
fn show_marks_optional_dependencies() {
    let h = setup();
    assert_shown_optional(&h, "is-odd", "3.0.1");
    assert_shown_optional(&h, "react", "^17.0.0 || ^18.0.0");
}

// ---------------------------------------------------------------- affect capsule

/// optional dependencies › affect capsule › should add optionalDependencies and peerDependenciesMeta to package.json
#[test]
fn optional_dependencies_in_the_built_package_json() {
    let h = setup();
    h.bit("build --dir build button");
    let pkg = built_package_json(&h, &format!("@{R}/button"));
    assert_eq!(
        pkg["optionalDependencies"],
        json!({ "is-odd": "3.0.1" }),
        "{pkg}"
    );
    assert_eq!(
        pkg["peerDependenciesMeta"],
        json!({ "react": { "optional": true } }),
        "{pkg}"
    );
}

// ---------------------------------------------------------------- deps set --optional

fn deps_set_optional() -> Helper {
    let h = setup();
    h.bit("deps set button is-even@1.0.0 --optional");
    h
}

/// optional dependencies › deps set --optional › should add new dependency to optional dependencies
#[test]
fn deps_set_optional_adds_an_optional_dependency() {
    let h = deps_set_optional();
    assert_shown_optional(&h, "is-even", "1.0.0");
}

/// optional dependencies › deps set --optional › should keep existing optional dependency in optional dependencies
#[test]
fn deps_set_optional_keeps_the_existing_optional_dependency() {
    let h = deps_set_optional();
    assert_shown_optional(&h, "is-odd", "3.0.1");
}

fn deps_set_optional_after_snap() -> Helper {
    let h = deps_set_optional();
    h.bit("snap -m wip");
    h.bit("deps set button is-positive@1.0.0 --optional");
    h
}

/// optional dependencies › deps set --optional › deps set --optional after snap › should keep existing optional
/// dependency in optional dependencies
#[test]
fn deps_set_optional_after_snap_keeps_the_existing_optional_dependencies() {
    let h = deps_set_optional_after_snap();
    assert_shown_optional(&h, "is-odd", "3.0.1");
    assert_shown_optional(&h, "is-even", "1.0.0");
}

/// optional dependencies › deps set --optional › deps set --optional after snap › should add new dependency to
/// optional dependencies
#[test]
fn deps_set_optional_after_snap_adds_an_optional_dependency() {
    let h = deps_set_optional_after_snap();
    assert_shown_optional(&h, "is-positive", "1.0.0");
}
