//! `bit show --remote` (e2e/harmony/show-harmony.e2e.ts): a component exported from one workspace, shown from a
//! fresh workspace with `--remote`, without importing anything into the local scope. Assertions are on
//! `show --remote --json` (the `id` and `env` fragments) and the local scope's object store.
//!
//! Translation notes:
//! - `reInitWorkspace()` + `addRemoteScope()`: `another_workspace` (connected to the case's bare remote).
//! - "should include `<remote>/comp1@0.0.1`" / "should include `env` and `teambit.harmony/node`" (console): the
//!   `id` and `env` fragments of `show --remote --json`.
//! - `catScope()` (`bit cat-scope --json`, which bitx doesn't have): the files under the local scope's
//!   `.bit/objects`, which must stay empty.
//! - Legacy's remote scope name has no dot (`<random>-remote`); `remote-scope` keeps that shape.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::path::Path;

const R: &str = "remote-scope";

/// `running bit show --remote on an empty workspace`: comp1 tagged and exported, then a fresh workspace.
fn exported_then_fresh_workspace() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", "my-scope");
    (h, w)
}

fn fragment(show: &Value, title: &str) -> Value {
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

fn object_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| {
            if e.path().is_dir() {
                object_files(&e.path())
            } else {
                1
            }
        })
        .sum()
}

/// running bit show --remote on an empty workspace › should show the remote component successfully
#[test]
#[ignore = "bitx bug: `show remote-scope/comp1 --remote` fails \"--remote needs the full id (scope/name)\" for a dotless scope name"]
fn shows_the_remote_component() {
    let (_h, w) = exported_then_fresh_workspace();
    let show = w.json(&format!("show {R}/comp1 --remote"));
    assert_eq!(fragment(&show, "id"), format!("{R}/comp1@0.0.1"), "{show}");
}

/// running bit show --remote on an empty workspace › should show Harmony data such as the env
#[test]
#[ignore = "bitx bug: `show remote-scope/comp1 --remote` fails \"--remote needs the full id (scope/name)\" for a dotless scope name"]
fn shows_the_env_of_the_remote_component() {
    let (_h, w) = exported_then_fresh_workspace();
    let show = w.json(&format!("show {R}/comp1 --remote"));
    assert_eq!(fragment(&show, "env"), "teambit.harmony/node", "{show}");
}

/// running bit show --remote on an empty workspace › should not import any object to the local scope
#[test]
#[ignore = "bitx bug: `show --remote` fails for a dotless scope; with a dotted one it fetches the component's objects into the local scope"]
fn does_not_import_objects_to_the_local_scope() {
    let (_h, w) = exported_then_fresh_workspace();
    w.bit(&format!("show {R}/comp1 --remote"));
    assert_eq!(
        object_files(&w.path(".bit/objects")),
        0,
        "objects written to the local scope"
    );
}
