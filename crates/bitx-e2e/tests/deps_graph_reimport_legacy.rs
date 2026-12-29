//! Dependencies graph data, re-import scenarios (e2e/harmony/deps-graph-reimport.e2e.ts, with the DEPS_GRAPH
//! feature on): re-importing an updated component must keep unrelated components' locked versions, and three
//! components sharing a peer must restore a lockfile with the highest peer versions.
//!
//! Translation notes:
//! - The whole legacy suite runs only with a local npm CI registry (`supportNpmCiRegistryTesting`) and uses pnpm's
//!   registry-mock dist-tags (`addDistTag` on `@pnpm.e2e/*`) to move "latest" between steps. Every assertion reads
//!   `pnpm-lock.yaml` (its `packages` and `bit.restoredFromModel`): by design bitx writes bit.lock, not
//!   pnpm-lock.yaml (and it doesn't record dependency graphs on snap/tag yet). Ignored by design; the bodies keep
//!   legacy's assertions against the lockfile they read.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// The block's setup (publishing to a local registry, dist-tags moved on pnpm's registry-mock) and the parsed
/// `pnpm-lock.yaml` it ends with.
fn lockfile_after_setup() -> Value {
    panic!("needs bitx's dependencies graph (a lockfile restored from the model); the registry is common::npm_registry + pnpm_e2e")
}

fn has_package(lockfile: &Value, key: &str) -> bool {
    lockfile["packages"].get(key).is_some()
}

/// re-importing an updated version of an already-imported component › should preserve comp2 dependency versions that
/// are unrelated to the re-imported component
#[test]
#[ignore = "bitx differs: records no dependencies graph, so no `bit.restoredFromModel` lockfile on import (deferred with the install engine); the registry and dist-tags are the harness's (common::npm_registry, pnpm_e2e)"]
fn reimport_preserves_unrelated_locked_versions() {
    let lockfile = lockfile_after_setup();
    assert!(has_package(&lockfile, "@pnpm.e2e/bar@100.0.0"));
    assert!(!has_package(&lockfile, "@pnpm.e2e/bar@100.1.0"));
}

/// three components sharing a peer dependency › should restore the lockfile from the merged graphs
#[test]
#[ignore = "bitx differs: records no dependencies graph, so no `bit.restoredFromModel` lockfile on import (deferred with the install engine); the registry and dist-tags are the harness's (common::npm_registry, pnpm_e2e)"]
fn shared_peer_restores_the_lockfile_from_the_merged_graphs() {
    let lockfile = lockfile_after_setup();
    assert_eq!(lockfile["bit"]["restoredFromModel"], true);
}

/// three components sharing a peer dependency › should include the highest version of the shared peer dependency
/// across all three graphs
#[test]
#[ignore = "bitx differs: records no dependencies graph, so no `bit.restoredFromModel` lockfile on import (deferred with the install engine); the registry and dist-tags are the harness's (common::npm_registry, pnpm_e2e)"]
fn shared_peer_includes_the_highest_peer_versions() {
    let lockfile = lockfile_after_setup();
    assert!(has_package(&lockfile, "@pnpm.e2e/abc@2.0.0"));
    assert!(has_package(&lockfile, "@pnpm.e2e/peer-a@1.0.1"));
}
