//! `switch main` from a local lane while main moved on the remote: the offline-first switch checks the remote in the
//! background, which records main's new heads. Their Versions and history must come with them: a remote head of
//! unknown ancestry had status list each component's whole exported history as ready to export (beside "behind"), and
//! export and reset take the same list.

mod common;
mod lane_support;

use common::*;
use lane_support::*;

/// comp1 and comp2 tagged and exported twice on main; a local lane with a new component snapped; main tagged ahead and
/// exported from another workspace; back to main
#[test]
fn status_after_switch_to_main_that_moved_lists_nothing_to_export() {
    let h = exported_main(2);
    h.bit("tag --unmodified");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp-on-lane/index.js", "module.exports = 'on lane';");
    h.bit("add comp-on-lane");
    h.bit("snap -m on-lane");

    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");

    let out = sw(&h, "switch main -x");
    // (the offline-first switch: main's heads are refreshed in the background)
    assert!(out.contains("in the background"), "{out}");
    h.settle();

    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 0, "nothing was made on main here: {status}");
    assert_eq!(len(&status["outdatedComponents"]), 2, "{status}");
    let out = h.bit("export");
    assert!(out.contains("nothing to export"), "{out}");

    h.bit("checkout head -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.3", "{}", h.bitmap());
    let status = h.status();
    assert_eq!(len(&status["stagedComponents"]), 0, "{status}");
    assert_eq!(len(&status["outdatedComponents"]), 0, "{status}");
}

/// main's remote ref at a head whose Version and history the local scope doesn't have (a heads-only fetch that
/// couldn't bring them): only what was made here is unexported - a local tag on comp1 - never the exported history
#[test]
fn a_remote_head_of_unknown_ancestry_leaves_only_local_versions_staged() {
    let h = exported_main(2);
    h.bit("tag --unmodified");
    h.bit("export");
    let b = fresh(&h, "ws2");
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    b.bit("tag --unmodified");
    b.bit("export");
    let ahead = |name: &str| head(&b, &format!("{R}/{name}"));
    h.bit("tag comp1 --unmodified");
    let refs = json!([
        { "id": { "scope": R, "name": "comp1" }, "head": ahead("comp1") },
        { "id": { "scope": R, "name": "comp2" }, "head": ahead("comp2") },
    ]);
    h.write(&format!(".bit/refs/remotes/{R}/main"), &refs.to_string());

    let status = h.status();
    let staged = status["stagedComponents"].as_array().unwrap();
    assert!(!staged.iter().any(|s| s["id"].as_str().unwrap_or_default().contains("comp2")), "comp2 has nothing made here: {status}");
    for s in staged {
        assert_eq!(s["versions"], json!(["0.0.3"]), "only comp1's local tag: {status}");
    }
    // comp1's local tag is beside a remote head it can't trace: export refuses it, and never offers comp2's history
    let out = h.run("export --dry-run").out;
    assert!(!out.contains("comp2") && !out.contains("0.0.1") && !out.contains("0.0.2"), "{out}");
}
