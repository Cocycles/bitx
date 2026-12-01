//! A manifest-mode workspace fresh from git: its files and bit.lock, an empty local scope. The first command that reads
//! components fetches the exported versions bit.lock records (what `bitx import` does), so `status` after
//! `git clone` + `pnpm install` lists the units instead of "objects missing".

mod common;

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

    let out = c.bit("status");
    assert!(out.contains("fetching 1 component version recorded in bit.lock"), "{out}");
    assert!(!out.contains("objects missing"), "{out}");
    assert!(out.contains("oven"), "{out}");
    // fetched once: the next command has nothing to fetch
    let again = c.bit("status");
    assert!(!again.contains("fetching"), "{again}");
    assert!(!again.contains("objects missing"), "{again}");
}

#[test]
fn bit_cloud_off_fetches_nothing() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    files(&h);
    h.bit("tag -m first");
    h.bit("export");
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();
    let out = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]);
    let text = out.out;
    assert!(!text.contains("fetching"), "{text}");
    assert!(text.contains("objects missing"), "{text}");
}
