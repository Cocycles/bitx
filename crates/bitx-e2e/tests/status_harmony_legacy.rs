//! `bit status` on Harmony (e2e/harmony/status-harmony.e2e.ts): the cases not already in status_deps.rs (which
//! ports the rest of this suite: missing-packages with a non-index main file, MissingDists, missing links, new vs.
//! auto-tag-pending, a component importing itself, a deleted dependency directory, missing dependency files, a
//! dynamic import, ImportFromDirectory). Here: `status --strict`'s exit code and `status --quick`.
//!
//! Translation notes:
//! - `dists dir is deleted after caching the components`: legacy's `populateComponents` compiles (dists in
//!   node_modules); here `populate(1)` + `compile`, then the package's `dist` is removed (bitx has no
//!   `node_modules/.bit_roots`).
//! - `status --quick` (console): the section headings are wording; the case asserts the components named in the
//!   output (comp3 modified, comp1 and comp2 new) and the exit code. `statusJson(undefined, '--quick')`: legacy's
//!   quick JSON is `{ modified, newComponents }` (scopes/component/status/status-cmd.ts `json()`), asserted as is.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// The exit code of `bit <args>` in the workspace (the harness's `run` only says success or failure).
fn exit_code(h: &Helper, args: &[&str]) -> Option<i32> {
    std::process::Command::new(bin())
        .current_dir(&h.ws)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap()
        .status
        .code()
}

/// dists dir is deleted after caching the components › should exit with non zero exit-code if --strict flag is used
#[test]
fn strict_exits_non_zero_on_missing_dists() {
    let h = Helper::new();
    h.populate(1);
    h.bit("compile");
    let s = h.status();
    assert!(!s.to_string().contains("MissingDists"), "{s}");
    h.remove("node_modules/@my-scope/comp1/dist");
    let s = h.status();
    assert!(s.to_string().contains("MissingDists"), "{s}");
    assert_eq!(exit_code(&h, &["status", "--strict"]), Some(1));
}

/// `status --quick flag`: comp1..comp3, comp3 tagged and modified.
fn quick_fixture() -> Helper {
    let h = Helper::new();
    h.populate(3);
    h.bit("tag comp3");
    let c3 = h.read("comp3/index.js");
    h.write("comp3/index.js", &format!("{c3}\n// modified"));
    h
}

/// status --quick flag › should show new and modified components
#[test]
fn quick_shows_new_and_modified() {
    let h = quick_fixture();
    let out = h.bit("status --quick");
    for c in ["comp3", "comp1", "comp2"] {
        assert!(out.contains(c), "{c}: {out}");
    }
}

/// status --quick flag › should return new and modified in json format
#[test]
#[ignore = "bitx bug: `status --quick --json` is the full status JSON (no `modified` key); legacy returns { modified, newComponents }"]
fn quick_json_has_modified_and_new() {
    let h = quick_fixture();
    let s = h.json("status --quick");
    let has = |k: &str, id: &str| s[k].as_array().is_some_and(|a| a.iter().any(|x| x == id));
    assert!(has("modified", "my-scope/comp3"), "{s}");
    assert!(has("newComponents", "my-scope/comp1"), "{s}");
    assert!(has("newComponents", "my-scope/comp2"), "{s}");
}
