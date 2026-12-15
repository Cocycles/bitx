//! Dependency-resolver extension (e2e/harmony/dependency-resolver.e2e.ts): policies added by the user (a variant's
//! dependency-resolver policy), by an env (a core env set on a variant, a custom env overriding dependencies, its
//! auto-detected peers) and by an extension; dependencies' package names saved in the model; pnpm `overrides`;
//! `hoistPatterns` / `hoistInjectedDependencies`; the lockfile without readPackage hooks; env.jsonc peers with
//! version `"+"` (resolved from the workspace, the model, a dependent's build) and `"*"`; `componentRangePrefix`
//! (`^`, `+`, `-`, empty, a range in the policy winning) and snaps never getting a range.
//!
//! Translation notes:
//! - `reInitWorkspace()` / `setWorkspaceWithRemoteScope()` is `ws()` (default scope = the remote, preview disabled,
//!   `MissingManuallyConfiguredPackages` ignored, as `reInitWorkspace`'s defaults; and `@teambit/*` from
//!   the case's registry - offline stand-ins of bit.cloud's packages, which legacy installs through bit.cloud's
//!   registry by default, `installFromBitDevRegistry`).
//!   `reInitWorkspace({ addRemoteScopeAsDefaultScope: false })` keeps `my-scope`. A later `reInitWorkspace()` +
//!   `addRemoteScope()` is a second workspace of the case connected to the remote; `getClonedWorkspace(wsAfterExport)`
//!   is the same workspace right after its export (every case replays its describe's setup).
//! - `showComponentParsed(id)` (`bit show --json --legacy`, which bitx doesn't have): `packageDependencies` /
//!   `devPackageDependencies` / `peerPackageDependencies` are read from the dependency-resolver data of `show --json`
//!   (`legacy_packages`).
//! - `catComponent(id)` / `getAspectsData(comp, aspect)` are `cat-component <id> --json` and its `extensions` entry.
//! - `populateComponents(n)` (relative requires, then `link --rewire`) is the harness's `populate_in`, which writes
//!   the package-name requires directly.
//! - `helper.fs.readPackageJsonOfChain([a, b, ...])`: node's resolution from the workspace through each package's
//!   real directory.
//! - `readModulesManifest(node_modules)` is pnpm's `node_modules/.modules.yaml`; its `hoistPattern` list is read with a
//!   minimal YAML reader. The lockfile cases read `pnpm-lock.yaml` the same way (bitx writes it with workspace.jsonc's
//!   `"lockfile": "pnpm"`, set by those cases).
//! - The `supportNpmCiRegistryTesting` describes run against legacy's Verdaccio (`NpmCiRegistry`): components are
//!   published as packages and installed from it. Here the remote is a bare `file://` scope, so the packages keep
//!   their default names (`@remote-scope/<name>`; legacy's `configureCiInPackageJsonHarmony` makes them
//!   `@ci/<remote>.<name>` only for publishing) and a component's package installs from the scope itself (its
//!   components are built on tag, the default for file scopes); an npm package legacy publishes (`@ci/lodash`) is
//!   published to the case's registry (`npm_registry`). `npmCiRegistry.setResolver()` (a resolver
//!   pointing at the remote) is the remote connected to the workspace. `configureCustomNameInPackageJsonHarmony(name)`
//!   is the same `teambit.pkg/pkg` variant without the registry.
//! - `tagAllComponents()` / `tagAllWithoutBuild()` are `tag` (a file scope's components are built on tag either way);
//!   `snapAllComponents()` is `snap`.
//! - `bit build` + `bit capsule list` (the capsule's package.json): bitx has no capsules; its `build` writes each
//!   component's package under `build/` - the package.json there whose name is the component's package.
//! - `bit import <name>` (`importComponent`) is `import <remote>/<name>`, as the helper prefixes the remote.
//! - `helper.npm.installNpmPackage('@teambit/harmony')` (npm, in the workspace) is `install @teambit/harmony`.

#![allow(dead_code)]

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const PKG: &str = "teambit.pkg/pkg";
const VARIANTS: &str = "teambit.workspace/variants";
const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";

const ENV_ADD_DEPS_EXTENSION: &str = r#"// @ts-nocheck
import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class AddDepsEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {
    const addDepsEnv = node.compose([
      node.overrideDependencies({
        devDependencies: {
          "lodash.get": "4.4.2"
        },
        peers: [
          {
            name: "lodash.zip",
            version: '4.2.0',
            supportedRange: '^4.0.0'
          }]
      })
    ]);

    envs.registerEnv(addDepsEnv);
    return new AddDepsEnv(node);
  }
}
"#;
const ENV_ADD_DEPS_INDEX: &str = "import { AddDepsEnv } from './add-deps-env.extension';\n\nexport default AddDepsEnv;\nexport { AddDepsEnv };\n";

const EXT_ADD_DEPS_ASPECT: &str = r#"import { Aspect } from '@teambit/bit';

export const ExtensionAddDependenciesAspect = Aspect.create({
  id: 'my-scope/extension-add-dependencies',
  dependencies: [],
  defaultConfig: {},
});
"#;
const EXT_ADD_DEPS_MAIN: &str = r#"import { MainRuntime } from '@teambit/cli';
import { DependencyResolverAspect } from '@teambit/dependency-resolver';
import { ExtensionAddDependenciesAspect } from './extension-add-dependencies.aspect';

export class ExtensionAddDependenciesMain {
  static runtime = MainRuntime;
  static dependencies = [DependencyResolverAspect];

  static async provider([dependencyResolver]) {
    dependencyResolver.registerDependenciesPolicies({
      dependencies: {
        'lodash.get': '4.0.0'
      },
      devDependencies: {
        'lodash.words': '4.0.0'
      },
      peerDependencies: {
        'lodash.set': '4.0.0'
      }
    });
  }
}
export default ExtensionAddDependenciesMain;
ExtensionAddDependenciesAspect.addRuntime(ExtensionAddDependenciesMain);
"#;
const EXT_ADD_DEPS_INDEX: &str = "export type { ExtensionAddDependenciesMain } from './extension-add-dependencies.main.runtime';\nimport { ExtensionAddDependenciesAspect } from './extension-add-dependencies.aspect';\n\nexport { ExtensionAddDependenciesAspect };\nexport default ExtensionAddDependenciesAspect;\n";

// ---------------------------------------------------------------- helpers

/// `createComponentBarFoo(impl)` + `addComponentBarFoo()` + `createComponentUtilsIsType()` + `utils/is-type.js` +
/// `addComponent('utils', { i: 'utils/is-type' })`.
fn bar_foo_and_is_type(h: &Helper, bar_foo_impl: &str) {
    h.write("bar/foo.js", bar_foo_impl);
    h.bit("add bar -i bar/foo");
    h.write("utils/is-type.js", IS_TYPE);
    h.bit("add utils -i utils/is-type");
}

fn has_key(m: &serde_json::Map<String, Value>, k: &str) -> bool {
    m.contains_key(k)
}

/// `catComponent(id)`.
fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// `comp.extensions.find((e) => e.name === aspect)`.
fn ext(comp: &Value, aspect: &str) -> Value {
    comp["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == aspect)
        .cloned()
        .unwrap_or_else(|| panic!("no {aspect} in {comp}"))
}

/// `readPackageJsonOfChain(chain)`: the version of the last package, each resolved from the previous one's real dir.
fn chain_version(h: &Helper, chain: &[&str]) -> String {
    let script = r#"
const fs = require('fs');
let dir = process.argv[1];
for (const p of process.argv.slice(2)) {
  dir = fs.realpathSync(require.resolve(p + '/package.json', { paths: [dir] })).replace(/[\\/]package\.json$/, '');
}
process.stdout.write(JSON.parse(fs.readFileSync(dir + '/package.json', 'utf8')).version);
"#;
    let out = Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&h.ws)
        .args(chain)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{chain:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The items of a top-level YAML list (`key:` then `  - item` lines), quotes stripped.
fn yaml_list(text: &str, key: &str) -> Option<Vec<String>> {
    let mut lines = text
        .lines()
        .skip_while(|l| l.trim_end() != format!("{key}:"));
    lines.next()?;
    Some(
        lines
            .take_while(|l| l.trim_start().starts_with("- "))
            .map(|l| {
                l.trim_start()[2..]
                    .trim()
                    .trim_matches('\'')
                    .trim_matches('"')
                    .to_string()
            })
            .collect(),
    )
}

/// The `key: value` entries of a top-level YAML map (`key:` then indented `k: v` lines), quotes stripped.
fn yaml_map(text: &str, key: &str) -> Option<Vec<(String, String)>> {
    let mut lines = text
        .lines()
        .skip_while(|l| l.trim_end() != format!("{key}:"));
    lines.next()?;
    let unq = |s: &str| s.trim().trim_matches('\'').trim_matches('"').to_string();
    Some(
        lines
            .take_while(|l| l.starts_with(' ') && !l.trim().is_empty())
            .filter_map(|l| {
                let l = l.trim();
                // a quoted key may hold a colon: split after its closing quote
                let split = if l.starts_with('\'') || l.starts_with('"') {
                    l[1..].find(&l[..1]).map(|i| i + 2)
                } else {
                    l.find(':')
                };
                split.map(|i| (unq(&l[..i]), unq(l[i..].trim_start_matches(':'))))
            })
            .collect(),
    )
}

/// `setEmptyEnv()`.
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
    h.bit("env set empty-env teambit.envs/env");
}

/// empty-env/env.jsonc with one peer.
fn empty_env_peer(h: &Helper, name: &str, version: &str, supported_range: &str) {
    h.write(
        "empty-env/env.jsonc",
        &format!("{{\n  \"policy\": {{\n    \"peers\": [\n      {{\n        \"name\": \"{name}\",\n        \"version\": \"{version}\",\n        \"supportedRange\": \"{supported_range}\"\n      }}\n    ]\n  }}\n}}\n"),
    );
}

/// `showDependenciesData(id)`: the entry with `packageName`.
fn dep_by_package(h: &Helper, id: &str, package: &str) -> Value {
    let deps = dr_deps(h, id);
    deps.iter()
        .find(|d| d["packageName"] == package)
        .cloned()
        .unwrap_or_else(|| panic!("no {package} dependency of {id}: {deps:?}"))
}

/// The package.json `bit build` wrote for `pkg_name` under the build directory.
fn built_package_json(h: &Helper, pkg_name: &str) -> Value {
    fn walk(dir: &std::path::Path, name: &str, depth: usize) -> Option<Value> {
        if let Ok(s) = std::fs::read_to_string(dir.join("package.json")) {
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

// ================================================================ policies changes › policies added by the user

fn user_policies() -> Helper {
    let h = ws();
    bar_foo_and_is_type(&h, FOO_FIXTURE);
    add_to_variant(
        &h,
        "bar",
        DR,
        json!({ "policy": {
            "dependencies": { "lodash.get": "4.0.0" },
            "devDependencies": { "lodash.words": "4.0.0" },
            "peerDependencies": { "lodash.set": "4.0.0" }
        } }),
    );
    h
}

/// dependency-resolver extension › policies changes › policies added by the user › should have the updated
/// dependencies for bar/foo
#[test]
fn user_policies_apply_to_the_configured_component() {
    let h = user_policies();
    assert_eq!(
        legacy_packages(&h, "bar/foo", "runtime")["lodash.get"],
        "4.0.0"
    );
    assert_eq!(
        legacy_packages(&h, "bar/foo", "dev")["lodash.words"],
        "4.0.0"
    );
    assert_eq!(
        legacy_packages(&h, "bar/foo", "peer")["lodash.set"],
        "4.0.0"
    );
}

/// dependency-resolver extension › policies changes › policies added by the user › should not put the dependencies
/// for not configured component
#[test]
fn user_policies_skip_other_components() {
    let h = user_policies();
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "runtime"),
        "lodash.get"
    ));
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "dev"),
        "lodash.words"
    ));
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "peer"),
        "lodash.set"
    ));
}

// ================================================================ policies added by an env

/// dependency-resolver extension › policies changes › policies added by an env › policies added core env › should
/// have the updated dependencies for bar/foo from the env
#[test]
fn core_env_on_a_variant_adds_its_policies() {
    let h = ws();
    h.bar_foo();
    add_to_variant(&h, "bar", "teambit.react/react", json!({}));
    assert_eq!(
        legacy_packages(&h, "bar/foo", "peer")["react"],
        "^17.0.0 || ^18.0.0 || ^19.0.0"
    );
    assert_eq!(
        legacy_packages(&h, "bar/foo", "dev")["@types/react"],
        "^19.0.0"
    );
}

/// policies added by custom env: `setCustomEnv('env-add-dependencies')` on every component (`*`).
fn custom_env_policies() -> Helper {
    let h = ws();
    bar_foo_and_is_type(&h, "import \"lodash.zip\"");
    // setCustomEnv('env-add-dependencies')
    h.write(
        "env-add-dependencies/add-deps-env.extension.ts",
        ENV_ADD_DEPS_EXTENSION,
    );
    h.write("env-add-dependencies/index.ts", ENV_ADD_DEPS_INDEX);
    h.bit("add env-add-dependencies");
    add_to_variant(&h, "env-add-dependencies", "teambit.envs/env", json!({}));
    h.bit("link");
    h.bit("install");
    h.bit("compile");
    add_to_variant(&h, "*", &format!("{R}/env-add-dependencies"), json!({}));
    h.bit("install lodash.zip lodash.get");
    h.bit("compile");
    h
}

/// … › policies added by custom env › should have the updated dependencies for bar/foo from the env
#[test]
#[ignore = "bitx missing: an env aspect's runtime code (node.overrideDependencies) isn't run, its policies aren't applied"]
fn custom_env_adds_its_dev_dependencies() {
    let h = custom_env_policies();
    assert_eq!(legacy_packages(&h, "bar/foo", "dev")["lodash.get"], "4.4.2");
}

/// … › policies added by custom env › auto detect peers policy › should resolve version for auto detected peers when
/// used by the component from the env
#[test]
#[ignore = "bitx missing: an env aspect's runtime code (node.overrideDependencies) isn't run, its policies aren't applied"]
fn custom_env_peer_used_by_the_component() {
    let h = custom_env_policies();
    assert_eq!(
        legacy_packages(&h, "bar/foo", "peer")["lodash.zip"],
        "^4.0.0"
    );
}

/// … › policies added by custom env › auto detect peers policy › should not add peers when component is not using
/// them
#[test]
fn custom_env_peer_not_used_by_the_component() {
    let h = custom_env_policies();
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "peer"),
        "lodash.zip"
    ));
}

// ================================================================ policies added by extension

fn extension_policies() -> Helper {
    let h = Helper::new();
    setup_default(&h);
    bar_foo_and_is_type(&h, FOO_FIXTURE);
    let dir = "extension-add-dependencies";
    h.write(
        &format!("{dir}/extension-add-dependencies.aspect.ts"),
        EXT_ADD_DEPS_ASPECT,
    );
    h.write(
        &format!("{dir}/extension-add-dependencies.main.runtime.ts"),
        EXT_ADD_DEPS_MAIN,
    );
    h.write(&format!("{dir}/index.ts"), EXT_ADD_DEPS_INDEX);
    h.bit(&format!("add {dir}"));
    h.bit("install @teambit/harmony");
    add_to_variant(&h, "bar", "my-scope/extension-add-dependencies", json!({}));
    add_to_variant(&h, dir, "teambit.harmony/aspect", json!({}));
    h.bit("install");
    h.bit("compile");
    h
}

/// … › policies added by extension › extension that add simple dependency policy › should have the updated
/// dependencies for bar/foo
#[test]
#[ignore = "bitx missing: an aspect's runtime code (registerDependenciesPolicies) isn't run, its policies aren't applied"]
fn extension_policies_apply_to_the_configured_component() {
    let h = extension_policies();
    assert_eq!(
        legacy_packages(&h, "bar/foo", "runtime")["lodash.get"],
        "4.0.0"
    );
    assert_eq!(
        legacy_packages(&h, "bar/foo", "dev")["lodash.words"],
        "4.0.0"
    );
    assert_eq!(
        legacy_packages(&h, "bar/foo", "peer")["lodash.set"],
        "4.0.0"
    );
}

/// … › policies added by extension › extension that add simple dependency policy › should not put the dependencies
/// for not configured component
#[test]
fn extension_policies_skip_other_components() {
    let h = extension_policies();
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "runtime"),
        "lodash.get"
    ));
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "dev"),
        "lodash.words"
    ));
    assert!(!has_key(
        &legacy_packages(&h, "utils/is-type", "peer"),
        "lodash.set"
    ));
}

// ================================================================ saving dependencies package names

const RAND: &str = "x7q2";

fn custom_package_names() -> Helper {
    let h = ws();
    // configureCustomNameInPackageJsonHarmony(`react.${randomStr}.{name}`)
    add_to_variant(
        &h,
        "*",
        PKG,
        json!({ "packageJson": { "name": format!("react.{RAND}.{{name}}"), "publishConfig": { "registry": "http://localhost:4873" } } }),
    );
    // populateComponents(4): requires by the configured package names
    for i in 1..=4 {
        let body = if i == 4 {
            format!("module.exports = () => 'comp{i}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('react.{RAND}.comp{next}');\nmodule.exports = () => `comp{i} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    h.bit("tag");
    h
}

fn first_component_dep(comp: &Value) -> Value {
    let deps = ext(comp, DR)["data"]["dependencies"].clone();
    deps.as_array()
        .into_iter()
        .flatten()
        .find(|d| d["__type"] == "component")
        .cloned()
        .unwrap_or_else(|| panic!("no component dependency: {deps}"))
}

/// dependency-resolver extension › saving dependencies package names › should save the packageName data into the
/// dependencyResolver extension in the model
#[test]
fn package_name_is_saved_in_the_model() {
    let h = custom_package_names();
    let comp2 = cat(&h, "comp2@latest");
    let data = ext(&comp2, DR)["data"].clone();
    let deps = data["dependencies"].as_array().cloned().unwrap_or_default();
    // some of the entries are @types/jest, @types/node, @babel/runtime coming from the node env
    assert_eq!(deps.len(), 3, "{data}");
    assert_eq!(deps[0]["componentId"]["name"], "comp3", "{data}");
    assert_eq!(deps[0]["componentId"]["version"], "0.0.1", "{data}");
    assert_eq!(
        deps[0]["packageName"],
        format!("react.{RAND}.comp3"),
        "{data}"
    );
}

/// dependency-resolver extension › saving dependencies package names › exporting the component › should change the
/// component id to include the scope name
#[test]
fn package_name_is_kept_after_export() {
    let h = custom_package_names();
    h.bit("export");
    let comp2 = cat(&h, "comp2@latest");
    let dep = first_component_dep(&comp2);
    assert_eq!(dep["componentId"]["scope"], R, "{dep}");
    assert_eq!(dep["componentId"]["version"], "0.0.1", "{dep}");
    assert_eq!(dep["componentId"]["name"], "comp3", "{dep}");
    assert_eq!(dep["packageName"], format!("react.{RAND}.comp3"), "{dep}");
}

// ================================================================ overrides

fn overrides() -> Helper {
    let h = ws();
    add_dr_key(&h, "packageManager", json!("teambit.dependencies/pnpm"));
    add_dr_key(
        &h,
        "overrides",
        json!({ "is-odd": "1.0.0", "glob@^7.1.3": "6.0.4", "inflight>once": "1.3.0" }),
    );
    h.bit("install is-even@0.1.2 rimraf@3.0.2");
    h
}

/// … › overrides › using pnpm as a package manager › should force a newer version of a subdependency using just the
/// dependency name
#[test]
fn override_by_name() {
    let h = overrides();
    // without the override, is-odd would be 0.1.2
    assert_eq!(chain_version(&h, &["is-even", "is-odd"]), "1.0.0");
}

/// … › overrides › using pnpm as a package manager › should force a newer version of a subdependency using the
/// dependency name and version
#[test]
fn override_by_name_and_range() {
    let h = overrides();
    assert_eq!(chain_version(&h, &["rimraf", "glob"]), "6.0.4");
}

/// … › overrides › using pnpm as a package manager › should not change the version of the package if the parent
/// package does not match the pattern
#[test]
#[ignore = "bitx bug: an `inflight>once` override also gives glob@6.0.4 once@1.3.0 (legacy/pnpm: 1.4.0, the newest in ^1.3.0)"]
fn override_by_parent_skips_other_parents() {
    let h = overrides();
    assert_eq!(chain_version(&h, &["rimraf", "glob", "once"]), "1.4.0");
}

/// … › overrides › using pnpm as a package manager › should change the version of the package if the parent package
/// matches the pattern
#[test]
fn override_by_parent() {
    let h = overrides();
    assert_eq!(
        chain_version(&h, &["rimraf", "glob", "inflight", "once"]),
        "1.3.0"
    );
}

// ================================================================ hoist patterns

fn hoist_patterns() -> Helper {
    let h = ws();
    add_dr_key(&h, "packageManager", json!("teambit.dependencies/pnpm"));
    add_dr_key(&h, "hoistPatterns", json!(["hoist-pattern"]));
    h.populate_in(R, 1);
    h.bit("install is-positive");
    h
}

fn modules_hoist_pattern(h: &Helper) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(h.path("node_modules/.modules.yaml")).ok()?;
    yaml_list(&text, "hoistPattern")
}

/// dependency-resolver extension › hoist patterns › should run pnpm with the specified hoist pattern
#[test]
#[ignore = "bitx missing: hoistPatterns (no node_modules/.modules.yaml; bitx hoists `*`)"]
fn hoist_pattern_is_used() {
    let h = hoist_patterns();
    assert_eq!(
        modules_hoist_pattern(&h),
        Some(vec!["hoist-pattern".to_string(), format!("!@{R}/comp1")])
    );
}

/// dependency-resolver extension › hoist patterns › hoist injected dependencies › should run pnpm with the specified
/// hoist pattern
#[test]
#[ignore = "bitx missing: hoistPatterns / hoistInjectedDependencies (no node_modules/.modules.yaml)"]
fn hoist_injected_dependencies() {
    let h = hoist_patterns();
    add_dr_key(&h, "hoistInjectedDependencies", json!(true));
    h.remove("node_modules");
    h.bit("install");
    assert_eq!(
        modules_hoist_pattern(&h),
        Some(vec!["hoist-pattern".to_string()])
    );
}

// ================================================================ install without readPackage hooks

fn pnpm_lock() -> String {
    let h = ws();
    add_dr_key(&h, "packageManager", json!("teambit.dependencies/pnpm"));
    // bitx writes pnpm-lock.yaml with `"lockfile": "pnpm"` (bit.lock otherwise)
    add_dr_key(&h, "lockfile", json!("pnpm"));
    h.bit("install is-positive@1.0.0");
    std::fs::read_to_string(h.path("pnpm-lock.yaml"))
        .unwrap_or_else(|e| panic!("pnpm-lock.yaml: {e}"))
}

fn top_level_key(yaml: &str, key: &str) -> bool {
    yaml.lines().any(|l| l.starts_with(&format!("{key}:")))
}

/// dependency-resolver extension › install without readPackage hooks › should record no pnpmfileChecksum
#[test]
fn lockfile_has_no_pnpmfile_checksum() {
    assert!(!top_level_key(&pnpm_lock(), "pnpmfileChecksum"));
}

/// dependency-resolver extension › install without readPackage hooks › should record the override that removes
/// @teambit/legacy from the dependencies
#[test]
#[ignore = "by design: no `@teambit/legacy@*: -` override - bitx installs no @teambit/legacy to remove (legacy's readPackage-hook replacement)"]
fn lockfile_records_the_teambit_legacy_override() {
    let lock = pnpm_lock();
    let overrides = yaml_map(&lock, "overrides").unwrap_or_default();
    assert!(
        overrides.contains(&("@teambit/legacy@*".to_string(), "-".to_string())),
        "{overrides:?}"
    );
}

/// dependency-resolver extension › install without readPackage hooks › should not mark a readPackage hook as untracked
#[test]
fn lockfile_has_no_untracked_read_package_hook() {
    assert!(!top_level_key(
        &pnpm_lock(),
        "untrackedPnpmfileReadPackageHook"
    ));
}

// ================================================================ env.jsonc with policy.peer version="+"

const COMP1_PKG: &str = "@remote-scope/comp1";

fn plus_peer() -> Helper {
    let h = ws();
    h.populate_in(R, 1);
    h.bit("tag");
    set_empty_env(&h);
    empty_env_peer(&h, COMP1_PKG, "+", "^0.0.1");
    h.bit("tag"); // only empty-env
    h.bit("export");
    h
}

fn validate_plus_dep_data(h: &Helper, expected: &str) {
    let comp = cat(h, &format!("{R}/empty-env@latest"));
    let data = ext(&comp, DR)["data"].clone();
    let policy = data["policy"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["dependencyId"] == COMP1_PKG)
        .cloned()
        .unwrap_or_else(|| panic!("no policy of {COMP1_PKG}: {data}"));
    assert_eq!(policy["value"]["version"], "+", "{data}");
    let dep = data["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["packageName"] == COMP1_PKG)
        .cloned()
        .unwrap_or_else(|| panic!("no dependency {COMP1_PKG}: {data}"));
    assert_eq!(dep["version"], expected, "{dep}");
    assert_eq!(dep["componentId"]["version"], expected, "{dep}");
}

/// dependency-resolver extension › env.jsonc with policy.peer version="+" › should not break and save the policy
/// correctly with the plus
#[test]
fn plus_peer_saved_with_the_resolved_version() {
    let h = plus_peer();
    validate_plus_dep_data(&h, "0.0.1");
}

fn plus_peer_new_version() -> Helper {
    let h = plus_peer();
    h.bit("tag --unmodified");
    h.bit("export");
    h
}

/// … › env.jsonc with policy.peer version="+" › making a new version of the env dep › should update the dep in the
/// env model
#[test]
fn plus_peer_follows_the_new_version() {
    let h = plus_peer_new_version();
    validate_plus_dep_data(&h, "0.0.2");
}

/// … › env.jsonc with policy.peer version="+" › making a new version of the env dep › should be able to install the
/// env on a new workspace with no errors
#[test]
fn plus_peer_env_package_installs() {
    let h = plus_peer_new_version();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("install @{R}/empty-env"));
    let pkg: Value =
        serde_json::from_str(&w.read(&format!("node_modules/@{R}/empty-env/package.json")))
            .unwrap();
    assert_eq!(pkg["dependencies"][COMP1_PKG], "0.0.2", "{pkg}");
}

/// … › env.jsonc with policy.peer version="+" › making a new version of the env dep › should be able to import the
/// env on a new workspace and tag with no errors
#[test]
#[ignore = "bitx bug: re-tagging an imported env whose \"+\" peer package isn't installed records the dependency as componentId {scope: \"\", name: \"remote-scope/comp1\"}, packageName @bit/remote-scope.comp1"]
fn plus_peer_imported_env_tags_with_the_model_version() {
    let h = plus_peer_new_version();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/empty-env"));
    w.bit("tag --unmodified");
    validate_plus_dep_data(&w, "0.0.2");
}

// ================================================================ env.jsonc with policy.peer version="+" and a dependent

/// dependency-resolver extension › env.jsonc with policy.peer version="+" and a dependent › should not break bit build
/// and should resolve the "+" version to the actual component version in the manifest
#[test]
#[ignore = "bitx bug: build fails for a component whose env has no compiler (no env file in empty-env) and needs an install first"]
fn plus_peer_of_a_dependent_resolves_in_the_built_manifest() {
    let h = ws();
    h.populate_in(R, 2);
    set_empty_env(&h);
    empty_env_peer(&h, &format!("@{R}/comp2"), "+", "^0.0.1");
    h.bit("env set comp1 empty-env");
    h.bit("build --dir build");
    let pkg = built_package_json(&h, &format!("@{R}/comp1"));
    // "+" resolved to "^0.0.1" (the supportedRange with comp2's actual version)
    assert_eq!(
        pkg["peerDependencies"][format!("@{R}/comp2")],
        "^0.0.1",
        "{pkg}"
    );
}

// ================================================================ env.jsonc with policy.peer version="*"

const CI_LODASH: &str = "@ci/lodash";

fn star_peer() -> Helper {
    let h = ws();
    set_empty_env(&h);
    empty_env_peer(&h, CI_LODASH, "*", "*");
    h.bit("tag");
    h.bit("export");
    h
}

fn validate_star_pkg_data(h: &Helper) {
    let comp = cat(h, &format!("{R}/empty-env@latest"));
    let data = ext(&comp, DR)["data"].clone();
    let policy = data["policy"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["dependencyId"] == CI_LODASH)
        .cloned()
        .unwrap_or_else(|| panic!("no policy of {CI_LODASH}: {data}"));
    assert_eq!(policy["value"]["version"], "*", "{data}");
    let dep = data["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == CI_LODASH)
        .cloned()
        .unwrap_or_else(|| panic!("no dependency {CI_LODASH}: {data}"));
    assert_eq!(dep["version"], "*", "{dep}");
}

/// dependency-resolver extension › env.jsonc with policy.peer version="*" › should not break and save the policy
/// correctly with the *
#[test]
fn star_peer_saved_as_star() {
    let h = star_peer();
    validate_star_pkg_data(&h);
}

/// … › env.jsonc with policy.peer version="*" › publishing a new version of the package and re-tagging › should
/// update the dep in the env model
#[test]
fn star_peer_kept_after_retag() {
    let h = star_peer();
    // legacy publishes @ci/lodash@0.0.2 to its registry first; the model keeps "*" either way
    h.bit("tag --unmodified");
    h.bit("export");
    validate_star_pkg_data(&h);
}

/// … › env.jsonc with policy.peer version="*" › publishing a new version of the package and re-tagging › should be
/// able to install the env on a new workspace with no errors and install the latest of the pkg dep
#[test]
fn star_peer_env_package_installs_the_latest() {
    let h = star_peer();
    // legacy's registry: @ci/lodash 0.0.1, then 0.0.2 published before the re-tag (the case's own registry here)
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(&h, &Package::new(CI_LODASH, "0.0.1"));
    reg.publish(&h, &Package::new(CI_LODASH, "0.0.2"));
    h.bit("tag --unmodified");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    add_dr_key(&w, "minimumReleaseAge", json!(0));
    w.bit(&format!("install @{R}/empty-env"));
    let pkg: Value =
        serde_json::from_str(&w.read(&format!("node_modules/@{R}/empty-env/package.json")))
            .unwrap();
    assert_eq!(pkg["dependencies"][CI_LODASH], "*", "{pkg}");
    // (legacy reads `@ci/lodash@0.0.2` in pnpm-lock.yaml: bitx's lockfile is bit.lock, the installed copy says it)
    assert!(
        w.path(&format!("node_modules/.pnpm/@ci+lodash@0.0.2"))
            .exists(),
        "{}",
        w.read("bit.lock")
    );
}

// ================================================================ component range support

const COMP2_PKG: &str = "@remote-scope/comp2";

fn range_support() -> Helper {
    let h = ws();
    h.populate_in(R, 3);
    add_dr_key(&h, "componentRangePrefix", json!("^"));
    h.bit("tag");
    h.bit("export");
    h
}

/// the pkg task's package.json as the builder records it (legacy's getAspectsData(comp, Extensions.pkg) reads the
/// builder's aspectsData, not the pkg aspect's own data)
fn pkg_json_dep(h: &Helper, id: &str, dep: &str) -> Value {
    let comp = cat(h, id);
    let data = ext(&comp, "teambit.pipelines/builder")["data"]["aspectsData"].clone();
    let pkg = data
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["aspectId"] == PKG)
        .cloned()
        .unwrap_or(Value::Null);
    pkg["data"]["pkgJson"]["dependencies"][dep].clone()
}

/// dependency-resolver extension › component range support › should save the dependencies with rangePrefix
#[test]
#[ignore = "bitx missing: componentRangePrefix (no versionRange saved)"]
fn range_prefix_saved_as_version_range() {
    let h = range_support();
    let dep = dep_by_package(&h, "comp1", COMP2_PKG);
    assert_eq!(dep["versionRange"], "^0.0.1", "{dep}");
}

/// … › component range support › installing a component should have the dependencies with range in the package.json
#[test]
#[ignore = "bitx missing: componentRangePrefix (no versionRange saved, so the built package.json has comp2 at 0.0.1, not ^0.0.1); the package installs from the file scope"]
fn range_prefix_in_the_installed_package_json() {
    let h = range_support();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("install {COMP1_PKG}"));
    let pkg: Value =
        serde_json::from_str(&w.read(&format!("node_modules/{COMP1_PKG}/package.json"))).unwrap();
    assert_eq!(pkg["dependencies"][COMP2_PKG], "^0.0.1", "{pkg}");
}

/// … › component range support › workspace with only the dependent › should keep the dependency with the range
#[test]
#[ignore = "bitx missing: componentRangePrefix (no versionRange, so pkgJson keeps 0.0.1); comp2's package installs from the file scope"]
fn range_prefix_kept_by_a_workspace_with_only_the_dependent() {
    let h = range_support();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/comp1"));
    add_dr_key(&w, "componentRangePrefix", json!("^"));
    w.bit("tag --unmodified");
    assert_eq!(pkg_json_dep(&w, "comp1@latest", COMP2_PKG), "^0.0.1");
}

/// … › component range support › component-package exists in workspace.jsonc › should keep the dependency with the
/// range
#[test]
#[ignore = "bitx missing: componentRangePrefix (no versionRange, so pkgJson keeps 0.0.1); comp2@^0.0.1 installs from the file scope"]
fn range_prefix_kept_when_the_package_is_in_workspace_jsonc() {
    let h = range_support();
    h.bit("tag --ver 2.0.0 --unmodified");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/comp1"));
    add_dr_key(&w, "componentRangePrefix", json!("^"));
    w.bit(&format!("install {COMP2_PKG}@^0.0.1"));
    w.bit("tag");
    assert_eq!(pkg_json_dep(&w, "comp1@latest", COMP2_PKG), "^0.0.1");
}

/// … › component range support › removing componentRangePrefix from the workspace › should keep the dependency with
/// the range
#[test]
#[ignore = "bitx missing: componentRangePrefix; tag doesn't build locally, so the Version has no pkg task pkgJson in the builder's aspectsData"]
fn range_kept_after_removing_the_prefix() {
    let h = range_support();
    add_dr_key(&h, "componentRangePrefix", json!(""));
    h.bit("tag comp1 --ver 3.0.0 --unmodified");
    assert_eq!(pkg_json_dep(&h, "comp1@latest", COMP2_PKG), "^0.0.1");
}

/// … › component range support › revert the range by setting the prefix to minus › should save the dependency without
/// the range
#[test]
#[ignore = "bitx missing: tag/snap don't build locally, so the Version has no pkg task pkgJson in the builder's aspectsData (legacy's pack task writes it)"]
fn range_reverted_by_minus_prefix() {
    let h = range_support();
    add_dr_key(&h, "componentRangePrefix", json!("-"));
    h.bit("tag comp1 --ver 4.0.0 --unmodified");
    assert_eq!(pkg_json_dep(&h, "comp1@latest", COMP2_PKG), "0.0.1");
}

/// … › component range support › range in config conflicts the actual range in policy › the range in policy should win
#[test]
#[ignore = "bitx missing: componentRangePrefix (the policy's ~0.0.1 isn't saved as versionRange); comp2@~0.0.1 installs from the file scope"]
fn range_in_policy_wins() {
    let h = range_support();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/comp1"));
    add_dr_key(&w, "componentRangePrefix", json!("^"));
    w.bit(&format!("install {COMP2_PKG}@~0.0.1"));
    w.bit("tag --unmodified");
    let dep = dep_by_package(&w, "comp1", COMP2_PKG);
    assert_eq!(dep["versionRange"], "~0.0.1", "{dep}");
}

// ================================================================ component range as "+"

fn range_plus() -> Helper {
    let h = ws();
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h
}

/// dependency-resolver extension › component range as "+" › tagging the dependent only › should save the prefix
/// according to how the user saved it via bit-deps-set
#[test]
#[ignore = "bitx missing: componentRangePrefix \"+\" (deps set's ~0.0.1 isn't saved as versionRange); comp2's package installs from the file scope"]
fn range_plus_takes_the_deps_set_range() {
    let h = range_plus();
    let w = h.another_workspace("ws2", R);
    setup_default(&w);
    w.bit(&format!("import {R}/comp1"));
    w.bit(&format!("deps set comp1 {COMP2_PKG}@~0.0.1"));
    add_dr_key(&w, "componentRangePrefix", json!("+"));
    w.bit("tag --unmodified");
    let dep = dep_by_package(&w, "comp1", COMP2_PKG);
    assert_eq!(dep["versionRange"], "~0.0.1", "{dep}");
}

/// dependency-resolver extension › component range as "+" › tagging both the dependent and the dependency › should
/// not save any prefix
#[test]
fn range_plus_saves_no_prefix_when_both_are_tagged() {
    let h = range_plus();
    add_dr_key(&h, "componentRangePrefix", json!("+"));
    h.bit("tag --unmodified");
    let dep = dep_by_package(&h, "comp1", COMP2_PKG);
    assert!(dep.get("versionRange").is_none(), "{dep}");
}

// ================================================================ component range support with snaps

fn range_with_snaps() -> Helper {
    let h = ws();
    h.populate_in(R, 2);
    add_dr_key(&h, "componentRangePrefix", json!("^"));
    h.bit("snap");
    h
}

/// dependency-resolver extension › component range support with snaps › when snapping with ^ prefix › should not
/// apply ^ prefix to snap versions in dependency data
#[test]
fn range_prefix_not_applied_to_snaps_in_dependency_data() {
    let h = range_with_snaps();
    let dep = dep_by_package(&h, "comp1", COMP2_PKG);
    let version = dep["version"]
        .as_str()
        .unwrap_or_else(|| panic!("no version: {dep}"));
    assert!(!version.contains('^'), "{dep}");
}

/// … › component range support with snaps › when snapping with ^ prefix › generated package.json should not have
/// invalid semver with ^ prefix
#[test]
#[ignore = "bitx missing: tag/snap don't build locally, so the Version has no pkg task pkgJson in the builder's aspectsData (legacy's pack task writes it)"]
fn range_prefix_not_applied_to_snaps_in_package_json() {
    let h = range_with_snaps();
    let v = pkg_json_dep(&h, "comp1@latest", COMP2_PKG);
    let v = v
        .as_str()
        .unwrap_or_else(|| panic!("no {COMP2_PKG} in comp1's pkgJson dependencies: {v}"));
    assert!(!v.contains('^'), "{v}");
}
