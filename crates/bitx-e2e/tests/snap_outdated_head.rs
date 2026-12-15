//! A workspace whose local scope knows a newer head than the version its .bitmap has: another workspace tagged and
//! exported 0.0.2, and this one fetched the objects without checking it out. Legacy (2.2.164) lists the component as
//! outdated in `status` (components-list.ts listOutdatedComponents: the model's head, as fetched, vs the .bitmap
//! version), and refuses to version on top of the old one: a snap with ModelComponent.addVersion's error ("this
//! version started from an older version"), a tag with NewerVersionFound (version-maker.ts checkForNewerVersions).
//! Neither fetches: what the local scope knows is what counts - `bit import` brings it, and so does `bit install`,
//! whose pre-install hook is the importer's `importCurrentObjects`.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// comp1 and comp2 (independent) tagged 0.0.1 and exported; a second workspace imports comp1, tags 0.0.2 and
/// exports it. Returns the first workspace (still on 0.0.1, its scope not knowing 0.0.2 yet).
fn behind_the_remote() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag -m first");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    let dir = b.bitmap()["comp1"]["rootDir"].as_str().unwrap().to_string();
    b.write(
        &format!("{dir}/index.js"),
        "module.exports = () => 'comp1 v2';",
    );
    b.bit("tag -m second");
    b.bit("export");
    h
}

fn outdated(h: &Helper) -> Value {
    h.status()["outdatedComponents"].clone()
}

/// Nothing fetched yet: the local scope doesn't know 0.0.2, and status doesn't fetch (legacy neither).
#[test]
fn status_does_not_fetch() {
    let h = behind_the_remote();
    assert_eq!(outdated(&h), json!([]));
}

/// `import` (objects only, nothing checked out): comp1 is outdated, its head and latest 0.0.2.
#[test]
fn after_import_status_lists_it_outdated() {
    let h = behind_the_remote();
    h.bit("import");
    assert_eq!(
        outdated(&h),
        json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }])
    );
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
}

/// `install` imports the workspace's objects first, as legacy's does: the scope then knows 0.0.2, whether or not
/// the packages could be installed.
#[test]
fn after_install_status_lists_it_outdated() {
    let h = behind_the_remote();
    let _ = h.run("install --skip-compile");
    assert_eq!(
        outdated(&h),
        json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }])
    );
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
}

/// `install --skip-import` doesn't.
#[test]
fn install_skip_import_fetches_nothing() {
    let h = behind_the_remote();
    let _ = h.run("install --skip-import --skip-compile");
    assert_eq!(outdated(&h), json!([]));
}

/// A snap of the old version is refused with legacy's addVersion message (the head's hash), and nothing is snapped.
#[test]
fn snap_on_the_old_version_is_refused() {
    let h = behind_the_remote();
    h.bit("import");
    let head = h.json(&format!("cat-component {R}/comp1"))["head"]
        .as_str()
        .unwrap()
        .to_string();
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    let out = h.fails("snap -m x");
    assert!(
        out.contains(&format!(
            "unable to add a new version for \"{R}/comp1\" on main."
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "this version started from an older version (0.0.1), and not from the head ({head})."
        )),
        "{out}"
    );
    assert!(
        out.contains("checkout head\" to be up to date, then snap/tag your changes."),
        "{out}"
    );
    assert!(out.contains("--detach-head"), "{out}");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    assert_eq!(h.status()["stagedComponents"], json!([]));
}

/// A tag of the old version is refused with legacy's NewerVersionFound; --ignore-newest-version tags anyway.
#[test]
fn tag_on_the_old_version_is_refused() {
    let h = behind_the_remote();
    h.bit("import");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    let out = h.fails("tag -m x");
    assert!(
        out.contains(&format!(
            "unable to tag {R}/comp1\ncurrent version 0.0.1 is older than the latest 0.0.2."
        )),
        "{out}"
    );
    assert!(out.contains("use checkout to merge latest versions with current changes. you can also tag current changes as a newer version with the --ignore-newest-version flag"), "{out}");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    h.bit("tag -m x --ignore-newest-version");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.3");
}

/// After `checkout head` the snap goes on top of 0.0.2.
#[test]
fn snap_after_checkout_head() {
    let h = behind_the_remote();
    h.bit("import");
    h.bit("checkout head -x");
    assert_eq!(outdated(&h), json!([]));
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    h.bit("snap -m x");
}
