//! Dev dependencies (e2e/functionalities/dev-dependencies.e2e.ts): a package required by both a test file and a
//! prod file, a component dependency only required by a test file (dev dependency) and the flattened dependencies
//! it brings, nested dev dependencies of imported/tagged components, and removing an env's dev dependency with
//! `deps remove --dev`. Assertions are on state: the Version objects (`cat-component`), `status --json`, `.bitmap`.
//!
//! Translation notes:
//! - `populateComponents(n)` writes relative requires and rewires them (`link --rewire`) into package names; the
//!   harness's `populate_in` writes the package-name requires directly (bitx has no `--rewire`).
//! - `npm.addFakeNpmPackage(name, version)`: a package.json + index.js in node_modules.
//! - `addPolicyToDependencyResolver({ dependencies: 'chai@4.1.2' })`: written as is (a string, as legacy's test does).
//! - `importComponent('*')` is `bit import <remote>/*` (every component of the remote).
//! - `bit status` "staged components" (console): the component is in `stagedComponents` and nothing is modified.
//! - `env.setCustomEnv('node-env-dev-dep')` is a legacy aspect env (`node.compose([])` whose `getDependencies()`
//!   returns `devDependencies: { 'is-positive': '1.0.0' }`). bitx runs no aspect providers, so the env is the
//!   modern form of the same thing: a `*.bit-env.ts` env component whose env.jsonc policy has `is-positive@1.0.0`
//!   as a dev dependency. `addExtensionToVariant('*', envId)` is the `*` variant of workspace.jsonc. The install is
//!   from the public npm registry (is-positive).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

// ---------------------------------------------------------------- helpers

fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// `npm.addFakeNpmPackage(name, version)`.
fn fake_npm_package(h: &Helper, name: &str, version: &str) {
    h.write(
        &format!("node_modules/{name}/package.json"),
        &format!(r#"{{"name": "{name}", "version": "{version}"}}"#),
    );
    h.write(
        &format!("node_modules/{name}/index.js"),
        "module.exports = {};",
    );
}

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
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `extensions.addExtensionToVariant(variant, ext)`.
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

fn id(name: &str, version: &str) -> Value {
    json!({"name": name, "scope": R, "version": version})
}

fn flattened(comp: &Value) -> Vec<Value> {
    comp["flattenedDependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn flattened_names(comp: &Value) -> Vec<String> {
    flattened(comp)
        .iter()
        .filter_map(|d| d["name"].as_str().map(str::to_string))
        .collect()
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(usize::MAX, Vec::len)
}

/// `fs.moveSync('compN/index.js', 'compN/foo.spec.js')` + `fs.outputFile('compN/index.js')`.
fn move_to_spec(h: &Helper, comp: &str) {
    let content = h.read(&format!("{comp}/index.js"));
    h.write(&format!("{comp}/foo.spec.js"), &content);
    h.write(&format!("{comp}/index.js"), "");
}

/// `expectStatusToBeClean()`: every section of legacy's `status --json` (`status-cmd.ts` `json()`) empty, except
/// componentsWithIssues (and the lane ids). bitx's extra sections (e.g. `circularDependencies`, a copy of the
/// issue) are not part of legacy's output.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for k in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "unavailableOnMain",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "outdatedComponents",
        "mergePendingComponents",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "localOnly",
        "pendingUpdatesFromMain",
        "updatesFromForked",
        "workspaceIssues",
        "pendingUpdateDependents",
    ] {
        assert!(
            s[k].as_array().map_or(true, Vec::is_empty),
            "status.{k} should be empty: {s}"
        );
    }
}

// ---------------------------------------------------------------- with dev-dependencies same as dependencies

fn same_as_deps() -> (Helper, Value) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.write("comp1/foo.spec.js", "require(\"chai\");");
    fake_npm_package(&h, "chai", "4.1.2");
    add_policy(&h, json!({"dependencies": "chai@4.1.2"}));
    h.bit("tag");
    let comp1 = cat(&h, "comp1@0.0.1");
    (h, comp1)
}

/// dev-dependencies functionality › environment with compiler and tester › with dev-dependencies same as
/// dependencies › should not save the dev-dependencies because they are the same as dependencies.
#[test]
fn same_as_deps_no_dev_dependencies() {
    let (_h, comp1) = same_as_deps();
    assert_eq!(len(&comp1["devDependencies"]), 0, "{comp1}");
}

/// … › should save "chai" in the dev-packages because it is only required in the tests files.
#[test]
fn same_as_deps_chai_is_a_dev_package() {
    let (_h, comp1) = same_as_deps();
    assert!(
        comp1["devPackageDependencies"].get("chai").is_some(),
        "{comp1}"
    );
}

/// … › should not save "chai" in the packages because it is not required in non-test files.
#[test]
fn same_as_deps_no_packages() {
    let (_h, comp1) = same_as_deps();
    assert!(
        comp1["packageDependencies"]
            .as_object()
            .is_some_and(|o| o.is_empty()),
        "{comp1}"
    );
}

/// … › should leave the dependencies intact.
#[test]
fn same_as_deps_dependencies_intact() {
    let (_h, comp1) = same_as_deps();
    let deps = comp1["dependencies"].as_array().unwrap();
    assert_eq!(deps.len(), 1, "{comp1}");
    assert_eq!(deps[0]["id"]["name"], "comp2");
    assert_eq!(deps[0]["id"]["version"], "0.0.1");
}

/// … › should leave the flattened-dependencies intact.
#[test]
fn same_as_deps_flattened_intact() {
    let (_h, comp1) = same_as_deps();
    let flat = flattened(&comp1);
    assert!(flat.contains(&id("comp3", "0.0.1")), "{comp1}");
    assert!(flat.contains(&id("comp2", "0.0.1")), "{comp1}");
}

// ---------------------------------------------------------------- without dependencies and with dev-dependencies

fn only_dev_deps() -> (Helper, Value) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.write(
        "comp1/foo.spec.js",
        &format!("require(\"chai\"); require('@{R}/comp2');"),
    );
    h.write("comp1/index.js", "");
    fake_npm_package(&h, "chai", "4.1.2");
    add_policy(&h, json!({"dependencies": "chai@4.1.2"}));
    h.bit("tag");
    let comp1 = cat(&h, "comp1@0.0.1");
    (h, comp1)
}

/// … › without dependencies and with dev-dependencies › should save the dev-dependencies.
#[test]
fn only_dev_deps_saves_the_dev_dependencies() {
    let (_h, comp1) = only_dev_deps();
    let dev = comp1["devDependencies"].as_array().unwrap();
    assert_eq!(dev.len(), 1, "{comp1}");
    assert_eq!(dev[0]["id"], id("comp2", "0.0.1"));
}

/// … › should save the flattened dev-dependencies into flattened-dependencies.
#[test]
fn only_dev_deps_flattened() {
    let (_h, comp1) = only_dev_deps();
    let flat = flattened(&comp1);
    assert_eq!(flat.len(), 2, "{comp1}");
    assert!(flat.contains(&id("comp3", "0.0.1")), "{comp1}");
    assert!(flat.contains(&id("comp2", "0.0.1")), "{comp1}");
}

/// … › should not save anything into dependencies.
#[test]
fn only_dev_deps_no_dependencies() {
    let (_h, comp1) = only_dev_deps();
    assert_eq!(len(&comp1["dependencies"]), 0, "{comp1}");
}

/// … › bit status should not show any component as modified.
#[test]
fn only_dev_deps_status_staged_not_modified() {
    let (h, _) = only_dev_deps();
    let s = h.status();
    assert!(
        s["modifiedComponents"].as_array().unwrap().is_empty(),
        "{s}"
    );
    assert!(
        s["stagedComponents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == format!("{R}/comp1")),
        "{s}"
    );
}

// ---------------------------------------------------------------- dev-dependency of a nested component (prod)

/// (comp1 ->(prod)-> comp2 ->(dev)-> comp3 ->(prod)-> comp4), exported and imported (`*`) into a fresh workspace.
fn nested_dev_from_prod() -> (Helper, Helper, Run) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 4);
    move_to_spec(&h, "comp2");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    let out = b.run(&format!("import {R}/*"));
    (h, b, out)
}

/// dev-dependency of a nested component that originated from a prod dep › should be able to import with no errors.
#[test]
fn nested_dev_from_prod_imports() {
    let (_h, b, out) = nested_dev_from_prod();
    assert!(out.ok, "{}", out.out);
    let bitmap = b.bitmap();
    for i in 1..=4 {
        assert!(
            bitmap.get(format!("comp{i}")).is_some(),
            "comp{i} not imported: {bitmap}"
        );
    }
}

/// … › bit status should show a clean state.
#[test]
fn nested_dev_from_prod_status_clean() {
    let (_h, b, out) = nested_dev_from_prod();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&b);
}

/// … › the nested dev-dependency and nested prod of the nested dev-dependency should be saved in the
/// flattenedDependencies.
#[test]
fn nested_dev_from_prod_flattened() {
    let (_h, b, out) = nested_dev_from_prod();
    assert!(out.ok, "{}", out.out);
    let comp1 = cat(&b, &format!("{R}/comp1@latest"));
    assert_eq!(flattened(&comp1).len(), 3, "{comp1}");
    assert_eq!(flattened_names(&comp1), vec!["comp2", "comp3", "comp4"]);
}

// ---------------------------------------------------------------- dev-dependency of a nested component (dev)

/// dev-dependency of a nested component that originated from a dev dep (comp1 ->(dev)-> comp2 ->(dev)-> comp3) ›
/// the flattened dependencies should contain the entire chain of the dependencies.
#[test]
fn nested_dev_from_dev_flattened_chain() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    move_to_spec(&h, "comp1");
    move_to_spec(&h, "comp2");
    h.write("comp3/index.js", "");
    h.bit("tag");
    let names = flattened_names(&cat(&h, "comp1@latest"));
    assert!(names.contains(&"comp3".to_string()), "{names:?}");
    assert!(names.contains(&"comp2".to_string()), "{names:?}");
}

// ---------------------------------------------------------------- dev-dependency that requires prod-dependency

/// dev-dependency that requires prod-dependency › should include the prod dependencies inside
/// flattenedDependencies. (`reInitWorkspace`: the default scope is the remote's name.)
#[test]
fn dev_dep_requiring_prod_dep_flattened() {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 3);
    move_to_spec(&h, "comp1");
    h.bit("tag");
    let comp1 = cat(&h, "comp1@latest");
    // the intermediate step: comp2 is a dev dependency only
    assert_eq!(len(&comp1["dependencies"]), 0, "{comp1}");
    assert_eq!(len(&comp1["devDependencies"]), 1, "{comp1}");
    assert_eq!(comp1["devDependencies"][0]["id"]["name"], "comp2");
    assert!(flattened(&comp1).contains(&id("comp3", "0.0.1")), "{comp1}");
}

// ---------------------------------------------------------------- devDependency coming from an env

/// component with devDependency coming from an env and is used as prod › should be able to remove it from
/// DevDependency only by "bit deps remove --dev".
#[test]
fn env_dev_dep_used_as_prod_removed_with_deps_remove_dev() {
    let h = Helper::with_remote(R);
    let env = "node-env-dev-dep";
    h.write(
        &format!("{env}/{env}.bit-env.ts"),
        "export class NodeEnv {}\nexport default new NodeEnv();\n",
    );
    h.write(
        &format!("{env}/index.ts"),
        &format!("export {{ NodeEnv }} from './{env}.bit-env';\n"),
    );
    h.write(
        &format!("{env}/env.jsonc"),
        &serde_json::to_string_pretty(
            &json!({"policy": {"dev": [{"name": "is-positive", "version": "1.0.0"}]}}),
        )
        .unwrap(),
    );
    h.bit(&format!("add {env}"));
    add_to_variant(&h, env, "teambit.envs/env", json!({}));
    add_to_variant(&h, "*", &format!("{R}/{env}"), json!({}));
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.write(
        "comp1/index.js",
        "const isPositive = require('is-positive');",
    );
    h.bit("install");
    h.bit("tag");
    h.bit("deps remove comp1 is-positive --dev");
    let bitmap = h.bitmap();
    let policy = &bitmap["comp1"]["config"][DR]["policy"];
    assert!(policy.get("devDependencies").is_some(), "{bitmap}");
    assert_eq!(policy["devDependencies"]["is-positive"], "-", "{bitmap}");
}
