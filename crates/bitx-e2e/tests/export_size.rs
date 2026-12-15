//! What an export sends: only what the remote lacks. Legacy sends every file of each exported Version (and bitx did
//! too); bitx asks the target scope which immutable objects (files, dependency graphs - ids that are their content's
//! hash - and the home-scope heads a lane scope gets) it already holds and leaves those out, so a version changing one
//! file of many, auto-snapped dependents whose files didn't change, and merge snaps on a lane send a few objects, not
//! the components' whole content again. Each case then imports from the remote into a fresh workspace: everything the
//! remote has to serve is there.
//!
//! Numbers are from `export --json` (`objects`, `bytes`: compressed, as sent). Remotes are scope directories
//! (`file://`, the target asked directly) and a scope server (`bitx scope serve`, asked through GraphQL `hasObjects`).

use crate::common;

use common::*;
use std::fs;

const HOME_SCOPE: &str = "home-scope";
const LANE_SCOPE: &str = "lane-scope";

/// A file body of ~4 KB that no other file shares and that doesn't compress away (pseudo-random from `seed`).
fn body(seed: &str) -> String {
    let mut x: u64 = seed.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    (0..64)
        .map(|i| {
            let word: String = (0..48)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    char::from(b"0123456789abcdef"[(x % 16) as usize])
                })
                .collect();
            format!("export const v{i} = '{word}';\n")
        })
        .collect()
}

/// `export --json`: (objects sent, bytes sent).
fn export(h: &Helper) -> (u64, u64) {
    let r = h.json("export");
    (
        r["objects"]
            .as_u64()
            .unwrap_or_else(|| panic!("no objects count: {r}")),
        r["bytes"]
            .as_u64()
            .unwrap_or_else(|| panic!("no bytes: {r}")),
    )
}

/// `big`: 40 files (and an index) in the workspace.
fn big_component(h: &Helper) {
    for i in 1..=40 {
        h.write(&format!("big/file{i}.js"), &body(&format!("big{i}")));
    }
    h.write("big/index.js", "module.exports = 1;\n");
    h.bit("add big");
}

/// A tag of `big` changing one file of 41 sends that file, the Version and the Component (and the build's artifacts
/// that changed: the file's dist output, the package tarball) - not the 40 others nor their artifacts again; a fresh
/// workspace imports the new version with every file.
fn one_changed_file_of_many(h: &Helper, scope: &str) {
    big_component(h);
    h.bit("tag");
    let (first_objects, first_bytes) = export(h);
    assert!(
        first_objects >= 42,
        "the first export sends every file: {first_objects}"
    );
    h.write("big/file1.js", &body("big1-changed"));
    h.bit("tag");
    let (objects, bytes) = export(h);
    assert!(objects <= 8, "one changed file: the Version, the Component, the file and its changed artifacts, not {objects} objects");
    // (most of what's left is the new package tarball, which holds every file)
    assert!(
        bytes * 2 < first_bytes,
        "one changed file sends {bytes} bytes (the first export: {first_bytes})"
    );

    let w = h.another_workspace("fresh", scope);
    if let Ok(sj) = fs::read_to_string(h.ws.join(".bit/scope.json")) {
        let url = serde_json::from_str::<Value>(&sj).unwrap()["remotes"][scope]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if url.starts_with("http") {
            w.connect_url(scope, &url);
        }
    }
    w.bit(&format!("import {scope}/big -x"));
    assert_eq!(w.bitmap()["big"]["version"], "0.0.2");
    assert_eq!(
        w.read(&format!("{scope}/big/file1.js")),
        body("big1-changed")
    );
    assert_eq!(w.read(&format!("{scope}/big/file40.js")), body("big40"));
}

#[test]
fn a_tag_changing_one_file_of_many_sends_that_file_only() {
    let h = Helper::with_remote(HOME_SCOPE);
    one_changed_file_of_many(&h, HOME_SCOPE);
}

/// The same over HTTP: the scope server answers which objects it has (GraphQL `hasObjects`).
#[test]
fn a_scope_server_is_asked_what_it_has() {
    let h = Helper::new_with_scope(HOME_SCOPE);
    let server = h.serve_remote(HOME_SCOPE);
    one_changed_file_of_many(&h, HOME_SCOPE);
    drop(server);
}

/// Several snaps exported at once: each Version and its changed file, the unchanged files once at most (none: the
/// remote has them).
#[test]
fn several_snaps_send_their_changed_files_only() {
    let h = Helper::with_remote(HOME_SCOPE);
    big_component(&h);
    h.bit("snap -m first");
    export(&h);
    for k in 1..=3 {
        h.write(
            &format!("big/file{k}.js"),
            &body(&format!("big{k}-snap{k}")),
        );
        h.bit(&format!("snap -m s{k}"));
    }
    let (objects, _) = export(&h);
    // each snap: its Version, the changed file and its changed artifacts; the Component once
    assert!(
        objects <= 3 * 6 + 1,
        "3 snaps of one changed file each: {objects} objects"
    );
    let w = h.another_workspace("fresh", HOME_SCOPE);
    w.bit(&format!("import {HOME_SCOPE}/big -x"));
    assert_eq!(
        w.read(&format!("{HOME_SCOPE}/big/file3.js")),
        body("big3-snap3")
    );
    assert_eq!(w.read(&format!("{HOME_SCOPE}/big/file9.js")), body("big9"));
}

/// The scope directory `b` knows `a` (its scope.json `remotes`), as legacy's e2e wires scopes for lane exports.
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// comp1 -> comp2 -> comp3 of the home scope, each with 15 files, exported to main.
fn chain(h: &Helper) {
    for n in 1..=3 {
        for i in 1..=15 {
            h.write(&format!("comp{n}/f{i}.js"), &body(&format!("comp{n}-{i}")));
        }
    }
    h.write(
        "comp1/index.js",
        &format!("const c = require('@{HOME_SCOPE}/comp2');\nmodule.exports = () => c();\n"),
    );
    h.write(
        "comp2/index.js",
        &format!("const c = require('@{HOME_SCOPE}/comp3');\nmodule.exports = () => c();\n"),
    );
    h.write("comp3/index.js", "module.exports = () => 'comp3';\n");
    for n in 1..=3 {
        h.bit(&format!("add comp{n}"));
    }
    h.bit("link");
    h.bit("snap -m main1");
    h.bit("export");
}

/// A lane in another scope than its components' (the lane scope gets each component's home-scope head along):
/// - after the first lane export, a change to comp3 auto-snaps comp1 and comp2, whose files didn't change: those
///   files aren't sent again;
/// - after main moved on and was merged into the lane, the merge snaps send what the lane scope lacks only;
/// - a fresh workspace imports the lane from the lane scope with every file.
#[test]
fn a_lane_in_another_scope_sends_auto_snapped_dependents_and_merge_snaps_lean() {
    let h = Helper::with_remote(HOME_SCOPE);
    h.remote(LANE_SCOPE);
    wire(&h, HOME_SCOPE, LANE_SCOPE);
    wire(&h, LANE_SCOPE, HOME_SCOPE);
    chain(&h);
    h.bit(&format!("lane create dev --scope {LANE_SCOPE}"));
    h.write("comp3/f1.js", &body("comp3-1-lane1"));
    h.bit("snap -m lane1");
    let (first_objects, first_bytes) = export(&h);
    assert!(
        first_objects >= 45,
        "the first lane export sends the three components' files: {first_objects}"
    );

    // comp3 changes again: comp1 and comp2 are auto-snapped with the same files
    h.write("comp3/f1.js", &body("comp3-1-lane2"));
    h.bit("snap -m lane2");
    let lane: Value = serde_json::from_str(&h.bit("cat-lane dev")).unwrap();
    assert_eq!(
        lane["components"].as_array().map(|c| c.len()),
        Some(3),
        "{lane}"
    );
    let (objects, bytes) = export(&h);
    // 3 Versions, 3 Components, comp3's changed file, the artifacts that changed (its dist output, the tarballs), the
    // Lane and its history
    assert!(
        objects <= 20,
        "auto-snapped dependents resend their unchanged files: {objects} objects"
    );
    // (most of what's left are the three new package tarballs)
    assert!(
        bytes * 2 < first_bytes,
        "auto-snapped dependents: {bytes} bytes (the first lane export: {first_bytes})"
    );

    // main moves on (another workspace), then is merged into the lane
    let m = h.another_workspace("main-ws", HOME_SCOPE);
    m.bit(&format!(
        "import {HOME_SCOPE}/comp1 {HOME_SCOPE}/comp2 {HOME_SCOPE}/comp3 -x"
    ));
    m.write(&format!("{HOME_SCOPE}/comp3/f2.js"), &body("comp3-2-main2"));
    m.bit("snap -m main2");
    m.bit("export");
    h.bit("lane merge main");
    let (objects, bytes) = export(&h);
    // the merge snaps and the home-scope heads: comp3's file from main is new to the lane scope, nothing else is
    assert!(
        objects <= 24,
        "merge snaps resend files the lane scope has: {objects} objects"
    );
    assert!(
        bytes * 2 < first_bytes,
        "merge snaps: {bytes} bytes (the first lane export: {first_bytes})"
    );

    let c = h.another_workspace("consumer", HOME_SCOPE);
    c.bit(&format!("lane import {LANE_SCOPE}/dev -x"));
    assert_eq!(
        c.read(&format!("{HOME_SCOPE}/comp3/f1.js")),
        body("comp3-1-lane2")
    );
    assert_eq!(
        c.read(&format!("{HOME_SCOPE}/comp3/f2.js")),
        body("comp3-2-main2")
    );
    assert_eq!(
        c.read(&format!("{HOME_SCOPE}/comp1/f7.js")),
        body("comp1-7")
    );
    let st = c.status();
    // (imported without installing: only the links to node_modules are missing)
    assert!(
        st["modifiedComponents"]
            .as_array()
            .is_some_and(|a| a.is_empty())
            && st["invalidComponents"]
                .as_array()
                .is_some_and(|a| a.is_empty()),
        "{st}"
    );
}

/// `--all-versions` repairs a remote: everything goes, whatever the remote says it has.
#[test]
fn all_versions_still_sends_everything() {
    let h = Helper::with_remote(HOME_SCOPE);
    big_component(&h);
    h.bit("tag");
    let (first_objects, _) = export(&h);
    let r = h.json("export --all-versions");
    assert!(r["objects"].as_u64().unwrap() >= first_objects, "{r}");
}

/// The artifacts of a version built elsewhere (a main head the lane fast-forwarded to, imported without its
/// artifacts) aren't fetched from its scope to be sent to the lane scope - legacy sends artifacts only when local
/// (`loadManyRawIgnoreMissing`); they stay on the component's scope.
#[test]
fn a_fast_forwarded_main_heads_artifacts_are_not_fetched_to_be_sent() {
    let h = Helper::with_remote(HOME_SCOPE);
    // the lane scope over HTTP: what the versions sent reference and isn't local is looked up on the scopes
    let server = h.serve_remote(LANE_SCOPE);
    wire(&h, HOME_SCOPE, LANE_SCOPE);
    wire(&h, LANE_SCOPE, HOME_SCOPE);
    for i in 1..=5 {
        h.write(&format!("comp1/f{i}.js"), &body(&format!("comp1-{i}")));
    }
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.bit("snap -m main1");
    h.bit("export");
    h.bit(&format!("lane create dev --scope {LANE_SCOPE}"));
    h.write("comp1/f1.js", &body("comp1-1-lane"));
    h.bit("snap -m lane1");
    h.bit("export");

    // main takes the lane, then moves on with a build of its own (artifacts on the home scope only)
    let m = h.another_workspace("main-ws", HOME_SCOPE);
    m.bit(&format!("import {HOME_SCOPE}/comp1 -x"));
    m.bit(&format!("lane merge {LANE_SCOPE}/dev -x"));
    m.write(&format!("{HOME_SCOPE}/comp1/f2.js"), &body("comp1-2-main2"));
    m.bit("snap -m main2");
    m.bit("export");
    let main2 = m.json(&format!("cat-component {HOME_SCOPE}/comp1"))["head"]
        .as_str()
        .unwrap()
        .to_string();
    let v: Value = serde_json::from_str(&m.bit(&format!("cat-object {main2}"))).unwrap();
    let artifacts: Vec<String> = v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|e| {
            e["data"]["artifacts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .flat_map(|a| a["files"].as_array().cloned().unwrap_or_default())
        .filter_map(|f| f["file"].as_str().map(String::from))
        .collect();
    assert!(!artifacts.is_empty(), "main2 was built: {v}");

    // the lane fast-forwards to main2: its export sends main2 without the artifacts it doesn't have
    h.bit("lane merge main");
    let lane: Value = serde_json::from_str(&h.bit("cat-lane dev")).unwrap();
    assert_eq!(
        lane["components"][0]["head"],
        main2.as_str(),
        "the lane fast-forwarded: {lane}"
    );
    let on_lane_scope = |hash: &str| {
        h.run(&format!(
            "cat-object {hash} --scope {}",
            h.root.join(LANE_SCOPE).display()
        ))
        .ok
    };
    let local = |hash: &str| h.run(&format!("cat-object {hash}")).ok;
    // (the dist output of files the lane's own build compiled the same is there already)
    let absent: Vec<&String> = artifacts
        .iter()
        .filter(|a| !on_lane_scope(a) && !local(a))
        .collect();
    assert!(
        !absent.is_empty(),
        "main2 has artifacts neither the lane scope nor this workspace has"
    );
    let (objects, _) = export(&h);
    assert!(
        objects <= 6,
        "main2, its changed file, the Component, the Lane and its history: {objects} objects"
    );
    assert!(on_lane_scope(&main2), "main2 is on the lane scope");
    assert!(
        absent.iter().all(|a| !on_lane_scope(a)),
        "main2's artifacts were fetched and sent to the lane scope"
    );

    let c = h.another_workspace("consumer", HOME_SCOPE);
    c.bit(&format!("lane import {LANE_SCOPE}/dev -x"));
    assert_eq!(
        c.read(&format!("{HOME_SCOPE}/comp1/f2.js")),
        body("comp1-2-main2")
    );
    drop(server);
}
