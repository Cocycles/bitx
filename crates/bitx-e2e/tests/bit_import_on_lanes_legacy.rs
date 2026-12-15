//! `bit import` when checked out to a lane (e2e/harmony/lanes/bit-import-on-lanes.e2e.ts): a main component imported
//! on a lane stays out of the lane unless `--save-in-lane`; a component of another scope is importable from a lane;
//! `--save-in-lane` doesn't drag the dependencies into the lane; `bit import` with no ids on a new lane, on an
//! exported lane, after the local objects were deleted, and when main moved on (main's history isn't fetched unless
//! `--all-history` / `bit log` asks); `bit fetch --lanes` updates every lane; an older main version imported on a lane
//! isn't outdated; wildcards on a lane prefer the lane's versions and fall back to main.
//! Assertions are on state: `lane show --json`, `list --json`, `.bitmap`, `status --json`, `cat-component`,
//! `cat-object`, exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Already covered in lanes.rs: importing a component when checked out to a lane › without --save-in-lane flag › the
//! component should not be part of the lane (`importing_a_main_component_when_checked_out_to_a_lane`).
//!
//! Translation notes: `importComponent(x)` is `import remote-scope/x` (passing `-x` where legacy installs);
//! `import()` is `bit import`; `snapAllComponentsWithoutBuild('--unmodified')` is `snap -u`; switches pass `-x`
//! (legacy's `--get-all` of `switchRemoteLane` has no bitx counterpart: bitx's switch takes the whole lane);
//! `listLocalScopeParsed()` (`bit list --local-scope`, which bitx doesn't have) is read through `cat-component`;
//! `fetchAllLanes(f)` is `bit fetch --lanes f`; `getHead(id)` is `cat-component`'s head; `fs.deletePath('.bit')` +
//! `init` + `addRemoteScope()` removes `.bit`, runs `bit init` and reconnects the remote (legacy's `addRemoteScope`
//! recreates the deleted scope by itself; bitx needs the explicit `init`). The two bare scopes of the
//! another-scope case know each other through their scope.json `remotes` (`addRemoteScope(a, b)`). Import outputs
//! The aspect case's snaps pass `-i MissingPackagesDependenciesOnFs`: nothing is installed, so the aspect env's
//! `@teambit/harmony` isn't in node_modules (legacy resolves it from its own bundled core aspects).
//! Import outputs legacy checks ("nothing to import", "successfully imported 3 components") are checked on bitx's wording of the
//! same fact.

#![allow(dead_code, unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so the next step doesn't race it.
fn settle() {
    settle_all();
}

/// `bit <line>` (a switch, merge or import), then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", src.display());
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &Path) {
    settle();
    remove_dir_all_retrying(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// `catLane(lane)`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap()
}

/// `getHeadOfLane(lane, name)`: the local lane object's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

/// `getHead(id)`: the component's head in the local scope.
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `populateComponents(count, _, suffix)`: comp1 requires comp2 … requires compN (by package name, as legacy's
/// fixture after link-and-rewire), each returning `comp<i><suffix>`; components already tracked are only rewritten.
/// Returns the app output (`comp1<suffix> and comp2<suffix> …`).
fn populate(h: &Helper, count: usize, suffix: &str) -> String {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
    (1..=count)
        .map(|i| format!("comp{i}{suffix}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

fn list_len(h: &Helper) -> usize {
    len(&h.json("list"))
}

fn list_ids(h: &Helper) -> Vec<String> {
    h.json("list")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect()
}

fn lane_components(h: &Helper, lane: &str) -> usize {
    len(&h.json(&format!("lane show {lane}"))["components"])
}

/// Is the object `hash` in the workspace's local scope (`cat-object` succeeds)?
fn has_object(h: &Helper, hash: &str) -> bool {
    h.run(&format!("cat-object {hash}")).ok
}

/// `fs.deletePath('.bit')` + `init` + `addRemoteScope()`.
fn recreate_local_scope(h: &Helper) {
    h.remove(".bit");
    h.bit("init");
    h.connect(R, &h.root.join(R));
}

// ------------------------------------------------------------------------------------------------------------------
// importing a component when checked out to a lane

/// bar/foo tagged and exported on main; a fresh workspace creates lane dev (`beforeImport`).
fn main_comp_and_new_lane() -> (Helper, Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    let before_import = snapshot(&b, "before-import");
    (h, b, before_import)
}

/// bit lane command › importing a component when checked out to a lane › without --save-in-lane flag › the component
/// should be available on the lane as part of main
#[test]
fn imported_main_component_is_listed_on_the_lane() {
    let (_h, b, _) = main_comp_and_new_lane();
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(list_len(&b), 1, "{}", b.json("list"));
}

/// bit lane command › importing a component when checked out to a lane › without --save-in-lane flag › switching to
/// main › bit list should show the component
#[test]
fn imported_main_component_is_listed_after_switching_to_main() {
    let (_h, b, _) = main_comp_and_new_lane();
    b.bit(&format!("import {R}/bar/foo -x"));
    sw(&b, "switch main -x");
    assert_eq!(list_len(&b), 1, "{}", b.json("list"));
}

/// bit lane command › importing a component when checked out to a lane › with --save-in-lane flag › the component
/// should be part of the current lane
#[test]
fn save_in_lane_makes_the_component_part_of_the_lane() {
    let (_h, b, before_import) = main_comp_and_new_lane();
    restore(&b, &before_import);
    b.bit(&format!("import {R}/bar/foo --save-in-lane -x"));
    assert_eq!(lane_components(&b, "dev"), 1, "{}", b.json("lane show dev"));
}

/// bit lane command › importing a component when checked out to a lane › with --save-in-lane flag › switching to main
/// › bit list should show the component, because it has head
#[test]
fn save_in_lane_component_is_listed_after_switching_to_main() {
    let (_h, b, before_import) = main_comp_and_new_lane();
    restore(&b, &before_import);
    b.bit(&format!("import {R}/bar/foo --save-in-lane -x"));
    sw(&b, "switch main -x");
    assert_eq!(list_len(&b), 1, "{}", b.json("list"));
}

// ------------------------------------------------------------------------------------------------------------------
// importing a (non-lane) component from another scope when checked out to a lane

/// Write `remote` into the bare scope `scope_dir`'s scope.json remotes (`addRemoteScope(remotePath, scopePath)`).
fn wire(scope_dir: &Path, name: &str, remote_dir: &Path) {
    let p = scope_dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", remote_dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let s = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_jsonc(&s))
        .unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"));
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// bit lane command › importing a (non-lane) component from another scope when checked out to a lane › should import
/// the component into the current lane
#[test]
fn importing_a_main_component_of_another_scope_on_a_lane() {
    const OTHER: &str = "another-remote";
    let h = Helper::with_remote(R);
    let other = h.remote(OTHER);
    let remote = h.root.join(R);
    wire(&remote, OTHER, &other);
    wire(&other, R, &remote);
    h.write("bar1/foo1.js", "console.log(\"v1\");");
    h.bit("add bar1");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");

    h.write("bar2/foo2.js", "console.log(\"v1\");");
    edit_workspace_jsonc(&h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        v["teambit.workspace/variants"]["bar2"] = json!({ "defaultScope": OTHER });
    });
    h.bit("add bar2");
    h.bit("compile");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");

    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    b.bit(&format!("import {R}/bar1 -x"));
    let c = cat(&b, &format!("{R}/bar1"));
    assert_eq!(c["name"], "bar1", "{c}");
    assert!(c["versions"]["0.0.1"].is_string(), "{c}");
}

// ------------------------------------------------------------------------------------------------------------------
// import a non-lane component that has dependencies into a lane

/// bit lane command › import a non-lane component that has dependencies into a lane › should not save all the
/// dependencies into the lane, only the imported component
#[test]
fn save_in_lane_saves_only_the_imported_component() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    b.bit(&format!("import {R}/comp1 --save-in-lane -x"));
    assert_eq!(lane_components(&b, "dev"), 1, "{}", b.json("lane show dev"));
}

// ------------------------------------------------------------------------------------------------------------------
// bit-import with no params when checked out to a lane

/// bit lane command › bit-import with no params when checked out to a lane › when the lane is new › should indicate
/// that there is nothing to import because the lane is new
#[test]
fn import_with_no_ids_on_a_new_lane_has_nothing_to_import() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap");
    let out = h.bit("import");
    assert!(out.contains("nothing to import"), "{out}");
}

/// bit lane command › bit-import with no params when checked out to a lane › when the lane is exported › should import
/// the remote lane successfully
#[test]
fn import_with_no_ids_on_an_exported_lane_imports_it() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 3, "");
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    let out = b.bit("import");
    assert!(out.contains("imported 3 components"), "{out}");
}

/// `fixtures.createAspect(name)` (e2e-fixtures-helper.ts).
fn create_aspect(h: &Helper, name: &str) {
    let pascal = "MyAspect";
    let dir = format!("{R}/{name}");
    h.write(&format!("{dir}/index.ts"), &format!("import {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport type {{ {pascal}Main }} from './{name}.main.runtime';\nexport default {pascal}Aspect;\nexport {{ {pascal}Aspect }};\n"));
    h.write(&format!("{dir}/{name}.aspect.ts"), &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const {pascal}Aspect = Aspect.create({{\n  id: '{R}/{name}',\n}});\n"));
    h.write(
        &format!("{dir}/{name}.main.runtime.ts"),
        &format!("import {{ MainRuntime }} from '@teambit/cli';\nimport {{ {pascal}Aspect }} from './{name}.aspect';\n\nexport class {pascal}Main {{\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n\n  static async provider() {{\n    return new {pascal}Main();\n  }}\n}}\n\n{pascal}Aspect.addRuntime({pascal}Main);\n\nexport default {pascal}Main;\n"),
    );
    h.bit(&format!("add {dir} -i {name}"));
    h.bit(&format!("env set {name} teambit.harmony/aspect"));
}

/// bit lane command › bit-import with no params when checked out to a lane › when the objects were deleted and a
/// workspace has an aspect with deps › bit import should not throw
#[test]
fn import_with_no_ids_after_deleting_the_objects_with_an_aspect_with_deps() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    create_aspect(&h, "my-aspect");
    populate(&h, 3, "");
    h.write(
        &format!("{R}/my-aspect/foo.ts"),
        &format!("import comp1 from '@{R}/comp1';"),
    );
    h.bit("compile");
    edit_workspace_jsonc(&h, |v| v[format!("{R}/my-aspect")] = json!({}));
    h.bit("snap -i MissingPackagesDependenciesOnFs");
    h.bit("snap -u -i MissingPackagesDependenciesOnFs");
    h.bit("export");
    recreate_local_scope(&h);
    h.bit("import");
}

/// when the components on the lane have history other than head on main: comp1 0.0.1 on main, a snap on dev, 0.0.2
/// and 0.0.3 on main, all exported; back on dev, the local scope is deleted and re-created, then `bit import`.
fn lane_with_main_history() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag"); // 0.0.1
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap -u");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("tag -u"); // 0.0.2
    h.bit("tag -u"); // 0.0.3
    h.bit("export");
    sw(&h, "switch dev -x");
    recreate_local_scope(&h);
    sw(&h, "import");
    let local_scope = snapshot(&h, "local-scope");
    (h, local_scope)
}

/// bit lane command › bit-import with no params … › when the components on the lane have history other than head on
/// main › should not bring main (for performance reasons)
#[test]
fn import_on_a_lane_does_not_bring_main_history() {
    let (h, _) = lane_with_main_history();
    let c = cat(&h, &format!("{R}/comp1"));
    for v in ["0.0.1", "0.0.2", "0.0.3"] {
        let hash = c["versions"][v]
            .as_str()
            .unwrap_or_else(|| panic!("{v} missing: {c}"));
        assert!(!has_object(&h, hash), "{v} ({hash}) was fetched: {c}");
    }
}

/// bit lane command › bit-import with no params … › when the components on the lane have history other than head on
/// main › should bring all history if fetch --lanes --all-history was used
#[test]
fn fetch_lanes_all_history_brings_main_history() {
    let (h, _) = lane_with_main_history();
    h.bit("fetch --lanes --all-history");
    let c = cat(&h, &format!("{R}/comp1"));
    let v2 = c["versions"]["0.0.2"]
        .as_str()
        .unwrap_or_else(|| panic!("{c}"));
    assert!(has_object(&h, v2), "{c}");
}

/// bit lane command › bit-import with no params … › when the components on the lane have history other than head on
/// main › should import the history if "bit log" was running
#[test]
fn log_imports_the_history() {
    let (h, local_scope) = lane_with_main_history();
    restore(&h, &local_scope);
    h.bit(&format!("log {R}/comp1"));
    let c = cat(&h, &format!("{R}/comp1"));
    let v1 = c["versions"]["0.0.1"]
        .as_str()
        .unwrap_or_else(|| panic!("{c}"));
    assert!(has_object(&h, v1), "{c}");
}

// ------------------------------------------------------------------------------------------------------------------
// import objects for multiple lanes

/// bit lane command › import objects for multiple lanes › bit fetch --lane should bring updates for all lanes
#[test]
fn fetch_lanes_brings_updates_for_all_lanes() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    h.bit("snap -u");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("snap -u");
    h.bit("export");
    let after_first_snap = snapshot(&h, "after-first-snap");

    h.bit("snap -u");
    h.bit("export");
    let second_snap_lane_b = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, "switch lane-a -x");
    h.bit("snap -u");
    h.bit("export");
    let second_snap_lane_a = head_of_lane(&h, "lane-a", "comp1");
    sw(&h, "switch main -x");
    h.bit("snap -u");
    h.bit("export");
    let second_snap_main = head(&h, &format!("{R}/comp1"));

    restore(&h, &after_first_snap);
    sw(&h, "fetch --lanes");
    assert_eq!(
        head_of_lane(&h, "lane-a", "comp1"),
        second_snap_lane_a,
        "lane-a was not updated"
    );
    assert_eq!(
        head_of_lane(&h, "lane-b", "comp1"),
        second_snap_lane_b,
        "lane-b was not updated"
    );
    assert_eq!(
        head(&h, &format!("{R}/comp1")),
        second_snap_main,
        "main was not updated"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// import previous version from main when on a lane

/// bit lane command › import previous version from main when on a lane › bit status should not show the component as
/// pending-updates because it does not exits on the remote lane
#[test]
fn previous_main_version_snapped_on_a_lane_is_not_outdated() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    h.bit("tag -u");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    b.bit(&format!("import {R}/comp1@0.0.1 -x"));
    b.bit("snap -u");
    let s = b.status();
    assert_eq!(len(&s["outdatedComponents"]), 0, "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// import with wildcards when a component exists on both, main and lane

/// bit lane command › import with wildcards when a component exists on both, main and lane › should not checkout to the
/// main version
#[test]
fn wildcard_import_keeps_the_lane_version() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap -u");
    let head_on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    h.bit(&format!("import {R}/** -x"));
    let bm = h.bitmap();
    assert_ne!(bm["comp1"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["comp1"]["version"], head_on_lane.as_str(), "{bm}");
}

// ------------------------------------------------------------------------------------------------------------------
// import with wildcard when a component is on main and user is checked out to a lane

/// bar/foo tagged and exported on main; a fresh workspace creates lane dev, snaps comp1 on it and exports
/// (`beforeImport`).
fn main_comp_and_lane_comp() -> (Helper, Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    populate(&b, 1, "");
    b.bit("snap");
    b.bit("export");
    let before_import = snapshot(&b, "before-import");
    (h, b, before_import)
}

/// bit lane command › import with wildcard when a component is on main and user is checked out to a lane › when the
/// wildcard is parsed to only main › should import from main
#[test]
fn wildcard_matching_only_main_imports_from_main() {
    let (_h, b, _) = main_comp_and_lane_comp();
    b.bit(&format!("import {R}/bar/* -x"));
    let ids = list_ids(&b);
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&format!("{R}/bar/foo")), "{ids:?}");
}

/// bit lane command › import with wildcard when a component is on main and user is checked out to a lane › when the
/// wildcard is parsed to components in the lane and in main › should import components from both lane and main (lane
/// versions preferred)
#[test]
fn wildcard_matching_lane_and_main_imports_both() {
    let (_h, b, before_import) = main_comp_and_lane_comp();
    restore(&b, &before_import);
    b.bit(&format!("import {R}/** -x"));
    let ids = list_ids(&b);
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&format!("{R}/comp1")), "{ids:?}");
    assert!(ids.contains(&format!("{R}/bar/foo")), "{ids:?}");
}

/// bit lane command › import with wildcard when a component is on main and user is checked out to a lane › when using
/// --lane-only flag › should import only components from the lane, not main
#[test]
fn wildcard_with_lane_only_imports_only_lane_components() {
    let (_h, b, before_import) = main_comp_and_lane_comp();
    restore(&b, &before_import);
    b.bit(&format!("import {R}/** --lane-only -x"));
    let ids = list_ids(&b);
    assert_eq!(ids, vec![format!("{R}/comp1")], "{ids:?}");
}
