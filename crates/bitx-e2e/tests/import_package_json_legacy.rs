//! A component with package.json as one of its files (e2e/flows/import-package-json.e2e.ts): since bit 14.8.0
//! package.json files in a component directory are ignored altogether. Assertion on the Version object
//! (`cat-component`).
//!
//! Translation notes:
//! - `fs.outputFile('bar/package.json')` / `fs.outputFile('bar/foo.js')`: empty files, as legacy writes them.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// component with package.json as a file of the component › bit version >= 14.8.0 should ignore package.json files
/// altogether › should not track the package.json file.
#[test]
fn package_json_is_not_tracked() {
    let h = Helper::new_with_scope(R);
    h.write("bar/package.json", "");
    h.write("bar/foo.js", "");
    h.bit("add bar");
    h.bit("tag");
    let bar = h.json("cat-component bar@latest");
    assert_eq!(bar["files"].as_array().map(Vec::len), Some(1), "{bar}");
}
