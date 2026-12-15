//! `bit reset` (e2e/commands/reset.e2e.ts): undoing local tags and snaps - one component, several (`--all`, i.e.
//! legacy's `reset --silent`), `--head`, components with dependencies (`--force`), after export and import, config
//! kept in .bitmap, env config across snaps, a detached head. Assertions are on state: `cat-component` (the model),
//! `.bitmap`, `status`/`show` JSON, exit codes. Cases whose scenario hits a bitx bug or a missing flag are kept with
//! `#[ignore = "bitx bug: …"]` / `#[ignore = "bitx missing: …"]`.
//!
//! Translation notes:
//! - `listLocalScope()` (`bit list --local-scope`, which bitx doesn't have) is read through `cat-component`: "found 0
//!   components" = the component object is gone from the local scope (`cat-component` fails), as legacy's
//!   `removeComponentVersions` removes the object once it has no versions; "found N components / has 0.0.1" = the
//!   objects exist with those versions.
//! - "N component(s) reset successfully" console messages are replaced by the state they describe (the components are
//!   no longer staged: new again, or back to their exported version).
//! - `createComponentIsString` requires `../is-type/is-type.js` and relies on `bit link --rewire` (bitx's `link` has
//!   no `--rewire`) to turn it into the package import; the fixture is written with the rewired import directly.
//! - `importComponent` installs; here `import … -x` (no install - the scenario passes `--ignore-issues "*"` anyway).
//! - `dependencies set` is `deps set`; `envs set` is kept (bitx's alias of `env set`).
//! - Error assertions (MissingBitMapComponent, "unable to reset … has the following dependent(s)") check the exit code
//!   and that the model is unchanged, not the wording.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";
const ENVS: &str = "teambit.envs/envs";
const DEPRECATION: &str = "teambit.component/deprecation";

// ---------------------------------------------------------------- helpers

/// `catComponent(id)`: the model object.
fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// Whether the local scope has a model object for `id` (`listLocalScope` lists it).
fn in_scope(h: &Helper, id: &str) -> bool {
    h.run(&format!("cat-component {id}")).ok
}

/// The model's `versions` keys.
fn versions(h: &Helper, id: &str) -> Vec<String> {
    let c = cat(h, id);
    c["versions"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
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

fn has(list: &[String], id: &str) -> bool {
    list.iter().any(|i| i == id)
}

/// `showAspectConfig(id, aspectId)`: the aspect's entry in `show --json`'s configuration section.
fn aspect(h: &Helper, id: &str, aspect_id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "configuration")
        .and_then(|s| s["json"].as_array().cloned())
        .into_iter()
        .flatten()
        .find(|c| c["id"] == aspect_id)
        .unwrap_or_else(|| panic!("no {aspect_id} config in show {id}: {show}"))
}

/// `isDeprecated(comp)`.
fn is_deprecated(h: &Helper, id: &str) -> bool {
    aspect(h, id, DEPRECATION)["config"]["deprecate"] == true
}

/// `populateComponents(1, rewire, suffix)`: comp1 with `'comp1<suffix>'`.
fn populate1(h: &Helper, suffix: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
    if h.bitmap().get("comp1").is_none() {
        h.bit("add comp1");
    }
}

// ---------------------------------------------------------------- untag single component

/// `reInitWorkspace` + bar/foo created, added and tagged (0.0.1).
fn single_tagged() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo");
    assert!(in_scope(&h, "bar/foo"));
    h
}

/// bit reset command › untag single component › with one version › should delete the entire component from the model
#[test]
fn single_with_one_version_deletes_the_component_from_the_model() {
    let h = single_tagged();
    h.bit("reset bar/foo --head");
    assert!(
        !in_scope(&h, "bar/foo"),
        "{}",
        h.bit("cat-component bar/foo")
    );
}

/// bit reset command › untag single component › with multiple versions when specifying the version › should delete
/// only the specified tag; bit show should work; bit status should show the component as staged
#[test]
fn single_with_multiple_versions_head_deletes_only_the_head_tag() {
    let h = single_tagged();
    h.bit("tag bar/foo --unmodified");
    assert!(has(&versions(&h, "bar/foo"), "0.0.2"));
    h.bit("reset bar/foo --head");
    let v = versions(&h, "bar/foo");
    assert!(!has(&v, "0.0.2"), "{v:?}");
    assert!(has(&v, "0.0.1"), "{v:?}");
    let show = h.json("show bar/foo");
    assert!(show.to_string().contains("bar/foo"), "{show}");
    assert!(
        has(&section(&h, "stagedComponents"), &format!("{R}/bar/foo")),
        "{}",
        h.status()
    );
}

/// bit reset command › untag single component › with multiple versions when specifying the version › should delete
/// the specified version from the "state" attribute
#[test]
fn single_with_multiple_versions_head_deletes_the_version_from_state() {
    let h = single_tagged();
    h.bit("tag bar/foo --unmodified");
    h.bit("reset bar/foo --head");
    let c = cat(&h, "bar/foo");
    let state = c["state"]["versions"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(!state.contains_key("0.0.2"), "{c}");
    assert!(state.contains_key("0.0.1"), "{c}");
}

/// bit reset command › untag single component › with multiple versions when not specifying the version › and all
/// versions are local › should delete the entire component from the model
#[test]
fn single_with_multiple_local_versions_deletes_the_component_from_the_model() {
    let h = single_tagged();
    h.bit("tag bar/foo --unmodified");
    assert!(has(&versions(&h, "bar/foo"), "0.0.2"));
    h.bit("reset bar/foo");
    assert!(
        !in_scope(&h, "bar/foo"),
        "{}",
        h.bit("cat-component bar/foo")
    );
}

/// bit reset command › untag single component › when some versions are exported, some are local › untagging without
/// version › should delete only the local tag and leave the exported tag
#[test]
fn single_some_exported_deletes_only_the_local_tag() {
    let h = single_tagged();
    h.bit("export");
    h.bit("tag bar/foo --unmodified");
    assert!(has(&versions(&h, "bar/foo"), "0.0.2"));
    h.bit("reset bar/foo");
    let v = versions(&h, "bar/foo");
    assert!(!has(&v, "0.0.2"), "{v:?}");
    assert!(has(&v, "0.0.1"), "{v:?}");
}

/// bit reset command › untag single component › when tagging non-existing component › should show an descriptive
/// error (MissingBitMapComponent)
#[test]
fn single_reset_of_a_non_existing_component_fails() {
    let h = single_tagged();
    h.fails("reset non-exist-scope/non-exist-comp");
    assert!(has(&versions(&h, "bar/foo"), "0.0.1"));
}

// ---------------------------------------------------------------- untag multiple components (--all)

/// bar/foo, bar/foo2, bar/foo3 tagged; only bar/foo3 exported.
fn three_tagged_one_exported() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.write("bar2/foo2.js", FOO_FIXTURE);
    h.bit("add bar2 -i bar/foo2");
    h.write("bar3/foo3.js", FOO_FIXTURE);
    h.bit("add bar3 -i bar/foo3");
    h.bit("tag");
    h.bit("export bar/foo3");
    for id in ["bar/foo", "bar/foo2", "bar/foo3"] {
        assert!(in_scope(&h, id), "{id}");
    }
    h
}

/// bit reset command › untag multiple components (--all flag) › without specifying a version › should display a
/// descriptive successful message (2 component(s) reset: the two local ones are new again, the exported one is clean)
#[test]
fn all_without_version_resets_only_the_local_components() {
    let h = three_tagged_one_exported();
    h.bit("reset --silent");
    let new = section(&h, "newComponents");
    assert!(
        has(&new, &format!("{R}/bar/foo")) && has(&new, &format!("{R}/bar/foo2")),
        "{}",
        h.status()
    );
    assert!(section(&h, "stagedComponents").is_empty(), "{}", h.status());
    assert_eq!(h.bitmap()["bar/foo3"]["version"], "0.0.1", "{}", h.bitmap());
}

/// bit reset command › untag multiple components (--all flag) › without specifying a version › should remove only
/// local components from the model
#[test]
fn all_without_version_removes_only_local_components_from_the_model() {
    let h = three_tagged_one_exported();
    h.bit("reset --silent");
    assert!(
        !in_scope(&h, "bar/foo"),
        "{}",
        h.bit("cat-component bar/foo")
    );
    assert!(
        !in_scope(&h, "bar/foo2"),
        "{}",
        h.bit("cat-component bar/foo2")
    );
    assert!(has(&versions(&h, "bar/foo3"), "0.0.1"));
}

/// bit reset command › untag multiple components (--all flag) › with --head › should display a descriptive successful
/// message (3 reset); should remove only the specified version from the model
#[test]
fn all_with_head_removes_only_the_head_version() {
    let h = three_tagged_one_exported();
    h.bit("tag --unmodified --ver 0.0.5");
    h.bit("reset --head --silent");
    for id in ["bar/foo", "bar/foo2", "bar/foo3"] {
        let v = versions(&h, id);
        assert!(has(&v, "0.0.1"), "{id}: {v:?}");
        assert!(!has(&v, "0.0.5"), "{id}: {v:?}");
        assert_eq!(h.bitmap()[id]["version"], "0.0.1", "{}", h.bitmap());
    }
}

// ---------------------------------------------------------------- components with dependencies

/// utils/is-string depends on utils/is-type; both tagged (0.0.1), nothing exported.
fn with_dependencies() -> Helper {
    let h = Helper::with_remote(R);
    h.write("is-type/is-type.js", FOO_FIXTURE);
    h.bit("add is-type -i utils/is-type");
    h.write(
        "is-string/is-string.js",
        &format!("const isType = require('@{R}/utils.is-type'); module.exports = function isString() {{ return isType() +  ' and got is-string'; }};"),
    );
    h.bit("add is-string -i utils/is-string");
    h.bit("link");
    h.bit("tag");
    h
}

/// bit reset command › components with dependencies › untag only the dependency › without force flag › should throw a
/// descriptive error
#[test]
fn dependency_without_force_fails() {
    let h = with_dependencies();
    h.fails("reset utils/is-type");
    assert!(has(&versions(&h, "utils/is-type"), "0.0.1"));
    assert!(
        has(
            &section(&h, "stagedComponents"),
            &format!("{R}/utils/is-type")
        ),
        "{}",
        h.status()
    );
}

/// bit reset command › components with dependencies › untag only the dependency › with force flag › should untag
/// successfully
#[test]
fn dependency_with_force_resets_it() {
    let h = with_dependencies();
    let _ = h.run("reset utils/is-type");
    h.bit("reset utils/is-type --force");
    assert!(
        has(&section(&h, "newComponents"), &format!("{R}/utils/is-type")),
        "{}",
        h.status()
    );
    assert!(
        !has(
            &section(&h, "stagedComponents"),
            &format!("{R}/utils/is-type")
        ),
        "{}",
        h.status()
    );
}

/// bit reset command › components with dependencies › untag only the dependency › after exporting the component and
/// tagging the scope › should show an error
#[test]
fn dependency_after_export_and_tag_fails() {
    let h = with_dependencies();
    h.bit("export");
    h.bit("tag --unmodified --ver 1.0.5");
    h.fails("reset utils/is-type");
    assert!(has(&versions(&h, "utils/is-type"), "1.0.5"));
}

/// bit reset command › components with dependencies › untag all components › when all components have only local
/// versions › should remove all the components
#[test]
fn dependencies_reset_all_removes_every_component() {
    let h = with_dependencies();
    h.bit("reset --silent");
    assert!(
        !in_scope(&h, "utils/is-type"),
        "{}",
        h.bit("cat-component utils/is-type")
    );
    assert!(
        !in_scope(&h, "utils/is-string"),
        "{}",
        h.bit("cat-component utils/is-string")
    );
}

/// bit reset command › components with dependencies › untag only the dependent › should untag successfully the
/// dependent; should leave the dependency intact
#[test]
fn dependent_reset_leaves_the_dependency() {
    let h = with_dependencies();
    h.bit("reset utils/is-string");
    assert!(
        has(
            &section(&h, "newComponents"),
            &format!("{R}/utils/is-string")
        ),
        "{}",
        h.status()
    );
    assert!(has(&versions(&h, "utils/is-type"), "0.0.1"));
    assert!(
        has(
            &section(&h, "stagedComponents"),
            &format!("{R}/utils/is-type")
        ),
        "{}",
        h.status()
    );
}

/// Both exported; a new workspace imports utils/is-string into components/utils/is-string.
fn imported_is_string() -> (Helper, Helper) {
    let a = with_dependencies();
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!(
        "import {R}/utils/is-string --path components/utils/is-string -x"
    ));
    (a, b)
}

/// bit reset command › components with dependencies › after import and tagging › untag using the id without
/// scope-name › should untag successfully
#[test]
fn imported_tag_then_reset_by_name() {
    let (_a, b) = imported_is_string();
    b.bit(r#"tag utils/is-string --unmodified --ignore-issues "*""#);
    assert!(has(&versions(&b, "utils/is-string"), "0.0.2"));
    b.bit("reset utils/is-string");
    let v = versions(&b, &format!("{R}/utils/is-string"));
    assert!(!has(&v, "0.0.2") && has(&v, "0.0.1"), "{v:?}");
    assert!(section(&b, "stagedComponents").is_empty(), "{}", b.status());
    assert_eq!(
        b.bitmap()["utils/is-string"]["version"],
        "0.0.1",
        "{}",
        b.bitmap()
    );
}

/// bit reset command › components with dependencies › after import and tagging › modify, tag and then untag all ›
/// should show the component as modified
#[test]
fn imported_modify_tag_reset_all_is_modified() {
    let (_a, b) = imported_is_string();
    let p = "components/utils/is-string/is-string.js";
    let content = b.read(p);
    b.write(p, &format!("{content}\n// modified"));
    b.bit(r#"tag --ignore-issues "*""#);
    b.bit("reset --silent");
    assert!(
        has(
            &section(&b, "modifiedComponents"),
            &format!("{R}/utils/is-string")
        ),
        "{}",
        b.status()
    );
}

// ---------------------------------------------------------------- components with config in the .bitmap file

/// comp1, comp2 tagged; comp1 deprecated and tagged again; then reset --all.
fn deprecated_then_reset() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("deprecate comp1");
    h.bit("tag");
    assert!(is_deprecated(&h, "comp1"), "intermediate step");
    h.bit("reset --silent");
    h
}

/// bit reset command › components with config in the .bitmap file › bit reset should leave the config as they were
/// before the tag
#[test]
fn reset_keeps_the_bitmap_config() {
    let h = deprecated_then_reset();
    assert!(is_deprecated(&h, "comp1"));
}

/// bit reset command › components with config in the .bitmap file › bit export should remove the entries form the
/// staged-config file
#[test]
fn export_after_reset_empties_the_staged_config() {
    let h = deprecated_then_reset();
    h.bit("tag --unmodified");
    h.bit("export");
    let p = h.path(".bit/staged-config/main.json");
    let staged: Value = serde_json::from_str(
        &fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap();
    assert_eq!(staged.as_array().map(|a| a.len()), Some(0), "{staged}");
}

// ---------------------------------------------------------------- components with env config after multiple snaps

/// bit reset command › components with env config after multiple snaps › when env is not changed between snaps › bit
/// reset should restore the env config that was set before the first snap
#[test]
fn env_unchanged_between_snaps_is_restored() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("envs set comp1 teambit.react/react");
    h.bit("snap");
    h.bit("snap --unmodified");
    h.bit("reset --silent");
    assert_eq!(
        aspect(&h, "comp1", ENVS)["config"]["env"],
        "teambit.react/react"
    );
}

/// bit reset command › components with env config after multiple snaps › when env is changed between snaps › bit
/// reset should keep the latest env config (not revert to the first snap env)
#[test]
fn env_changed_between_snaps_keeps_the_latest() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("envs set comp1 teambit.react/react");
    h.bit("snap");
    h.bit("envs set comp1 teambit.harmony/node");
    h.bit("snap");
    h.bit("reset --silent");
    assert_eq!(
        aspect(&h, "comp1", ENVS)["config"]["env"],
        "teambit.harmony/node"
    );
}

/// bit reset command › components with env config after multiple snaps › when a different config (deps) is changed
/// between snaps but env stays the same › bit reset should restore both the env and the deps config
#[test]
fn deps_changed_between_snaps_env_is_restored() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("envs set comp1 teambit.react/react");
    h.bit("snap");
    h.bit("deps set comp1 lodash@4.17.21");
    h.bit("snap");
    h.bit("reset --silent");
    assert_eq!(
        aspect(&h, "comp1", ENVS)["config"]["env"],
        "teambit.react/react"
    );
}

// ---------------------------------------------------------------- detached head

/// bit reset command › when checked out to a non-head version with detach-head functionality › expect .bitmap to
/// point to the same version as it was before the reset, and not the latest; should not show the component as
/// modified; should clear the detached head
#[test]
fn detached_head_reset() {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    h.bit("tag");
    populate1(&h, "version2");
    h.bit("tag");
    populate1(&h, "version3");
    h.bit("tag");
    h.bit("export");
    h.bit("checkout 0.0.2 comp1 -x");
    h.bit("snap comp1 --unmodified --detach-head");
    let c = cat(&h, "comp1");
    assert!(
        c.get("detachedHeads")
            .is_some_and(|d| !d["current"].is_null()),
        "intermediate step: {c}"
    );
    h.bit("reset --silent");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    assert!(
        section(&h, "modifiedComponents").is_empty(),
        "{}",
        h.status()
    );
    let c = cat(&h, "comp1");
    assert!(c.get("detachedHeads").is_none(), "{c}");
}

// ---------------------------------------------------------------- --never-exported

/// `bit reset --never-exported` (reset-cmd.ts): only the components that were never exported go back to new; an
/// exported component keeps its local tag. (Legacy means to delete their objects too: bitx does.)
#[test]
fn never_exported_resets_only_the_never_exported_components() {
    let h = three_tagged_one_exported();
    h.bit("tag bar/foo3 --unmodified");
    h.bit("reset --never-exported");
    let new = section(&h, "newComponents");
    assert!(
        has(&new, &format!("{R}/bar/foo")) && has(&new, &format!("{R}/bar/foo2")),
        "{}",
        h.status()
    );
    assert_eq!(h.bitmap()["bar/foo"]["version"], "", "{}", h.bitmap());
    assert!(
        !in_scope(&h, "bar/foo"),
        "{}",
        h.bit("cat-component bar/foo")
    );
    assert!(
        !in_scope(&h, "bar/foo2"),
        "{}",
        h.bit("cat-component bar/foo2")
    );
    // the exported one is untouched: still staged with its local 0.0.2
    assert_eq!(h.bitmap()["bar/foo3"]["version"], "0.0.2", "{}", h.bitmap());
    assert!(
        has(&section(&h, "stagedComponents"), &format!("{R}/bar/foo3")),
        "{}",
        h.status()
    );
    assert!(has(&versions(&h, "bar/foo3"), "0.0.2"));
}

/// `--never-exported` with nothing to reset succeeds; it takes no component pattern (it resets every never-exported
/// component, and legacy ignores a pattern given with it)
#[test]
fn never_exported_with_nothing_to_reset_and_with_a_pattern() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("reset --never-exported");
    h.bit("tag bar/foo");
    h.fails("reset bar/foo --never-exported");
    assert!(in_scope(&h, "bar/foo"));
    // the legacy short flags: -a (--all, deprecated), -f, -s
    h.bit("reset -a -f -s");
    assert!(
        !in_scope(&h, "bar/foo"),
        "{}",
        h.bit("cat-component bar/foo")
    );
}
