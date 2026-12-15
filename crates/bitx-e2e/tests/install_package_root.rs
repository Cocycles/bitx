//! `bitx install` in a single-package repo: the root package.json is the workspace's only unit (a package root), and
//! its dependencies install like any unit's - they were once left out (the install planned only the units below the
//! root, found none, and reported "already up to date") - and the unit is linked under its package name.
//!
//! Offline: npm's registry is a `bitx scope serve` npm registry on 127.0.0.1 (`BITX_NPM_REGISTRY_URL`); the dependency is
//! pinned, as one published a moment ago is too new for a range (minimumReleaseAge).

use crate::common;

use common::*;

fn single_package_repo() -> (Helper, NpmRegistry) {
    let h = Helper::new_with_scope("acme.drone");
    h.remove(".bitmap");
    let npm = h.extra_npm_registry("npm", &[]);
    npm.publish(
        &h,
        &Package::new("plain-dep", "1.2.0").file(
            "index.js",
            "module.exports = (n) => typeof n === 'number';\n",
        ),
    );
    h.write(
        "package.json",
        &serde_json::to_string_pretty(&json!({ "name": "@acme/drone", "version": "1.0.0", "main": "src/index.ts", "dependencies": { "plain-dep": "1.2.0" } })).unwrap(),
    );
    h.write(
        "src/index.ts",
        "import isNumber from 'plain-dep';\nexport const drone = (n: unknown) => isNumber(n);\n",
    );
    (h, npm)
}

fn missing_packages(h: &Helper) -> Vec<String> {
    let st = h.json("status");
    let mut out = Vec::new();
    for c in st["componentsWithIssues"].as_array().into_iter().flatten() {
        let text = c.to_string();
        if text.contains("plain-dep") {
            out.push(text);
        }
    }
    out
}

#[test]
fn the_root_packages_own_dependencies_install_and_it_is_linked() {
    let (h, npm) = single_package_repo();
    assert!(
        !missing_packages(&h).is_empty(),
        "plain-dep should be missing before the install"
    );
    let r = h.run_with(
        "install",
        &[
            ("BITX_NPM_REGISTRY_URL", &npm.url),
            ("BITX_BIT_CLOUD", "off"),
        ],
    );
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("already up to date"), "{}", r.out);
    assert!(
        h.path("node_modules/plain-dep/package.json").is_file(),
        "{}",
        r.out
    );
    let pj: Value = serde_json::from_str(&h.read("node_modules/plain-dep/package.json")).unwrap();
    assert_eq!(pj["version"], "1.2.0");
    // the unit, linked under its package name: its files, not the workspace's own beside them
    assert!(h.path("node_modules/@acme/drone/package.json").is_file());
    assert!(h.path("node_modules/@acme/drone/src/index.ts").exists());
    assert!(!h.path("node_modules/@acme/drone/workspace.jsonc").exists());
    assert!(
        missing_packages(&h).is_empty(),
        "{:?}",
        missing_packages(&h)
    );
    // nothing changed: the next install has nothing to do
    let again = h.run_with(
        "install",
        &[
            ("BITX_NPM_REGISTRY_URL", &npm.url),
            ("BITX_BIT_CLOUD", "off"),
        ],
    );
    assert!(
        again.ok && again.out.contains("already up to date"),
        "{}",
        again.out
    );
}
