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

#[test]
fn a_components_own_copy_follows_its_version() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new("depish", v).file("index.js", "module.exports = 1;\n"));
    }
    reg.route_all(&h);
    h.keep(reg);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"], "dependencies": { "depish": "2.0.0" } }).to_string());
    let write_a = |range: &str| h.write("packages/a/package.json", &json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "depish": range } }).to_string());
    write_a("1.0.0");
    h.write("packages/a/index.js", "module.exports = require('depish');\n");
    let src = h.read("workspace.jsonc").replacen("\"teambit.dependencies/dependency-resolver\": {", "\"teambit.dependencies/dependency-resolver\": {\n    \"nodeLinker\": \"hoisted\",", 1);
    assert!(src.contains("\"nodeLinker\": \"hoisted\""), "{src}");
    h.write("workspace.jsonc", &src);
    let out = h.bit("install");
    let own = h.path("packages/a/node_modules/depish");
    assert!(!std::fs::symlink_metadata(&own).unwrap().file_type().is_symlink(), "a real copy: {out}");
    assert_eq!(version_at(&h, "packages/a/node_modules/depish").as_deref(), Some("1.0.0"), "{out}");
    assert_eq!(version_at(&h, "node_modules/depish").as_deref(), Some("2.0.0"), "{out}");
    // the root's version now: its copy goes, and it resolves the root's
    write_a("2.0.0");
    let out = h.bit("install");
    assert!(!own.exists(), "a stale nested copy shadows the root's version: {out}");
    let seen = std::process::Command::new("node").current_dir(h.path("packages/a")).args(["-p", "require('depish/package.json').version"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), "2.0.0");
}
