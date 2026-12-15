//! Two components that depend on different versions of a component outside the workspace each get their own: the
//! root holds one, the other is installed in the component's node_modules - as legacy's capsules install each
//! component from its own recorded dependencies, and as pnpm installs each component importer. Before, only the
//! first version asked for (or the one the root already had) was resolved, and the other component silently
//! compiled and built against it (a block typed against merge-button@0.0.31 when its Version records 0.0.33).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const PKG: &str = "@remote-scope/comp3";

/// The version of `PKG` that Node resolves from `dir` (its own node_modules first, then the workspace's).
fn resolved_from(h: &Helper, dir: &str) -> String {
    let own = format!("{dir}/node_modules/{PKG}/package.json");
    let file = if h.path(&own).exists() {
        own
    } else {
        format!("node_modules/{PKG}/package.json")
    };
    let pj: Value = serde_json::from_str(&h.read(&file)).unwrap();
    pj["version"].as_str().unwrap_or_default().to_string()
}

/// comp1@0.0.2 records comp3@0.0.2 and comp2@0.0.1 records comp3@0.0.1, all exported; a second workspace imports
/// comp1 and comp2 (comp3 stays a package).
fn two_versions_ws() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}');\n"),
    );
    h.write(
        "comp2/index.js",
        &format!("module.exports = require('{PKG}');\n"),
    );
    h.write("comp3/index.js", "module.exports = () => 'comp3';\n");
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install");
    h.bit("tag comp1 comp2 comp3");
    h.bit("export");
    // comp2 stays on comp3@0.0.1; comp3's next tag auto-tags comp1 onto comp3@0.0.2
    h.bit("remove comp2 --silent");
    h.bit("tag comp3 --unmodified");
    h.bit("export");

    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp1 {R}/comp2"));
    (h, h2)
}

#[test]
fn each_component_gets_its_own_version_of_a_component_dependency() {
    let (_h, h2) = two_versions_ws();
    h2.bit("install");
    assert_eq!(resolved_from(&h2, &format!("{R}/comp1")), "0.0.2");
    assert_eq!(resolved_from(&h2, &format!("{R}/comp2")), "0.0.1");
    // an install with nothing changed keeps both
    h2.bit("install");
    assert_eq!(resolved_from(&h2, &format!("{R}/comp1")), "0.0.2");
    assert_eq!(resolved_from(&h2, &format!("{R}/comp2")), "0.0.1");
}
