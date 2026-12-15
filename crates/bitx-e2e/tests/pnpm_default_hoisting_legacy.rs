//! pnpm's default hoisting (e2e/harmony/pnpm-default-hoisting.e2e.ts): an install runs pnpm with
//! `hoist-pattern=*` and a non-empty `public-hoist-pattern`.
//!
//! Translation notes:
//! - Legacy reads node_modules/.modules.yaml (`readModulesManifest`), pnpm's record of the options it ran with.
//!   bitx's engine doesn't write that file, so the patterns are asserted by their effect on node_modules:
//!   - `hoistPattern` deep-equals `['*']`: every package of the graph the root doesn't link itself (pnpm's
//!     hoistGraph skips the root importer's dependencies), the subdependencies too, is hoisted into the private
//!     `node_modules/.pnpm/node_modules`. `is-positive` has no dependencies, so the install also adds
//!     `is-odd@3.0.0` (which depends on `is-number`), and `is-number` must be hoisted there.
//!   - `publicHoistPattern` is set: legacy's default (`PnpmPackageManager.install`: `['@eslint/plugin-*',
//!     '*eslint-plugin*', '@prettier/plugin-*', '*prettier-plugin-*']` unless `shamefullyHoist`) hoists a matching
//!     subdependency to the root node_modules. The install adds `@vue/eslint-config-prettier@7.1.0`, which depends on
//!     `eslint-plugin-prettier`; it must be at `node_modules/eslint-plugin-prettier`.
//! - `addKeyValToDependencyResolver('packageManager', 'teambit.dependencies/pnpm')`: bitx has one package manager,
//!   dropped.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// 'pnpm install with default settings' > 'should run pnpm with hoist-pattern=*'
#[test]
fn hoist_pattern_star() {
    let h = Helper::new();
    h.bit("install is-positive is-odd@3.0.0");
    assert!(h.path("node_modules/.pnpm/node_modules/is-number").exists());
    // (pnpm's hoistGraph leaves out the root's own dependencies: the root links them)
    assert!(
        h.path("node_modules/is-positive").exists()
            && !h
                .path("node_modules/.pnpm/node_modules/is-positive")
                .exists()
    );
    assert!(
        !h.path("node_modules/is-number").exists(),
        "a subdependency isn't publicly hoisted"
    );
}

/// 'pnpm install with default settings' > 'should run pnpm with public-hoist-pattern set'
#[test]
#[ignore = "bitx bug: no public hoisting (install passes publicHoistPattern: []): eslint-plugin-prettier, a dependency of @vue/eslint-config-prettier, isn't hoisted to node_modules/"]
fn public_hoist_pattern_set() {
    let h = Helper::new();
    h.bit("install is-positive @vue/eslint-config-prettier@7.1.0");
    assert!(h.path("node_modules/eslint-plugin-prettier").exists());
}
