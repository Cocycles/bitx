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
    b.write(&format!("{dir}/index.js"), "module.exports = () => 'comp1 v2';");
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
    assert_eq!(outdated(&h), json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }]));
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
}

/// `install` imports the workspace's objects first, as legacy's does: the scope then knows 0.0.2, whether or not
/// the packages could be installed.
#[test]
fn after_install_status_lists_it_outdated() {
    let h = behind_the_remote();
    let _ = h.run("install --skip-compile");
    assert_eq!(outdated(&h), json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }]));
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
    let head = h.json(&format!("cat-component {R}/comp1"))["head"].as_str().unwrap().to_string();
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    let out = h.fails("snap -m x");
    assert!(out.contains(&format!("unable to add a new version for \"{R}/comp1\" on main.")), "{out}");
    assert!(out.contains(&format!("this version started from an older version (0.0.1), and not from the head ({head}).")), "{out}");
    assert!(out.contains("checkout head\" to be up to date, then snap/tag your changes."), "{out}");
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
    assert!(out.contains(&format!("unable to tag {R}/comp1\ncurrent version 0.0.1 is older than the latest 0.0.2.")), "{out}");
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

// ---------------------------------------------------------------- snap --detach-head with dependents

/// comp1 → comp2, and comp3 → comp2, tagged 0.0.1 and exported. A second workspace with comp1 and comp2 changes comp2
/// and tags (comp2 0.0.2, comp1 auto-tagged 0.0.2) and exports; the first one imports the objects without a checkout:
/// comp1 and comp2 are outdated (head 0.0.2, workspace 0.0.1), comp3 isn't (0.0.1 both). Then comp2 changes and is
/// snapped with --detach-head: comp1 and comp3 are auto-snapped. Returns the first workspace.
fn detached_with_dependents() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();"));
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.write("comp3/index.js", &format!("const comp2 = require('@{R}/comp2');\nmodule.exports = () => 'comp3 and ' + comp2();"));
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("link");
    h.bit("tag -m first");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    let dir = b.bitmap()["comp2"]["rootDir"].as_str().unwrap().to_string();
    b.write(&format!("{dir}/index.js"), "module.exports = () => 'comp2 v2';");
    b.bit("tag -m second");
    assert_eq!(b.bitmap()["comp1"]["version"], "0.0.2", "comp1 is auto-tagged in the second workspace");
    b.bit("export");
    h.bit("import");
    h.write("comp2/index.js", "module.exports = () => 'comp2 v3';");
    h.bit("snap -m detached --detach-head");
    h
}

/// `bit <line>`, its output JSON
fn raw(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
}

fn component(h: &Helper, name: &str) -> Value {
    raw(h, &format!("cat-component {R}/{name}"))
}

fn version(h: &Helper, hash: &str) -> Value {
    raw(h, &format!("cat-object {hash}"))
}

/// The explicitly snapped component and an outdated auto-snapped dependent alike: the head stays at 0.0.2, the new snap
/// is on top of 0.0.1 and is the current detached head (legacy ModelComponent.addVersion with detachHead, for every
/// component the snap versions). `detachedHeads` has legacy's shape: `{heads, current}`.
#[test]
fn detach_head_keeps_the_head_of_outdated_dependents() {
    let h = detached_with_dependents();
    for name in ["comp1", "comp2"] {
        let c = component(&h, name);
        let snap = h.bitmap()[name]["version"].as_str().unwrap().to_string();
        assert_eq!(c["head"], c["versions"]["0.0.2"], "{name}: the head stays at 0.0.2: {c}");
        assert_ne!(snap, c["head"].as_str().unwrap(), "{name}");
        assert_eq!(c["detachedHeads"], json!({ "heads": [snap], "current": snap }), "{name}: {c}");
        let keys: Vec<&String> = c["detachedHeads"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["heads", "current"], "{name}: legacy's key order");
        let v = version(&h, &snap);
        assert_eq!(v["parents"], json!([c["versions"]["0.0.1"]]), "{name}: the snap is on top of the workspace's 0.0.1");
    }
}

/// A dependent the workspace has at its head (comp3) gets a regular snap: its head moves, no detached head.
#[test]
fn detach_head_moves_the_head_of_up_to_date_dependents() {
    let h = detached_with_dependents();
    let c = component(&h, "comp3");
    let snap = h.bitmap()["comp3"]["version"].as_str().unwrap().to_string();
    assert_eq!(c["head"], snap.as_str(), "{c}");
    assert!(c.get("detachedHeads").is_none(), "{c}");
    assert_eq!(version(&h, &snap)["parents"], json!([c["versions"]["0.0.1"]]));
}

/// `reset` takes the detached snaps back: .bitmap on 0.0.1, the heads where they were, the detached heads gone.
#[test]
fn reset_after_detach_head_with_dependents() {
    let h = detached_with_dependents();
    h.bit("reset --all");
    for name in ["comp1", "comp2", "comp3"] {
        let c = component(&h, name);
        assert_eq!(h.bitmap()[name]["version"], "0.0.1", "{name}");
        assert!(c.get("detachedHeads").is_none(), "{name}: {c}");
        let head = if name == "comp3" { "0.0.1" } else { "0.0.2" };
        assert_eq!(c["head"], c["versions"][head], "{name}: {c}");
    }
}

/// `export` sends the detached snaps and leaves the remote's heads at 0.0.2 (comp3's moves to its snap). As in legacy,
/// the detached snaps stay staged: status compares the .bitmap version (the detached snap) with the remote's head.
#[test]
fn export_after_detach_head_with_dependents() {
    let h = detached_with_dependents();
    let snaps: Vec<(&str, String)> = ["comp1", "comp2", "comp3"].into_iter().map(|n| (n, h.bitmap()[n]["version"].as_str().unwrap().to_string())).collect();
    h.bit("export");
    let remote = h.root.join(R);
    for (name, snap) in &snaps {
        let rc = raw(&h, &format!("cat-component {R}/{name} --scope {}", remote.display()));
        let head = if *name == "comp3" { snap.clone() } else { component(&h, name)["versions"]["0.0.2"].as_str().unwrap().to_string() };
        assert_eq!(rc["head"], head.as_str(), "{name}: {rc}");
        // (legacy's remote merge doesn't keep the exporter's current detached head)
        assert!(rc["detachedHeads"].get("current").is_none(), "{name}: {rc}");
        assert!(h.run(&format!("cat-object {snap} --scope {}", remote.display())).ok, "{name}: the snap is on the remote");
        let local = component(&h, name);
        assert!(local.get("state").is_none(), "{name}: {local}");
        if *name != "comp3" {
            assert_eq!(local["detachedHeads"], json!({ "heads": [snap], "current": snap }), "{name}: {local}");
        }
    }
    let staged: Vec<Value> = h.status()["stagedComponents"].as_array().cloned().unwrap_or_default();
    let staged: Vec<&str> = staged.iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(staged, [format!("{R}/comp1"), format!("{R}/comp2")]);
}
