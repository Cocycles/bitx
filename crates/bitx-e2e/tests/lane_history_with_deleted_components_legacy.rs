//! Lane history with deleted components (e2e/harmony/lanes/lane-history-with-deleted-components.e2e.ts): a lane whose
//! comp1 and comp2 were soft-deleted with `bit delete --lane`; `lane checkout` to the history entry before the
//! deletion restores them, `lane revert` leaves them deleted unless `--restore-deleted-components`; a mixed revert
//! (comp3 modified, comp1/comp2 deleted) keeps comp3's version but restores its files.
//! Assertions are on state: `list --json`, `.bitmap`, files.
//!
//! Translation notes: `laneHistoryParsed()` is `lane history --json`; its last entry's `id` is the entry before the
//! deletion. `softRemoveOnLane(id)` is `delete <id> --silent --lane`. Lane checkout/revert pass `-x`.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::path::PathBuf;

fn last_history_id(h: &Helper) -> String {
    let hist = h.json("lane history");
    let arr = hist
        .as_array()
        .unwrap_or_else(|| panic!("lane history --json: {hist}"));
    arr.last().unwrap()["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no id: {hist}"))
        .to_string()
}

fn list_has_all_three(h: &Helper) {
    let list = h.json("list");
    assert_eq!(len(&list), 3, "{list}");
    for name in ["comp1", "comp2", "comp3"] {
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"].as_str().unwrap().contains(name)),
            "{name} should be restored: {list}"
        );
    }
}

struct Deleted {
    h: Helper,
    history_before_delete: String,
    after_delete: PathBuf,
}

/// a lane where two of three components were deleted with bit delete --lane
fn deleted() -> Deleted {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("lane create dev");
    h.bit("snap -m \"add three components\"");
    h.bit("export");
    let history_before_delete = last_history_id(&h);
    h.bit("delete comp1 --silent --lane");
    h.bit("delete comp2 --silent --lane");
    h.bit("snap --unmodified -m \"delete comp1 and comp2\"");
    h.bit("export");
    assert_eq!(
        len(&h.json("list")),
        1,
        "only comp3 is left: {}",
        h.json("list")
    );
    let after_delete = snapshot(&h, "after-delete");
    Deleted {
        h,
        history_before_delete,
        after_delete,
    }
}

/// … › bit lane checkout to the entry before the deletion › should checkout without errors about missing components
#[test]
fn lane_checkout_has_no_missing_component_errors() {
    let d = deleted();
    restore(&d.h, &d.after_delete);
    let r =
        d.h.run(&format!("lane checkout {} -x", d.history_before_delete));
    assert!(!r.out.contains("cannot find component"), "{}", r.out);
    assert!(r.ok, "{}", r.out);
}

/// … › bit lane checkout to the entry before the deletion › should restore all deleted components
#[test]
fn lane_checkout_restores_all_deleted_components() {
    let d = deleted();
    restore(&d.h, &d.after_delete);
    d.h.bit(&format!("lane checkout {} -x", d.history_before_delete));
    list_has_all_three(&d.h);
}

/// … › bit lane revert to that entry, without --restore-deleted-components › should not throw
#[test]
fn lane_revert_without_restore_deleted_does_not_throw() {
    let d = deleted();
    restore(&d.h, &d.after_delete);
    d.h.bit(&format!("lane revert {} -x", d.history_before_delete));
}

/// … › bit lane revert to that entry, with --restore-deleted-components › should restore the deleted components
#[test]
fn lane_revert_with_restore_deleted_restores_them() {
    let d = deleted();
    restore(&d.h, &d.after_delete);
    d.h.bit(&format!(
        "lane revert {} --restore-deleted-components -x",
        d.history_before_delete
    ));
    list_has_all_three(&d.h);
}

/// reverting with a mixed scenario: one component modified, two deleted › should keep modified component version in
/// bitmap but restore its files
#[test]
fn mixed_revert_keeps_modified_version_and_restores_files() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("lane create dev");
    h.bit("snap -m \"add three components\"");
    h.bit("export");
    let history_before = last_history_id(&h);
    let list = h.json("list");
    let comp3_before = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str().unwrap().contains("comp3"))
        .unwrap()["currentVersion"]
        .as_str()
        .unwrap()
        .to_string();

    h.write("comp3/index.js", "console.log(\"modified\");");
    h.bit("snap -m \"modify comp3\"");
    h.bit("delete comp1 --silent --lane");
    h.bit("delete comp2 --silent --lane");
    h.bit("snap --unmodified -m \"delete comp1 and comp2\"");
    h.bit("export");

    let list = h.json("list");
    let comp3_after_mod = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str().unwrap().contains("comp3"))
        .expect("comp3 before revert")["currentVersion"]
        .as_str()
        .unwrap()
        .to_string();
    let bitmap_version_before = h.bitmap()["comp3"]["version"].clone();

    h.bit(&format!(
        "lane revert {history_before} --restore-deleted-components -x"
    ));

    let list = h.json("list");
    assert_eq!(len(&list), 3, "{list}");
    let comp3 = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str().unwrap().contains("comp3"))
        .unwrap();
    assert_eq!(comp3["currentVersion"], comp3_after_mod.as_str(), "{list}");
    assert_ne!(comp3["currentVersion"], comp3_before.as_str(), "{list}");
    let bitmap_version_after = h.bitmap()["comp3"]["version"].clone();
    assert_eq!(bitmap_version_after, bitmap_version_before);
    assert_eq!(bitmap_version_after, comp3_after_mod.as_str());
    for name in ["comp1", "comp2"] {
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"].as_str().unwrap().contains(name)),
            "{name}: {list}"
        );
    }
    assert!(
        !h.read("comp3/index.js").contains("modified"),
        "{}",
        h.read("comp3/index.js")
    );
}
