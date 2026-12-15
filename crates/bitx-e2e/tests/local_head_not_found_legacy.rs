//! The local head Version object is missing from the scope (e2e/harmony/local-head-not-found.e2e.ts): a head ref
//! pointing at a deleted snap (with its VersionHistory deleted too) while `.bitmap` is pinned to an older valid
//! version; a head Version missing locally while the remote has it (and the remote head moving on since); and
//! `bit envs` not fetching a core env into the local scope.
//!
//! Translation notes:
//! - `helper.fs.deleteObject(getHashPathOfObject(hash))`: `.bit/objects/<2>/<38>` removed. The VersionHistory hash is
//!   `sha1("<scope>/comp1:VersionHistory")`, computed with `shasum`.
//! - `runWithTryCatch` output matched against `/bit import .*--objects/`: matched as `bit(x) import … --objects`.
//! - `cloneWorkspace` / `getClonedWorkspace` of the author and consumer workspaces: two workspaces of the case
//!   (the author's export is all the consumer's state needs to see).
//! - `showComponent(id)` containing `comp1@0.0.1`: the `id` fragment of `show --json`.
//! - `helper.command.envs()` (`bit envs`): `bit envs list`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote";

fn head_of(h: &Helper, id: &str) -> String {
    h.json(&format!("cat-component {id}"))["head"]
        .as_str()
        .expect("head")
        .to_string()
}

fn object_path(h: &Helper, hash: &str) -> std::path::PathBuf {
    h.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..]))
}

fn delete_object(h: &Helper, hash: &str) {
    let p = object_path(h, hash);
    assert!(p.is_file(), "object {hash} not in the local scope");
    std::fs::remove_file(p).unwrap();
}

fn sha1(s: &str) -> String {
    let out = Command::new(posix_tool("sh"))
        .arg("-c")
        .arg(format!(
            "printf '%s' '{s}' | {}",
            if cfg!(windows) { "sha1sum" } else { "shasum" }
        ))
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)[..40].to_string()
}

/// `bit import ... --objects` suggested (legacy's regex `/bit import .*--objects/`).
fn suggests_import_objects(out: &str) -> bool {
    out.lines().any(|l| {
        l.find("bit import")
            .or_else(|| l.find("bitx import"))
            .is_some_and(|i| l[i..].contains("--objects"))
    })
}

fn show_id(h: &Helper, id: &str) -> String {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "id")
        .and_then(|f| f["json"].as_str().map(String::from))
        .unwrap_or_default()
}

/// Tagged and exported comp1, a local snap on top, `.bitmap` checked out back to 0.0.1, then the snap's Version
/// object and the VersionHistory deleted.
fn missing_local_head() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap");
    let head = head_of(&h, &format!("{R}/comp1"));
    h.bit("checkout 0.0.1 comp1");
    delete_object(&h, &head);
    delete_object(&h, &sha1(&format!("{R}/comp1:VersionHistory")));
    h
}

#[test]
fn missing_local_head_status_suggests_import_objects() {
    let h = missing_local_head();
    let out = h.run("status").out;
    assert!(!out.contains("does not exist on graph"), "{out}");
    assert!(suggests_import_objects(&out), "{out}");
}

#[test]
fn missing_local_head_checkout_head_fails_early_suggesting_import_objects() {
    let h = missing_local_head();
    let r = h.run("checkout head");
    assert!(!r.ok, "{}", r.out);
    assert!(!r.out.contains("does not exist on graph"), "{}", r.out);
    assert!(!r.out.contains("ComponentNotFound"), "{}", r.out);
    assert!(suggests_import_objects(&r.out), "{}", r.out);
}

/// Author exported comp1@0.0.1; a consumer imported its objects only, then lost the head Version object.
/// (author, consumer, head)
fn missing_head_remote_has_it() -> (Helper, Helper, String) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let consumer = h.another_workspace("consumer", R);
    consumer.bit(&format!("import {R}/comp1 --objects"));
    let head = head_of(&consumer, &format!("{R}/comp1"));
    delete_object(&consumer, &head);
    (h, consumer, head)
}

#[test]
fn missing_head_show_fetches_the_missing_version() {
    let (_h, consumer, _head) = missing_head_remote_has_it();
    assert_eq!(
        show_id(&consumer, &format!("{R}/comp1")),
        format!("{R}/comp1@0.0.1")
    );
}

#[test]
fn missing_head_show_writes_the_fetched_version_to_the_local_scope() {
    let (_h, consumer, head) = missing_head_remote_has_it();
    let _ = consumer.run(&format!("show {R}/comp1"));
    assert!(object_path(&consumer, &head).is_file());
}

#[test]
fn missing_head_remote_moved_on_loads_the_fetched_version() {
    let (author, consumer, _head) = missing_head_remote_has_it();
    author.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    author.bit("tag");
    author.bit("export");
    assert_eq!(
        show_id(&consumer, &format!("{R}/comp1")),
        format!("{R}/comp1@0.0.1")
    );
}

#[test]
fn envs_with_core_env_does_not_fetch_the_core_env() {
    let h = Helper::new();
    h.populate(1);
    let out = h.bit("envs list");
    assert!(out.contains("teambit.harmony/node"), "{out}");
    h.fails("cat-component teambit.harmony/node");
}
