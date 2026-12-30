//! A Version in the local scope comes with its files (its Source objects), as legacy's fetch brings them: Bit's runtime
//! loads a component's files with its Version and never fetches what the local scope lacks - an env whose Version was
//! there without them failed every `bitx run` ("failed loading file … The Source object is missing from the local
//! scope"). A main head bitx fetched only to trace (`env set` on an env's bare id, `aspect set`, `show`) was written
//! that way. A scope already left so is repaired by `import <id>@<version> --objects`; `bitx run` and `env get` fetch
//! the files of the env versions Bit will load before it starts, and Bit's runtime fetches any it still finds missing.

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

/// A main head whose Version is in the local scope without its files (a Version fetched as history - `log`, a merge's
/// compare - or left by an older bitx): a fetch of main's heads brings its files, as it does for a head the scope
/// lacks (it took the Version's presence for the head's, and fetched nothing).
#[test]
fn a_main_head_here_without_its_files_gets_them_when_heads_are_fetched() {
    let (_h, w) = env_moved_on_the_remote();
    w.bit(&format!("import {R}/node-env@0.0.2 --objects"));
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.2");
    for f in &files {
        std::fs::remove_file(object_path(&w, f)).unwrap();
    }
    w.bit(&format!("show {R}/node-env --remote"));
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.2's file {f} is still missing");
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

/// A stand-in Bit runtime that loads a component from the scope the way Bit 2.2.164 does, down to where its files
/// are read: `loadBit` → @teambit/scope's ScopeComponentLoader.createStateFromVersion → legacy Scope
/// .getConsumerComponent → ComponentVersion.toConsumer → @teambit/objects' ModelComponent.toConsumerComponent, which
/// throws Bit's error for a file the object store (`.bit/objects`, on disk) lacks. Its packages are laid out as Bit's:
/// `exports` that don't list `package.json`, the legacy scope's importer kept per scope (ScopeComponentsImporter
/// .instancePerScope). The importer records what it's asked for (`importManyObjects`) and writes those objects. The
/// component (`id`@`version`, its files' hashes) comes from `standin.json`; what happened goes to `loaded.json`.
fn stand_in_runtime(h: &Helper, id: &str, version: &str, files: &[String]) {
    let exports = json!({ ".": { "node": { "require": "./dist/index.js" }, "default": "./dist/index.js" }, "./dist/*": "./dist/*" });
    for name in ["bit", "scope", "legacy.scope", "objects"] {
        h.write(&format!("node_modules/@teambit/{name}/package.json"), &json!({ "name": format!("@teambit/{name}"), "version": "1.0.0", "main": "dist/index.js", "exports": exports }).to_string());
    }
    let (scope, name) = id.split_once('/').unwrap();
    h.write("standin.json", &json!({ "scope": scope, "name": name, "version": version, "files": files }).to_string());
    h.write(
        "node_modules/@teambit/objects/dist/index.js",
        r#"const fs = require('fs');
const path = require('path');
class Ref { constructor(h) { this.hash = h; } toString() { return this.hash; } }
class Repository {
  constructor(dir) { this.dir = dir; }
  objectPath(ref) { const h = ref.toString(); return path.join(this.dir, h.slice(0, 2), h.slice(2)); }
  async has(ref) { return fs.existsSync(this.objectPath(ref)); }
}
class ModelComponent {
  constructor(info) { this.scope = info.scope; this.name = info.name; this.info = info; }
  id() { return `${this.scope}/${this.name}`; }
  toComponentVersion(version) {
    return {
      version,
      getVersion: async () => ({ files: this.info.files.map((h, i) => ({ file: new Ref(h), relativePath: `file-${i}.ts` })) }),
      toConsumer: (repo) => this.toConsumerComponent(version, this.scope, repo),
    };
  }
  async toConsumerComponent(versionStr, scopeName, repository) {
    const version = await this.toComponentVersion(versionStr).getVersion(repository);
    for (const f of version.files) {
      if (!(await repository.has(f.file))) throw new Error(`failed loading file ${f.relativePath} (ref: ${f.file}) from the model of ${this.id()}@${versionStr}.\nThe Source object is missing from the local scope.\nTo fix, run:\nbit import ${this.id()}@${versionStr} --objects --all-history`);
    }
    return { id: `${this.id()}@${versionStr}` };
  }
}
module.exports = { Ref, Repository, ModelComponent };
"#,
    );
    h.write(
        "node_modules/@teambit/legacy.scope/dist/index.js",
        r#"const fs = require('fs');
const path = require('path');
const { ModelComponent } = require('@teambit/objects');
const asked = [];
class ScopeComponentsImporter {
  static instancePerScope = {};
  static getInstance(scope) {
    if (!this.instancePerScope[scope.name]) this.instancePerScope[scope.name] = new ScopeComponentsImporter(scope);
    return this.instancePerScope[scope.name];
  }
  constructor(scope) { this.scope = scope; this.repo = scope.objects; }
  async importManyObjects(grouped) {
    asked.push(grouped);
    for (const hashes of Object.values(grouped)) {
      for (const h of hashes) {
        const p = this.repo.objectPath(h);
        fs.mkdirSync(path.dirname(p), { recursive: true });
        fs.writeFileSync(p, 'fetched');
      }
    }
  }
}
class Scope {
  constructor(name, objects, info) {
    this.name = name;
    this.objects = objects;
    this.info = info;
    this.scopeImporter = ScopeComponentsImporter.getInstance(this);
  }
  async getModelComponent() { return new ModelComponent(this.info); }
  // (as Bit's: the promise returned, not awaited - its stack trace skips this frame)
  async getConsumerComponent(id) {
    const model = await this.getModelComponent(id);
    return model.toComponentVersion(id.version).toConsumer(this.objects);
  }
}
module.exports = { Scope, ScopeComponentsImporter, asked };
"#,
    );
    h.write(
        "node_modules/@teambit/scope/dist/index.js",
        r#"class ScopeComponentLoader {
  constructor(scope) { this.scope = scope; }
  async createStateFromVersion(id) { return this.scope.legacyScope.getConsumerComponent(id); }
}
module.exports = { ScopeComponentLoader };
"#,
    );
    h.write("node_modules/@teambit/bit/dist/index.js", "module.exports = {};\n");
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  const info = JSON.parse(fs.readFileSync(path.join(ws, 'standin.json'), 'utf8'));
  const { Repository } = require('@teambit/objects');
  const { Scope, asked } = require('@teambit/legacy.scope');
  const { ScopeComponentLoader } = require('@teambit/scope');
  const legacyScope = new Scope('local', new Repository(path.join(ws, '.bit', 'objects')), info);
  const id = { scope: info.scope, name: info.name, version: info.version, toString: () => `${info.scope}/${info.name}@${info.version}` };
  let loaded = null, error = null;
  try { loaded = await new ScopeComponentLoader({ legacyScope }).createStateFromVersion(id); } catch (e) { error = e.message; }
  fs.writeFileSync(path.join(ws, 'loaded.json'), JSON.stringify({ loaded, error, asked }));
  process.exit(0);
};
"#,
    );
}

/// Whether a case that needs `what` runs: skipped where it's missing, except in CI (`CI` set), where its absence fails
/// the case instead of passing it unrun.
fn available(what: &str, here: bool) -> bool {
    if !here {
        assert!(std::env::var("CI").map_or(true, |v| v.is_empty() || v == "0" || v == "false"), "CI is set but {what} isn't here: the case would pass without running");
    }
    here
}

fn has_node() -> bool {
    available("Node.js", Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()))
}

/// node-env exported at 0.0.1; a second workspace with an app on it (`env set` at that version), whose local scope
/// then loses the env's files (as an older bitx left one): the env's Version is there, its Source objects aren't.
/// Returns that workspace and the files' hashes.
fn app_on_an_env_without_its_files() -> (Helper, Helper, Vec<String>) {
    let h = Helper::with_remote(R);
    h.write("node-env/node-env.bit-env.ts", "export class NodeEnv {\n  name = 'node-env';\n}\n\nexport default new NodeEnv();\n");
    h.write("node-env/index.ts", "export { NodeEnv } from './node-env.bit-env';\n");
    h.bit("add node-env");
    h.bit("env set node-env teambit.envs/env");
    h.bit("tag -m first");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("import {R}/node-env --objects"));
    w.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    w.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    w.bit("add my-app");
    w.bit(&format!("env set my-app {R}/node-env@0.0.1"));
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.1");
    for f in &files {
        std::fs::remove_file(object_path(&w, f)).unwrap();
    }
    (h, w, files)
}

/// `bitx run` on a scope whose env Version lacks its files: bitx fetches them from the env's scope before it starts
/// Bit's runtime, which then loads the env (it failed the run: "The Source object is missing from the local scope").
#[test]
fn run_fetches_an_envs_missing_files_before_bits_runtime_loads_it() {
    if !has_node() {
        return;
    }
    let (_h, w, files) = app_on_an_env_without_its_files();
    stand_in_runtime(&w, &format!("{R}/node-env"), "0.0.1", &files);
    let r = w.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.1's file {f} is still missing: {}", r.out);
    }
    let seen: Value = serde_json::from_str(&w.read("loaded.json")).expect("the stand-in runtime didn't run");
    assert_eq!(seen["error"], Value::Null, "{seen}");
    assert_eq!(seen["loaded"]["id"], format!("{R}/node-env@0.0.1"), "{seen}");
    // (bitx brought them: Bit's runtime had nothing to fetch)
    assert_eq!(seen["asked"], json!([]), "{seen}");
}

/// Bit's runtime's own fallback, where bitx's fetch before it didn't run (`BITX_VERSION_SOURCES=off`): the files it
/// finds missing as it loads the component from the scope (ModelComponent.toConsumerComponent, reached through
/// ScopeComponentLoader as Bit's aspect loading does) are fetched by the scope's importer, once, and the load tried
/// again.
#[test]
fn run_fetches_the_files_bits_runtime_finds_missing() {
    if !has_node() {
        return;
    }
    let (_h, w, files) = app_on_an_env_without_its_files();
    stand_in_runtime(&w, &format!("{R}/node-env"), "0.0.1", &files);
    let r = w.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off"), ("BITX_VERSION_SOURCES", "off")]);
    assert!(r.ok, "{}", r.out);
    let seen: Value = serde_json::from_str(&w.read("loaded.json")).expect("the stand-in runtime didn't run");
    assert_eq!(seen["error"], Value::Null, "{seen}");
    assert_eq!(seen["loaded"]["id"], format!("{R}/node-env@0.0.1"), "{seen}");
    let mut wanted = files.clone();
    wanted.sort();
    let mut asked: Vec<String> = seen["asked"][0][R].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(String::from)).collect();
    asked.sort();
    assert_eq!(seen["asked"].as_array().map(|a| a.len()), Some(1), "{seen}");
    assert_eq!(asked, wanted, "{seen}");
}

/// `bitx env get` heals the same scope before Bit's runtime loads the env, in the real runtime (the user's
/// ~/.bitx/runtime, linked into the case's HOME; skipped without it): the env's files are back and no load fails on
/// them.
#[test]
fn env_get_fetches_an_envs_missing_files_in_the_real_runtime() {
    if !has_node() || !real_runtime_installed() {
        return;
    }
    let (_h, w, files) = app_on_an_env_without_its_files();
    let r = w.run_with("env get my-app", &[("BITX_BIT_CLOUD", "off")]);
    assert!(!r.out.contains("The Source object is missing"), "{}", r.out);
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("{R}/node-env@0.0.1: {} of its files missing from the local scope, fetching them from {R}", files.len())), "{}", r.out);
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.1's file {f} is still missing: {}", r.out);
    }
}

/// The real runtime's fallback alone (`BITX_VERSION_SOURCES=off`): Bit's runtime fetches the env's files it finds
/// missing from the env's scope (a scope directory here) and loads it.
#[test]
fn bits_runtime_fetches_an_envs_missing_files_itself_in_the_real_runtime() {
    if !has_node() || !real_runtime_installed() {
        return;
    }
    let (_h, w, files) = app_on_an_env_without_its_files();
    let r = w.run_with("env get my-app", &[("BITX_BIT_CLOUD", "off"), ("BITX_VERSION_SOURCES", "off")]);
    assert!(!r.out.contains("The Source object is missing"), "{}", r.out);
    assert!(r.out.starts_with(&format!("Environment: {R}/node-env@0.0.1\n")), "the env didn't load: {}", r.out);
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.1's file {f} is still missing: {}", r.out);
    }
}

/// Whether bitx's Bit runtime is installed on this machine (the harness links it into each case's HOME).
fn real_runtime_installed() -> bool {
    // (the home bitx itself takes: platform::home_dir, USERPROFILE on Windows)
    #[allow(deprecated)]
    let home = std::env::home_dir().unwrap_or_default();
    available("bitx's Bit runtime (~/.bitx/runtime)", std::fs::read_dir(home.join(".bitx/runtime")).into_iter().flatten().flatten().any(|e| e.path().join("node_modules/@teambit/bit/dist/load-bit.js").exists()))
}

/// An env the workspace configures nowhere, only recorded by a workspace component's version (an app imported with
/// its env): bitx finds it there and fetches its missing files before Bit's runtime loads it.
#[test]
fn run_fetches_the_missing_files_of_the_env_a_components_version_records() {
    if !has_node() {
        return;
    }
    let h = Helper::with_remote(R);
    h.write("node-env/node-env.bit-env.ts", "export class NodeEnv {\n  name = 'node-env';\n}\n\nexport default new NodeEnv();\n");
    h.write("node-env/index.ts", "export { NodeEnv } from './node-env.bit-env';\n");
    h.bit("add node-env");
    h.bit("env set node-env teambit.envs/env");
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    h.bit(&format!("env set my-app {R}/node-env"));
    h.bit("tag -m first");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("import {R}/my-app"));
    w.bit(&format!("import {R}/node-env --objects"));
    assert!(!w.read(".bitmap").contains("node-env"), "the env is configured in .bitmap: {}", w.read(".bitmap"));
    let (_, files) = version_files(&w, &format!("{R}/node-env"), "0.0.1");
    for f in &files {
        std::fs::remove_file(object_path(&w, f)).unwrap();
    }
    stand_in_runtime(&w, &format!("{R}/node-env"), "0.0.1", &files);
    let r = w.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    for f in &files {
        assert!(object_path(&w, f).is_file(), "{R}/node-env@0.0.1's file {f} is still missing: {}", r.out);
    }
    let seen: Value = serde_json::from_str(&w.read("loaded.json")).expect("the stand-in runtime didn't run");
    assert_eq!(seen["error"], Value::Null, "{seen}");
    assert_eq!(seen["asked"], json!([]), "{seen}");
}

fn remote_object(h: &Helper, hash: &str) -> std::path::PathBuf {
    h.root.join(R).join("objects").join(&hash[..2]).join(&hash[2..])
}

/// The env's scope lost its files too: bitx says which version it couldn't complete and the command goes on (Bit's
/// runtime reports the load). The next run doesn't ask the scope again (a day's backoff) nor say it again.
#[test]
fn heal_with_files_gone_from_the_remote_warns() {
    if !has_node() {
        return;
    }
    let (h, w, files) = app_on_an_env_without_its_files();
    for f in &files {
        let _ = std::fs::remove_file(remote_object(&h, f));
    }
    stand_in_runtime(&w, &format!("{R}/node-env"), "0.0.1", &files);
    let r = w.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(!r.out.contains("panicked"), "{}", r.out);
    assert!(r.out.contains("didn't return them"), "{}", r.out);
    let again = w.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(!again.out.contains("panicked"), "{}", again.out);
    assert!(!again.out.contains("fetching them from"), "asked the scope again: {}", again.out);
}

/// The real runtime's fallback is what fetched the files (its own line, which `env get` passes on), not anything else
/// `env get` does.
#[test]
fn real_runtime_fallback_is_what_fetched() {
    if !has_node() || !real_runtime_installed() {
        return;
    }
    let (_h, w, files) = app_on_an_env_without_its_files();
    let r = w.run_with("env get my-app", &[("BITX_BIT_CLOUD", "off"), ("BITX_VERSION_SOURCES", "off")]);
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains(&format!("{R}/node-env@0.0.1: {} of its files missing from the local scope, fetching them from {R}", files.len())), "{}", r.out);
}

/// A main head whose Version is here without its files, which its scope lost too: a fetch of the heads says so but
/// doesn't fail `show --remote` (which doesn't need the files), and the component stays at that head.
#[test]
fn head_without_files_remote_lost_files() {
    let (h, w) = env_moved_on_the_remote();
    w.bit(&format!("import {R}/node-env@0.0.2 --objects"));
    let (hash, files) = version_files(&w, &format!("{R}/node-env"), "0.0.2");
    for f in &files {
        std::fs::remove_file(object_path(&w, f)).unwrap();
        let _ = std::fs::remove_file(remote_object(&h, f));
    }
    let r = w.run_with(&format!("show {R}/node-env --remote"), &[]);
    assert!(r.ok, "{}", r.out);
    // (logged, not on stderr: what parses a command's output takes any stderr for a failure)
    assert!(!r.out.contains("didn't come"), "{}", r.out);
    assert!(w.run_with("status", &[]).ok);
    let model = w.json(&format!("cat-component {R}/node-env"));
    assert_eq!(model["head"], Value::String(hash), "{model}");
}
