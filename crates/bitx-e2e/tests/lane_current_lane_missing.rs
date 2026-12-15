//! The current lane .bitmap names but the local scope doesn't have (a workspace cloned or pulled through git, a local
//! scope that lost the lane): every command that loads the workspace fetches it from its remote first, as legacy's
//! Workspace.importCurrentLaneIfMissing does on each command's start (workspace.main.runtime registerOnStart, before
//! the command runs; mini-status and doctor, which don't load aspects, don't). An exported lane the remote can't give
//! fails the command (legacy getCurrentRemoteLane throws); one never exported may be a local lane whose object is
//! gone: the command goes on.

use crate::common;

use common::*;
use std::fs;
use std::path::Path;

const R: &str = "remote-scope";

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let to = dst.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            fs::copy(e.path(), to).unwrap();
        }
    }
}

/// `cat-lane` (which doesn't load the workspace, so nothing is fetched): the local Lane object, if any.
fn local_lane(h: &Helper, lane: &str) -> Option<Value> {
    let r = h.run(&format!("cat-lane {lane}"));
    r.ok.then(|| serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap())
}

fn head_on_lane(lane: &Value, name: &str) -> String {
    lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on the lane: {lane}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// comp1 and comp2 tagged and exported on main, then lane dev with a snap of comp1, exported. Returns the case and
/// a second workspace that has the first one's files and .bitmap (on lane dev) over a fresh local scope: the
/// workspace a `git clone` gives.
fn cloned_through_git() -> (Helper, Helper, String) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", "const comp2 = require('@remote-scope/comp2');\nmodule.exports = () => 'comp1 v2 and ' + comp2();");
    h.bit("snap");
    h.bit("export");
    settle_all();
    let lane_head = head_on_lane(&local_lane(&h, "dev").expect("h has lane dev"), "comp1");
    let w = h.another_workspace("ws2", R);
    for c in ["comp1", "comp2"] {
        copy_dir(&h.path(c), &w.path(c));
    }
    fs::copy(h.path(".bitmap"), w.path(".bitmap")).unwrap();
    assert!(
        local_lane(&w, "dev").is_none(),
        "the clone's fresh scope has no lane dev yet"
    );
    (h, w, lane_head)
}

/// `lane merge main` on a lane the local scope lacks: the lane is fetched first, then merged (it failed with "lane
/// remote-scope/dev isn't in the local scope").
#[test]
fn lane_merge_fetches_the_missing_current_lane() {
    let (_h, w, lane_head) = cloned_through_git();
    let out = w.bit("lane merge main");
    assert!(!out.contains("isn't in the local scope"), "{out}");
    let lane = local_lane(&w, "dev").expect("lane dev fetched into the local scope");
    assert_eq!(head_on_lane(&lane, "comp1"), lane_head, "{lane}");
}

/// `lane show` (no name: the current lane) and `lane list` show the fetched lane.
#[test]
fn lane_show_and_list_fetch_the_missing_current_lane() {
    let (_h, w, lane_head) = cloned_through_git();
    let show = w.json("lane show");
    assert_eq!(show["id"]["name"], "dev", "{show}");
    assert!(
        show["components"].to_string().contains(&lane_head),
        "{show}"
    );
    let list = w.json("lane list");
    assert_eq!(list["currentLane"], "dev", "{list}");
    assert!(
        list["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["name"] == "dev"),
        "{list}"
    );
}

/// `status` on the fetched lane: comp1 is at its lane snap, not modified, not pending import.
#[test]
fn status_fetches_the_missing_current_lane() {
    let (_h, w, _) = cloned_through_git();
    let s = w.status();
    assert!(
        local_lane(&w, "dev").is_some(),
        "lane dev fetched by status"
    );
    assert_eq!(
        s["modifiedComponents"].as_array().map_or(0, Vec::len),
        0,
        "{s}"
    );
    assert_eq!(s["newComponents"].as_array().map_or(0, Vec::len), 0, "{s}");
}

/// A snap on the fetched lane goes on the lane: the local lane moves to the new snap, and its parent is the lane's
/// previous head. comp2, on main only, isn't fetched with the lane: the snap asks for `import` first, as legacy's
/// (2.2.164 on the same workspace: "your workspace has outdated objects … (specifically: remote-scope/comp2@0.0.1)").
#[test]
fn snap_on_the_missing_current_lane_snaps_on_the_lane() {
    let (_h, w, lane_head) = cloned_through_git();
    w.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    let out = w.fails("snap");
    assert!(
        out.contains("your workspace has outdated objects")
            && out.contains("remote-scope/comp2@0.0.1"),
        "{out}"
    );
    w.bit("import");
    w.bit("snap");
    let lane = local_lane(&w, "dev").expect("lane dev");
    let head = head_on_lane(&lane, "comp1");
    assert_ne!(head, lane_head, "{lane}");
    let v: Value = serde_json::from_str(&w.bit(&format!("cat-object {head}"))).unwrap();
    assert_eq!(v["parents"][0], lane_head.as_str(), "{v}");
}

/// `checkout head` and `switch` to the current lane keep working: nothing to do, the lane already fetched.
#[test]
fn checkout_head_on_the_missing_current_lane() {
    let (_h, w, _) = cloned_through_git();
    w.bit("checkout head -x");
    assert!(local_lane(&w, "dev").is_some());
}

/// An exported lane its remote doesn't have: the command fails, saying which lane it couldn't get.
#[test]
fn an_exported_lane_the_remote_lacks_fails_the_command() {
    let (_h, w, _) = cloned_through_git();
    let bm = w
        .read(".bitmap")
        .replace("\"name\": \"dev\"", "\"name\": \"nope\"");
    w.write(".bitmap", &bm);
    let out = w.fails("status");
    assert!(out.contains("remote-scope/nope"), "{out}");
}

/// A lane never exported whose object is gone: nothing to fetch, the command goes on (legacy warns in its log).
#[test]
fn a_lane_never_exported_goes_on() {
    let (_h, w, _) = cloned_through_git();
    let bm = w
        .read(".bitmap")
        .replace("\"name\": \"dev\"", "\"name\": \"local-only\"")
        .replace("\"exported\": true", "\"exported\": false");
    w.write(".bitmap", &bm);
    w.bit("status");
    assert!(local_lane(&w, "local-only").is_none());
}
