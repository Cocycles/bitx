//! The scope components index (e2e/functionalities/components-index.e2e.ts): `.bit/index.json` after tag, export,
//! remove and import; an index emptied by hand; an index with an entry the scope doesn't have.
//!
//! Already covered by `status_deps.rs::the_scope_components_index`: "should save the component in the index.json
//! file", "should create a new record with the new scope", "should remove the record from index.json" and "should
//! populate the index.json". This file ports the rest.
//!
//! Translation notes:
//! - `listLocalScopeParsed()` is `bit list --local-scope --json` (the local scope's components, read through
//!   index.json). bitx's `list` has no `--local-scope`; it lists the workspace's components, which here are the same
//!   components, so it's `list --json`.
//! - legacy treats index.json as a cache it trusts: an emptied index hides the components from `list`, and an entry
//!   the scope doesn't have makes the first command throw `OutdatedIndexJson` (and fix the index). bitx writes
//!   index.json for legacy's sake but never reads it to find a workspace scope's components, so those two cases are
//!   `#[ignore = "by design: …"]`; their legacy assertions are kept.
//! - `catScope()` is `bit cat-scope --json`, which bitx doesn't have.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn index(h: &Helper) -> Vec<Value> {
    let v: Value = serde_json::from_str(&h.read(".bit/index.json")).unwrap();
    v["components"].as_array().cloned().unwrap_or_default()
}

fn write_index(h: &Helper, components: Vec<Value>) {
    h.write(
        ".bit/index.json",
        &serde_json::to_string_pretty(&json!({ "components": components, "lanes": [] })).unwrap(),
    );
}

fn list(h: &Helper) -> Vec<Value> {
    h.json("list").as_array().cloned().unwrap_or_default()
}

/// `createComponentBarFoo` + `addComponentBarFoo` + `tagComponentBarFoo`.
fn bar_foo_tagged(h: &Helper) {
    h.bar_foo();
    h.bit("tag bar/foo");
}

/// after tagging a component › after exporting the component › bit list should show only one component
#[test]
fn after_export_list_shows_one_component() {
    let h = Helper::with_remote(R);
    bar_foo_tagged(&h);
    h.bit("export");
    let list = list(&h);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(list[0]["id"].as_str().unwrap().contains(R), "{list:?}");
}

/// changing the index.json file manually to be empty (before): bar/foo tagged, `list` shows it, then index.json is
/// written empty.
fn emptied_index() -> Helper {
    let h = Helper::new();
    bar_foo_tagged(&h);
    assert_eq!(list(&h).len(), 1);
    write_index(&h, vec![]);
    h
}

/// changing the index.json file manually to be empty › bit list should show zero results as it uses the index.json
/// file
#[test]
#[ignore = "by design: bitx doesn't read .bit/index.json to find the scope's components, so an emptied index hides nothing"]
fn emptied_index_list_shows_nothing() {
    let h = emptied_index();
    assert_eq!(list(&h).len(), 0);
}

/// changing the index.json file manually to be empty › bit cat-scope should still show the component as it should not
/// be affected by the cache
#[test]
#[ignore = "bitx missing: cat-scope"]
fn emptied_index_cat_scope_shows_the_component() {
    let h = emptied_index();
    let cat = h.json("cat-scope");
    assert_eq!(cat.as_array().map(Vec::len), Some(1), "{cat}");
}

/// changing the index.json file manually to be empty › running bit init --reset › should rebuild index.json with the
/// missing components
#[test]
fn init_reset_rebuilds_the_index() {
    let h = emptied_index();
    h.bit("init --reset");
    assert_eq!(index(&h).len(), 1, "{:?}", index(&h));
}

/// outdated / out-of-sync index.json › adding a non-exist component to index.json › bit status should throw an error
/// for the first time and then should work on the second run
#[test]
#[ignore = "by design: bitx doesn't trust .bit/index.json as a cache, so a stale entry raises no OutdatedIndexJson (status works on the first run)"]
fn an_outdated_index_throws_once() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    let with_bar_foo = index(&h);
    h.bit("reset bar/foo");
    write_index(&h, with_bar_foo);
    let first = h.fails("status");
    assert!(first.contains("bar/foo"), "{first}");
    h.bit("status");
}
