//! nodeLinker "hoisted" (Yarn and npm repos): a component's own version of a package (one other than the root's) is
//! a real copy in its node_modules, as npm and Yarn nest it - and goes when the component takes the root's version
//! again (left there, it shadows the root's).

mod common;

use common::{Helper, Package};
use serde_json::json;

fn version_at(h: &Helper, rel: &str) -> Option<String> {
    std::fs::read_to_string(h.path(rel).join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v["version"].as_str().map(String::from))
}

/// a workspace with packages/a pinning depish 1 beside the root's 2 (`hoisted`: nodeLinker "hoisted")
fn workspace(hoisted: bool) -> Helper {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new("depish", v).file("index.js", "module.exports = 1;\n"));
    }
    reg.route_all(&h);
    h.keep(reg);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"], "dependencies": { "depish": "2.0.0" } }).to_string());
    write_a(&h, "1.0.0");
    h.write("packages/a/index.js", "module.exports = require('depish');\n");
    h.write("packages/b/package.json", &json!({ "name": "@acme/b", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write("packages/b/index.js", "module.exports = 2;\n");
    if hoisted {
        let src = h.read("workspace.jsonc").replacen("\"teambit.dependencies/dependency-resolver\": {", "\"teambit.dependencies/dependency-resolver\": {\n    \"nodeLinker\": \"hoisted\",", 1);
        assert!(src.contains("\"nodeLinker\": \"hoisted\""), "{src}");
        h.write("workspace.jsonc", &src);
    }
    h
}

fn write_a(h: &Helper, range: &str) {
    h.write("packages/a/package.json", &json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "depish": range } }).to_string());
}

/// a package placed by hand, not by an install
fn handmade(h: &Helper, dir: &str) {
    h.write(&format!("{dir}/handmade/package.json"), &json!({ "name": "handmade", "version": "0.0.1" }).to_string());
    h.write(&format!("{dir}/handmade/index.js"), "module.exports = 0;\n");
}

#[test]
fn a_components_own_copy_follows_its_version() {
    let h = workspace(true);
    let out = h.bit("install");
    let own = h.path("packages/a/node_modules/depish");
    assert!(!std::fs::symlink_metadata(&own).unwrap().file_type().is_symlink(), "a real copy: {out}");
    assert_eq!(version_at(&h, "packages/a/node_modules/depish").as_deref(), Some("1.0.0"), "{out}");
    assert_eq!(version_at(&h, "node_modules/depish").as_deref(), Some("2.0.0"), "{out}");
    // a package placed by hand, in the same node_modules and in another component's
    handmade(&h, "packages/a/node_modules");
    handmade(&h, "packages/b/node_modules");
    // the root's version now: its copy goes, and it resolves the root's
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(!own.exists(), "a stale nested copy shadows the root's version: {out}");
    let seen = std::process::Command::new("node").current_dir(h.path("packages/a")).args(["-p", "require('depish/package.json').version"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), "2.0.0");
    // what bitx didn't place stays; the root's own copy stays
    assert!(h.path("packages/a/node_modules/handmade/package.json").is_file(), "{out}");
    assert!(h.path("packages/b/node_modules/handmade/package.json").is_file(), "{out}");
    assert_eq!(version_at(&h, "node_modules/depish").as_deref(), Some("2.0.0"), "{out}");
}

/// The record of bitx's copies is never followed through a symlink: a component whose node_modules is a link (to a
/// folder outside it) keeps what's there, even with a record naming it
#[test]
#[cfg(unix)]
fn a_symlinked_node_modules_is_never_cleaned() {
    let h = workspace(true);
    h.bit("install");
    handmade(&h, "elsewhere");
    std::fs::create_dir_all(h.path("packages/b")).unwrap();
    std::os::unix::fs::symlink(h.path("elsewhere"), h.path("packages/b/node_modules")).unwrap();
    // a record (forged here) naming a copy behind the link
    h.write("node_modules/.bitx-own-copies.json", &json!(["packages/b/node_modules/handmade", "node_modules/depish"]).to_string());
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(h.path("elsewhere/handmade/package.json").is_file(), "{out}");
    assert_eq!(version_at(&h, "node_modules/depish").as_deref(), Some("2.0.0"), "the root's own copy: {out}");
}

/// The isolated layout (pnpm's) places no copies: a package placed by hand in a component's node_modules stays
#[test]
fn the_isolated_layout_leaves_a_components_node_modules_alone() {
    let h = workspace(false);
    h.bit("install");
    handmade(&h, "packages/a/node_modules");
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(h.path("packages/a/node_modules/handmade/package.json").is_file(), "{out}");
    assert!(!h.path("node_modules/.bitx-own-copies.json").exists());
}
