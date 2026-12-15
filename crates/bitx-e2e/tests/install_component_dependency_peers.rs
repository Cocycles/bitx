//! A component's own dependency on a component outside the workspace - a runtime or dev one, at a version the root
//! doesn't have - is the component's, though other packages peer on that component's package: the component's
//! node_modules links its version, and its dependencies peering on it get the variant built against it (pnpm resolves a
//! component importer's peers from its own dependencies first, as legacy installs it). The root keeps the workspace's
//! version. A peer component dependency pins nothing: it's the workspace's.
//!
//! (An old design-system theme the inputs peer on, `~0.0.27`, in a workspace whose root has the theme's 2.x: the
//! inputs on 2.x miss a file only the old theme ships, and the component's preview failed.)
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;
use std::path::{Path, PathBuf};

const THEME: &str = "@acme/design.theme";

fn theme(version: &str) -> Package {
    Package::new(THEME, version).manifest(json!({ "componentId": { "scope": "acme.design", "name": "theme", "version": version } }))
}

/// theme 0.0.29 and 2.0.0 (a component's package); inputish peers on the old theme. comp2 and comp3 depend on theme
/// 2.0.0 (the root's) - with `env_peer`, as their env's peer, which makes the theme one workspace-wide peer - and comp1
/// on inputish and, as `lifecycle` (`runtime`, `dev` or `peer`), on theme 0.0.29.
fn ws(lifecycle: &str, env_peer: bool) -> Helper {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for p in [theme("0.0.29"), theme("2.0.0"), Package::new("inputish", "1.0.0").manifest(json!({ "peerDependencies": { THEME: "~0.0.27" } }))] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.ts", "import 'inputish';\n\nexport const a = 1;\n");
    if lifecycle == "dev" {
        h.write("comp1/index.spec.ts", &format!("import '{THEME}';\n"));
    } else {
        h.write("comp1/theme.ts", &format!("import '{THEME}';\n"));
    }
    for c in ["comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), &format!("import '{THEME}';\n\nexport const b = 1;\n"));
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    if env_peer {
        h.write("theme-env/theme-env.bit-env.ts", "export class ThemeEnv {}\nexport default new ThemeEnv();\n");
        h.write("theme-env/index.ts", "export { ThemeEnv } from './theme-env.bit-env';\n");
        h.write("theme-env/env.jsonc", &json!({ "policy": { "peers": [{ "name": THEME, "version": "2.0.0", "supportedRange": "^2.0.0" }] } }).to_string());
        h.bit("add theme-env");
        h.bit("envs set comp2 theme-env");
        h.bit("envs set comp3 theme-env");
    } else {
        h.bit(&format!("deps set comp2 {THEME}@2.0.0"));
        h.bit(&format!("deps set comp3 {THEME}@2.0.0"));
    }
    let flag = match lifecycle {
        "dev" => " --dev",
        "peer" => " --peer",
        _ => "",
    };
    h.bit(&format!("deps set comp1 inputish@1.0.0 {THEME}@0.0.29{flag}"));
    h.bit("install");
    h
}

fn version_at(dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

/// The real directory Node resolves `name` to from the component at `dir` (its own node_modules, then the root's).
fn resolved(h: &Helper, dir: &str, name: &str) -> PathBuf {
    let own = h.path(&format!("{dir}/node_modules/{name}"));
    let p = if own.exists() { own } else { h.path(&format!("node_modules/{name}")) };
    p.canonicalize().unwrap_or_else(|_| panic!("{name} isn't resolvable from {dir}"))
}

/// The version of the theme inputish (as `dir` resolves it) gets: its sibling in its store node.
fn inputs_theme(h: &Helper, dir: &str) -> Option<String> {
    let input = resolved(h, dir, "inputish");
    version_at(&input.parent().unwrap().join(THEME))
}

fn own_theme(h: &Helper, c: &str) -> Option<String> {
    version_at(&h.path(&format!("{c}/node_modules/{THEME}")))
}

fn assert_component_pins_its_theme(h: &Helper) {
    assert_eq!(version_at(&h.path(&format!("node_modules/{THEME}"))).as_deref(), Some("2.0.0"), "the root keeps the workspace's theme");
    assert_eq!(own_theme(h, "comp1").as_deref(), Some("0.0.29"), "comp1's own theme, in its node_modules");
    assert_eq!(inputs_theme(h, "comp1").as_deref(), Some("0.0.29"), "comp1's inputish peers on comp1's theme");
    assert_eq!(own_theme(h, "comp2"), None);
    assert_eq!(version_at(&resolved(h, "comp2", THEME)).as_deref(), Some("2.0.0"));
}

#[test]
fn a_dev_component_dependency_pins_its_version_for_the_components_dependencies() {
    let h = ws("dev", false);
    assert_component_pins_its_theme(&h);
    // an install with nothing changed keeps it, and the lock doesn't change
    let lock = h.read("bit.lock");
    h.bit("install");
    assert_component_pins_its_theme(&h);
    assert_eq!(h.read("bit.lock"), lock);
}

#[test]
fn a_runtime_component_dependency_pins_its_version_for_the_components_dependencies() {
    let h = ws("runtime", false);
    assert_component_pins_its_theme(&h);
}

/// The theme a workspace-wide peer (an env's): the component's own version all the same.
#[test]
fn a_component_dependency_pins_a_workspace_peer_for_the_components_dependencies() {
    let h = ws("dev", true);
    assert_component_pins_its_theme(&h);
    let lock = h.read("bit.lock");
    h.bit("install");
    assert_component_pins_its_theme(&h);
    assert_eq!(h.read("bit.lock"), lock);
}

#[test]
fn a_peer_component_dependency_pins_nothing() {
    let h = ws("peer", false);
    assert_eq!(own_theme(&h, "comp1"), None, "a peer is the workspace's");
    assert_eq!(version_at(&h.path(&format!("node_modules/{THEME}"))).as_deref(), Some("2.0.0"));
}
