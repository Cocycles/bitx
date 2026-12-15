//! `bit remove` / soft remove (e2e/commands/remove.e2e.ts): the `it` cases not already ported in remove_rename.rs.
//! remove_rename.rs covers: tagged removal with/without --track, removal of an exported component without --remote,
//! an imported component, a modified one, a missing main file, the shared-content removal (success, status), old-tag
//! dependents, --keep-files / without for a new component, soft-remove then snap --ignore-issues, a new lane, soft
//! remove on a lane then import, the RemovedDependencies issue, the soft-removed list/show/locallySoftRemoved, the
//! deleted component's import message and `import <scope>/*` skipping it (importing_a_scope_skips_deleted_components).
//!
//! Translation notes: `helper.command.removeComponentFromRemote(id, flags)` is `bit delete <id> --silent --hard <flags>`
//! with `BIT_FEATURES=hard-delete`, as legacy's helper runs it;
//! `listRemoteScopeParsed` is `bit list <remote> --json`; `softTag` / `persistTagWithoutBuild` are `tag --soft` /
//! `tag --persist`; `bit use <aspect>` is written into workspace.jsonc directly (bitx has no `use`).
//! `snapAllComponents('--build')` is `snap`: bitx doesn't build locally (by design, Ripple builds after export);
//! legacy sets `buildStatus: skipped` on removed components whatever the build flag (version-maker.ts
//! `addBuildStatus`), so the assertion stands.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn section(h: &Helper, key: &str) -> Vec<String> {
    let s = h.status();
    s[key]
        .as_array()
        .unwrap_or_else(|| panic!("status has no {key}: {s}"))
        .iter()
        .map(|e| {
            e.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| e["id"].as_str().unwrap_or_default().to_string())
        })
        .map(|id| id.split('@').next().unwrap().to_string())
        .collect()
}

fn issue_types(s: &Value) -> Vec<String> {
    s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .map(|i| i["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// `expectStatusToBeClean`: every component section of `status --json` empty.
fn assert_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status.{k} not empty: {s}");
        }
    }
}

/// `removeComponentFromRemote(id, flags)`: `delete <id> --silent --hard <flags>` with the hard-delete feature on.
fn remove_from_remote(h: &Helper, id: &str, flags: &str) -> Run {
    let mut c = std::process::Command::new(bin());
    c.current_dir(&h.ws)
        .args(format!("delete {id} --silent --hard {flags}").split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BIT_FEATURES", "hard-delete");
    let o = c.output().unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        ok: o.status.success(),
    }
}

fn remote_list(h: &Helper) -> Vec<String> {
    h.json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

fn show_field(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == title)
        .map(|s| s["json"].clone())
        .unwrap_or_else(|| panic!("no {title} in show {id}: {show}"))
}

fn exported_bar_foo() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    h
}

/// populateComponents(2) tagged and exported (comp1 requires comp2).
fn exported_two() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h
}

/// `soft remove`: comp2 deleted after export.
fn soft_removed() -> Helper {
    let h = exported_two();
    h.bit("delete comp2 --silent");
    h
}

/// `soft remove › tagging the component`.
fn soft_removed_tagged() -> Helper {
    let h = soft_removed();
    h.write("comp1/index.js", "");
    h.bit("tag");
    h
}

// with remote scope without dependencies › with --remote flag

#[test]
fn remove_remote_shows_success() {
    let h = exported_bar_foo();
    let r = remove_from_remote(&h, &format!("{R}/bar/foo"), "");
    assert!(
        r.ok && r.out.contains("removed components from the remote scope")
            && r.out.contains(&format!("{R}/bar/foo")),
        "{}",
        r.out
    );
}

#[test]
fn remove_remote_removes_from_the_remote() {
    let h = exported_bar_foo();
    assert!(remove_from_remote(&h, &format!("{R}/bar/foo"), "").ok);
    assert!(remote_list(&h).is_empty());
}

// with remote scope with dependencies

#[test]
fn remove_remote_with_dependents_needs_force() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let out = remove_from_remote(&h, &format!("{R}/comp2"), "").out;
    assert!(
        out.contains("because the following components depend on it"),
        "{out}"
    );
    assert!(remote_list(&h).contains(&format!("{R}/comp2")));
}

#[test]
fn remove_remote_with_dependents_and_force() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let r = remove_from_remote(&h, &format!("{R}/comp2"), "-f");
    assert!(
        r.ok && r.out.contains("removed components") && r.out.contains(&format!("{R}/comp2")),
        "{}",
        r.out
    );
    assert!(!remote_list(&h).contains(&format!("{R}/comp2")));
}

// remove a component when a dependency has a file with the same content as other component file

#[test]
fn removing_keeps_a_source_object_shared_with_another_component() {
    let is_type = "module.exports = function isType() { return 'got is-type'; };";
    let a = Helper::with_remote(R);
    a.populate_in(R, 2);
    a.write("comp2/index.js", is_type);
    a.write("comp2-b/index.js", is_type);
    a.bit("add comp2-b");
    a.bit("tag");
    a.bit("tag --unmodified --ver 1.0.0");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit(&format!("import {R}/comp2 -x"));
    b.bit("remove comp1 --silent");
    b.status();
    assert!(b
        .path(".bit/objects/b4/17426ea2f7f0e80fa2ee2e6c825e18fcb8a897")
        .is_file());
}

// soft remove

#[test]
fn soft_remove_dependent_has_a_missing_package_issue() {
    let h = soft_removed();
    let s = h.status();
    assert!(
        issue_types(&s)
            .iter()
            .any(|t| t == "MissingPackagesDependenciesOnFs"),
        "{s}"
    );
}

#[test]
fn soft_remove_is_not_unavailable_on_main() {
    let h = soft_removed();
    assert!(section(&h, "unavailableOnMain").is_empty());
}

#[test]
fn soft_remove_tag_stages_the_removed_component() {
    let h = soft_removed_tagged();
    assert!(
        section(&h, "stagedComponents").contains(&format!("{R}/comp2")),
        "{}",
        h.status()
    );
}

#[test]
fn soft_remove_tag_still_shows_removed() {
    let h = soft_removed_tagged();
    assert_eq!(show_field(&h, "comp2", "removed")["removed"], true);
}

#[test]
fn soft_remove_export_exports_both() {
    let h = soft_removed_tagged();
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1@0.0.2 {R}/comp2@0.0.2 -x"));
    assert_eq!(b.bitmap()["comp1"]["version"], "0.0.2");
    assert_eq!(b.bitmap()["comp2"]["version"], "0.0.2");
}

#[test]
fn soft_remove_export_leaves_a_clean_status() {
    let h = soft_removed_tagged();
    h.bit("export");
    assert_clean(&h);
}

#[test]
fn soft_remove_export_remote_list_skips_the_removed() {
    let h = soft_removed_tagged();
    h.bit("export");
    assert_eq!(remote_list(&h), vec![format!("{R}/comp1")]);
}

#[test]
fn soft_remove_imported_is_remotely_soft_removed() {
    let h = soft_removed_tagged();
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(section(&b, "remotelySoftRemoved").len(), 1);
}

#[test]
fn soft_tag_keeps_the_bitmap_entry_with_next_version() {
    let h = soft_removed();
    h.write("comp1/index.js", "");
    h.bit("tag --soft");
    let entry = &h.bitmap()["comp2"];
    assert!(entry.get("config").is_some(), "{entry}");
    assert!(entry.get("nextVersion").is_some(), "{entry}");
}

#[test]
fn soft_tag_persist_removes_the_bitmap_entry() {
    let h = soft_removed();
    h.write("comp1/index.js", "");
    h.bit("tag --soft");
    h.bit("tag --persist");
    assert!(h.bitmap().get("comp2").is_none());
}

// soft remove ... then recovering it

#[test]
fn recovered_dependency_is_not_a_removed_dependency() {
    let a = exported_two();
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    b.bit("delete comp2 --silent");
    b.bit("tag");
    b.bit("export");
    let c = a.another_workspace("ws3", R);
    c.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    c.bit("recover comp2");
    c.bit("install");
    let s = c.status();
    assert!(
        !issue_types(&s).iter().any(|t| t == "RemovedDependencies"),
        "{s}"
    );
}

// soft remove then snapping with --build

fn soft_removed_snapped() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("snap");
    h.bit("delete comp1 --silent");
    h.bit("snap");
    h
}

fn latest_version(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}@latest"))
}

#[test]
fn soft_remove_snap_skips_the_build_of_the_removed() {
    let h = soft_removed_snapped();
    assert_eq!(
        latest_version(&h, &format!("{R}/comp1"))["buildStatus"],
        "skipped"
    );
}

#[test]
fn soft_remove_snap_records_the_removal() {
    let h = soft_removed_snapped();
    let v = latest_version(&h, &format!("{R}/comp1"));
    let ext = v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.component/remove")
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(ext["config"]["removed"], true);
}

// remove component that exists in workspace.jsonc

#[test]
fn remove_drops_the_aspect_from_workspace_jsonc() {
    let h = Helper::with_remote(R);
    let dir = format!("{R}/my-aspect");
    h.write(&format!("{dir}/index.ts"), "import { MyAspectAspect } from './my-aspect.aspect';\n\nexport type { MyAspectMain } from './my-aspect.main.runtime';\nexport default MyAspectAspect;\nexport { MyAspectAspect };\n");
    h.write(&format!("{dir}/my-aspect.aspect.ts"), &format!("import {{ Aspect }} from '@teambit/harmony';\n\nexport const MyAspectAspect = Aspect.create({{\n  id: '{R}/my-aspect',\n}});\n"));
    h.write(&format!("{dir}/my-aspect.main.runtime.ts"), "import { MainRuntime } from '@teambit/cli';\nimport { MyAspectAspect } from './my-aspect.aspect';\n\nexport class MyAspectMain {\n  static slots = [];\n  static dependencies = [];\n  static runtime = MainRuntime;\n\n  static async provider() {\n    return new MyAspectMain();\n  }\n}\n\nMyAspectAspect.addRuntime(MyAspectMain);\n\nexport default MyAspectMain;\n");
    h.bit(&format!("add {dir} -i my-aspect"));
    h.bit("env set my-aspect teambit.harmony/aspect");
    // `bit use remote-scope/my-aspect`: the aspect id at the root of workspace.jsonc.
    let ws = h.read("workspace.jsonc");
    let at = ws.find('{').unwrap() + 1;
    h.write(
        "workspace.jsonc",
        &format!("{}\n  \"{R}/my-aspect\": {{}},{}", &ws[..at], &ws[at..]),
    );
    assert!(h
        .read("workspace.jsonc")
        .contains(&format!("\"{R}/my-aspect\"")));
    h.bit("remove my-aspect --silent");
    assert!(
        !h.read("workspace.jsonc")
            .contains(&format!("\"{R}/my-aspect\"")),
        "{}",
        h.read("workspace.jsonc")
    );
}

// a dependency soft-removed in its scope (deleted and exported from another workspace)

/// comp1 → comp2 exported; comp2 deleted in another workspace and the deletion exported; comp1 imported into a third
/// workspace, with comp2's objects (its head records the removal).
fn dependency_removed_on_the_remote() -> (Helper, Helper) {
    let a = exported_two();
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    b.bit("delete comp2 --silent");
    b.bit("tag");
    b.bit("export");
    let c = a.another_workspace("ws3", R);
    c.bit(&format!("import {R}/comp1 -x"));
    c.bit(&format!("import {R}/comp2 --objects"));
    (a, c)
}

/// legacy's addRemovedDepIssue: a dependency whose model is removed at the version depended on (its head's
/// teambit.component/remove) is a RemovedDependencies issue, with the dependency's id and version.
#[test]
fn a_dependency_removed_on_the_remote_is_a_removed_dependency() {
    let (_a, c) = dependency_removed_on_the_remote();
    let s = c.status();
    let issue = s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            e["id"]
                .as_str()
                .unwrap_or_default()
                .starts_with(&format!("{R}/comp1"))
        })
        .flat_map(|e| e["issues"].as_array().cloned().unwrap_or_default())
        .find(|i| i["type"] == "RemovedDependencies")
        .unwrap_or_else(|| panic!("{s}"));
    assert_eq!(issue["data"], json!([format!("{R}/comp2@0.0.1")]), "{s}");
}

/// RemovedDependencies blocks a snap (legacy's isTagBlocker)
#[test]
fn a_dependency_removed_on_the_remote_blocks_the_snap() {
    let (_a, c) = dependency_removed_on_the_remote();
    let out = c.fails("snap --unmodified -m blocked");
    assert!(
        out.contains("RemovedDependencies") || out.contains("removed"),
        "{out}"
    );
}
