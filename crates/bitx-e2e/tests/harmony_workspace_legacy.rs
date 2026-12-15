//! The workspace aspect (e2e/harmony/harmony-workspace.e2e.ts): loading an older tag of a component tagged twice.
//!
//! Translation notes:
//! - Legacy asks its API for the component at 0.0.1 (`workspace.get(resolveComponentId('comp1@0.0.1'))`) and reads
//!   `state.filesystem.files[0]`. bitx has no programmatic API: the same is `show comp1@0.0.1 --json`'s files, and
//!   the 0.0.1 Version's file object (`cat-component comp1@0.0.1` + `cat-object <file hash>`).
//! - `populateComponents(1, undefined, 'v2')`: comp1's file rewritten with the suffix `v2`.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// workspace aspect › tag a component twice › ask the workspace for the first tag › should contain the files of the
/// first tag not the second.
#[test]
fn the_first_tag_has_its_own_files() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    h.write("comp1/index.js", "module.exports = () => 'comp1v2';");
    h.bit("tag");
    let out = h.bit("cat-component comp1@0.0.1");
    let version: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    let hash = version["files"][0]["file"]
        .as_str()
        .unwrap_or_else(|| panic!("no file: {version}"))
        .to_string();
    let content = h.bit(&format!("cat-object {hash} --raw"));
    assert!(content.contains("comp1"), "{content}");
    assert!(!content.contains("v2"), "{content}");
    let show = h.bit("show comp1@0.0.1 --json");
    assert!(!show.contains("comp1v2"), "{show}");
}
