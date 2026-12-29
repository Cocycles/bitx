//! Workspace package-manager config read when installing in a capsule (e2e/harmony/pkg-manager-config.e2e.ts): an
//! env loaded from a scope-aspects capsule is installed with the workspace's `pnpm-workspace.yaml` settings
//! (`hoistPattern`), read back from the capsule's `node_modules/.modules.yaml`.
//!
//! Not translatable: bitx has no capsules (envs are not loaded from scope-aspects capsules; bitx is native) and the
//! legacy suite also needs its local npm registry (`NpmCiRegistry`, gated by `supportNpmCiRegistryTesting`). The
//! one case is kept as a record, ignored "by design".

#[allow(unused_imports)]
use crate::common;

/// 'using pnpm' > 'workspace pnpm config is taken into account when running install in the capsule'
#[test]
#[ignore = "by design: no scope-aspects capsules (envs aren't installed/loaded in capsules); needs: a local npm registry (Verdaccio)"]
fn workspace_pnpm_config_is_used_for_the_capsule_install() {
    panic!("legacy reads <scopeAspectsCapsulesRootDir>/<remote>_node-env-1@0.0.1/node_modules/.modules.yaml: bitx creates no such capsule");
}
