//! pnpm's public hoist, as legacy installs with it (`publicHoistPattern`, pnpm.package-manager.ts): an ESLint or
//! Prettier plugin anywhere in the graph is linked at the root's node_modules, where ESLint and Prettier load plugins
//! from - a config package using a plugin it doesn't declare works as it does under legacy. The root's own packages
//! keep their slots, everything else stays in the hidden hoist, and with pnpm's `shamefully-hoist` every package is
//! at the root.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;

fn version_at(h: &Helper, rel: &str) -> Option<String> {
    let pj: Value = serde_json::from_str(&std::fs::read_to_string(h.path(rel).join("package.json")).ok()?).ok()?;
    pj["version"].as_str().map(String::from)
}

/// lint-config depends on two plugins, a Prettier plugin and a helper; the root declares one of the plugins itself, at
/// another version.
fn lint_ws() -> Helper {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let pkgs = [
        Package::new("eslint-plugin-bxa", "1.0.0"),
        Package::new("eslint-plugin-bxb", "1.0.0"),
        Package::new("eslint-plugin-bxb", "2.0.0"),
        Package::new("@prettier/plugin-bx", "1.0.0"),
        Package::new("helper-bx", "1.0.0"),
        Package::new("lint-config-bx", "1.0.0").manifest(json!({ "dependencies": {
            "eslint-plugin-bxa": "1.0.0", "eslint-plugin-bxb": "1.0.0", "@prettier/plugin-bx": "1.0.0", "helper-bx": "1.0.0"
        } })),
    ];
    for p in &pkgs {
        reg.publish(&h, p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h
}

#[test]
fn lint_plugins_are_hoisted_to_the_root() {
    let h = lint_ws();
    h.bit("install lint-config-bx@1.0.0 eslint-plugin-bxb@2.0.0");
    // a plugin only lint-config-bx depends on: at the root, not in the hidden hoist (pnpm hoists a name one way)
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
    assert!(std::fs::symlink_metadata(h.path("node_modules/.pnpm/node_modules/eslint-plugin-bxa")).is_err());
    assert_eq!(version_at(&h, "node_modules/@prettier/plugin-bx").as_deref(), Some("1.0.0"));
    // the root's own version keeps its slot
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxb").as_deref(), Some("2.0.0"));
    // what no pattern matches stays in the hidden hoist only
    assert!(std::fs::symlink_metadata(h.path("node_modules/helper-bx")).is_err());
    assert_eq!(version_at(&h, "node_modules/.pnpm/node_modules/helper-bx").as_deref(), Some("1.0.0"));
    // bit.lock records resolution only
    assert!(!h.read("bit.lock").contains("hoist"));

    // the next install has nothing to do, and keeps the layout
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));

    // a hoisted link removed is laid out again
    std::fs::remove_file(h.path("node_modules/eslint-plugin-bxa")).unwrap();
    let again = h.bit("install");
    assert!(!again.contains("already up to date"), "{again}");
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

#[test]
fn shamefully_hoist_puts_every_package_at_the_root() {
    let h = lint_ws();
    h.write(".npmrc", "shamefully-hoist=true\n");
    h.bit("install lint-config-bx@1.0.0 eslint-plugin-bxb@2.0.0");
    assert_eq!(version_at(&h, "node_modules/helper-bx").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxb").as_deref(), Some("2.0.0"));
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");

    // without it again: the helper leaves the root for the hidden hoist
    h.remove(".npmrc");
    h.bit("install");
    assert!(std::fs::symlink_metadata(h.path("node_modules/helper-bx")).is_err());
    assert_eq!(version_at(&h, "node_modules/.pnpm/node_modules/helper-bx").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
}
