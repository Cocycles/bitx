//! Workspace config overrides (e2e/functionalities/workspace-config.e2e.ts): a variant's dependency-resolver policy
//! ignoring ("-") component and package dependencies, the entire flow (tag, import, un-ignoring on the imported
//! component), and manually added peer packages ("+" or a version).
//!
//! Already covered in `status_deps.rs`: "ignoring a dependency component › should not add the removed dependency"
//! (`a_variant_minus_ignores_a_component_dependency`), "ignoring a missing package"
//! (`a_variant_minus_ignores_a_missing_package`), both "should ignore the specified package but keep other packages
//! intact" (`a_variant_minus_ignores_existing_packages`), the entire flow's "should remove the dependency from the
//! model", "should save the overrides data into the model", "should not show the component as modified", and after
//! import "bit status should not show the component as modified" / "bit diff should not show any diff"
//! (`a_variant_minus_entire_flow`), and "should ignore the specified package from dependencies", both "should add the
//! specified package to peerDependencies" and "should show a missing package in status"
//! (`a_variant_adds_peer_packages`). This file ports the rest.
//!
//! Translation notes:
//! - `showComponentParsed(id)` is `bit show <id> --json --legacy` (the ConsumerComponent JSON); its
//!   `manuallyRemovedDependencies` / `manuallyAddedDependencies` (what the overrides removed from / added to the
//!   detected dependencies) are in bitx's `show --json --legacy`.
//! - `showComponent('bar/foo')` not containing `chai"` is `show bar/foo --json`'s dependencies without `chai`.
//! - `ejectConf(id)` is `bit eject-conf`; `componentJson.removeExtension(ext, id)` deletes the
//!   extension from the component's component.json. "modified components" in `bit status` is `status --json`'s
//!   `modifiedComponents`; `bit diff bar --verbose` showing the overrides change is `diff bar --json` naming the
//!   un-ignored dependency.
//! - `linkAndRewire()` after relative requires is written as package-name requires + `link`.
//! - `npm.addFakeNpmPackage(name)` is a package.json + index.js in node_modules.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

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

/// Drop trailing commas (`,` followed by `]` or `}`) that removed comments leave behind.
fn drop_trailing_commas(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut in_str = false;
    for (i, &c) in b.iter().enumerate() {
        if in_str {
            if c == '"' && b[i - 1] != '\\' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == ','
            && b[i + 1..]
                .iter()
                .find(|c| !c.is_whitespace())
                .is_some_and(|n| *n == ']' || *n == '}')
        {
            continue;
        }
        out.push(c);
    }
    out
}

/// `workspaceJsonc.setPolicyToVariant(variant, policy)`.
fn set_policy_to_variant(h: &Helper, variant: &str, policy: Value) {
    let s = drop_trailing_commas(&strip_jsonc(&h.read("workspace.jsonc")));
    let mut ws: Value =
        serde_json::from_str(&s).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"));
    ws["teambit.workspace/variants"][variant][DR] = json!({ "policy": policy });
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&ws).unwrap(),
    );
}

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

/// `showComponentParsed(id)`: `bit show <id> --json --legacy`.
fn show_legacy(h: &Helper, id: &str) -> Value {
    let out = h.bit(&format!("show {id} --json --legacy"));
    serde_json::from_str(&out[out.find('{').unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("show {id} --json --legacy: {e}\n{out}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn is_modified(h: &Helper, id: &str) -> bool {
    h.status()["modifiedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| {
            let s = c
                .as_str()
                .map(str::to_string)
                .or_else(|| c["id"].as_str().map(str::to_string))
                .unwrap_or_default();
            s == id || s.starts_with(&format!("{id}@"))
        })
}

// ------------------------------------------------------------------------------------------------------------------
// ignoring packages dependencies

/// ignoring an existing package (before): bar requires existing-package and another-existing-package; the variant
/// ignores existing-package.
fn ignoring_an_existing_package() -> Helper {
    let h = Helper::new();
    fake_package(&h, "existing-package", "1.0.0");
    fake_package(&h, "another-existing-package", "1.0.0");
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
    h
}

/// overrides components › ignoring packages dependencies › ignoring an existing package › should show the package as
/// ignored
#[test]
fn an_ignored_package_is_shown_as_manually_removed() {
    let h = ignoring_an_existing_package();
    let show = show_legacy(&h, "bar");
    assert!(
        strings(&show["manuallyRemovedDependencies"]["dependencies"])
            .contains(&"existing-package".into()),
        "{show}"
    );
}

/// ignoring an existing devDependency package (before): bar.spec.js requires both packages; the variant ignores
/// existing-package from devDependencies.
fn ignoring_an_existing_dev_package() -> Helper {
    let h = Helper::new();
    fake_package(&h, "existing-package", "1.0.0");
    fake_package(&h, "another-existing-package", "1.0.0");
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
    h
}

/// overrides components › ignoring packages dependencies › ignoring an existing devDependency package › should show
/// the package as ignored
#[test]
fn an_ignored_dev_package_is_shown_as_manually_removed() {
    let h = ignoring_an_existing_dev_package();
    let show = show_legacy(&h, "bar");
    assert!(
        strings(&show["manuallyRemovedDependencies"]["devDependencies"])
            .contains(&"existing-package".into()),
        "{show}"
    );
}

/// overrides components › ignoring packages dependencies › ignoring an existing devDependency package › should not
/// confuse ignore of dependencies with ignore of devDependencies
#[test]
fn an_ignored_dev_package_is_not_a_removed_runtime_dependency() {
    let h = ignoring_an_existing_dev_package();
    let show = show_legacy(&h, "bar");
    assert!(show["manuallyRemovedDependencies"].is_object(), "{show}");
    assert!(
        show["manuallyRemovedDependencies"]
            .get("dependencies")
            .is_none(),
        "{show}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// ignoring dependencies components entire flow

/// (before, through "importing the component"): foo1, foo2 and bar (requiring both) tagged and exported; the variant
/// ignores foo2 for bar; bar tagged and exported again; a fresh workspace imports everything.
fn imported_with_an_ignored_dependency() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("foo1/foo1.js", "");
    h.write("foo2/foo2.js", "");
    h.write(
        "bar/bar.js",
        &format!("require('@{R}/utils.foo.foo1'); require('@{R}/utils.foo.foo2'); "),
    );
    h.bit("add foo1 -i utils/foo/foo1");
    h.bit("add foo2 -i utils/foo/foo2");
    h.bit("add bar");
    h.bit("link");
    h.bit("tag");
    h.bit("export");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "dependencies": { format!("@{R}/utils.foo.foo2"): "-" } }),
    );
    h.bit("tag bar");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/** -x"));
    b.bit("link");
    (h, b)
}

/// changing the imported component to not ignore the dependency (before): `eject-conf bar`, then the
/// dependency-resolver extension removed from its component.json.
fn un_ignored(b: &Helper) {
    b.bit("eject-conf bar");
    let dir = b.bitmap()["bar"]["rootDir"].as_str().unwrap().to_string();
    let path = format!("{dir}/component.json");
    let mut cj: Value = serde_json::from_str(&b.read(&path)).unwrap();
    cj["extensions"].as_object_mut().unwrap().remove(DR);
    b.write(&path, &serde_json::to_string_pretty(&cj).unwrap());
}

/// ignoring dependencies components entire flow › tagging the component › importing the component › changing the
/// imported component to not ignore the dependency › bit status should show the component as modified
#[test]
fn un_ignoring_on_the_imported_component_is_a_modification() {
    let (_h, b) = imported_with_an_ignored_dependency();
    un_ignored(&b);
    assert!(is_modified(&b, &format!("{R}/bar")));
}

/// ignoring dependencies components entire flow › tagging the component › importing the component › changing the
/// imported component to not ignore the dependency › bit diff should show the overrides differences
#[test]
fn un_ignoring_on_the_imported_component_diffs_the_overrides() {
    let (_h, b) = imported_with_an_ignored_dependency();
    un_ignored(&b);
    let diff = b.json("diff bar");
    let entry = diff
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str().is_some_and(|i| i.contains("bar")))
        .cloned()
        .unwrap();
    assert_eq!(entry["hasDiff"], true, "{diff}");
    assert!(
        entry.to_string().contains(&format!("@{R}/utils.foo.foo2")),
        "{diff}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// manually adding dependencies

/// moving a package from dependencies to peerDependencies (before): bar/foo imports chai (2.2.0 in node_modules and
/// package.json); the variant removes it from dependencies and adds it ("+") to peerDependencies.
fn chai_moved_to_peers() -> Helper {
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
    h
}

/// overrides components › manually adding dependencies › moving a package from dependencies to peerDependencies ›
/// should show the package as ignored from dependencies
#[test]
fn a_moved_package_is_shown_as_removed_from_dependencies() {
    let h = chai_moved_to_peers();
    let show = show_legacy(&h, "bar/foo");
    assert!(
        strings(&show["manuallyRemovedDependencies"]["dependencies"]).contains(&"chai".into()),
        "{show}"
    );
}

/// overrides components › manually adding dependencies › moving a package from dependencies to peerDependencies ›
/// should show the package as manually added to peerDependencies
#[test]
fn a_moved_package_is_shown_as_added_to_peers() {
    let h = chai_moved_to_peers();
    let show = show_legacy(&h, "bar/foo");
    assert_eq!(
        show["manuallyAddedDependencies"]["peerDependencies"],
        json!(["chai@2.2.0"]),
        "{show}"
    );
}

/// overrides components › manually adding dependencies › adding a package with version that does not exist in
/// package.json › should show the package as manually added to peerDependencies
#[test]
fn a_peer_with_a_version_is_shown_as_manually_added() {
    let h = Helper::new();
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    set_policy_to_variant(
        &h,
        "bar",
        json!({ "peerDependencies": { "chai": "2.2.0" } }),
    );
    let show = show_legacy(&h, "bar/foo");
    assert_eq!(
        show["manuallyAddedDependencies"]["peerDependencies"],
        json!(["chai@2.2.0"]),
        "{show}"
    );
}

/// overrides components › manually adding dependencies › adding a package without version that does not exist in
/// package.json › should not show the package in dependencies
#[test]
fn a_plus_peer_that_is_not_installed_is_not_a_dependency() {
    let h = Helper::new();
    h.write("bar/foo.js", "import chai from 'chai';");
    h.bit("add bar -i bar/foo");
    set_policy_to_variant(&h, "bar", json!({ "peerDependencies": { "chai": "+" } }));
    let show = h.json("show bar/foo");
    let deps = show
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["title"] == "dependencies")
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null);
    assert!(
        !deps
            .as_array()
            .into_iter()
            .flatten()
            .any(|d| d["id"] == "chai"),
        "{deps}"
    );
}
