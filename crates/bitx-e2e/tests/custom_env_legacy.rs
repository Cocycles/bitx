//! Custom env (e2e/harmony/custom-env.e2e.ts): a workspace env component (legacy's `node-env` aspect fixture) set on
//! components through the variants or `envs set`: the env id recorded on tag (`teambit.envs/envs` data), reset and
//! out-of-sync with an env, `MultipleEnvs` after a variants change, a non-existing / non-loaded env, and an env
//! exported and then used from another workspace (versions in `.bitmap`, `envs set` / `unset` / `replace`, `create
//! --env`, an env deleted on a lane, a core env replaced by a custom one).
//!
//! Translation notes:
//! - `helper.env.setCustomEnv()` copies legacy's `excluded-fixtures/extensions/node-env` (an aspect calling
//!   `envs.registerEnv(node.compose([]))`), embedded below, adds it, configures it with the variant
//!   `"node-env": { "teambit.envs/env": {} }`, then `link`, `install`, `compile` (skippable as in legacy).
//! - `helper.env.getComponentEnv(id)`: the `env` fragment of `show --json`. `catComponent('comp1@latest')`:
//!   `cat-component`. `extensions.addExtensionToVariant`: workspace.jsonc's `teambit.workspace/variants`.
//! - `workspaceJsonc.setPackageManager('teambit.dependencies/pnpm')` is dropped (bitx has one installer).
//! - `scopeHelper.cloneWorkspace()` / `getClonedWorkspace()`: a fresh fixture per case.
//! - Wording assertions (`status` throwing `unable to import the following component(s): <id>`, `tag` failing with
//!   `failed loading env - external env without a version`, `show`/`envs` printing `<id> (not loaded)` /
//!   `(deleted)`) are kept on the identifying part of the message, with the exit code.
//! - `load env from env root` (6 cases) installs the env from legacy's private Verdaccio registry
//!   (`NpmCiRegistry`) into its root-components dir: here the case's registry (`npm_registry`), the env published to
//!   it by `tag --build`, its base `@teambit/react.react-env` an offline stand-in (`common::standins`).
//! - `custom env installed as a package` is registry-gated in legacy only so the exported env can be installed as
//!   a package. Its cases assert `.bitmap` / status state, not packages, so they run against the bare `file://`
//!   remote: `reInitWorkspace()` + `addRemoteScope()` is a second workspace of the case. `missing modules in the env
//!   capsule` removes `node_modules` of the scope-aspects capsule dir (`capsule list`); bitx loads no env in a
//!   capsule, so that step has nothing to act on and is dropped - the two assertions (no `unable to load the
//!   extension`, the env in `show`) are kept.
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

#[derive(Default)]
struct CustomEnvOpts {
    skip_link: bool,
    skip_install: bool,
    skip_compile: bool,
}

/// `env.setCustomEnv('node-env', opts)`: returns the env name.
fn set_custom_env_opts(h: &Helper, o: CustomEnvOpts) -> &'static str {
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", NODE_ENV_EXT);
    h.bit("add node-env");
    add_ext_to_variant(h, "node-env", "teambit.envs/env", json!({}), false);
    if !o.skip_link {
        h.bit("link");
    }
    if !o.skip_install {
        h.bit("install");
    }
    if !o.skip_compile {
        h.bit("compile");
    }
    "node-env"
}

fn set_custom_env(h: &Helper) -> &'static str {
    set_custom_env_opts(h, CustomEnvOpts::default())
}

/// `getEnvIdFromModel(catComponent(id))`: `teambit.envs/envs` data id of the model.
fn env_id_from_model(h: &Helper, id: &str) -> String {
    let comp = h.json(&format!("cat-component {id}"));
    comp["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == ENVS)
        .and_then(|e| e["data"]["id"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("no {ENVS} data in {id}: {comp}"))
}

pub(crate) fn env_id() -> String {
    format!("{R}/node-env")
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

pub(crate) fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `extensions.addExtensionToVariant(variant, ext, config, replaceExisting)`.
pub(crate) fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value, replace: bool) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if replace || !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = config;
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

/// `env.getComponentEnv(id)`: the `env` fragment of `show --json`.
pub(crate) fn env_of(h: &Helper, id: &str) -> String {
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
        .filter_map(|i| i["type"].as_str().map(String::from).or_else(|| i.as_str().map(String::from)))
        .collect()
}

/// `populateComponents(n, rewire)`: comp1 requires comp2 … requires compN (by package name when `rewire`, else
/// relatively), plus `app.js` requiring comp1.
pub(crate) fn populate(h: &Helper, n: usize, rewire: bool) {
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
    h.write("app.js", "const comp1 = require('./comp1');\nconsole.log(comp1())");
}

/// `createBitEnvPluginEnv`: an env defined solely by a `*.bit-env.*` plugin file (no env-of-env configured).
fn create_bit_env_plugin_env(h: &Helper) {
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv {\n  name = 'my-env';\n}\nexport default new MyEnv();\n");
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';");
    h.bit("add my-env");
    h.bit("compile");
}

/// `env.setEmptyEnv()`.
fn set_empty_env(h: &Helper) {
    h.write("empty-env/empty-env.bit-env.ts", "export class EmptyEnv {}\nexport default new EmptyEnv();\n");
    h.write("empty-env/index.ts", "export { EmptyEnv } from './empty-env.bit-env';");
    h.bit("add empty-env");
    h.bit("envs set empty-env teambit.envs/env");
}

// ---------------------------------------------------------------- non existing env

/// custom env › non existing env › bit status should show a descriptive error.
#[test]
#[ignore = "bitx bug: status succeeds with a variants aspect that cannot be imported"]
fn non_existing_env_status_shows_a_descriptive_error() {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    add_ext_to_variant(&h, "*", "company.scope/envs/fake-env", json!({}), false);
    let out = h.fails("status");
    assert!(out.contains("unable to import the following component(s): company.scope/envs/fake-env"), "{out}");
    assert!(!out.contains("access denied"), "{out}");
}

// ---------------------------------------------------------------- non loaded env

/// `setCustomEnv(undefined, { skipCompile, skipInstall })` + `populateComponents(1, undefined, undefined, false)` +
/// variants `*` → the env, then node_modules removed.
fn non_loaded_env() -> Helper {
    let h = Helper::with_remote(R);
    set_custom_env_opts(&h, CustomEnvOpts { skip_compile: true, skip_install: true, ..Default::default() });
    populate(&h, 1, true);
    add_ext_to_variant(&h, "*", &env_id(), json!({}), false);
    let _ = fs::remove_dir_all(h.path("node_modules"));
    h
}

/// custom env › non loaded env › should show the correct env in bit show (with no loaded indication).
#[test]
#[ignore = "bitx bug: an env configured in variants by its id as a key (\"*\": { \"<env>\": {} }) is not the env; then no (not loaded) mark"]
fn non_loaded_env_show() {
    let h = non_loaded_env();
    assert_eq!(env_of(&h, "comp1"), env_id());
    let out = h.bit("show comp1");
    assert!(out.contains(&format!("{} (not loaded)", env_id())), "{out}");
}

/// … › should show the correct env in bit envs (with no loaded indication).
#[test]
#[ignore = "bitx missing: `envs` without a sub-command (legacy lists the envs)"]
fn non_loaded_env_envs() {
    let h = non_loaded_env();
    let out = h.bit("envs");
    assert!(out.contains(&format!("{} (not loaded)", env_id())), "{out}");
}

/// … › should show a component issue in bit status.
#[test]
#[ignore = "bitx bug: an env configured in variants by its id as a key (\"*\": { \"<env>\": {} }) is not the env; then no NonLoadedEnv issue"]
fn non_loaded_env_status_issue() {
    let h = non_loaded_env();
    assert!(issue_types(&h).contains(&"NonLoadedEnv".to_string()), "{}", h.status());
}

// ---------------------------------------------------------------- custom env with 3 components

/// `setCustomEnv()` + `populateComponents(3)` + variants `*` → the env + compile (`wsAllNew`).
fn three_components() -> Helper {
    let h = Helper::with_remote(R);
    set_custom_env(&h);
    populate(&h, 3, true);
    add_ext_to_variant(&h, "*", &env_id(), json!({}), false);
    h.bit("compile");
    h
}

/// custom env › custom env with 3 components › tag › should have the correct env in the envs aspect data.
#[test]
fn three_components_tag_records_the_env() {
    let h = three_components();
    h.bit("tag");
    assert_eq!(env_id_from_model(&h, "comp1@latest"), env_id());
}

/// … › tag › tag again › should have the correct env in the envs aspect data after additional tag.
#[test]
fn three_components_tag_again_records_the_env() {
    let h = three_components();
    h.bit("tag");
    h.bit("tag node-env --unmodified");
    assert_eq!(env_id_from_model(&h, "comp1@latest"), env_id());
}

/// … › untag › should untag successfully.
#[test]
fn three_components_untag() {
    let h = three_components();
    h.bit("tag");
    h.bit("reset --all");
}

/// … › out-of-sync scenario where the id is changed during the process › bit status should not throw
/// ComponentNotFound error.
#[test]
fn three_components_out_of_sync_status() {
    let h = three_components();
    h.bit("tag");
    let bitmap_before_export = h.read(".bitmap");
    h.bit("export");
    h.write(".bitmap", &bitmap_before_export);
    h.bit("status");
}

// ---------------------------------------------------------------- change an env after tag

/// custom env › change an env after tag › bit status should show it as an issue because the previous env was not
/// removed.
#[test]
#[ignore = "bitx bug: no MultipleEnvs issue when the variants env changes after a tag"]
fn change_env_after_tag_shows_multiple_envs() {
    let h = three_components();
    h.bit("tag");
    add_ext_to_variant(&h, "*", "teambit.react/react", json!({}), true);
    assert!(issue_types(&h).contains(&"MultipleEnvs".to_string()), "{}", h.status());
}

/// custom env › change an env after tag2 and then change it back to the custom-env in the workspace › should have the
/// correct env.
#[test]
fn change_env_and_back_keeps_the_custom_env() {
    let h = Helper::with_remote(R);
    set_custom_env(&h);
    populate(&h, 1, false);
    h.bit(&format!("envs set comp1 {}", env_id()));
    h.bit("compile");
    h.bit("snap");
    h.bit("export");
    h.bit("envs set comp1 teambit.react/react");
    h.bit(&format!("envs set comp1 {}", env_id()));
    let env = env_of(&h, "comp1");
    assert!(env.contains(&env_id()), "{env}");
}

// ---------------------------------------------------------------- load env from env root (registry)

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

/// The describe's `before`: a react-based env (react ^16.8.0 as its peer) tagged twice with its build - publishing
/// its packages to the case's registry (`configureCiInPackageJsonHarmony`) - and exported; then a fresh workspace with
/// root components and `resolveEnvsFromRoots`, comp1 on the env's 0.0.1, installed. (the first workspace, the fresh
/// one, the env id)
fn env_root() -> (Helper, Helper, String) {
    let h = Helper::with_remote(CI);
    let reg = h.npm_registry_over_npm(&["@ci"]);
    reg.publish_standins(&h);
    let registry = format!("{}/", reg.url);
    add_ext_to_variant(&h, "*", "teambit.pkg/pkg", json!({ "packageJson": { "publishConfig": { "scope": "@ci", "registry": registry } } }), false);
    let mut v = workspace_jsonc(&h);
    v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]["@teambit/react.react-env"] = json!("1.3.5");
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
    for (f, c) in REACT_BASED_ENV {
        h.write(&format!("react-based-env/{f}"), c);
    }
    h.bit("add react-based-env");
    let env_jsonc = json!({
        "policy": { "peers": [{ "name": "react", "version": "^16.8.0", "supportedRange": "^16.8.0" }] },
        "patterns": { "compositions": ["**/*.composition.*", "**/*.preview.*"], "docs": ["**/*.docs.*"], "tests": ["**/*.spec.*", "**/*.test.*"] }
    });
    h.write("react-based-env/env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap());
    add_ext_to_variant(&h, "react-based-env", "teambit.envs/env", json!({}), false);
    h.bit("envs set react-based-env teambit.envs/env");
    h.bit("link");
    h.bit("install @teambit/react.react-env@1.3.5");
    let env = format!("{CI}/react-based-env");
    h.bit(&format!("show {env}"));
    h.bit("tag --build");
    h.bit("tag --unmodified --build");
    h.bit("export");

    let w = h.another_workspace("ws2", CI);
    let mut v = workspace_jsonc(&w);
    v["teambit.dependencies/dependency-resolver"]["rootComponents"] = json!(true);
    v["teambit.workspace/workspace"]["resolveEnvsFromRoots"] = json!(true);
    w.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
    w.write("comp1/index.js", "module.exports = () => 'comp1';");
    w.bit("add comp1");
    w.bit(&format!("envs set comp1 {env}@0.0.1"));
    w.bit("install");
    h.keep(reg);
    (h, w, env)
}

/// `helper.env.rootCompDir(id)`: the env's root component directory.
fn root_comp_dir(h: &Helper, id: &str) -> std::path::PathBuf {
    h.path("node_modules/.bit_roots").join(id.replace('/', "_"))
}

/// custom env › load env from env root › should load the env without issue.
#[test]
fn env_root_loads_the_env() {
    let (_h, w, env) = env_root();
    assert!(!issue_types(&w).contains(&"NonLoadedEnv".to_string()), "{}", w.status());
    // (`showComponent`'s output: the env fragment of show --json, the full id there)
    let shown = env_of(&w, "comp1");
    assert!(shown.contains(&env), "{shown}");
    assert!(!shown.contains("not loaded"), "{shown}");
}

/// … › should have the env installed in its root.
#[test]
#[ignore = "bitx missing: root components for envs (`rootComponents` creates no node_modules/.bit_roots/<env>@<version> dir; the env resolves from the workspace's node_modules)"]
fn env_root_has_the_env_installed() {
    let (_h, w, env) = env_root();
    let root = root_comp_dir(&w, &format!("{env}@0.0.1"));
    assert!(root.is_dir(), "{} is missing", root.display());
    // (node's resolution from the root: its own node_modules, then up)
    let found = root.ancestors().any(|d| d.join("node_modules/@ci/remote.react-based-env/package.json").exists());
    assert!(found, "@ci/remote.react-based-env doesn't resolve from {}", root.display());
}

/// … › should not create scope aspect capsule.
#[test]
#[ignore = "by design: bitx has no scope aspect capsules (nothing to assert absent: `capsule list` has no scopeAspectsCapsulesRootDir)"]
fn env_root_creates_no_scope_aspect_capsule() {}

/// comp2 on the env's 0.0.2, which isn't installed (`another component uses an env version that is not installed`).
fn env_root_uninstalled_version() -> (Helper, Helper, String) {
    let (h, w, env) = env_root();
    w.write("comp2/index.js", "module.exports = () => \"comp2\";");
    w.bit("add comp2");
    w.bit(&format!("envs set comp2 {env}@0.0.2"));
    (h, w, env)
}

/// … › another component uses an env version that is not installed › bit status should show the NonLoadedEnv issue
/// rather than loading the installed 0.0.1 as 0.0.2.
#[test]
#[ignore = "bitx missing: NonLoadedEnv for an env version that isn't installed (status loads the installed 0.0.1 for comp2's 0.0.2)"]
fn env_root_uninstalled_version_is_non_loaded() {
    let (_h, w, _) = env_root_uninstalled_version();
    assert!(issue_types(&w).contains(&"NonLoadedEnv".to_string()), "{}", w.status());
}

/// … › another component uses an env version that is not installed › bit snap should be blocked.
#[test]
#[ignore = "bitx missing: snap isn't blocked by an env version that isn't installed (it snaps; the local build fails afterwards)"]
fn env_root_uninstalled_version_blocks_snap() {
    let (_h, w, _) = env_root_uninstalled_version();
    let out = w.fails("snap -m msg");
    assert!(out.contains("failed loading env"), "{out}");
}

/// … › another component uses an env version that is not installed › bit install should install the requested
/// version and fix the issue.
#[test]
fn env_root_install_fixes_the_uninstalled_version() {
    let (_h, w, _) = env_root_uninstalled_version();
    w.bit("install");
    assert!(!issue_types(&w).contains(&"NonLoadedEnv".to_string()), "{}", w.status());
}

// ---------------------------------------------------------------- custom env installed as a package

/// `setCustomEnv()` + compile + tag + `tag --unmodified` (0.0.2) + export, then a fresh workspace connected to the
/// remote (default scope `default_scope`).
pub(crate) fn exported_env(default_scope: &str) -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    set_custom_env(&h);
    h.bit("compile");
    h.bit("tag");
    h.bit("tag --unmodified");
    h.bit("export");
    let w = h.another_workspace("ws2", default_scope);
    (h, w)
}

/// custom env › custom env installed as a package › setting up the external env without a version › should show a
/// descriptive error when tagging the component.
#[test]
#[ignore = "bitx bug: an env configured in variants by its id as a key (\"*\": { \"<env>\": {} }) is not the env while it isn't installed; the tag is refused, but by the Version check (\"bit.cloud would refuse to store its new version\"), not legacy's ExternalEnvWithoutVersion"]
fn external_env_without_version_tag_error() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    add_ext_to_variant(&w, "*", &env_id(), json!({}), false);
    let out = w.fails("tag -m msg");
    assert!(out.contains("failed loading env - external env without a version"), "{out}");
}

/// … › set up the env using bit env set without a version › should save it with the latest version in root.
#[test]
fn external_env_set_without_version_saves_the_latest() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}", env_id()));
    let b = w.bitmap();
    assert!(b["comp1"]["config"].get(format!("{}@0.0.2", env_id())).is_some(), "{b}");
}

/// … › set up the env using bit env set with a version › should save it with a version in root but without version
/// in envs/envs.
#[test]
fn external_env_set_with_version() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}@0.0.2", env_id()));
    let b = w.bitmap();
    assert!(b["comp1"]["config"].get(format!("{}@0.0.2", env_id())).is_some(), "{b}");
    assert_eq!(b["comp1"]["config"][ENVS]["env"], env_id().as_str(), "{b}");
}

/// … › set up the env using bit create --env with a version › should save it with a version in root but without
/// version in envs/envs.
#[test]
#[ignore = "bitx missing: the core \"starter\" template of teambit.generator"]
fn external_env_create_with_env_version() {
    let (_h, w) = exported_env(R);
    w.bit(&format!("create starter comp1 --env {}@0.0.1", env_id()));
    let b = w.bitmap();
    assert!(b["comp1"]["config"].get(format!("{}@0.0.1", env_id())).is_some(), "{b}");
    assert_eq!(b["comp1"]["config"][ENVS]["env"], env_id().as_str(), "{b}");
}

/// … › set up the env and then unset it › should remove the env not only from envs/envs but also from root.
#[test]
fn external_env_set_then_unset() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}@0.0.1", env_id()));
    w.bit("envs unset comp1");
    let b = w.bitmap();
    assert!(b["comp1"].get("config").is_none(), "{b}");
}

/// … › set up the env and then replace it with another env without mentioning the version › should save it with a
/// version in root but without version in envs/envs.
#[test]
fn external_env_replace_with_another_version() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}@0.0.1", env_id()));
    w.bit(&format!("envs replace {} {}@0.0.2", env_id(), env_id()));
    let b = w.bitmap();
    assert!(b["comp1"]["config"].get(format!("{}@0.0.1", env_id())).is_none(), "{b}");
    assert!(b["comp1"]["config"].get(format!("{}@0.0.2", env_id())).is_some(), "{b}");
    assert_eq!(b["comp1"]["config"][ENVS]["env"], env_id().as_str(), "{b}");
}

/// … › set up the same env with two different versions, then replace with another env › should replace the env for
/// both components.
#[test]
fn external_env_two_versions_replaced() {
    let (_h, w) = exported_env(R);
    populate(&w, 2, true);
    w.bit(&format!("envs set comp1 {}@0.0.1", env_id()));
    w.bit(&format!("envs set comp2 {}@0.0.2", env_id()));
    w.bit(&format!("envs replace {} teambit.react/react", env_id()));
    let b = w.bitmap();
    assert!(b["comp1"]["config"].get(format!("{}@0.0.1", env_id())).is_none(), "{b}");
    assert!(b["comp2"]["config"].get(format!("{}@0.0.2", env_id())).is_none(), "{b}");
    assert!(b["comp1"]["config"].get("teambit.react/react").is_some(), "{b}");
    assert!(b["comp2"]["config"].get("teambit.react/react").is_some(), "{b}");
}

/// … › tag and change the env version › bit status should show it as modified.
#[test]
fn external_env_version_change_after_tag_is_modified() {
    let (_h, w) = exported_env("my-scope");
    w.populate_in("my-scope", 1);
    w.bit(&format!("envs set comp1 {}@0.0.1", env_id()));
    w.bit("tag");
    w.bit(&format!("envs set comp1 {}@0.0.2", env_id()));
    let status = w.status();
    assert!(status["modifiedComponents"].as_array().unwrap().iter().any(|c| c == "my-scope/comp1"), "{status}");
}

/// `populateComponents(1)` + lane `dev` + import the env + `envs set comp1 <env>` + `snap --unmodified` + export, then
/// the env soft-deleted on the lane.
fn env_deleted_on_lane() -> (Helper, Helper) {
    let (h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit("lane create dev");
    w.bit(&format!("import {}", env_id()));
    w.bit(&format!("envs set comp1 {}", env_id()));
    w.bit("snap --unmodified");
    w.bit("export");
    w.bit(&format!("delete {} --silent --lane", env_id()));
    (h, w)
}

/// … › snapping the env on the lane and then deleting it › bit status should show the RemovedEnv issue.
#[test]
#[ignore = "bitx bug: a deleted env is reported as RemovedDependencies, not RemovedEnv"]
fn env_deleted_on_lane_shows_removed_env() {
    let (_h, w) = env_deleted_on_lane();
    assert!(issue_types(&w).contains(&"RemovedEnv".to_string()), "{}", w.status());
}

/// … › snapping the env on the lane and then deleting it › bit envs should show the env as deleted.
#[test]
#[ignore = "bitx missing: `envs` without a sub-command (legacy lists the envs)"]
fn env_deleted_on_lane_envs_shows_deleted() {
    let (_h, w) = env_deleted_on_lane();
    let out = w.bit("envs");
    assert!(out.contains("(deleted)"), "{out}");
    assert!(out.contains("node-env"), "{out}");
}

/// … › snapping the env on the lane and then deleting it › replacing the env should fix the issue.
#[test]
fn env_deleted_on_lane_replace_fixes_it() {
    let (_h, w) = env_deleted_on_lane();
    w.bit(&format!("envs replace {} {}@0.0.2", env_id(), env_id()));
    assert!(!issue_types(&w).contains(&"RemovedEnv".to_string()), "{}", w.status());
}

/// `populateComponents(1)`, comp1 requiring the env's package (a regular dependency, comp1 keeps its own env), the
/// env imported on a lane, everything snapped and exported, then the env deleted on the lane.
fn env_as_dependency_deleted_on_lane() -> (Helper, Helper) {
    let (h, w) = exported_env(R);
    populate(&w, 1, true);
    w.write("comp1/index.js", &format!("require('{}');", env_pkg()));
    w.bit("lane create env-as-dependency");
    w.bit(&format!("import {}", env_id()));
    w.bit("snap --unmodified");
    w.bit("export");
    w.bit(&format!("delete {} --silent --lane", env_id()));
    (h, w)
}

/// `getPackageNameByCompName(envName)`.
fn env_pkg() -> String {
    format!("@{R}/node-env")
}

/// … › deleting an env on the lane when a component uses it as a regular dependency only › bit status should not
/// show the RemovedEnv issue, the env is not the env of the component.
#[test]
fn env_as_dependency_deleted_on_lane_no_removed_env() {
    let (_h, w) = env_as_dependency_deleted_on_lane();
    assert!(!issue_types(&w).contains(&"RemovedEnv".to_string()), "{}", w.status());
}

/// … › deleting an env on the lane when a component uses it as a regular dependency only › should pin the deleted env
/// to its main version in the workspace policy.
#[test]
fn env_as_dependency_deleted_on_lane_pins_main_version() {
    let (_h, w) = env_as_dependency_deleted_on_lane();
    let policy = workspace_jsonc(&w)["teambit.dependencies/dependency-resolver"]["policy"].clone();
    let pinned = policy["dependencies"][env_pkg()].as_str().unwrap_or_default().to_string();
    assert!(pinned.contains("0.0.2"), "{policy}");
}

/// … › deleting an env on the lane when a component uses it as a regular dependency only › installing and then
/// snapping the component together with the deleted env › should save the main version of the deleted env as the
/// dependency, not the deleted snap.
#[test]
fn env_as_dependency_deleted_on_lane_snap_saves_main_version() {
    let (_h, w) = env_as_dependency_deleted_on_lane();
    w.bit("install");
    w.bit(&format!("snap \"comp1, {}\" --unmodified", env_id()));
    let comp1 = w.json("cat-component comp1@latest");
    let env_dep = comp1["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"]["name"] == "node-env")
        .unwrap_or_else(|| panic!("no node-env dependency: {comp1}"));
    assert_eq!(env_dep["id"]["version"], "0.0.2", "{comp1}");
}

/// `populateComponents(1)` + variants `*` → the env at 0.0.1 + `status` (in legacy also: the scope-aspects capsule's
/// node_modules removed, see the header).
fn env_in_variants_with_version() -> (Helper, Helper) {
    let (h, w) = exported_env(R);
    populate(&w, 1, true);
    add_ext_to_variant(&w, "*", &format!("{}@0.0.1", env_id()), json!({}), false);
    w.bit("status");
    (h, w)
}

/// … › missing modules in the env capsule › should re-create the capsule dir and should not show any warning/error
/// about loading the env.
#[test]
fn env_capsule_without_modules_status_has_no_load_error() {
    let (_h, w) = env_in_variants_with_version();
    let out = w.bit("status");
    assert!(!out.contains("unable to load the extension"), "{out}");
}

/// … › missing modules in the env capsule › bit show should show the correct env.
#[test]
#[ignore = "bitx bug: an env configured in variants by its id as a key (\"*\": { \"<env>\": {} }) is not the env"]
fn env_capsule_without_modules_show_env() {
    let (_h, w) = env_in_variants_with_version();
    assert_eq!(env_of(&w, "comp1"), format!("{}@0.0.1", env_id()));
}

/// … › core-env was set in previous tag and another non-core env is set now › bit status should not show it as an
/// issue.
#[test]
fn core_env_then_custom_env_no_multiple_envs() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit("envs set comp1 teambit.mdx/mdx");
    w.bit("tag");
    w.bit(&format!("envs set comp1 {}", env_id()));
    w.bit("status");
    assert!(!issue_types(&w).contains(&"MultipleEnvs".to_string()), "{}", w.status());
}

// ---------------------------------------------------------------- bitx: an external env without a version

/// comp1 (requiring comp2) tagged on the core node env, then its env configured by `configure` without a version.
/// `installed`: the exported env is set on comp2 first (pinned at its latest, 0.0.2) and installed - as another
/// component of a workspace has it; else it's installed nowhere.
fn env_configured_without_version(installed: bool, configure: impl FnOnce(&Helper)) -> (Helper, Helper) {
    let (h, w) = exported_env(R);
    populate(&w, 2, true);
    w.bit("tag -m first");
    if installed {
        w.bit(&format!("envs set comp2 {}", env_id()));
    }
    configure(&w);
    if installed {
        w.bit("install");
    }
    (h, w)
}

/// `.bitmap`'s env key with its `@version` dropped (`"remote-scope/node-env": {}`), as an "upgrade to the latest".
fn env_key_without_version(w: &Helper) {
    let mut b = w.bitmap();
    b["comp1"]["config"] = json!({ ENVS: { "env": env_id() }, env_id(): {} });
    w.write(".bitmap", &serde_json::to_string_pretty(&b).unwrap());
}

/// The version comp1's latest Version records on the env's own extension entry (None: no entry, or no version).
fn recorded_env_version(w: &Helper) -> Option<String> {
    let comp = w.json("cat-component comp1@latest");
    comp["extensions"].as_array().into_iter().flatten().find(|e| e["extensionId"]["name"] == "node-env").and_then(|e| e["extensionId"]["version"].as_str().map(String::from))
}

/// The version comp1's latest Version records on its env dependency (the dependency-resolver's extension entry).
fn recorded_env_dependency_version(w: &Helper) -> Option<String> {
    let comp = w.json("cat-component comp1@latest");
    let dr = comp["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.dependencies/dependency-resolver")?;
    let dep = dr["data"]["dependencies"].as_array().into_iter().flatten().find(|d| d["componentId"]["name"] == "node-env")?;
    Some(format!("{} {}", dep["version"].as_str().unwrap_or("-"), dep["componentId"]["version"].as_str().unwrap_or("-")))
}

/// An env "upgraded" by dropping its version from .bitmap's key, not installed: the snap is refused with legacy's
/// ExternalEnvWithoutVersion (the Version would record the env without a version, which bit.cloud refuses only after
/// it queued the export, holding the scope's export queue). `envs set` pins it, and the snap records the version.
#[test]
fn an_env_key_without_a_version_blocks_the_snap() {
    let (_h, w) = env_configured_without_version(false, env_key_without_version);
    let issues = issue_types(&w);
    assert!(issues.contains(&"ExternalEnvWithoutVersion".to_string()) && !issues.contains(&"NonLoadedEnv".to_string()), "{}", w.status());
    let out = w.fails("snap -m upgrade");
    assert!(out.contains("failed loading env - external env without a version") && out.contains(&env_id()), "{out}");
    w.bit(&format!("envs set comp1 {}", env_id()));
    w.bit("install");
    w.bit("snap -m upgrade");
    assert_eq!(recorded_env_version(&w).as_deref(), Some("0.0.2"));
}

/// The same env set by the variants' envs aspect alone (`"env": "remote-scope/node-env"`, no version anywhere), not
/// installed.
#[test]
fn a_variants_env_without_a_version_blocks_the_snap() {
    let (_h, w) = env_configured_without_version(false, |w| add_ext_to_variant(w, "comp1", ENVS, json!({ "env": env_id() }), false));
    let out = w.fails("snap -m upgrade");
    assert!(out.contains("failed loading env - external env without a version") && out.contains(&env_id()), "{out}");
}

/// An env configured without a version but installed (at 0.0.2) loads, as in legacy: no issue, and the snap records
/// the installed version - on the env's extension entry and its dependency.
#[test]
fn an_installed_env_without_a_version_is_recorded_at_the_installed_version() {
    let (_h, w) = env_configured_without_version(true, env_key_without_version);
    assert!(!issue_types(&w).contains(&"ExternalEnvWithoutVersion".to_string()), "{}", w.status());
    w.bit("snap -m upgrade");
    assert_eq!(recorded_env_version(&w).as_deref(), Some("0.0.2"));
    assert_eq!(recorded_env_dependency_version(&w).as_deref(), Some("0.0.2 0.0.2"));
    // (and compared at it: nothing left modified after the snap)
    assert_eq!(w.status()["modifiedComponents"].as_array().map_or(0, |a| a.len()), 0, "{}", w.status());
}

/// The same through the variants' envs aspect alone: the env dependency is at the installed version.
#[test]
fn an_installed_variants_env_without_a_version_is_recorded_at_the_installed_version() {
    let (_h, w) = env_configured_without_version(true, |w| add_ext_to_variant(w, "comp1", ENVS, json!({ "env": env_id() }), false));
    w.bit("snap -m upgrade");
    assert_eq!(recorded_env_dependency_version(&w).as_deref(), Some("0.0.2 0.0.2"));
    assert_eq!(w.status()["modifiedComponents"].as_array().map_or(0, |a| a.len()), 0, "{}", w.status());
}

/// A Version recording its env without a version (as bitx 0.1.0-beta.5's snap wrote it) is refused by export before
/// anything is sent: the remote never gets it (bit.cloud would queue it, then fail persisting it, holding the scope).
#[test]
fn export_refuses_a_version_with_an_env_without_a_version() {
    let (_h, w) = exported_env(R);
    populate(&w, 1, true);
    w.bit(&format!("envs set comp1 {}", env_id()));
    w.bit("install");
    w.bit("snap -m first");
    let hash = w.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    edit_local_object(&w, &hash, |v| {
        let e = v["extensions"].as_array_mut().unwrap().iter_mut().find(|e| e["extensionId"]["name"] == "node-env").expect("the env's entry");
        e["extensionId"]["version"] = Value::Null;
    });
    let out = w.fails("export");
    assert!(out.contains("the extensions.remote-scope/node-env remote-scope/node-env does not have a version") && out.contains("nothing was exported"), "{out}");
    assert!(out.contains(&format!("reset {R}/comp1")) && out.contains(&format!("env set {R}/comp1 remote-scope/node-env")), "{out}");
    let remote = w.root.join(R);
    let sent = [remote.join("objects"), remote.join(".bit").join("objects")].iter().any(|d| d.join(&hash[..2]).join(&hash[2..]).exists());
    assert!(!sent, "the version reached the remote");
}

/// Rewrite a JSON object of the local scope (in place, under its hash) with `edit`.
fn edit_local_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut Value)) {
    use std::io::{Read, Write};
    let path = h.ws.join(".bit").join("objects").join(&hash[..2]).join(&hash[2..]);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(fs::File::open(&path).unwrap()).read_to_end(&mut raw).unwrap();
    let nul = raw.iter().position(|b| *b == 0).unwrap();
    let kind = String::from_utf8(raw[..nul].to_vec()).unwrap().split(' ').next().unwrap().to_string();
    let mut value: Value = serde_json::from_slice(&raw[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    fs::write(&path, enc.finish().unwrap()).unwrap();
}
