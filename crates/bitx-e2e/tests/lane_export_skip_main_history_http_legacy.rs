//! Lean lane scopes served over HTTP (e2e/harmony/lanes/lane-export-skip-main-history-http.e2e.ts): the lane scope is
//! served by `bitx scope serve` (legacy: `bit start` in the scope) while the components' home scope stays a scope
//! directory. The same scenarios over `file://` scopes are ported in lane_export_skip_main_history_legacy.rs.
//!
//! Translation notes:
//! - `startBitServerInScope` on port 3110: `bitx scope serve` on a free port (`start_scope_server`);
//!   `removeRemoteScope(laneScope)` + `bit remote add http://localhost:<port>`: the workspace's lane-scope remote
//!   replaced by the server's URL (`connect_url`).
//! - `catObject(hash, false, <dir>)`: `cat-object <hash> --scope <dir>` succeeding.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const L: &str = "lane-http";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) to finish.
fn settle() {
    settle_all();
}

fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    assert!(
        Command::new(posix_tool("cp"))
            .arg("-a")
            .arg(src)
            .arg(dst)
            .status()
            .unwrap()
            .success(),
        "cp -a {}",
        src.display()
    );
}

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope `b` knows the scope `a`.
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

fn head(h: &Helper, name: &str) -> String {
    let v: Value = serde_json::from_str(&h.bit(&format!("cat-component {R}/{name}"))).unwrap();
    v["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {name}: {v}"))
        .to_string()
}

fn lane_head(h: &Helper, lane: &str, name: &str) -> String {
    let l: Value = serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap();
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))
        .to_string()
}

fn has_object(h: &Helper, hash: &str, scope: &str) -> bool {
    h.run(&format!(
        "cat-object {hash} --scope {}",
        h.root.join(scope).display()
    ))
    .ok
}

struct Served {
    h: Helper,
    server: ScopeServer,
    main1: String,
    main2: String,
    lane_snap: String,
    merge_snap: String,
}

/// lane scope served over HTTP, components home scope on fs (the describe's `before`).
fn served() -> Served {
    let h = Helper::with_remote(R);
    h.remote(L);
    wire(&h, L, R);
    wire(&h, R, L);
    h.populate_in(R, 1);
    h.bit("tag");
    let main1 = head(&h, "comp1");
    h.bit("tag --unmodified");
    let main2 = head(&h, "comp1");
    sw(&h, "export");

    h.bit(&format!("lane create dev --scope {L}"));
    h.bit("snap --unmodified");
    let lane_snap = lane_head(&h, "dev", "comp1");
    sw(&h, "export");
    let lane_ws: PathBuf = h.root.join("snapshot-lane");
    settle();
    copy_dir(&h.ws, &lane_ws);

    sw(&h, "switch main");
    h.bit("tag --unmodified");
    sw(&h, "export");
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(&lane_ws, &h.ws);
    sw(&h, "import");
    sw(&h, "lane merge main --auto-merge-resolve theirs");
    let merge_snap = lane_head(&h, "dev", "comp1");

    let server = start_scope_server(&h, &h.root.join(L), &[]);
    h.connect_url(L, &server.url);
    sw(&h, "export");
    Served {
        h,
        server,
        main1,
        main2,
        lane_snap,
        merge_snap,
    }
}

/// … › the HTTP-served lane scope should hold the merge and lane snaps
#[test]
fn http_lane_scope_holds_the_merge_and_lane_snaps() {
    let s = served();
    assert!(
        has_object(&s.h, &s.merge_snap, L),
        "the merge snap is on the lane scope"
    );
    assert!(
        has_object(&s.h, &s.lane_snap, L),
        "the lane snap is on the lane scope"
    );
}

/// … › the HTTP-served lane scope should NOT contain pre-lane main Version objects
#[test]
fn http_lane_scope_has_no_pre_lane_main_versions() {
    let s = served();
    assert!(
        !has_object(&s.h, &s.main1, L),
        "main's first snap isn't on the lane scope"
    );
}

/// A fresh workspace with the home scope on fs and the lane scope over HTTP, the lane imported.
fn fresh_consumer(s: &Served) -> Helper {
    let w = s.h.another_workspace("fresh", R);
    w.connect_url(L, &s.server.url);
    sw(&w, &format!("lane import {L}/dev -x"));
    w
}

/// … › fresh consumer imports the lane over HTTP › bit status should not throw
#[test]
fn http_fresh_consumer_status_does_not_throw() {
    let s = served();
    let w = fresh_consumer(&s);
    w.bit("status");
}

/// … › fresh consumer imports the lane over HTTP › bit log should reach into main history transparently (fetched
/// from home scope)
#[test]
fn http_fresh_consumer_log_reaches_main_history() {
    let s = served();
    let w = fresh_consumer(&s);
    let log = w.json("log comp1");
    let hashes: Vec<&str> = log
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["hash"].as_str())
        .collect();
    for (what, h) in [
        ("merge snap", &s.merge_snap),
        ("lane snap", &s.lane_snap),
        ("main snap 1", &s.main1),
        ("main snap 2", &s.main2),
    ] {
        assert!(
            hashes.contains(&h.as_str()),
            "{what} {h} missing from {hashes:?}"
        );
    }
}
