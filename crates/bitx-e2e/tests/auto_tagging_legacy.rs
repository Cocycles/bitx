//! Auto tagging (e2e/functionalities/auto-tagging.e2e.ts): tagging a dependency tags its dependents, with the new
//! versions in their dependencies and flattenedDependencies; cycles; `--ver`; a direct-and-indirect dependent bumped once.
//!
//! Already covered by status_deps.rs (section "e2e/functionalities/auto-tagging.e2e.ts",
//! `auto_tag_with_dependencies_of_dependencies`): the whole "with dependencies of dependencies" describe (incl.
//! --skip-auto-tag). status_deps.rs's cyclic and direct/indirect cases use a different graph (a → b ↔ c) and skip the
//! re-import and flattenedDependencies checks, so those two describes are ported here in full, with legacy's graphs.
//!
//! Translation notes: `bit details` showing `bar/a@0.0.2` is the component's version (`list --json` localVersion);
//! "3 component(s) tagged" is checked as those three at the new version. `catComponent('<id>@latest')` is the head's
//! Version object (`cat-component` → `cat-object`). legacy's relative requires (`../b/b`), rewired by
//! `linkAndRewire`, are written as the package names it rewires to (`@remote-scope/bar.b`). `listRemoteScopeParsed` is
//! `bit list <remote> --json`. Imports pass -x then `link` (no packages to install).

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote-scope";

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        let ft = e.file_type().unwrap();
        if ft.is_symlink() {
            symlink(fs::read_link(&p).unwrap(), &t).unwrap();
        } else if ft.is_dir() {
            copy_dir(&p, &t);
        } else {
            fs::copy(&p, &t).unwrap();
        }
    }
}

fn clone_ws(h: &Helper, name: &str) -> PathBuf {
    let dst = h.root.join(format!("clone-{name}"));
    let _ = fs::remove_dir_all(&dst);
    copy_dir(&h.ws, &dst);
    dst
}

fn restore_ws(h: &Helper, from: &Path) {
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(from, &h.ws);
}

/// `bit <line>` whose output is JSON.
fn plain(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
}

/// `catComponent('<id>@latest')`: the head's Version object.
fn latest(h: &Helper, name: &str) -> Value {
    let comp = plain(h, &format!("cat-component {R}/{name}"));
    let head = comp["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head: {comp}"))
        .to_string();
    plain(h, &format!("cat-object {head}"))
}

/// `dependencies[0].id` as `name@version`.
fn first_dep(v: &Value) -> String {
    let d = &v["dependencies"][0]["id"];
    format!(
        "{}@{}",
        d["name"].as_str().unwrap_or_default(),
        d["version"].as_str().unwrap_or_default()
    )
}

/// `flattenedDependencies` as `scope/name@version`.
fn flat(v: &Value) -> Vec<String> {
    v["flattenedDependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            format!(
                "{}/{}@{}",
                d["scope"].as_str().unwrap_or_default(),
                d["name"].as_str().unwrap_or_default(),
                d["version"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

fn assert_flat_has(v: &Value, want: &[&str]) {
    let got = flat(v);
    for w in want {
        assert!(got.contains(&format!("{R}/{w}")), "{w} not in {got:?}");
    }
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.as_str()
                .map(str::to_string)
                .or_else(|| e["id"].as_str().map(str::to_string))
        })
        .map(|i| i.split('@').next().unwrap().to_string())
        .collect()
}

fn version_of(h: &Helper, name: &str) -> Value {
    h.listed(&format!("{R}/{name}"))["localVersion"].clone()
}

// ---------------------------------------------------------------------------------------------------------------
// with cyclic dependencies (bar/a → bar/b → bar/c → bar/a)

fn cyclic() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.write("bar/a/a.js", "require('@remote-scope/bar.b');");
    h.write("bar/b/b.js", "require('@remote-scope/bar.c');");
    h.write(
        "bar/c/c.js",
        "require('@remote-scope/bar.a'); console.log(\"I am C v1\")",
    );
    h.bit("add bar/* -n bar");
    h.bit("link");
    h.bit("tag --ignore-issues CircularDependencies");
    h.write(
        "bar/c/c.js",
        "require('@remote-scope/bar.a'); console.log(\"I am C v2\")",
    );
    h.bit("link");
    let before = clone_ws(&h, "before-tag");
    (h, before)
}

/// … › bit status should recognize the auto tag pending components
#[test]
fn cyclic_status_shows_the_auto_tag_pending() {
    let (h, _) = cyclic();
    let pending = ids(&h.status()["autoTagPendingComponents"]);
    assert!(pending.contains(&format!("{R}/bar/a")), "{pending:?}");
    assert!(pending.contains(&format!("{R}/bar/b")), "{pending:?}");
}

fn cyclic_tagged() -> Helper {
    let (h, _) = cyclic();
    h.bit("tag --ignore-issues CircularDependencies");
    h
}

/// … › tagging the components with auto-version-bump › should auto tag all dependents
#[test]
fn cyclic_tag_auto_tags_all_dependents() {
    let h = cyclic_tagged();
    for c in ["bar/a", "bar/b", "bar/c"] {
        assert_eq!(version_of(&h, c), "0.0.2", "{c}");
    }
}

/// … › should update the dependencies and the flattenedDependencies of the all dependents with the new versions
#[test]
fn cyclic_tag_updates_the_dependents_dependencies() {
    let h = cyclic_tagged();
    let a = latest(&h, "bar/a");
    assert_eq!(first_dep(&a), "bar/b@0.0.2");
    assert_flat_has(&a, &["bar/b@0.0.2", "bar/c@0.0.2"]);
    let b = latest(&h, "bar/b");
    assert_eq!(first_dep(&b), "bar/c@0.0.2");
    assert_flat_has(&b, &["bar/c@0.0.2", "bar/a@0.0.2"]);
}

/// … › should update the dependencies and the flattenedDependencies of the modified component with the cycle dependency
#[test]
fn cyclic_tag_updates_the_modified_components_dependencies() {
    let h = cyclic_tagged();
    let c = latest(&h, "bar/c");
    assert_eq!(first_dep(&c), "bar/a@0.0.2");
    assert_flat_has(&c, &["bar/a@0.0.2", "bar/b@0.0.2"]);
    assert_eq!(flat(&c).len(), 2, "{:?}", flat(&c));
}

fn cyclic_tagged_with_ver() -> Helper {
    let (h, before) = cyclic();
    restore_ws(&h, &before);
    h.bit("tag --ignore-issues CircularDependencies --ver 2.0.0");
    h
}

/// … › tagging the components with a specific version › should auto tag all dependents
#[test]
fn cyclic_tag_with_ver_auto_tags_all_dependents() {
    let h = cyclic_tagged_with_ver();
    assert_eq!(version_of(&h, "bar/c"), "2.0.0");
    assert_eq!(version_of(&h, "bar/a"), "0.0.2");
    assert_eq!(version_of(&h, "bar/b"), "0.0.2");
}

/// … › should update the dependencies and the flattenedDependencies of the all dependents with the new versions
#[test]
fn cyclic_tag_with_ver_updates_the_dependents_dependencies() {
    let h = cyclic_tagged_with_ver();
    let a = latest(&h, "bar/a");
    assert_eq!(first_dep(&a), "bar/b@0.0.2");
    assert_flat_has(&a, &["bar/b@0.0.2", "bar/c@2.0.0"]);
    let b = latest(&h, "bar/b");
    assert_eq!(first_dep(&b), "bar/c@2.0.0");
    assert_flat_has(&b, &["bar/c@2.0.0", "bar/a@0.0.2"]);
}

/// … › should update the dependencies and the flattenedDependencies of the modified component according to the
/// specified version
#[test]
fn cyclic_tag_with_ver_updates_the_modified_components_dependencies() {
    let h = cyclic_tagged_with_ver();
    let c = latest(&h, "bar/c");
    assert_eq!(first_dep(&c), "bar/a@0.0.2");
    assert_flat_has(&c, &["bar/a@0.0.2", "bar/b@0.0.2"]);
    assert_eq!(flat(&c).len(), 2, "{:?}", flat(&c));
}

/// … › exporting the component › should be successful
#[test]
fn cyclic_tag_with_ver_exports() {
    let h = cyclic_tagged_with_ver();
    h.bit("export");
    assert_eq!(h.json(&format!("list {R}")).as_array().unwrap().len(), 3);
}

// ---------------------------------------------------------------------------------------------------------------
// with same component as direct and indirect dependent (A in: A => B => C, A => C)

/// The exporting workspace (owner of the case directory) and the importing one.
fn direct_and_indirect() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.write(
        "bar/a/a.js",
        "require('@remote-scope/bar.b'); require('@remote-scope/bar.c');",
    );
    a.write("bar/b/b.js", "require('@remote-scope/bar.c');");
    a.write("bar/c/c.js", "console.log(\"I am C v1\")");
    a.bit("add bar/* -n bar");
    a.bit("link");
    a.bit("tag");
    a.bit("export");

    let h = a.another_workspace("ws2", R);
    h.bit(&format!("import {R}/bar/* -x"));
    h.bit("link");
    // as an intermediate step, make sure the re-link done by import didn't break anything
    let s = h.status();
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "autoTagPendingComponents",
    ] {
        assert!(s[key].as_array().is_none_or(|a| a.is_empty()), "{key}: {s}");
    }
    // (import -x compiles nothing: MissingDists only)
    assert!(issues_but_dists(&s).is_empty(), "{s}");
    let dir = h.bitmap()["bar/c"]["rootDir"]
        .as_str()
        .unwrap_or("remote-scope/bar/c")
        .to_string();
    h.write(&format!("{dir}/c.js"), "console.log(\"I am C v2\")");
    (a, h)
}

/// … › bit-status should show the auto-tagged pending
#[test]
fn direct_and_indirect_status_shows_the_auto_tag_pending() {
    let (_a, h) = direct_and_indirect();
    let pending = ids(&h.status()["autoTagPendingComponents"]);
    assert!(pending.contains(&format!("{R}/bar/a")), "{pending:?}");
    assert!(pending.contains(&format!("{R}/bar/b")), "{pending:?}");
}

/// … › tagging the dependency › should bump the component version that is direct and indirect dependent only once
#[test]
fn direct_and_indirect_dependent_is_bumped_once() {
    let (_a, h) = direct_and_indirect();
    h.bit("tag bar/c");
    for c in ["bar/a", "bar/b", "bar/c"] {
        assert_eq!(version_of(&h, c), "0.0.2", "{c}");
    }
    let comp = plain(&h, &format!("cat-component {R}/bar/a"));
    let mut versions: Vec<&String> = comp["versions"].as_object().unwrap().keys().collect();
    versions.sort();
    assert_eq!(versions, vec!["0.0.1", "0.0.2"]);
}

/// `componentsWithIssues` without MissingDists (not a blocker): a case's components are never compiled, which legacy's
/// e2e workspaces are
fn issues_but_dists(status: &Value) -> Vec<Value> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["issues"]
                .as_array()
                .is_some_and(|i| i.iter().any(|i| i["type"] != "MissingDists"))
        })
        .cloned()
        .collect()
}
