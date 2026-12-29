//! An install with nothing to do is "already up to date" without planning (the recorded state's fingerprint), and
//! anything that changes what node_modules should be - or what it is - plans and lays it out again:
//! - a component's package.json (a dependency's version);
//! - bit.lock (another branch's, checked out);
//! - a package directory deleted from node_modules, a root's or only another package's dependency;
//! - a workspace env's env.jsonc (its peers' versions);
//! - the workspace moved to another directory (its component packages link the files where it was).
//! A link the last install made that's missing or points elsewhere (a root's, a component's own version) is linked
//! again on the fast path, without planning.

use crate::common;

use common::*;
use std::fs;

/// The local registry, serving `@ci/*`: @ci/a 1.0.0 and 1.1.0 (both depending on @ci/b), @ci/b, and the env peer at
/// 1.0.0 and 2.0.0. (returned: it serves while it lives)
fn registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(h, &Package::new("@ci/b", "1.0.0"));
    for v in ["1.0.0", "1.1.0"] {
        reg.publish(h, &Package::new("@ci/a", v).manifest(json!({ "dependencies": { "@ci/b": "1.0.0" } })));
    }
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(h, &Package::new("@ci/env-peer", v));
    }
    reg
}

/// comp1, requiring @ci/a, which the workspace policy has at `version`, installed.
fn installed(h: &Helper, version: &str) {
    h.write("comp1/index.js", "module.exports = require('@ci/a');\n");
    h.bit("add comp1");
    h.bit(&format!("install @ci/a@{version}"));
}

/// The version of the package node_modules resolves at `rel`.
fn version_at(h: &Helper, rel: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("{rel}/package.json"))).unwrap_or_else(|e| panic!("{rel}: {e}"));
    pj["version"].as_str().unwrap().to_string()
}

/// `bit install --log`: its output, and whether it planned (the fast path doesn't load the dependency graphs).
fn install(h: &Helper) -> (String, bool) {
    let out = h.bit("install --log");
    let planned = out.contains("loading dependency graphs");
    (out, planned)
}

#[test]
fn an_unchanged_workspace_is_up_to_date_without_planning() {
    let h = Helper::new();
    let _reg = registry(&h);
    installed(&h, "1.0.0");
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");
}

#[test]
fn a_changed_manifest_installs_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    installed(&h, "1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.0.0");
    let config = h.read("workspace.jsonc");
    assert!(config.contains("\"@ci/a\": \"1.0.0\""), "{config}");
    h.write("workspace.jsonc", &config.replace("\"@ci/a\": \"1.0.0\"", "\"@ci/a\": \"1.1.0\""));
    let (out, planned) = install(&h);
    assert!(planned && !out.contains("already up to date"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.1.0");
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");
}

/// bit.lock from another branch (the same ranges, other versions): installed as it says.
#[test]
fn a_changed_lock_installs_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    installed(&h, "^1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.1.0");
    let newest = h.read("bit.lock");
    let older = newest.replace("@ci/a@1.1.0", "@ci/a@1.0.0");
    assert_ne!(older, newest, "{newest}");
    // (the newer version's integrity dropped: the older one's is looked up, as the other branch would have recorded it)
    let mut lock: Value = serde_json::from_str(&older[older.find('{').unwrap()..]).unwrap();
    if let Some(entry) = lock["packages"]["resolved"].get_mut("@ci/a@1.0.0") {
        if let Some(o) = entry.as_object_mut() {
            o.remove("integrity");
        }
    }
    if let Some(i) = lock["packages"]["integrity"].as_object_mut() {
        i.remove("@ci/a@1.0.0");
    }
    h.write("bit.lock", &format!("{}{}\n", &older[..older.find('{').unwrap()], serde_json::to_string_pretty(&lock).unwrap()));
    let (out, planned) = install(&h);
    assert!(planned && !out.contains("already up to date"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.0.0", "{out}");
}

/// A package directory deleted from node_modules - a root's, or a package only another one depends on - is laid out
/// again by the next install.
#[test]
fn a_deleted_package_is_laid_out_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    installed(&h, "1.0.0");
    let b = h.path("node_modules/.pnpm/@ci+b@1.0.0/node_modules/@ci/b");
    assert!(b.join("package.json").is_file(), "@ci/b isn't laid out where expected");
    fs::remove_dir_all(&b).unwrap();
    let (out, planned) = install(&h);
    assert!(planned && !out.contains("already up to date"), "{out}");
    assert!(b.join("package.json").is_file(), "the deleted dependency wasn't laid out again:\n{out}");

    let a = h.path("node_modules/.pnpm/@ci+a@1.0.0/node_modules/@ci/a");
    fs::remove_dir_all(&a).unwrap();
    let (out, planned) = install(&h);
    assert!(planned, "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/a"), "1.0.0", "{out}");
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");

    // deleted before the state recorded what was laid out (an older bitx's state, without `nodes`): the next install
    // that plans lays it out too
    fs::remove_dir_all(&b).unwrap();
    let state_path = h.path("node_modules/.bitx-install.json");
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    state.as_object_mut().unwrap().remove("nodes");
    state["fingerprint"] = json!("an older bitx's");
    fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();
    let (out, planned) = install(&h);
    assert!(planned, "{out}");
    assert!(b.join("package.json").is_file(), "the dependency deleted before the state was recorded wasn't laid out again:\n{out}");
}

/// my-env: a workspace env whose env.jsonc gives its components @ci/env-peer at `version`.
fn write_env(h: &Helper, version: &str) {
    h.write("my-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "peers": [{ "name": "@ci/env-peer", "version": version, "supportedRange": "^1.0.0 || ^2.0.0" }] } })).unwrap());
}

#[test]
fn a_changed_env_installs_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv {\n  name = 'my-env';\n}\n\nexport default new MyEnv();\n");
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    write_env(&h, "1.0.0");
    h.bit("add my-env");
    h.bit("env set my-env teambit.envs/env");
    installed(&h, "1.0.0");
    h.bit("env set comp1 my-scope/my-env");
    let (out, planned) = install(&h);
    assert!(planned, "{out}");
    // (a workspace env is read from the workspace, never fetched from a registry)
    assert!(!out.contains("before it's installed"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/env-peer"), "1.0.0", "{out}");
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");

    write_env(&h, "2.0.0");
    let (out, planned) = install(&h);
    assert!(planned && !out.contains("already up to date"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/env-peer"), "2.0.0", "{out}");
}

/// A workspace moved to another directory (a renamed project folder): its component packages are linked again to the
/// files where it is now, not left pointing where it was.
#[test]
fn a_moved_workspace_links_its_components_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    installed(&h, "1.0.0");
    let moved = h.move_to("moved");
    let (out, planned) = install(&moved);
    assert!(planned && !out.contains("already up to date"), "{out}");
    let link = moved.path("node_modules/@my-scope/comp1/index.js");
    let target = fs::canonicalize(&link).unwrap_or_else(|e| panic!("{}: {e}\n{out}", link.display()));
    assert_eq!(target, fs::canonicalize(moved.path("comp1/index.js")).unwrap(), "{out}");
    let (out, planned) = install(&moved);
    assert!(out.contains("already up to date") && !planned, "{out}");
}

/// The version of the package the link at `rel` resolves to (None: no link there, or it dangles).
fn linked_version(h: &Helper, rel: &str) -> Option<String> {
    let pj: Value = serde_json::from_str(&fs::read_to_string(h.path(&format!("{rel}/package.json"))).ok()?).ok()?;
    pj["version"].as_str().map(String::from)
}

/// comp1 and comp2 pin @ci/a 1.0.0 (the root's), comp3 pins 1.1.0 (linked in its dir) - and @ci/tool 2.0.0, whose
/// command (`ci-tool`) is linked in its dir's node_modules/.bin, beside the root's 1.0.0. A link the install made
/// that's deleted or repointed since - the component's own, its package's in node_modules, a root's, a component's
/// command - is linked again by the next install, which stays on the fast path (no planning) for it.
#[test]
fn a_missing_or_wrong_link_is_linked_again_on_the_fast_path() {
    let h = Helper::new();
    let reg = registry(&h);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new("@ci/tool", v).manifest(json!({ "bin": { "ci-tool": "cli.js" } })).file("cli.js", &format!("#!/usr/bin/env node\nconsole.log('{v}');\n")));
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.write(&format!("{c}/index.js"), "module.exports = require('@ci/a');\n");
        h.bit(&format!("add {c}"));
    }
    h.bit("deps set comp1 @ci/a@1.0.0 @ci/tool@1.0.0");
    h.bit("deps set comp2 @ci/a@1.0.0 @ci/tool@1.0.0");
    h.bit("deps set comp3 @ci/a@1.1.0 @ci/tool@2.0.0");
    h.bit("install");
    let own = "comp3/node_modules/@ci/a";
    let pkg_own = "node_modules/@my-scope/comp3/node_modules/@ci/a";
    assert_eq!(linked_version(&h, own).as_deref(), Some("1.1.0"));
    assert_eq!(linked_version(&h, pkg_own).as_deref(), Some("1.1.0"));
    assert_eq!(linked_version(&h, "node_modules/@ci/a").as_deref(), Some("1.0.0"));
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");

    // the component's own link deleted
    unlink(&h.path(own));
    let (out, planned) = install(&h);
    assert_eq!(linked_version(&h, own).as_deref(), Some("1.1.0"), "{out}");
    assert!(!planned, "{out}");
    // ...and its package's
    unlink(&h.path(pkg_own));
    let (out, _) = install(&h);
    assert_eq!(linked_version(&h, pkg_own).as_deref(), Some("1.1.0"), "{out}");
    // repointed to the root's version
    unlink(&h.path(own));
    symlink(h.path("node_modules/.pnpm/@ci+a@1.0.0/node_modules/@ci/a"), h.path(own)).unwrap();
    assert_eq!(linked_version(&h, own).as_deref(), Some("1.0.0"));
    let (out, planned) = install(&h);
    assert_eq!(linked_version(&h, own).as_deref(), Some("1.1.0"), "{out}");
    assert!(!planned, "{out}");
    // a root link repointed to another version
    unlink(&h.path("node_modules/@ci/a"));
    symlink(h.path("node_modules/.pnpm/@ci+a@1.1.0/node_modules/@ci/a"), h.path("node_modules/@ci/a")).unwrap();
    let (out, planned) = install(&h);
    assert_eq!(linked_version(&h, "node_modules/@ci/a").as_deref(), Some("1.0.0"), "{out}");
    assert!(!planned, "{out}");
    // a component's command deleted on its own (its package's link in place). (Windows: commands are shims, files)
    if cfg!(unix) {
        let bin = h.path("comp3/node_modules/.bin/ci-tool");
        let script = fs::canonicalize(&bin).unwrap_or_else(|e| panic!("comp3 has no ci-tool command: {e}"));
        assert!(script.to_string_lossy().contains("@ci+tool@2.0.0"), "{}", script.display());
        unlink(&bin);
        let (out, planned) = install(&h);
        assert_eq!(fs::canonicalize(&bin).ok(), Some(script), "the command wasn't linked again:\n{out}");
        assert!(!planned, "{out}");
    }
    // nothing left to fix
    let (out, planned) = install(&h);
    assert!(out.contains("already up to date") && !planned, "{out}");
}
