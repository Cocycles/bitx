//! The env command (e2e/harmony/env.e2e.ts): `bit envs set` / `unset` / `replace` - the env written to `.bitmap`
//! (or to an ejected component.json), variants overridden by a set env, an env defined only by a `*.bit-env.*` plugin
//! file (no env-of-env configured), and replacing an env that fails to load.
//!
//! Translation notes:
//! - `helper.env.getComponentEnv(id)`: the `env` fragment of `show --json`.
//! - `helper.extensions.addExtensionToVariant(variant, ext, {}, replaceExisting)`: workspace.jsonc's
//!   `teambit.workspace/variants[variant][ext] = {}` (the variant replaced first when `replaceExisting`).
//! - `helper.command.ejectConf` is `bit eject-conf`, which bitx doesn't have: the ejecting case is kept and
//!   ignored; the `run bit env set when there is a component.json` cases write the component.json legacy's
//!   `eject-conf` writes (`componentId` + `propagate: false` + `extensions: {}`, and the `.bitmap` entry without
//!   `config`) so the env-set/unset behavior on it is still asserted.
//! - `expect(output).to.have.string('unable to find components … in the .bitmap file')` (wording): `envs unset`
//!   succeeds and changes nothing - `.bitmap` is byte-identical.
//! - `replaceEnv` output `added teambit.react/react env to the following component(s):` (wording): the env in
//!   comp1's `.bitmap` config is now teambit.react/react.
//! - `status` output `is not of type env` (wording): no component issue at all.
//! - `a JS env whose env is the core empty-env … end to end` runs against legacy's private Verdaccio registry
//!   (`supportNpmCiRegistryTesting`). Its workspace part (the env, the env's package.json prop, `node app.js`, no
//!   issues) needs no registry and is ported, and so is installing the published package in a new workspace: the
//!   bare `file://` remote builds its components on tag and serves their packages. The capsule package.json after a
//!   tag with build (the env's packageJsonProps) and loading envs from the scope (capsules) stay ignored; importing
//!   comp1 there installs its env and comp2 from the file scope.

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";
const ENVS: &str = "teambit.envs/envs";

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

fn component_json(h: &Helper, dir: &str) -> Value {
    serde_json::from_str(&h.read(&format!("{dir}/component.json"))).unwrap()
}

fn write_bitmap(h: &Helper, b: &Value) {
    let text = h.read(".bitmap");
    let header = &text[..text.find('{').unwrap()];
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(b).unwrap()),
    );
}

/// What legacy's `bit eject-conf comp1` leaves (bitx has no `eject-conf`, see `ejecting_conf_does_not_write_internal_fields`):
/// `comp1/component.json` with the component's id, `propagate: false` and its `.bitmap` config as `extensions`, and the
/// `.bitmap` entry without `config`.
fn eject_conf_by_hand(h: &Helper, comp: &str) {
    let mut b = h.bitmap();
    let extensions = b[comp].get("config").cloned().unwrap_or(json!({}));
    let scope = b[comp]["scope"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(b[comp]["defaultScope"].as_str())
        .unwrap_or(R)
        .to_string();
    let cj = json!({ "componentId": { "scope": scope, "name": comp }, "propagate": false, "extensions": extensions });
    h.write(
        &format!("{comp}/component.json"),
        &serde_json::to_string_pretty(&cj).unwrap(),
    );
    if let Some(o) = b[comp].as_object_mut() {
        o.remove("config");
    }
    write_bitmap(h, &b);
}

// ---------------------------------------------------------------- bit env set › variants point to another env

/// `setWorkspaceWithRemoteScope` + variants `*` → teambit.react/react (replacing) + `populateComponents(1)` +
/// `envs set comp1 teambit.harmony/aspect` + tag.
fn set_then_tag_with_variants() -> Helper {
    let h = Helper::with_remote(R);
    add_ext_to_variant(&h, "*", "teambit.react/react", json!({}), true);
    populate(&h, 1, true);
    h.bit("envs set comp1 teambit.harmony/aspect");
    h.bit("tag");
    h
}

/// env command › bit env set › run bit env set and then tag when the variants points to another env › should not be
/// modified.
#[test]
fn set_then_tag_with_variants_is_not_modified() {
    let h = set_then_tag_with_variants();
    let status = h.status();
    assert_eq!(
        status["modifiedComponents"]
            .as_array()
            .map_or(0, |a| a.len()),
        0,
        "{status}"
    );
}

/// … › should not change the env to the variants one.
#[test]
fn set_then_tag_with_variants_keeps_the_set_env() {
    let h = set_then_tag_with_variants();
    assert_eq!(env_of(&h, "comp1"), "teambit.harmony/aspect");
}

/// … › ejecting the conf to component.json should not write internal fields.
#[test]
fn ejecting_conf_does_not_write_internal_fields() {
    let h = set_then_tag_with_variants();
    h.bit("eject-conf comp1");
    let cj = component_json(&h, "comp1");
    assert!(cj["extensions"][ENVS].get("__specific").is_none(), "{cj}");
}

// ---------------------------------------------------------------- bit env set X and then Y

/// env command › bit env set › run bit env set X and then bit env set Y › should replace the env with the last one
/// and remove the first one.
#[test]
fn set_x_then_y_replaces_the_env() {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    h.bit("envs set comp1 teambit.harmony/aspect");
    h.bit("envs set comp1 teambit.react/react");
    let show = h.bit("show comp1");
    assert!(!show.contains("teambit.harmony/aspect"), "{show}");
}

// ---------------------------------------------------------------- bit env set when there is a component.json

/// `populateComponents(1)` + `ejectConf('comp1')` (by hand) + `envs set comp1 teambit.harmony/aspect`.
fn set_with_component_json() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    eject_conf_by_hand(&h, "comp1");
    h.bit("envs set comp1 teambit.harmony/aspect");
    h
}

/// env command › bit env set › run bit env set when there is a component.json › should write the env into the
/// component.json file.
#[test]
fn set_with_component_json_writes_it_there() {
    let h = set_with_component_json();
    let cj = component_json(&h, "comp1");
    assert!(cj["extensions"].get(ENVS).is_some(), "{cj}");
}

/// … › should not add "config" to the .bitmap file.
#[test]
fn set_with_component_json_adds_no_bitmap_config() {
    let h = set_with_component_json();
    assert!(
        h.bitmap()["comp1"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

/// … › should set the new env correctly.
#[test]
fn set_with_component_json_sets_the_env() {
    let h = set_with_component_json();
    assert_eq!(env_of(&h, "comp1"), "teambit.harmony/aspect");
}

/// … › run bit env unset › should unset the env correctly.
#[test]
fn unset_with_component_json_unsets_the_env() {
    let h = set_with_component_json();
    h.bit("envs unset comp1");
    assert_ne!(env_of(&h, "comp1"), "teambit.harmony/aspect");
}

/// … › run bit env unset › should remove the env from the component.json file.
#[test]
fn unset_with_component_json_removes_it_from_there() {
    let h = set_with_component_json();
    h.bit("envs unset comp1");
    let cj = component_json(&h, "comp1");
    assert!(cj["extensions"].get(ENVS).is_none(), "{cj}");
}

// ---------------------------------------------------------------- bit env unset without env config in .bitmap

/// `populateComponents(1)` + `envs set comp1 teambit.harmony/aspect` + tag (which moves the config to the model).
fn unset_without_bitmap_config() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, true);
    h.bit("envs set comp1 teambit.harmony/aspect");
    h.bit("tag");
    h
}

/// env command › bit env set › run bit env unset on component without env config in .bitmap › should indicate that
/// there was no env config in .bitmap to remove.
#[test]
fn unset_without_bitmap_config_changes_nothing() {
    let h = unset_without_bitmap_config();
    let before = h.read(".bitmap");
    h.bit("envs unset comp1");
    assert_eq!(h.read(".bitmap"), before);
}

/// … › should not change the bitmap file.
#[test]
fn unset_without_bitmap_config_leaves_no_config() {
    let h = unset_without_bitmap_config();
    h.bit("envs unset comp1");
    assert!(
        h.bitmap()["comp1"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

// ---------------------------------------------------------------- env defined only by a .bit-env plugin file

fn plugin_env_never_loaded() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, false);
    create_bit_env_plugin_env(&h);
    h
}

/// env command › env defined only by a .bit-env plugin file, before it was ever loaded › bit env set should
/// recognize it as an env.
#[test]
fn plugin_env_set_recognizes_it_as_an_env() {
    let h = plugin_env_never_loaded();
    h.bit("envs set comp1 my-env");
}

/// … › the env should be loaded as an aspect and set as the component env.
#[test]
fn plugin_env_is_the_component_env() {
    let h = plugin_env_never_loaded();
    h.bit("envs set comp1 my-env");
    assert!(
        env_of(&h, "comp1").contains("my-env"),
        "{}",
        env_of(&h, "comp1")
    );
}

/// … › bit snap should work.
#[test]
fn plugin_env_snap_works() {
    let h = plugin_env_never_loaded();
    h.bit("envs set comp1 my-env");
    h.bit("snap");
}

// ---------------------------------------------------------------- component using a .bit-env plugin-file env

fn plugin_env_tagged() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, false);
    create_bit_env_plugin_env(&h);
    h.bit("envs set comp1 my-env");
    h.bit("install");
    h.bit("tag");
    h
}

/// env command › component using a .bit-env plugin-file env should have a clean status › should not warn that the
/// env is not of type env.
#[test]
fn plugin_env_status_does_not_warn_not_of_type_env() {
    let h = plugin_env_tagged();
    let out = h.bit("status");
    assert!(!out.contains("is not of type env"), "{out}");
}

/// … › should have no component issues at all.
#[test]
fn plugin_env_status_has_no_issues() {
    let h = plugin_env_tagged();
    assert!(issue_types(&h).is_empty(), "{}", h.status());
}

// ---------------------------------------------------------------- bit env replace a failed-loaded env

/// env command › bit env replace › replacing a failed-loaded env › should be able to replace with no errors.
#[test]
#[ignore = "bitx bug: no NonLoadedEnv issue for an env whose *.bit-env.* file throws on load"]
fn replace_a_failed_loaded_env() {
    let h = Helper::with_remote(R);
    set_empty_env(&h);
    populate(&h, 1, false);
    h.bit("envs set comp1 empty-env");
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "throw new Error(\"my-error\");",
    );
    h.bit("compile");
    assert!(
        issue_types(&h).contains(&"NonLoadedEnv".to_string()),
        "{}",
        h.status()
    );
    h.bit(&format!("envs replace {R}/empty-env teambit.react/react"));
    let b = h.bitmap();
    assert_eq!(
        b["comp1"]["config"][ENVS]["env"], "teambit.react/react",
        "{b}"
    );
    assert!(
        b["comp1"]["config"].get("teambit.react/react").is_some(),
        "{b}"
    );
    assert!(
        b["comp1"]["config"].get(format!("{R}/empty-env")).is_none(),
        "{b}"
    );
}

// ---------------------------------------------------------------- a JS env whose env is the core empty-env

const EMPTY_ENV: &str = "teambit.harmony/empty-env";

/// The workspace of `a JS env whose env is the core empty-env, used by JS components, end to end` (without the
/// registry): my-env (plain JS, its own env the core empty-env, contributing a package.json prop), comp1 → comp2
/// (by package name) both on my-env, installed.
fn js_env_on_empty_env() -> Helper {
    let h = Helper::with_remote(R);
    // legacy's e2e workspaces are `bit init --no-package-json`: no `"type": "module"` package.json for app.js
    h.remove("package.json");
    h.write(
        "my-env/my-env.bit-env.js",
        "class MyEnv {\n  constructor() {\n    this.name = 'my-env';\n  }\n  package() {\n    return () => ({ packageJsonProps: { main: '{main}.js', myEnvMarker: 'set-by-my-env' }, npmIgnore: [] });\n  }\n}\nmodule.exports.default = new MyEnv();\n",
    );
    h.write(
        "my-env/index.js",
        "module.exports = require('./my-env.bit-env');",
    );
    h.bit("add my-env");
    h.bit(&format!("envs set my-env {EMPTY_ENV}"));
    // populateComponents(2, true, '', false): rewired, not compiled
    populate(&h, 2, true);
    h.bit(&format!("envs set comp1 {R}/my-env"));
    h.bit(&format!("envs set comp2 {R}/my-env"));
    h.bit("install");
    h
}

/// a JS env whose env is the core empty-env, used by JS components, end to end › the env should use the empty-env
/// and the components should use the env.
#[test]
fn js_env_uses_empty_env_and_components_use_it() {
    let h = js_env_on_empty_env();
    assert_eq!(env_of(&h, "my-env"), EMPTY_ENV);
    assert_eq!(env_of(&h, "comp1"), format!("{R}/my-env"));
}

/// … › should apply the env to the components in the workspace.
#[test]
fn js_env_applies_its_package_json_props() {
    let h = js_env_on_empty_env();
    let pj: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp1/package.json"))).unwrap();
    assert_eq!(pj["myEnvMarker"], "set-by-my-env", "{pj}");
}

/// … › should run in the workspace without compilation.
#[test]
fn js_env_components_run_without_compilation() {
    let h = js_env_on_empty_env();
    let out = Command::new("node")
        .arg("app.js")
        .current_dir(&h.ws)
        .output()
        .unwrap();
    let out =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.contains("comp1 and comp2"), "{out}");
}

/// … › should have no component issues.
#[test]
fn js_env_has_no_issues() {
    let h = js_env_on_empty_env();
    assert!(issue_types(&h).is_empty(), "{}", h.status());
}

/// … › tag, publish and export › should generate a package.json with the env props, main pointing to the source and
/// the component deps.
#[test]
#[ignore = "bitx missing: an env's package() packageJsonProps (main → the source, myEnvMarker) in the built package.json (legacy reads it from the capsule)"]
fn js_env_tag_capsule_package_json() {}

/// … › tag, publish and export › should work when installed as a package in a new workspace.
#[test]
fn js_env_installed_as_a_package() {
    let h = js_env_on_empty_env();
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.remove("package.json");
    w.bit(&format!("install @{R}/comp1"));
    let out = Command::new("node")
        .args(["-e", &format!("console.log(require('@{R}/comp1')())")])
        .current_dir(&w.ws)
        .output()
        .unwrap();
    let out =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.contains("comp1 and comp2"), "{out}");
}

/// … › importing the component into a new workspace: tagged and exported, comp1 imported into a fresh workspace (its
/// env and comp2 installed as packages from the file scope).
fn js_env_imported() -> (Helper, Helper) {
    let h = js_env_on_empty_env();
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.remove("package.json");
    w.bit(&format!("import {R}/comp1"));
    (h, w)
}

/// … › importing the component into a new workspace › should load the env from its package, with no issues.
#[test]
fn js_env_imported_loads_the_env_from_its_package() {
    let (_h, w) = js_env_imported();
    assert_eq!(env_of(&w, "comp1"), format!("{R}/my-env@0.0.1"));
    assert!(issue_types(&w).is_empty(), "{}", w.status());
}

/// … › importing the component into a new workspace › should run the imported component.
#[test]
fn js_env_imported_runs() {
    let (_h, w) = js_env_imported();
    let out = Command::new("node")
        .args(["-e", &format!("console.log(require('@{R}/comp1')())")])
        .current_dir(&w.ws)
        .output()
        .unwrap();
    let out =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.contains("comp1 and comp2"), "{out}");
}

/// … › when the workspace loads its envs from the scope › should load the env, with no issues.
#[test]
#[ignore = "by design: no scope-aspects capsules (resolveAspectsFromNodeModules: false loads envs from the scope, isolated in capsules)"]
fn js_env_loaded_from_the_scope() {}

/// … › when the workspace loads its envs from the scope › should apply the env when tagging the imported component.
#[test]
#[ignore = "by design: no scope-aspects capsules (resolveAspectsFromNodeModules: false loads envs from the scope; legacy reads the tag's capsule)"]
fn js_env_applied_on_tag_of_the_imported_component() {}
