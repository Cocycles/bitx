//! `bit stash` (e2e/harmony/stash.e2e.ts): the cases not already ported in `lanes.rs` (its "stash.e2e.ts" section
//! covers: the code back to the last tag / modified again after load / a second load failing, conflicting
//! modifications with `--auto-merge-resolve manual`, the modification from 0.0.1 applied on 0.0.2 and on local
//! modifications with a shared base). Ported here: the stash file itself, legacy's `stash load --manual` and its
//! conflict-marker labels, and `stash save --include-new`.
//!
//! Translation notes:
//! - `helper.command.stash(flags)` is `bit stash save <flags>`; `stashLoad` is `bit stash load`.
//! - `populateComponents(n, false, suffix)`: `compN/index.js` (comp1 -> comp2 by package name), the suffix in the
//!   returned string.
//! - `stashList()` "2 components": the stash's components are asserted by the state they come back to on load (the
//!   wording isn't asserted), plus that `stash list` names 2 components.

#[allow(unused_imports)]
use crate::common;

use common::*;

fn populate(h: &Helper, n: usize, suffix: &str) {
    for i in 1..=n {
        let body = if i == n {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            format!("const comp{n2} = require('@my-scope/comp{n2}');\nmodule.exports = () => 'comp{i}{suffix} and ' + comp{n2}();", n2 = i + 1)
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
}

fn add(h: &Helper, n: usize) {
    for i in 1..=n {
        h.bit(&format!("add comp{i}"));
    }
}

fn basic() -> Helper {
    let h = Helper::new();
    populate(&h, 1, "");
    add(&h, 1);
    h.bit("tag");
    populate(&h, 1, "version2");
    h.bit("stash save");
    h
}

/// basic stash › should create a stash-file
#[test]
fn stash_creates_a_stash_file() {
    let h = basic();
    assert!(h.path(".bit/stash/stash-1.json").is_file());
    assert!(!h.read("comp1/index.js").contains("version2"));
}

/// basic stash › stash load › should delete the stash file
#[test]
fn stash_load_deletes_the_stash_file() {
    let h = basic();
    h.bit("stash load");
    assert!(h.read("comp1/index.js").contains("version2"));
    assert!(!h.path(".bit/stash/stash-1.json").exists());
}

/// stash and local have conflicting modification › should save the file with conflicts markers
#[test]
#[ignore = "bitx bug: stash load --manual labels the theirs side with the stashed hash, not `stash`"]
fn stash_load_manual_writes_labeled_conflict_markers() {
    let h = Helper::new();
    populate(&h, 1, "");
    add(&h, 1);
    h.bit("tag");
    populate(&h, 1, "from-stash");
    h.bit("stash save");
    h.write("comp1/foo.js", "console.log(\"hello\");");
    let index = h.read("comp1/index.js");
    h.write(
        "comp1/index.js",
        &format!("{index}\n\n\nconsole.log(\"hello\");"),
    );
    h.bit("stash load --manual");
    let index = h.read("comp1/index.js");
    assert!(index.contains("<<<<<<< 0.0.1 modified"), "{index}");
    assert!(index.contains("from-stash"), "{index}");
    assert!(index.contains(">>>>>>> stash"), "{index}");
}

fn include_new() -> Helper {
    let h = Helper::new();
    populate(&h, 2, "");
    add(&h, 2);
    h.bit("link");
    h.bit("tag comp2");
    populate(&h, 2, "version2");
    h.bit("stash save --include-new");
    h
}

/// stash new components along with modified › should stash both of them
#[test]
fn stash_include_new_stashes_both() {
    let h = include_new();
    let list = h.bit("stash list");
    assert!(list.contains("2 components"), "{list}");
}

/// stash new components along with modified › should remove the new component from .bitmap
#[test]
fn stash_include_new_removes_the_new_component_from_bitmap() {
    let h = include_new();
    let map = h.bitmap();
    assert!(map.get("comp2").is_some(), "{map}");
    assert!(map.get("comp1").is_none(), "{map}");
}

/// stash new components along with modified › stash load them › should re-create the new component, with its
/// rootDir
#[test]
fn stash_load_recreates_the_new_component_with_its_root_dir() {
    let h = include_new();
    h.bit("stash load");
    let map = h.bitmap();
    assert!(map.get("comp1").is_some(), "{map}");
    assert_eq!(map["comp1"]["rootDir"], "comp1", "{map}");
}

/// `stash load --force-ours` / `--force-theirs` (legacy's): no merge - the workspace's files stay, or the stashed
/// ones overwrite them
#[test]
fn stash_load_force_ours_and_force_theirs() {
    let conflicting = || {
        let h = Helper::new();
        populate(&h, 1, "");
        add(&h, 1);
        h.bit("tag");
        populate(&h, 1, "from-stash");
        h.bit("stash save");
        populate(&h, 1, "local");
        h
    };
    let h = conflicting();
    h.bit("stash load --force-ours");
    let index = h.read("comp1/index.js");
    assert!(
        index.contains("comp1local") && !index.contains("from-stash") && !index.contains("<<<<<<<"),
        "{index}"
    );
    let h = conflicting();
    h.bit("stash load --force-theirs");
    let index = h.read("comp1/index.js");
    assert!(
        index.contains("from-stash") && !index.contains("comp1local") && !index.contains("<<<<<<<"),
        "{index}"
    );
}
