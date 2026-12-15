//! `bit tag` on Harmony (legacy e2e/harmony/tag-harmony.e2e.ts): soft tags, release types, auto-tagged dependents,
//! `--auto-tag-increment`, `--increment-by`, pre-releases, versions files, detached heads. Asserted on bitx's state:
//! `.bitmap`, `status --json`, `show --json`, the model (`cat-component` / `cat-object`), the remote scope directory.
//! Cases that only check the local build pipeline (`--build`, tests, artifacts) aren't ported.

use crate::common;
use common::*;

const R: &str = "tag-remote";

// ---------------------------------------------------------------- helpers

fn append(h: &Helper, rel: &str, text: &str) {
    let s = h.read(rel);
    h.write(rel, &format!("{s}{text}"));
}

/// `populateComponents(count, _, additional)`: comp1 → comp2 → … compN (package names of `scope`); `additional`
/// changes every file's content (legacy's third argument), so a re-populate modifies all of them.
fn populate_with(h: &Helper, scope: &str, count: usize, additional: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{additional}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{scope}/comp{next}');\nmodule.exports = () => 'comp{i}{additional} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    if !h.bitmap().as_object().unwrap().contains_key("comp1") {
        for i in 1..=count {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(count)`.
fn remote_ws(count: usize) -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, R, count, "");
    h
}

fn bm_version(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The component entries of `.bitmap` (`readComponentsMapOnly`).
fn bitmap_components(h: &Helper) -> Vec<(String, Value)> {
    h.bitmap()
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !k.starts_with('_') && !k.starts_with('$'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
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

/// `catComponent(id)` of the workspace's scope.
fn cat_component(h: &Helper, id: &str) -> Value {
    h.json_raw(&format!("cat-component {id}"))
}

/// `catComponent(id, remotePath)`: the model of `id` in the remote scope directory.
fn cat_remote_component(h: &Helper, id: &str) -> Value {
    let dir = h.root.join(R);
    h.json_raw(&format!("cat-component {id} --scope {}", dir.display()))
}

/// `catObject(hash, false, remotePath)` succeeds.
fn remote_has_object(h: &Helper, hash: &str) -> bool {
    let dir = h.root.join(R);
    h.run(&format!("cat-object {hash} --scope {}", dir.display()))
        .ok
}

/// The Version object of `id@version` in the workspace's scope.
fn version_object(h: &Helper, id: &str, version: &str) -> Value {
    let hash = cat_component(h, id)["versions"][version]
        .as_str()
        .unwrap_or_else(|| panic!("{id}@{version} in the model"))
        .to_string();
    h.json_raw(&format!("cat-object {hash}"))
}

fn status_has(h: &Helper, key: &str, id: &str) -> bool {
    h.status()[key].to_string().contains(id)
}

// ---------------------------------------------------------------- workspace with standard components

/// workspace with standard components: tagged, exported, imported (`*`) into a fresh workspace.
fn imported_standard() -> (Helper, Helper) {
    let h = remote_ws(3);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/* -x"));
    (h, b)
}

/// workspace with standard components › should import successfully with the schema prop
/// + bit status should work and not show modified
#[test]
fn imported_components_have_the_schema_and_are_not_modified() {
    let (_h, b) = imported_standard();
    let ver = version_object(&b, &format!("{R}/comp1"), "0.0.1");
    assert_eq!(ver["schema"], "2.0.0", "{ver}");
    let s = b.status();
    assert!(
        s["modifiedComponents"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{s}"
    );
}

/// workspace with standard components › tag without build after full tag › should not save the builder data from
/// the previous version + should be able to export successfully. (`tagAllWithoutBuild`: `tag --skip-build`, as a
/// file scope's components are built on tag by default; the re-tag must not carry a pipeline/artifacts over.)
#[test]
fn retag_does_not_copy_builder_data_and_exports() {
    let (_h, b) = imported_standard();
    b.bit("tag --ver 1.0.0 --unmodified --skip-build");
    let ver = version_object(&b, &format!("{R}/comp1"), "1.0.0");
    let builder = ver["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == "teambit.pipelines/builder");
    if let Some(builder) = builder {
        assert!(builder["data"].get("pipeline").is_none(), "{builder}");
        assert!(builder["data"].get("artifacts").is_none(), "{builder}");
    }
    b.bit("export");
    assert!(cat_remote_component(&b, &format!("{R}/comp1"))["versions"]
        .get("1.0.0")
        .is_some());
}

// ---------------------------------------------------------------- tag on Harmony

fn tagged_twice() -> Helper {
    let h = remote_ws(3);
    h.bit("tag");
    h.bit("export");
    h.bit("tag --unmodified --ver 0.0.2 -m tag-message");
    h
}

/// tag on Harmony › should not show the component as modified
#[test]
fn unmodified_retag_is_not_modified() {
    let h = tagged_twice();
    let s = h.status();
    assert!(
        s["modifiedComponents"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{s}"
    );
}

/// tag on Harmony › should not show the dependency with an older version
#[test]
fn show_names_the_dependency_at_the_new_version() {
    let h = tagged_twice();
    let show = h.json("show comp1");
    let text = show.to_string();
    assert!(text.contains(&format!("{R}/comp2@0.0.2")), "{show}");
    assert!(!text.contains(&format!("{R}/comp2@0.0.1")), "{show}");
}

// ---------------------------------------------------------------- soft tag

fn soft_tagged() -> Helper {
    let h = remote_ws(3);
    h.bit("tag --soft");
    h
}

/// soft tag › should add a property of nextVersion in .bitmap file
/// + bit status should show the new components as soft tagged
#[test]
fn soft_tag_records_next_version() {
    let h = soft_tagged();
    for (k, c) in bitmap_components(&h) {
        assert_eq!(c["nextVersion"]["version"], "patch", "{k}: {c}");
    }
    assert!(
        status_has(&h, "softTaggedComponents", &format!("{R}/comp1")),
        "{}",
        h.status()
    );
}

/// soft tag › tagging with --persist flag › should tag and remove the nextVersion property in .bitmap file
/// + bit status should not show as soft-tagged
#[test]
fn persist_tags_and_drops_next_version() {
    let h = soft_tagged();
    h.bit("tag --persist");
    for (k, c) in bitmap_components(&h) {
        assert!(c.get("nextVersion").is_none(), "{k}: {c}");
        assert_eq!(c["version"], "0.0.1", "{k}: {c}");
    }
    let s = h.status();
    assert!(
        s["softTaggedComponents"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{s}"
    );
}

/// soft tag › tagging with --persist flag › modify a component that has dependents and soft-tag it › should save
/// the nextVersion data into potential auto-tag bitmap entries
#[test]
fn soft_tag_records_auto_tag_dependents() {
    let h = soft_tagged();
    h.bit("tag --persist");
    append(&h, "comp3/index.js", "\n");
    h.bit("tag --soft comp3");
    let b = h.bitmap();
    assert!(b["comp2"].get("nextVersion").is_some(), "{b}");
    assert!(b["comp1"].get("nextVersion").is_some(), "{b}");
}

/// soft tag › soft tag with specific version and message › should save the version and the message into the
/// .bitmap file
#[test]
fn soft_tag_with_version_and_message() {
    let h = soft_tagged();
    h.bit("tag --persist");
    append(&h, "comp3/index.js", "\n");
    h.bit("tag --soft comp3");
    h.bit(r#"tag --soft --ver 2.0.0 --unmodified -m "my custom message""#);
    for (k, c) in bitmap_components(&h) {
        assert_eq!(c["nextVersion"]["version"], "2.0.0", "{k}: {c}");
        let msg = c["nextVersion"]["message"].as_str().unwrap_or_default();
        assert!(
            msg.contains("bump dependencies versions") || msg.contains("my custom message"),
            "{k}: {c}"
        );
    }
}

/// soft tag › soft tag with specific version attached to a component-id: a fresh workspace, comp1 soft-tagged @0.0.5.
fn soft_tag_comp_at_version() -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, R, 1, "");
    h.bit("tag --soft comp1@0.0.5");
    h
}

/// soft tag › soft tag with specific version attached to a component-id › should save the version into the .bitmap
/// file
#[test]
fn soft_tag_with_an_id_version() {
    let h = soft_tag_comp_at_version();
    assert_eq!(
        h.bitmap()["comp1"]["nextVersion"]["version"],
        "0.0.5",
        "{}",
        h.bitmap()
    );
}

/// soft tag › soft tag after soft tag › should show the output according to the new soft-tag
/// + should save the version and the message into the .bitmap file
#[test]
fn soft_tag_after_soft_tag_replaces_it() {
    let h = soft_tag_comp_at_version();
    h.bit("tag --soft --ver 2.0.0");
    let out = h.bit("tag --soft --ver 3.0.0");
    assert!(out.contains("3.0.0") && !out.contains("2.0.0"), "{out}");
    for (k, c) in bitmap_components(&h) {
        assert_eq!(c["nextVersion"]["version"], "3.0.0", "{k}: {c}");
    }
}

/// soft tag › untag › should remove the nextVersion from the .bitmap file
#[test]
fn reset_soft_drops_next_version() {
    let h = soft_tag_comp_at_version();
    h.bit("tag --soft --ver 3.0.0");
    h.bit("reset --all --soft");
    for (k, c) in bitmap_components(&h) {
        assert!(c.get("nextVersion").is_none(), "{k}: {c}");
    }
}

// ---------------------------------------------------------------- tag scope

fn tag_scope_ws() -> Helper {
    let h = remote_ws(3);
    h.bit("tag comp3@0.0.3");
    h.bit("tag comp2@0.0.2");
    h.bit("tag comp1@0.0.1");
    h
}

/// tag scope › without version › should bump each component by patch
#[test]
fn unmodified_tag_bumps_each_by_patch() {
    let h = tag_scope_ws();
    h.bit("tag --unmodified");
    assert_eq!(bm_version(&h, "comp1"), "0.0.2");
    assert_eq!(bm_version(&h, "comp2"), "0.0.3");
    assert_eq!(bm_version(&h, "comp3"), "0.0.4");
}

/// tag scope › without version and --minor flag › should bump each component by patch (minor)
#[test]
fn unmodified_minor_tag_bumps_each_by_minor() {
    let h = tag_scope_ws();
    h.bit("tag --unmodified --minor");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "0.1.0", "{c}");
    }
}

// ---------------------------------------------------------------- modified one component, the rest auto-tag pending

fn auto_tag_pending() -> Helper {
    let h = remote_ws(3);
    h.bit("tag");
    append(&h, "comp3/index.js", "\n");
    h
}

/// modified one component, the rest are auto-tag pending › tag with specific version › should set the specified
/// version to the modified component and bumped by patch the auto-tagged
/// + tag with --scope flag › should set all components versions to the scope flag
#[test]
fn ver_goes_to_the_modified_and_patch_to_auto_tagged() {
    let h = auto_tag_pending();
    h.bit("tag --ver 1.0.0");
    assert_eq!(bm_version(&h, "comp3"), "1.0.0");
    assert_eq!(bm_version(&h, "comp1"), "0.0.2");
    assert_eq!(bm_version(&h, "comp2"), "0.0.2");
    append(&h, "comp3/index.js", "\n");
    h.bit("tag --unmodified --ver 2.0.0");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "2.0.0", "{c}");
    }
}

/// modified one component, the rest are auto-tag pending › auto-tag with pre-release › should auto-tag dependents
/// according to the pre-release version
#[test]
fn auto_tag_follows_the_prerelease() {
    let h = auto_tag_pending();
    h.bit("tag comp3 --unmodified --increment prerelease --prerelease-id dev");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(
            bm_version(&h, c),
            "0.0.2-dev.0",
            "{c}: 3 tagged, the dependents auto-tagged"
        );
    }
}

/// modified one component, the rest are auto-tag pending › with --auto-tag-increment › should bump the auto-tagged
/// dependents by the given level rather than by patch
#[test]
fn auto_tag_increment_major() {
    let h = auto_tag_pending();
    h.bit("tag --major --auto-tag-increment major");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "1.0.0", "{c}");
    }
}

/// modified one component, the rest are auto-tag pending › with --auto-tag-increment different than the modified
/// level › should bump the modified and the auto-tagged by their own levels
#[test]
fn auto_tag_increment_minor_with_major() {
    let h = auto_tag_pending();
    h.bit("tag --major --auto-tag-increment minor");
    assert_eq!(bm_version(&h, "comp3"), "1.0.0");
    assert_eq!(bm_version(&h, "comp2"), "0.1.0");
    assert_eq!(bm_version(&h, "comp1"), "0.1.0");
}

/// modified one component, the rest are auto-tag pending › --auto-tag-increment along with --skip-auto-tag › should
/// throw an error
#[test]
fn auto_tag_increment_with_skip_auto_tag_fails() {
    let h = auto_tag_pending();
    h.fails("tag --auto-tag-increment major --skip-auto-tag");
    assert_eq!(bm_version(&h, "comp3"), "0.0.1", "nothing tagged");
}

/// modified one component, the rest are auto-tag pending › --auto-tag-increment with a pre-release level and
/// --prerelease-id › should use the prerelease identifier for the auto-tagged dependents
#[test]
fn auto_tag_increment_prerelease() {
    let h = auto_tag_pending();
    h.bit("tag --major --auto-tag-increment prerelease --prerelease-id dev");
    assert_eq!(bm_version(&h, "comp3"), "1.0.0");
    assert_eq!(bm_version(&h, "comp2"), "0.0.2-dev.0");
    assert_eq!(bm_version(&h, "comp1"), "0.0.2-dev.0");
}

// ---------------------------------------------------------------- using --increment-by

fn after_first_tag() -> Helper {
    let h = remote_ws(3);
    h.bit("tag");
    h
}

/// using --incremented-by flag › increment the default (patch)
#[test]
fn increment_by_patch() {
    let h = after_first_tag();
    populate_with(&h, R, 3, "v2-patch");
    h.bit("tag --increment-by 4");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "0.0.5", "{c}");
    }
}

/// using --incremented-by flag › increment the default (minor)
#[test]
fn increment_by_minor() {
    let h = after_first_tag();
    populate_with(&h, R, 3, "v2-minor");
    h.bit("tag --minor --increment-by 2");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "0.2.0", "{c}");
    }
}

/// using --incremented-by flag › auto-tag
#[test]
fn increment_by_applies_to_auto_tagged() {
    let h = after_first_tag();
    append(&h, "comp3/index.js", "\n");
    h.bit("tag --increment-by 3");
    for c in ["comp1", "comp2", "comp3"] {
        assert_eq!(bm_version(&h, c), "0.0.4", "{c}");
    }
}

// ---------------------------------------------------------------- pre-release

/// tag pre-release › should tag all components according to the pre-release version
/// + increment pre-release › should use the last pre-release identifier and increment it
#[test]
fn prerelease_then_increment_prerelease() {
    let h = remote_ws(3);
    h.bit("tag --increment prerelease --prerelease-id dev");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1-dev.0");
    populate_with(&h, R, 3, "v2");
    h.bit("tag --increment prerelease");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1-dev.1");
}

/// invalid --auto-tag-increment level › should throw an error
#[test]
fn invalid_auto_tag_increment_fails() {
    let h = remote_ws(1);
    h.bit("tag");
    h.fails("tag --unmodified --auto-tag-increment nope");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1");
}

/// invalid pre-release after normal tag › should throw an error + should not create a new version
#[test]
fn invalid_prerelease_fails_without_a_version() {
    let h = remote_ws(1);
    h.bit("tag");
    h.fails(r#"tag --unmodified --pre-release "h?h""#);
    let comp = cat_component(&h, &format!("{R}/comp1"));
    assert_eq!(comp["head"], comp["versions"]["0.0.1"], "{comp}");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1");
}

/// invalid pre-release after normal tag › should update package.json on the workspace with the new tag
#[test]
fn tag_updates_the_workspace_package_json() {
    let h = remote_ws(1);
    h.bit("tag");
    let pj: Value =
        serde_json::from_str(&h.read(&format!("node_modules/@{R}/comp1/package.json"))).unwrap();
    assert_eq!(pj["version"], "0.0.1", "{pj}");
    assert_eq!(pj["componentId"]["version"], "0.0.1", "{pj}");
}

/// soft-tag pre-release › should save the pre-release name in the .bitmap file
/// + persist the soft-tag › should use the data in the .bitmap file and tag as a pre-release version
#[test]
fn soft_prerelease_then_persist() {
    let h = remote_ws(3);
    h.bit("tag --soft --pre-release dev");
    let b = h.bitmap();
    assert_eq!(b["comp1"]["nextVersion"]["version"], "prerelease", "{b}");
    assert_eq!(b["comp1"]["nextVersion"]["preRelease"], "dev", "{b}");
    h.bit("tag --persist");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1-dev.0");
}

/// soft tag --minor with auto-tag › should not bump the auto-tagged with minor but with patch
#[test]
fn soft_minor_auto_tagged_get_patch() {
    let h = remote_ws(3);
    h.bit("tag");
    append(&h, "comp2/index.js", "\n");
    h.bit("tag --soft --minor");
    let b = h.bitmap();
    assert_eq!(b["comp2"]["nextVersion"]["version"], "minor", "{b}");
    assert_eq!(b["comp1"]["nextVersion"]["version"], "patch", "{b}");
}

/// tagging a snapped component by specifying the id › should tag successfully without needing to add --unmodified
#[test]
fn tag_a_snapped_component_by_id() {
    let h = remote_ws(1);
    h.bit("snap");
    h.bit("tag comp1");
    assert_eq!(bm_version(&h, "comp1"), "0.0.1");
}

/// tag with versions file › should tag components according to the versions file
/// + should show correct output with versions from file (the staged versions)
#[test]
fn versions_file_with_default() {
    let h = remote_ws(3);
    h.write(
        "versions.txt",
        &format!("# Default version for unspecified components\nDEFAULT: minor\n\n# Component-specific versions\n{R}/comp1: 2.0.0\n{R}/comp3: 1.5.0"),
    );
    h.bit("tag --versions-file versions.txt");
    assert_eq!(bm_version(&h, "comp1"), "2.0.0");
    assert_eq!(bm_version(&h, "comp2"), "0.1.0");
    assert_eq!(bm_version(&h, "comp3"), "1.5.0");
    let staged = h.status()["stagedComponents"].to_string();
    for want in ["comp1", "comp2", "comp3"] {
        assert!(staged.contains(want), "{staged}");
    }
    for (c, v) in [("comp1", "2.0.0"), ("comp2", "0.1.0"), ("comp3", "1.5.0")] {
        assert_eq!(
            cat_component(&h, &format!("{R}/{c}"))["versions"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![v],
            "{c}"
        );
    }
}

// ---------------------------------------------------------------- detached heads

/// maintain two main branches 1.x and 2.x, tagging the older branch 1.x with a patch.
fn two_branches() -> (Helper, String) {
    let h = remote_ws(1);
    h.bit("tag --ver 1.0.0");
    populate_with(&h, R, 1, "version2");
    h.bit("tag --ver 2.0.0");
    let head = cat_component(&h, "comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit("export");
    h.bit("checkout 1.0.0 comp1 -x");
    populate_with(&h, R, 1, "version101");
    h.bit("tag --ver 1.0.1 --detach-head");
    h.bit("export");
    (h, head)
}

/// maintain two main branches … › should keep the head as 2.x and not change it to 1.0.1
/// + should update the .bitmap according to the patch version and not the head
/// + importing the component to a new workspace › should import the latest: 2.x and not the patch 1.01
#[test]
fn detach_head_patches_an_older_branch() {
    let (h, head) = two_branches();
    assert_eq!(cat_component(&h, "comp1")["head"], head.as_str());
    assert_eq!(bm_version(&h, "comp1"), "1.0.1");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(bm_version(&b, "comp1"), "2.0.0");
}

/// export with detached-head when head was not exported yet: 0.0.1 exported, 2.0.0 local, back at 0.0.1, a
/// detached 2.0.1, exported.
fn detached_unexported_head() -> (Helper, String, String) {
    let h = remote_ws(1);
    let id = format!("{R}/comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --ver 2.0.0 --unmodified");
    let v200 = cat_component(&h, &id)["versions"]["2.0.0"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit("checkout 0.0.1 --all -x");
    h.bit("tag --unmodified --detach-head");
    let v201 = cat_component(&h, &id)["versions"]["2.0.1"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    h.bit("export");
    (h, v200, v201)
}

/// export with detached-head when head was not exported yet › should have exported both head (2.0.0) and
/// detached-head (2.0.1) to the remote + the version objects for 2.0.0 and 2.0.1 on the remote
/// + importing the component to a new workspace › should successfully import + have 2.0.0 + its version object
#[test]
fn export_detached_head_with_unexported_head() {
    let (h, v200, v201) = detached_unexported_head();
    let id = format!("{R}/comp1");
    let remote = cat_remote_component(&h, &id);
    assert!(remote["versions"].get("2.0.0").is_some(), "{remote}");
    assert!(remote["versions"].get("2.0.1").is_some(), "{remote}");
    assert!(remote_has_object(&h, &v200));
    assert!(remote_has_object(&h, &v201));
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {id} -x"));
    assert!(cat_component(&b, &id)["versions"].get("2.0.0").is_some());
    b.bit(&format!("cat-object {v200}"));
}

/// export with detached-head when head and its parent were not exported yet: 2.0.0, a snap and 2.0.1 local, then a
/// detached 2.0.2 from 0.0.1.
#[test]
fn export_detached_head_with_unexported_head_and_parent() {
    let h = remote_ws(1);
    let id = format!("{R}/comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --ver 2.0.0 --unmodified");
    let v200 = cat_component(&h, &id)["versions"]["2.0.0"]
        .as_str()
        .unwrap()
        .to_string();
    // bitx snap has no --unmodified: a file change stands in for it
    append(&h, "comp1/index.js", "\n");
    h.bit("snap");
    let snap = cat_component(&h, &id)["head"].as_str().unwrap().to_string();
    h.bit("tag --ver 2.0.1 --unmodified");
    let v201 = cat_component(&h, &id)["versions"]["2.0.1"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit("checkout 0.0.1 --all -x");
    h.bit("tag --unmodified --detach-head");
    let v202 = cat_component(&h, &id)["versions"]["2.0.2"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    h.bit("export");
    // should have exported all versions: 2.0.0, snap, 2.0.1 (head), and 2.0.2 (detached-head)
    let remote = cat_remote_component(&h, &id);
    for v in ["2.0.0", "2.0.1", "2.0.2"] {
        assert!(remote["versions"].get(v).is_some(), "{v}: {remote}");
    }
    assert_eq!(remote["head"], v201.as_str());
    // the version objects for 2.0.0, the snap, 2.0.1 and 2.0.2 on the remote
    for hash in [&v200, &snap, &v201, &v202] {
        assert!(remote_has_object(&h, hash), "{hash}");
    }
    // importing the component to a new workspace
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {id} -x"));
    let comp = cat_component(&b, &id);
    for v in ["2.0.0", "2.0.1", "2.0.2"] {
        assert!(comp["versions"].get(v).is_some(), "{v}: {comp}");
    }
    b.bit(&format!("cat-object {v201}"));
    b.bit(&format!("import {id}@{snap} -x --override"));
}

/// export with --detach-head after merging a lane › should have exported the unexported main head (2.0.0) + its
/// version object + the lane snaps on the remote
#[test]
fn export_after_a_detached_lane_merge() {
    let h = remote_ws(1);
    let id = format!("{R}/comp1");
    h.bit("tag --ver 1.0.0");
    h.bit("export");
    h.bit("lane create dev");
    // bitx snap has no --unmodified: a file change stands in for it
    append(&h, "comp1/index.js", "\n");
    h.bit("snap");
    let first = head_of_lane(&h, "dev", "comp1");
    // bitx snap has no --unmodified: a file change stands in for it
    append(&h, "comp1/index.js", "\n");
    h.bit("snap");
    let lane_head = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("tag --unmodified --ver 2.0.0");
    let main_head = cat_component(&h, "comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    h.bit(&format!("lane merge {R}/dev --detach-head -x"));
    h.bit("export");
    assert!(cat_remote_component(&h, &id)["versions"]
        .get("2.0.0")
        .is_some());
    for hash in [&main_head, &first, &lane_head] {
        assert!(remote_has_object(&h, hash), "{hash}");
    }
}

/// `getHeadOfLane`: the head of `name` on the local lane `lane`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let lane_obj = h.json(&format!("lane show {lane}"));
    lane_obj["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id == name || id.ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {lane_obj}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}
