//! Isolating cyclic dependencies (e2e/harmony/isolate-cyclic-deps.e2e.ts): legacy's seeders-only capsule isolation
//! (`bit capsule create <id> --seeders-only`) pulling a dependency in a cycle with the seeder into the isolation (and
//! leaving a dependency-only cycle out), and the aspect isolation of an env in a cycle with a component when loaded
//! from a bare scope by `snapFromScope`.
//!
//! All three are ignored by design: bitx has no local capsules (no `capsule` command; it never isolates components to
//! load or build them: `bitx build` builds each component under build/<name> on the workspace install, the full
//! pipeline runs on Ripple CI) and no snap-from-scope API (legacy's `SnappingMain.snapFromScope`, an in-process
//! call, not a CLI command). The setups are ported up to the legacy-only step.
//!
//! Translation notes:
//! - `capsule create <id> --seeders-only -j`'s ids: kept as the command legacy runs.
//! - `--ignore-issues="CircularDependencies"` is kept on tag (bitx accepts it).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn capsule_ids(h: &Helper, seeder: &str) -> Vec<String> {
    let v = h.json(&format!("capsule create {seeder} --seeders-only"));
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            c["id"]
                .as_str()
                .map(|s| s.split('@').next().unwrap().to_string())
        })
        .collect()
}

/// isolating cyclic dependencies › two components requiring each other, isolated seeders-only › should isolate the
/// cyclic dependency as a capsule, not only the seeder.
#[test]
#[ignore = "by design: no local capsules (bitx has no capsule command or seeders-only isolation)"]
fn a_cyclic_dependency_of_the_seeder_is_isolated() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", &format!("require('@{R}/comp2');"));
    h.write("comp2/index.js", &format!("require('@{R}/comp1');"));
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install");
    h.bit("tag --ignore-issues=CircularDependencies");
    let ids = capsule_ids(&h, "comp2");
    assert!(ids.contains(&format!("{R}/comp1")), "{ids:?}");
    assert!(ids.contains(&format!("{R}/comp2")), "{ids:?}");
}

/// … › a dependency-only cycle, seeder not part of the cycle, isolated seeders-only › should isolate only the seeder,
/// not the dependency-only cycle members.
#[test]
#[ignore = "by design: no local capsules (bitx has no capsule command or seeders-only isolation)"]
fn a_dependency_only_cycle_is_not_isolated() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", &format!("require('@{R}/comp2');"));
    h.write("comp2/index.js", &format!("require('@{R}/comp1');"));
    h.write("comp3/index.js", &format!("require('@{R}/comp1');"));
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install");
    h.bit("tag --ignore-issues=CircularDependencies");
    let ids = capsule_ids(&h, "comp3");
    assert!(ids.contains(&format!("{R}/comp3")), "{ids:?}");
    assert!(!ids.contains(&format!("{R}/comp1")), "{ids:?}");
    assert!(!ids.contains(&format!("{R}/comp2")), "{ids:?}");
}

/// … › env in a cycle with a component, loaded from scope (aspect isolation) › should isolate the cyclic snap
/// dependency as a capsule instead of fetching it from the registry.
#[test]
#[ignore = "by design: no snap-from-scope API and no aspect isolation (bitx loads no env as an aspect)"]
fn snap_from_scope_isolates_the_cyclic_snap_dependency() {
    // legacy: a react-based env whose mounter imports `theme`, `theme` using the env; both snapped on lane `dev` and
    // exported; then `snapFromScope(<bare scope>, [{componentId: <remote>/theme}], { lane: <remote>/dev })` (an
    // in-process SnappingMain call) must not throw. bitx has no equivalent entry point.
    panic!("bitx has no snap-from-scope (legacy's SnappingMain.snapFromScope API)");
}
