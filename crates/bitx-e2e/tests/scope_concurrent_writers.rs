//! Two bitx commands writing one workspace's scope at once (parallel agents): neither loses the other's update. Each
//! reads `.bitmap`, `index.json`, `staged-snaps` and the Component/Lane objects early and writes them back at commit;
//! a commit re-reads them under the scope's write lock and merges what the other one wrote meanwhile. The hidden
//! `BITX_TEST_COMMIT_BARRIER` hook holds every command at its commit until both reached it, so both have read
//! everything before either writes - the race, every time. `BITX_NO_SCOPE_MERGE=1` (the kill switch) shows it lost.
//!
//! Writing CLI commands also take the workspace's one-writer lock (`<scope>/bitx-write.lock`) for their whole run,
//! which would run them one after the other. The processes here run as a lock holder's children do (a script or hook
//! of a writing command: `BITX_WRITE_LOCK_HELD`), which skip it - the case, like a bitx that takes no workspace lock
//! or worktrees sharing one scope, that the scope's own lock is for.

use crate::common;

use common::*;

const ROUNDS: usize = 4;

/// Run `lines` at once, lined up at their commits; their outputs and whether each succeeded.
fn at_once(h: &Helper, lines: &[String], extra: &[(&str, &str)], round: usize) -> Vec<(bool, String)> {
    let barrier = h.root.join(format!("barrier-{round}-{}", lines.len()));
    let _ = std::fs::remove_dir_all(&barrier);
    let spec = format!("{}:{}", barrier.display(), lines.len());
    // (as the children of the workspace lock's holder: see the module's doc)
    let held = std::fs::canonicalize(h.path(".bit")).unwrap().join("bitx-write.lock");
    let held = held.to_string_lossy().to_string();
    let mut env: Vec<(&str, &str)> = vec![("BITX_TEST_COMMIT_BARRIER", spec.as_str()), ("BITX_WRITE_LOCK_HELD", held.as_str())];
    env.extend_from_slice(extra);
    let children: Vec<_> = lines.iter().map(|l| h.spawn_with(l, &env)).collect();
    children
        .into_iter()
        .map(|c| {
            let o = c.wait_with_output().unwrap();
            (o.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))))
        })
        .collect()
}

fn component(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// comp1 and comp2 (independent, new) in a workspace.
fn two_components() -> Helper {
    let h = Helper::new();
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), &format!("module.exports = () => '{c} 0';"));
        h.bit(&format!("add {c}"));
    }
    h
}

/// Every round both are changed and each snapped by its own command, at once: after each, both snaps are in the
/// scope (heads), `.bitmap` (versions), `staged-snaps` (export sends them) and the index, and status is clean.
fn snaps_of_different_components_survive(h: &Helper, extra: &[(&str, &str)]) -> Result<(), String> {
    for round in 0..ROUNDS {
        if round > 0 {
            for c in ["comp1", "comp2"] {
                h.write(&format!("{c}/index.js"), &format!("module.exports = () => '{c} {round}';"));
            }
        }
        let lines: Vec<String> = ["comp1", "comp2"].iter().map(|c| format!("snap {c} -m round-{round}")).collect();
        for (ok, out) in at_once(h, &lines, extra, round) {
            if !ok {
                return Err(format!("round {round}: a snap failed:\n{out}"));
            }
        }
        let bitmap = h.bitmap();
        let staged = std::fs::read_to_string(h.path(".bit/staged-snaps")).unwrap_or_default();
        let index = h.read(".bit/index.json");
        for c in ["comp1", "comp2"] {
            let head = component(h, &format!("my-scope/{c}"))["head"].as_str().unwrap_or_default().to_string();
            if head.is_empty() {
                return Err(format!("round {round}: {c} has no head (its Component or index entry was lost)\nindex: {index}"));
            }
            if bitmap[c]["version"] != head.as_str() {
                return Err(format!("round {round}: {c}'s .bitmap version {} isn't its head {head}", bitmap[c]["version"]));
            }
            if !staged.lines().any(|l| l == head) {
                return Err(format!("round {round}: {c}'s snap {head} is missing from staged-snaps:\n{staged}"));
            }
            if !index.contains(&format!("\"name\": \"{c}\"")) {
                return Err(format!("round {round}: {c} is missing from index.json:\n{index}"));
            }
        }
        let st = h.status();
        for k in ["newComponents", "modifiedComponents"] {
            if st[k].as_array().is_some_and(|a| !a.is_empty()) {
                return Err(format!("round {round}: status lists {k}: {}", st[k]));
            }
        }
    }
    Ok(())
}

/// Snaps of two components at once, round after round: neither is lost.
#[test]
fn concurrent_snaps_of_different_components_both_land() {
    let h = two_components();
    snaps_of_different_components_survive(&h, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(h.path(".bit/staged-snaps")).unwrap().lines().count(), 2 * ROUNDS);
}

/// The kill switch (`BITX_NO_SCOPE_MERGE=1`, the whole files as before): the same race loses one of the snaps.
#[test]
fn without_the_merge_the_race_loses_a_snap() {
    let h = two_components();
    let lost = snaps_of_different_components_survive(&h, &[("BITX_NO_SCOPE_MERGE", "1")]).expect_err("the race was expected to lose an update without the merge");
    eprintln!("without the merge: {lost}");
    assert!(lost.contains("isn't its head") || lost.contains("missing from"), "{lost}");
}

/// On a lane: the Lane object gets both components' heads.
#[test]
fn concurrent_snaps_on_a_lane_both_land_in_the_lane() {
    let h = two_components();
    h.bit("snap -m first");
    h.bit("lane create dev");
    for round in 0..ROUNDS {
        for c in ["comp1", "comp2"] {
            h.write(&format!("{c}/index.js"), &format!("module.exports = () => '{c} lane {round}';"));
        }
        let lines: Vec<String> = ["comp1", "comp2"].iter().map(|c| format!("snap {c} -m lane-{round}")).collect();
        for (ok, out) in at_once(&h, &lines, &[], round) {
            assert!(ok, "round {round}: {out}");
        }
        let lane = h.json("lane show dev");
        let bitmap = h.bitmap();
        for c in ["comp1", "comp2"] {
            let listed = lane.to_string();
            let v = bitmap[c]["version"].as_str().unwrap().to_string();
            assert!(listed.contains(&v), "round {round}: the lane lacks {c}@{v}: {listed}");
        }
        let st = h.status();
        assert_eq!(st["modifiedComponents"], json!([]), "round {round}");
    }
}

/// A writer outside a transaction (`add` writes `.bitmap` directly) at once with a snap: the new component and the
/// snap both land - the direct write takes the same lock and merges as a commit does.
#[test]
fn an_add_and_a_snap_at_once_both_land() {
    let h = two_components();
    h.bit("snap -m first");
    for round in 0..ROUNDS {
        let new = format!("comp-new{round}");
        h.write(&format!("{new}/index.js"), "module.exports = () => 'new';");
        h.write("comp1/index.js", &format!("module.exports = () => 'comp1 add {round}';"));
        let lines = vec![format!("add {new}"), format!("snap comp1 -m add-{round}")];
        for (ok, out) in at_once(&h, &lines, &[], 100 + round) {
            assert!(ok, "round {round}: {out}");
        }
        let bitmap = h.bitmap();
        assert!(bitmap.get(&new).is_some(), "round {round}: .bitmap lost the added {new}: {bitmap}");
        let head = component(&h, "my-scope/comp1")["head"].as_str().unwrap().to_string();
        assert_eq!(bitmap["comp1"]["version"], head.as_str(), "round {round}: .bitmap lost comp1's snap");
        assert!(h.status()["newComponents"].to_string().contains(&new), "round {round}");
    }
}

/// The same component snapped by two commands at once: one lands, the other is refused with what happened - its
/// head would have diverged from the other's - and leaves nothing behind.
#[test]
fn concurrent_snaps_of_one_component_refuse_the_second() {
    let h = two_components();
    h.bit("snap -m first");
    h.write("comp1/index.js", "module.exports = () => 'comp1 x';");
    let lines = vec!["snap comp1 -m a".to_string(), "snap comp1 -m b".to_string()];
    let results = at_once(&h, &lines, &[], 0);
    let failed: Vec<&String> = results.iter().filter(|(ok, _)| !ok).map(|(_, o)| o).collect();
    assert_eq!(failed.len(), 1, "{results:?}");
    assert!(failed[0].contains("another bitx command moved its head to"), "{}", failed[0]);
    let head = component(&h, "my-scope/comp1")["head"].as_str().unwrap().to_string();
    assert_eq!(h.bitmap()["comp1"]["version"], head.as_str());
    assert_eq!(h.status()["modifiedComponents"], json!([]));
}
