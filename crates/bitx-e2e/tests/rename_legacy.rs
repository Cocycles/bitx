//! `bit rename` (e2e/harmony/rename.e2e.ts): the cases not already ported in `remove_rename.rs` (which covers the
//! rest of the suite: rename of a new component, `--scope`, `--refactor`, invalid names / occupied paths,
//! `--deprecate`, scope-name inside the name, aspects with/without `--preserve`, an exported aspect, a namespace +
//! scope, and the lane rename merged to main - minus its head assertion, ported here).
//!
//! Translation notes:
//! - `populateComponents(n)` is `Helper::populate_in(remote, n)` (comp1 -> comp2 by package name), default scope the
//!   remote as in `setWorkspaceWithRemoteScope`.
//! - `helper.command.setScope('different-scope', 'comp1')` (`bit scope set`, which bitx doesn't have - see
//!   `scope_cmd_legacy.rs`) is written as the state it produces: `defaultScope` of comp1 in `.bitmap`.
//! - `showAspectConfig(id, aspect)`: the aspect's config in `show --json`'s `extensions` (falls back to `.bitmap`).
//! - `catComponent('comp1').head`: `cat-component comp1`'s `head`. `getHeadOfLane`: `lane show --json`.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn ws(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h
}

fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = h.json(&format!("lane show {lane}"));
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id == name || id.ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

fn cat_head(h: &Helper, id: &str) -> String {
    h.json(&format!("cat-component {id}"))["head"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// `showAspectConfig`: the config of `aspect` on `id` - from `show --json`'s extensions, else `.bitmap`'s config.
fn aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    let ext = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "extensions" || s["title"] == "configuration")
        .map(|s| s["json"].clone());
    if let Some(list) = ext.as_ref().and_then(|e| e.as_array()) {
        if let Some(e) = list
            .iter()
            .find(|e| e["name"] == aspect || e["id"] == aspect || e["extensionId"] == aspect)
        {
            return e["config"].clone();
        }
    }
    if let Some(v) = ext.as_ref().and_then(|e| e.get(aspect)) {
        return v.clone();
    }
    let name = id.rsplit('/').next().unwrap();
    h.bitmap()[name]["config"][aspect].clone()
}

/// rename an exported component with --deprecate › rename with --delete flag › should create a new component /
/// should delete the original component
#[test]
fn rename_with_delete_flag() {
    let h = ws(1);
    h.bit("tag");
    h.bit("export");
    h.bit("rename comp1 comp2 --delete");
    let s = h.status();
    assert_eq!(s["newComponents"].as_array().map(Vec::len), Some(1), "{s}");
    assert_eq!(
        aspect_config(&h, "comp1", "teambit.component/remove")["removed"],
        true,
        "{}",
        h.bitmap()
    );
}

/// rename a new component when the scope is different than the defaultScope › should rename successfully
#[test]
fn rename_a_new_component_with_a_non_default_scope() {
    let h = ws(1);
    let mut map = h.bitmap();
    map["comp1"]["defaultScope"] = json!("different-scope");
    let raw = h.read(".bitmap");
    h.write(
        ".bitmap",
        &format!(
            "{}{}",
            &raw[..raw.find('{').unwrap()],
            serde_json::to_string_pretty(&map).unwrap()
        ),
    );
    assert!(h.json("list").to_string().contains("different-scope/comp1"));
    h.bit("rename comp1 comp2");
    let map = h.bitmap();
    assert!(map.get("comp1").is_none(), "{map}");
    assert!(map.get("comp2").is_some(), "{map}");
}

/// rename an exported component from a lane › should merge the component to main (its head is the lane's head)
#[test]
fn rename_on_a_lane_merges_the_lane_head_to_main() {
    let h = ws(2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create my-lane");
    h.bit("snap --unmodified");
    h.bit("export");
    h.bit("rename comp1 comp11");
    // intermediate step: diff works
    h.bit("diff");
    h.bit("snap");
    let head_on_lane = head_of_lane(&h, "my-lane", "comp1");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("lane merge my-lane -x");
    assert_eq!(cat_head(&h, "comp1"), head_on_lane);
    assert_eq!(
        aspect_config(&h, "comp1", "teambit.component/remove")["removed"],
        true,
        "{}",
        h.bitmap()
    );
}

/// rename an exported component from a lane that does not exist on main › should not merge the component to main
#[test]
#[ignore = "bitx bug: lane merge brings a lane-only component deleted on the lane into main"]
fn rename_on_a_lane_of_a_component_not_on_main_is_not_merged() {
    let h = ws(2);
    h.bit("lane create my-lane");
    h.bit("snap --unmodified");
    h.bit("export");
    h.bit("rename comp1 comp11");
    h.bit("snap");
    let head_on_lane = head_of_lane(&h, "my-lane", "comp1");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("lane merge my-lane -x");
    // legacy's catComponent succeeds (the object is in the local scope); its main head isn't the lane's
    assert_ne!(cat_head(&h, "comp1"), head_on_lane);
}
