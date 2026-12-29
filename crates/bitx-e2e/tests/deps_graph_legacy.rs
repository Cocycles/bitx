//! The dependencies graph (e2e/harmony/deps-graph.e2e.ts, legacy's `DEPS_GRAPH` feature): the resolved package
//! graph saved on tag/snap as the Version's `dependenciesGraphRef`, then used on import and `install --restore` to
//! regenerate pnpm-lock.yaml (`bit.restoredFromModel`) so imported components keep their resolved versions.
//!
//! Every case is ignored. Legacy's private registry (Verdaccio via `NpmCiRegistry`, with @pnpm/registry-mock's
//! `@pnpm.e2e/*` packages and `addDistTag`, the components published to it as `@ci/<random>.*` packages) is the
//! harness's own now (`common::npm_registry`, `pnpm_e2e`, `add_dist_tag`; `tag --build` publishes). What's missing is
//! bitx's: the assertions are on legacy's pnpm-lock.yaml and on `dependenciesGraphRef` for components with component
//! dependencies, and bitx writes bit.lock (pnpm-lock.yaml too only with `"lockfile": "pnpm"`, from bit.lock, without
//! `bit.restoredFromModel`) and omits that graph until its install engine produces pnpm-identical node ids (deferred),
//! so there is no `install --restore` either. The legacy `it`s are listed one per test, for when it exists.

#[allow(unused_imports)]
use crate::common;

const NEEDS: &str = "needs bitx's dependencies graph (dependenciesGraphRef, install --restore)";

/// dependencies graph data › two components with different peer dependencies › should save dependencies graph to the model of comp1.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn the_dependencies_graph_is_saved_in_comp1_model() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should save dependencies graph to the model comp2.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn the_dependencies_graph_is_saved_in_comp2_model() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should replace pending version in direct dependency.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn the_pending_version_of_a_direct_component_dependency_is_replaced() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should update integrity of dependency component.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn the_dependency_component_integrity_is_updated() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should add component ID to the deps graph.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn the_component_id_is_in_the_deps_graph() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › importing a component that depends on another component and was export together with that component › should generate a lockfile.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn importing_generates_a_lockfile_from_the_graph() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › importing a component that depends on another component and was export together with that component › should import the component with its own resolved versions.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn importing_keeps_the_component_resolved_versions() {
    panic!("{NEEDS}");
}

/// dependencies graph data › two components exported with different peer dependencies using the same env › should generate a lockfile.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn same_env_import_generates_a_lockfile_from_the_graph() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should resolve to one version of the peer dependency, the highest one.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn same_env_import_resolves_the_highest_peer_version() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › imported component is not installed as a dependency.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn same_env_imported_component_is_not_a_dependency() {
    panic!("{NEEDS}");
}

/// dependencies graph data › importing a component into a workspace that already has an installed component › first import should restore the lockfile from comp1 graph.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn first_import_restores_the_lockfile_from_the_graph() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › second import should include comp2 deps at the versions stored in its graph.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn second_import_adds_the_graph_versions() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › second import should preserve comp1 deps at their previously-locked versions.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn second_import_keeps_the_locked_versions() {
    panic!("{NEEDS}");
}

/// dependencies graph data › bit install --restore rebuilds the lockfile from workspace component graphs › should mark the regenerated lockfile as restoredFromModel.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn install_restore_marks_the_lockfile_restored() {
    panic!("{NEEDS}");
}

/// dependencies graph data › … › should keep both components locked to the versions stored in their graphs.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn install_restore_keeps_the_graph_versions() {
    panic!("{NEEDS}");
}

/// dependencies graph data › bit install --restore works when the DEPS_GRAPH feature toggle is disabled › should still restore the lockfile from the stored graph.
#[test]
#[ignore = "bitx differs: no dependenciesGraphRef on tag/snap and no install --restore (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn install_restore_without_the_feature_toggle() {
    panic!("{NEEDS}");
}
