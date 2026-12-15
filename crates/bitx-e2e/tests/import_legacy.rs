//! Import, ported from Bit's `e2e/harmony/import-harmony.e2e.ts` ("import functionality on Harmony").
//!
//! Translation notes:
//! - Legacy's `NpmCiRegistry` (the components' packages installed from a local registry) is stood in for, as in
//!   recovery.rs, by the component packages written into `node_modules` (`package.json` with its `componentId`), and
//!   imports run with `-x`. `bit install <pkg>` from the registry = the policy entry written to workspace.jsonc plus
//!   the package in `node_modules`; `addFakeNpmPackage` = `node_modules/<name>/package.json`.
//! - `importComponent(x)` = `bit import <remote>/x`; `importAllComponents()` = `bit import` (no ids).
//! - `expectStatusToBeClean()` = every array of `status --json` empty, `componentsWithIssues` excepted (legacy's
//!   default).
//! - `remoteScopeWithDot` is reproduced only where it matters (the `{owner}`/`{scopeId}` placeholders): there the
//!   remote is `my-org.remote`.
//! - Wording-only assertions are rewritten as the behavior they report (versions in the local scope, files, .bitmap).

use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote-scope";

// ---------------------------------------------------------------------------------------------------------------
// helpers

/// A fresh workspace connected to the case's remotes, default scope `R` (`reInitWorkspace` + `addRemoteScope`).
fn fresh(h: &Helper, name: &str) -> Helper {
    h.another_workspace(name, R)
}

fn bitmap_names(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = h
        .bitmap()
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('_') && !k.starts_with('$'))
        .cloned()
        .collect();
    v.sort();
    v
}

/// The installed package of `scope/name@version` (what legacy's NpmCiRegistry install puts in `node_modules`).
fn component_package(h: &Helper, scope: &str, name: &str, version: &str) {
    let p = format!("@{scope}/{name}");
    h.write(
        &format!("node_modules/{p}/package.json"),
        &format!(r#"{{"name": "{p}", "version": "{version}", "main": "index.js", "componentId": {{"scope": "{scope}", "name": "{name}", "version": "{version}"}}}}"#),
    );
    h.write(
        &format!("node_modules/{p}/index.js"),
        "module.exports = () => 'from the package';",
    );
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

/// `expectStatusToBeClean()`: every status array empty, except componentsWithIssues.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if k == "componentsWithIssues" || k == "currentLaneId" || k == "forkedLaneId" {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status.{k} should be empty: {s}");
        }
    }
}

/// `//` and `/* */` comments and trailing commas out of JSONC (not inside strings).
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars, mut in_str) = (String::new(), s.chars().peekable(), false);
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
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for n in chars.by_ref() {
                if n == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = ' ';
            for n in chars.by_ref() {
                if prev == '*' && n == '/' {
                    break;
                }
                prev = n;
            }
        } else {
            out.push(c);
        }
    }
    let re: Vec<char> = out.chars().collect();
    let mut cleaned = String::new();
    for (i, c) in re.iter().enumerate() {
        if *c == ','
            && matches!(
                re[i + 1..].iter().find(|c| !c.is_whitespace()),
                Some('}') | Some(']')
            )
        {
            continue;
        }
        cleaned.push(*c);
    }
    cleaned
}

fn read_ws_jsonc(h: &Helper) -> Value {
    let text = h.read("workspace.jsonc");
    serde_json::from_str(&text)
        .unwrap_or_else(|_| serde_json::from_str(&strip_jsonc(&text)).expect("workspace.jsonc"))
}

fn write_ws_jsonc(h: &Helper, v: &Value) {
    h.write("workspace.jsonc", &serde_json::to_string_pretty(v).unwrap());
}

/// `workspaceJsonc.setComponentsDir(dir)`.
fn set_default_directory(h: &Helper, dir: &str) {
    let mut v = read_ws_jsonc(h);
    v["teambit.workspace/workspace"]["defaultDirectory"] = Value::String(dir.into());
    write_ws_jsonc(h, &v);
}

/// `workspaceJsonc.addPolicyToDependencyResolver({ dependencies })`.
fn add_policy_deps(h: &Helper, deps: &[(&str, &str)]) {
    let mut v = read_ws_jsonc(h);
    let dr = &mut v["teambit.dependencies/dependency-resolver"];
    if !dr.is_object() {
        *dr = json!({});
    }
    if !dr["policy"].is_object() {
        dr["policy"] = json!({});
    }
    if !dr["policy"]["dependencies"].is_object() {
        dr["policy"]["dependencies"] = json!({});
    }
    for (name, ver) in deps {
        dr["policy"]["dependencies"][*name] = Value::String(ver.to_string());
    }
    write_ws_jsonc(h, &v);
}

/// `workspaceJsonc.getPolicyFromDependencyResolver().dependencies` (an empty object when absent).
fn policy_deps(h: &Helper) -> Value {
    let d = read_ws_jsonc(h)["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]
        .clone();
    if d.is_null() {
        json!({})
    } else {
        d
    }
}

/// `bit cat-component <id>` (of the scope directory `scope`, else the workspace's local scope).
fn cat_component(h: &Helper, id: &str, scope: Option<&Path>) -> Value {
    let line = match scope {
        Some(s) => format!("cat-component {id} --scope {}", s.display()),
        None => format!("cat-component {id}"),
    };
    let out = h.bit(&line);
    serde_json::from_str(&out[out.find('{').unwrap()..])
        .unwrap_or_else(|e| panic!("{line}: {e}\n{out}"))
}

fn copy_dir(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    let ok = std::process::Command::new(posix_tool("cp"))
        .arg("-R")
        .arg(from)
        .arg(to)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -R {} {}", from.display(), to.display());
}

/// comp1 -> comp2 -> … compN in `R`, tagged and exported.
fn exported_chain(count: usize) -> Helper {
    let a = Helper::with_remote(R);
    a.populate_in(R, count);
    a.bit("tag");
    a.bit("export");
    a
}

/// `populateComponents(1, undefined, suffix)`: comp1's file rewritten with a suffix (a modification).
fn rewrite_comp1(h: &Helper, file: &str, suffix: &str) {
    h.write(file, &format!("module.exports = () => 'comp1{suffix}';"));
}

// ---------------------------------------------------------------------------------------------------------------
// workspace with TS components › tag and export (NpmCiRegistry; stood in by packages in node_modules)

/// tag and export › installing dependencies as packages, requiring them and then running build-one-graph › the scope
/// should have the dependencies and the flattened dependencies.
#[test]
#[ignore = "bitx missing: `bit insights` (legacy's build-one-graph fetches a required component package's id and flattened deps into the scope)"]
fn installed_packages_build_one_graph_fills_the_scope() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    for n in 1..=3 {
        component_package(&b, R, &format!("comp{n}"), "0.0.1");
    }
    b.write(
        "bar/app.js",
        &format!("const comp1 = require('@{R}/comp1');\nconsole.log(comp1())"),
    );
    b.bit("add bar");
    b.bit("insights");
    for n in 1..=3 {
        cat_component(&b, &format!("{R}/comp{n}"), None);
    }
}

/// The three exported components and comp1 imported into a fresh workspace whose `node_modules` has comp2/comp3.
fn imported_comp1_with_packages() -> (Helper, Helper) {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    component_package(&b, R, "comp2", "0.0.1");
    component_package(&b, R, "comp3", "0.0.1");
    b.bit(&format!("import {R}/comp1 -x"));
    (a, b)
}

/// tag and export › importing the components › should not save the dependencies as components.
#[test]
fn importing_does_not_save_the_dependencies_as_components() {
    let (_a, b) = imported_comp1_with_packages();
    let bm = b.bitmap();
    assert_eq!(bm["comp1"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["comp1"]["scope"], R, "{bm}");
    assert_eq!(bitmap_names(&b), vec!["comp1".to_string()]);
}

/// tag and export › importing the components › bit status should be clean with no errors.
#[test]
fn importing_leaves_the_status_clean() {
    let (_a, b) = imported_comp1_with_packages();
    assert_status_clean(&b);
}

/// tag and export › installing a component as a package and then importing it directly › should remove the package
/// from workspace.jsonc. (Legacy's `removeFromWorkspaceConfig` runs after every import that writes components,
/// installing or not.)
#[test]
fn importing_an_installed_package_removes_it_from_the_policy() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    let pkg = format!("@{R}/comp1");
    add_policy_deps(&b, &[(&pkg, "^0.0.1")]);
    for n in 1..=3 {
        component_package(&b, R, &format!("comp{n}"), "0.0.1");
    }
    assert!(policy_deps(&b).get(&pkg).is_some());
    b.bit(&format!("import {R}/comp1 -x"));
    let deps = policy_deps(&b);
    assert!(deps.as_object().unwrap().is_empty(), "{deps}");
}

/// tag and export › importing a component, modify it and then importing its dependent › should not throw an error
/// asking to use --override flag.
#[test]
fn importing_a_dependent_of_a_modified_component_succeeds() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    component_package(&b, R, "comp3", "0.0.1");
    b.bit(&format!("import {R}/comp2 -x"));
    let file = format!("{R}/comp2/index.js");
    let modified = format!("{}\n// modified", b.read(&file));
    b.write(&file, &modified);
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(
        bitmap_names(&b),
        vec!["comp1".to_string(), "comp2".to_string()]
    );
    assert_eq!(
        b.read(&file),
        modified,
        "the modified dependency is left alone"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// tag, export, clean scope objects, tag and export

/// tag, export, clean scope objects, tag and export › should export with no errors about missing artifacts (pkg file)
/// from the first tag.
#[test]
fn export_after_a_lost_local_scope_and_import_all() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    // mimicGitCloneLocalProjectHarmony: .bit and node_modules gone, `bit init`
    fs::remove_dir_all(h.path(".bit")).unwrap();
    let _ = fs::remove_dir_all(h.path("node_modules"));
    h.bit("init");
    h.remote(R);
    h.bit("import");
    rewrite_comp1(&h, "comp1/index.js", " v2");
    h.bit("tag");
    h.bit("export");
    assert_eq!(h.listed(&format!("{R}/comp1"))["localVersion"], "0.0.2");
    let remote = h.root.join(R);
    let model = cat_component(&h, &format!("{R}/comp1"), Some(&remote));
    assert!(model["versions"].get("0.0.2").is_some(), "{model}");
}

// ---------------------------------------------------------------------------------------------------------------
// import delta (bit import without ids) when local is behind

/// import delta (bit import without ids) when local is behind › should not fetch existing versions, only the missing
/// (legacy asserts the output counts "1 new version(s) available, latest 0.0.3"; here: 0.0.3 reaches the local scope
/// and the workspace's version is kept).
#[test]
fn import_without_ids_fetches_the_missing_version() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    rewrite_comp1(&h, "comp1/index.js", " v2");
    h.bit("tag");
    h.bit("export");
    h.bit("import");
    let backup = h.root.join("after-first-export");
    copy_dir(&h.ws, &backup);
    rewrite_comp1(&h, "comp1/index.js", " v3");
    h.bit("tag");
    h.bit("export");
    let bitmap = h.read(".bitmap");
    copy_dir(&backup, &h.ws);
    h.write(".bitmap", &bitmap);
    let before = cat_component(&h, &format!("{R}/comp1"), None);
    assert!(before["versions"].get("0.0.3").is_none(), "{before}");
    h.bit("import");
    let after = cat_component(&h, &format!("{R}/comp1"), None);
    for v in ["0.0.1", "0.0.2", "0.0.3"] {
        assert!(after["versions"].get(v).is_some(), "{v}: {after}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// import into a non-empty directory that is not tracked in .bitmap (with --write-to-empty-dir)

/// comp1 imported, then dropped from .bitmap with its files kept: the default directory is non-empty, untracked.
fn untracked_default_dir() -> (Helper, Helper, String) {
    let a = exported_chain(1);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp1 -x"));
    let mut bm = b.bitmap();
    let dir = bm["comp1"]["rootDir"].as_str().unwrap().to_string();
    bm.as_object_mut().unwrap().remove("comp1");
    b.write(".bitmap", &serde_json::to_string_pretty(&bm).unwrap());
    (a, b, dir)
}

/// --write-to-empty-dir › without the flag › should throw an error about the directory not being empty.
#[test]
fn a_non_empty_untracked_directory_refuses_the_import() {
    let (_a, b, dir) = untracked_default_dir();
    let before = b.read(&format!("{dir}/index.js"));
    b.fails(&format!("import {R}/comp1 -x"));
    assert!(b.bitmap().get("comp1").is_none());
    assert_eq!(b.read(&format!("{dir}/index.js")), before);
}

/// --write-to-empty-dir › combined with --override › should throw an error that the two flags cannot be used together.
#[test]
fn write_to_empty_dir_with_override_fails() {
    let (_a, b, _dir) = untracked_default_dir();
    let out = b.fails(&format!(
        "import {R}/comp1 -x --write-to-empty-dir --override"
    ));
    assert!(
        out.contains("--override") && out.contains("--write-to-empty-dir"),
        "{out}"
    );
    assert!(b.bitmap().get("comp1").is_none());
}

/// --write-to-empty-dir › combined with --path › should throw an error that the two flags cannot be used together.
#[test]
fn write_to_empty_dir_with_path_fails() {
    let (_a, b, _dir) = untracked_default_dir();
    let out = b.fails(&format!(
        "import {R}/comp1 -x --write-to-empty-dir --path some-dir"
    ));
    assert!(
        out.contains("--path") && out.contains("--write-to-empty-dir"),
        "{out}"
    );
    assert!(!b.path("some-dir").exists());
}

/// --write-to-empty-dir › with --write-to-empty-dir flag › should import the component successfully; should import
/// into an incremented empty dir; should leave the original directory untouched.
#[test]
fn write_to_empty_dir_imports_into_an_incremented_dir() {
    let (_a, b, dir) = untracked_default_dir();
    b.bit(&format!("import {R}/comp1 -x --write-to-empty-dir"));
    assert_eq!(b.bitmap()["comp1"]["rootDir"], format!("{dir}_1"));
    assert!(
        fs::read_dir(b.path(&dir)).unwrap().next().is_some(),
        "the original directory is untouched"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// multiple components some are directory of others

/// `foo` and `foo/bar` exported; a fresh workspace.
fn nested_components() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.write("foo/index.js", "");
    a.write("bar/index.js", "");
    a.bit("add foo");
    a.bit("add bar -n foo");
    a.bit("tag");
    a.bit("export");
    let b = fresh(&a, "ws2");
    (a, b)
}

/// multiple components some are directory of others › import them all at the same time › should change the parent
/// directory path and add _1 to the path. (Legacy's `<scope>/*` is the regex `.*`: it matches `foo/bar` too.)
#[test]
fn nested_components_imported_together() {
    let (_a, b) = nested_components();
    b.bit(&format!("import {R}/* -x"));
    assert_eq!(
        bitmap_names(&b),
        vec!["foo".to_string(), "foo/bar".to_string()]
    );
    assert!(b.path(&format!("{R}/foo_1")).is_dir());
    assert!(b.path(&format!("{R}/foo")).is_dir());
    // the parent moves, the child keeps its default dir - whichever is written first (fixDirsIfNested)
    assert_eq!(b.bitmap()["foo"]["rootDir"], format!("{R}/foo_1"));
    assert_eq!(b.bitmap()["foo/bar"]["rootDir"], format!("{R}/foo/bar"));
}

/// multiple components some are directory of others › import them all at the same time, with `<scope>/**` (not a
/// legacy `it`: the placement half of the case above, with the pattern bitx matches nested names with).
#[test]
fn nested_components_imported_together_double_star() {
    let (_a, b) = nested_components();
    b.bit(&format!("import {R}/** -x"));
    assert_eq!(
        bitmap_names(&b),
        vec!["foo".to_string(), "foo/bar".to_string()]
    );
    assert!(b.path(&format!("{R}/foo_1")).is_dir());
    assert!(b.path(&format!("{R}/foo")).is_dir());
    // the parent moves, the child keeps its default dir - whichever is written first (fixDirsIfNested)
    assert_eq!(b.bitmap()["foo"]["rootDir"], format!("{R}/foo_1"));
    assert_eq!(b.bitmap()["foo/bar"]["rootDir"], format!("{R}/foo/bar"));
}

/// multiple components some are directory of others › import the parent dir first and then the child › should not
/// throw when importing the child and should increment its base-path and preserve the suffix.
#[test]
fn nested_components_parent_first_then_child() {
    let (_a, b) = nested_components();
    b.bit(&format!("import {R}/foo -x"));
    b.bit(&format!("import {R}/foo/bar -x"));
    assert!(b.path(&format!("{R}/foo_1/bar")).is_dir());
    assert_eq!(b.bitmap()["foo/bar"]["rootDir"], format!("{R}/foo_1/bar"));
}

/// multiple components some are directory of others › import the child dir first and then the parent › should not
/// throw when importing the parent and should increment the path.
#[test]
fn nested_components_child_first_then_parent() {
    let (_a, b) = nested_components();
    b.bit(&format!("import {R}/foo/bar -x"));
    b.bit(&format!("import {R}/foo --override -x"));
    assert!(b.path(&format!("{R}/foo_1")).is_dir());
    assert_eq!(b.bitmap()["foo"]["rootDir"], format!("{R}/foo_1"));
}

// ---------------------------------------------------------------------------------------------------------------
// import and install components with pre-release versions (NpmCiRegistry; stood in)

fn imported_prerelease() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.populate_in(R, 3);
    a.bit("tag --increment prerelease --prerelease-id beta");
    a.bit("export");
    let b = fresh(&a, "ws2");
    component_package(&b, R, "comp2", "0.0.1-beta.0");
    component_package(&b, R, "comp3", "0.0.1-beta.0");
    b.bit(&format!("import {R}/comp1 -x"));
    (a, b)
}

/// pre-release versions › importing the components › should import the component with the pre-release correctly.
#[test]
fn a_prerelease_version_is_imported() {
    let (_a, b) = imported_prerelease();
    let bm = b.bitmap();
    assert_eq!(bm["comp1"]["version"], "0.0.1-beta.0", "{bm}");
    assert_eq!(bm["comp1"]["scope"], R, "{bm}");
}

/// pre-release versions › importing the components › bit status should be clean with no errors.
#[test]
fn a_prerelease_import_leaves_the_status_clean() {
    let (_a, b) = imported_prerelease();
    assert_status_clean(&b);
}

// ---------------------------------------------------------------------------------------------------------------
// controlling where the component is written (defaultDirectory placeholders and --path)

/// A dotted remote (`remoteScopeWithDot`): owner `my-org`, scope `remote`.
const DOTTED: &str = "my-org.remote";

fn exported_to_dotted() -> (Helper, Helper) {
    let a = Helper::with_remote(DOTTED);
    a.write("comp1/index.js", "module.exports = () => 'comp1';");
    a.bit("add comp1");
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", DOTTED);
    (a, b)
}

/// defaultDirectory placeholders › should import with no errors when defaultDirectory has "{owner}" placeholder.
#[test]
fn the_owner_placeholder_places_the_component() {
    let (_a, b) = exported_to_dotted();
    set_default_directory(&b, "{owner}/{name}");
    b.bit(&format!("import {DOTTED}/comp1 -x"));
    assert_eq!(b.bitmap()["comp1"]["rootDir"], "my-org/comp1");
    assert!(b.path("my-org/comp1/index.js").is_file());
}

/// defaultDirectory placeholders › should import with no errors when defaultDirectory has "{scope-id}" placeholder.
#[test]
fn the_scope_id_placeholder_places_the_component() {
    let (_a, b) = exported_to_dotted();
    set_default_directory(&b, "{scopeId}/{name}");
    b.bit(&format!("import {DOTTED}/comp1 -x"));
    assert_eq!(b.bitmap()["comp1"]["rootDir"], format!("{DOTTED}/comp1"));
    assert!(b.path(&format!("{DOTTED}/comp1/index.js")).is_file());
}

// ---------------------------------------------------------------------------------------------------------------
// importing a component with @types dependency when current workspace does not have it

/// `bar` (bar/foo.ts importing cors) with `cors` and `@types/cors` installed (stood in), tagged, exported, and
/// imported into a fresh workspace.
fn imported_with_types() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.write("bar/foo.ts", "import cors from 'cors'; console.log(cors);");
    a.bit("add bar");
    add_policy_deps(&a, &[("cors", "^2.8.5"), ("@types/cors", "^2.8.10")]);
    fake_npm_package(&a, "cors", "2.8.5");
    fake_npm_package(&a, "@types/cors", "2.8.10");
    let show = a.json("show bar");
    assert_eq!(
        dev_package(&show, "@types/cors").as_deref(),
        Some("^2.8.10"),
        "{show}"
    );
    a.bit("tag");
    a.bit("export");
    let b = fresh(&a, "ws2");
    fake_npm_package(&b, "cors", "2.8.5");
    fake_npm_package(&b, "@types/cors", "2.8.10");
    b.bit(&format!("import {R}/bar -x"));
    (a, b)
}

/// The version of `name` among `show --json`'s dev package dependencies (the "dependencies" section, lifecycle dev,
/// a package).
fn dev_package(show: &Value, name: &str) -> Option<String> {
    let deps = show
        .as_array()?
        .iter()
        .find(|s| s["title"] == "dependencies")?["json"]
        .as_array()?
        .clone();
    deps.iter()
        .find(|d| d["id"] == name && d["lifecycle"] == "dev" && d["__type"] == "package")
        .and_then(|d| d["version"].as_str().map(String::from))
}

/// @types dependency › bit status should not show it as modified.
#[test]
fn an_imported_component_with_types_is_not_modified() {
    let (_a, b) = imported_with_types();
    assert_status_clean(&b);
}

/// @types dependency › bit show should show the typed dependency.
#[test]
fn an_imported_component_keeps_its_types_dependency() {
    let (_a, b) = imported_with_types();
    let show = b.json("show bar");
    assert_eq!(
        dev_package(&show, "@types/cors").as_deref(),
        Some("^2.8.10"),
        "{show}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// with --track-only flag

/// with --track-only flag › should only add the entries to the .bitmap without writing files.
#[test]
fn track_only_adds_bitmap_entries_without_writing_files() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    let empty = b.read(".bitmap");
    b.bit(&format!("import {R}/** -x"));
    b.write(&format!("{R}/comp1/file"), "hello");
    b.write(".bitmap", &empty);
    b.bit(&format!("import {R}/** -x --track-only"));
    assert!(b.bitmap().get("comp1").is_some());
    assert_eq!(b.read(&format!("{R}/comp1/file")), "hello");
}

// ---------------------------------------------------------------------------------------------------------------
// import with deps having different versions than workspace.jsonc

/// comp1 (requiring lodash.get, policy `^4.4.2`) exported.
fn exported_with_lodash() -> Helper {
    let a = Helper::with_remote(R);
    a.populate_in(R, 1);
    a.write(
        "comp1/foo.js",
        "const get = require('lodash.get'); console.log(get);",
    );
    add_policy_deps(&a, &[("lodash.get", "^4.4.2")]);
    fake_npm_package(&a, "lodash.get", "4.4.2");
    a.bit("tag");
    a.bit("export");
    a
}

/// `initWsWithVer(ver)`: a fresh workspace with lodash.get at `ver` in its policy, comp1 imported with -x.
fn init_ws_with_ver(a: &Helper, name: &str, ver: &str) -> Helper {
    let b = fresh(a, name);
    add_policy_deps(&b, &[("lodash.get", ver)]);
    fake_npm_package(&b, "lodash.get", &ver.replace(['^', '~'], ""));
    b.bit(&format!("import {R}/comp1 -x"));
    b
}

/// deps having different versions › if the ws has a lower range, it should update workspace.jsonc with the new range.
/// (Legacy's component writer runs `updateDepsInWorkspaceConfig` on import, -x or not.)
#[test]
fn a_lower_workspace_range_is_updated() {
    let a = exported_with_lodash();
    let b = init_ws_with_ver(&a, "ws2", "^4.4.1");
    assert_eq!(policy_deps(&b)["lodash.get"], "^4.4.2");
}

/// deps having different versions › if the ws has a higher range, it should not update.
#[test]
fn a_higher_workspace_range_is_kept() {
    let a = exported_with_lodash();
    let b = init_ws_with_ver(&a, "ws2", "^4.4.3");
    assert_eq!(policy_deps(&b)["lodash.get"], "^4.4.3");
}

/// deps having different versions › if the ws has a lower exact version, it should write a conflict.
#[test]
fn a_lower_exact_workspace_version_writes_a_conflict() {
    let a = exported_with_lodash();
    let b = init_ws_with_ver(&a, "ws2", "4.4.1");
    let raw = b.read("workspace.jsonc");
    assert!(raw.contains("<<<<<<< ours"), "{raw}");
    assert!(raw.contains(r#""lodash.get": "4.4.1""#), "{raw}");
    assert!(raw.contains(r#""lodash.get": "^4.4.2""#), "{raw}");
    assert!(raw.contains(">>>>>>> theirs"), "{raw}");
}

// ---------------------------------------------------------------------------------------------------------------
// import with --dependents

/// comp1 -> comp2 -> comp3 -> comp4; comp1 -> comp-a -> comp4; comp1 -> comp-a2 -> comp3; comp1 -> comp-b. comp1
/// imported into a fresh workspace.
fn dependents_graph() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.populate_in(R, 4);
    a.write("comp-a/index.js", &format!("require('@{R}/comp4');"));
    a.write("comp-a2/index.js", &format!("require('@{R}/comp3');"));
    a.write("comp-b/index.js", "");
    a.bit("add comp-a");
    a.bit("add comp-b");
    a.bit("add comp-a2");
    a.bit("link");
    let c1 = a.read("comp1/index.js");
    a.write(
        "comp1/index.js",
        &format!(
            "{c1}\nrequire('@{R}/comp-a');\nrequire('@{R}/comp-a2');\nrequire('@{R}/comp-b');"
        ),
    );
    a.bit("tag");
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp1 -x"));
    (a, b)
}

/// import with --dependents › without "through" should import all graphs between the given component and the workspace.
#[test]
fn dependents_imports_every_graph_to_the_workspace() {
    let (_a, b) = dependents_graph();
    b.bit(&format!("import {R}/comp4 --dependents -x --silent"));
    let names = bitmap_names(&b);
    for n in ["comp2", "comp3", "comp4", "comp-a", "comp-a2"] {
        assert!(names.contains(&n.to_string()), "{n}: {names:?}");
    }
    assert!(!names.contains(&"comp-b".to_string()), "{names:?}");
}

/// import with --dependents › with --dependents-via should limit to graph traversing through the given id.
#[test]
fn dependents_via_limits_the_graph() {
    let (_a, b) = dependents_graph();
    b.bit(&format!(
        "import {R}/comp4 --dependents-via {R}/comp2 -x --silent"
    ));
    let names = bitmap_names(&b);
    for n in ["comp2", "comp3", "comp4"] {
        assert!(names.contains(&n.to_string()), "{n}: {names:?}");
    }
    for n in ["comp-a", "comp-b"] {
        assert!(!names.contains(&n.to_string()), "{n}: {names:?}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// import when component.json has a local env

/// import when component.json has a local env › should not modified the component.json of the other component to add
/// invalid env info.
#[test]
#[ignore = "bitx missing: `bit eject-conf`, and a workspace env declared by the `teambit.envs/env` variant (`env set comp1 node-env` refuses it)"]
fn a_local_env_in_component_json_is_kept_without_a_version() {
    let h = Helper::with_remote(R);
    // setCustomEnv('node-env'): legacy's fixture env component
    h.write("node-env/index.ts", "import { NodeEnv } from './node-env.extension';\n\nexport default NodeEnv;\nexport { NodeEnv };\n");
    h.write(
        "node-env/node-env.extension.ts",
        "import { EnvsMain, EnvsAspect } from '@teambit/envs';\nimport { NodeMain, NodeAspect } from '@teambit/node';\n\nexport class NodeEnv {\n  constructor(private node: NodeMain) {}\n  static dependencies: any = [EnvsAspect, NodeAspect];\n  static async provider([envs, node]: [EnvsMain, NodeMain]) {\n    const nodeEnv = node.compose([]);\n    envs.registerEnv(nodeEnv);\n    return new NodeEnv(node);\n  }\n}\n",
    );
    h.bit("add node-env");
    // addExtensionToVariant('node-env', 'teambit.envs/env')
    let mut ws = read_ws_jsonc(&h);
    ws["node-env"] = json!({ "teambit.envs/env": {} });
    write_ws_jsonc(&h, &ws);
    h.populate_in(R, 1);
    h.bit("env set comp1 node-env");
    h.bit("eject-conf comp1");
    h.bit("tag");
    h.bit("export");
    h.bit(&format!("import {R}/comp1 -x"));
    let full = format!("{R}/node-env");
    let cj: Value = serde_json::from_str(&h.read("comp1/component.json")).unwrap();
    assert!(cj["extensions"].get(&full).is_some(), "{cj}");
    assert!(
        cj["extensions"].get(format!("{full}@0.0.1")).is_none(),
        "{cj}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// flattened dependencies saved in a separate object (FLATTENED_DEPS_IN_SOURCE)

/// `bit <line>` with `BIT_FEATURES=<features>` (legacy's `setFeatures`).
fn bit_with_features(h: &Helper, line: &str, features: &str) {
    let out = std::process::Command::new(bin())
        .current_dir(&h.ws)
        .args(line.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BIT_FEATURES", features)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bit {line}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn flattened_in_source() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.populate_in(R, 3);
    bit_with_features(&a, "tag", "flattened-deps-in-source");
    bit_with_features(&a, "export", "flattened-deps-in-source");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp1 -x --fetch-deps"));
    (a, b)
}

/// flattened dependencies saved in a separate object › the remote should have only the ref to the flattened
/// dependencies in the Version.
#[test]
#[ignore = "bitx missing: the flattened-deps-in-source feature (flattenedDependenciesRef written on tag)"]
fn flattened_deps_the_remote_version_has_only_the_ref() {
    let (a, b) = flattened_in_source();
    let remote = a.root.join(R);
    let model = cat_component(&b, &format!("{R}/comp1"), Some(&remote));
    let hash = model["versions"]["0.0.1"].as_str().unwrap().to_string();
    let v = cat_object(&b, &hash, Some(&remote));
    assert!(v.get("flattenedDependenciesRef").is_some(), "{v}");
    assert!(v.get("flattenedDependencies").is_none(), "{v}");
}

/// flattened dependencies saved in a separate object › should import the object with the flattened dependencies.
#[test]
#[ignore = "bitx missing: the flattened-deps-in-source feature (flattenedDependenciesRef written on tag)"]
fn flattened_deps_the_object_is_imported() {
    let (_a, b) = flattened_in_source();
    let model = cat_component(&b, &format!("{R}/comp1"), None);
    let v = cat_object(&b, model["versions"]["0.0.1"].as_str().unwrap(), None);
    let r = v["flattenedDependenciesRef"]
        .as_str()
        .expect("flattenedDependenciesRef")
        .to_string();
    let flat = cat_object(&b, &r, None).to_string();
    assert!(flat.contains("comp2") && flat.contains("comp3"), "{flat}");
}

/// flattened dependencies saved in a separate object › should import the flattened dependencies into the scope.
#[test]
fn flattened_deps_are_imported_into_the_scope() {
    let (_a, b) = flattened_in_source();
    cat_component(&b, &format!("{R}/comp2"), None);
    cat_component(&b, &format!("{R}/comp3"), None);
}

/// `bit cat-object <hash>` parsed.
fn cat_object(h: &Helper, hash: &str, scope: Option<&Path>) -> Value {
    let line = match scope {
        Some(s) => format!("cat-object {hash} --scope {}", s.display()),
        None => format!("cat-object {hash}"),
    };
    let out = h.bit(&line);
    let start = out.find(['{', '[']).unwrap_or(0);
    serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("{line}: {e}\n{out}"))
}
