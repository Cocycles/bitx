//! A manifest-mode workspace fresh from git: its files and bit.lock, an empty local scope. The first command that reads
//! components fetches the exported versions bit.lock records (what `bitx import` does), so `status` after
//! `git clone` + `pnpm install` lists the units instead of "objects missing".

use crate::common;

use common::Helper;
use std::fs;

const R: &str = "remote-scope";

fn files(h: &Helper) {
    h.write("package.json", r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/oven/package.json", r#"{ "name": "oven", "version": "2.3.0", "main": "index.ts" }"#);
    h.write("packages/oven/index.ts", "export function bake(minutes: number): string { return `baked ${minutes}`; }\n");
}

#[test]
fn the_first_status_after_a_clone_fetches_the_versions_bit_lock_records() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    files(&h);
    h.bit("tag -m first");
    h.bit("export");

    // the clone: the same files and bit.lock, a local scope of its own (empty), the same remote
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();

    // (the suite's BITX_BIT_CLOUD=off, as CI runs it: a scope directory remote is the workspace's own, still fetched)
    let first = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]);
    assert!(first.ok, "{}", first.out);
    let out = first.out;
    assert!(out.contains("fetching 1 component version recorded in bit.lock"), "{out}");
    assert!(!out.contains("objects missing"), "{out}");
    assert!(out.contains("oven"), "{out}");
    // fetched once: the next command has nothing to fetch
    let again = c.bit("status");
    assert!(!again.contains("fetching"), "{again}");
    assert!(!again.contains("objects missing"), "{again}");
}

/// with bit.cloud off, a scope that isn't one of the workspace's own remotes (it would be bit.cloud's) isn't fetched
#[test]
fn bit_cloud_off_fetches_nothing_from_bit_cloud() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    files(&h);
    h.bit("tag -m first");
    h.bit("export");
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();
    // the clone without the remote: remote-scope would be looked up on bit.cloud
    let scope_json = c.path(".bit/scope.json");
    let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&scope_json).unwrap()).unwrap();
    v["remotes"] = serde_json::json!({});
    fs::write(&scope_json, v.to_string()).unwrap();
    let out = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]).out;
    assert!(!out.contains("fetching"), "{out}");
    assert!(out.contains("objects missing"), "{out}");
}
