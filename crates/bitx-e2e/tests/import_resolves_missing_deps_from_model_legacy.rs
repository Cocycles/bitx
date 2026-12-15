//! `bit import` without installing (e2e/harmony/import-resolves-missing-deps-from-model.e2e.ts): a package the
//! imported component requires and its model records is not reported as a missing package. Assertions are on the
//! issue types of `status --json`.
//!
//! Translation notes:
//! - `createComponentBarFoo("require('is-positive');")` + `addComponentBarFoo()`: `bar/foo.js` tracked as
//!   `bar/foo`; `install --add-missing-deps` installs is-positive from public npm, as legacy's.
//! - `importComponentWithoutInstall('bar/foo')`: `import <remote>/bar/foo -x`.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";

/// bit import: missing-package issue suppressed when the model lists the package › does not report
/// MissingPackagesDependenciesOnFs for a package present in the model.
#[test]
fn a_package_in_the_model_is_not_reported_missing() {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    h.write("bar/foo.js", "require('is-positive');");
    h.bit("add bar -i bar/foo");
    h.bit("install --add-missing-deps");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    b.bit(&format!("import {R}/bar/foo -x"));
    let status = b.status();
    let types: Vec<String> = status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect();
    assert!(
        !types.contains(&"MissingPackagesDependenciesOnFs".to_string()),
        "{status}"
    );
}
