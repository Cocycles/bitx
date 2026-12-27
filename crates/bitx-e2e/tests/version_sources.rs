//! A Version in the local scope comes with its files (its Source objects), as legacy's fetch brings them: Bit's runtime
//! loads a component's files with its Version and never fetches what the local scope lacks - an env whose Version was
//! there without them failed every `bitx run` ("failed loading file … The Source object is missing from the local
//! scope"). A main head bitx fetched only to trace (`env set` on an env's bare id, `aspect set`, `show`) was written
//! that way. A scope already left so is repaired by `import <id>@<version> --objects`, and `bitx run` fetches the
//! files Bit's runtime finds missing.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";

fn object_path(h: &Helper, hash: &str) -> std::path::PathBuf {
    h.ws.join(".bit/objects").join(&hash[..2]).join(&hash[2..])
}

/// The files (Source hashes) of `id`'s Version at `tag`, from the workspace's local scope.
fn version_files(h: &Helper, id: &str, tag: &str) -> (String, Vec<String>) {
    let model = h.json(&format!("cat-component {id}"));
    let hash = model["versions"][tag].as_str().unwrap_or_else(|| panic!("{id} has no {tag} locally: {model}")).to_string();
    let ver: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    let files: Vec<String> = ver["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect();
    assert!(!files.is_empty(), "{id}@{tag} has no files: {ver}");
    (hash, files)
}

/// node-env exported at 0.0.1, imported (objects only) into a second workspace, then tagged 0.0.2 and exported from
/// the first: the second workspace's local scope has the env's Component at 0.0.1, the remote's head is 0.0.2.
fn env_moved_on_the_remote() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("node-env/node-env.bit-env.ts", "export class NodeEnv {\n  name = 'node-env';\n}\n\nexport default new NodeEnv();\n");
    h.write("node-env/index.ts", "export { NodeEnv } from './node-env.bit-env';\n");
    h.bit("add node-env");
    h.bit("env set node-env teambit.envs/env");
    h.bit("tag -m first");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("import {R}/node-env --objects"));
    h.write("node-env/node-env.bit-env.ts", "export class NodeEnv {\n  name = 'node-env';\n  version = 2;\n}\n\nexport default new NodeEnv();\n");
    h.bit("tag node-env -m second");
    h.bit("export");
    (h, w)
}

/// `env set` on an env's bare id configures the remote's latest version: the local scope gets that Version with its
/// files (it got the Version alone, which Bit's runtime then failed to load).
#[test]
fn env_set_to_an_envs_latest_version_brings_its_files() {
    let (_h, w) = env_moved_on_the_remote();
    w.write("comp1/index.ts", "export const a: number = 1;\n");
    w.bit("add comp1");
    w.bit(&format!("env set comp1 {R}/node-env"));
    assert!(w.read(".bitmap").contains(&format!("{R}/node-env@0.0.2")), "{}", w.read(".bitmap"));
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.2");
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.2's file {f} isn't in the local scope");
    }
}

/// Any fetch of main's heads that moves a local Component to a head the scope lacks (`show --remote` here) writes
/// the head's Version with its files.
#[test]
fn a_main_head_fetched_comes_with_its_files() {
    let (_h, w) = env_moved_on_the_remote();
    w.bit(&format!("show {R}/node-env --remote"));
    let model = w.json(&format!("cat-component {R}/node-env"));
    assert_eq!(model["head"], model["versions"]["0.0.2"], "{model}");
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.2");
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.2's file {f} isn't in the local scope");
    }
}

/// A scope left with a Version without its files (by an older bitx): `import <id>@<version> --objects` brings them -
/// the repair Bit's runtime's error names.
#[test]
fn import_objects_brings_the_files_a_local_version_lacks() {
    let (_h, w) = env_moved_on_the_remote();
    w.bit(&format!("import {R}/node-env@0.0.2 --objects"));
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.2");
    for f in &files {
        std::fs::remove_file(object_path(&w, f)).unwrap();
    }
    w.bit(&format!("import {R}/node-env@0.0.2 --objects"));
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.2's file {f} is still missing");
    }
}

/// A stand-in Bit runtime whose legacy scope fails to load a component the way Bit's does when a Source object is
/// missing, until its importer fetched that object (`importManyObjects`). `loadBit` loads `acme.x/env@1.0.0` and
/// records what happened in `loaded.json`.
fn stand_in_runtime_missing_a_source(h: &Helper) {
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    h.write("node_modules/@teambit/scope/package.json", &json!({ "name": "@teambit/scope", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write("node_modules/@teambit/scope/index.js", "module.exports = {};\n");
    h.write("node_modules/@teambit/legacy.scope/package.json", &json!({ "name": "@teambit/legacy.scope", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write(
        "node_modules/@teambit/legacy.scope/index.js",
        r#"const have = new Set(['version-hash']);
const asked = [];
class Ref { constructor(h) { this.hash = h; } toString() { return this.hash; } }
const objects = { has: async (ref) => have.has(ref.toString()) };
class Scope {
  constructor() {
    this.objects = objects;
    this.scopeImporter = { importManyObjects: async (grouped) => { asked.push(grouped); for (const hs of Object.values(grouped)) hs.forEach((x) => have.add(x)); } };
  }
  async getModelComponent(id) {
    return { scope: 'acme.x', toComponentVersion: () => ({ getVersion: async () => ({ files: [{ file: new Ref('source-hash'), relativePath: 'env.ts' }] }) }) };
  }
  async getConsumerComponent(id) {
    if (!have.has('source-hash')) throw new Error(`failed loading file env.ts (ref: source-hash) from the model of ${id.toString()}.\nThe Source object is missing from the local scope.`);
    return { id: id.toString() };
  }
}
module.exports = { Scope, asked };
"#,
    );
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  const { Scope, asked } = require('@teambit/legacy.scope');
  const id = { scope: 'acme.x', version: '1.0.0', toString: () => 'acme.x/env@1.0.0' };
  let loaded = null, error = null;
  try { loaded = await new Scope().getConsumerComponent(id); } catch (e) { error = e.message; }
  fs.writeFileSync(path.join(ws, 'loaded.json'), JSON.stringify({ loaded, error, asked }));
  process.exit(0);
};
"#,
    );
}

/// `bitx run` on a scope that has a Version without its files: Bit's runtime fetches the missing Source objects from
/// the component's scope and loads it (it failed the run).
#[test]
fn run_fetches_the_files_bits_runtime_finds_missing() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_runtime_missing_a_source(&h);
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    let seen: Value = serde_json::from_str(&h.read("loaded.json")).expect("the stand-in runtime didn't run");
    assert_eq!(seen["error"], Value::Null, "{seen}");
    assert_eq!(seen["loaded"]["id"], "acme.x/env@1.0.0", "{seen}");
    assert_eq!(seen["asked"], json!([{ "acme.x": ["source-hash"] }]), "{seen}");
}
