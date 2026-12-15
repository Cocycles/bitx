//! Export and import: the round trip between workspaces through a scope-directory remote. Scenarios from Bit's
//! `e2e/commands/export.e2e.ts`, `import.e2e.ts`, `import-all.e2e.ts`, `harmony/export-completion` and
//! `flows/remote-commands-outside-workspace.e2e.ts`, as ported in teambit/bit#10813 (`native/cli/tests/e2e`). The
//! Node-parity cases there are rewritten to assert the behavior legacy Bit shows: the remote directory's
//! `index.json` and objects, `.bitmap`, files written, `list`/`status` state, exit codes.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote-scope";

// ---------------------------------------------------------------------------------------------------------------
// helpers

/// The remote scope directory `name` of the case.
fn remote_dir(h: &Helper, name: &str) -> PathBuf {
    h.root.join(name)
}

/// The remote's `index.json` (Null when it has none yet).
fn remote_index(h: &Helper, name: &str) -> Value {
    match fs::read_to_string(remote_dir(h, name).join("index.json")) {
        Ok(s) => serde_json::from_str(&s).unwrap(),
        Err(_) => Value::Null,
    }
}

/// The component names (`bar/foo`) the remote's index lists.
fn remote_components(h: &Helper, name: &str) -> Vec<String> {
    let mut v: Vec<String> = remote_index(h, name)["components"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c["id"]["name"].as_str().unwrap_or_default().to_string())
        .collect();
    v.sort();
    v
}

/// The lane names the remote's index lists.
fn remote_lanes(h: &Helper, name: &str) -> Vec<String> {
    let mut v: Vec<String> = remote_index(h, name)["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c["id"]["name"].as_str().unwrap_or_default().to_string())
        .collect();
    v.sort();
    v
}

/// Every object file name of a scope directory (`ab/cdef…`).
fn object_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(prefixes) = fs::read_dir(dir.join("objects")) {
        for p in prefixes.flatten() {
            for o in fs::read_dir(p.path()).into_iter().flatten().flatten() {
                names.push(format!(
                    "{}/{}",
                    p.file_name().to_string_lossy(),
                    o.file_name().to_string_lossy()
                ));
            }
        }
    }
    names.sort();
    names
}

/// `reInitRemoteScope()`: the remote directory emptied (a fresh bare scope).
fn recreate_remote(h: &Helper, name: &str) {
    fs::remove_dir_all(remote_dir(h, name)).unwrap();
    h.remote(name);
}

/// A fresh workspace connected to the case's remotes, default scope `R` (`reInitWorkspace` + `addRemoteScope`).
fn fresh(h: &Helper, name: &str) -> Helper {
    h.another_workspace(name, R)
}

fn local_version(h: &Helper, id: &str) -> String {
    h.listed(id)["localVersion"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn staged(h: &Helper, id: &str) -> u64 {
    h.listed(id)["stagedVersions"].as_u64().unwrap_or(u64::MAX)
}

fn bitmap_names(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = h
        .bitmap()
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('_') && *k != "$schema-version")
        .cloned()
        .collect();
    v.sort();
    v
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Whether `id@version` can be imported into a fresh workspace (the remote holds that version).
fn remote_has_version(h: &Helper, ws: &str, id: &str, version: &str) -> bool {
    let other = fresh(h, ws);
    other.run(&format!("import {R}/{id}@{version} -x")).ok
        && other.bitmap()[id]["version"] == version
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

/// A workspace with `global/simple@0.0.1` exported to `R`, and a fresh second workspace to import it into.
fn exported_simple() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.write("global/simple.js", FOO_FIXTURE);
    a.bit("add global -i global/simple");
    a.bit("tag");
    a.bit("export");
    let b = fresh(&a, "ws2");
    (a, b)
}

/// The default directory legacy writes `global/simple` to: `{scope}/{name}`.
const SIMPLE_DIR: &str = "remote-scope/global/simple";

/// A tagged (not exported) `bar/foo`.
fn tagged_bar_foo() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h
}

/// comp1 exported, then the remote created again (`exported to a recreated remote`).
fn exported_to_a_recreated_remote() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    recreate_remote(&h, R);
    h
}

/// `bar/foo` with three unexported tags (export_completion's `pending`).
fn pending() -> Helper {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "module.exports = 'first';\n");
    h.bit("add bar -i bar/foo");
    for message in ["first", "second", "third"] {
        h.write("bar/foo.js", &format!("module.exports = '{message}';\n"));
        h.bit(&format!("tag bar/foo --message {message}"));
    }
    h
}

/// A change to a component's file so it can be snapped (bitx `snap` has no `--unmodified`).
fn touch(h: &Helper, file: &str, marker: &str) {
    let body = h.read(file);
    h.write(file, &format!("{body}\n// {marker}"));
}

// ---------------------------------------------------------------------------------------------------------------
// export (e2e/commands/export.e2e.ts)

/// A scope directory missing a dependency of the head being exported (legacy's export-validate,
/// throwForMissingLocalDependencies): the export is refused, nothing written - comp1's new version would land
/// without the comp2 version it depends on. Once the dependency is there, the same export goes through.
#[test]
fn export_to_a_scope_directory_missing_a_dependency_is_refused() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("compile");
    h.bit("tag -m first");
    h.bit("export");
    // the remote replaced by an empty scope: comp2's exported version isn't there anymore
    let dir = remote_dir(&h, R);
    fs::remove_dir_all(&dir).unwrap();
    h.remote(R);
    touch(&h, "comp1/index.js", "second");
    h.bit("tag comp1 -m second");
    let r = h.run("export");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("the component dependency \"{R}/comp2@0.0.1\" required by \"{R}/comp1@0.0.2\" was not found")), "{}", r.out);
    assert!(
        remote_components(&h, R).is_empty(),
        "nothing exported: {}",
        r.out
    );
    // comp2 sent again: then comp1 goes too
    h.bit("export --all-versions");
    assert_eq!(remote_components(&h, R), ids(&["comp1", "comp2"]));
}

/// export --head-only on main (head_only_main_export_matches_node): the head reaches the remote, twice.
#[test]
fn head_only_export_on_main_sends_the_head() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "module.exports = () => 'head';");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo --message first");
    h.bit("export --head-only");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
    h.write("bar/foo.js", "module.exports = () => 'second';");
    h.bit("tag bar/foo --message second");
    h.bit("export --head-only");
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.2");
}

/// export --head-only on a lane already exported, and a first/advanced lane export (head_only_lane_*).
#[test]
fn head_only_export_on_a_lane() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo --message base");
    h.bit("export");
    h.bit("lane create dev");
    touch(&h, "bar/foo.js", "first");
    h.bit("snap --message first");
    h.bit("export --head-only");
    assert_eq!(remote_lanes(&h, R), ids(&["dev"]));
    touch(&h, "bar/foo.js", "second");
    h.bit("snap --message second");
    h.bit("export --head-only");
    assert!(
        h.status()["stagedComponents"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{}",
        h.status()
    );
    // the re-export of an exported lane is a no-op that succeeds
    h.bit("export --head-only");
}

/// export of a selected staged component (selected_staged_export_matches_node).
#[test]
fn a_selected_staged_component_is_exported() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "// selected");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo --message selected");
    h.bit("export bar/foo");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert!(h.status()["stagedComponents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.1");
    assert_eq!(h.bitmap()["bar/foo"]["scope"], R);
}

/// export of a selected component that's already exported (selected_unmodified_component_matches_node): success,
/// the remote unchanged.
#[test]
fn a_selected_exported_component_exports_nothing() {
    let h = tagged_bar_foo();
    h.bit("export");
    let before = object_names(&remote_dir(&h, R));
    h.bit("export bar/foo");
    assert_eq!(object_names(&remote_dir(&h, R)), before);
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
}

/// export comp2, then `export comp2 comp1` (mixed_staged_and_unmodified_selection_matches_node).
#[test]
fn a_mixed_staged_and_exported_selection() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export comp2");
    assert_eq!(remote_components(&h, R), ids(&["comp2"]));
    assert_eq!(staged(&h, &format!("{R}/comp1")), 1);
    h.bit("export comp2 comp1");
    assert_eq!(remote_components(&h, R), ids(&["comp1", "comp2"]));
    assert_eq!(staged(&h, &format!("{R}/comp1")), 0);
}

/// `export comp1` to a recreated remote (selected_unmodified_export_to_recreated_remote_matches_node): nothing
/// staged, nothing sent, success.
#[test]
fn a_selected_component_to_a_recreated_remote_exports_nothing() {
    let h = exported_to_a_recreated_remote();
    h.bit("export comp1");
    assert!(
        remote_components(&h, R).is_empty(),
        "{}",
        remote_index(&h, R)
    );
}

/// export comp1 comp2 (multiple_selected_components_match_node).
#[test]
fn multiple_selected_components_are_exported() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export comp1 comp2");
    assert_eq!(remote_components(&h, R), ids(&["comp1", "comp2"]));
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(local_version(&b, &format!("{R}/comp1")), "0.0.1");
}

/// export <remote>/bar/foo@0.0.1 (selected_scoped_version_matches_node).
#[test]
fn a_selected_scoped_version_is_exported() {
    let h = tagged_bar_foo();
    h.bit(&format!("export {R}/bar/foo@0.0.1"));
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
}

/// export --all to a recreated remote (all_reexports_an_existing_component_like_node, all_exports_to_a_recreated_remote).
#[test]
fn all_reexports_to_a_recreated_remote() {
    let h = exported_to_a_recreated_remote();
    h.bit("export --all");
    assert_eq!(remote_components(&h, R), ids(&["comp1"]));
    let h = exported_to_a_recreated_remote();
    h.bit(&format!("export {R}/* --all"));
    assert_eq!(remote_components(&h, R), ids(&["comp1"]));
}

/// export --all-versions to a recreated remote (all_versions_exports_to_a_recreated_remote).
#[test]
fn all_versions_reexports_to_a_recreated_remote() {
    let h = exported_to_a_recreated_remote();
    h.bit(&format!("export {R}/* --all-versions"));
    assert_eq!(remote_components(&h, R), ids(&["comp1"]));
}

/// export --all-versions after the remote lost two exported versions (all_versions_reexports_full_history_like_node).
#[test]
fn all_versions_reexports_the_full_history() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "// v1");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo --message first");
    h.bit("export");
    h.write("bar/foo.js", "// v2");
    h.bit("tag bar/foo --message second");
    h.bit("export");
    recreate_remote(&h, R);
    h.bit("export --all-versions");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert!(
        remote_has_version(&h, "ws-v1", "bar/foo", "0.0.1"),
        "0.0.1 on the remote"
    );
    assert!(
        remote_has_version(&h, "ws-v2", "bar/foo", "0.0.2"),
        "0.0.2 on the remote"
    );
}

/// A lane forked from an exported lane, exported (forked_lane_export_matches_node).
#[test]
fn a_forked_lane_is_exported() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "module.exports = () => 'foo';");
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo --message base");
    h.bit("export");
    h.bit("lane create parent");
    touch(&h, "bar/foo.js", "parent");
    h.bit("snap --message parent");
    h.bit("export");
    h.bit("lane create child");
    touch(&h, "bar/foo.js", "child");
    h.bit("snap --message child");
    h.bit("export");
    assert_eq!(remote_lanes(&h, R), ids(&["child", "parent"]));
    assert!(
        h.path(&format!(".bit/refs/remotes/{R}/child")).exists(),
        "the remote ref of the lane is recorded"
    );
    assert!(h.status()["stagedComponents"]
        .as_array()
        .unwrap()
        .is_empty());
}

/// A lane forked into another scope, exported with --fork-lane-new-scope (cross_scope_forked_lane_export_matches_node).
#[test]
fn a_lane_forked_into_another_scope_is_exported() {
    let h = Helper::with_remote(R);
    let fork = format!("{R}-fork");
    h.remote(&fork);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create parent");
    touch(&h, "comp1/index.js", "parent");
    touch(&h, "comp2/index.js", "parent");
    h.bit("snap --message parent");
    h.bit("export");
    h.bit(&format!("lane create child --scope {fork}"));
    touch(&h, "comp1/index.js", "child");
    h.bit("snap comp1 --message child");
    h.bit("export --fork-lane-new-scope");
    assert_eq!(remote_lanes(&h, &fork), ids(&["child"]));
    assert_eq!(remote_lanes(&h, R), ids(&["parent"]));
    assert!(h.path(&format!(".bit/refs/remotes/{fork}/child")).exists());
    // exporting again: nothing staged, success
    h.bit("export --fork-lane-new-scope");
}

/// export --all on a lane with a component inherited from main (all_lanes_with_inherited_main_component_match_node)
/// and --all-versions on a lane (all_versions_on_lane_match_node).
#[test]
fn all_and_all_versions_on_a_lane() {
    for (cmd, snap) in [("export --all", false), ("export --all-versions", true)] {
        let h = Helper::with_remote(R);
        h.write("bar/foo.js", "module.exports = () => 'foo';");
        h.bit("add bar -i bar/foo");
        h.bit("tag bar/foo --message base");
        h.bit("export");
        h.bit("lane create dev");
        if snap {
            touch(&h, "bar/foo.js", "lane-first");
            h.bit("snap --message lane-first");
            touch(&h, "bar/foo.js", "lane-second");
            h.bit("snap --message lane-second");
        }
        h.bit(cmd);
        if snap {
            assert_eq!(remote_lanes(&h, R), ids(&["dev"]), "{cmd}");
        }
        assert_eq!(remote_components(&h, R), ids(&["bar/foo"]), "{cmd}");
    }
}

/// export --all-versions repeats an exported lane (all_versions_repeats_an_exported_lane_like_node).
#[test]
fn all_versions_repeats_an_exported_lane() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo --message base");
    h.bit("export");
    h.bit("lane create dev");
    touch(&h, "bar/foo.js", "lane");
    h.bit("snap --message lane");
    h.bit("export");
    let before = object_names(&remote_dir(&h, R));
    h.bit("export --all-versions");
    assert_eq!(remote_lanes(&h, R), ids(&["dev"]));
    assert_eq!(
        object_names(&remote_dir(&h, R)),
        before,
        "nothing new on the remote"
    );
}

/// A renamed lane exported with --all, and an ordinary export after a lane rename (all_exports_a_renamed_lane_like_node,
/// ordinary_export_after_lane_rename_matches_node).
#[test]
fn a_renamed_lane_is_exported_under_its_new_name() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo --message base");
    h.bit("export");
    h.bit("lane create dev");
    touch(&h, "bar/foo.js", "lane");
    h.bit("snap --message lane");
    h.bit("lane rename renamed");
    h.bit("export --all");
    assert_eq!(remote_lanes(&h, R), ids(&["renamed"]));

    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("lane create dev");
    h.bit("snap --message lane");
    h.bit("lane rename renamed");
    h.bit("export");
    assert_eq!(remote_lanes(&h, R), ids(&["renamed"]));
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
}

/// export --all on a lane with a lane component and a main-only component (all_exports_lane_and_inherited_main_components_like_node).
#[test]
fn all_exports_lane_and_main_components() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.write("baz/qux.js", "module.exports = () => 'qux';");
    h.bit("add baz -i baz/qux");
    h.bit("tag --message base");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", "module.exports = () => 'lane foo';");
    h.bit("snap --message lane");
    h.bit("export --all");
    assert_eq!(remote_lanes(&h, R), ids(&["dev"]));
    assert_eq!(remote_components(&h, R), ids(&["bar/foo", "baz/qux"]));
}

/// A component deleted on a lane, snapped and exported (deleted_lane_component_export_matches_node).
#[test]
fn a_component_deleted_on_a_lane_is_exported() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo --message base");
    h.bit("export");
    h.bit("lane create dev");
    touch(&h, "bar/foo.js", "lane");
    h.bit("snap --message lane");
    h.bit("export");
    h.bit("delete bar/foo --silent --lane");
    let _ = h.run("snap --message removal");
    h.bit("export");
    let s = h.status();
    assert!(s["stagedComponents"].as_array().unwrap().is_empty(), "{s}");
    assert!(h.path(&format!(".bit/refs/remotes/{R}/dev")).exists());
}

/// A new component snapped on a new lane, exported (fresh_lane_component_export_matches_node).
#[test]
fn a_new_lane_component_is_exported() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "module.exports = () => 'foo';");
    h.bit("add bar -i bar/foo");
    h.bit("lane create dev");
    h.bit("snap --message first");
    h.bit("export");
    assert_eq!(remote_lanes(&h, R), ids(&["dev"]));
    assert!(h.status()["stagedComponents"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(h.path(&format!(".bit/refs/remotes/{R}/dev")).exists());
}

/// export a component when the checked out version is not the latest (exporting_an_older_checked_out_version_keeps_it):
/// .bitmap keeps the current version; the file content is unchanged.
#[test]
fn exporting_an_older_checked_out_version_keeps_it() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "// v2");
    h.bit("add bar -i bar/foo");
    h.bit("tag --unmodified --ver 2.0.0");
    h.bit("export");
    h.write("bar/foo.js", "// v1");
    h.bit("tag --unmodified --ver 1.0.0");
    h.bit("export");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "1.0.0");
    assert_eq!(h.read("bar/foo.js"), "// v1");
    assert_eq!(local_version(&h, &format!("{R}/bar/foo")), "1.0.0");
}

/// export after re-creating the remote › export without any flag › nothing to export (a_recreated_remote_has_nothing_to_export).
#[test]
fn a_recreated_remote_has_nothing_to_export() {
    let h = exported_to_a_recreated_remote();
    let out = h.bit("export");
    assert!(out.to_lowercase().contains("nothing"), "{out}");
    assert!(remote_components(&h, R).is_empty());
}

/// Two versions exported one by one (multiple_versions_are_exported): the remote has one component, 2 versions.
#[test]
fn multiple_versions_are_exported() {
    let h = tagged_bar_foo();
    h.bit("export bar/foo");
    h.bit("tag bar/foo --unmodified");
    h.bit("export bar/foo");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert!(remote_has_version(&h, "ws-v1", "bar/foo", "0.0.1"));
    assert!(remote_has_version(&h, "ws-v2", "bar/foo", "0.0.2"));
}

/// An imported component modified, tagged and exported twice (an_imported_component_is_exported_twice).
#[test]
fn an_imported_component_is_exported_twice() {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/bar/foo --path components/bar/foo -x"));
    b.write("components/bar/foo/foo.js", r#"console.log("got foo v2")"#);
    b.bit("tag bar/foo");
    b.bit("export bar/foo");
    b.write("components/bar/foo/foo.js", r#"console.log("got foo v3")"#);
    b.bit("tag bar/foo");
    b.bit("export bar/foo");
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.3");
    assert!(remote_has_version(&a, "ws3", "bar/foo", "0.0.3"));
}

/// Re-exporting by name without scope after two exports (reexporting_by_name_without_scope).
#[test]
fn reexporting_by_name_without_scope() {
    let h = tagged_bar_foo();
    h.bit("export");
    h.bit("tag bar/foo --unmodified");
    h.bit("export");
    h.bit("tag bar/foo --unmodified");
    h.bit("export bar/foo");
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
    assert!(remote_has_version(&h, "ws-v3", "bar/foo", "0.0.3"));
}

/// with no components to export › nothing to export (nothing_to_export).
#[test]
fn nothing_to_export() {
    let h = Helper::with_remote(R);
    let out = h.bit("export");
    assert!(out.to_lowercase().contains("nothing"), "{out}");
}

/// with a PNG file › exported; after importing the file › the binary file keeps its size and bytes (a_png_file_keeps_its_size).
#[test]
fn a_binary_file_keeps_its_bytes() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", FOO_FIXTURE);
    let bytes: Vec<u8> = fs::read("/tmp/zk-pr/e2e/fixtures/png_fixture.png").unwrap_or_else(|_| {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        b.extend((0..4096u32).map(|i| (i * 7 % 256) as u8));
        b
    });
    fs::write(h.path("bar/png_fixture.png"), &bytes).unwrap();
    h.bit("add bar -m foo.js -i bar/foo");
    h.bit("tag");
    h.bit("export");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/bar/foo -x"));
    let root = b.bitmap()["bar/foo"]["rootDir"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        fs::read(b.path(&format!("{root}/png_fixture.png"))).unwrap(),
        bytes
    );
}

// ---------------------------------------------------------------------------------------------------------------
// export completion (harmony/export-completion)

/// Three pending versions exported at once (multiple_pending_versions_reconcile_once_like_node).
#[test]
fn multiple_pending_versions_are_exported_at_once() {
    let h = pending();
    h.bit("export --verbose");
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
    for v in ["0.0.1", "0.0.2", "0.0.3"] {
        assert!(
            remote_has_version(&h, &format!("ws-{v}"), "bar/foo", v),
            "{v} on the remote"
        );
    }
}

/// export --json --head-only --all-versions (json_ignores_head_only_like_node): every version is sent.
#[test]
fn json_head_only_with_all_versions_sends_every_version() {
    let h = pending();
    h.json("export --head-only --all-versions");
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
    assert!(remote_has_version(&h, "ws-v1", "bar/foo", "0.0.1"));
}

/// export --json in an empty workspace (empty_json_export_matches_node).
#[test]
fn an_empty_json_export() {
    let h = Helper::with_remote(R);
    let out = h.json("export");
    assert!(out.is_object(), "{out}");
    assert!(remote_components(&h, R).is_empty());
}

/// export */missing* (unmatched_wildcard_does_not_export_pending_components).
#[test]
fn an_unmatched_pattern_exports_nothing() {
    let h = pending();
    let _ = h.run("export */missing*");
    assert!(
        remote_components(&h, R).is_empty(),
        "{}",
        remote_index(&h, R)
    );
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 3);
}

/// A workspace whose scope is embedded in `.git/bit` (embedded_scope_export_matches_node).
#[test]
fn an_embedded_scope_exports() {
    let h = pending();
    fs::create_dir(h.path(".git")).unwrap();
    fs::rename(h.path(".bit"), h.path(".git/bit")).unwrap();
    h.bit("export --verbose");
    assert!(!h.path(".bit").exists(), "no .bit created next to .git/bit");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert_eq!(staged(&h, &format!("{R}/bar/foo")), 0);
}

/// A pending component no longer in .bitmap is still exported (scope_only_pending_component_exports_with_untracked_warning_like_node).
#[test]
fn a_pending_component_missing_from_the_bitmap_is_exported() {
    let h = pending();
    let mut bm = h.bitmap();
    bm.as_object_mut().unwrap().remove("bar/foo");
    h.write(".bitmap", &serde_json::to_string_pretty(&bm).unwrap());
    h.bit("export --verbose");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
}

/// A soft-deleted component tagged and exported (main_removal_export_reports_deleted_component_like_node): nothing
/// staged after; `import <remote>/**` skips it elsewhere.
#[test]
fn a_deleted_component_export_removes_it_from_the_scope() {
    let h = pending();
    h.bit("export");
    h.populate_in(R, 1);
    h.bit("tag comp1");
    h.bit("export");
    h.bit("delete bar/foo --silent");
    let _ = h.run("tag --unmodified --message removed");
    h.bit("export --verbose");
    let s = h.status();
    assert!(s["stagedComponents"].as_array().unwrap().is_empty(), "{s}");
    assert!(
        s["locallySoftRemoved"].as_array().unwrap().is_empty(),
        "{s}"
    );
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/** -x"));
    assert_eq!(
        bitmap_names(&b),
        ids(&["comp1"]),
        "a deleted component isn't imported by a pattern"
    );
}

/// export --json of a removal (main_removal_json_retains_published_component_ids).
#[test]
fn a_deleted_component_json_export_lists_it() {
    let h = pending();
    h.bit("export");
    h.bit("delete bar/foo --silent");
    let _ = h.run("tag --unmodified --message removed");
    let out = h.json("export");
    assert!(out.to_string().contains("bar/foo"), "{out}");
}

/// After export, the components' generated packages are written again: a stale property is gone
/// (export_rebuilds_generated_packages_without_stale_properties).
#[test]
fn export_rewrites_the_generated_packages() {
    let h = pending();
    h.bit("link");
    let p = format!("node_modules/@{R}/bar.foo/package.json");
    let mut m: Value = serde_json::from_str(&h.read(&p)).unwrap();
    m["obsoleteExportFixture"] = json!(true);
    h.write(&p, &serde_json::to_string_pretty(&m).unwrap());
    h.bit("export");
    let m: Value = serde_json::from_str(&h.read(&p)).unwrap();
    assert!(m.get("obsoleteExportFixture").is_none(), "{m}");
}

/// Exported components with a dependency: their generated packages are written again with the exported version
/// (exported_component_dependency_packages_match_node).
#[test]
fn exported_dependency_packages_are_linked() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag --message dependencies");
    h.bit("export --verbose");
    let m: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp1/package.json"))).unwrap();
    assert_eq!(m["name"], format!("@{R}/comp1"));
    assert_eq!(m["version"], "0.0.1", "{m}");
    assert_eq!(m["componentId"]["version"], "0.0.1", "{m}");
}

// ---------------------------------------------------------------------------------------------------------------
// import (e2e/commands/import.e2e.ts)

/// stand alone component (without dependencies) › added to .bitmap, at `{scope}/{name}` (a_stand_alone_component_is_imported).
#[test]
fn a_stand_alone_component_is_imported() {
    let (_a, b) = exported_simple();
    b.bit(&format!("import {R}/global/simple -x"));
    let bm = b.bitmap();
    assert_eq!(bm["global/simple"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["global/simple"]["rootDir"], SIMPLE_DIR, "{bm}");
    assert_eq!(b.read(&format!("{SIMPLE_DIR}/simple.js")), FOO_FIXTURE);
    assert_eq!(local_version(&b, &format!("{R}/global/simple")), "0.0.1");
}

/// A clean imported component updates to a newer remote version (a_clean_imported_component_updates_like_node).
#[test]
fn a_clean_imported_component_updates() {
    let a = Helper::with_remote(R);
    a.write("bar/foo.js", "module.exports = () => 'first';");
    a.bit("add bar -i bar/foo");
    a.bit("tag bar/foo");
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/bar/foo -x"));
    a.write("bar/foo.js", "module.exports = () => 'second';");
    a.bit("tag bar/foo --message second");
    a.bit("export");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(b.bitmap()["bar/foo"]["version"], "0.0.2");
    assert_eq!(
        b.read(&format!("{R}/bar/foo/foo.js")),
        "module.exports = () => 'second';"
    );
    let s = b.status();
    assert!(
        s["modifiedComponents"].as_array().unwrap().is_empty(),
        "{s}"
    );
}

/// A clean import of a version that added and deleted files (a_clean_import_updates_added_and_deleted_files_like_node):
/// the added file is written, the changed one updated. (Legacy's case passes `-m bar/foo.js`; see
/// files_keep_their_relative_paths for that bug, here the main file is relative to the component directory.)
#[test]
fn a_clean_import_updates_added_and_deleted_files() {
    let a = Helper::with_remote(R);
    a.write("bar/foo.js", "module.exports = () => 'first';");
    a.write("bar/old.js", "module.exports = 'old';");
    a.bit("add bar -i bar/foo -m foo.js");
    a.bit("tag bar/foo");
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/bar/foo -x"));
    a.remove("bar/old.js");
    a.write("bar/new.js", "module.exports = 'new';");
    a.write("bar/foo.js", "module.exports = () => 'second';");
    a.bit("tag bar/foo --message second");
    a.bit("export");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(b.bitmap()["bar/foo"]["version"], "0.0.2");
    assert_eq!(
        b.read(&format!("{R}/bar/foo/foo.js")),
        "module.exports = () => 'second';"
    );
    assert_eq!(
        b.read(&format!("{R}/bar/foo/new.js")),
        "module.exports = 'new';"
    );
}

/// Re-importing a clean imported component (a_clean_reimport_is_up_to_date_like_node): success, .bitmap unchanged.
#[test]
fn a_clean_reimport_is_up_to_date() {
    let (_a, b) = exported_simple();
    b.bit(&format!("import {R}/global/simple -x"));
    let before = b.bitmap();
    b.bit(&format!("import {R}/global/simple -x"));
    let after = b.bitmap();
    assert_eq!(after["global/simple"], before["global/simple"]);
}

/// re-import after deleting the component physically (a_physically_deleted_import_is_restored_like_node,
/// a_physically_deleted_component_is_imported_again).
#[test]
fn a_physically_deleted_component_is_imported_again() {
    let (_a, b) = exported_simple();
    b.bit(&format!("import {R}/global/simple -x"));
    b.remove(R);
    b.bit(&format!("import {R}/global/simple -x"));
    assert_eq!(b.read(&format!("{SIMPLE_DIR}/simple.js")), FOO_FIXTURE);
    assert_eq!(b.bitmap()["global/simple"]["rootDir"], SIMPLE_DIR);
}

/// when the destination is an existing empty directory › written there (an_existing_empty_directory_is_written).
#[test]
fn an_existing_empty_directory_is_written() {
    let (_a, b) = exported_simple();
    fs::create_dir_all(b.path(SIMPLE_DIR)).unwrap();
    b.bit(&format!("import {R}/global/simple -x"));
    assert!(b.path(&format!("{SIMPLE_DIR}/simple.js")).is_file());
}

/// when the destination directory is not empty › not imported, the existing file kept, an error
/// (a_non_empty_directory_is_not_overwritten; the --override half: bitx has no --override).
#[test]
fn a_non_empty_directory_is_not_overwritten() {
    let (_a, b) = exported_simple();
    b.write(&format!("{SIMPLE_DIR}/my-file.js"), "console.log()");
    b.fails(&format!("import {R}/global/simple -x"));
    assert!(
        b.path(&format!("{SIMPLE_DIR}/simple.js"))
            .symlink_metadata()
            .is_err(),
        "not written"
    );
    assert_eq!(b.read(&format!("{SIMPLE_DIR}/my-file.js")), "console.log()");
    assert!(b.bitmap().get("global/simple").is_none());
}

/// when the destination is a file › not imported, the file kept, an error (a_file_at_the_directory_is_not_overwritten).
#[test]
fn a_file_at_the_directory_is_not_overwritten() {
    let (_a, b) = exported_simple();
    b.write(SIMPLE_DIR, "console.log()");
    b.fails(&format!("import {R}/global/simple -x"));
    assert!(b.path(SIMPLE_DIR).is_file());
    assert_eq!(b.read(SIMPLE_DIR), "console.log()");
}

/// with a specific path, using -p flag (the_path_flag_sets_the_directory, the_path_option_materializes_a_new_component_like_node).
#[test]
fn the_path_flag_sets_the_directory() {
    let (_a, b) = exported_simple();
    b.bit(&format!(
        "import {R}/global/simple -p my-custom-location -x"
    ));
    assert!(b.path("my-custom-location/simple.js").is_file());
    assert_eq!(b.bitmap()["global/simple"]["rootDir"], "my-custom-location");
    assert!(!b.path(SIMPLE_DIR).exists());
}

/// import component with custom dsl as destination dir › valid DSL (a_valid_default_directory_dsl_places_the_component,
/// a_custom_directory_template_materializes_like_node).
#[test]
fn a_valid_default_directory_dsl_places_the_component() {
    let (_a, b) = exported_simple();
    set_default_directory(&b, "{scope}/-{name}-");
    b.bit(&format!("import {R}/global/simple -x"));
    b.bit(&format!("import {R}/global/simple -x"));
    let dir = format!("{R}/-global/simple-");
    assert!(b.path(&format!("{dir}/simple.js")).is_file());
    assert_eq!(b.bitmap()["global/simple"]["rootDir"], dir);
}

/// import component with custom dsl › invalid parameter › an error (an_invalid_default_directory_dsl_fails).
#[test]
fn an_invalid_default_directory_dsl_fails() {
    let (_a, b) = exported_simple();
    set_default_directory(&b, "{non-exist-param}/{name}");
    let out = b.fails(&format!("import {R}/global/simple -x"));
    assert!(out.contains("non-exist-param"), "{out}");
    assert!(b.bitmap().get("global/simple").is_none());
}

/// `workspace.jsonc` › teambit.workspace/workspace › defaultDirectory.
fn set_default_directory(h: &Helper, dir: &str) {
    let text = h.read("workspace.jsonc");
    let mut v: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => serde_json::from_str(&strip_jsonc_comments(&text)).expect("workspace.jsonc"),
    };
    v["teambit.workspace/workspace"]["defaultDirectory"] = Value::String(dir.into());
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `//` and `/* */` comments out of JSONC (not inside strings).
fn strip_jsonc_comments(s: &str) -> String {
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
    // trailing commas
    let re: Vec<char> = out.chars().collect();
    let mut cleaned = String::new();
    for (i, c) in re.iter().enumerate() {
        if *c == ',' {
            let next = re[i + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(*c);
    }
    cleaned
}

/// with an existing component in bit.map (as author) › written to the bit.map paths, nothing in the components
/// directory; importing again works (an_authored_component_keeps_its_bitmap_paths, an_authored_component_reimports_at_its_bitmap_paths_like_node).
#[test]
fn an_authored_component_keeps_its_bitmap_paths() {
    let a = tagged_bar_foo();
    a.bit("export");
    let bitmap = a.read(".bitmap");
    let b = fresh(&a, "ws2");
    b.write(".bitmap", &bitmap);
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(b.read("bar/foo.js"), FOO_FIXTURE);
    assert!(
        !b.path(R).exists(),
        "nothing written to the default directory"
    );
    assert!(!b.path("foo.js").exists());
    assert_eq!(b.bitmap()["bar/foo"]["rootDir"], "bar");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert!(!b.path("node_modules/undefined").exists());
}

/// A tracked authored component whose local scope was lost, imported with installation
/// (authored_paths_and_installation_match_released_node_after_reinitialization): files restored, the package linked.
#[test]
fn an_authored_component_after_a_lost_scope_is_imported_and_linked() {
    let a = tagged_bar_foo();
    a.bit("export");
    let bitmap = a.read(".bitmap");
    let b = fresh(&a, "ws2");
    b.write(".bitmap", &bitmap);
    b.bit(&format!("import {R}/bar/foo"));
    assert_eq!(b.read("bar/foo.js"), FOO_FIXTURE);
    assert!(
        b.path(&format!("node_modules/@{R}/bar.foo/package.json"))
            .exists(),
        "the component package is linked"
    );
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.1");
}

/// The imported `bar/foo`, modified locally.
fn modified_bar_foo() -> (Helper, Helper) {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/bar/foo -x"));
    b.write(
        &format!("{R}/bar/foo/foo.js"),
        "module.exports = function foo() { return 'got foo v2'; };",
    );
    (a, b)
}

/// import a component when the local version is modified › without --override › unable to import, the change
/// kept (a_modified_component_needs_override; bitx has no --override).
#[test]
fn a_modified_component_is_not_overridden_by_import() {
    let (_a, b) = modified_bar_foo();
    let r = b.run(&format!("import {R}/bar/foo -x"));
    assert!(!r.ok, "legacy refuses: {}", r.out);
    assert_eq!(
        b.read(&format!("{R}/bar/foo/foo.js")),
        "module.exports = function foo() { return 'got foo v2'; };"
    );
}

/// re-import a component after tagging the modification (a_tagged_modification_is_imported_again).
#[test]
fn a_tagged_modification_is_imported_again() {
    let (_a, b) = modified_bar_foo();
    b.bit("tag");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.2");
    assert_eq!(
        b.read(&format!("{R}/bar/foo/foo.js")),
        "module.exports = function foo() { return 'got foo v2'; };"
    );
}

/// importing a component when it has a local tag › the local version and files kept; importing a specific version
/// works (a_local_tag_survives_an_import, a_local_tag_survives_reimport_like_node).
#[test]
fn a_local_tag_survives_an_import() {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/bar/foo --path components/bar/foo -x"));
    b.write("components/bar/foo/foo.js", "v2");
    b.bit("tag");
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.2");
    b.bit(&format!("import {R}/bar/foo -x"));
    assert_eq!(local_version(&b, &format!("{R}/bar/foo")), "0.0.2");
    assert_eq!(b.bitmap()["bar/foo"]["version"], "0.0.2");
    assert_eq!(b.read("components/bar/foo/foo.js"), "v2");
    assert_eq!(
        staged(&b, &format!("{R}/bar/foo")),
        1,
        "the local tag is still staged"
    );
    b.bit(&format!("import {R}/bar/foo@0.0.1 -x"));
}

/// Files keep their relative paths (files_keep_their_relative_paths), the main file given as legacy's e2e does:
/// relative to the current directory (`add src -m src/imprel.js`).
#[test]
fn files_keep_their_relative_paths() {
    files_keep_their_relative_paths_with("src/imprel.js");
}

/// files_keep_their_relative_paths with the main file relative to the component directory.
#[test]
fn files_keep_their_relative_paths_main_in_dir() {
    files_keep_their_relative_paths_with("imprel.js");
}

fn files_keep_their_relative_paths_with(main: &str) {
    let a = Helper::with_remote(R);
    a.write("src/imprel.js", FOO_FIXTURE);
    a.write("src/imprel.spec.js", FOO_FIXTURE);
    a.write("src/utils/myUtil.js", FOO_FIXTURE);
    a.bit(&format!("add src -m {main} -i imprel/imprel"));
    a.bit("tag imprel/imprel");
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/imprel/imprel -x"));
    for file in ["imprel.js", "imprel.spec.js", "utils/myUtil.js"] {
        assert!(
            b.path(&format!("{R}/imprel/imprel/{file}")).is_file(),
            "{file}"
        );
    }
}

/// comp1 → comp2 → comp3 exported to a fresh remote.
fn exported_chain(count: usize) -> Helper {
    let a = Helper::with_remote(R);
    a.populate_in(R, count);
    a.bit("tag");
    a.bit("export");
    a
}

/// import with wildcards › import the entire scope (a_wildcard_imports_the_whole_scope, a_file_remote_wildcard_import_matches_node).
#[test]
fn a_wildcard_imports_the_whole_scope() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/* -x"));
    assert_eq!(bitmap_names(&b), ids(&["comp1", "comp2", "comp3"]));
    for n in 1..=3 {
        assert!(
            b.path(&format!("{R}/comp{n}/index.js")).is_file(),
            "comp{n}"
        );
        assert_eq!(local_version(&b, &format!("{R}/comp{n}")), "0.0.1");
    }
    let c = fresh(&a, "ws3");
    c.bit(&format!("import {R}/** -x"));
    assert_eq!(bitmap_names(&c), ids(&["comp1", "comp2", "comp3"]));
}

/// File-remote wildcards filter, and an empty match succeeds importing nothing
/// (file_remote_wildcards_filter_and_report_empty_matches_like_node).
#[test]
fn file_remote_wildcards_filter_and_an_empty_match_succeeds() {
    let a = exported_chain(3);
    let c = fresh(&a, "ws3");
    c.bit(&format!("import {R}/missing* -x"));
    assert!(bitmap_names(&c).is_empty());
}

/// File-remote wildcards filter by name (file_remote_wildcards_filter_and_report_empty_matches_like_node, `comp[12]*`).
#[test]
fn file_remote_wildcards_filter() {
    let a = exported_chain(3);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp[12]* -x"));
    assert_eq!(bitmap_names(&b), ids(&["comp1", "comp2"]));
}

/// `import <scope>/**` skips deprecated components unless --include-deprecated (import.e2e.ts › wildcards and
/// deprecated components): the file remote's index.json listing must see the deprecation.
#[test]
fn a_wildcard_skips_deprecated_components() {
    let a = exported_chain(2);
    a.bit("deprecate comp2");
    a.bit("tag comp2 --unmodified");
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/** -x"));
    assert_eq!(bitmap_names(&b), ids(&["comp1"]));
    let c = fresh(&a, "ws3");
    c.bit(&format!("import {R}/** --include-deprecated -x"));
    assert_eq!(bitmap_names(&c), ids(&["comp1", "comp2"]));
}

/// A deprecated, tagged and exported component shows as deprecated in `list --json` (legacy reads the deprecation
/// aspect of the version), here and in a workspace importing it.
#[test]
fn a_deprecated_component_lists_as_deprecated() {
    let a = exported_chain(2);
    a.bit("deprecate comp2");
    a.bit("tag comp2 --unmodified");
    a.bit("export");
    assert_eq!(a.listed(&format!("{R}/comp2"))["deprecated"], true);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(b.listed(&format!("{R}/comp2"))["deprecated"], true);
}

/// `import --objects`: the objects land in the local scope, nothing is written to the workspace.
#[test]
fn objects_only_import_writes_nothing() {
    let a = exported_chain(1);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import {R}/comp1 --objects"));
    assert!(bitmap_names(&b).is_empty());
    assert!(!b.path(R).exists());
    assert!(
        !object_names(&b.path(".bit")).is_empty(),
        "objects fetched into the local scope"
    );
}

/// One export to two remotes: each component goes to its own scope's remote.
#[test]
fn one_export_reaches_two_remotes() {
    let h = Helper::with_remote(R);
    let other = "other-scope";
    h.remote(other);
    h.bar_foo();
    h.write("baz/qux.js", "module.exports = 1;");
    h.bit(&format!("add baz -i baz/qux -s {other}"));
    h.bit("tag");
    h.bit("export");
    assert_eq!(remote_components(&h, R), ids(&["bar/foo"]));
    assert_eq!(remote_components(&h, other), ids(&["baz/qux"]));
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {other}/baz/qux -x"));
    assert_eq!(b.bitmap()["baz/qux"]["scope"], other);
}

/// On main, `import <scope>/**` with a lane-only component in the scope (exported on a lane): main's components
/// import, the lane-only one doesn't break the pattern.
#[test]
fn a_wildcard_on_main_skips_lane_only_components() {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit("lane create dev");
    b.write("comp1/index.js", "module.exports = () => 'comp1';");
    b.bit("add comp1");
    b.bit("snap --message lane");
    b.bit("export");
    let c = fresh(&a, "ws3");
    c.bit(&format!("import {R}/** -x"));
    assert!(
        bitmap_names(&c).contains(&"bar/foo".to_string()),
        "{}",
        c.bitmap()
    );
}

/// Importing by package name (`@remote-scope/comp2`) instead of the id.
#[test]
fn a_component_is_imported_by_its_package_name() {
    let a = exported_chain(2);
    let b = fresh(&a, "ws2");
    b.bit(&format!("import @{R}/comp2 -x"));
    assert_eq!(bitmap_names(&b), ids(&["comp2"]));
    assert_eq!(local_version(&b, &format!("{R}/comp2")), "0.0.1");
}

/// A lane workspace importing `<remote>/**` (lane_wildcard_selection_matches_node): main's components come too.
#[test]
fn a_wildcard_on_a_lane_imports_main_components_too() {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit("lane create dev");
    b.write("comp1/index.js", "module.exports = () => 'comp1';");
    b.bit("add comp1");
    b.bit("snap --message lane");
    b.bit("export");
    assert_eq!(remote_lanes(&a, R), ids(&["dev"]));
    b.bit(&format!("import {R}/** -x"));
    assert_eq!(bitmap_names(&b), ids(&["bar/foo", "comp1"]));
    // a lane component by name: the lane's version stays
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(bitmap_names(&b), ids(&["bar/foo", "comp1"]));
}

/// A lane workspace behind its remote lane, importing `<remote>/**` (changed_remote_lane_head_merges_or_declines_like_node,
/// first part): legacy refuses (the lane diverged/updates need --merge), the workspace unchanged.
#[test]
fn a_wildcard_import_behind_the_remote_lane_leaves_the_workspace_alone() {
    let a = tagged_bar_foo();
    a.bit("export");
    let b = fresh(&a, "ws2");
    b.bit("lane create dev");
    b.write("comp1/index.js", "module.exports = () => 'comp1';");
    b.bit("add comp1");
    b.bit("snap --message first");
    b.bit("export");
    let baseline = a.root.join("baseline");
    copy_dir(&b.ws, &baseline);
    touch(&b, "comp1/index.js", "second lane snap");
    b.bit("snap --message second");
    b.bit("export");
    copy_dir(&baseline, &b.ws);
    let bitmap = b.read(".bitmap");
    let file = b.read("comp1/index.js");
    let r = b.run(&format!("import {R}/** -x"));
    if !r.ok {
        assert_eq!(b.read(".bitmap"), bitmap);
    }
    assert_eq!(
        b.read("comp1/index.js"),
        file,
        "the local lane component's files aren't touched: {}",
        r.out
    );
}

// ---------------------------------------------------------------------------------------------------------------
// remote commands outside a workspace (flows/remote-commands-outside-workspace.e2e.ts)

/// bit status outside a workspace fails (status_outside_workspace).
#[test]
fn status_outside_a_workspace_fails() {
    let h = Helper::with_remote(R);
    let outside = h.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let out = std::process::Command::new(bin())
        .arg("status")
        .current_dir(&outside)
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
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// bit list without a remote outside a workspace fails (list_without_remote_flag_outside_workspace).
#[test]
fn list_outside_a_workspace_fails() {
    let h = Helper::with_remote(R);
    let outside = h.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let out = std::process::Command::new(bin())
        .arg("list")
        .current_dir(&outside)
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
        !out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
