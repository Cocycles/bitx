//! Dependencies (e2e/harmony/dependencies.e2e.ts): importing a component without / with its dependencies'
//! objects (`--fetch-deps`), a dependency both in the workspace and set by `deps set`, the flattened edges of a new
//! dependent of an exported dependency, `// @bit-ignore` and `// @bit-no-check`, a file dependency with another
//! extension, and files turned into dev files by env.jsonc. Assertions are on state: the local scope's components
//! (`catScope`: the scope's `index.json`), `cat-component`/`cat-object`, `status --json` issues, the
//! dependency-resolver data of `show --json` (`showDependenciesData` / `getCompDepsDataFromData`), exit codes.
//!
//! Translation notes:
//! - `importing component without dependencies` runs against legacy's private Verdaccio registry (`NpmCiRegistry`)
//!   only so that `import` (which installs) can install the dependencies' packages. Nothing asserted needs a package:
//!   here the remote is a bare `file://` scope, so the imports run with `-x` (`--skip-dependency-installation`), and
//!   the `deps set` case drops its `bit install` (it would fetch comp3's unpublished package from npm; the assertion
//!   is on the component's dependency data, not on node_modules). `remoteScopeWithDot` and
//!   `workspaceJsonc.setupDefault()` only shape the package names for Verdaccio.
//! - `catScope()` (`bit cat-scope --json`, which bitx doesn't have): the components of the workspace's local scope
//!   (`.bit/index.json`), each with its model object present.
//! - `helper.command.install(undefined, { a: '' })` (`bit install --add-missing-deps`, which bitx's `install`
//!   doesn't have): `install lodash` - the only missing package, added to the workspace policy and installed, as
//!   `--add-missing-deps` does.
//! - `bit dependencies set` is `bitx deps set`; `bit envs set` is kept (bitx's alias of `env set`).
//! - `expectStatusToHaveIssue` / `expectStatusToNotHaveIssue`: the issue types in `status --json`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

// ---------------------------------------------------------------- helpers

/// `catScope()`: the names of the components in a scope directory's index whose model object exists.
fn scope_components(scope_dir: &Path) -> Vec<String> {
    let idx: Value = fs::read_to_string(scope_dir.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    idx["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["hash"].as_str().is_some_and(|h| {
                scope_dir
                    .join("objects")
                    .join(&h[..2])
                    .join(&h[2..])
                    .is_file()
            })
        })
        .filter_map(|c| c["id"]["name"].as_str().map(str::to_string))
        .collect()
}

fn local_scope(h: &Helper) -> Vec<String> {
    scope_components(&h.path(".bit"))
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

/// `showAspectConfig(id, dependency-resolver).data.dependencies`.
fn dr_deps(h: &Helper, id: &str) -> Vec<Value> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["id"] == DR))
                .cloned()
        })
        .unwrap_or_else(|| panic!("no {DR} config for {id}: {show}"))["data"]["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// `populateComponents(3, undefined, additional)` (rewired, i.e. requiring by package name).
fn populate_three(h: &Helper, additional: &str) {
    for i in 1..=3 {
        let body = if i == 3 {
            format!("module.exports = () => 'comp{i}{additional}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\n\nmodule.exports = () => `comp{i}{additional} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    for i in 1..=3 {
        if h.bitmap().get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
}

// ---------------------------------------------------------------- importing component without dependencies

/// `setWorkspaceWithRemoteScope` + `populateComponents(3)` + tag + export (`afterExport`), then a fresh workspace
/// connected to the remote (`beforeImport`).
fn exported_then_fresh() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    populate_three(&h, "");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    (h, b)
}

/// dependencies › importing component without dependencies › import without --fetch-deps › should bring only the
/// imported component, not its dependencies.
#[test]
fn import_without_fetch_deps_brings_only_the_component() {
    let (_h, b) = exported_then_fresh();
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(local_scope(&b), vec!["comp1".to_string()]);
}

/// … › import without --fetch-deps › bit status should not bring the dependencies during find-cycle process.
#[test]
fn status_after_import_does_not_fetch_the_dependencies() {
    let (_h, b) = exported_then_fresh();
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit("status");
    assert_eq!(local_scope(&b), vec!["comp1".to_string()]);
}

/// … › import with --fetch-deps › should bring not only the imported component, but also its dependencies.
#[test]
fn import_with_fetch_deps_brings_the_dependencies() {
    let (_h, b) = exported_then_fresh();
    b.bit(&format!("import {R}/comp1 --fetch-deps -x"));
    let mut comps = local_scope(&b);
    comps.sort();
    assert_eq!(comps, vec!["comp1", "comp2", "comp3"]);
}

/// … › a dependency is both in the workspace and set with deps-set › should show the dependency according to the
/// deps-set and not the .bitmap.
#[test]
fn deps_set_wins_over_the_workspace_version() {
    let (h, _b) = exported_then_fresh();
    populate_three(&h, "v2");
    h.bit("tag");
    h.bit("export");
    let c = h.another_workspace("ws3", R);
    c.bit(&format!("import {R}/comp1 -x"));
    c.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(c.bitmap()["comp2"]["version"], "0.0.2", "{}", c.bitmap());
    c.bit(&format!("deps set comp1 @{R}/comp2@0.0.1"));
    let deps = dr_deps(&c, "comp1");
    let dep = deps
        .iter()
        .find(|d| d["id"] == format!("{R}/comp2@0.0.1"))
        .unwrap_or_else(|| panic!("no {R}/comp2@0.0.1 dep: {deps:?}"));
    assert_eq!(dep["version"], "0.0.1", "{dep}");
}

// ---------------------------------------------------------------- new dependent using exported dependency

/// dependencies › new dependent using exported dependency › should convert the flattened edge of itself to an id with
/// scope-name.
#[test]
fn flattened_edges_of_a_new_dependent_have_the_scope_name() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag comp2");
    h.bit("export");
    h.bit("tag");
    h.bit("export");
    let comp = h.json("cat-component comp1@latest");
    let edges_ref = comp["flattenedEdgesRef"]
        .as_str()
        .unwrap_or_else(|| panic!("no flattenedEdgesRef: {comp}"))
        .to_string();
    let out = h.bit(&format!("cat-object {edges_ref}"));
    let edges: Value = serde_json::from_str(&out[out.find(['[', '{']).unwrap()..]).unwrap();
    let first = &edges[0];
    if first.is_array() {
        assert_eq!(first[0], format!("{R}/comp1@0.0.1"), "{edges}");
    } else {
        assert_eq!(first["source"]["scope"], R, "{edges}");
    }
}

// ---------------------------------------------------------------- @bit-ignore

/// `populateComponentsTS(1)` + comp1/index.ts importing lodash + `add comp1`.
fn bit_ignore_setup() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export default () => 'comp1';");
    h.bit("add comp1");
    h.bit("link");
    h.write("comp1/index.ts", "import lodash from 'lodash';");
    h.run("add comp1"); // already tracked: legacy's `addComponent` again is a no-op
    h
}

const MISSING_PACKAGES: &str = "MissingPackagesDependenciesOnFs";

/// dependencies › ignoring a dependency using // @bit-ignore › without bit-ignore it should show an issue.
#[test]
fn without_bit_ignore_the_missing_package_is_an_issue() {
    let h = bit_ignore_setup();
    assert!(
        all_issues(&h).contains(&MISSING_PACKAGES.to_string()),
        "{}",
        h.status()
    );
}

/// … › with bit-ignore it should not show an issue.
#[test]
fn bit_ignore_hides_the_missing_package() {
    let h = bit_ignore_setup();
    h.status();
    h.write(
        "comp1/index.ts",
        "// @bit-ignore\nimport lodash from 'lodash';",
    );
    assert!(
        !all_issues(&h).contains(&MISSING_PACKAGES.to_string()),
        "{}",
        h.status()
    );
}

/// … › with bit-no-check it should ignore the entire file.
#[test]
fn bit_no_check_ignores_the_whole_file() {
    let h = bit_ignore_setup();
    h.status();
    h.write(
        "comp1/index.ts",
        "// @bit-no-check\nimport lodash from 'lodash';\nimport R from 'ramda';\n\nconst isPositive = require('is-positive');\n",
    );
    assert!(
        !all_issues(&h).contains(&MISSING_PACKAGES.to_string()),
        "{}",
        h.status()
    );
}

// ---------------------------------------------------------------- a file-dependency with a different extension

/// dependencies › a file-dependency exists with a different extension › should not show an issue of missing-files
/// because the file could exist later in the dist.
#[test]
fn file_dependency_with_another_extension_is_not_missing() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const foo = 'foo';");
    h.write("comp1/bar.cjs", "import { foo } from './index.js';");
    h.bit("add comp1");
    let issues = all_issues(&h);
    assert!(
        !issues.contains(&"MissingDependenciesOnFs".to_string()),
        "{}",
        h.status()
    );
}

// ---------------------------------------------------------------- dev files from env.jsonc

/// dependencies › changing files to be dev-files from env.jsonc › should clear all components caches and show the
/// dep as a dev-dep.
#[test]
fn env_jsonc_dev_patterns_turn_the_dep_into_a_dev_dep() {
    let h = Helper::with_remote(R);
    // `env.setEmptyEnv()`
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';",
    );
    h.bit("add empty-env");
    // `populateComponents(1, false)`
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.write(
        "app.js",
        "const comp1 = require('./comp1');\nconsole.log(comp1())",
    );
    h.write("comp1/some.content.tsx", "import lodash from 'lodash';");
    h.bit("envs set comp1 empty-env");
    h.bit("install lodash");
    h.bit("status"); // the comp is loaded and its deps are in the filesystem cache
    h.write(
        "empty-env/env.jsonc",
        &serde_json::to_string_pretty(&json!({ "patterns": { "contents": ["**/*.content.tsx"] } }))
            .unwrap(),
    );
    let deps = dr_deps(&h, "comp1");
    let lodash = deps
        .iter()
        .find(|d| d["id"] == "lodash")
        .unwrap_or_else(|| panic!("no lodash dep: {deps:?}"));
    assert_eq!(lodash["lifecycle"], "dev", "{lodash}");
}
