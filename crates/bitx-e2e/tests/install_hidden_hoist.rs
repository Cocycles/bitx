//! The hidden hoist (node_modules/.pnpm/node_modules): of a package installed in several versions, the one pnpm hoists
//! - the nearest to the workspace's own dependencies - is what a package importing it undeclared gets, as under legacy.
//! Before: the first version in text order, 10.1.2 before 9.2.2 (remark-gfm 1's types then got another `unified` than
//! react-markdown 6's: TS2322 in a build that passes on legacy's install).
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;

fn node(h: &Helper, code: &str) -> String {
    let out = std::process::Command::new("node").current_dir(h.path("")).args(["-p", code]).output().unwrap();
    assert!(out.status.success(), "{code}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn an_undeclared_import_gets_the_nearest_version() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let version = "module.exports = require('./package.json').version;\n";
    for p in [
        Package::new("unified-bx", "9.2.2").file("index.js", version),
        Package::new("unified-bx", "10.1.2").file("index.js", version),
        Package::new("markdown-bx", "6.0.0").manifest(json!({ "dependencies": { "unified-bx": "^9.0.0" } })).file("index.js", "module.exports = require('unified-bx');\n"),
        // imports it, undeclared
        Package::new("gfm-bx", "1.0.0").file("index.js", "module.exports = require('unified-bx');\n"),
        Package::new("mdx-bx", "2.0.0").manifest(json!({ "dependencies": { "unified-bx": "^10.0.0" } })).file("index.js", "module.exports = require('unified-bx');\n"),
        Package::new("docs-bx", "1.0.0").manifest(json!({ "dependencies": { "mdx-bx": "2.0.0" } })).file("index.js", "module.exports = require('mdx-bx');\n"),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    let check = |step: &str| {
        assert_eq!(node(&h, "require('gfm-bx')"), "9.2.2", "({step}) undeclared: the nearest version");
        assert_eq!(node(&h, "require('markdown-bx')"), "9.2.2", "({step})");
        assert_eq!(node(&h, "require('docs-bx')"), "10.1.2", "({step}) its own dependency's");
    };
    h.bit("install docs-bx@1.0.0 gfm-bx@1.0.0 markdown-bx@6.0.0");
    check("first");
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
    check("again");
    h.remove("node_modules");
    h.bit("install");
    check("from the lock");
}

/// A type package in two versions that nothing declares or peers on: the nearest too, not the one version the peer
/// plan gives every @types package.
#[test]
fn an_undeclared_type_package_gets_the_nearest_version() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let types = "@types/bitx-e2e-hast";
    for p in [
        Package::new(types, "2.3.10"),
        Package::new(types, "3.0.5"),
        Package::new("markdown-bx", "6.0.0").manifest(json!({ "dependencies": { types: "^2.0.0" } })),
        Package::new("mdx-bx", "2.0.0").manifest(json!({ "dependencies": { types: "^3.0.0" } })),
        Package::new("docs-bx", "1.0.0").manifest(json!({ "dependencies": { "mdx-bx": "2.0.0" } })),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.bit("install docs-bx@1.0.0 markdown-bx@6.0.0");
    let version = |rel: &str| serde_json::from_str::<Value>(&h.read(&format!("{rel}/package.json"))).unwrap()["version"].as_str().unwrap().to_string();
    assert_eq!(version(&format!("node_modules/.pnpm/node_modules/{types}")), "2.3.10");
}
