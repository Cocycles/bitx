//! A component on another version of an env than the rest of the workspace - older or newer, set with `bitx env set`
//! and not snapped yet - installs and builds with that version, as legacy loads each env version a component uses
//! from its own root (`.bit_roots/<env>@<version>`): the install lays that root out from the configured version (not
//! the stored Version's), and Bit's runtime loads it instead of falling back to teambit.harmony/node.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

/// node-env exported at 0.0.1 and 0.0.2, comp1 and comp2 exported on 0.0.2, both imported into a second workspace
/// (which loads envs from their roots, as a new workspace does): (the first workspace, which owns the case's
/// directory, and the second).
fn two_env_versions_exported() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    // (a harmony-style env, loaded from its package as any env from bit.cloud is)
    h.write(
        "node-env/node-env.bit-env.ts",
        "export class NodeEnv {\n  name = 'node-env';\n}\n\nexport default new NodeEnv();\n",
    );
    h.write(
        "node-env/index.ts",
        "export { NodeEnv } from './node-env.bit-env';\n",
    );
    h.write("comp1/index.ts", "export const a: number = 1;\n");
    h.write("comp2/index.ts", "export const b: number = 2;\n");
    h.bit("add node-env comp1 comp2");
    h.bit("env set node-env teambit.envs/env");
    h.bit(&format!("env set comp1 {R}/node-env"));
    h.bit(&format!("env set comp2 {R}/node-env"));
    h.bit("install");
    h.bit("tag -m first");
    // (the env's new tag auto-tags its users onto 0.0.2)
    h.bit("tag node-env --unmodified -m second");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("import {R}/comp1 {R}/comp2"));
    (h, w)
}

fn env_root_version(w: &Helper, ver: &str) -> Option<String> {
    let pj = w.path(&format!(
        "node_modules/.bit_roots/{R}_node-env@{ver}/node_modules/@{R}/node-env/package.json"
    ));
    let v: Value = serde_json::from_str(&fs::read_to_string(pj).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

fn links_user(w: &Helper, ver: &str, comp: &str) -> bool {
    fs::symlink_metadata(w.path(&format!(
        "node_modules/.bit_roots/{R}_node-env@{ver}/node_modules/@{R}/{comp}"
    )))
    .is_ok()
}

/// The build's output: it passed, built each component with the env version it's on, and loaded every env (none fell
/// back to teambit.harmony/node).
fn builds_on(w: &Helper, expected: &[&str]) {
    let out = w.run("build --unmodified");
    assert!(out.ok, "{}", out.out);
    assert!(
        !out.out.contains("couldn't load the env")
            && !out.out.contains("of env teambit.harmony/node"),
        "{}",
        out.out
    );
    for env in expected {
        assert!(
            out.out.contains(&format!("of env {R}/node-env@{env}")),
            "no component built on {env}:\n{}",
            out.out
        );
    }
}

/// comp2 moves to the older 0.0.1 while comp1 stays on 0.0.2: the install lays out 0.0.1's root with comp2 in it (it
/// laid out only the stored 0.0.2's, and Bit's runtime built comp2 with teambit.harmony/node, its tasks failing by the
/// dozen), and both build, each on its own env version. Back on the newer one, both build on it.
#[test]
fn two_components_on_two_versions_of_one_env_both_build() {
    let (_h, w) = two_env_versions_exported();
    w.bit("install");
    assert_eq!(env_root_version(&w, "0.0.2").as_deref(), Some("0.0.2"));
    builds_on(&w, &["0.0.2"]);

    w.bit(&format!("env set comp2 {R}/node-env@0.0.1"));
    w.bit("install");
    assert_eq!(env_root_version(&w, "0.0.1").as_deref(), Some("0.0.1"));
    assert!(links_user(&w, "0.0.1", "comp2"));
    assert!(links_user(&w, "0.0.2", "comp1"));
    builds_on(&w, &["0.0.1", "0.0.2"]);

    // and the other way round: comp1 down to 0.0.1, comp2 up to 0.0.2 again
    w.bit(&format!("env set comp1 {R}/node-env@0.0.1"));
    w.bit(&format!("env set comp2 {R}/node-env@0.0.2"));
    w.bit("install");
    assert!(links_user(&w, "0.0.1", "comp1"));
    assert!(links_user(&w, "0.0.2", "comp2"));
    builds_on(&w, &["0.0.1", "0.0.2"]);
}
