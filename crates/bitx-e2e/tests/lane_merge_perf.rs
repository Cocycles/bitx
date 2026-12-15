//! `bitx lane merge main` request count: comparing many components with deep histories fetches what the comparison
//! needs in bulk (heads, VersionHistory objects, common snaps: a few batched requests per scope), never per
//! component nor per history depth. Requests are counted in the bitx log (`fetch <scope> (file://…)` lines).
//! The case: components on main with many snaps the workspace hasn't fetched, a lane in another scope with several
//! snaps imported lean - before, every component cost ~6 sequential requests and its whole main history.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

const LANE_SCOPE: &str = "lane-scope";

fn write_all(h: &Helper, n: usize, file: &str, text: &str) {
    for i in 1..=n {
        h.write(
            &format!("comp{i}/{file}"),
            &format!("module.exports = () => 'comp{i} {text}';\n"),
        );
    }
}

/// The `fetch` requests in the bitx log of `h`'s HOME since it was last cleared.
fn fetch_requests(h: &Helper) -> usize {
    let log = std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default();
    log.lines().filter(|l| l.contains("  fetch ")).count()
}

fn clear_log(h: &Helper) {
    let _ = std::fs::remove_file(h.root.join("home/.bitx/logs/bitx.log"));
}

#[test]
fn merging_main_with_deep_histories_fetches_in_bulk() {
    const COMPS: usize = 60;
    const MAIN_SNAPS: usize = 12;
    let a = Helper::with_remote(R);
    a.remote(LANE_SCOPE);
    write_all(&a, COMPS, "index.js", "v1");
    a.bit(&format!(
        "add {}",
        (1..=COMPS)
            .map(|i| format!("comp{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    a.bit("tag -m t1");
    a.bit("export");
    // a lane in another scope, a few snaps deep (on another file: the merge is conflict-free)
    a.bit(&format!("lane create dev --scope {LANE_SCOPE}"));
    for s in 1..=3 {
        write_all(&a, COMPS, "lane.js", &format!("lane {s}"));
        a.bit(&format!("snap -m lane{s}"));
    }
    a.bit("export");
    let b = a.another_workspace("b", R);
    sw(&b, &format!("lane import {LANE_SCOPE}/dev"));
    // main moves on: snaps the second workspace hasn't seen
    sw(&a, "switch main -x");
    for s in 1..=MAIN_SNAPS {
        write_all(&a, COMPS, "index.js", &format!("main {s}"));
        a.bit(&format!("snap -m main{s}"));
    }
    a.bit("export");

    clear_log(&b);
    let out = sw(&b, "lane merge main -x");
    let requests = fetch_requests(&b);
    // the result: every component diverged and merged with a snap
    assert!(out.contains(&format!("{COMPS} merge snaps")), "{out}");
    for i in [1, COMPS / 2, COMPS] {
        let merged = head_of_lane(&b, &format!("{LANE_SCOPE}/dev"), &format!("comp{i}"));
        assert_eq!(
            parents(&cat_object(&b, &merged)).len(),
            2,
            "comp{i}: a merge snap"
        );
        let dir = root_dir(&b, &format!("comp{i}"));
        assert_eq!(
            b.read(&format!("{dir}/index.js")).trim(),
            format!("module.exports = () => 'comp{i} main {MAIN_SNAPS}';")
        );
        assert_eq!(
            b.read(&format!("{dir}/lane.js")).trim(),
            format!("module.exports = () => 'comp{i} lane 3';")
        );
    }
    // O(scopes × batches): main's heads (a handful of batches), then the bulk rounds - not ~6 per component
    // (360 here before) nor the main history of each (another 12 per component)
    assert!(
        requests <= 30,
        "{requests} fetch requests for {COMPS} components:\n{out}"
    );
}

fn cat_object(h: &Helper, hash: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap()
}
