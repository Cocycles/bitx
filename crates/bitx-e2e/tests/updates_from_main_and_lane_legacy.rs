//! Updates from main and lane (e2e/harmony/updates-from-main-and-lane.e2e.ts): a workspace on a lane whose lane
//! moved (comp1) and whose main moved (comp2) remotely: `status` shows the lane's update as outdated and main's only
//! with `--lanes`; `checkout head` updates only the lane's components; `lane merge main --include-non-lane-comps`
//! takes main's updates of workspace components that aren't on the lane.
//!
//! Translation notes:
//! - `cloneWorkspace()` / `getClonedWorkspace()`: a copy of the workspace directory, put back in place.
//! - `checkoutHead` "output has comp1, not comp2": the state - comp1's `.bitmap` version is the lane's new head,
//!   comp2 stays on 0.0.1 (main's 0.0.2 isn't checked out).
//! - `mergeLaneWithoutBuild('main', …)` "Total Merged: 2": comp2's new main version is in the workspace and
//!   `pendingUpdatesFromMain` is empty.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

fn cp(from: &std::path::Path, to: &std::path::Path) {
    let _ = std::fs::remove_dir_all(to);
    assert!(Command::new(posix_tool("cp"))
        .arg("-R")
        .arg(from)
        .arg(to)
        .status()
        .unwrap()
        .success());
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

/// The fixture, and comp1's head on the lane (the remote's, after the second snap).
fn fixture() -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified");
    h.bit("export");
    let clone = h.root.join("ws-clone");
    cp(&h.ws, &clone);

    h.bit("snap comp1 --unmodified");
    let lane_head = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("tag comp2 --unmodified");
    h.bit("export");

    std::fs::remove_dir_all(&h.ws).unwrap();
    cp(&clone, &h.ws);
    h.bit("import");
    (h, lane_head)
}

fn find<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v.as_array()?
        .iter()
        .find(|c| c["id"].as_str().is_some_and(|i| i.contains(name)))
}

/// updates are available from both main and lane › by default should only show updates from the current lane
#[test]
fn by_default_only_updates_from_the_current_lane() {
    let (h, _) = fixture();
    let s = h.status();
    assert_eq!(len(&s["outdatedComponents"]), 1, "{s}");
    assert!(
        s["outdatedComponents"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .contains("comp1"),
        "{s}"
    );
    assert_eq!(len(&s["pendingUpdatesFromMain"]), 0, "{s}");
}

/// updates are available from both main and lane › with --lanes flag, should show updates from main
#[test]
fn with_lanes_also_updates_from_main() {
    let (h, _) = fixture();
    let s = h.json("status --lanes");
    assert_eq!(len(&s["outdatedComponents"]), 1, "{s}");
    assert!(
        s["outdatedComponents"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .contains("comp1"),
        "{s}"
    );
    assert_eq!(len(&s["pendingUpdatesFromMain"]), 2, "{s}");
}

/// updates are available from both main and lane › should show only one snap pending for comp2
#[test]
fn one_snap_pending_from_main_for_comp2() {
    let (h, _) = fixture();
    let s = h.json("status --lanes");
    let comp2 =
        find(&s["pendingUpdatesFromMain"], "comp2").unwrap_or_else(|| panic!("no comp2: {s}"));
    assert_eq!(
        len(&comp2["divergeData"]["snapsOnTargetOnly"]),
        1,
        "{comp2}"
    );
}

/// updates are available from both main and lane › bit checkout head › should update only components from the
/// current lane
#[test]
fn checkout_head_updates_only_lane_components() {
    let (h, lane_head) = fixture();
    h.bit("checkout head --skip-dependency-installation");
    let map = h.bitmap();
    assert_eq!(map["comp1"]["version"], lane_head, "{map}");
    assert_eq!(map["comp2"]["version"], "0.0.1", "{map}");
}

/// updates are available from both main and lane › bit lane merge main › should update not only components belong
/// to the main but also components that are available on the workspace and have updates from main
#[test]
fn lane_merge_main_includes_non_lane_components() {
    let (h, _) = fixture();
    h.bit("checkout head --skip-dependency-installation");
    h.bit("lane merge main --skip-dependency-installation --no-auto-snap --include-non-lane-comps");
    let s = h.json("status --lanes");
    assert_eq!(len(&s["pendingUpdatesFromMain"]), 0, "{s}");
}
