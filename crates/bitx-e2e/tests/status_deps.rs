//! Status, diff, dependency detection, auto-tagging and dependency functionalities: Bit's e2e scenarios
//! (`e2e/harmony/status-harmony.e2e.ts`, `e2e/commands/diff.e2e.ts`, `e2e/flows/*`, `e2e/functionalities/*`), as ported
//! in teambit/bit#10813 (`native/cli/tests/e2e`), rewritten to assert on behavior.

use crate::common;

use common::*;
use std::fs;

// ---------------------------------------------------------------------------------------------------------------
// helpers

/// The ids in a status section: strings, or objects with an `id`.
fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.as_str()
                .map(str::to_string)
                .or_else(|| e["id"].as_str().map(str::to_string))
        })
        .collect()
}

fn has_id(v: &Value, id: &str) -> bool {
    ids(v)
        .iter()
        .any(|i| i == id || i.starts_with(&format!("{id}@")))
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

/// The issue types `status --json` shows for `id`.
fn issues_of(status: &Value, id: &str) -> Vec<String> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["id"]
                .as_str()
                .is_some_and(|i| i == id || i.starts_with(&format!("{id}@")))
        })
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// The data of one issue of `id`.
fn issue_data(status: &Value, id: &str, kind: &str) -> Value {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["id"].as_str().is_some_and(|i| i == id))
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .find(|i| i["type"] == kind)
        .map(|i| i["data"].clone())
        .unwrap_or(Value::Null)
}

/// Every issue type in the workspace.
fn all_issues(status: &Value) -> Vec<String> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// `expectStatusToBeClean`: nothing new, modified, staged, with issues…
fn assert_clean(status: &Value) {
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "outdatedComponents",
        "mergePendingComponents",
    ] {
        assert_eq!(len(&status[key]), 0, "{key} not empty: {status}");
    }
    // e2e workspaces are compiled; these aren't: MissingDists (not a blocker) is expected
    assert!(blocking_issues(status).is_empty(), "issues: {status}");
}

/// The blocking issue types in the workspace.
fn blocking_issues(status: &Value) -> Vec<String> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter(|i| i["isTagBlocker"] != false)
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// The Version object of `id@version` (the model's `versions` → `cat-object`).
fn version_obj(h: &Helper, id: &str, version: &str) -> Value {
    let comp = h.json_plain(&format!("cat-component {id}"));
    let hash = if version == "latest" {
        comp["head"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| panic!("no head: {comp}"))
    } else {
        comp["versions"][version]
            .as_str()
            .unwrap_or_else(|| panic!("{id}@{version} not in {comp}"))
            .to_string()
    };
    h.json_plain(&format!("cat-object {hash}"))
}

/// The ids (`name@version`) of a Version's `dependencies`/`devDependencies`.
fn dep_ids(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{}@{}",
                d["id"]["name"].as_str().unwrap_or_default(),
                d["id"]["version"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// `name@version` of a Version's `flattenedDependencies`.
fn flat_ids(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{}@{}",
                d["name"].as_str().unwrap_or_default(),
                d["version"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// `bit show <id> --json`: one fragment by title.
fn show_fragment(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

/// The component dependencies (`id` without version) `show` lists for a component.
fn shown_component_deps(h: &Helper, id: &str) -> Vec<Value> {
    show_fragment(h, id, "dependencies")
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d["__type"] == "component")
        .collect()
}

/// The package dependencies `show` lists with a lifecycle: name → version.
fn shown_packages(h: &Helper, id: &str, lifecycle: &str) -> serde_json::Map<String, Value> {
    show_fragment(h, id, "dependencies")
        .as_array()
        .cloned()
        .unwrap_or_default()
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

/// `npmAddFakePackage`: `node_modules/<name>` with a package.json and an index.js.
fn fake_package(h: &Helper, name: &str, version: &str) {
    h.write(
        &format!("node_modules/{name}/package.json"),
        &format!(r#"{{"name": "{name}", "version": "{version}", "main": "index.js"}}"#),
    );
    h.write(
        &format!("node_modules/{name}/index.js"),
        "module.exports = {};",
    );
}

/// JSONC without comments (outside strings).
fn strip_jsonc(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    let s = strip_jsonc(&h.read("workspace.jsonc"));
    // trailing commas left behind by comments
    let s = s.replace(",\n    ]", "\n    ]");
    serde_json::from_str(&s).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn update_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `addExtensionToVariant(variant, dependency-resolver, { policy })`.
fn set_policy_to_variant(h: &Helper, variant: &str, policy: Value) {
    update_workspace_jsonc(h, |ws| {
        ws["teambit.workspace/variants"][variant]["teambit.dependencies/dependency-resolver"] =
            json!({ "policy": policy });
    });
}

fn write_bitmap(h: &Helper, v: &Value) {
    h.write(".bitmap", &serde_json::to_string_pretty(v).unwrap());
}

/// A copy of the workspace directory (`cloneWorkspace`), restored by [`restore_ws`].
fn clone_ws(h: &Helper, name: &str) -> std::path::PathBuf {
    let dst = h.root.join(format!("clone-{name}"));
    let _ = fs::remove_dir_all(&dst);
    copy_dir(&h.ws, &dst);
    dst
}

fn restore_ws(h: &Helper, from: &std::path::Path) {
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(from, &h.ws);
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        let ft = e.file_type().unwrap();
        if ft.is_symlink() {
            let target = fs::read_link(&p).unwrap();
            symlink(target, &t).unwrap();
        } else if ft.is_dir() {
            copy_dir(&p, &t);
        } else {
            fs::copy(&p, &t).unwrap();
        }
    }
}

trait PlainJson {
    /// `bit <line>` whose output is JSON (no `--json` flag).
    fn json_plain(&self, line: &str) -> Value;
}

impl PlainJson for Helper {
    fn json_plain(&self, line: &str) -> Value {
        let out = self.bit(line);
        let start = out.find(['[', '{']).unwrap_or(0);
        serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
    }
}

/// `populateComponents(count, true, additionalStr)`: like `Helper::populate`, the files' text with `extra`.
fn populate_with(h: &Helper, count: usize, extra: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{extra}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@my-scope/comp{next}');\nmodule.exports = () => 'comp{i}{extra} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/harmony/status-harmony.e2e.ts

/// The standard root aspects allow status and diff (a new component: status new, diff all added).
#[test]
fn a_new_component_is_new_and_its_diff_adds_everything() {
    let h = Helper::new();
    h.bar_foo();
    let status = h.status();
    assert_eq!(ids(&status["newComponents"]), vec!["my-scope/bar/foo"]);
    let diff = h.bit("diff bar/foo");
    assert!(diff.contains(&format!("+{FOO_FIXTURE}")), "{diff}");
}

/// package dir is deleted from node-modules › should show an issue of missing-links-from-node-modules-to-src
#[test]
fn a_deleted_package_dir_is_a_missing_link() {
    let h = Helper::new();
    h.populate(1);
    assert!(!all_issues(&h.status()).contains(&"MissingLinksFromNodeModulesToSrc".into()));
    h.remove("node_modules/@my-scope/comp1");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/comp1").contains(&"MissingLinksFromNodeModulesToSrc".into()),
        "{status}"
    );
}

/// components that are both: new and auto-tag-pending › should be shown in the newComponents section only
#[test]
fn new_components_are_not_auto_tag_pending() {
    let h = Helper::new();
    h.populate(3);
    h.bit("tag comp3");
    populate_with(&h, 3, "v2");
    let status = h.status();
    assert_eq!(len(&status["autoTagPendingComponents"]), 0, "{status}");
    assert_eq!(len(&status["newComponents"]), 2, "{status}");
    assert!(
        has_id(&status["modifiedComponents"], "my-scope/comp3"),
        "{status}"
    );
}

/// dynamic import › status should not show the component as missing packages
#[test]
fn a_dynamic_import_is_not_a_missing_package() {
    let h = Helper::new();
    h.write("bar/foo.js", r#"const a = "./b"; import(a); require(a);"#);
    h.bit("add bar -i bar/foo");
    let status = h.status();
    // (never compiled: MissingDists only)
    assert_eq!(
        all_issues(&status),
        vec!["MissingDists".to_string()],
        "{status}"
    );
}

/// main filename is not index and dists are missing › should not show an issue of missing-packages
#[test]
fn a_linked_package_is_not_missing() {
    let h = Helper::new();
    h.write("comp1/comp1.ts", "require('@my-scope/comp2');");
    h.write("comp2/comp2.ts", "");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("link");
    let status = h.status();
    assert!(
        !all_issues(&status).contains(&"MissingPackagesDependenciesOnFs".into()),
        "{status}"
    );
    assert_eq!(h.listed("my-scope/comp1")["uses"], 1);
}

/// A package absent from node_modules is reported as a missing package dependency.
#[test]
fn an_uninstalled_package_is_a_missing_dependency() {
    let h = Helper::new();
    h.write("bar/foo.js", "require('missing-example-package');");
    h.bit("add bar -i bar/foo");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/bar/foo").contains(&"MissingPackagesDependenciesOnFs".into()),
        "{status}"
    );
    let data = issue_data(
        &status,
        "my-scope/bar/foo",
        "MissingPackagesDependenciesOnFs",
    );
    assert!(
        data.to_string().contains("missing-example-package"),
        "{data}"
    );
    // a blocker: tag refuses
    h.fails("tag");
}

/// when a component is created and added without its dependencies › Should show missing dependencies
#[test]
fn missing_dependency_files_are_shown() {
    let h = Helper::new();
    h.write("comp1/comp1.js", r#"require("./comp2");require("./comp3");require("./comp4");require("./comp5");require("./comp6");"#);
    h.write(
        "comp2/comp2.js",
        r#"require("./comp4");require("./comp5");"#,
    );
    for name in ["comp3", "comp4", "comp6"] {
        h.write(&format!("{name}/{name}.js"), "");
    }
    h.write("comp5/comp5.js", r#"require("./comp6");"#);
    h.bit("add comp1 -i comp1");
    h.bit("add comp5 -i comp5");
    let status = h.status();
    for id in ["my-scope/comp1", "my-scope/comp5"] {
        assert!(
            issues_of(&status, id).contains(&"MissingDependenciesOnFs".into()),
            "{id}: {status}"
        );
    }
    let d1 = issue_data(&status, "my-scope/comp1", "MissingDependenciesOnFs").to_string();
    for m in ["./comp2", "./comp3", "./comp4", "./comp5", "./comp6"] {
        assert!(d1.contains(m), "{m} in {d1}");
    }
    let d5 = issue_data(&status, "my-scope/comp5", "MissingDependenciesOnFs").to_string();
    assert!(d5.contains("./comp6") && d5.contains("comp5.js"), "{d5}");
}

/// import from the index file › should show an `ImportFromDirectory` issue
#[test]
fn importing_the_index_directory_is_an_issue() {
    let h = Helper::new();
    h.write("comp1/index.ts", "export { hello } from './foo';");
    h.write("comp1/foo.ts", "export const hello = 'world';");
    h.write("comp1/bar.ts", "import { hello } from '.';");
    h.bit("add comp1");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/comp1").contains(&"ImportFromDirectory".into()),
        "{status}"
    );
}

/// A tracked component whose directory was deleted: status doesn't throw; the dependency is reported, the dependent modified.
#[test]
fn a_deleted_dependency_directory_does_not_throw() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 2);
    h.bit("tag");
    h.bit("export");
    h.remove("comp2");
    let c1 = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{c1}\n"));
    let status = h.status();
    assert!(
        has_id(&status["modifiedComponents"], "remote-scope/comp1"),
        "{status}"
    );
    assert!(
        has_id(&status["invalidComponents"], "remote-scope/comp2")
            || status.to_string().contains("remote-scope/comp2"),
        "{status}"
    );
}

/// A component whose only file was deleted: an invalid component (legacy: `invalidComponents`, ComponentNotFoundInPath).
#[test]
fn an_empty_tracked_directory_is_an_invalid_component() {
    let h = Helper::new();
    h.write("bar/foo.js", "module.exports = 1;");
    h.bit("add bar -i bar/foo");
    h.remove("bar/foo.js");
    let status = h.status();
    assert!(
        has_id(&status["invalidComponents"], "my-scope/bar/foo"),
        "{status}"
    );
    assert!(
        !has_id(&status["newComponents"], "my-scope/bar/foo"),
        "{status}"
    );
    h.fails("tag");
}

/// The main file removed, other files left: legacy reports MainFileRemoved (the component is invalid / has the issue).
#[test]
fn a_removed_main_file_with_other_files_is_reported() {
    let h = Helper::new();
    h.write("bar/foo.js", "module.exports = 1;");
    h.bit("add bar -i bar/foo");
    h.remove("bar/foo.js");
    h.write("bar/other.js", "module.exports = 2;");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/bar/foo").contains(&"MainFileRemoved".into())
            || has_id(&status["invalidComponents"], "my-scope/bar/foo"),
        "{status}"
    );
    h.fails("tag");
}

/// components that imports itself › should not add itself as a dependency
#[test]
fn a_component_importing_itself_is_not_its_own_dependency() {
    let h = Helper::new();
    h.write("bar/index.js", r#"export const a = "b";"#);
    h.write("bar/foo.js", "import { a } from '@my-scope/bar';");
    h.bit("add bar");
    h.bit("link");
    assert!(
        shown_component_deps(&h, "bar").is_empty(),
        "{}",
        show_fragment(&h, "bar", "dependencies")
    );
    assert_eq!(h.listed("my-scope/bar")["uses"], 0);
}

// ---------------------------------------------------------------------------------------------------------------
// status options (harmony/status_completion.rs)

/// A dependency cycle: both components show the CircularDependencies issue.
#[test]
fn a_cycle_is_a_circular_dependencies_issue() {
    let h = Helper::new();
    h.populate(2);
    h.write(
        "comp2/index.js",
        "module.exports = require('@my-scope/comp1');",
    );
    let status = h.status();
    for id in ["my-scope/comp1", "my-scope/comp2"] {
        assert!(
            issues_of(&status, id).contains(&"CircularDependencies".into()),
            "{id}: {status}"
        );
    }
}

/// `.bit` relocated into `.git/bit`: status and diff still work.
#[test]
fn a_scope_inside_git_works() {
    let h = Helper::new();
    h.populate(1);
    h.bit("tag comp1");
    let c = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{c}\n// changed"));
    fs::create_dir(h.path(".git")).unwrap();
    fs::rename(h.path(".bit"), h.path(".git/bit")).unwrap();
    let status = h.status();
    assert!(
        has_id(&status["modifiedComponents"], "my-scope/comp1"),
        "{status}"
    );
    let diff = h.json("diff comp1");
    assert_eq!(diff[0]["hasDiff"], true, "{diff}");
    assert!(!h.path(".bit").exists(), "no .bit created next to .git/bit");
}

/// A dependency removed from `.bitmap`: its dependent still resolves it from the saved graph, unmodified.
#[test]
fn a_dependency_outside_the_bitmap_uses_the_saved_graph() {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag");
    let mut bm = h.bitmap();
    bm.as_object_mut().unwrap().remove("comp2");
    write_bitmap(&h, &bm);
    let status = h.status();
    assert!(
        !has_id(&status["modifiedComponents"], "my-scope/comp1"),
        "{status}"
    );
    assert!(
        has_id(&status["stagedComponents"], "my-scope/comp1"),
        "{status}"
    );
}

/// A deprecated dependency: a (non-blocking) DeprecatedDependencies issue on the dependent; not when it is deprecated itself.
#[test]
fn a_deprecated_dependency_is_reported() {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag");
    h.bit("deprecate comp2");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/comp1").contains(&"DeprecatedDependencies".into()),
        "{status}"
    );
    h.bit("deprecate comp1");
    let status = h.status();
    assert!(
        !issues_of(&status, "my-scope/comp1").contains(&"DeprecatedDependencies".into()),
        "{status}"
    );
}

/// A dependency outside the workspace deprecated on its head Version (teambit.component/deprecation, not the model's old
/// flag): DeprecatedDependencies on the dependent, as legacy's ModelComponent.isDeprecated decides it; and a version a
/// range-deprecation covers is deprecated too.
#[test]
fn a_dependency_outside_the_workspace_deprecated_on_its_version_is_reported() {
    let a = Helper::with_remote("remote-scope");
    a.populate_in("remote-scope", 2);
    a.bit("tag");
    a.bit("export");
    a.bit("deprecate comp2");
    a.bit("tag comp2 --unmodified");
    a.bit("export");
    // comp1 imported alone: comp2 is a package, deprecated on its head (its objects fetched, as an import of the
    // workspace's other components brings them)
    let b = a.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/comp1");
    b.bit("import remote-scope/comp2 --objects");
    let status = b.status();
    assert!(
        issues_of(&status, "remote-scope/comp1").contains(&"DeprecatedDependencies".into()),
        "{status}"
    );
    // ...and by a range covering the version comp1 depends on (tagging comp2 auto-tags comp1 onto its new version),
    // with no `deprecate` flag
    a.bit("undeprecate comp2");
    a.bit("deprecate comp2 --range \"<1.0.0\"");
    a.bit("tag comp2 --unmodified");
    a.bit("export");
    let c = a.another_workspace("ws3", "remote-scope");
    c.bit("import remote-scope/comp1");
    c.bit("import remote-scope/comp2 --objects");
    let status = c.status();
    assert!(
        issues_of(&status, "remote-scope/comp1").contains(&"DeprecatedDependencies".into()),
        "{status}"
    );
}

/// A relative require of a file outside any component: UntrackedDependencies.
#[test]
fn an_untracked_file_dependency_is_reported() {
    let h = Helper::new();
    h.write("bar/foo.js", "module.exports = require('../shared');");
    h.bit("add bar -i bar/foo");
    h.write("shared.js", "module.exports = 'untracked';");
    let status = h.status();
    let issues = issues_of(&status, "my-scope/bar/foo");
    assert!(issues.contains(&"UntrackedDependencies".into()), "{status}");
    h.fails("tag");
}

/// A binary file changed: the component is modified and diff lists the file.
#[test]
fn a_binary_file_change_is_a_modification() {
    let h = Helper::new();
    h.write("bar/foo.js", "module.exports = 'binary asset';");
    fs::write(h.path("bar/image.bin"), [0u8, 255, 192, 128, 1]).unwrap();
    h.bit("add bar -i bar/foo -m foo.js");
    h.bit("tag");
    fs::write(h.path("bar/image.bin"), [0u8, 255, 192, 128, 2]).unwrap();
    let status = h.status();
    assert!(
        has_id(&status["modifiedComponents"], "my-scope/bar/foo"),
        "{status}"
    );
    let diff = h.json("diff bar/foo");
    let files: Vec<_> = diff[0]["filesDiff"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["filePath"].clone())
        .collect();
    assert_eq!(files, vec![json!("image.bin")], "{diff}");
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/commands/diff.e2e.ts

const BAR_FOO_V1: &str = "module.exports = function foo() { return 'got foo'; };\n";
const BAR_FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };\n";
const BAR_FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; };\n";
const BAR_FOO_V4: &str = "module.exports = function foo() { return 'got foo v4'; };\n";
const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";

fn bar_foo_with(h: &Helper, body: &str) {
    h.write("bar/foo.js", body);
    h.bit("add bar -i bar/foo");
}

fn diff_tagged() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag --ver 0.0.5");
    h
}

fn diff_modified() -> Helper {
    let h = diff_tagged();
    h.write("bar/foo.js", BAR_FOO_V2);
    h
}

fn several_modified() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.write("is-type/is-type.js", IS_TYPE);
    h.bit("add is-type -i utils/is-type");
    h.write("is-string/is-string.js", "");
    h.bit("add is-string -i utils/is-string");
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V2);
    h.write("is-type/is-type.js", &format!("{IS_TYPE}\n"));
    h
}

fn replaced_file() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag");
    h.write("bar/foo2.js", BAR_FOO_V2);
    h.remove("bar/foo.js");
    h.bit("add bar -i bar/foo -m foo2.js");
    h
}

fn three_versions() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag");
    for v in [BAR_FOO_V2, BAR_FOO_V3] {
        h.write("bar/foo.js", v);
        h.bit("tag");
    }
    h
}

fn agent_flags() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.write("is-type/is-type.js", IS_TYPE);
    h.bit("add is-type -i utils/is-type");
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V2);
    h.write("is-type/extra.js", "module.exports = 'extra';\n");
    h
}

/// Two tags, then two snaps: the snaps' hashes.
fn with_snaps(h: &Helper) -> (String, String) {
    bar_foo_with(h, BAR_FOO_V1);
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V2);
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V3);
    h.bit("snap");
    let first = head(h, "bar/foo");
    h.write("bar/foo.js", BAR_FOO_V4);
    h.bit("snap");
    (first, head(h, "bar/foo"))
}

fn head(h: &Helper, id: &str) -> String {
    h.json_plain(&format!("cat-component {id}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// All the diffOutput text of a `diff --json` result.
fn diff_text(v: &Value) -> String {
    let mut s = String::new();
    for c in v.as_array().into_iter().flatten() {
        for key in ["filesDiff", "fieldsDiff"] {
            for f in c[key].as_array().into_iter().flatten() {
                s.push_str(f["diffOutput"].as_str().unwrap_or_default());
                s.push('\n');
            }
        }
    }
    s
}

fn diff_entry<'a>(v: &'a Value, id: &str) -> &'a Value {
    v.as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|i| i == id || i.starts_with(&format!("{id}@")))
        })
        .unwrap_or(&Value::Null)
}

/// when there are no modified components › show an error saying that there are no modified components
#[test]
fn diff_without_modified_components() {
    let h = Helper::new();
    // legacy: "no modified components"; bitx: "no changes" (wording) and an empty JSON list
    h.bit("diff");
    assert_eq!(h.json("diff"), json!([]));
}

/// after the component was tagged › should still indicate that there is no diff for that component
#[test]
fn a_tagged_component_has_no_diff() {
    let h = diff_tagged();
    let out = h.bit("diff bar/foo");
    assert!(!out.contains("got foo"), "{out}");
}

/// legacy `diff <id> --json` has an entry for each requested component, `hasDiff: false` when unchanged
#[test]
fn a_tagged_component_has_a_no_diff_json_entry() {
    let h = diff_tagged();
    let j = h.json("diff bar/foo");
    // legacy: one entry per requested component, hasDiff false
    assert_eq!(diff_entry(&j, "my-scope/bar/foo")["hasDiff"], false, "{j}");
}

/// and component was modified › the original lines with -, the modified with +
#[test]
fn a_modified_component_shows_its_diff() {
    let h = diff_modified();
    let out = h.bit("diff bar/foo");
    assert!(
        out.contains("-module.exports = function foo() { return 'got foo'; };"),
        "{out}"
    );
    assert!(
        out.contains("+module.exports = function foo() { return 'got foo v2'; };"),
        "{out}"
    );
    let j = h.json("diff bar/foo");
    let t = diff_text(&j);
    assert!(
        t.contains("--- foo.js (0.0.5 original)") && t.contains("+++ foo.js (0.0.5 modified)"),
        "{t}"
    );
}

/// should show a success message also when running from an inner directory
#[test]
fn the_diff_runs_from_an_inner_directory() {
    let h = diff_modified();
    let out = std::process::Command::new(bin())
        .current_dir(h.path("bar"))
        .args(["diff", "bar/foo", "--json"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("got foo v2"), "{s}");
}

/// running bit diff with no ids › diff for all modified components, not the unmodified ones
#[test]
fn a_diff_without_ids_shows_the_modified_components() {
    let h = several_modified();
    let j = h.json("diff");
    let got: Vec<String> = j
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["hasDiff"] == true)
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert!(got.iter().any(|i| i.contains("bar/foo")), "{j}");
    assert!(got.iter().any(|i| i.contains("utils/is-type")), "{j}");
    assert!(!got.iter().any(|i| i.contains("utils/is-string")), "{j}");
    let t = diff_text(&j);
    assert!(
        t.contains(BAR_FOO_V1.trim()) && t.contains(BAR_FOO_V2.trim()),
        "{t}"
    );
}

/// when a file is deleted and another is added › deleted/added files; the main file and files fields changed
#[test]
fn a_replaced_file_is_deleted_and_added() {
    let h = replaced_file();
    let j = h.json("diff bar/foo");
    let e = diff_entry(&j, "my-scope/bar/foo");
    let status: std::collections::BTreeMap<String, String> = e["filesDiff"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["filePath"].as_str().unwrap().to_string(),
                f["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        status.get("foo.js").map(String::as_str),
        Some("DELETED"),
        "{j}"
    );
    assert_eq!(
        status.get("foo2.js").map(String::as_str),
        Some("NEW"),
        "{j}"
    );
    let fields: Vec<&str> = e["fieldsDiff"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["fieldName"].as_str())
        .collect();
    assert!(fields.contains(&"mainFile"), "{j}");
    assert!(fields.contains(&"files"), "{j}");
}

/// running bit diff between the previous version and the last version: same as diff of the previous version
#[test]
fn a_diff_between_versions_shows_the_replaced_file() {
    let h = replaced_file();
    h.bit("tag");
    let j = h.json("diff bar/foo 0.0.1 0.0.2");
    let t = diff_text(&j);
    assert!(
        t.contains(&format!("-{BAR_FOO_V1}")) && t.contains(&format!("+{BAR_FOO_V2}")),
        "{t}"
    );
    let fields: Vec<&str> = j[0]["fieldsDiff"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["fieldName"].as_str())
        .collect();
    assert!(
        fields.contains(&"mainFile") && fields.contains(&"files"),
        "{j}"
    );
    assert_eq!(h.json("diff bar/foo 0.0.1"), j);
}

/// diff between an earlier version and current version
#[test]
fn a_diff_from_an_earlier_version() {
    let t = diff_text(&three_versions().json("diff bar/foo 0.0.1"));
    assert!(
        t.contains(&format!("-{BAR_FOO_V1}")) && t.contains(&format!("+{BAR_FOO_V3}")),
        "{t}"
    );
}

/// diff between two different versions
#[test]
fn a_diff_between_two_versions() {
    let t = diff_text(&three_versions().json("diff bar/foo 0.0.1 0.0.2"));
    assert!(
        t.contains(&format!("-{BAR_FOO_V1}")) && t.contains(&format!("+{BAR_FOO_V2}")),
        "{t}"
    );
}

/// The legacy JSON's diffOutput headers name the two versions compared: `--- foo.js (0.0.1)`, `+++ foo.js (0.0.2)`
/// (`(0.0.1 original)`/`(0.0.1 modified)` is only for a version against the workspace); the main file field has its
/// `--- Main File` header.
#[test]
fn a_diff_between_versions_names_both_versions() {
    let h = three_versions();
    let t = diff_text(&h.json("diff bar/foo 0.0.1 0.0.2"));
    assert!(
        t.contains("--- foo.js (0.0.1)") && t.contains("+++ foo.js (0.0.2)"),
        "{t}"
    );
    let t = diff_text(&h.json("diff bar/foo 0.0.1"));
    assert!(
        t.contains("--- foo.js (0.0.1)") && t.contains("+++ foo.js (0.0.3)"),
        "{t}"
    );
    let h = replaced_file();
    h.bit("tag");
    let t = diff_text(&h.json("diff bar/foo 0.0.1 0.0.2"));
    assert!(
        t.contains("--- Main File (0.0.1)") && t.contains("+++ Main File (0.0.2)"),
        "{t}"
    );
}

/// --name-only › changed files with a status letter; no diff body
#[test]
fn name_only_lists_the_changed_files() {
    let out = agent_flags().bit("diff bar/foo --name-only");
    assert!(out.lines().any(|l| l.trim() == "M foo.js"), "{out}");
    assert!(!out.contains("got foo v2"), "{out}");
}

/// --stat › +N -M counts; no diff body
#[test]
fn stat_counts_the_changed_lines() {
    let out = agent_flags().bit("diff bar/foo --stat");
    assert!(
        out.lines()
            .any(|l| l.contains("foo.js") && l.contains("+1")),
        "{out}"
    );
    assert!(!out.contains("@@ "), "{out}");
}

/// --file <path> › the matching file only; no fields diff (implies --files-only)
#[test]
fn file_shows_one_file_without_fields() {
    let j = agent_flags().json("diff utils/is-type --file extra.js");
    let files: Vec<&str> = j[0]["filesDiff"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["filePath"].as_str())
        .collect();
    assert_eq!(files, vec!["extra.js"], "{j}");
    assert_eq!(len(&j[0]["fieldsDiff"]), 0, "{j}");
}

/// --files-only › file diffs, no fields diff
#[test]
fn files_only_drops_the_fields() {
    let j = agent_flags().json("diff utils/is-type --files-only");
    assert!(j[0]["filesDiff"].to_string().contains("extra.js"), "{j}");
    assert_eq!(len(&j[0]["fieldsDiff"]), 0, "{j}");
}

/// --configs-only › fields diff, no file-content diffs (the files field changed: extra.js added)
#[test]
fn configs_only_drops_the_files() {
    let j = agent_flags().json("diff utils/is-type --configs-only");
    let fields: Vec<&str> = j[0]["fieldsDiff"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["fieldName"].as_str())
        .collect();
    assert!(fields.contains(&"files"), "{j}");
    assert_eq!(len(&j[0]["filesDiff"]), 0, "{j}");
}

/// --json › one entry per component: id, hasDiff, filesDiff with diffOutput
#[test]
fn json_lists_the_component_diff() {
    let j = agent_flags().json("diff bar/foo");
    assert_eq!(len(&j), 1, "{j}");
    assert!(
        j[0]["id"].is_string() && j[0]["hasDiff"].is_boolean(),
        "{j}"
    );
    assert!(j[0]["filesDiff"][0]["diffOutput"].is_string(), "{j}");
}

/// --json --name-only › no diffOutput in filesDiff entries
#[test]
fn json_name_only_omits_the_diff_output() {
    let j = agent_flags().json("diff bar/foo --name-only");
    let f = &j[0]["filesDiff"][0];
    assert!(
        f.get("filePath").is_some() && f.get("status").is_some(),
        "{j}"
    );
    assert!(f.get("diffOutput").is_none(), "{j}");
}

/// --json --stat › additions/deletions, no diffOutput
#[test]
fn json_stat_counts_without_the_diff_output() {
    let j = agent_flags().json("diff bar/foo --stat");
    let f = &j[0]["filesDiff"][0];
    assert!(
        f["additions"].is_number() && f["deletions"].is_number(),
        "{j}"
    );
    assert!(f.get("diffOutput").is_none(), "{j}");
}

/// diff with --parent › a tag against its parent tag; a snap against its parent snap; the current version
#[test]
fn parent_diffs_against_the_parent_version() {
    let h = Helper::new();
    let (first, second) = with_snaps(&h);
    let t = diff_text(&h.json("diff bar/foo 0.0.2 --parent"));
    assert!(
        t.contains(&format!("-{BAR_FOO_V1}")) && t.contains(&format!("+{BAR_FOO_V2}")),
        "{t}"
    );
    for args in [
        format!("bar/foo {second} --parent"),
        "bar/foo --parent".to_string(),
    ] {
        let t = diff_text(&h.json(&format!("diff {args}")));
        assert!(
            t.contains(&format!("-{BAR_FOO_V3}")) && t.contains(&format!("+{BAR_FOO_V4}")),
            "{args}: {t}"
        );
    }
    // the first snap against its parent tag
    let t = diff_text(&h.json(&format!("diff bar/foo {first} --parent")));
    assert!(
        t.contains(&format!("-{BAR_FOO_V2}")) && t.contains(&format!("+{BAR_FOO_V3}")),
        "{t}"
    );
}

/// --parent: identical snaps are skipped (a tag over a snap); an identical tag parent shows no diff
#[test]
fn parent_skips_identical_snaps_but_not_tags() {
    let h = Helper::new();
    let (first, _) = with_snaps(&h);
    h.bit("tag --unmodified");
    let t = diff_text(&h.json("diff bar/foo 0.0.3 --parent"));
    assert!(
        t.contains(&format!("-{BAR_FOO_V3}")) && t.contains(&format!("+{BAR_FOO_V4}")),
        "{t}"
    );
    let _ = first;
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    let j = h.json("diff bar/foo 0.0.5 --parent");
    assert!(
        j.as_array().unwrap().iter().all(|c| c["hasDiff"] != true),
        "{j}"
    );
}

/// --parent: the only ancestor a snap with identical content: no parent, all files added
#[test]
fn parent_of_a_tag_over_an_identical_snap() {
    let h = Helper::new();
    h.write("comp2/index.js", r#"console.log("hello");"#);
    h.bit("add comp2");
    h.bit("snap comp2");
    h.bit("tag comp2 --unmodified");
    let t = diff_text(&h.json("diff comp2 0.0.1 --parent"));
    assert!(t.contains(r#"+console.log("hello");"#), "{t}");
}

/// for non existing component › an error: not found
#[test]
fn a_missing_component_is_not_found() {
    let h = Helper::new();
    h.fails("diff utils/non-exist");
}

/// running bit diff with multiple ids › no diff of the unmodified ones; they're mentioned as no diff
#[test]
fn a_diff_of_several_ids_mentions_the_unmodified() {
    let h = several_modified();
    let out = h.bit(r#"diff "**/utils/is-type, **/utils/is-string""#);
    assert!(out.contains("utils/is-string"), "{out}");
    assert!(
        out.contains("utils/is-type") && !out.contains("got is-string"),
        "{out}"
    );
}

/// diff between a non-exist version and current version › VersionNotFound
#[test]
fn a_missing_version_is_not_found() {
    let h = three_versions();
    let out = h.fails("diff bar/foo 1.0.6");
    assert!(out.contains("1.0.6"), "{out}");
}

/// mutually exclusive flags fail
#[test]
fn exclusive_diff_flags_fail() {
    let h = agent_flags();
    for flags in [
        "--files-only --configs-only",
        "--name-only --stat",
        "--configs-only --file foo.js",
    ] {
        h.fails(&format!("diff bar/foo {flags}"));
    }
}

/// --parent of the first version: all added; two versions with --parent: an error
#[test]
fn parent_of_the_first_version_adds_everything() {
    let h = Helper::new();
    with_snaps(&h);
    let t = diff_text(&h.json("diff bar/foo 0.0.1 --parent"));
    assert!(t.contains(&format!("+{BAR_FOO_V1}")), "{t}");
    assert!(!t.contains("-module.exports"), "{t}");
    h.fails("diff bar/foo 0.0.1 0.0.2 --parent");
}

/// --parent on a soft-deleted component: compares stored versions (no diff after unmodified tags)
#[test]
fn parent_of_a_soft_deleted_component() {
    let h = Helper::new();
    with_snaps(&h);
    for _ in 0..3 {
        h.bit("tag --unmodified");
    }
    h.bit("delete bar/foo --silent");
    let r = h.run("diff --parent");
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out.contains(&format!("-{}", BAR_FOO_V4.trim())),
        "{}",
        r.out
    );
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/sort-components-output.e2e.ts

const SORTED3: [&str; 3] = ["my-scope/comp1", "my-scope/comp2", "my-scope/comp3"];

fn bare_ids(v: &Value) -> Vec<String> {
    ids(v)
        .into_iter()
        .map(|i| i.split('@').next().unwrap().to_string())
        .collect()
}

/// after adding components › bit status › all of them under new components, sorted
#[test]
fn new_components_are_sorted() {
    let h = Helper::new();
    h.populate(3);
    assert_eq!(bare_ids(&h.status()["newComponents"]), SORTED3);
}

/// after tagging the components › bit status › staged, sorted; bit list sorted
#[test]
fn staged_components_are_sorted() {
    let h = Helper::new();
    h.populate(3);
    h.bit("tag");
    assert_eq!(bare_ids(&h.status()["stagedComponents"]), SORTED3);
    let list: Vec<String> = h
        .json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(list, SORTED3);
}

/// after deleting the components (directories moved away) › bit status › all of them as deleted, sorted
#[test]
fn deleted_components_are_sorted() {
    let h = Helper::new();
    h.populate(3);
    h.bit("tag");
    for name in ["comp1", "comp2", "comp3"] {
        fs::rename(h.path(name), h.path(&format!("{name}-bak"))).unwrap();
    }
    assert_eq!(bare_ids(&h.status()["invalidComponents"]), SORTED3);
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/same-name-different-scopes.e2e.ts

/// creating two new components with the same name in the same workspace › list both; tag both; export both
#[test]
fn two_new_components_with_the_same_name_in_two_scopes() {
    let h = Helper::with_remote("remote-scope");
    h.remote("other-scope");
    h.write("scope1/comp1/index.ts", "export const a = 1;");
    h.write("scope2/comp1/index.ts", "export const b = 2;");
    h.bit("add scope1/comp1 --id comp1");
    h.bit("add scope2/comp1 --id comp1 --scope other-scope");
    let list = h.json("list");
    assert_eq!(len(&list), 2, "{list}");
    let bm = h.bitmap();
    assert!(
        bm.get("remote-scope/comp1").is_some() || bm.get("comp1").is_some(),
        "{bm}"
    );
    assert!(bm.get("other-scope/comp1").is_some(), "{bm}");
    h.bit("tag");
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 2, "{status}");
    h.bit("export");
    assert_eq!(len(&h.status()["stagedComponents"]), 0);
    for id in ["remote-scope/comp1", "other-scope/comp1"] {
        assert_eq!(h.listed(id)["stagedVersions"], 0, "{id}");
    }
}

/// `bar/foo` exported to other-scope; a second workspace.
fn other_scope_bar_foo() -> (Helper, Helper) {
    let a = Helper::with_remote("other-scope");
    a.bar_foo();
    a.bit("tag");
    a.bit("export");
    a.remote("remote-scope");
    let b = a.another_workspace("ws2", "remote-scope");
    b.bar_foo();
    (a, b)
}

/// importing and using both in the same workspace › bitmap keys with the scope; status: the new one only
#[test]
fn same_name_imported_from_another_scope() {
    let (_a, b) = other_scope_bar_foo();
    b.bit("import other-scope/bar/foo -x");
    b.bit("link");
    let bm = b.bitmap();
    let keys: Vec<&String> = bm
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('$'))
        .collect();
    assert!(bm.get("remote-scope/bar/foo").is_some(), "{keys:?}");
    assert!(bm.get("other-scope/bar/foo").is_some(), "{keys:?}");
    let status = b.status();
    assert_eq!(
        ids(&status["newComponents"]),
        vec!["remote-scope/bar/foo"],
        "{status}"
    );
    assert!(blocking_issues(&status).is_empty(), "{status}");
}

/// having both components as imported › the workspace is fine
#[test]
fn same_name_both_imported_is_clean() {
    let (a, b) = other_scope_bar_foo();
    b.bit("import other-scope/bar/foo -x");
    b.bit("tag remote-scope/bar/foo");
    b.bit("export");
    let c = a.another_workspace("ws3", "remote-scope");
    c.bit("import remote-scope/bar/foo other-scope/bar/foo -x");
    c.bit("link");
    let status = c.status();
    for key in ["newComponents", "modifiedComponents", "stagedComponents"] {
        assert_eq!(len(&status[key]), 0, "{key}: {status}");
    }
    assert_eq!(len(&c.json("list")), 2);
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/out-of-sync-componets.e2e.ts

/// a new component in .bitmap, the scope has it staged › tag goes on from the scope's version; status syncs .bitmap;
/// export exports it
#[test]
fn a_new_bitmap_entry_with_a_staged_scope_component() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    let new_state = h.read(".bitmap");
    h.bit("tag");
    h.write(".bitmap", &new_state);
    let out_of_sync = clone_ws(&h, "oos");

    h.bit("tag bar/foo --unmodified --patch");
    assert_eq!(h.listed("remote-scope/bar/foo")["localVersion"], "0.0.2");

    restore_ws(&h, &out_of_sync);
    let status = h.status();
    assert!(
        has_id(&status["stagedComponents"], "remote-scope/bar/foo"),
        "{status}"
    );
    assert!(
        !has_id(&status["newComponents"], "remote-scope/bar/foo"),
        "{status}"
    );
    assert_eq!(
        h.bitmap()["bar/foo"]["version"],
        "0.0.1",
        "status syncs .bitmap"
    );

    restore_ws(&h, &out_of_sync);
    h.bit("export bar/foo");
    // (`list`'s remoteVersion is N/A without --outdated, in legacy too): nothing is left to export
    assert_eq!(h.listed("remote-scope/bar/foo")["stagedVersions"], 0);
}

/// A tagged component, exported, then `.bitmap` put back to before the export.
fn tagged_bitmap_exported_scope() -> (Helper, std::path::PathBuf) {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    let tagged = h.read(".bitmap");
    h.bit("export");
    h.write(".bitmap", &tagged);
    h.bit("link");
    let out_of_sync = clone_ws(&h, "oos");
    (h, out_of_sync)
}

/// a tagged component in .bitmap, the scope has it exported › tag goes on; status is clean
#[test]
fn a_tagged_bitmap_entry_with_an_exported_scope_component() {
    let (h, out_of_sync) = tagged_bitmap_exported_scope();
    h.bit("tag bar/foo --unmodified --patch");
    assert_eq!(h.listed("remote-scope/bar/foo")["localVersion"], "0.0.2");
    restore_ws(&h, &out_of_sync);
    assert_clean(&h.status());
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.1");
}

/// … › bit status should sync .bitmap according to the scope (the exported scope name written)
#[test]
fn status_syncs_the_bitmap_scope_of_an_exported_component() {
    let (h, _) = tagged_bitmap_exported_scope();
    h.status();
    let bm = h.bitmap();
    assert_eq!(bm["bar/foo"]["scope"], "remote-scope", "{bm}");
}

/// consumer with no components and scope with exported components › bit add of the same component: the scope's version
#[test]
fn adding_again_a_component_the_scope_has() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("export");
    h.write(".bitmap", "{}");
    h.bit("add bar -i bar/foo");
    let bm = h.bitmap();
    assert_eq!(bm["bar/foo"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["bar/foo"]["scope"], "remote-scope", "{bm}");
}

/// consumer has exported components and the scope is empty (.bit deleted) › tag fails; status suggests importing
#[test]
fn exported_components_with_an_empty_scope() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("export");
    h.remove(".bit");
    h.fails("tag bar/foo --unmodified");
    let out = h.bit("status").to_lowercase();
    assert!(out.contains("import") || out.contains("outdated"), "{out}");
}

/// consumer has a tagged component with a version that does not exist in the scope › tag goes on from the scope; status
/// syncs .bitmap
#[test]
fn a_bitmap_version_missing_from_the_scope() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("tag --unmodified --ver 2.0.0");
    let v2 = h.read(".bitmap");
    h.bit("reset bar/foo --head");
    h.write(".bitmap", &v2);
    let out_of_sync = clone_ws(&h, "oos");

    h.bit("tag bar/foo --unmodified --patch");
    assert_eq!(h.listed("remote-scope/bar/foo")["localVersion"], "0.0.2");

    restore_ws(&h, &out_of_sync);
    let status = h.status();
    assert!(
        has_id(&status["stagedComponents"], "remote-scope/bar/foo"),
        "{status}"
    );
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.1");
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/cyclic-dependencies.e2e.ts

/// a requires b, b requires a › tag both (--ignore-issues CircularDependencies); deps and flattened deps saved
#[test]
fn a_two_component_cycle_tags() {
    let h = Helper::with_remote("remote-scope");
    h.write(
        "comp/a/a.js",
        "const b = require('@remote-scope/comp.b'); console.log(b());",
    );
    h.write(
        "comp/b/b.js",
        "const a = require('@remote-scope/comp.a'); console.log(a());",
    );
    h.bit("add comp/a --id comp/a");
    h.bit("add comp/b --id comp/b");
    h.bit("link");
    h.bit("tag --ignore-issues CircularDependencies");
    let a = version_obj(&h, "remote-scope/comp/a", "0.0.1");
    assert_eq!(dep_ids(&a["dependencies"]), vec!["comp/b@0.0.1"]);
    assert_eq!(flat_ids(&a["flattenedDependencies"]), vec!["comp/b@0.0.1"]);
    let b = version_obj(&h, "remote-scope/comp/b", "0.0.1");
    assert_eq!(dep_ids(&b["dependencies"]), vec!["comp/a@0.0.1"]);
    assert_eq!(flat_ids(&b["flattenedDependencies"]), vec!["comp/a@0.0.1"]);
    h.bit("export");
    let c = h.another_workspace("ws2", "remote-scope");
    c.bit("import remote-scope/comp/* -x");
    assert_eq!(len(&c.json("list")), 2);
    let status = c.status();
    assert!(
        issues_of(&status, "remote-scope/comp/a").contains(&"CircularDependencies".into()),
        "{status}"
    );
}

/// complex case with a long chain of dependencies › tag with the cycle ignored; dependencies and flattened ones
#[test]
fn a_long_chain_with_a_cycle_tags() {
    let h = Helper::with_remote("remote-scope");
    h.write(
        "comp/a1/a1.js",
        "const a2 = require('@remote-scope/comp.a2'); const b1 = require('@remote-scope/comp.b1');",
    );
    h.write(
        "comp/a2/a2.js",
        "const a3 = require('@remote-scope/comp.a3');",
    );
    h.write("comp/a3/a3.js", "console.log('im leaf');");
    h.write(
        "comp/b1/b1.js",
        "const b2 = require('@remote-scope/comp.b2');",
    );
    h.write(
        "comp/b2/b2.js",
        "const b3 = require('@remote-scope/comp.b3'); const a1 = require('@remote-scope/comp.a1');",
    );
    h.write(
        "comp/b3/b3.js",
        "const b4 = require('@remote-scope/comp.b4');",
    );
    h.write(
        "comp/b4/b4.js",
        "const isString = require('@remote-scope/utils.is-string');",
    );
    h.bit("add comp/* --namespace comp");
    h.write("utils/is-type/is-type.js", IS_TYPE);
    h.bit("add utils/is-type -i utils/is-type");
    h.write("utils/is-string/is-string.js", "const isType = require('@remote-scope/utils.is-type');\nmodule.exports = function isString() { return isType() + ' and got is-string'; };\n");
    h.bit("add utils/is-string -i utils/is-string");
    h.bit("link");
    h.bit("tag --ignore-issues CircularDependencies");
    assert_eq!(len(&h.status()["stagedComponents"]), 9);
    let count = |id: &str| {
        let v = version_obj(&h, &format!("remote-scope/{id}"), "0.0.1");
        (len(&v["dependencies"]), len(&v["flattenedDependencies"]))
    };
    assert_eq!(count("comp/a3"), (0, 0));
    assert_eq!(count("utils/is-type"), (0, 0));
    assert_eq!(count("comp/a2"), (1, 1));
    assert_eq!(count("comp/a1"), (2, 8));
    assert_eq!(count("comp/b2"), (2, 8));
    assert_eq!(count("comp/b1"), (1, 8));
    assert_eq!(count("comp/b3"), (1, 3));
    assert_eq!(count("comp/b4"), (1, 2));
    h.bit("export");
}

/// same component requires itself using module path › blocked by default (SelfReference); with --ignore-issues it
/// tags without itself as a dependency
#[test]
fn a_component_requiring_itself_by_package_name() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("export");
    h.write("bar/foo.js", "require('@remote-scope/bar.foo');");
    let status = h.status();
    assert!(
        issues_of(&status, "remote-scope/bar/foo").contains(&"SelfReference".into()),
        "{status}"
    );
    h.fails("tag");
    h.bit("tag --ignore-issues SelfReference");
    let v = version_obj(&h, "remote-scope/bar/foo", "latest");
    assert_eq!(len(&v["dependencies"]), 0, "{v}");
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/id-with-wildcard.e2e.ts

fn wildcard_workspace() -> Helper {
    let h = Helper::with_remote("remote-scope");
    h.write("utils/is/string/string.js", "module.exports = 'string';");
    h.write("utils/is/type/type.js", "module.exports = 'type';");
    h.write("utils/fs/read/read.js", "module.exports = 'read';");
    h.write("utils/fs/write/write.js", "module.exports = 'write';");
    h.write("bar/foo.js", "module.exports = 'foo';");
    h.bit("add bar -i bar/foo");
    h.bit("add utils/is/* -n utils/is");
    h.bit("add utils/fs/* -n utils/fs");
    h
}

/// tag with wildcard: none matches → error; "**/utils/is/*" tags 2
#[test]
fn tag_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit(r#"tag "**/utils/is/*" -m v1"#);
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 2, "{status}");
    assert_eq!(len(&status["newComponents"]), 3, "{status}");
}

/// tag with a wildcard matching nothing › an error (legacy: unable to find any component matching)
#[test]
fn tag_with_a_wildcard_matching_nothing_fails() {
    let h = wildcard_workspace();
    h.fails(r#"tag "none/*""#);
}

/// remove with wildcard
#[test]
fn remove_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag -m all");
    h.fails(r#"remove "none/*" --silent"#);
    h.bit(r#"remove "**/utils/fs/*" --silent"#);
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 3, "{status}");
    assert_eq!(len(&h.json("list")), 3);
}

/// untag (reset) with wildcard
#[test]
fn reset_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag -m all");
    h.fails(r#"reset "none/*""#);
    h.bit(r#"reset "**/*/is/*""#);
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 3, "{status}");
    assert_eq!(len(&status["newComponents"]), 2, "{status}");
}

/// checkout with wildcard
#[test]
fn checkout_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag -m v1");
    h.bit("tag --unmodified --ver 0.0.5 -m v5");
    h.fails(r#"checkout 0.0.1 "none/*""#);
    h.bit(r#"checkout 0.0.1 "**/utils/is/*""#);
    let bm = h.bitmap();
    for (k, v) in [
        ("utils/is/string", "0.0.1"),
        ("utils/is/type", "0.0.1"),
        ("utils/fs/read", "0.0.5"),
        ("utils/fs/write", "0.0.5"),
        ("bar/foo", "0.0.5"),
    ] {
        assert_eq!(bm[k]["version"], v, "{k}: {bm}");
    }
}

/// diff with wildcard; list with wildcard
#[test]
fn diff_and_list_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag -m v1");
    for f in [
        "utils/is/string/string.js",
        "utils/is/type/type.js",
        "utils/fs/read/read.js",
        "utils/fs/write/write.js",
        "bar/foo.js",
    ] {
        h.write(f, "");
    }
    h.fails(r#"diff "none/*""#);
    let j = h.json(r#"diff "**/utils/is/*""#);
    let got: Vec<String> = bare_ids(&j);
    assert_eq!(
        got,
        vec!["remote-scope/utils/is/string", "remote-scope/utils/is/type"],
        "{j}"
    );
    let list: Vec<String> = h
        .json("list bar")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(list, vec!["remote-scope/bar/foo"]);
}

/// export with wildcard: none → nothing exported; "*/fs/*" exports 2
#[test]
fn export_with_a_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag -m all");
    h.run(r#"export "none/*""#);
    assert_eq!(len(&h.status()["stagedComponents"]), 5);
    h.bit(r#"export "*/fs/*""#);
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 3, "{status}");
    for id in ["utils/fs/read", "utils/fs/write"] {
        assert_eq!(h.listed(&format!("remote-scope/{id}"))["stagedVersions"], 0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/flows/big-file.e2e.ts, import-package-json.e2e.ts

/// big text file › Windows format (\r\n) › tag, export, import: the file comes back byte for byte
#[test]
fn a_big_crlf_file_round_trips() {
    let h = Helper::with_remote("remote-scope");
    let content: String = (0..40_000)
        .map(|i| format!("line {i} of a big text file with windows line endings\r\n"))
        .collect();
    h.write("bar/big-text-file.txt", &content);
    h.write("bar/foo.js", FOO_FIXTURE);
    h.bit("add bar -i bar/text -m foo.js");
    h.bit("tag bar/text --ignore-issues *");
    h.bit("export");
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/text -x");
    let dir = b.bitmap()["bar/text"]["rootDir"]
        .as_str()
        .unwrap_or("remote-scope/bar/text")
        .to_string();
    // stored with LF line endings, like legacy's `toSourceAsLinuxEOL` (written back as LF on macOS/Linux)
    let got = fs::read(b.path(&format!("{dir}/big-text-file.txt"))).unwrap();
    let want = content.replace("\r\n", "\n");
    assert!(
        got == want.as_bytes(),
        "the big file differs: {} bytes vs {}",
        got.len(),
        want.len()
    );
    b.bit("link");
    assert_clean(&b.status());
}

/// a package.json inside the component directory is not tracked
#[test]
fn a_package_json_in_the_component_dir_is_not_tracked() {
    let h = Helper::new();
    h.write("bar/package.json", "{}");
    h.write("bar/foo.js", "module.exports = {};");
    h.bit("add bar");
    h.bit("tag");
    let v = version_obj(&h, "my-scope/bar", "latest");
    let files: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["relativePath"].as_str())
        .collect();
    assert_eq!(files, vec!["foo.js"], "{v}");
}

/// dists dir is deleted after compiling › MissingDists (not before)
#[test]
fn deleted_dists_are_missing() {
    let h = Helper::new();
    h.populate(1);
    h.bit("compile");
    assert!(
        !all_issues(&h.status()).contains(&"MissingDists".into()),
        "{}",
        h.status()
    );
    h.remove("node_modules/@my-scope/comp1/dist");
    let status = h.status();
    assert!(
        issues_of(&status, "my-scope/comp1").contains(&"MissingDists".into()),
        "{status}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/functionalities/auto-tagging.e2e.ts

/// with dependencies of dependencies › status shows auto-tag pending; tag comp3 auto-tags comp2 and comp1 with the new
/// versions in their dependencies and flattened dependencies; all staged, none modified
#[test]
fn auto_tag_with_dependencies_of_dependencies() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 3);
    h.bit("tag");
    h.write("comp3/index.js", "module.exports = () => 'comp3 v2';");
    let status = h.status();
    let pending = bare_ids(&status["autoTagPendingComponents"]);
    assert_eq!(
        pending,
        vec!["remote-scope/comp1", "remote-scope/comp2"],
        "{status}"
    );
    let before = clone_ws(&h, "before");

    h.bit("tag comp3");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(
            h.listed(&format!("remote-scope/{c}"))["localVersion"],
            "0.0.2",
            "{c}"
        );
    }
    let comp2 = version_obj(&h, "remote-scope/comp2", "0.0.2");
    assert_eq!(dep_ids(&comp2["dependencies"]), vec!["comp3@0.0.2"]);
    assert!(
        flat_ids(&comp2["flattenedDependencies"]).contains(&"comp3@0.0.2".into()),
        "{comp2}"
    );
    let comp1 = version_obj(&h, "remote-scope/comp1", "0.0.2");
    assert_eq!(dep_ids(&comp1["dependencies"]), vec!["comp2@0.0.2"]);
    let flat = flat_ids(&comp1["flattenedDependencies"]);
    assert!(
        flat.contains(&"comp2@0.0.2".into()) && flat.contains(&"comp3@0.0.2".into()),
        "{flat:?}"
    );
    let status = h.status();
    assert_eq!(len(&status["modifiedComponents"]), 0, "{status}");
    assert_eq!(
        bare_ids(&status["stagedComponents"]),
        vec![
            "remote-scope/comp1",
            "remote-scope/comp2",
            "remote-scope/comp3"
        ]
    );

    // with --skip-auto-tag
    restore_ws(&h, &before);
    h.bit("tag comp3 --skip-auto-tag");
    let bm = h.bitmap();
    assert_eq!(bm["comp1"]["version"], "0.0.1");
    assert_eq!(bm["comp2"]["version"], "0.0.1");
    assert_eq!(bm["comp3"]["version"], "0.0.2");
}

/// with cyclic dependencies (a/a → a/b ↔ a/c) › auto-tag pending a/a, a/b; tag auto-tags all with new versions; with
/// --ver the modified one gets it and the dependents a patch
#[test]
fn auto_tag_with_cyclic_dependencies() {
    let h = Helper::with_remote("remote-scope");
    h.write("a/b/b.js", "require('@remote-scope/a.c');");
    h.write(
        "a/c/c.js",
        "require('@remote-scope/a.b'); console.log('im c v1');",
    );
    h.write("a/a/a.js", "require('@remote-scope/a.b');");
    h.bit("add a/* --namespace a");
    h.bit("link");
    h.bit("tag --ignore-issues CircularDependencies");
    h.write(
        "a/c/c.js",
        "require('@remote-scope/a.b'); console.log('im c v2');",
    );
    let before = clone_ws(&h, "before");
    let status = h.status();
    assert_eq!(
        bare_ids(&status["autoTagPendingComponents"]),
        vec!["remote-scope/a/a", "remote-scope/a/b"],
        "{status}"
    );

    h.bit("tag --ignore-issues CircularDependencies");
    let dep = |id: &str, v: &str| {
        dep_ids(&version_obj(&h, &format!("remote-scope/{id}"), v)["dependencies"])
    };
    assert_eq!(dep("a/a", "0.0.2"), vec!["a/b@0.0.2"]);
    assert_eq!(dep("a/b", "0.0.2"), vec!["a/c@0.0.2"]);
    assert_eq!(dep("a/c", "0.0.2"), vec!["a/b@0.0.2"]);

    restore_ws(&h, &before);
    h.bit("tag --ver 2.0.0 --ignore-issues CircularDependencies");
    let dep = |id: &str, v: &str| {
        dep_ids(&version_obj(&h, &format!("remote-scope/{id}"), v)["dependencies"])
    };
    assert_eq!(dep("a/a", "0.0.2"), vec!["a/b@0.0.2"]);
    assert_eq!(dep("a/b", "0.0.2"), vec!["a/c@2.0.0"]);
    assert_eq!(dep("a/c", "2.0.0"), vec!["a/b@0.0.2"]);
    h.bit("export");
}

/// with same component as direct and indirect dependent › pending: a/a and a/b; a/a bumped once
#[test]
fn auto_tag_bumps_a_direct_and_indirect_dependent_once() {
    let h = Helper::with_remote("remote-scope");
    h.write(
        "a/a/a.js",
        "require('@remote-scope/a.b'); require('@remote-scope/a.c');",
    );
    h.write("a/b/b.js", "require('@remote-scope/a.c');");
    h.write("a/c/c.js", "console.log('im c v1');");
    h.bit("add a/* --namespace a");
    h.bit("link");
    h.bit("tag");
    h.bit("export");
    h.write("a/c/c.js", "console.log('im c v2');");
    let status = h.status();
    let pending = bare_ids(&status["autoTagPendingComponents"]);
    assert!(
        pending.contains(&"remote-scope/a/a".into())
            && pending.contains(&"remote-scope/a/b".into()),
        "{status}"
    );
    h.bit("tag a/c");
    let comp = h.json_plain("cat-component remote-scope/a/a");
    let versions: Vec<&String> = comp["versions"].as_object().unwrap().keys().collect();
    assert_eq!(versions, vec!["0.0.1", "0.0.2"]);
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/functionalities/dev-dependencies.e2e.ts

fn add_workspace_policy(h: &Helper, lifecycle: &str, name: &str, version: &str) {
    update_workspace_jsonc(h, |ws| {
        ws["teambit.dependencies/dependency-resolver"]["policy"][lifecycle][name] = json!(version);
    });
}

/// a spec file requiring chai and comp2 (comp2 also a runtime dependency): chai a dev package only, comp2 not a dev
/// dependency; without the runtime require comp2 becomes a dev dependency
#[test]
fn dev_dependencies_from_spec_files() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 3);
    h.write(
        "comp1/comp1.spec.js",
        "const expect = require('chai').expect;\nconst foo = require('@remote-scope/comp2');\ndescribe('comp1', () => { it('works', () => { expect(foo()).to.equal('comp2 and comp3'); }); });",
    );
    fake_package(&h, "chai", "4.1.2");
    add_workspace_policy(&h, "dependencies", "chai", "4.1.2");
    h.bit("link");
    let cloned = clone_ws(&h, "cloned");

    h.bit("tag");
    let v = version_obj(&h, "remote-scope/comp1", "0.0.1");
    assert_eq!(len(&v["devDependencies"]), 0, "{v}");
    assert_eq!(v["devPackageDependencies"]["chai"], "4.1.2", "{v}");
    assert!(v["packageDependencies"].get("chai").is_none(), "{v}");
    assert_eq!(dep_ids(&v["dependencies"]), vec!["comp2@0.0.1"]);
    let flat = flat_ids(&v["flattenedDependencies"]);
    assert!(
        flat.contains(&"comp2@0.0.1".into()) && flat.contains(&"comp3@0.0.1".into()),
        "{flat:?}"
    );

    // without dependencies and with dev-dependencies
    restore_ws(&h, &cloned);
    h.write("comp1/index.js", r#"console.log("foo")"#);
    h.bit("tag");
    let v = version_obj(&h, "remote-scope/comp1", "0.0.1");
    assert_eq!(dep_ids(&v["devDependencies"]), vec!["comp2@0.0.1"], "{v}");
    let flat = flat_ids(&v["flattenedDependencies"]);
    assert!(
        flat.contains(&"comp2@0.0.1".into()) && flat.contains(&"comp3@0.0.1".into()),
        "{flat:?}"
    );
    assert_eq!(len(&v["dependencies"]), 0, "{v}");
    assert_eq!(len(&h.status()["modifiedComponents"]), 0);
}

/// dev-dependency of a nested component that originated from a prod dep › the imported comp1's flattened deps: 3
#[test]
fn a_nested_dev_dependency_is_flattened() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 4);
    fs::rename(h.path("comp2/index.js"), h.path("comp2/foo.spec.js")).unwrap();
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/comp1 -x");
    let v = version_obj(&b, "remote-scope/comp1", "latest");
    assert_eq!(len(&v["flattenedDependencies"]), 3, "{v}");
}

/// dev-dependency of a nested component that originated from a dev dep; a dev-dependency that requires a prod one
#[test]
fn dev_dependencies_of_dev_dependencies_are_flattened() {
    let h = Helper::new();
    h.populate(4);
    for c in ["comp1", "comp2"] {
        fs::rename(
            h.path(&format!("{c}/index.js")),
            h.path(&format!("{c}/foo.spec.js")),
        )
        .unwrap();
        h.write(
            &format!("{c}/index.js"),
            &format!("module.exports = () => '{c}';"),
        );
    }
    h.bit("tag");
    let flat = flat_ids(&version_obj(&h, "my-scope/comp1", "latest")["flattenedDependencies"]);
    assert!(
        flat.iter().any(|f| f.starts_with("comp2@"))
            && flat.iter().any(|f| f.starts_with("comp3@")),
        "{flat:?}"
    );

    let h = Helper::new();
    h.populate(3);
    fs::rename(h.path("comp1/index.js"), h.path("comp1/foo.spec.js")).unwrap();
    h.write("comp1/index.js", "");
    h.bit("tag");
    let v = version_obj(&h, "my-scope/comp1", "latest");
    assert_eq!(len(&v["dependencies"]), 0, "{v}");
    assert_eq!(dep_ids(&v["devDependencies"]), vec!["comp2@0.0.1"], "{v}");
    assert!(
        flat_ids(&v["flattenedDependencies"])
            .iter()
            .any(|f| f.starts_with("comp3@")),
        "{v}"
    );
}

/// `deps remove <id> <pkg> --dev` writes `"-"` into the component's devDependencies policy (.bitmap)
#[test]
fn deps_remove_dev_writes_a_minus_policy() {
    let h = Helper::new();
    h.write(
        "comp1/index.js",
        "const isPositive = require('is-positive');",
    );
    h.bit("add comp1");
    h.bit("deps remove comp1 is-positive --dev");
    let bm = h.bitmap();
    assert_eq!(
        bm["comp1"]["config"]["teambit.dependencies/dependency-resolver"]["policy"]
            ["devDependencies"]["is-positive"],
        "-",
        "{bm}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/functionalities/peer-dependencies.e2e.ts

/// a workspace peer policy used in code: saved in peerPackageDependencies only; imported elsewhere the workspace is
/// clean; a peer policy not used in code: not saved
#[test]
fn a_used_peer_policy_is_saved_as_peer() {
    let h = Helper::with_remote("remote-scope");
    add_workspace_policy(&h, "peerDependencies", "chai", ">= 2.1.2 < 5");
    fake_package(&h, "chai", "2.4.0");
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo");
    let v = version_obj(&h, "remote-scope/bar/foo", "latest");
    assert_eq!(v["peerPackageDependencies"]["chai"], ">= 2.1.2 < 5", "{v}");
    assert!(v["packageDependencies"].get("chai").is_none(), "{v}");
    assert!(v["devPackageDependencies"].get("chai").is_none(), "{v}");
    let peers = shown_packages(&h, "bar/foo", "peer");
    assert_eq!(peers.get("chai"), Some(&json!(">= 2.1.2 < 5")), "{peers:?}");
    h.bit("export");

    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/foo -x");
    fake_package(&b, "chai", "2.4.0");
    b.bit("link");
    assert_clean(&b.status());

    let c = h.another_workspace("ws3", "my-scope");
    add_workspace_policy(&c, "peerDependencies", "chai", ">= 2.1.2 < 5");
    fake_package(&c, "chai", "2.4.0");
    c.write("bar/foo.js", "");
    c.bit("add bar -i bar/foo");
    c.bit("tag bar/foo");
    let v = version_obj(&c, "my-scope/bar/foo", "latest");
    assert!(v["peerPackageDependencies"].get("chai").is_none(), "{v}");
}

/// a component is a peer dependency (`deps set comp1 @my-scope/comp2@+ --peer`) › saved in the model as a peer, "+"
#[test]
fn a_component_set_as_a_peer_dependency() {
    let h = Helper::new();
    h.populate(2);
    h.bit("deps set comp1 @my-scope/comp2@+ --peer");
    h.bit("snap");
    let deps = show_fragment(&h, "comp1", "dependencies");
    let comp2 = deps
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["packageName"] == "@my-scope/comp2")
        .cloned()
        .unwrap_or_else(|| panic!("{deps}"));
    assert_eq!(comp2["lifecycle"], "peer", "{deps}");
    let v = version_obj(&h, "my-scope/comp1", "latest");
    let dr = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.dependencies/dependency-resolver")
        .unwrap()
        .clone();
    let d = dr["data"]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["packageName"] == "@my-scope/comp2")
        .cloned()
        .unwrap_or_else(|| panic!("{dr}"));
    assert_eq!(d["lifecycle"], "peer", "{d}");
    assert_eq!(d["versionRange"], "+", "{d}");
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/functionalities/workspace-config.e2e.ts

/// foo1, foo2 and bar requiring both (by package name; legacy: relative + `link --rewire`).
fn bar_requires_foo1_foo2(h: &Helper, scope: &str) {
    h.write("foo1/foo1.js", "");
    h.write("foo2/foo2.js", "");
    h.write(
        "bar/bar.js",
        &format!("require('@{scope}/utils.foo.foo1'); require('@{scope}/utils.foo.foo2'); "),
    );
    h.bit("add foo1 -i utils/foo/foo1");
    h.bit("add foo2 -i utils/foo/foo2");
    h.bit("add bar");
    h.bit("link");
}

/// ignoring a dependency component (variant policy "-") › not a dependency
#[test]
fn a_variant_minus_ignores_a_component_dependency() {
    let h = Helper::new();
    bar_requires_foo1_foo2(&h, "my-scope");
    assert_eq!(shown_component_deps(&h, "bar").len(), 2);
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { "@my-scope/utils.foo.foo1": "-" } }),
    );
    let deps = shown_component_deps(&h, "bar");
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert!(deps[0]["id"].as_str().unwrap().contains("foo2"), "{deps:?}");
}

/// `deps remove <id> <component-package>` (a "-" in the component's own policy) removes a component dependency
#[test]
fn deps_remove_of_a_component_dependency_removes_it() {
    let h = Helper::new();
    bar_requires_foo1_foo2(&h, "my-scope");
    h.bit("deps remove bar @my-scope/utils.foo.foo1");
    let deps = shown_component_deps(&h, "bar");
    assert_eq!(deps.len(), 1, "{deps:?}");
    assert_eq!(h.listed("my-scope/bar")["uses"], 1);
}

/// ignoring a missing package › no MissingPackagesDependenciesOnFs
#[test]
fn a_variant_minus_ignores_a_missing_package() {
    let h = Helper::new();
    h.write("bar/bar.js", "require('non-exist-package')");
    h.bit("add bar");
    assert!(
        issues_of(&h.status(), "my-scope/bar").contains(&"MissingPackagesDependenciesOnFs".into())
    );
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { "non-exist-package": "-" } }),
    );
    let status = h.status();
    assert!(
        !all_issues(&status).contains(&"MissingPackagesDependenciesOnFs".into()),
        "{status}"
    );
}

/// ignoring an existing package (runtime) and an existing dev package
#[test]
fn a_variant_minus_ignores_existing_packages() {
    let h = Helper::new();
    fake_package(&h, "existing-package", "4.4.2");
    fake_package(&h, "another-existing-package", "4.4.2");
    h.write(
        "bar/bar.js",
        "require('existing-package'); require('another-existing-package');",
    );
    h.bit("add bar");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { "existing-package": "-" } }),
    );
    let runtime = shown_packages(&h, "bar", "runtime");
    assert_eq!(
        runtime
            .get("another-existing-package")
            .and_then(Value::as_str)
            .map(|v| v.trim_start_matches(['^', '~'])),
        Some("4.4.2"),
        "{runtime:?}"
    );
    assert!(!runtime.contains_key("existing-package"), "{runtime:?}");

    let h = Helper::new();
    fake_package(&h, "existing-package", "4.4.2");
    fake_package(&h, "another-existing-package", "4.4.2");
    h.write("bar/bar.js", "");
    h.write(
        "bar/bar.spec.js",
        "require('existing-package'); require('another-existing-package');",
    );
    h.bit("add bar");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "devDependencies": { "existing-package": "-" } }),
    );
    assert!(shown_packages(&h, "bar", "runtime").is_empty());
    let dev = shown_packages(&h, "bar", "dev");
    assert!(
        dev.contains_key("another-existing-package") && !dev.contains_key("existing-package"),
        "{dev:?}"
    );
}

/// ignoring dependencies components entire flow › removed from the model, overrides saved, not modified; imported
/// elsewhere: clean, no diff
#[test]
fn a_variant_minus_entire_flow() {
    let h = Helper::with_remote("remote-scope");
    bar_requires_foo1_foo2(&h, "remote-scope");
    h.bit("tag");
    h.bit("export");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { "@remote-scope/utils.foo.foo2": "-" } }),
    );
    h.bit("tag bar");
    let v = version_obj(&h, "remote-scope/bar", "latest");
    assert_eq!(len(&v["dependencies"]), 1, "{v}");
    assert_eq!(
        v["overrides"]["dependencies"]["@remote-scope/utils.foo.foo2"], "-",
        "{v}"
    );
    assert!(!has_id(
        &h.status()["modifiedComponents"],
        "remote-scope/bar"
    ));
    h.bit("export");

    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/** -x");
    b.bit("link");
    assert_clean(&b.status());
    let j = b.json("diff bar");
    assert!(
        j.as_array().unwrap().iter().all(|c| c["hasDiff"] != true),
        "{j}"
    );
}

/// manually adding dependencies › a package moved from dependencies to peerDependencies; a peer version not in
/// package.json; a "+" peer that isn't installed: MissingPackagesDependenciesOnFs
#[test]
fn a_variant_adds_peer_packages() {
    let h = Helper::new();
    h.write("bar/foo.js", "import chai from 'chai';");
    fake_package(&h, "chai", "2.2.0");
    h.write("package.json", r#"{ "dependencies": { "chai": "2.2.0" } }"#);
    h.bit("add bar -i bar/foo");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { "chai": "-" }, "peerDependencies": { "chai": "+" } }),
    );
    assert!(
        shown_packages(&h, "bar/foo", "runtime").is_empty(),
        "{:?}",
        shown_packages(&h, "bar/foo", "runtime")
    );
    assert_eq!(
        shown_packages(&h, "bar/foo", "peer").get("chai"),
        Some(&json!("2.2.0"))
    );

    let h = Helper::new();
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "peerDependencies": { "chai": "2.2.0" } }),
    );
    assert_eq!(
        shown_packages(&h, "bar/foo", "peer").get("chai"),
        Some(&json!("2.2.0"))
    );

    let h = Helper::new();
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    set_policy_to_variant(&h, "bar", json!({ "peerDependencies": { "chai": "+" } }));
    let status = h.status();
    let data = issue_data(
        &status,
        "my-scope/bar/foo",
        "MissingPackagesDependenciesOnFs",
    )
    .to_string();
    assert!(data.contains("chai"), "{status}");
}

// ---------------------------------------------------------------------------------------------------------------
// e2e/functionalities/binary-files.e2e.ts, dynamic-namespaces.e2e.ts, components-index.e2e.ts, merge.e2e.ts

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89, 0xff, 0x00, 0x0d, 0x0a, 0x00,
];

/// exporting a PNG file in addition to a .js file; a PNG as the only file: imported byte for byte
#[test]
fn png_files_round_trip() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "module.exports = 'foo';");
    fs::write(h.path("bar/png_fixture.png"), PNG).unwrap();
    h.bit("add bar -m foo.js -i bar/foo");
    h.write("baz/.keep", "");
    h.remove("baz/.keep");
    fs::write(h.path("baz/png_fixture.png"), PNG).unwrap();
    h.bit("add baz -m png_fixture.png -i baz/png");
    h.bit("tag --ignore-issues *");
    h.bit("export");
    assert!(!h.path("node_modules/undefined").exists());
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/foo -x");
    b.bit("import remote-scope/baz/png -p components/baz/png -x");
    let bar_dir = b.bitmap()["bar/foo"]["rootDir"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        fs::read(b.path(&format!("{bar_dir}/png_fixture.png"))).unwrap(),
        PNG
    );
    assert_eq!(
        fs::read(b.path("components/baz/png/png_fixture.png")).unwrap(),
        PNG
    );
}

const VERY_LONG_NAME: &str = "this/is/a/very/large/name/for/a/component";

/// multi-level namespace › model name; status staged; list; show; after import: nested directories
#[test]
fn a_multi_level_namespace() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", FOO_FIXTURE);
    h.bit(&format!("add bar -i {VERY_LONG_NAME}"));
    h.bit("tag");
    assert_eq!(
        h.json_plain(&format!("cat-component {VERY_LONG_NAME}"))["name"],
        VERY_LONG_NAME
    );
    assert!(has_id(
        &h.status()["stagedComponents"],
        &format!("remote-scope/{VERY_LONG_NAME}")
    ));
    h.listed(&format!("remote-scope/{VERY_LONG_NAME}"));
    let id = show_fragment(&h, VERY_LONG_NAME, "id");
    assert!(
        id.as_str()
            .unwrap()
            .starts_with(&format!("remote-scope/{VERY_LONG_NAME}")),
        "{id}"
    );
    h.bit("export");
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit(&format!("import remote-scope/{VERY_LONG_NAME} -x"));
    assert!(
        b.path(&format!("remote-scope/{VERY_LONG_NAME}/foo.js"))
            .is_file(),
        "{}",
        b.bitmap()
    );
}

/// import a component with same id string as a local different component › refused (also after tagging)
#[test]
fn importing_an_id_a_local_component_has_is_refused() {
    let h = Helper::with_remote("remote-scope");
    h.write("foo/foo.js", FOO_FIXTURE);
    h.bit("add foo -i foo");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "remote-scope");
    b.write("bar/foo.js", "module.exports = 'local and different';");
    b.bit("add bar -i foo");
    b.fails("import remote-scope/foo -x");
    assert_eq!(b.bitmap()["foo"]["rootDir"], "bar");
    assert_eq!(
        b.read("bar/foo.js"),
        "module.exports = 'local and different';",
        "the local files are kept"
    );
    b.bit("tag");
    b.fails("import remote-scope/foo -x");
    assert_eq!(b.bitmap()["foo"]["rootDir"], "bar");
}

/// scope components index (.bit/index.json): an entry per component after tag; the scope after export; none after
/// remove; one after import
#[test]
fn the_scope_components_index() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "module.exports = 'foo';");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    let index = || -> Value { serde_json::from_str(&h.read(".bit/index.json")).unwrap() };
    let i = index();
    assert_eq!(len(&i["components"]), 1, "{i}");
    let c = &i["components"][0];
    assert!(
        c.get("id").is_some() && c.get("hash").is_some() && c["isSymlink"] == false,
        "{i}"
    );
    h.bit("export");
    assert!(
        index()["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"]["scope"] == "remote-scope"),
        "{}",
        index()
    );
    h.bit("remove bar/foo --silent");
    assert_eq!(len(&index()["components"]), 0, "{}", index());
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/foo -x");
    let i: Value = serde_json::from_str(&b.read(".bit/index.json")).unwrap();
    assert_eq!(len(&i["components"]), 1, "{i}");
}

/// re-exporting/importing an existing version › a diverged 0.0.2 can't be exported
#[test]
fn re_exporting_an_existing_version_fails() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", "module.exports = 'foo';");
    h.bit("add bar -i bar/foo");
    h.write("bar2/foo2.js", "module.exports = 'foo2';");
    h.bit("add bar2 -i bar2/foo2");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "remote-scope");
    b.bit("import remote-scope/bar/foo -x");
    b.bit("import remote-scope/bar2/foo2 -x");
    let with_v1 = clone_ws(&b, "v1");
    b.bit("tag bar/foo --unmodified");
    b.bit("tag bar2/foo2 --unmodified");
    b.bit("export");
    restore_ws(&b, &with_v1);
    b.bit("tag bar/foo --unmodified");
    b.bit("tag bar2/foo2 --unmodified");
    b.fails("export");
    assert_eq!(b.listed("remote-scope/bar/foo")["stagedVersions"], 1);
}

// ---------------------------------------------------------------------------------------------------------------
// frontend scopes

/// The dependency-resolver data's dependencies `show --json` lists for `id`.
fn shown_deps(h: &Helper, id: &str) -> Vec<Value> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|e| e["id"] == "teambit.dependencies/dependency-resolver")
                })
                .cloned()
        })
        .unwrap_or_else(|| panic!("no dependency-resolver config for {id}: {show}"))["data"]
        ["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// A package configured both as a dependency and as a peer of a component: legacy's merged policy has the peer
/// first, so it stays a peer (with the peer's range).
#[test]
fn a_package_both_a_dependency_and_a_peer_in_config_stays_a_peer() {
    let h = Helper::new();
    h.write(
        "styler/index.js",
        "module.exports = require('css-engine');\n",
    );
    h.bit("add styler");
    set_policy_to_variant(
        &h,
        "styler",
        json!({ "dependencies": { "css-engine": "4.0.4" }, "peerDependencies": { "css-engine": "^3.0.0" } }),
    );
    let deps = shown_deps(&h, "styler");
    let dep = deps
        .iter()
        .find(|d| d["id"] == "css-engine")
        .unwrap_or_else(|| panic!("no css-engine: {deps:?}"));
    assert_eq!(dep["lifecycle"], "peer", "{dep}");
    assert_eq!(dep["version"], "^3.0.0", "{dep}");
}

/// `@bit-ignore` after another directive in the comment right above the import (`// @ts-ignore @bit-ignore`): the
/// import is skipped, as legacy's TypeScript detective skips it (a federated module, not a package).
#[test]
fn bit_ignore_after_another_directive_skips_the_import() {
    let h = Helper::new();
    h.write("consumer/index.tsx", "// @ts-ignore @bit-ignore\nimport { Button } from 'remote-producer/button';\nexport const C = Button;\n");
    h.bit("add consumer");
    let status = h.status();
    assert!(
        !all_issues(&status).contains(&"MissingPackagesDependenciesOnFs".into()),
        "{status}"
    );
}

/// `require.resolve('./config/x.js')` where the component has `config/x.cjs`: legacy's processMissing takes a missing
/// file with an extension as fine when a file of the component has the same path without it.
#[test]
fn a_missing_file_with_another_extension_in_the_component_is_not_an_issue() {
    let h = Helper::new();
    h.write("my-env/my-env.ts", "export const formatter = require.resolve('./config/format.config.js');\nexport const other = require.resolve('./config/nowhere.js');\n");
    h.write("my-env/config/format.config.cjs", "module.exports = {};\n");
    h.bit("add my-env");
    let status = h.status();
    let missing = issue_data(&status, "my-scope/my-env", "MissingDependenciesOnFs").to_string();
    assert!(!missing.contains("format.config"), "{status}");
    assert!(missing.contains("nowhere"), "{status}");
}

// ---------------------------------------------------------------------------------------------------------------
// JSON parity with legacy: MissingManuallyConfiguredPackages, MissingDists, currentLaneId, workspaceIssues

/// `comp1`'s .bitmap config set to `config` (the header kept).
fn set_bitmap_config(h: &Helper, id: &str, config: Value) {
    let text = h.read(".bitmap");
    let header = &text[..text.find('{').unwrap()];
    let mut b = h.bitmap();
    b[id]["config"] = config;
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(&b).unwrap()),
    );
}

/// The issue object of `kind` on `id` in `status --json`.
fn issue_obj(status: &Value, id: &str, kind: &str) -> Option<Value> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["id"] == id)
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .find(|i| i["type"] == kind)
}

/// packages the component's config forces (dependency-resolver policy) that aren't installed › legacy's
/// MissingManuallyConfiguredPackages (apply-overrides' getDependenciesToAddManually): a tag blocker, the packages in
/// legacy's order (dependencies, then devDependencies), a `+` one too - and not MissingPackagesDependenciesOnFs; snap
/// blocks on it; `teambit.component/issues` `ignoreIssues` (workspace.jsonc or the component's config) removes it
#[test]
fn forced_packages_not_installed_are_missing_manually_configured() {
    let h = Helper::new();
    // (the case's workspace ignores the issue, as legacy's e2e workspaces: not here)
    let ws_text = h.read("workspace.jsonc");
    let mut ws: Value = serde_json::from_str(&strip_jsonc(&ws_text)).unwrap();
    ws.as_object_mut()
        .unwrap()
        .remove("teambit.component/issues");
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&ws).unwrap(),
    );
    h.populate(1);
    let policy = json!({ "policy": { "devDependencies": { "@types/jest": "29.5.14" }, "dependencies": { "is-positive": "+" } } });
    set_bitmap_config(
        &h,
        "comp1",
        json!({ "teambit.dependencies/dependency-resolver": policy }),
    );
    let status = h.status();
    let issue = issue_obj(
        &status,
        "my-scope/comp1",
        "MissingManuallyConfiguredPackages",
    )
    .unwrap_or_else(|| panic!("{status}"));
    // (the default env's forced dev packages too - its @types/jest is the config's)
    assert_eq!(
        issue["data"],
        json!(["is-positive", "@types/jest", "@types/node"]),
        "{issue}"
    );
    assert_eq!(issue["isTagBlocker"], true, "{issue}");
    assert_eq!(
        issue["description"], "missing packages that were manually set",
        "{issue}"
    );
    assert_eq!(issue["solution"], "run \"bit install\"", "{issue}");
    assert_eq!(
        issue["dataAsString"], "          is-positive, @types/jest, @types/node",
        "{issue}"
    );
    assert!(
        !issues_of(&status, "my-scope/comp1").contains(&"MissingPackagesDependenciesOnFs".into()),
        "{status}"
    );
    let err = h.fails("snap -m snap");
    assert!(err.contains("MissingManuallyConfiguredPackages"), "{err}");
    // ignored by the component's config
    set_bitmap_config(
        &h,
        "comp1",
        json!({ "teambit.dependencies/dependency-resolver": policy, "teambit.component/issues": { "ignoreIssues": ["MissingManuallyConfiguredPackages"] } }),
    );
    assert!(
        !all_issues(&h.status()).contains(&"MissingManuallyConfiguredPackages".into()),
        "{}",
        h.status()
    );
    // ignored by workspace.jsonc
    set_bitmap_config(
        &h,
        "comp1",
        json!({ "teambit.dependencies/dependency-resolver": policy }),
    );
    ws["teambit.component/issues"] =
        json!({ "ignoreIssues": ["MissingManuallyConfiguredPackages"] });
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&ws).unwrap(),
    );
    assert!(
        !all_issues(&h.status()).contains(&"MissingManuallyConfiguredPackages".into()),
        "{}",
        h.status()
    );
}

/// a new component with no env configured has the default env's forced packages (teambit.harmony/node's @types/jest,
/// @types/node) as its first snap records them: not installed, they're missing before the snap too - not only once
/// it's tagged, when `snap --unmodified` would be the first to stop on them
#[test]
fn new_component_has_the_default_envs_forced_packages() {
    let h = Helper::new();
    let ws_text = h.read("workspace.jsonc");
    let mut ws: Value = serde_json::from_str(&strip_jsonc(&ws_text)).unwrap();
    ws.as_object_mut()
        .unwrap()
        .remove("teambit.component/issues");
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&ws).unwrap(),
    );
    h.populate(1);
    let missing = |status: &Value| {
        issue_obj(
            status,
            "my-scope/comp1",
            "MissingManuallyConfiguredPackages",
        )
        .map(|i| i["data"].clone())
    };
    let status = h.status();
    assert_eq!(
        missing(&status),
        Some(json!(["@types/jest", "@types/node"])),
        "{status}"
    );
    h.bit("tag --ignore-issues MissingManuallyConfiguredPackages");
    let status = h.status();
    assert_eq!(
        missing(&status),
        Some(json!(["@types/jest", "@types/node"])),
        "{status}"
    );
}

/// a forced package that is installed isn't missing
#[test]
fn forced_packages_installed_are_not_missing() {
    let h = Helper::new();
    h.populate(1);
    h.write(
        "node_modules/is-positive/package.json",
        r#"{ "name": "is-positive", "version": "1.0.0" }"#,
    );
    h.write("node_modules/is-positive/index.js", "module.exports = 1;");
    set_bitmap_config(
        &h,
        "comp1",
        json!({ "teambit.dependencies/dependency-resolver": { "policy": { "dependencies": { "is-positive": "1.0.0" } } } }),
    );
    let status = h.status();
    assert!(
        !all_issues(&status).contains(&"MissingManuallyConfiguredPackages".into()),
        "{status}"
    );
}

/// a component never compiled, its env (legacy's default, teambit.harmony/node) has a compiler › MissingDists, not a
/// blocker (legacy's compiler addMissingDistsIssue: no compile record needed); compiled › none
#[test]
fn never_compiled_has_missing_dists() {
    let h = Helper::new();
    h.populate(1);
    let status = h.status();
    let issue =
        issue_obj(&status, "my-scope/comp1", "MissingDists").unwrap_or_else(|| panic!("{status}"));
    assert_eq!(issue["isTagBlocker"], false, "{issue}");
    assert_eq!(issue["data"], true, "{issue}");
    h.bit("compile");
    assert!(
        !all_issues(&h.status()).contains(&"MissingDists".into()),
        "{}",
        h.status()
    );
}

/// a harmony-style env (`*.bit-env.js` with `compiler()`, no getCompiler) › no MissingDists: legacy asks
/// `environment.getCompiler?.()`, which such an env doesn't answer
#[test]
fn harmony_style_env_has_no_missing_dists() {
    let h = Helper::new();
    h.write("envs/my-env/my-env.bit-env.js", "class MyEnv {\n  constructor() { this.name = 'my-env'; }\n  compiler() { return { getDistDir: () => 'dist' }; }\n}\nmodule.exports = MyEnv;\nmodule.exports.default = MyEnv;\n");
    h.write(
        "envs/my-env/index.js",
        "module.exports = require('./my-env.bit-env');\n",
    );
    h.bit("add envs/my-env");
    h.write("comp1/index.js", "module.exports = 1;");
    h.bit("add comp1");
    h.bit("env set comp1 my-scope/my-env");
    h.bit("link");
    let status = h.status();
    assert!(
        !issues_of(&status, "my-scope/comp1").contains(&"MissingDists".into()),
        "{status}"
    );
}

/// `currentLaneId` on main: legacy's default lane id, `<the local scope's name>/main` (consumer.getDefaultLaneId), which
/// `LaneId.parse` accepts; `workspaceIssues` is there, empty
#[test]
fn current_lane_id_on_main_is_the_default_lane_id() {
    let h = Helper::new();
    h.populate(1);
    let status = h.status();
    let scope_json = h.path(".bit/scope.json");
    let scope_json = if scope_json.exists() {
        scope_json
    } else {
        h.path(".git/bit/scope.json")
    };
    let name = serde_json::from_str::<Value>(&fs::read_to_string(&scope_json).unwrap()).unwrap()
        ["name"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(status["currentLaneId"], format!("{name}/main"), "{status}");
    assert_eq!(status["workspaceIssues"], json!([]), "{status}");
}
