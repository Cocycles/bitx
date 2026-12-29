//! `bitx env update <env>`: the env's latest version is set on every workspace component that uses it, whichever
//! version each was on.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// node-env exported at 0.0.1 and 0.0.2, comp1 and comp2 exported on 0.0.2, both imported into a second workspace
/// (which loads envs from their roots, as a new workspace does): (the first workspace, which owns the case's
/// directory, and the second).
fn two_env_versions_exported() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    // (a harmony-style env, loaded from its package as any env from bit.cloud is)
    h.write("node-env/node-env.bit-env.ts", "export class NodeEnv {\n  name = 'node-env';\n}\n\nexport default new NodeEnv();\n");
    h.write("node-env/index.ts", "export { NodeEnv } from './node-env.bit-env';\n");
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

fn envs_in_use(w: &Helper) -> Value {
    serde_json::from_str(&w.bit("env list --json")).unwrap()
}

#[test]
fn update_moves_every_user_of_the_env_to_its_latest_version() {
    let (_h, w) = two_env_versions_exported();
    w.bit(&format!("env set comp1 {R}/node-env@0.0.1"));
    assert!(envs_in_use(&w).as_array().unwrap().iter().any(|e| e["env"] == format!("{R}/node-env@0.0.1")));

    // (given with or without a version: the latest is the target either way)
    let out = w.bit(&format!("env update {R}/node-env@0.0.1"));
    assert!(out.contains("comp1"), "{out}");
    let envs = envs_in_use(&w);
    let on_env: Vec<&Value> = envs.as_array().unwrap().iter().filter(|e| e["env"].as_str().unwrap().starts_with(&format!("{R}/node-env"))).collect();
    assert_eq!(on_env.len(), 1, "{envs}");
    assert_eq!(on_env[0]["env"], format!("{R}/node-env@0.0.2"));
    assert_eq!(on_env[0]["components"].as_array().unwrap().len(), 2);

    // nothing left to update
    assert!(w.bit(&format!("env update {R}/node-env")).contains("nothing to change"));
}

#[test]
fn update_of_an_env_no_component_uses_fails() {
    let (_h, w) = two_env_versions_exported();
    let out = w.run("env update some-scope/unused-env");
    assert!(!out.ok);
    assert!(out.out.contains("no workspace component uses"), "{}", out.out);
}
