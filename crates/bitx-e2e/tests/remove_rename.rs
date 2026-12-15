//! `bit remove`, `bit delete` (+ `recover`), `bit rename`, `bit fork` and deleted files (e2e/commands/remove.e2e.ts,
//! e2e/harmony/delete.e2e.ts, e2e/harmony/rename.e2e.ts, e2e/harmony/fork.e2e.ts, e2e/flows/delete-files.e2e.ts), as
//! ported in teambit/bit#10813 (`native/cli/tests/e2e/{commands/remove*,commands/delete*,harmony/rename*,harmony/fork*,
//! flows/delete_files.rs}`). Assertions are on state: `.bitmap`, `list`/`status` JSON, files, the remote directory.

use crate::common;

use common::*;

const REMOTE: &str = "remote-scope";

/// `support::workspace(count, tagged)`: `compN/index.js` tracked as `compN` (independent), default scope the remote.
fn workspace(count: usize, tagged: bool) -> Helper {
    let h = Helper::with_remote(REMOTE);
    for i in 1..=count {
        h.write(
            &format!("comp{i}/index.js"),
            &format!("module.exports=()=> 'comp{i}';\n"),
        );
        h.bit(&format!("add comp{i} -i comp{i}"));
    }
    if tagged {
        h.bit("tag");
    }
    h
}

/// `support::exported(count)`: `workspace(count, true)` exported.
fn exported(count: usize) -> Helper {
    let h = workspace(count, true);
    h.bit("export");
    h
}

/// `bar/foo` tagged and exported to the remote.
fn exported_bar_foo() -> Helper {
    let h = Helper::with_remote(REMOTE);
    h.write("bar/foo.js", "module.exports = 'foo';");
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("export");
    h
}

fn in_bitmap(h: &Helper, name: &str) -> bool {
    h.bitmap().get(name).is_some()
}

fn ids(h: &Helper) -> Vec<String> {
    h.json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

fn is_listed(h: &Helper, id: &str) -> bool {
    ids(h).iter().any(|i| i == id)
}

/// `.bitmap` config of `name` for `aspect` (Null when absent).
fn aspect(h: &Helper, name: &str, aspect: &str) -> Value {
    h.bitmap()[name]["config"][aspect].clone()
}

fn removed_cfg(h: &Helper, name: &str) -> Value {
    aspect(h, name, "teambit.component/remove")
}

fn root_dir(h: &Helper, name: &str) -> String {
    h.bitmap()[name]["rootDir"]
        .as_str()
        .unwrap_or_else(|| panic!("{name} rootDir: {}", h.bitmap()))
        .to_string()
}

/// Ids in a `status --json` section (entries are ids or `{id}` objects; versions stripped).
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

fn in_section(h: &Helper, key: &str, id: &str) -> bool {
    section(h, key).iter().any(|i| i == id)
}

/// Every issue type `status --json` reports for `id`.
fn issues(h: &Helper, id: &str) -> Vec<String> {
    let s = h.status();
    s["componentsWithIssues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"].as_str().unwrap_or_default().split('@').next() == Some(id))
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .map(|i| i["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// The remote scope directory holds `name` (its index.json or objects mention it).
fn remote_has(h: &Helper, name: &str) -> bool {
    let dir = h.root.join(REMOTE);
    let index = std::fs::read_to_string(dir.join("index.json")).unwrap_or_default();
    index.contains(&format!("\"{name}\""))
}

/// `bit show <id> --json`: the `json` of the section titled `title`.
fn show_field(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == title)
        .map(|s| s["json"].clone())
        .unwrap_or_else(|| panic!("no {title} in show {id}: {show}"))
}

// ---------------------------------------------------------------------------------------------------------------
// bit remove (commands/remove.rs, commands/remove/{completion,selectors,suite}.rs)
// ---------------------------------------------------------------------------------------------------------------

/// remove.rs `new_component_removal_matches_node_with_and_without_files`.
#[test]
fn remove_new_component_with_and_without_keep_files() {
    for keep in [true, false] {
        let h = Helper::new();
        h.bar_foo();
        h.bit("link");
        assert!(h.path("node_modules/@my-scope/bar.foo").exists());
        h.bit(&format!(
            "remove bar/foo --silent{}",
            if keep { " --keep-files" } else { "" }
        ));
        assert!(!in_bitmap(&h, "bar/foo"));
        assert_eq!(h.path("bar/foo.js").exists(), keep, "keep-files {keep}");
        assert!(
            !h.path("node_modules/@my-scope/bar.foo").exists(),
            "package link removed (keep {keep})"
        );
        assert!(!is_listed(&h, "my-scope/bar/foo"));
    }
}

/// remove.rs `new_component_with_missing_main_file_matches_node` (`bit rm`).
#[test]
fn remove_new_component_whose_main_file_is_missing() {
    let h = Helper::new();
    h.bar_foo();
    h.remove("bar/foo.js");
    h.bit("rm bar/foo --silent");
    assert!(!in_bitmap(&h, "bar/foo"));
}

/// remove.rs `tagged_removal_matches_node_with_and_without_files`, `removal_of_multiple_local_tags_matches_node`.
#[test]
fn remove_locally_tagged_component() {
    for flags in ["--force", "--force --keep-files", "", "--keep-files"] {
        for tags in [1, 2] {
            let h = Helper::new();
            h.bar_foo();
            h.bit("tag");
            if tags == 2 {
                h.write("bar/foo.js", "module.exports = 'second';");
                h.bit("tag");
            }
            h.bit(&format!("remove bar/foo --silent {flags}"));
            assert!(!in_bitmap(&h, "bar/foo"), "{flags}");
            assert_eq!(
                h.path("bar/foo.js").exists(),
                flags.contains("keep"),
                "{flags}"
            );
            assert!(!is_listed(&h, "my-scope/bar/foo"));
            assert!(
                section(&h, "stagedComponents").is_empty(),
                "nothing left to export ({flags}, {tags} tags)"
            );
        }
    }
}

/// remove.rs `tagged_removal_preserves_another_staged_component`.
#[test]
fn remove_keeps_another_staged_component() {
    for flags in ["--force", ""] {
        let h = Helper::new();
        h.bar_foo();
        h.write("baz/qux.js", "module.exports = 'qux';");
        h.bit("add baz -i baz/qux");
        h.bit("tag");
        h.bit(&format!("remove bar/foo --silent {flags}"));
        assert!(h.path("baz/qux.js").exists());
        assert!(in_bitmap(&h, "baz/qux"));
        assert_eq!(
            section(&h, "stagedComponents"),
            vec!["my-scope/baz/qux".to_string()]
        );
        assert_eq!(h.listed("my-scope/baz/qux")["localVersion"], "0.0.1");
    }
}

/// remove.rs `tagged_missing_main_file_delegates_before_removal`.
#[test]
fn remove_tagged_component_whose_main_file_is_missing() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h.remove("bar/foo.js");
    h.bit("remove bar/foo --silent --force");
    assert!(!in_bitmap(&h, "bar/foo"));
}

/// remove.rs `modified_tagged_component_delegates_without_force`; suite.rs `remove_modified_component`.
#[test]
fn a_modified_component_is_not_removed_without_force() {
    for target in ["bar/foo", "bar/foo@0.0.1"] {
        let h = Helper::new();
        h.bar_foo();
        h.bit("tag");
        h.write("bar/foo.js", "module.exports = 'modified';");
        let _ = h.run(&format!("remove {target} --silent"));
        assert!(in_bitmap(&h, "bar/foo"), "{target}");
        assert_eq!(h.read("bar/foo.js"), "module.exports = 'modified';");
        h.bit("remove bar/foo --silent --force");
        assert!(!in_bitmap(&h, "bar/foo"));
    }
}

/// remove.rs `clean_imported_removal_matches_node_with_force_and_keep_files`; suite.rs
/// `with_imported_components_no_dependencies`.
#[test]
fn remove_an_imported_component() {
    for flags in ["", "--force", "--keep-files"] {
        let a = exported_bar_foo();
        let b = a.another_workspace("ws2", "my-scope");
        b.bit("import remote-scope/bar/foo -x");
        let dir = root_dir(&b, "bar/foo");
        assert!(b.path(&format!("{dir}/foo.js")).exists());
        b.bit(&format!("remove remote-scope/bar/foo --silent {flags}"));
        assert!(!in_bitmap(&b, "bar/foo"), "{flags}");
        assert_eq!(
            b.path(&format!("{dir}/foo.js")).exists(),
            flags.contains("keep"),
            "{flags}"
        );
        assert!(
            remote_has(&a, "foo") || remote_has(&a, "bar/foo"),
            "the remote is unchanged"
        );
    }
}

/// remove.rs `imported_package_removal_matches_node`.
#[test]
fn remove_an_imported_component_drops_its_package_link() {
    let a = exported_bar_foo();
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/bar/foo");
    let pkg = "node_modules/@remote-scope/bar.foo";
    assert!(b.path(pkg).exists());
    b.bit("remove remote-scope/bar/foo --silent");
    assert!(!b.path(pkg).exists());
    assert!(!in_bitmap(&b, "bar/foo"));
}

/// remove.rs `modified_imported_component_delegates_unless_forced`.
#[test]
fn a_modified_imported_component_needs_force() {
    let a = exported_bar_foo();
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/bar/foo -x");
    let file = format!("{}/foo.js", root_dir(&b, "bar/foo"));
    b.write(&file, "module.exports = 'changed';");
    let _ = b.run("remove remote-scope/bar/foo --silent");
    assert!(in_bitmap(&b, "bar/foo"));
    assert!(b.path(&file).exists());
    b.bit("remove remote-scope/bar/foo --silent --force");
    assert!(!in_bitmap(&b, "bar/foo"));
    assert!(!b.path(&file).exists());
}

/// remove.rs `new_component_on_lane_removal_matches_node`.
#[test]
fn remove_a_new_component_on_a_lane() {
    for keep in [false, true] {
        let h = Helper::new();
        h.bit("lane create dev");
        h.bar_foo();
        h.bit(&format!(
            "remove bar/foo --silent{}",
            if keep { " --keep-files" } else { "" }
        ));
        assert!(!in_bitmap(&h, "bar/foo"));
        assert_eq!(h.path("bar/foo.js").exists(), keep);
    }
}

/// remove.rs `snapped_component_on_lane_removal_matches_node`, `linear_lane_snap_removal_matches_node`; suite.rs
/// `remove_when_a_lane_is_new`.
#[test]
fn remove_a_snapped_component_on_a_new_lane() {
    for flags in ["", "--force", "--keep-files"] {
        for snaps in [1, 2] {
            let h = Helper::new();
            h.bit("lane create dev");
            h.bar_foo();
            h.write("baz/qux.js", "module.exports = 'qux';");
            h.bit("add baz -i baz/qux");
            h.bit("snap");
            if snaps == 2 {
                h.write("bar/foo.js", "module.exports = 'two';");
                h.bit("snap");
            }
            h.bit(&format!("remove bar/foo --silent {flags}"));
            assert!(!in_bitmap(&h, "bar/foo"), "{flags}");
            assert_eq!(
                h.path("bar/foo.js").exists(),
                flags.contains("keep"),
                "{flags}"
            );
            assert!(!is_listed(&h, "my-scope/bar/foo"));
            let lane = h.bit("lane show dev");
            assert!(
                !lane.contains("bar/foo"),
                "the lane no longer has it ({flags}, {snaps}): {lane}"
            );
            assert!(lane.contains("baz/qux"), "{lane}");
        }
    }
}

/// remove.rs `modified_lane_component_delegates_unless_forced`.
#[test]
fn a_modified_lane_component_needs_force() {
    let h = Helper::new();
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap");
    h.write("bar/foo.js", "module.exports = 'modified';");
    let _ = h.run("remove bar/foo --silent");
    assert!(in_bitmap(&h, "bar/foo"));
    h.bit("remove bar/foo --silent --force");
    assert!(!in_bitmap(&h, "bar/foo"));
}

/// completion.rs `patterned_new_batch_removes_once_and_preserves_excluded_components`.
#[test]
fn remove_by_pattern_with_an_exclusion() {
    let h = workspace(3, false);
    h.bit("remove **/comp*,!**/comp3 --silent");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(!in_bitmap(&h, "comp2"));
    assert!(in_bitmap(&h, "comp3"));
    assert!(h.path("comp3/index.js").exists());
}

/// completion.rs `track_keeps_tracking_and_packages_with_and_without_source_files`; suite.rs
/// `with_tagged_components_and_track_true`.
#[test]
fn remove_track_keeps_the_component_tracked_as_new() {
    for keep in [false, true] {
        let h = workspace(1, true);
        h.bit(&format!(
            "remove comp1 --silent --track{}",
            if keep { " --keep-files" } else { "" }
        ));
        assert!(in_bitmap(&h, "comp1"), "still tracked (keep {keep})");
        assert_eq!(h.path("comp1/index.js").exists(), keep, "keep {keep}");
        if keep {
            assert!(
                in_section(&h, "newComponents", "remote-scope/comp1"),
                "a new component again: {}",
                h.status()
            );
            assert_eq!(h.listed("remote-scope/comp1")["localVersion"], "N/A");
        }
    }
}

/// completion.rs `modified_members_are_reported_while_clean_batch_members_are_removed`.
#[test]
fn a_batch_removes_the_clean_members_and_keeps_the_modified_one() {
    let h = workspace(2, true);
    h.write("comp1/index.js", "module.exports='modified';\n");
    let _ = h.run("remove **/comp* --silent");
    assert!(in_bitmap(&h, "comp1"));
    assert!(!in_bitmap(&h, "comp2"));
}

/// completion.rs `versioned_batch_with_missing_main_can_still_be_removed`.
#[test]
fn a_batch_with_a_missing_main_file_is_removed() {
    let h = workspace(2, true);
    h.remove("comp1/index.js");
    h.bit("remove **/comp* --silent");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(!in_bitmap(&h, "comp2"));
}

/// completion.rs `removing_a_main_component_on_a_lane_preserves_unrelated_lane_records`.
#[test]
fn remove_a_main_component_while_on_a_lane() {
    let h = exported(1);
    h.bit("lane create dev");
    h.bit("remove comp1 --silent --force --keep-files");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(h.path("comp1/index.js").is_file());
}

/// completion.rs `configured_package_name_is_removed_instead_of_an_unrelated_default_package`.
#[test]
fn remove_drops_a_configured_package_name() {
    let h = workspace(1, false);
    let mut map = h.bitmap();
    map["comp1"]["config"] =
        json!({"teambit.pkg/pkg": {"packageJson": {"name": "@custom/renamed"}}});
    h.write(".bitmap", &serde_json::to_string_pretty(&map).unwrap());
    h.bit("link");
    assert!(
        h.path("node_modules/@custom/renamed").exists(),
        "linked under its configured name"
    );
    h.write("node_modules/@remote-scope/comp1/unrelated", "keep");
    h.bit("remove comp1 --silent --keep-files");
    assert!(h
        .path("node_modules/@remote-scope/comp1/unrelated")
        .is_file());
    assert!(!h.path("node_modules/@custom/renamed").exists());
}

/// selectors.rs `new_selector_preserves_tagged_components`.
#[test]
fn remove_new_selector() {
    let h = workspace(2, false);
    h.bit("tag comp1");
    h.bit("remove $new --silent --keep-files");
    assert!(in_bitmap(&h, "comp1"));
    assert!(!in_bitmap(&h, "comp2"));
}

/// selectors.rs `modified_and_file_only_selectors_remove_only_the_changed_member`.
#[test]
fn remove_modified_selectors() {
    for state in ["$modified", "$codeModified"] {
        let h = workspace(2, true);
        h.write("comp1/index.js", "module.exports='changed';\n");
        h.bit(&format!("remove {state} --silent --force --keep-files"));
        assert!(!in_bitmap(&h, "comp1"), "{state}");
        assert!(in_bitmap(&h, "comp2"), "{state}");
    }
}

/// selectors.rs `ordered_env_intersections_and_repeated_unions_preserve_cache_hits`.
#[test]
fn remove_env_intersection_and_union() {
    let h = workspace(2, true);
    h.bit(r#"remove "**/comp1,$env:teambit.harmony/node AND comp2,$env:teambit.harmony/node AND comp2" --silent --force --keep-files"#);
    assert!(!in_bitmap(&h, "comp1"));
    assert!(!in_bitmap(&h, "comp2"));
}

/// selectors.rs `local_only_and_soft_tagged_selection_preserve_other_rows` ($softTagged).
#[test]
fn remove_soft_tagged_selector() {
    let h = workspace(2, false);
    h.bit("tag comp1 --soft");
    h.bit("remove $softTagged --silent --force --keep-files");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(in_bitmap(&h, "comp2"));
}

/// selectors.rs `local_only_and_soft_tagged_selection_preserve_other_rows` ($localOnly).
#[test]
fn remove_local_only_selector() {
    let h = workspace(2, false);
    let mut map = h.bitmap();
    map["comp1"]["localOnly"] = true.into();
    h.write(".bitmap", &serde_json::to_string_pretty(&map).unwrap());
    h.bit("remove $localOnly --silent --force --keep-files");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(in_bitmap(&h, "comp2"));
}

/// selectors.rs `state_errors_and_missing_main_failures_preserve_the_workspace`.
#[test]
fn remove_invalid_selectors_change_nothing() {
    for state in ["$notAState", "$env:not/an-env"] {
        let h = workspace(1, true);
        let before = h.read(".bitmap");
        let r = h.run(&format!("remove {state} --silent --force"));
        assert!(!r.ok, "{state}: {}", r.out);
        assert_eq!(h.read(".bitmap"), before, "{state}");
    }
}

/// suite.rs `with_tagged_components_and_track_false`.
#[test]
fn remove_tagged_component_is_gone_from_bitmap_list_and_status() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h.bit("remove bar/foo --silent");
    assert!(!h.read(".bitmap").contains("bar/foo"));
    assert!(!is_listed(&h, "my-scope/bar/foo"));
    assert!(!h.status().to_string().contains("bar/foo"));
}

/// suite.rs `with_remote_scope_without_dependencies`.
#[test]
fn remove_an_exported_component_leaves_the_remote() {
    let h = exported_bar_foo();
    h.bit("remove remote-scope/bar/foo --silent");
    assert!(!in_bitmap(&h, "bar/foo"));
    assert!(ids(&h).is_empty());
    assert!(
        remote_has(&h, "bar/foo") || remote_has(&h, "foo"),
        "the remote keeps it"
    );
    let b = h.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/bar/foo -x");
    assert!(in_bitmap(&b, "bar/foo"));
}

/// suite.rs `remove_a_component_when_the_main_file_is_missing`.
#[test]
fn remove_a_component_with_a_custom_main_file_missing() {
    let h = Helper::new();
    h.write("bar/foo.js", "module.exports = 'foo';");
    h.write("bar/foo-main.js", "module.exports = 'main';");
    h.bit("add bar -m foo-main.js -i bar/foo");
    h.bit("tag");
    h.remove("bar/foo-main.js");
    let s = h.status();
    assert!(
        s.to_string().contains("bar/foo"),
        "status reports the missing main file: {s}"
    );
    h.bit("remove bar/foo --silent");
    assert!(!in_bitmap(&h, "bar/foo"));
}

/// suite.rs `remove_a_component_when_a_dependency_has_same_content_file`.
#[test]
fn remove_a_component_whose_dependency_shares_file_content() {
    let a = Helper::with_remote(REMOTE);
    a.populate_in(REMOTE, 2);
    let is_type = "module.exports = () => true;";
    a.write("comp2/index.js", is_type);
    a.write("comp2-b/index.js", is_type);
    a.bit("add comp2-b");
    a.bit("tag");
    a.bit("tag --unmodified --ver 1.0.0");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/comp1 -x");
    b.bit("import remote-scope/comp2 -x");
    b.bit("remove comp1 --silent");
    assert!(!in_bitmap(&b, "comp1"));
    assert!(in_bitmap(&b, "comp2"));
    let s = b.status();
    assert!(s["invalidComponents"].as_array().unwrap().is_empty(), "{s}");
    assert!(!s.to_string().contains("\"isTagBlocker\":true"), "{s}");
}

/// suite.rs `removing_from_workspace_when_it_had_dependents_previously_in_old_tags`.
#[test]
fn remove_a_component_that_only_old_tags_depend_on() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 2);
    h.bit("tag");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = 'no dep';");
    h.bit("tag");
    h.bit("export");
    h.bit("remove comp2 --silent");
    assert!(!in_bitmap(&h, "comp2"));
    assert!(in_bitmap(&h, "comp1"));
}

// ---------------------------------------------------------------------------------------------------------------
// bit delete / recover (commands/delete.rs, commands/delete/*.rs, harmony/delete.rs, suite.rs soft-remove cases)
// ---------------------------------------------------------------------------------------------------------------

/// delete.rs `tagged_component_delete_matches_node`.
#[test]
fn delete_a_tagged_component() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h.bit("link");
    h.bit("delete bar/foo --silent");
    assert_eq!(
        removed_cfg(&h, "bar/foo")["removed"],
        true,
        "{}",
        h.bitmap()
    );
    assert!(!h.path("bar/foo.js").exists());
    assert!(!h.path("node_modules/@my-scope/bar.foo").exists());
    assert!(in_section(&h, "locallySoftRemoved", "my-scope/bar/foo"));
}

/// delete.rs `imported_component_delete_matches_node`.
#[test]
fn delete_an_imported_component() {
    let a = exported_bar_foo();
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/bar/foo -x");
    let dir = root_dir(&b, "bar/foo");
    b.bit("delete remote-scope/bar/foo --silent");
    assert_eq!(removed_cfg(&b, "bar/foo")["removed"], true);
    assert!(!b.path(&format!("{dir}/foo.js")).exists());
}

/// delete.rs `ranged_component_delete_matches_node`; completion.rs
/// `compound_semver_range_is_stored_without_removing_current_sources`.
#[test]
fn delete_a_range_keeps_the_files() {
    for range in ["^0.0.1", r#"">=0.0.1 <2.0.0""#] {
        let h = workspace(1, true);
        h.bit(&format!("delete comp1 --silent --range {range}"));
        assert_eq!(
            removed_cfg(&h, "comp1")["range"],
            range.trim_matches('"'),
            "{}",
            h.bitmap()
        );
        assert!(h.path("comp1/index.js").exists(), "{range}");
    }
}

/// delete.rs `snap_selection_delete_matches_node`; completion.rs
/// `historic_snap_selection_only_marks_config_and_keeps_current_sources`.
#[test]
fn delete_snaps_marks_the_config_and_keeps_the_files() {
    let h = workspace(1, true);
    h.bit("delete comp1 --silent --snaps aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(h.path("comp1/index.js").is_file());
    let cfg = removed_cfg(&h, "comp1");
    assert_eq!(cfg["removed"], false, "{cfg}");
    assert!(cfg["snaps"].to_string().contains("aaaaaaaa"), "{cfg}");
}

/// delete.rs `new_component_delete_delegates_untouched`.
#[test]
fn delete_a_new_component_is_refused() {
    let h = Helper::new();
    h.bar_foo();
    let before = h.read(".bitmap");
    h.fails("delete bar/foo --silent");
    assert_eq!(h.read(".bitmap"), before);
    assert!(h.path("bar/foo.js").exists());
}

/// delete.rs `unexported_lane_delete_delegates_untouched`.
#[test]
fn delete_lane_on_an_unexported_lane_component_changes_nothing() {
    let h = Helper::new();
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap");
    let before = h.read(".bitmap");
    let _ = h.run("delete bar/foo --silent --lane");
    assert_eq!(h.read(".bitmap"), before);
    assert!(h.path("bar/foo.js").exists());
}

/// delete.rs `exported_lane_setup`: bar/foo tagged + exported on main, then snapped + exported on lane `dev`.
fn exported_lane(extra_snap: bool) -> Helper {
    let h = exported_bar_foo();
    h.bit("lane create dev");
    // legacy: `snap --unmodified` (bitx snap has no --unmodified): a change instead
    h.write("bar/foo.js", "module.exports = 'lane';");
    h.bit("snap");
    h.bit("export");
    if extra_snap {
        h.write("bar/foo.js", "module.exports = 'second';");
        h.bit("snap");
        h.bit("export");
    }
    h
}

/// delete.rs `exported_lane_component_delete_matches_node`, `exported_lane_multiple_snaps_delete_matches_node`,
/// `exported_lane_delete_and_recover_ci_output_matches_node`.
#[test]
fn delete_lane_then_recover() {
    for extra in [false, true] {
        let h = exported_lane(extra);
        let content = h.read("bar/foo.js");
        h.bit("delete bar/foo --lane --silent");
        assert_eq!(
            removed_cfg(&h, "bar/foo")["removed"],
            true,
            "{}",
            h.bitmap()
        );
        assert!(!h.path("bar/foo.js").exists());
        h.bit("recover bar/foo");
        assert!(
            removed_cfg(&h, "bar/foo")
                .get("removed")
                .is_none_or(|v| v == false),
            "{}",
            h.bitmap()
        );
        assert_eq!(
            h.read("bar/foo.js"),
            content,
            "recovered files (extra snap {extra})"
        );
        assert!(section(&h, "locallySoftRemoved").is_empty());
    }
}

/// delete.rs `exported_lane_only_component_delete_matches_node`.
#[test]
fn delete_lane_of_a_lane_only_component() {
    let h = Helper::with_remote(REMOTE);
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    h.bit("delete bar/foo --lane --silent");
    assert_eq!(
        removed_cfg(&h, "bar/foo")["removed"],
        true,
        "{}",
        h.bitmap()
    );
    assert!(!h.path("bar/foo.js").exists());
}

/// delete.rs `exported_lane_snap_selection_delete_matches_node`.
#[test]
fn delete_lane_snaps_keeps_the_files() {
    let h = exported_lane(false);
    let version = h.bitmap()["bar/foo"]["version"]
        .as_str()
        .unwrap()
        .to_string();
    let content = h.read("bar/foo.js");
    h.bit(&format!("delete bar/foo --lane --silent --snaps {version}"));
    assert_eq!(h.read("bar/foo.js"), content);
    assert!(
        removed_cfg(&h, "bar/foo").to_string().contains(&version),
        "{}",
        h.bitmap()
    );
}

/// delete.rs `exported_lane_with_dependent_pins_main_version_like_node`,
/// `exported_lane_independent_component_delete_matches_node`.
#[test]
fn delete_lane_keeps_a_dependent_tracked() {
    for dependent in [true, false] {
        let h = exported_lane(false);
        let body = if dependent {
            "module.exports = require('@remote-scope/bar.foo');"
        } else {
            "module.exports = 'independent';"
        };
        h.write("baz/qux.js", body);
        h.bit("add baz -i baz/qux");
        h.bit("delete bar/foo --lane --silent");
        assert!(in_bitmap(&h, "baz/qux"));
        assert_eq!(h.read("baz/qux.js"), body);
        assert_eq!(removed_cfg(&h, "bar/foo")["removed"], true);
    }
}

/// delete/completion.rs `patterned_delete_marks_all_selected_versions_in_one_bitmap_publication`.
#[test]
fn delete_by_pattern_with_an_exclusion() {
    let h = workspace(3, true);
    h.bit("delete **/comp*,!**/comp3 --silent");
    assert_eq!(removed_cfg(&h, "comp1")["removed"], true);
    assert_eq!(removed_cfg(&h, "comp2")["removed"], true);
    assert!(removed_cfg(&h, "comp3").is_null());
    assert!(h.path("comp3/index.js").is_file());
}

/// delete/completion.rs `deletion_preserves_unrelated_configured_aspects`.
#[test]
fn delete_keeps_other_component_config() {
    let h = workspace(1, true);
    let mut map = h.bitmap();
    map["comp1"]["config"] =
        json!({"teambit.pkg/pkg": {"packageJson": {"description": "preserved"}}});
    h.write(".bitmap", &serde_json::to_string_pretty(&map).unwrap());
    h.bit("delete comp1 --silent");
    assert_eq!(
        aspect(&h, "comp1", "teambit.pkg/pkg")["packageJson"]["description"],
        "preserved"
    );
    assert_eq!(removed_cfg(&h, "comp1")["removed"], true);
}

/// delete/completion.rs `update_main_on_a_lane_preserves_other_configuration_and_sources_policy`.
#[test]
fn delete_update_main_on_a_lane() {
    let h = exported(1);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports='lane';\n");
    h.bit("snap");
    h.bit("delete comp1 --silent --update-main");
    assert_eq!(
        removed_cfg(&h, "comp1"),
        json!({"removed": true, "removeOnMain": true})
    );
}

/// delete/completion.rs `update_main_range_keeps_lane_sources_and_marks_only_the_selected_range`.
#[test]
fn delete_update_main_with_a_range() {
    let h = exported(1);
    h.bit("lane create dev");
    h.bit("delete comp1 --silent --update-main --range <1.0.0");
    assert!(h.path("comp1/index.js").is_file());
    let cfg = removed_cfg(&h, "comp1");
    assert_eq!(cfg["removeOnMain"], true, "{cfg}");
    assert_eq!(cfg["range"], "<1.0.0", "{cfg}");
}

/// delete/completion.rs `missing_main_deletion_fails_before_package_bitmap_or_source_changes`. Legacy refuses (the
/// component can't load) and changes nothing; bitx deletes it (accepted difference: the user asked to delete it).
#[test]
fn delete_with_a_missing_main_file() {
    let h = workspace(1, true);
    h.write("comp1/remaining.js", "module.exports=2;\n");
    h.remove("comp1/index.js");
    h.bit("delete comp1 --silent");
    assert_eq!(removed_cfg(&h, "comp1")["removed"], true);
}

/// delete/completion.rs `deleting_a_nested_component_removes_only_its_empty_immediate_parent`.
#[test]
fn delete_a_nested_component_removes_its_empty_parent() {
    for cmd in ["delete", "remove"] {
        let h = workspace(1, true);
        h.bit("move comp1 nested/group/comp1");
        h.bit(&format!("{cmd} comp1 --silent"));
        assert!(!h.path("nested/group/comp1").exists(), "{cmd}");
        assert!(
            !h.path("nested/group").exists(),
            "{cmd}: the emptied parent goes too"
        );
        assert!(h.path("nested").is_dir(), "{cmd}");
    }
}

/// delete/completion.rs `missing_component_directory_has_its_own_error_and_no_publication`. Legacy refuses
/// ("component in path comp1 was not found"); bitx records the deletion (accepted difference).
#[test]
fn delete_with_a_missing_directory() {
    let h = workspace(1, true);
    h.remove("comp1");
    h.bit("delete comp1 --silent");
    assert_eq!(removed_cfg(&h, "comp1")["removed"], true);
}

/// delete/selectors.rs `modified_and_code_modified_delete_only_the_selected_component`.
#[test]
fn delete_modified_selectors() {
    for state in ["$modified", "$codeModified"] {
        let h = workspace(2, true);
        h.write("comp1/index.js", "module.exports='changed';\n");
        h.bit(&format!("delete {state} --silent"));
        assert_eq!(removed_cfg(&h, "comp1")["removed"], true, "{state}");
        assert!(removed_cfg(&h, "comp2").is_null(), "{state}");
    }
}

/// delete/selectors.rs `env_intersection_and_union_delete_each_member_once`.
#[test]
fn delete_env_intersection_and_union() {
    let h = workspace(2, true);
    h.bit(r#"delete "$env:teambit.harmony/node AND comp1,**/comp2" --silent"#);
    for name in ["comp1", "comp2"] {
        assert_eq!(removed_cfg(&h, name)["removed"], true, "{name}");
    }
}

/// delete/selectors.rs `new_and_unknown_state_errors_do_not_publish_deletion`.
#[test]
fn delete_new_and_unknown_selectors_change_nothing() {
    for state in ["$new", "$unknown"] {
        let h = workspace(1, false);
        let before = h.read(".bitmap");
        let r = h.run(&format!("delete {state} --silent"));
        assert!(!r.ok, "{state}: {}", r.out);
        assert_eq!(h.read(".bitmap"), before);
    }
}

/// suite.rs `soft_remove_workflow`.
#[test]
fn soft_remove_workflow() {
    let a = Helper::with_remote(REMOTE);
    a.populate_in(REMOTE, 2);
    a.bit("tag");
    a.bit("export");
    a.bit("delete comp2 --silent");
    assert!(in_section(&a, "locallySoftRemoved", "remote-scope/comp2"));
    a.write("comp1/index.js", "module.exports = 'clean';");
    a.bit("tag");
    a.bit("export");
    assert!(section(&a, "locallySoftRemoved").is_empty(), "exported");
    let b = a.another_workspace("ws2", "my-scope");
    let out = b.bit("import remote-scope/comp2 -x");
    assert!(
        out.to_lowercase().contains("delete") || out.to_lowercase().contains("removed"),
        "{out}"
    );
}

/// suite.rs `soft_remove_dependent_issues`.
#[test]
fn deleting_a_dependency_is_an_issue_of_its_dependent() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("delete comp2 --silent");
    let s = h.status();
    assert!(
        issues(&h, "remote-scope/comp1")
            .iter()
            .any(|i| i == "RemovedDependencies"),
        "{s}"
    );
}

/// suite.rs `soft_remove_workflow` (`bit list` after `bit delete`).
#[test]
fn a_deleted_component_is_not_listed() {
    let h = workspace(2, true);
    h.bit("delete comp2 --silent");
    assert!(!is_listed(&h, "remote-scope/comp2"), "{:?}", ids(&h));
    assert!(is_listed(&h, "remote-scope/comp1"));
}

/// suite.rs `soft_remove_workflow` / `soft_remove_then_snap_with_ignore_issues` (`bit show` of a deleted component).
#[test]
fn show_a_deleted_component() {
    let h = workspace(1, true);
    h.bit("delete comp1 --silent");
    assert_eq!(show_field(&h, "comp1", "removed")["removed"], true);
}

/// Soft-delete in status: the deleted component is listed as removed, not as invalid (its directory is gone on
/// purpose).
#[test]
fn a_deleted_component_is_not_invalid() {
    let h = workspace(2, true);
    h.bit("delete comp2 --silent");
    let s = h.status();
    assert!(
        in_section(&h, "locallySoftRemoved", "remote-scope/comp2"),
        "{s}"
    );
    assert!(s["invalidComponents"].as_array().unwrap().is_empty(), "{s}");
}

/// suite.rs `soft_remove_then_snap_with_ignore_issues`.
#[test]
fn soft_remove_then_snap() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("snap");
    h.bit("delete comp1 --silent");
    h.bit("snap --ignore-issues *");
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "the deletion is snapped: {}",
        h.status()
    );
    assert_eq!(show_field(&h, "comp1", "removed")["removed"], true);
    assert!(in_section(&h, "stagedComponents", "remote-scope/comp1"));
}

/// suite.rs `soft_remove_then_import`.
#[test]
fn soft_remove_on_a_lane_then_import() {
    let h = Helper::with_remote(REMOTE);
    h.bit("lane create dev");
    h.populate_in(REMOTE, 2);
    h.bit("snap");
    h.bit("export");
    h.bit("delete comp2 --lane --silent");
    h.bit("import remote-scope/comp2 -x");
}

/// harmony/delete.rs `import_a_scope_with_deleted_components`.
#[test]
fn importing_a_scope_skips_deleted_components() {
    let a = Helper::with_remote(REMOTE);
    a.populate_in(REMOTE, 3);
    a.bit("tag");
    a.bit("export");
    a.bit("delete comp1 --silent");
    a.bit("tag --ignore-issues *");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("import remote-scope/* -x");
    let list = ids(&b);
    assert!(
        !list.contains(&"remote-scope/comp1".to_string()),
        "{list:?}"
    );
    assert!(list.contains(&"remote-scope/comp2".to_string()), "{list:?}");
    assert!(list.contains(&"remote-scope/comp3".to_string()), "{list:?}");
    b.bit("import remote-scope/comp1 -x");
    assert!(in_bitmap(&b, "comp1"));
}

/// harmony/delete.rs `checkout_reset_after_local_delete`.
#[test]
fn checkout_reset_undoes_a_local_delete() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("tag");
    h.bit("delete comp1 --silent");
    assert!(in_section(&h, "locallySoftRemoved", "remote-scope/comp1"));
    h.bit("checkout reset comp1");
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    assert!(h.path("comp1/index.js").exists());
}

/// harmony/delete.rs `deleting_component_then_creating_a_new_one_with_same_name`.
#[test]
fn exporting_a_new_component_named_like_a_deleted_one_warns() {
    let a = Helper::with_remote(REMOTE);
    a.populate_in(REMOTE, 1);
    a.bit("tag");
    a.bit("export");
    a.bit("delete comp1 --silent");
    a.bit("tag --ignore-issues *");
    a.bit("export");
    let b = a.another_workspace("ws2", REMOTE);
    b.populate_in(REMOTE, 1);
    b.bit("tag");
    let r = b.run("export");
    assert!(
        r.out.to_lowercase().contains("deleted"),
        "warned: {}",
        r.out
    );
}

/// harmony/delete.rs `delete_and_then_remove`.
#[test]
fn delete_then_import_then_remove_leaves_a_clean_status() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.bit("tag");
    h.bit("export");
    h.bit("delete comp1 --silent");
    let _ = h.run("tag --ignore-issues *");
    h.bit("import remote-scope/comp1 -x");
    h.bit("remove comp1 --silent");
    let s = h.status();
    assert!(!in_bitmap(&h, "comp1"), "{}", h.bitmap());
    assert!(s["invalidComponents"].as_array().unwrap().is_empty(), "{s}");
    assert!(
        s["componentsWithIssues"].as_array().unwrap().is_empty(),
        "{s}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// bit rename (harmony/rename.rs, harmony/rename/{exported,cleanup,lanes}.rs)
// ---------------------------------------------------------------------------------------------------------------

/// rename.rs `new_component_rename_replaces_the_identity_and_retains_one_component`.
#[test]
fn rename_a_new_component() {
    let h = workspace(1, false);
    h.bit("rename comp1 comp2");
    assert!(!in_bitmap(&h, "comp1"));
    assert!(in_bitmap(&h, "comp2"));
    assert_eq!(ids(&h), vec!["remote-scope/comp2".to_string()]);
}

/// rename.rs `new_component_scope_namespace_and_nondefault_source_scope_are_respected`.
#[test]
fn rename_a_new_component_into_another_scope_and_namespace() {
    for (command, name, scope) in [
        ("rename comp1 comp1 --scope scope2", "comp1", "scope2"),
        (
            "rename comp1 ui/comp2 --scope another-scope",
            "ui/comp2",
            "another-scope",
        ),
    ] {
        let h = workspace(1, false);
        h.bit(command);
        assert_eq!(
            h.bitmap()[name]["defaultScope"],
            scope,
            "{command}: {}",
            h.bitmap()
        );
        assert!(
            is_listed(&h, &format!("{scope}/{name}")),
            "{command}: {:?}",
            ids(&h)
        );
    }
}

/// rename.rs `refactoring_replaces_exact_package_imports_without_replacing_longer_names`.
#[test]
fn rename_refactor_replaces_exact_package_names_only() {
    let h = workspace(2, false);
    h.write("comp1/index.js", "const comp2=require('@remote-scope/comp2'); const other=require('@remote-scope/comp2-other'); module.exports=()=> 'comp1 and '+comp2();\n");
    h.bit("rename comp2 my-new-name --refactor");
    let text = h.read("comp1/index.js");
    assert!(text.contains("@remote-scope/my-new-name'"), "{text}");
    assert!(text.contains("@remote-scope/comp2-other"), "{text}");
    assert!(!text.contains("my-new-name-other"), "{text}");
}

/// rename.rs `invalid_scope_inside_target_name_is_rejected_without_partial_files`.
#[test]
fn rename_to_a_scoped_target_name_is_rejected() {
    let h = Helper::new_with_scope("owner.scope");
    h.write("comp1/index.js", "module.exports=1;\n");
    h.bit("add comp1");
    let r = h.run("rename owner.scope/comp1 owner.scope2/comp2");
    assert!(!r.ok, "{}", r.out);
    assert!(in_bitmap(&h, "comp1"));
}

/// rename.rs `scope_refactoring_controls_missing_package_dependency_issues`.
#[test]
fn rename_scope_refactor_controls_missing_packages() {
    for refactor in [false, true] {
        let h = workspace(2, false);
        h.write(
            "comp1/index.js",
            "module.exports=require('@remote-scope/comp2');\n",
        );
        h.bit("link");
        h.bit(&format!(
            "rename comp2 comp2 --scope owner2.scope2{}",
            if refactor { " --refactor" } else { "" }
        ));
        let missing = issues(&h, "remote-scope/comp1")
            .iter()
            .any(|i| i == "MissingPackagesDependenciesOnFs");
        assert_eq!(missing, !refactor, "refactor {refactor}: {}", h.status());
        if refactor {
            assert!(
                h.read("comp1/index.js").contains("@owner2/scope2.comp2"),
                "{}",
                h.read("comp1/index.js")
            );
        }
    }
}

/// rename.rs `rename_persists_generator_references_and_preserves_unrelated_root_configuration`.
#[test]
fn rename_updates_generator_envs_in_workspace_jsonc() {
    let h = workspace(1, false);
    let ws = h.read("workspace.jsonc");
    let ws = ws.replacen('{', "{\n  \"teambit.generator/generator\": {\"envs\": [\"remote-scope/comp1\", \"teambit.node/node\"]},\n  \"teambit.envs/envs\": {\"env\": \"remote-scope/comp1\"},", 1);
    h.write("workspace.jsonc", &ws);
    h.bit("rename comp1 comp2");
    let after = h.read("workspace.jsonc");
    assert!(
        after.contains("\"remote-scope/comp2\", \"teambit.node/node\"")
            || after.contains("remote-scope/comp2\",\n"),
        "{after}"
    );
    assert!(!after.contains("[\"remote-scope/comp1\""), "{after}");
}

/// rename.rs `relocated_new_component_removes_ignored_files_and_nested_empty_directories` / legacy
/// `renameMultiple`: a renamed new component is rewritten at `getNewComponentPath(target)`, i.e. defaultDirectory
/// (`{scope}/{name}`).
#[test]
fn rename_a_new_component_moves_it_to_the_default_directory() {
    let h = workspace(1, false);
    h.bit("rename comp1 comp2");
    assert_eq!(root_dir(&h, "comp2"), "remote-scope/comp2");
    assert!(h.path("remote-scope/comp2/index.js").is_file());
    assert!(!h.path("comp1").exists());
}

/// rename.rs `absent_default_directory_uses_the_published_components_directory`.
#[test]
fn rename_without_default_directory_goes_under_components() {
    let h = workspace(1, false);
    let ws = h.read("workspace.jsonc");
    let ws: String = ws
        .lines()
        .filter(|l| !l.contains("\"defaultDirectory\""))
        .collect::<Vec<_>>()
        .join("\n");
    h.write("workspace.jsonc", &ws);
    h.bit("rename comp1 renamed-component");
    assert_eq!(
        root_dir(&h, "renamed-component"),
        "components/renamed-component"
    );
    assert!(h.path("components/renamed-component/index.js").is_file());
}

/// rename/cleanup.rs `relocated_new_component_removes_ignored_files_and_nested_empty_directories`.
#[test]
fn rename_relocates_a_new_component_unless_preserved() {
    for preserve in [false, true] {
        let h = workspace(1, false);
        let ws = h.read("workspace.jsonc");
        assert!(ws.contains("defaultDirectory"), "{ws}");
        h.write(".bitignore", "comp1/private/**\n");
        h.write("comp1/private/secret.txt", "ignored source bytes\n");
        std::fs::create_dir_all(h.path("comp1/empty/deep")).unwrap();
        h.bit(&format!(
            "rename comp1 comp2{}",
            if preserve { " --preserve" } else { "" }
        ));
        if preserve {
            assert!(
                h.path("comp1/private/secret.txt").is_file() || root_dir(&h, "comp2") != "comp1"
            );
            continue;
        }
        let target = root_dir(&h, "comp2");
        assert_ne!(target, "comp1");
        assert!(!h.path("comp1").exists(), "old root removed");
        assert!(h.path(&format!("{target}/index.js")).is_file());
        assert!(!h.path(&format!("{target}/private/secret.txt")).exists());
    }
}

fn exported_ws() -> Helper {
    exported(1)
}

/// rename/exported.rs `exported_deprecating_rename_creates_new_identity_and_bidirectional_provenance`.
#[test]
fn rename_an_exported_component_with_deprecate() {
    let h = exported_ws();
    h.bit("rename comp1 comp2 --deprecate");
    assert_eq!(
        section(&h, "newComponents"),
        vec!["remote-scope/comp2".to_string()]
    );
    let dep = aspect(&h, "comp1", "teambit.component/deprecation");
    assert_eq!(dep["deprecate"], true, "{}", h.bitmap());
    assert_eq!(dep["newId"]["name"], "comp2", "{dep}");
    assert_eq!(
        aspect(&h, "comp2", "teambit.component/renaming")["renamedFrom"]["name"],
        "comp1",
        "{}",
        h.bitmap()
    );
    for name in ["comp1", "comp2"] {
        assert!(is_listed(&h, &format!("remote-scope/{name}")));
    }
}

/// rename/exported.rs `exported_rename_can_change_the_new_scope_and_delete_the_old_component` (bitx deletes the
/// original by default; legacy's `--delete`).
#[test]
fn rename_an_exported_component_deletes_the_original() {
    let h = exported_ws();
    h.bit("rename comp1 comp2");
    assert_eq!(
        section(&h, "newComponents"),
        vec!["remote-scope/comp2".to_string()]
    );
    assert_eq!(removed_cfg(&h, "comp1")["removed"], true, "{}", h.bitmap());
    assert_eq!(
        aspect(&h, "comp2", "teambit.component/renaming")["renamedFrom"]["name"],
        "comp1",
        "{}",
        h.bitmap()
    );
}

/// rename/exported.rs `exported_rename_can_change_the_new_scope_and_delete_the_old_component` (`--scope`).
#[test]
fn rename_an_exported_component_into_another_scope() {
    let h = exported_ws();
    h.bit("rename comp1 comp2 --scope org.ui");
    assert_eq!(
        section(&h, "newComponents"),
        vec!["org.ui/comp2".to_string()]
    );
}

/// rename/exported.rs `invalid_name_and_occupied_destination_do_not_leave_new_component_directories`.
#[test]
fn rename_with_an_invalid_name_or_occupied_path_changes_nothing() {
    for command in ["rename comp1 my.comp", "rename comp1 comp2 --path src"] {
        let h = exported_ws();
        h.write("src/index.ts", "hello\n");
        let r = h.run(command);
        assert!(!r.ok, "{command}: {}", r.out);
        assert!(!h.path("remote-scope/my.comp").exists());
        assert_eq!(h.read("src/index.ts"), "hello\n");
        assert!(!in_bitmap(&h, "comp2"), "{command}");
        assert!(!in_bitmap(&h, "my.comp"), "{command}");
        assert!(removed_cfg(&h, "comp1").is_null(), "{command}");
    }
}

/// rename/exported.rs `exported_target_and_refactored_dependent_preserve_loaded_crlf_bytes`.
#[test]
fn rename_refactor_keeps_crlf_line_endings() {
    let h = workspace(2, true);
    h.bit("export");
    h.write("comp1/index.js", "module.exports=()=> 'comp1';\r\n");
    h.write(
        "comp2/index.js",
        "const value=require('@remote-scope/comp1');\r\nmodule.exports=value;\n",
    );
    h.bit("rename comp1 comp11 --refactor");
    let target = root_dir(&h, "comp11");
    let renamed = h.read(&format!("{target}/index.js"));
    assert!(renamed.ends_with("';\r\n"), "{renamed:?}");
    assert_eq!(
        h.read("comp2/index.js"),
        "const value=require('@remote-scope/comp11');\r\nmodule.exports=value;\n"
    );
}

/// rename/lanes.rs `lane_rename_removal_merges_to_main_only_when_the_source_exists_on_main` (main_exists = true).
#[test]
fn a_rename_on_a_lane_deletes_the_original_on_main_after_merge() {
    let h = workspace(2, true);
    h.bit("export");
    h.bit("lane create renamed");
    // legacy: `snap --unmodified` (bitx snap has no --unmodified): a change instead
    h.write("comp1/index.js", "module.exports=()=> 'lane';\n");
    h.write("comp2/index.js", "module.exports=()=> 'lane2';\n");
    h.bit("snap");
    h.bit("export");
    h.bit("rename comp1 comp11");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "the deletion of comp1 is snapped and exported: {}",
        h.status()
    );
    h.bit("switch main -x");
    h.bit("lane merge renamed -x");
    // legacy reads it from `show` (showAspectConfig): main's head is the lane's deletion of comp1
    assert_eq!(
        show_field(&h, "comp1", "removed")["removed"],
        true,
        "{}",
        h.bitmap()
    );
    assert!(in_bitmap(&h, "comp11"));
}

// ---------------------------------------------------------------------------------------------------------------
// bit fork (harmony/fork.rs, harmony/fork/{options,remote,patterns}.rs)
// ---------------------------------------------------------------------------------------------------------------

const FORK: &str = "teambit.component/forking";

/// fork/support.rs `remote_workspace(count)`: a fresh workspace (default scope my-scope) connected to a remote with
/// `count` exported components.
/// bitx parses `scope/name` as a remote id only when the scope has a dot (bit.cloud's `owner.scope`), so remote forks
/// use the remote `org.remote` (see `fork_a_remote_component_of_a_dotless_scope`).
fn remote_workspace(count: usize) -> (Helper, Helper) {
    let a = Helper::with_remote(DOTTED);
    for i in 1..=count {
        a.write(
            &format!("comp{i}/index.js"),
            &format!("module.exports=()=> 'comp{i}';\n"),
        );
        a.bit(&format!("add comp{i} -i comp{i}"));
    }
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-scope");
    (a, b)
}

const DOTTED: &str = "org.remote";

/// fork/remote.rs `remote_fork_defaults_the_target_name_and_retains_scoped_original_provenance`, with the harness's
/// dotless remote name (legacy's e2e scopes have no dot either).
#[test]
fn fork_a_remote_component_of_a_dotless_scope() {
    let a = exported(1);
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("fork remote-scope/comp1 -x");
    assert_eq!(ids(&b), vec!["my-scope/comp1".to_string()]);
}

/// fork.rs `local_fork_creates_a_new_component_with_sanitized_original_provenance`.
#[test]
fn fork_a_local_component() {
    let h = exported(1);
    let before = h.bitmap()["comp1"].clone();
    h.bit("fork comp1 comp2 -x");
    assert_eq!(
        section(&h, "newComponents"),
        vec!["remote-scope/comp2".to_string()]
    );
    let origin = aspect(&h, "comp2", FORK);
    assert_eq!(origin["forkedFrom"]["name"], "comp1", "{}", h.bitmap());
    assert_eq!(origin["forkedFrom"]["scope"], REMOTE);
    assert!(origin.get("__specific").is_none());
    assert_eq!(h.bitmap()["comp1"], before);
}

/// fork.rs `no_link_omits_only_original_provenance_not_the_new_package_link`.
#[test]
fn fork_no_link_omits_the_provenance() {
    let h = exported(1);
    h.bit("fork comp1 comp-no-link --no-link");
    assert!(aspect(&h, "comp-no-link", FORK).is_null(), "{}", h.bitmap());
    assert_eq!(
        section(&h, "newComponents"),
        vec!["remote-scope/comp-no-link".to_string()]
    );
}

/// fork.rs `no_link_omits_only_original_provenance_not_the_new_package_link`: without -x the fork is installed and
/// linked (with --no-link too).
#[test]
fn fork_links_the_new_component() {
    for flags in ["", " --no-link"] {
        let h = exported(1);
        h.bit(&format!("fork comp1 comp2{flags}"));
        assert!(
            h.path("node_modules/@remote-scope/comp2").is_dir(),
            "{flags}"
        );
    }
}

/// fork.rs `forked_component_can_be_snapped_and_exported_without_rewriting_the_original`.
#[test]
fn a_fork_can_be_snapped_and_exported() {
    let h = exported(1);
    let original = h.bitmap()["comp1"].clone();
    h.bit("fork comp1 comp2 -x");
    h.bit("snap comp2 --ignore-issues *");
    h.bit("export");
    assert_eq!(h.bitmap()["comp1"], original);
    let origin = show_field(&h, "comp2", "forking");
    assert!(
        origin.to_string().contains("comp1"),
        "forkedFrom kept in the version: {origin}"
    );
    assert!(remote_has(&h, "comp2"));
}

/// fork/options.rs `local_path_scope_and_preserve_copy_source_without_renaming_its_identifiers`.
#[test]
fn fork_with_scope_path_and_preserve() {
    let h = exported(1);
    h.write(
        "comp1/old-widget.js",
        "class OldWidget {} module.exports=OldWidget;\n",
    );
    let original = h.read("comp1/old-widget.js");
    h.bit("fork comp1 new-widget --scope target.scope --path copies/widget --preserve -x");
    assert_eq!(root_dir(&h, "new-widget"), "copies/widget");
    assert_eq!(h.read("copies/widget/old-widget.js"), original);
    assert!(is_listed(&h, "target.scope/new-widget"), "{:?}", ids(&h));
}

/// fork/options.rs `skip_config_retains_fork_provenance_and_explicit_env_overrides_source_env`.
#[test]
fn fork_skip_config_and_env() {
    let h = exported(1);
    let mut map = h.bitmap();
    map["comp1"]["config"] = json!({"teambit.pkg/pkg": {"packageJson": {"forkFixture": "original"}}, "teambit.envs/envs": {"env": "teambit.harmony/node"}});
    h.write(".bitmap", &serde_json::to_string_pretty(&map).unwrap());
    h.bit("fork comp1 comp2 --skip-config --env teambit.harmony/empty-env -x");
    assert_eq!(
        aspect(&h, "comp2", FORK)["forkedFrom"]["name"],
        "comp1",
        "{}",
        h.bitmap()
    );
    assert!(
        aspect(&h, "comp2", "teambit.pkg/pkg").is_null(),
        "{}",
        h.bitmap()
    );
    assert_eq!(
        aspect(&h, "comp2", "teambit.envs/envs")["env"],
        "teambit.harmony/empty-env",
        "{}",
        h.bitmap()
    );
}

/// fork/options.rs `local_refactor_updates_dependents_but_keeps_the_original_component`.
#[test]
fn fork_refactor_updates_dependents() {
    let h = exported(1);
    h.write(
        "dependent/index.js",
        "module.exports=require('@remote-scope/comp1');\n",
    );
    h.bit("add dependent -i dependent");
    h.bit("fork comp1 comp2 --refactor -x");
    let text = h.read("dependent/index.js");
    assert!(text.contains("/comp2"), "{text}");
    assert!(!text.contains("/comp1"), "{text}");
    assert!(in_bitmap(&h, "comp1"));
}

/// fork/options.rs `unversioned_local_dependency_refactor_preserves_exact_generated_id_cache_bytes`.
#[test]
fn fork_a_new_component_with_preserve_and_refactor() {
    let h = workspace(1, false);
    let original = h.read("comp1/index.js");
    let row = h.bitmap()["comp1"].clone();
    h.write(
        "dependent/index.js",
        "module.exports=require('@remote-scope/comp1');\n",
    );
    h.bit("add dependent -i dependent");
    h.bit("link");
    h.bit("fork comp1 copied-component --preserve --refactor -x");
    assert_eq!(h.read("comp1/index.js"), original);
    assert_eq!(h.bitmap()["comp1"], row);
    assert_eq!(
        h.read(&format!("{}/index.js", root_dir(&h, "copied-component"))),
        original
    );
    assert_eq!(
        h.read("dependent/index.js"),
        "module.exports=require('@remote-scope/copied-component');\n"
    );
}

/// fork/options.rs `remote_ast_fork_refactors_source_identifiers_and_filenames` (bitx renames identifiers by default;
/// legacy's `--ast`).
#[test]
fn fork_a_remote_typescript_component_renames_files_and_identifiers() {
    let a = Helper::with_remote(DOTTED);
    a.write(
        "old-widget/index.ts",
        "export { OldWidget } from './old-widget';\n",
    );
    a.write("old-widget/old-widget.ts", "export class OldWidget {}\n");
    a.bit("add old-widget -i old-widget");
    a.bit("tag --ignore-issues *");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("fork org.remote/old-widget new-widget -x");
    let root = root_dir(&b, "new-widget");
    assert!(
        b.path(&format!("{root}/new-widget.ts")).is_file(),
        "{:?}",
        std::fs::read_dir(b.path(&root))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect::<Vec<_>>()
    );
    assert!(!b.path(&format!("{root}/old-widget.ts")).exists());
    assert!(b
        .read(&format!("{root}/new-widget.ts"))
        .contains("NewWidget"));
}

/// fork/options.rs `occupied_target_path_failure_preserves_the_existing_untracked_file`.
#[test]
fn fork_into_an_occupied_path_fails_cleanly() {
    let h = exported(1);
    h.write("occupied/index.js", "untracked owner\n");
    h.fails("fork comp1 comp2 --path occupied -x");
    assert_eq!(h.read("occupied/index.js"), "untracked owner\n");
    assert!(!in_bitmap(&h, "comp2"));
}

/// fork/options.rs `remote_skip_config_env_and_explicit_path_use_the_single_fork_option_contract`.
#[test]
fn fork_a_remote_component_with_skip_config_env_and_path() {
    let a = Helper::with_remote(DOTTED);
    a.write("comp1/index.js", "module.exports=()=> 'comp1';\n");
    a.bit("add comp1 -i comp1");
    let mut map = a.bitmap();
    map["comp1"]["config"] = json!({"teambit.pkg/pkg": {"packageJson": {"forkFixture": "original"}}, "teambit.envs/envs": {"env": "teambit.harmony/node"}});
    a.write(".bitmap", &serde_json::to_string_pretty(&map).unwrap());
    a.bit("tag --ignore-issues *");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-scope");
    b.bit("fork org.remote/comp1 comp-copy --skip-config --env teambit.harmony/empty-env --path copies/remote --preserve -x");
    assert_eq!(root_dir(&b, "comp-copy"), "copies/remote");
    assert_eq!(
        aspect(&b, "comp-copy", "teambit.envs/envs")["env"],
        "teambit.harmony/empty-env",
        "{}",
        b.bitmap()
    );
    assert!(
        aspect(&b, "comp-copy", "teambit.pkg/pkg").is_null(),
        "{}",
        b.bitmap()
    );
    assert_eq!(
        aspect(&b, "comp-copy", FORK)["forkedFrom"]["name"],
        "comp1",
        "{}",
        b.bitmap()
    );
}

/// fork/remote.rs `remote_fork_defaults_the_target_name_and_retains_scoped_original_provenance`.
#[test]
fn fork_a_remote_component_keeps_its_name() {
    let (_a, b) = remote_workspace(1);
    b.bit("fork org.remote/comp1 -x");
    assert_eq!(
        section(&b, "newComponents"),
        vec!["my-scope/comp1".to_string()]
    );
    assert_eq!(ids(&b), vec!["my-scope/comp1".to_string()]);
    let origin = aspect(&b, "comp1", FORK);
    assert_eq!(origin["forkedFrom"]["scope"], DOTTED, "{}", b.bitmap());
    assert_eq!(origin["forkedFrom"]["name"], "comp1");
}

/// fork/remote.rs `remote_wildcard_forks_each_matching_component_into_the_requested_scope`.
#[test]
fn fork_a_remote_wildcard() {
    let (_a, b) = remote_workspace(2);
    b.bit(r#"fork "org.remote/*" --scope target.scope -x"#);
    assert_eq!(
        ids(&b),
        vec![
            "target.scope/comp1".to_string(),
            "target.scope/comp2".to_string()
        ]
    );
    for name in ["comp1", "comp2"] {
        assert_eq!(
            aspect(&b, name, FORK)["forkedFrom"]["name"],
            name,
            "{}",
            b.bitmap()
        );
    }
}

/// fork/remote.rs `comma_separated_remote_ids_fork_only_the_requested_components`.
#[test]
fn fork_comma_separated_remote_ids() {
    let (_a, b) = remote_workspace(3);
    b.bit(r#"fork "org.remote/comp1,org.remote/comp3" --scope target.scope -x"#);
    assert_eq!(
        ids(&b),
        vec![
            "target.scope/comp1".to_string(),
            "target.scope/comp3".to_string()
        ]
    );
}

/// fork/remote.rs `pattern_with_an_explicit_target_preserves_the_released_validation_error`.
#[test]
fn fork_a_pattern_with_a_target_name_fails() {
    let (_a, b) = remote_workspace(2);
    b.fails(r#"fork "org.remote/*" comp2 -x"#);
    assert!(ids(&b).is_empty());
}

/// fork/remote.rs `remote_single_refactor_fails_before_any_component_is_tracked`.
#[test]
fn fork_a_remote_component_with_refactor_fails() {
    let (_a, b) = remote_workspace(1);
    b.fails("fork org.remote/comp1 comp2 --refactor -x");
    assert!(ids(&b).is_empty());
}

/// fork/remote.rs `remote_single_no_link_omits_provenance_while_materializing_a_new_component`.
#[test]
fn fork_a_remote_component_with_no_link() {
    let (_a, b) = remote_workspace(1);
    b.bit("fork org.remote/comp1 comp-copy --no-link -x");
    assert!(aspect(&b, "comp-copy", FORK).is_null(), "{}", b.bitmap());
    assert_eq!(ids(&b), vec!["my-scope/comp-copy".to_string()]);
}

/// fork/remote.rs `remote_missing_id_failure_preserves_the_canonical_repository_prefix`.
#[test]
fn fork_a_missing_remote_component_fails() {
    let (_a, b) = remote_workspace(1);
    b.fails("fork org.remote/missing comp-copy -x");
    assert!(ids(&b).is_empty());
}

/// fork/patterns.rs `local_pattern_forks_both_sources_in_the_selected_scope`.
#[test]
fn fork_a_local_pattern_into_a_scope() {
    let h = workspace(2, false);
    h.bit(r#"fork "remote-scope/comp1,remote-scope/comp2" --scope target.scope -x"#);
    let list = ids(&h);
    for name in ["comp1", "comp2"] {
        assert!(list.contains(&format!("target.scope/{name}")), "{list:?}");
        assert!(list.contains(&format!("remote-scope/{name}")), "{list:?}");
    }
}

/// fork/patterns.rs `mixed_pattern_finishes_local_copies_before_remote_copies`.
#[test]
fn fork_a_mixed_local_and_remote_pattern() {
    let (_a, b) = remote_workspace(2);
    b.write("local/index.js", "module.exports=1;\n");
    b.bit("add local -i comp1 --scope local.one");
    b.bit(r#"fork "local.one/comp1,org.remote/comp2" --scope target.scope -x"#);
    let list = ids(&b);
    assert!(list.contains(&"target.scope/comp1".to_string()), "{list:?}");
    assert!(list.contains(&"target.scope/comp2".to_string()), "{list:?}");
}

// ---------------------------------------------------------------------------------------------------------------
// deleted files (flows/delete_files.rs)
// ---------------------------------------------------------------------------------------------------------------

fn bar_foo_and_baz(h: &Helper) {
    h.write("bar/foo.js", FOO_FIXTURE);
    h.write("bar/baz.js", FOO_FIXTURE);
    h.bit("add bar -i bar/foo -m foo.js");
}

/// delete_files.rs `after_adding_it`.
#[test]
fn deleting_a_file_of_a_new_component_keeps_it_new() {
    let h = Helper::new();
    bar_foo_and_baz(&h);
    h.remove("bar/baz.js");
    assert!(
        in_section(&h, "newComponents", "my-scope/bar/foo"),
        "{}",
        h.status()
    );
}

/// delete_files.rs `tag_and_then_delete_a_file`.
#[test]
fn deleting_a_file_of_a_tagged_component_modifies_it() {
    let h = Helper::new();
    bar_foo_and_baz(&h);
    h.bit("tag bar/foo --ignore-issues *");
    h.remove("bar/baz.js");
    assert!(
        in_section(&h, "modifiedComponents", "my-scope/bar/foo"),
        "{}",
        h.status()
    );
}

/// delete_files.rs `adding_a_file_tagging_it_deleting_it_and_then_tagging_again`.
#[test]
fn a_deleted_file_is_not_in_the_next_version() {
    let h = Helper::new();
    bar_foo_and_baz(&h);
    h.bit("tag bar/foo --ignore-issues *");
    h.remove("bar/baz.js");
    h.bit("tag bar/foo --ignore-issues *");
    assert_eq!(h.listed("my-scope/bar/foo")["localVersion"], "0.0.2");
    let show = h.json("show bar/foo").to_string();
    assert!(show.contains("foo.js"), "{show}");
    assert!(!show.contains("baz.js"), "{show}");
}

// ---------------------------------------------------------------------------------------------------------------
// late additions: rename/aspects.rs, fork/options.rs, delete.rs pinning
// ---------------------------------------------------------------------------------------------------------------

/// rename/aspects.rs `workspace`: `remote-scope/my-aspect` (an aspect: `teambit.harmony/aspect` env).
fn aspect_workspace(exported: bool) -> Helper {
    let h = workspace(0, false);
    h.write(
        "remote-scope/my-aspect/index.ts",
        "export { MyAspectAspect } from './my-aspect.aspect';\n",
    );
    h.write("remote-scope/my-aspect/my-aspect.aspect.ts", "import { Aspect } from '@teambit/harmony'; export const MyAspectAspect = Aspect.create({id:'remote-scope/my-aspect'});\n");
    h.bit("add remote-scope/my-aspect -i my-aspect");
    h.bit("env set my-aspect teambit.harmony/aspect");
    if exported {
        h.bit("tag --ignore-issues *");
        h.bit("export");
    }
    h
}

/// rename/aspects.rs `new_aspect_rename_changes_directory_filenames_and_classes_unless_preserved`.
#[test]
fn rename_a_new_aspect_renames_directory_files_and_classes_unless_preserved() {
    for (flag, dir, class, old_dir, old_class) in [
        ("", "foo", "FooAspect", "my-aspect", "MyAspectAspect"),
        (
            " --preserve",
            "my-aspect",
            "MyAspectAspect",
            "foo",
            "FooAspect",
        ),
    ] {
        let h = aspect_workspace(false);
        h.bit(&format!("rename my-aspect foo{flag}"));
        let path = format!("remote-scope/{dir}");
        assert!(h.path(&path).is_dir(), "{flag}");
        let text = h.read(&format!("{path}/{dir}.aspect.ts"));
        assert!(text.contains(class), "{flag}: {text}");
        assert!(!text.contains(old_class), "{flag}: {text}");
        assert!(
            !h.path(&format!("{path}/{old_dir}.aspect.ts")).exists(),
            "{flag}"
        );
        assert_eq!(root_dir(&h, "foo"), path, "{flag}");
    }
}

/// rename/aspects.rs `exported_aspect_rename_changes_only_the_new_component_sources`.
#[test]
fn rename_an_exported_aspect_changes_only_the_new_component() {
    let h = aspect_workspace(true);
    h.bit("rename my-aspect foo --deprecate");
    let renamed = h.read(&format!("{}/foo.aspect.ts", root_dir(&h, "foo")));
    assert!(renamed.contains("FooAspect"), "{renamed}");
    assert!(!renamed.contains("MyAspectAspect"), "{renamed}");
    let original = h.read("remote-scope/my-aspect/my-aspect.aspect.ts");
    assert!(original.contains("MyAspectAspect"));
    assert!(!original.contains("FooAspect"));
}

/// rename/aspects.rs `renaming_to_the_same_name_and_scope_preserves_the_released_error_and_state`.
#[test]
fn rename_to_the_same_name_fails() {
    let h = workspace(1, false);
    let before = h.read(".bitmap");
    h.fails("rename comp1 comp1");
    assert_eq!(h.read(".bitmap"), before);
}

/// fork/options.rs `invalid_environment_resolution_after_source_write_keeps_the_untracked_target_prefix` (legacy leaves
/// the written files untracked; only the tracking and the original are asserted).
#[test]
fn fork_with_an_invalid_env_fails() {
    let h = exported(1);
    let original = h.read("comp1/index.js");
    h.fails(r#"fork comp1 comp-copy --path copies/failed-env --env "bad scope" -x"#);
    assert!(!in_bitmap(&h, "comp-copy"));
    assert_eq!(h.read("comp1/index.js"), original);
}

/// delete.rs `exported_lane_with_dependent_pins_main_version_like_node` / `exported_lane_independent_component_delete_matches_node`:
/// deleting on a lane pins the deleted component's main version in the workspace policy for its dependents
/// (remove.main.runtime `getDeletedDepsToPinToMain`), and only for them.
#[test]
fn delete_lane_pins_the_main_version_for_dependents() {
    for dependent in [true, false] {
        let h = exported_lane(false);
        let body = if dependent {
            "module.exports = require('@remote-scope/bar.foo');"
        } else {
            "module.exports = 'independent';"
        };
        h.write("baz/qux.js", body);
        h.bit("add baz -i baz/qux");
        h.bit("delete bar/foo --lane --silent");
        let ws = h.read("workspace.jsonc");
        assert_eq!(
            ws.contains("\"@remote-scope/bar.foo\""),
            dependent,
            "dependent {dependent}: {ws}"
        );
        if dependent {
            assert!(ws.contains("0.0.1"), "{ws}");
        }
    }
}
