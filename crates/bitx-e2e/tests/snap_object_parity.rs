//! What a snap records in the Version object, as legacy 2.2.164 records it for the same workspace:
//! - a component depending on a dependency cycle snapped in the same run gets the cycle's whole closure as its
//!   flattened dependencies and edges (legacy flattens over the full graph);
//! - a component-config policy entry with no value (`null`, `""`) is no entry (VariantPolicy skips falsy values): the
//!   package keeps its detected version;
//! - a package that isn't installed (snapped with the missing-package issue ignored) isn't recorded;
//! - the component-config policy within a lifecycle is in reverse config order (mergePolices reverses the list);
//! - a package the component's config lists as a runtime dependency and its env as a peer is a runtime dependency
//!   only;
//! - an aspect a Version lists twice is recorded once (the first entry);
//! - a workspace env's own dev-patterns group is keyed by the env with its version;
//! - a dependency's flattened edges come from every previous graph (one merged graph, as legacy's
//!   FlattenedEdgesGetter), not only the component's own;
//! - the env's descriptor (the envs aspect's type, name, icon) is the env's current one;
//! - with no env on the envs aspect's config, the env is the first env among the component's aspects (legacy's
//!   calculateEnvId), not the fallback env an older snap recorded;
//! - the pkg aspect's data is recorded on every component: the env's package.json props (an env's `package()`, as
//!   bitdev's envs set `type: module` and `exports`), also when only bitx's env host can ask the env (no Bit
//!   runtime), placed where legacy places it - after the dev files, before the compositions on a new component, appended
//!   to a Version an older bitx made without it, and given to a new component whose sibling's Version lacks it.

mod common;

use common::*;
use std::fs;
use std::io::{Read, Write};

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

/// `bit <line>` whose output is JSON.
fn plain(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
}

/// The hash of the Version `.bitmap` points `name` at.
fn current_hash(h: &Helper, name: &str) -> String {
    let comp = plain(h, &format!("cat-component {R}/{name}"));
    let v = h.bitmap()[name]["version"].as_str().unwrap().to_string();
    comp["versions"][&v].as_str().map(String::from).unwrap_or(v)
}

/// The Version `.bitmap` points `name` at.
fn version_of(h: &Helper, name: &str) -> Value {
    let hash = current_hash(h, name);
    plain(h, &format!("cat-object {hash}"))
}

fn ext<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == name || e["extensionId"]["name"] == name).unwrap_or(&Value::Null)
}

fn flattened_names(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["flattenedDependencies"].as_array().into_iter().flatten().filter_map(|d| d["name"].as_str().map(String::from)).collect();
    out.sort();
    out
}

/// The component `name`'s .bitmap config set to `config`.
fn set_bitmap_config(h: &Helper, name: &str, config: Value) {
    let text = h.read(".bitmap");
    let header = text[..text.find('{').unwrap()].to_string();
    let mut bitmap = h.bitmap();
    bitmap[name]["config"] = config;
    h.write(".bitmap", &format!("{header}{}", serde_json::to_string_pretty(&bitmap).unwrap()));
}

/// An installed package in the workspace's node_modules.
fn installed(h: &Helper, name: &str, version: &str, extra: Value) {
    let mut pj = json!({ "name": name, "version": version, "main": "index.js" });
    for (k, v) in extra.as_object().into_iter().flatten() {
        pj[k] = v.clone();
    }
    h.write(&format!("node_modules/{name}/package.json"), &pj.to_string());
    h.write(&format!("node_modules/{name}/index.js"), "module.exports = {};");
}

fn snap(h: &Helper, args: &str) {
    let r = h.run(&format!("snap --skip-build -m validation {args}"));
    assert!(r.ok, "{}", r.out);
}

// ---- a dependency cycle snapped with its dependents ----

/// comp4 → comp1 → comp2 ⇄ comp3: comp2 and comp3 require each other.
fn cycle_with_dependents() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", &format!("const c = require('@{R}/comp2');\nmodule.exports = () => 'comp1' + c();"));
    h.write("comp2/index.js", &format!("const c = require('@{R}/comp3');\nmodule.exports = () => 'comp2' + c;"));
    h.write("comp3/index.js", &format!("const c = require('@{R}/comp2');\nmodule.exports = 'comp3' + typeof c;"));
    h.write("comp4/index.js", &format!("const c = require('@{R}/comp1');\nmodule.exports = () => 'comp4' + c();"));
    for i in 1..=4 {
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    snap(&h, "--ignore-issues CircularDependencies");
    h
}

/// legacy's flattened dependencies are each component's whole reach (itself excluded): a component depending on a
/// cycle has every member of it, whatever order the run built the components in
#[test]
fn dependents_of_a_cycle_get_the_cycles_whole_closure() {
    let h = cycle_with_dependents();
    assert_eq!(flattened_names(&version_of(&h, "comp4")), ["comp1", "comp2", "comp3"]);
    assert_eq!(flattened_names(&version_of(&h, "comp1")), ["comp2", "comp3"]);
    assert_eq!(flattened_names(&version_of(&h, "comp2")), ["comp3"]);
    assert_eq!(flattened_names(&version_of(&h, "comp3")), ["comp2"]);
}

// ---- the component-config policy ----

fn policy_names(v: &Value, lifecycle: &str) -> Vec<String> {
    ext(v, DR)["data"]["policy"].as_array().into_iter().flatten().filter(|p| p["lifecycleType"] == lifecycle).filter_map(|p| p["dependencyId"].as_str().map(String::from)).collect()
}

/// a config policy entry with no value isn't one (entriesFromObjectKey skips falsy values): the package is recorded at
/// its installed version, not forced to ""
#[test]
fn a_config_policy_entry_without_a_value_is_no_entry() {
    let h = Helper::with_remote(R);
    installed(&h, "pkg-null", "1.2.3", json!({}));
    h.write("comp1/index.js", "const p = require('pkg-null');\nmodule.exports = p;");
    h.bit("add comp1");
    set_bitmap_config(&h, "comp1", json!({ DR: { "policy": { "dependencies": { "pkg-null": null } } } }));
    snap(&h, "");
    let v = version_of(&h, "comp1");
    assert_eq!(v["packageDependencies"]["pkg-null"], "1.2.3", "{v}");
    assert!(policy_names(&v, "runtime").is_empty(), "{v}");
    assert!(v["overrides"].get("dependencies").is_none_or(|d| d.get("pkg-null").is_none()), "{v}");
}

/// mergePolices reverses the merged list: within a lifecycle, the config's entries are recorded last-first
#[test]
fn the_config_policy_is_recorded_in_reverse_config_order() {
    let h = Helper::with_remote(R);
    installed(&h, "pkg-first", "1.0.0", json!({}));
    installed(&h, "pkg-second", "2.0.0", json!({}));
    h.write("comp1/index.js", "require('pkg-first');\nrequire('pkg-second');\nmodule.exports = 1;");
    h.bit("add comp1");
    set_bitmap_config(&h, "comp1", json!({ DR: { "policy": { "dependencies": { "pkg-first": "^1.0.0", "pkg-second": "^2.0.0" } } } }));
    snap(&h, "");
    assert_eq!(policy_names(&version_of(&h, "comp1"), "runtime"), ["pkg-second", "pkg-first"]);
}

/// a package that isn't installed is a missing package (an issue) and no dependency: snapped with the issue ignored,
/// it isn't recorded (legacy leaves it out; before, it was recorded with an empty version)
#[test]
fn a_missing_package_is_not_recorded() {
    let h = Helper::with_remote(R);
    installed(&h, "pkg-here", "1.0.0", json!({}));
    h.write("comp1/index.js", "require('pkg-here');\nrequire('pkg-not-installed');\nmodule.exports = 1;");
    h.bit("add comp1");
    snap(&h, "--ignore-issues MissingPackagesDependenciesOnFs");
    let v = version_of(&h, "comp1");
    assert_eq!(v["packageDependencies"]["pkg-here"], "1.0.0", "{v}");
    assert!(v["packageDependencies"].get("pkg-not-installed").is_none(), "{v}");
    let deps = ext(&v, DR)["data"]["dependencies"].as_array().cloned().unwrap_or_default();
    assert!(!deps.iter().any(|d| d["id"] == "pkg-not-installed"), "{v}");
}

// ---- envs ----

/// A workspace env (`my-env`, its env.jsonc with `policy` and `patterns`), comp1 on it.
fn workspace_env(h: &Helper, env_jsonc: Value) {
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv { name = 'my-env'; }\nexport default new MyEnv();\n");
    h.write("my-env/env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap());
    h.bit("add my-env");
    h.bit("envs set my-env teambit.envs/env");
}

/// comp1's dependency-resolver entries of `icon` - an exported component (a scope with an owner, so its package is
/// `@acme/ui.icon`) used through its installed package, its objects imported - when comp1's env lists the package as
/// a peer and comp1's config has `policy`.
fn icon_entries_with_the_env_peer(policy: Value) -> Vec<Value> {
    const S: &str = "acme.ui";
    let a = Helper::with_remote(S);
    a.write("icon/index.js", "module.exports = 'icon';");
    a.bit("add icon");
    a.bit("tag -m icon");
    a.bit("export");
    let h = a.another_workspace("ws2", S);
    h.bit(&format!("import {S}/icon --objects"));
    let pkg = "@acme/ui.icon";
    installed(&h, pkg, "0.0.1", json!({ "componentId": { "scope": S, "name": "icon", "version": "0.0.1" } }));
    workspace_env(&h, json!({ "policy": { "peers": [{ "name": pkg, "version": "^0.0.1", "supportedRange": "^0.0.1" }] }, "patterns": {} }));
    h.write("comp1/index.js", &format!("require('{pkg}');\nmodule.exports = 1;"));
    h.bit("add comp1");
    h.bit(&format!("env set comp1 {S}/my-env"));
    let mut cfg = h.bitmap()["comp1"]["config"].clone();
    cfg[DR] = json!({ "policy": policy });
    set_bitmap_config(&h, "comp1", cfg);
    snap(&h, "");
    let comp = plain(&h, &format!("cat-component {S}/comp1"));
    let v = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    let hash = comp["versions"][&v].as_str().map(String::from).unwrap_or(v);
    let v = plain(&h, &format!("cat-object {hash}"));
    h.keep(a);
    ext(&v, DR)["data"]["dependencies"].as_array().cloned().unwrap_or_default().into_iter().filter(|d| d["componentId"]["name"] == "icon").collect()
}

/// legacy's applyOverrides: the component's forced runtime entry of a component package replaces the env's peer of it
/// (one dependency, runtime, source config - no peer entry beside it)
#[test]
fn a_config_runtime_dependency_isnt_also_the_envs_peer() {
    let deps = icon_entries_with_the_env_peer(json!({ "dependencies": { "@acme/ui.icon": "^0.0.1" } }));
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert_eq!(deps[0]["lifecycle"], "runtime", "{deps:?}");
    assert_eq!(deps[0]["source"], "config", "{deps:?}");
}

/// a component peer the component's config lists (and its env too) is recorded with the config's source and range
#[test]
fn a_config_peer_component_has_the_configs_source() {
    let deps = icon_entries_with_the_env_peer(json!({ "peerDependencies": { "@acme/ui.icon": "^0.0.1 || ^1.0.0" } }));
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert_eq!(deps[0]["lifecycle"], "peer", "{deps:?}");
    assert_eq!(deps[0]["source"], "config", "{deps:?}");
    assert_eq!(deps[0]["versionRange"], "^0.0.1 || ^1.0.0", "{deps:?}");
}

/// Rewrite the Version `.bitmap` points `name` at (in place, under its hash) with `edit`.
fn edit_current_version(h: &Helper, name: &str, edit: impl FnOnce(&mut Value)) {
    let hash = current_hash(h, name);
    edit_object(h, &hash, edit);
}

/// Rewrite a JSON object of the local scope (in place, under its hash) with `edit`.
fn edit_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut Value)) {
    let objects = [h.ws.join(".bit"), h.ws.join(".git").join("bit")].into_iter().map(|p| p.join("objects")).find(|p| p.is_dir()).unwrap();
    let path = objects.join(&hash[..2]).join(&hash[2..]);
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

/// legacy's calculateEnvId: nothing on the envs aspect's config, so the first of the component's aspects that is an
/// env - an env aspect the Version kept (here Bit's core React env), not the default env an older snap recorded when
/// the env didn't load
#[test]
fn an_env_aspect_wins_over_the_fallback_env_a_version_recorded() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    snap(&h, "");
    edit_current_version(&h, "comp1", |v| {
        let exts = v["extensions"].as_array_mut().unwrap();
        for e in exts.iter_mut() {
            if e["name"] == "teambit.envs/envs" {
                e["config"] = json!({});
                e["data"] = json!({ "id": "teambit.harmony/node", "type": "node" });
            }
        }
        exts.insert(0, json!({ "name": "teambit.react/react", "config": {}, "data": {} }));
    });
    snap(&h, "--unmodified");
    let v = version_of(&h, "comp1");
    assert_eq!(ext(&v, "teambit.envs/envs")["data"]["id"], "teambit.react/react", "{v}");
    assert_eq!(ext(&v, "teambit.envs/envs")["data"]["type"], "react", "{v}");
}

/// the env's own dev-patterns group is keyed by the env as it's loaded: a workspace env at its .bitmap version (the
/// version before this run snaps it too)
#[test]
fn a_workspace_envs_dev_patterns_are_keyed_by_its_version() {
    let h = Helper::with_remote(R);
    workspace_env(&h, json!({ "policy": {}, "patterns": { "fixtures": ["**/*.fixture.*"] } }));
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    h.bit(&format!("env set comp1 {R}/my-env"));
    snap(&h, "");
    let env_version = h.bitmap()["my-env"]["version"].as_str().unwrap().to_string();
    // a parent version without the env's group (an older snap), both snapped again in one run
    edit_current_version(&h, "comp1", |v| {
        for e in v["extensions"].as_array_mut().unwrap() {
            if e["name"] == "teambit.component/dev-files" {
                let pats = e["data"]["devPatterns"].as_object_mut().unwrap();
                pats.retain(|k, _| !k.contains("my-env"));
                let files = e["data"]["devFiles"].as_object_mut().unwrap();
                files.retain(|k, _| !k.contains("my-env"));
            }
        }
    });
    snap(&h, "--unmodified");
    let v = version_of(&h, "comp1");
    let keys: Vec<String> = ext(&v, "teambit.component/dev-files")["data"]["devPatterns"].as_object().unwrap().keys().cloned().collect();
    assert!(keys.contains(&format!("{R}/my-env@{env_version}")), "{keys:?}");
    assert!(!keys.contains(&format!("{R}/my-env")), "{keys:?}");
}

/// an aspect a Version lists twice (an older Bit's Version can) is recorded once, the first entry: legacy merges the
/// extension lists with lodash's unionWith
#[test]
fn an_aspect_listed_twice_is_recorded_once() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    snap(&h, "");
    edit_current_version(&h, "comp1", |v| {
        let exts = v["extensions"].as_array_mut().unwrap();
        exts.push(json!({ "name": "teambit.docs/docs", "config": {}, "data": { "second": true } }));
    });
    snap(&h, "--unmodified");
    let v = version_of(&h, "comp1");
    let docs: Vec<&Value> = v["extensions"].as_array().unwrap().iter().filter(|e| e["name"] == "teambit.docs/docs").collect();
    assert_eq!(docs.len(), 1, "{v}");
    assert!(docs[0]["data"].get("second").is_none(), "{v}");
}

// ---- flattened edges from every source ----

/// What an older Bit left: `name`'s Version without `dep`'s edge to `lost` (and `lost` out of its flattened
/// dependencies).
fn drop_edge(h: &Helper, name: &str, dep: &str, lost: &str) {
    let v = version_of(h, name);
    if let Some(r) = v["flattenedEdgesRef"].as_str() {
        edit_object(h, r, |edges| {
            edges.as_array_mut().unwrap().retain(|e| !(e["source"]["name"] == dep && e["target"]["name"] == lost));
        });
    }
    edit_current_version(h, name, |v| {
        v["flattenedDependencies"].as_array_mut().unwrap().retain(|d| d["name"] != lost);
    });
}

/// legacy's FlattenedEdgesGetter merges every previous version's flattened edges into one graph: comp-b's dependency
/// `dep` lost its edge to `leaf` in comp-b's own previous graph and in its own stored graph (as an older Bit could
/// write them), but comp-a's previous graph has it - so comp-b's new graph has it too
#[test]
fn a_dependencys_edges_come_from_every_previous_graph() {
    let h = Helper::with_remote(R);
    h.write("leaf/index.js", "module.exports = 'leaf';");
    h.write("dep/index.js", &format!("module.exports = require('@{R}/leaf');"));
    h.write("comp-a/index.js", &format!("module.exports = require('@{R}/dep');"));
    h.write("comp-b/index.js", &format!("module.exports = require('@{R}/dep');"));
    for c in ["leaf", "dep", "comp-a", "comp-b"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("link");
    snap(&h, "");
    drop_edge(&h, "dep", "dep", "leaf");
    drop_edge(&h, "comp-b", "dep", "leaf");
    assert!(!flattened_names(&version_of(&h, "comp-b")).contains(&"leaf".to_string()));
    snap(&h, "comp-a comp-b --unmodified");
    let v = version_of(&h, "comp-b");
    assert_eq!(flattened_names(&v), ["dep", "leaf"], "{v}");
}

// ---- the env's descriptor ----

/// legacy computes the envs aspect's data on load from the env (type, id, name, icon): a Version an older Bit made
/// with another type recorded gets the env's type now
#[test]
fn an_older_bits_env_descriptor_is_recomputed() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    snap(&h, "");
    edit_current_version(&h, "comp1", |v| {
        v["bitVersion"] = "1.8.0".into();
        for e in v["extensions"].as_array_mut().unwrap() {
            if e["name"] == "teambit.envs/envs" {
                e["data"]["type"] = "my-node".into();
            }
        }
    });
    snap(&h, "--unmodified");
    let v = version_of(&h, "comp1");
    assert_eq!(ext(&v, "teambit.envs/envs")["data"]["type"], "node", "{v}");
}

// ---- the pkg aspect's data ----

/// The package.json props of `my-env`, as bitdev's React env sets them (`type: module`, `exports`).
const ENV_PACKAGE_JSON: &str = r#"{"type":"module","main":"dist/{main}.js","types":"{main}.ts","exports":{".":{"types":"./{main}.ts","default":"./dist/{main}.js"},"./*":"./*.ts"}}"#;

/// my-env - plain JS, its own env the core empty env, its `package()` setting [`ENV_PACKAGE_JSON`] - and comp1 on it,
/// installed. Without `runtime`, the workspace has no Bit runtime to ask my-env through (a CI runner's, offline): what
/// the snap records about it comes from bitx's env host.
fn env_with_package_json(runtime: bool) -> Helper {
    let h = Helper::with_remote(R);
    // (a plain CommonJS env: no workspace package.json making its .js files ES modules)
    h.remove("package.json");
    h.write(
        "my-env/my-env.bit-env.js",
        &format!("class MyEnv {{\n  constructor() {{\n    this.name = 'my-env';\n  }}\n  package() {{\n    return () => ({{ packageJsonProps: {ENV_PACKAGE_JSON}, npmIgnore: [] }});\n  }}\n}}\nmodule.exports.default = new MyEnv();\n"),
    );
    h.write("my-env/index.js", "module.exports = require('./my-env.bit-env');");
    h.bit("add my-env");
    h.bit("envs set my-env teambit.harmony/empty-env");
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    h.bit(&format!("envs set comp1 {R}/my-env"));
    h.bit("install");
    if !runtime {
        let nm = h.ws.join("node_modules");
        let _ = fs::remove_file(nm.join("@teambit/bit"));
        let _ = fs::remove_file(nm.join(".bitx-core-aspects-pending"));
    }
    h
}

/// The pkg aspect's entry as legacy records it for a component on my-env (PkgMain's onComponentLoad).
fn legacy_pkg_entry() -> String {
    format!(r#"{{"name":"teambit.pkg/pkg","config":{{}},"data":{{"packageJsonModification":{ENV_PACKAGE_JSON}}}}}"#)
}

fn ext_names(v: &Value) -> Vec<String> {
    v["extensions"].as_array().unwrap().iter().map(|e| e["name"].as_str().map(String::from).unwrap_or_else(|| e["extensionId"]["name"].as_str().unwrap_or_default().to_string())).collect()
}

/// comp1's first Version: its pkg aspect's entry is legacy's, byte for byte, between the dev files (and the schema, when
/// recorded) and the compositions (and the preview)
fn assert_new_component_pkg_entry(runtime: bool) {
    let h = env_with_package_json(runtime);
    snap(&h, "");
    let v = version_of(&h, "comp1");
    assert_eq!(serde_json::to_string(ext(&v, "teambit.pkg/pkg")).unwrap(), legacy_pkg_entry(), "{v}");
    let names = ext_names(&v);
    let at = |n: &str| names.iter().position(|x| x == n).unwrap_or_else(|| panic!("no {n}: {names:?}"));
    assert!(at("teambit.component/dev-files") < at("teambit.pkg/pkg") && at("teambit.pkg/pkg") < at("teambit.compositions/compositions"), "{names:?}");
    for before in ["teambit.semantics/schema"] {
        assert!(names.iter().position(|x| x == before).is_none_or(|i| i < at("teambit.pkg/pkg")), "{names:?}");
    }
    for after in ["teambit.preview/preview"] {
        assert!(names.iter().position(|x| x == after).is_none_or(|i| i > at("teambit.pkg/pkg")), "{names:?}");
    }
}

/// the env asked through Bit's runtime (legacy's own load of it): what legacy records
#[test]
fn a_new_component_records_its_envs_package_json_props() {
    assert_new_component_pkg_entry(true);
}

/// no Bit runtime to ask the env through (a CI runner): the env loaded by bitx's env host gives the same entry - before,
/// the Version had no pkg aspect at all, and a build from it lost the env's `type: module`
#[test]
fn a_new_component_records_its_envs_package_json_props_without_bits_runtime() {
    assert_new_component_pkg_entry(false);
}

/// a Version an older bitx made without the pkg aspect's data gets it on its next snap, appended after its stored
/// aspects as legacy's upsert adds it; and a new component copying its env data from that Version (a sibling on the
/// same env) records it too
#[test]
fn a_version_without_the_pkg_data_gets_it_and_so_does_a_sibling() {
    let h = env_with_package_json(false);
    snap(&h, "");
    edit_current_version(&h, "comp1", |v| v["extensions"].as_array_mut().unwrap().retain(|e| e["name"] != "teambit.pkg/pkg"));
    assert!(ext(&version_of(&h, "comp1"), "teambit.pkg/pkg").is_null());
    h.write("comp2/index.js", "module.exports = 2;");
    h.bit("add comp2");
    h.bit(&format!("envs set comp2 {R}/my-env"));
    snap(&h, "--unmodified");
    let v = version_of(&h, "comp1");
    assert_eq!(serde_json::to_string(ext(&v, "teambit.pkg/pkg")).unwrap(), legacy_pkg_entry(), "{v}");
    assert_eq!(ext_names(&v).last().map(String::as_str), Some("teambit.pkg/pkg"), "{v}");
    let v2 = version_of(&h, "comp2");
    assert_eq!(serde_json::to_string(ext(&v2, "teambit.pkg/pkg")).unwrap(), legacy_pkg_entry(), "{v2}");
}

