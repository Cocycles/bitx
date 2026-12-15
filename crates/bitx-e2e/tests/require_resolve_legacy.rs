//! `require.resolve` detection (e2e/harmony/require-resolve.e2e.ts): a package named only inside a
//! `require.resolve(...)` call is a dependency, so when it isn't installed the component has the
//! MissingPackagesDependenciesOnFs issue. Assertions are on `status --json`.
//!
//! Translation notes:
//! - `setWorkspaceWithRemoteScope` + `populateComponents(1)`: `Helper::with_remote` + `populate_in(R, 1)`.
//! - Legacy's `status --json` issue `data` is the issue's raw data (`toObjectIncludeDataAsString`: `{ ...toObject(),
//!   dataAsString }`), for MissingPackagesDependenciesOnFs `[{ filePath, isDevFile, missingPackages: [...] }]`
//!   (components/component-issues/missing-packages-dependencies-on-fs.ts); the assertion reads
//!   `data[0].missingPackages[0]` as legacy does.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// require.resolve detection › when a dependency is inside require.resolve statement › should detect it
#[test]
fn a_package_in_require_resolve_is_detected() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/babel.config.js", "module.exports = { plugins: [require.resolve('@babel/plugin-transform-modules-commonjs')] };");
    let status = h.status();
    let issue = &status["componentsWithIssues"][0]["issues"][0];
    assert_eq!(issue["type"], "MissingPackagesDependenciesOnFs", "{status}");
    assert_eq!(
        issue["data"][0]["missingPackages"][0], "@babel/plugin-transform-modules-commonjs",
        "{status}"
    );
}
