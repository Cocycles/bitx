//! Corrupted objects in the local scope (e2e/harmony/corrupted-objects.e2e.ts): after tag and export, the object of
//! a component's file is emptied (an invalid zlib stream). `status` must fail suggesting `bit import --all-history`,
//! and that import must repair the scope.
//!
//! Translation notes:
//! - `getHashPathOfObject(hash, true)`: `.bit/objects/<2>/<rest>` in the workspace.
//! - `expect(...).to.throw('bit import --all-history')`: the command fails and its error names
//!   `import --all-history` (bitx may print the binary's name in front, so the `bit ` prefix isn't matched).
//! - "import --all-history should fix it" (`status` doesn't throw): bitx's status doesn't read file objects, so
//!   status passing doesn't show the repair; the case also checks the object is non-empty again.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    let comp = h.json("cat-component comp1@latest");
    let hash = comp["files"][0]["file"]
        .as_str()
        .unwrap_or_else(|| panic!("{comp}"))
        .to_string();
    fs::write(
        h.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..])),
        "",
    )
    .unwrap();
    h
}

/// objects are empty, which are invalid zlib › bit status should throw an error with a suggestion how to fix
#[test]
fn status_fails_suggesting_import_all_history() {
    let h = setup();
    let out = h.fails("status");
    assert!(out.contains("import --all-history"), "{out}");
}

/// objects are empty, which are invalid zlib › bit import --all-history should fix it
#[test]
fn import_all_history_fixes_it() {
    let h = setup();
    h.bit("import --all-history");
    h.bit("status");
    // bitx's status doesn't read the file objects, so "status passes" alone doesn't show the repair: the object
    // must be back (non-empty) after the import.
    let comp = h.json("cat-component comp1@latest");
    let hash = comp["files"][0]["file"].as_str().unwrap().to_string();
    let len = fs::metadata(h.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..])))
        .unwrap()
        .len();
    assert!(
        len > 0,
        "the corrupted object is still empty after import --all-history"
    );
}
