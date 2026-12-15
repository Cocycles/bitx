//! `bit deprecate` / `bit undeprecate` (e2e/harmony/deprecate.e2e.ts, legacy Bit 2.2.164). Assertions are on state:
//! `show --json` (the `configuration` entry of teambit.component/deprecation and the `deprecated` section),
//! `status --json`, `list --json`, `.bitmap` and exit codes, not on output wording.
//!
//! Skipped legacy cases:
//! - "testing some config-merge › should not delete the deprecation data from the config": `it.skip` in legacy.
//! - "deprecating all components with a wildcard pattern › should indicate that multiple components were deprecated",
//!   "undeprecating multiple components … › should indicate that multiple components were undeprecated",
//!   "undeprecating components that are not deprecated … › should indicate that no changes were made",
//!   "undeprecating a range-deprecation … › should undeprecate the range-deprecated component": output wording only
//!   (the state each one implies is asserted by the sibling cases).
//! - "importing a deprecated component › should indicate that the component is deprecated" and "importing the
//!   component › import … should (not) show the deprecated message": the import message is wording; translated to the
//!   deprecation state of the imported component (`list --json` / `show --json`).

use crate::common;

use common::*;

const R: &str = "remote-scope";
const DEPRECATION: &str = "teambit.component/deprecation";

/// `setWorkspaceWithRemoteScope` + `populateComponents(count)` + `tagAllWithoutBuild`.
fn tagged(count: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, count);
    h.bit("tag");
    h
}

/// `populateComponents(count, undefined, extra)` over existing components: new content for each `compN/index.js`.
fn repopulate(h: &Helper, count: usize, extra: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{extra}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{extra} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
}

/// `showAspectConfig(id, deprecation)`: the deprecation entry of the `configuration` section (Null when absent).
fn deprecation_config(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "configuration")
        .and_then(|s| {
            s["json"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| e["id"] == DEPRECATION)
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// `showComponentParsedHarmonyByTitle(id, 'deprecated')`.
fn deprecated_section(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "deprecated")
        .map(|s| s["json"].clone())
        .unwrap_or_else(|| panic!("show {id}: no deprecated section: {show}"))
}

/// Ids (without versions) of a `status --json` section.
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

/// `getAllIssuesFromStatus`: every issue type of `componentsWithIssues`.
fn all_issues(h: &Helper) -> Vec<String> {
    let s = h.status();
    s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

fn bitmap_names(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = h
        .bitmap()
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('$'))
        .cloned()
        .collect();
    v.sort();
    v
}

// ---------------------------------------------------------------------------------------------------------------
// deprecate tagged component

fn tagged_then_deprecated() -> Helper {
    let h = tagged(3);
    h.bit("deprecate comp2");
    h
}

/// deprecate tagged component › bit show should show the component as deprecated; bit status should show the
/// component as modified.
#[test]
fn deprecate_tagged_component_shows_deprecated_and_modified() {
    let h = tagged_then_deprecated();
    assert_eq!(deprecation_config(&h, "comp2")["config"]["deprecate"], true);
    assert_eq!(
        section(&h, "modifiedComponents"),
        vec![format!("{R}/comp2")]
    );
}

/// deprecate tagged component › tagging the component › the component should not be modified; bit show should show
/// the component as deprecated; .bitmap should not containing the config; bit list should show the component as
/// deprecated.
#[test]
fn deprecate_tagged_component_then_tag() {
    let h = tagged_then_deprecated();
    h.bit("tag");
    assert!(
        section(&h, "modifiedComponents").is_empty(),
        "{}",
        h.status()
    );
    assert_eq!(deprecation_config(&h, "comp2")["config"]["deprecate"], true);
    assert!(
        h.bitmap()["comp2"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
    assert_eq!(h.listed(&format!("{R}/comp2"))["deprecated"], true);
}

fn deprecated_tagged_exported() -> Helper {
    let h = tagged_then_deprecated();
    h.bit("tag");
    h.bit("export");
    h
}

/// deprecate tagged component › tagging › exporting the component › should delete the config from the .bitmap file.
#[test]
fn deprecate_tagged_component_then_export() {
    let h = deprecated_tagged_exported();
    assert!(
        h.bitmap()["comp2"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

/// … exporting › importing a deprecated component › should indicate that the component is deprecated (as state: the
/// imported component lists as deprecated).
#[test]
fn importing_a_deprecated_component() {
    let a = deprecated_tagged_exported();
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2"));
    assert_eq!(b.listed(&format!("{R}/comp2"))["deprecated"], true);
    assert_eq!(deprecation_config(&b, "comp2")["config"]["deprecate"], true);
}

/// … exporting › bit list of a remote deprecated component › should indicate that the component is deprecated.
#[test]
fn list_of_a_remote_deprecated_component() {
    let a = deprecated_tagged_exported();
    let b = a.another_workspace("ws2", R);
    let list = b.json(&format!("list {R}"));
    let comp2 = list
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == format!("{R}/comp2"))
        .cloned();
    assert_eq!(
        comp2.unwrap_or_else(|| panic!("comp2 not listed: {list}"))["deprecated"],
        true
    );
}

/// … exporting › importing all scope › should not include deprecated by default; importing all scope with
/// --include-deprecated flag › should include deprecated.
#[test]
fn importing_all_scope_with_and_without_deprecated() {
    let a = deprecated_tagged_exported();
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/* -x"));
    assert_eq!(bitmap_names(&b), vec!["comp1", "comp3"]);
    let c = a.another_workspace("ws3", R);
    c.bit(&format!("import {R}/* -x --include-deprecated"));
    assert_eq!(bitmap_names(&c), vec!["comp1", "comp2", "comp3"]);
}

// ---------------------------------------------------------------------------------------------------------------
// deprecate and undeprecate multiple components by pattern

/// deprecate and undeprecate multiple components by pattern › deprecating all components with a wildcard pattern ›
/// should mark all matched components as deprecated; undeprecating … › should remove the deprecation status from all.
#[test]
fn deprecate_and_undeprecate_by_pattern() {
    let h = tagged(3);
    h.bit("deprecate \"**\"");
    for id in ["comp1", "comp2", "comp3"] {
        assert_eq!(
            deprecation_config(&h, id)["config"]["deprecate"],
            true,
            "{id}"
        );
    }
    h.bit("undeprecate \"**\"");
    for id in ["comp1", "comp2", "comp3"] {
        assert_eq!(
            deprecation_config(&h, id)["config"]["deprecate"],
            false,
            "{id}"
        );
    }
}

/// deprecate and undeprecate multiple components by pattern › using --new-id when the pattern matches more than one
/// component › should throw an error.
#[test]
fn new_id_with_a_multi_match_pattern_fails() {
    let h = tagged(3);
    h.fails("deprecate \"**\" --new-id comp1");
    for id in ["comp1", "comp2", "comp3"] {
        assert_ne!(
            deprecation_config(&h, id)["config"]["deprecate"],
            true,
            "{id}"
        );
    }
}

/// undeprecating components that are not deprecated by pattern › should not write a deprecation config nor mark the
/// components as modified.
#[test]
fn undeprecating_not_deprecated_components_changes_nothing() {
    let h = tagged(3);
    h.bit("undeprecate \"**\"");
    assert!(
        section(&h, "modifiedComponents").is_empty(),
        "{}",
        h.status()
    );
    for id in ["comp1", "comp2", "comp3"] {
        assert!(h.bitmap()[id].get("config").is_none(), "{}", h.bitmap());
    }
}

/// undeprecating a range-deprecation by pattern › should clear the range from the deprecation config.
#[test]
fn undeprecating_a_range_deprecation_by_pattern() {
    let h = tagged(1);
    h.bit("deprecate comp1 --range \"<1.0.0\"");
    h.bit("undeprecate \"**\"");
    let cfg = deprecation_config(&h, "comp1");
    assert_eq!(cfg["config"]["deprecate"], false, "{cfg}");
    assert!(cfg["config"].get("range").is_none(), "{cfg}");
}

/// reverting the deprecation by "bit checkout reset" › should remove the deprecation config.
#[test]
fn checkout_reset_reverts_the_deprecation() {
    let h = tagged(1);
    h.bit("deprecate comp1");
    assert_eq!(deprecation_config(&h, "comp1")["config"]["deprecate"], true);
    h.bit("checkout reset comp1");
    let cfg = deprecation_config(&h, "comp1");
    assert!(cfg.is_null(), "{cfg}");
}

// ---------------------------------------------------------------------------------------------------------------
// deprecate previous versions

fn previous_version_deprecated() -> Helper {
    let h = tagged(2);
    repopulate(&h, 2, "version2");
    h.bit("deprecate comp2 --range 0.0.1");
    h.bit("tag");
    h.bit("export");
    h
}

/// deprecate previous versions › should not show the current version as deprecated; should show the previous version
/// as deprecated; bit list should not show the component as deprecated.
#[test]
fn deprecate_previous_versions() {
    let h = previous_version_deprecated();
    let cur = deprecated_section(&h, "comp2");
    assert_eq!(cur["isDeprecate"], false, "{cur}");
    assert_eq!(cur["range"], "0.0.1", "{cur}");
    let prev = deprecated_section(&h, "comp2@0.0.1");
    assert_eq!(prev["isDeprecate"], true, "{prev}");
    assert_eq!(prev["range"], "0.0.1", "{prev}");
    assert_eq!(h.listed(&format!("{R}/comp2"))["deprecated"], false);
}

/// deprecate previous versions › un-deprecating the component should remove the range data.
#[test]
fn undeprecating_removes_the_range() {
    let h = previous_version_deprecated();
    h.bit("undeprecate comp2");
    let prev = deprecated_section(&h, "comp2@0.0.1");
    assert_eq!(prev["isDeprecate"], false, "{prev}");
    assert!(prev.get("range").is_none(), "{prev}");
}

/// deprecate previous versions › importing the component › import the latest version should not show the deprecated
/// message; import the previous version should show the deprecated message (as the imported version's state).
#[test]
fn importing_latest_and_previous_version() {
    let a = previous_version_deprecated();
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(deprecated_section(&b, "comp2")["isDeprecate"], false);
    b.bit(&format!("import {R}/comp2@0.0.1 -x --override"));
    assert_eq!(b.bitmap()["comp2"]["version"], "0.0.1", "{}", b.bitmap());
    assert_eq!(deprecated_section(&b, "comp2")["isDeprecate"], true);
}

// ---------------------------------------------------------------------------------------------------------------
// deprecate previous versions with --range before snapping (staged)

/// deprecate previous versions with --range before snapping (staged) › bit log should show the in-range version as
/// deprecated even before snapping; un-deprecating before snapping › bit log should no longer show it as deprecated.
#[test]
fn staged_range_deprecation_in_log() {
    let h = tagged(1);
    repopulate(&h, 1, "version2");
    h.bit("tag");
    h.bit("deprecate comp1 --range 0.0.1");
    let entry = |h: &Helper, tag: &str| -> Value {
        let log = h.json("log comp1");
        log.as_array()
            .into_iter()
            .flatten()
            .find(|l| l["tag"] == tag)
            .cloned()
            .unwrap_or_else(|| panic!("{tag}: {log}"))
    };
    assert_eq!(entry(&h, "0.0.1")["deprecated"], true);
    assert_eq!(entry(&h, "0.0.2")["deprecated"], false);
    h.bit("undeprecate comp1");
    assert_eq!(entry(&h, "0.0.1")["deprecated"], false);
}

/// deprecate with an invalid --range › should throw a clear error instead of persisting an invalid range.
#[test]
fn an_invalid_range_fails() {
    let h = tagged(1);
    let out = h.fails("deprecate comp1 --range \"not-a-range\"");
    assert!(out.to_lowercase().contains("invalid"), "{out}");
    assert!(
        h.bitmap()["comp1"].get("config").is_none(),
        "{}",
        h.bitmap()
    );
}

/// deprecating with --range when it overlaps the current version › should show the component as deprecated; when the
/// range is outside the current version it should not show as deprecated.
#[test]
fn a_range_overlapping_the_current_version() {
    let h = tagged(1);
    h.bit("deprecate comp1 --range \"<1.0.0\"");
    h.bit("tag");
    let d = deprecated_section(&h, "comp1");
    assert_eq!(d["isDeprecate"], true, "{d}");
    assert_eq!(d["range"], "<1.0.0", "{d}");
    h.bit("tag --ver 2.0.0 --unmodified");
    let d = deprecated_section(&h, "comp1");
    assert_eq!(d["isDeprecate"], false, "{d}");
}

// ---------------------------------------------------------------------------------------------------------------
// using deprecated components

fn using_deprecated() -> Helper {
    let h = tagged(2);
    h.bit("deprecate comp2");
    h.bit("tag");
    h.bit("export");
    h
}

const ISSUE: &str = "DeprecatedDependencies";

/// using deprecated components › bit status should show the DeprecatedDependencies component-issue.
#[test]
fn using_a_deprecated_component_is_an_issue() {
    let h = using_deprecated();
    assert!(all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
}

/// using deprecated components › deprecating the dependent component as well (before tag) › bit status should not
/// show the DeprecatedDependencies component-issue.
#[test]
fn deprecating_the_dependent_before_tag_clears_the_issue() {
    let h = using_deprecated();
    h.bit("deprecate comp1");
    assert!(!all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
    h.bit("undeprecate comp1");
    assert!(all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
}

/// using deprecated components › deprecating the dependent component as well (after tag and export) › bit status
/// should not show the DeprecatedDependencies component-issue.
#[test]
fn deprecating_the_dependent_after_tag_and_export_clears_the_issue() {
    let h = using_deprecated();
    h.bit("deprecate comp1");
    h.bit("tag");
    h.bit("export");
    assert!(!all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
    h.bit("undeprecate comp1");
    h.bit("tag");
    h.bit("export");
    assert!(all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
}

/// using deprecated components › un-deprecating it › bit status should not show the DeprecatedDependencies
/// component-issue anymore.
#[test]
fn undeprecating_the_dependency_clears_the_issue() {
    let h = using_deprecated();
    h.bit("undeprecate comp2");
    assert!(!all_issues(&h).contains(&ISSUE.into()), "{}", h.status());
}
