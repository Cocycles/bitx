//! `install --add-missing-deps` with a custom dependency detector (e2e/harmony/add-missing-deps-custom-detector.e2e.ts):
//! a component's `.custom` file imports lodash; only its env (an external env extending a base env whose
//! `detectors()` returns a detector for `.custom`) can detect it.
//!
//! Translation notes:
//! - Legacy runs the block only with a local npm CI registry (`supportNpmCiRegistryTesting`): the detector and the
//!   envs are tagged, exported and published as `@ci/<scope>.<name>` packages, and a fresh workspace installs the
//!   env from it. The harness has such a registry now (`common::npm_registry`, `tag --build` publishes); the flow
//!   isn't ported yet (the setup stops at `needs_registry`).
//! - The second `it` is `it.skip` in legacy itself (a reverted fix, PR #10044): ported, ignored for that reason.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// A local npm CI registry (Verdaccio) to publish the envs as packages: not part of this harness.
fn needs_registry() -> Helper {
    panic!("needs a local npm CI registry (Verdaccio) to publish and install the external env")
}

fn issue_types(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// when a dependency is imported in a file with custom extension and env is external › should show lodash as
/// missing in bit status
#[test]
#[ignore = "not ported yet (body stops at needs_registry): tags, exports and publishes the detector and envs as @ci packages (possible now: common::npm_registry, tag --build), then installs the env in a fresh workspace"]
fn status_shows_lodash_as_missing() {
    let h = needs_registry();
    assert!(issue_types(&h)
        .iter()
        .any(|t| t == "MissingPackagesDependenciesOnFs"));
}

/// when a dependency is imported in a file with custom extension and env is external › should add the missing
/// dependency after running bit install --add-missing-deps (`it.skip` in legacy)
#[test]
#[ignore = "skipped in legacy (it.skip, reverted fix PR #10044)"]
fn install_add_missing_deps_adds_it() {
    let h = needs_registry();
    h.bit("install --add-missing-deps");
    assert!(!issue_types(&h)
        .iter()
        .any(|t| t == "MissingPackagesDependenciesOnFs"));
}
