//! `bit tag` (lane, soft, states, unlinked modules), `bit snap` and `bit reset`, ported from teambit/bit#10813
//! (`native/cli/tests/e2e/commands/{tag/*,snap*,reset.rs}`), which compares against legacy Bit. Here the legacy
//! behavior those cases pin down is asserted on bitx's state: versions, `.bitmap`, files, exit codes.

use crate::common;
use common::*;

fn ver(h: &Helper, id: &str) -> String {
    h.listed(id)["localVersion"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn append(h: &Helper, rel: &str, text: &str) {
    let s = h.read(rel);
    h.write(rel, &format!("{s}{text}"));
}

fn write_bitmap(h: &Helper, v: &Value) {
    h.write(".bitmap", &serde_json::to_string_pretty(v).unwrap());
}

/// The Version object of `id` at the version `.bitmap` has for `key` (a tag through the model, a snap is its hash).
fn version_object(h: &Helper, id: &str, key: &str) -> Value {
    let v = bm_version(h, key);
    let hash = if v.len() == 40 {
        v
    } else {
        h.json_raw(&format!("cat-component {id}"))["versions"][&v]
            .as_str()
            .unwrap()
            .to_string()
    };
    h.json_raw(&format!("cat-object {hash}"))
}

/// The bitmap version of a component (`""` for new).
fn bm_version(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// True when `id` appears anywhere under the status JSON key `key`.
fn status_has(h: &Helper, key: &str, id: &str) -> bool {
    let s = h.status();
    s[key].to_string().contains(id)
}

// ---------------------------------------------------------------- tag/lane.rs

fn lane_with_snap() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("link");
    h.bit("lane create dev");
    h.bit("snap bar/foo --message seed");
    append(&h, "bar/foo.js", "\n// changed on lane");
    h
}

/// tag/lane: soft_tag_populates_missing_lane_history_once_with_released_full_state — a soft tag on a lane succeeds
/// (recorded in .bitmap), and a second soft tag replaces it.
#[test]
fn lane_soft_tag_is_recorded() {
    let h = lane_with_snap();
    h.bit("tag --soft bar/foo --message planned");
    assert_eq!(
        h.bitmap()["bar/foo"]["nextVersion"]["version"],
        "patch",
        "{}",
        h.bitmap()
    );
    h.bit("tag --soft bar/foo --minor --message revised");
    assert_eq!(
        h.bitmap()["bar/foo"]["nextVersion"]["version"],
        "minor",
        "{}",
        h.bitmap()
    );
    assert_eq!(h.bitmap()["bar/foo"]["nextVersion"]["message"], "revised");
}

/// tag/lane: soft_tag_on_lane_keeps_lane_graph_and_matches_released_bitmap — the soft tag leaves the lane in .bitmap
/// and versions untouched.
#[test]
fn lane_soft_tag_keeps_the_lane() {
    let h = lane_with_snap();
    let before = h.bitmap();
    let snap = bm_version(&h, "bar/foo");
    h.bit("tag --soft bar/foo --message planned");
    let after = h.bitmap();
    assert_eq!(after["_bit_lane"], before["_bit_lane"]);
    assert_eq!(bm_version(&h, "bar/foo"), snap);
}

/// tag/lane: ordinary_lane_tag_delegates_to_released_rejection_without_native_graph_writes — `tag` on a lane fails
/// ("unable to tag when checked out to a lane") and changes nothing.
#[test]
fn lane_tag_is_refused() {
    let h = lane_with_snap();
    let snap = bm_version(&h, "bar/foo");
    let out = h.fails("tag bar/foo --message blocked");
    assert!(out.to_lowercase().contains("lane"), "{out}");
    assert_eq!(bm_version(&h, "bar/foo"), snap);
}

// ---------------------------------------------------------------- tag/soft.rs

fn linked_bar_foo() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("link");
    h
}

/// tag/soft: soft_tag_then_persist_matches_node.
#[test]
fn soft_tag_then_persist() {
    let h = linked_bar_foo();
    h.bit("tag --soft bar/foo --message probe");
    let b = h.bitmap();
    assert_eq!(b["bar/foo"]["nextVersion"]["version"], "patch", "{b}");
    assert_eq!(b["bar/foo"]["version"], "", "{b}");
    let s = h.status();
    assert!(
        s["softTaggedComponents"]
            .to_string()
            .contains("my-scope/bar/foo"),
        "{s}"
    );
    h.bit("tag --persist=skip-build");
    let b = h.bitmap();
    assert!(b["bar/foo"].get("nextVersion").is_none(), "{b}");
    assert_eq!(b["bar/foo"]["version"], "0.0.1");
    let s = h.status();
    assert!(
        !s["softTaggedComponents"].to_string().contains("bar/foo"),
        "{s}"
    );
    assert!(status_has(&h, "stagedComponents", "bar/foo"), "{s}");
}

/// tag/soft: soft_prerelease_persist_preserves_node_rejection — the soft tag records preminor/beta. Legacy's
/// `--persist` then fails; bitx (intentionally) persists it as 0.1.0-beta.0.
#[test]
fn soft_prerelease_is_recorded_and_persisted() {
    let h = linked_bar_foo();
    h.bit("tag --soft bar/foo --increment preminor --prerelease-id beta --message preview");
    let b = h.bitmap();
    assert_eq!(b["bar/foo"]["nextVersion"]["version"], "preminor", "{b}");
    assert_eq!(b["bar/foo"]["nextVersion"]["preRelease"], "beta", "{b}");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "bar/foo"), "0.1.0-beta.0");
}

/// tag/soft: repeated_soft_tag_replaces_pending_version_and_message.
#[test]
fn repeated_soft_tag_replaces_the_pending_one() {
    let h = linked_bar_foo();
    h.bit("tag --soft bar/foo --message first");
    h.bit("tag --soft bar/foo --minor --message second");
    let b = h.bitmap();
    assert_eq!(b["bar/foo"]["nextVersion"]["version"], "minor", "{b}");
    assert_eq!(b["bar/foo"]["nextVersion"]["message"], "second", "{b}");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "bar/foo"), "0.1.0");
}

/// tag/soft: exact_soft_tag_then_persist_matches_node.
#[test]
fn exact_soft_tag_then_persist() {
    let h = linked_bar_foo();
    h.bit("tag --soft bar/foo --ver 2.4.0 --message planned");
    assert_eq!(h.bitmap()["bar/foo"]["nextVersion"]["version"], "2.4.0");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "bar/foo"), "2.4.0");
}

/// tag/soft: versions_file_explicit_and_default_apply_to_dependents.
#[test]
fn versions_file_applies_explicit_and_default() {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag --message initial");
    append(&h, "comp2/index.js", "\n// changed dependency");
    h.write(
        "versions.txt",
        "my-scope/comp2: 2.3.0-beta.1\nDEFAULT: minor\n",
    );
    h.bit("tag comp2 --versions-file versions.txt --message versions");
    assert_eq!(bm_version(&h, "comp2"), "2.3.0-beta.1");
    assert_eq!(bm_version(&h, "comp1"), "0.1.0");
}

/// tag/soft: modified_state_selector_preserves_automatic_dependents.
#[test]
fn modified_state_selector_tags_dependents() {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag --message initial");
    append(&h, "comp2/index.js", "\n// changed dependency");
    h.bit(r#"tag "$modified AND comp*" --message modified"#);
    assert_eq!(bm_version(&h, "comp2"), "0.0.2");
    assert_eq!(bm_version(&h, "comp1"), "0.0.2");
}

/// tag/soft: soft_versions_file_then_persist_matches_node.
#[test]
fn soft_versions_file_then_persist() {
    let h = linked_bar_foo();
    h.write("versions.txt", "DEFAULT: 3.2.1\n");
    h.bit("tag bar/foo --soft --versions-file versions.txt --message planned");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "bar/foo"), "3.2.1");
}

/// tag/soft: ignore_newest_version_allows_tagging_an_old_checkout.
#[test]
fn ignore_newest_version_tags_an_old_checkout() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag --message first");
    append(&h, "bar/foo.js", "\n// second");
    h.bit("tag --message second");
    h.bit("checkout 0.0.1 bar/foo -x");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.1");
    append(&h, "bar/foo.js", "\n// hotfix");
    h.bit("tag bar/foo --ignore-newest-version --message hotfix");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.3");
}

/// tag/soft: ignored_missing_package_issue_matches_node — `-i MissingPackagesDependenciesOnFs` (legacy's issue
/// name) lets the tag through.
#[test]
fn ignored_missing_package_issue_tags() {
    let h = Helper::new();
    h.write(
        "bar/foo.js",
        "require('missing-snapshot-fixture-package');\n",
    );
    h.bit("add bar -i bar/foo");
    h.bit("link");
    h.fails("tag bar/foo --message blocked");
    h.bit("tag bar/foo -i MissingPackagesDependenciesOnFs --message ignored");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.1");
}

/// tag/soft: numeric_increment_by_matches_node — legacy parses `--increment-by` leniently: 1.5 → 1, 0 → one
/// bump, 1e1 → 10. bitx matches `0` (one bump) and, intentionally, refuses non-integers without tagging.
#[test]
fn numeric_increment_by() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag --message initial");
    append(&h, "bar/foo.js", "\n// increment 0");
    h.bit("tag --increment-by 0 --message numeric");
    assert_eq!(
        bm_version(&h, "bar/foo"),
        "0.0.2",
        "--increment-by 0 bumps once"
    );
    append(&h, "bar/foo.js", "\n// increment non-integer");
    for count in ["1.5", "1e1"] {
        h.fails(&format!("tag --increment-by {count} --message numeric"));
        assert_eq!(
            bm_version(&h, "bar/foo"),
            "0.0.2",
            "--increment-by {count}: no version allocated"
        );
    }
}

/// tag/soft: numeric_increment_by_matches_node, the integer part: `--increment-by 10`.
#[test]
fn integer_increment_by() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag --message initial");
    append(&h, "bar/foo.js", "\n// increment");
    h.bit("tag --increment-by 10 --message numeric");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.11");
}

// ---------------------------------------------------------------- tag/states.rs

/// tag/states: removed_components_do_not_block_unrelated_soft_tags.
#[test]
fn a_deleted_component_does_not_block_soft_tags() {
    let h = Helper::with_remote("my-remote");
    h.populate_in("my-remote", 2);
    h.write("comp1/index.js", "module.exports = () => 'independent';");
    h.bit("tag");
    h.bit("export");
    h.bit("delete comp2 --silent");
    append(&h, "comp1/index.js", "\n// next");
    h.bit("tag comp1 --soft --message next");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "comp1"), "0.0.2");
}

// ---------------------------------------------------------------- tag/unlinked.rs + snap.rs

const PKG: &str = "node_modules/@my-scope/bar.foo";

fn assert_package(h: &Helper, pkg: &str, file: &str, key: &str) {
    let pj = h.path(&format!("{pkg}/package.json"));
    assert!(pj.is_file(), "{pkg}/package.json recreated");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&pj).unwrap()).unwrap();
    if let Some(version) = v["componentId"]["version"].as_str() {
        assert_eq!(
            version,
            bm_version(h, key),
            "package.json's componentId.version: {v}"
        );
    }
    let src = h.path(&format!("{pkg}/{file}"));
    assert!(src.exists(), "{pkg}/{file} present");
    assert!(
        std::fs::symlink_metadata(&src)
            .unwrap()
            .file_type()
            .is_symlink(),
        "{pkg}/{file} is a link to the source"
    );
    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(h.path(&format!("{key}/{file}").replace("bar/foo/", "bar/"))).unwrap()
    );
}

/// tag/unlinked (the linked half of every case there): after a tag, the generated package.json names the new
/// version (legacy rewrites it on tag; its compare is byte-for-byte with legacy's package.json).
#[test]
fn tag_updates_the_generated_package_json() {
    let h = linked_bar_foo();
    h.bit("tag bar/foo --message first");
    assert_package(&h, PKG, "foo.js", "bar/foo");
    append(&h, "bar/foo.js", "\n// second");
    h.bit("tag bar/foo --message second");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// snap (the linked half of snap.rs' cases): after a snap, the generated package.json names the snap.
#[test]
fn snap_updates_the_generated_package_json() {
    let h = linked_bar_foo();
    h.bit("snap --message first");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// tag/unlinked: tag_unlinked_component_matches_node.
#[test]
fn tag_recreates_the_package_of_an_unlinked_component() {
    let h = Helper::new();
    h.bar_foo();
    if h.path(PKG).exists() {
        h.remove(PKG);
    }
    h.bit("tag bar/foo --message first");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// tag/unlinked: persist_unlinked_soft_tag_matches_node.
#[test]
fn persist_recreates_the_package_of_an_unlinked_component() {
    let h = Helper::new();
    h.bar_foo();
    if h.path(PKG).exists() {
        h.remove(PKG);
    }
    h.bit("tag --soft bar/foo --message first");
    h.bit("tag --persist=skip-build");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// tag/unlinked: tag_existing_component_without_generated_package_matches_node.
#[test]
fn tag_recreates_a_deleted_package() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag bar/foo --message first");
    h.remove(PKG);
    append(&h, "bar/foo.js", "\n// second version");
    h.bit("tag bar/foo --message second");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.2");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// tag/unlinked: persist_existing_component_without_generated_package_matches_node.
#[test]
fn persist_recreates_a_deleted_package() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag bar/foo --message first");
    h.remove(PKG);
    append(&h, "bar/foo.js", "\n// second version");
    h.bit("tag --soft bar/foo --message second");
    h.bit("tag --persist=skip-build");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.2");
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// snap: snap_new_unlinked_component_matches_node.
#[test]
fn snap_recreates_the_package_of_an_unlinked_component() {
    let h = Helper::new();
    h.bar_foo();
    if h.path(PKG).exists() {
        h.remove(PKG);
    }
    h.bit("snap --message first");
    assert_eq!(bm_version(&h, "bar/foo").len(), 40, "{}", h.bitmap());
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// snap: snap_existing_component_without_generated_package_matches_node.
#[test]
fn snap_recreates_a_deleted_package() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("snap --message first");
    let first = bm_version(&h, "bar/foo");
    h.remove(PKG);
    append(&h, "bar/foo.js", "\n// second snapshot");
    h.bit("snap --message second");
    assert_ne!(bm_version(&h, "bar/foo"), first);
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// snap: snap_modified_state_selector_matches_node.
#[test]
fn snap_modified_state_selector() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag --message initial");
    append(&h, "bar/foo.js", "\n// selected change");
    h.bit(r#"snap "$modified AND bar/*" --message selected"#);
    assert_eq!(bm_version(&h, "bar/foo").len(), 40, "{}", h.bitmap());
    assert_package(&h, PKG, "foo.js", "bar/foo");
}

/// snap/application: node_application_registration_matches_node_snapshot — the snap records the app
/// (`teambit.harmony/application`, appName foo-app) of a `.node-app.js` registered in workspace.jsonc.
#[test]
fn snap_records_a_node_app() {
    let h = Helper::new();
    h.bar_foo();
    h.write(
        "bar/foo.node-app.js",
        "module.exports.default = { name: 'foo-app', entry: require.resolve('./foo.js') };\n",
    );
    h.bit("link");
    let ws = h.read("workspace.jsonc");
    let mut v: Value = jsonc(&ws);
    v["my-scope/bar/foo"] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.bit("snap bar/foo --ignore-issues * --message application");
    let c = version_object(&h, "my-scope/bar/foo", "bar/foo");
    let has =
        c["extensions"].as_array().into_iter().flatten().any(|e| {
            e["name"] == "teambit.harmony/application" && e["data"]["appName"] == "foo-app"
        });
    assert!(has, "{}", c["extensions"]);
}

/// snap/sources: tracked_package_json_is_linked_without_generated_metadata_matching_node — with trackAllFiles, a
/// user's package.json is part of the component and stays as written.
#[test]
fn a_tracked_package_json_stays_as_written() {
    let h = Helper::new();
    let ws = h.read("workspace.jsonc");
    let mut v: Value = jsonc(&ws);
    v["teambit.workspace/workspace"]["trackAllFiles"] = json!(true);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.write("bar/foo.js", "module.exports = 'tracked package';");
    let pj = r#"{"name":"tracked-source","version":"7.8.9","custom":true}"#;
    h.write("bar/package.json", pj);
    h.bit("add bar -i bar/foo -m foo.js");
    h.bit("link");
    h.bit("tag --message tracked");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.1");
    assert_eq!(h.read("bar/package.json"), pj);
    let generated: Value = serde_json::from_str(&h.read(&format!("{PKG}/package.json"))).unwrap();
    assert_eq!(
        generated["name"], "@my-scope/bar.foo",
        "the generated package keeps its own name: {generated}"
    );
    let c = version_object(&h, "my-scope/bar/foo", "bar/foo");
    assert!(
        c["files"].to_string().contains("package.json"),
        "package.json is a component file: {}",
        c["files"]
    );
}

// ---------------------------------------------------------------- reset.rs

const IS_STRING: &str = "const isType = require('@my-scope/utils.is-type'); module.exports = function isString() { return isType() +  ' and got is-string'; };";

/// reset: untag single component — bar/foo tagged once.
fn single_component() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h
}

fn three_components() -> Helper {
    let h = Helper::with_remote("my-remote");
    h.bar_foo();
    h.write("bar2/foo2.js", FOO_FIXTURE);
    h.bit("add bar2 -i bar/foo2");
    h.write("bar3/foo3.js", FOO_FIXTURE);
    h.bit("add bar3 -i bar/foo3");
    h.bit("tag");
    h.bit("export bar/foo3");
    h
}

/// reset: reset_all_removes_only_local_components — `reset` with no ids resets every local version.
#[test]
fn reset_all_removes_only_local_components() {
    let h = three_components();
    assert_eq!(h.listed("my-remote/bar/foo3")["stagedVersions"], 0);
    h.bit("reset --all");
    for id in ["bar/foo", "bar/foo2"] {
        assert_eq!(
            ver(&h, &format!("my-remote/{id}")),
            "N/A",
            "{id} back to new"
        );
    }
    assert_eq!(ver(&h, "my-remote/bar/foo3"), "0.0.1");
}

/// reset: reset_all_head_removes_only_the_head.
#[test]
fn reset_all_head_removes_only_the_head() {
    let h = three_components();
    h.bit("tag --unmodified --ver 0.0.5");
    h.bit("reset --all --head");
    for id in ["bar/foo", "bar/foo2", "bar/foo3"] {
        assert_eq!(ver(&h, &format!("my-remote/{id}")), "0.0.1", "{id}");
    }
}

fn with_dependencies_in(h: &Helper, scope: &str) {
    h.write("is-type/is-type.js", FOO_FIXTURE);
    h.bit("add is-type -i utils/is-type");
    h.write(
        "is-string/is-string.js",
        &IS_STRING.replace("my-scope", scope),
    );
    h.bit("add is-string -i utils/is-string");
    h.bit("link");
    h.bit("tag");
}

fn with_dependencies() -> Helper {
    let h = Helper::new();
    with_dependencies_in(&h, "my-scope");
    let deps = h.listed("my-scope/utils/is-string");
    assert!(
        deps.to_string().contains("is-type") || h.bit("show utils/is-string").contains("is-type"),
        "is-string depends on is-type"
    );
    h
}

/// reset: reset_all_of_local_dependencies_removes_all.
#[test]
fn reset_all_of_local_dependencies_removes_all() {
    let h = with_dependencies();
    h.bit("reset --all");
    assert_eq!(ver(&h, "my-scope/utils/is-type"), "N/A");
    assert_eq!(ver(&h, "my-scope/utils/is-string"), "N/A");
}

/// reset: after import and tagging — is-string exported, imported into another workspace and tagged there.
fn imported_and_tagged() -> (Helper, Helper) {
    let a = Helper::with_remote("my-remote");
    with_dependencies_in(&a, "my-remote");
    a.bit("export");
    let b = a.another_workspace("ws2", "my-remote");
    b.bit("import my-remote/utils/is-string --path components/utils/is-string -x");
    (a, b)
}

/// reset: reset_all_keeps_the_modification.
#[test]
fn reset_all_keeps_the_modification() {
    let (_a, b) = imported_and_tagged();
    let path = "components/utils/is-string/is-string.js";
    let content = b.read(path);
    b.write(path, &format!("\n{content}"));
    b.bit("tag --ignore-issues *");
    assert_eq!(ver(&b, "my-remote/utils/is-string"), "0.0.2");
    b.bit("reset --all");
    assert_eq!(ver(&b, "my-remote/utils/is-string"), "0.0.1");
    assert!(
        status_has(&b, "modifiedComponents", "utils/is-string"),
        "{}",
        b.status()
    );
}

/// reset: reset_by_an_id_without_scope.
#[test]
fn reset_by_an_id_without_scope() {
    let (_a, b) = imported_and_tagged();
    b.bit("tag utils/is-string --unmodified --ignore-issues *");
    assert_eq!(ver(&b, "my-remote/utils/is-string"), "0.0.2");
    b.bit("reset utils/is-string");
    assert_eq!(ver(&b, "my-remote/utils/is-string"), "0.0.1");
}

/// reset: reset_keeps_the_bitmap_config — a deprecation tagged then reset stays configured.
#[test]
fn reset_keeps_the_bitmap_config() {
    let h = Helper::with_remote("my-remote");
    h.populate_in("my-remote", 2);
    h.bit("tag");
    h.bit("deprecate comp1");
    h.bit("tag");
    assert!(deprecated(&h, "comp1"), "deprecated after the tag");
    h.bit("reset --all");
    assert!(
        deprecated(&h, "comp1"),
        "still deprecated after the reset: {}",
        h.bitmap()
    );
    h.bit("tag --unmodified");
    h.bit("export");
    let staged = h.path(".bit/staged-config/main.json");
    if staged.is_file() {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(staged).unwrap()).unwrap();
        assert!(
            v.as_array().map_or(true, |a| a.is_empty())
                && v.as_object().map_or(true, |o| o.is_empty()),
            "{v}"
        );
    }
}

fn deprecated(h: &Helper, id: &str) -> bool {
    let show = h.json_raw(&format!("show {id} --json"));
    show.as_array()
        .into_iter()
        .flatten()
        .filter(|sec| sec["title"] == "configuration")
        .any(|sec| {
            sec["json"].as_array().into_iter().flatten().any(|e| {
                e["id"] == "teambit.component/deprecation" && e["config"]["deprecate"] == true
            })
        })
}

fn env_after_snaps(between: Option<(&str, &str)>) -> Helper {
    let h = Helper::with_remote("my-remote");
    h.populate_in("my-remote", 1);
    set_env(&h, "comp1", "teambit.react/react");
    h.bit("snap");
    match between {
        None => {
            append(&h, "comp1/index.js", "\n// second");
        }
        Some(("env", env)) => set_env(&h, "comp1", env),
        Some((_, cmd)) => {
            h.bit(cmd);
        }
    }
    h.bit("snap");
    h
}

fn set_env(h: &Helper, comp: &str, env: &str) {
    let mut b = h.bitmap();
    let old = b[comp]["config"]["teambit.envs/envs"]["env"]
        .as_str()
        .map(str::to_owned);
    if let Some(old) = old.filter(|o| o != env) {
        b[comp]["config"].as_object_mut().unwrap().remove(&old);
    }
    b[comp]["config"][env] = json!({});
    b[comp]["config"]["teambit.envs/envs"] = json!({"env": env});
    write_bitmap(h, &b);
}

fn env_of(h: &Helper, id: &str) -> String {
    let show = h.json_raw(&format!("show {id} --json"));
    let from_show = show
        .as_array()
        .into_iter()
        .flatten()
        .filter(|sec| sec["title"] == "configuration")
        .find_map(|sec| {
            sec["json"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| e["id"] == "teambit.envs/envs")
                .and_then(|e| e["config"]["env"].as_str().map(str::to_owned))
        });
    from_show.unwrap_or_else(|| {
        h.bitmap()[id]["config"]["teambit.envs/envs"]["env"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    })
}

/// reset: reset_restores_the_env_of_the_first_snap.
#[test]
fn reset_restores_the_env_of_the_first_snap() {
    let h = env_after_snaps(None);
    h.bit("reset --all");
    assert_eq!(env_of(&h, "comp1"), "teambit.react/react");
}

/// reset: reset_keeps_the_latest_env.
#[test]
fn reset_keeps_the_latest_env() {
    let h = env_after_snaps(Some(("env", "teambit.harmony/node")));
    h.bit("reset --all");
    assert_eq!(env_of(&h, "comp1"), "teambit.harmony/node");
}

/// reset: reset_restores_the_env_after_a_deps_change.
#[test]
fn reset_restores_the_env_after_a_deps_change() {
    let h = env_after_snaps(Some(("cmd", "deps set comp1 lodash@4.17.21")));
    h.bit("reset --all");
    assert_eq!(env_of(&h, "comp1"), "teambit.react/react");
}

/// reset: reset_head_of_a_single_version_deletes_the_component.
#[test]
fn reset_head_of_a_single_version() {
    let h = single_component();
    h.bit("reset bar/foo --head");
    assert_eq!(ver(&h, "my-scope/bar/foo"), "N/A");
    assert_eq!(bm_version(&h, "bar/foo"), "");
}

/// reset: reset_head_deletes_only_the_head_tag.
#[test]
fn reset_head_deletes_only_the_head_tag() {
    let h = single_component();
    h.bit("tag bar/foo --unmodified");
    assert_eq!(ver(&h, "my-scope/bar/foo"), "0.0.2");
    h.bit("reset bar/foo --head");
    assert_eq!(ver(&h, "my-scope/bar/foo"), "0.0.1");
    assert_eq!(bm_version(&h, "bar/foo"), "0.0.1");
    assert!(
        status_has(&h, "stagedComponents", "bar/foo"),
        "{}",
        h.status()
    );
    h.bit("show bar/foo");
}

/// reset: reset_of_local_versions_deletes_the_component.
#[test]
fn reset_of_local_versions() {
    let h = single_component();
    h.bit("tag bar/foo --unmodified");
    h.bit("reset bar/foo");
    assert_eq!(ver(&h, "my-scope/bar/foo"), "N/A");
}

/// reset: reset_keeps_the_exported_tag.
#[test]
fn reset_keeps_the_exported_tag() {
    let h = Helper::with_remote("my-remote");
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    h.bit("tag bar/foo --unmodified");
    assert_eq!(ver(&h, "my-remote/bar/foo"), "0.0.2");
    h.bit("reset bar/foo");
    assert_eq!(ver(&h, "my-remote/bar/foo"), "0.0.1");
    assert_eq!(h.listed("my-remote/bar/foo")["stagedVersions"], 0);
}

/// reset: reset_of_the_dependent_keeps_the_dependency.
#[test]
fn reset_of_the_dependent_keeps_the_dependency() {
    let h = with_dependencies();
    h.bit("reset utils/is-string");
    assert_eq!(ver(&h, "my-scope/utils/is-string"), "N/A");
    assert_eq!(ver(&h, "my-scope/utils/is-type"), "0.0.1");
}

/// reset: reset_of_a_missing_component_fails.
#[test]
fn reset_of_a_missing_component_fails() {
    let h = single_component();
    h.fails("reset non-exist-scope/non-exist-comp");
    assert_eq!(ver(&h, "my-scope/bar/foo"), "0.0.1");
}

/// reset: reset_of_a_dependency_needs_force (without --force; bitx has no --force).
#[test]
fn reset_of_a_dependency_alone_is_refused() {
    let h = with_dependencies();
    let out = h.fails("reset utils/is-type");
    assert!(out.contains("is-string"), "names the dependent: {out}");
    assert_eq!(ver(&h, "my-scope/utils/is-type"), "0.0.1");
}

/// reset: reset_of_an_exported_dependency_fails.
#[test]
fn reset_of_an_exported_dependency_is_refused() {
    let h = Helper::with_remote("my-remote");
    with_dependencies_in(&h, "my-remote");
    h.bit("export");
    h.bit("tag --unmodified --ver 1.0.5");
    h.fails("reset utils/is-type");
    assert_eq!(ver(&h, "my-remote/utils/is-type"), "1.0.5");
}

// ---------------------------------------------------------------- helpers

/// workspace.jsonc (comments stripped) as JSON.
fn jsonc(text: &str) -> Value {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    let mut in_str = false;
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
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    // trailing commas
    let re_fixed = out.replace(",\n}", "\n}").replace(",\n]", "\n]");
    serde_json::from_str(&re_fixed).unwrap_or_else(|e| panic!("jsonc: {e}\n{re_fixed}"))
}

trait RawJson {
    fn json_raw(&self, line: &str) -> Value;
}

impl RawJson for Helper {
    /// `bit <line>` whose output is JSON (no `--json` appended).
    fn json_raw(&self, line: &str) -> Value {
        let out = self.bit(line);
        let start = out.find(['[', '{']).unwrap_or(0);
        serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
    }
}
