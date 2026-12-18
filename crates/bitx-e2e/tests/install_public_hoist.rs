//! pnpm's public hoist, as legacy installs with it (`publicHoistPattern`, pnpm.package-manager.ts): an ESLint or
//! Prettier plugin anywhere in the graph is linked at the root's node_modules, where ESLint and Prettier load plugins
//! from - a config package using a plugin it doesn't declare works as it does under legacy. The root's own packages
//! keep their slots, everything else stays in the hidden hoist, and with pnpm's `shamefullyHoist` (pnpm-workspace.yaml)
//! every package is at the root.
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
    // (a junction on Windows: removed as a directory link)
    unlink(&h.path("node_modules/eslint-plugin-bxa"));
    assert!(std::fs::symlink_metadata(h.path("node_modules/eslint-plugin-bxa")).is_err());
    let again = h.bit("install");
    assert!(!again.contains("already up to date"), "{again}");
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

/// pnpm's `shamefullyHoist`, where legacy's pnpm config reader takes it: the nearest pnpm-workspace.yaml (here the
/// one above the workspace) - not .npmrc, which that reader takes auth and network settings from only.
#[test]
fn shamefully_hoist_puts_every_package_at_the_root() {
    let h = lint_ws();
    h.write(".npmrc", "shamefully-hoist=true\n");
    h.bit("install lint-config-bx@1.0.0 eslint-plugin-bxb@2.0.0");
    assert!(std::fs::symlink_metadata(h.path("node_modules/helper-bx")).is_err(), ".npmrc's shamefully-hoist isn't legacy's");

    let yaml = h.root.join("pnpm-workspace.yaml");
    std::fs::write(&yaml, "shamefullyHoist: true\n").unwrap();
    h.bit("install");
    assert_eq!(version_at(&h, "node_modules/helper-bx").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxb").as_deref(), Some("2.0.0"));
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");

    // without it again: the helper leaves the root for the hidden hoist
    std::fs::remove_file(&yaml).unwrap();
    h.bit("install");
    assert!(std::fs::symlink_metadata(h.path("node_modules/helper-bx")).is_err());
    assert_eq!(version_at(&h, "node_modules/.pnpm/node_modules/helper-bx").as_deref(), Some("1.0.0"));
    assert_eq!(version_at(&h, "node_modules/eslint-plugin-bxa").as_deref(), Some("1.0.0"));

    // a pnpm-workspace.yaml that doesn't parse (Bit's own install fails on it): taken as off, out loud
    std::fs::write(&yaml, "shamefullyHoist: [true\n").unwrap();
    let out = h.bit("install");
    assert!(out.contains("pnpm-workspace.yaml: can't be parsed (") && out.contains("shamefully-hoist is treated as off"), "{out}");
    assert!(std::fs::symlink_metadata(h.path("node_modules/helper-bx")).is_err());
}

/// With shamefully-hoist, a type package nothing declares is at the root at the version the peer plan chose for the
/// workspace (the one the hidden hoist had), not whichever version the graph walk reaches first.
#[test]
fn shamefully_hoist_keeps_the_planned_types_version() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    let types = "@types/bitx-e2e-hoist";
    for p in [
        Package::new(types, "17.0.0"),
        Package::new(types, "19.0.0"),
        Package::new("lib-a-bx", "1.0.0").manifest(json!({ "dependencies": { types: "^17.0.0" } })),
        Package::new("lib-b-bx", "1.0.0").manifest(json!({ "dependencies": { types: "^19.0.0" } })),
        Package::new("lib-c-bx", "1.0.0").manifest(json!({ "peerDependencies": { types: ">=16" } })),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.bit("install lib-a-bx@1.0.0 lib-b-bx@1.0.0 lib-c-bx@1.0.0");
    let installed = std::fs::read_dir(h.path("node_modules/.pnpm")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("@types+bitx-e2e-hoist@")).count();
    assert!(installed > 1, "two versions of the type package in the graph");
    let planned = version_at(&h, &format!("node_modules/.pnpm/node_modules/{types}")).expect("in the hidden hoist");
    std::fs::write(h.root.join("pnpm-workspace.yaml"), "shamefullyHoist: true\n").unwrap();
    h.bit("install");
    // (the plan chooses 19.0.0; the smallest node id, 17.0.0, is what a walk ignoring it hoisted)
    assert_eq!(version_at(&h, &format!("node_modules/{types}")), Some(planned));
}
