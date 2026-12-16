//! A component's own dependency on a component outside the workspace - a runtime or dev one, at a version the root
//! doesn't have - is the component's, though other packages peer on that component's package: the component's
//! node_modules links its version, and its dependencies peering on it get the variant built against it (pnpm resolves a
//! component importer's peers from its own dependencies first, as legacy installs it). The root keeps the workspace's
//! version - whether the dependency's peer range rejects the root's version or also accepts it (`>=0.0.27`), as pnpm
//! resolves a project's peers from its own dependencies either way - and no peer conflict is reported for it. A peer
//! component dependency pins nothing: it's the workspace's.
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

/// theme 0.0.29 and 2.0.0 (a component's package); inputish peers on the theme at `peer_range`. comp2 and comp3 depend on theme
/// 2.0.0 (the root's) - with `env_peer`, as their env's peer, which makes the theme one workspace-wide peer - and comp1
/// on inputish and, as `lifecycle` (`runtime`, `dev` or `peer`), on theme 0.0.29.
fn ws(lifecycle: &str, env_peer: bool) -> Helper {
    ws_with(lifecycle, env_peer, "~0.0.27")
}

fn ws_with(lifecycle: &str, env_peer: bool, peer_range: &str) -> Helper {
    ws_opts(lifecycle, env_peer, peer_range, false)
}

/// workspace.jsonc's dependency-resolver set to the hoisted layout (`nodeLinker: hoisted`).
fn hoisted(h: &Helper) {
    let src = h.read("workspace.jsonc");
    let mut out = String::new();
    let mut rest = src.as_str();
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    out.push_str(rest);
    let plain: String = out.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let mut v: Value = serde_json::from_str(&plain).unwrap();
    v["teambit.dependencies/dependency-resolver"]["nodeLinker"] = json!("hoisted");
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

fn ws_opts(lifecycle: &str, env_peer: bool, peer_range: &str, hoisted_layout: bool) -> Helper {
    let h = Helper::new();
    if hoisted_layout {
        hoisted(&h);
    }
    let reg = h.npm_registry(&[]);
    // (with the default env's type packages: else every install resolves them again, and none is ever up to date)
    for p in [
        theme("0.0.29"),
        theme("2.0.0"),
        Package::new("inputish", "1.0.0").manifest(json!({ "peerDependencies": { THEME: peer_range } })),
        Package::new("@types/jest", "26.0.20"),
        Package::new("@types/node", "22.10.5"),
    ] {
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

/// The theme a workspace-wide peer (an env's): the component's own version all the same, and not a peer conflict - the
/// component has its version, the env its own.
#[test]
fn a_component_dependency_pins_a_workspace_peer_for_the_components_dependencies() {
    let h = ws("dev", true);
    assert_component_pins_its_theme(&h);
    let lock = h.read("bit.lock");
    let out = h.bit("install");
    assert!(!out.contains("peer conflict"), "no peer conflict for the component's own version:\n{out}");
    assert_component_pins_its_theme(&h);
    assert_eq!(h.read("bit.lock"), lock);
}

/// A dependency whose peer range also accepts the root's version (`>=0.0.27`): in the component's folder it's the
/// variant on the component's theme all the same (pnpm's per-project peers), and the root's stays on the root's.
#[test]
fn a_loose_peer_follows_the_components_own_version() {
    let h = ws_with("dev", false, ">=0.0.27");
    assert_component_pins_its_theme(&h);
    assert_eq!(inputs_theme(&h, "comp2").as_deref(), Some("2.0.0"), "the root's inputish on the root's theme");
}

#[test]
fn a_peer_component_dependency_pins_nothing() {
    let h = ws("peer", false);
    assert_eq!(own_theme(&h, "comp1"), None, "a peer is the workspace's");
    assert_eq!(version_at(&h.path(&format!("node_modules/{THEME}"))).as_deref(), Some("2.0.0"));
}

/// A component's own config pin of the theme (1.0.22, the root's 2.0.0): its dependency peering on `^1.0.21` - directly,
/// and through another package that doesn't peer on the theme itself - is the variant on the component's version, in its
/// folder (pnpm resolves a project's peers through its whole dependency tree).
#[test]
fn a_config_pin_reaches_direct_and_transitive_peers() {
    config_pin_case(false);
}

/// The same in the hoisted layout: the packages peering on the component's version are copied into its folder, where
/// Node finds its version from them.
#[test]
fn a_config_pin_reaches_direct_and_transitive_peers_hoisted() {
    config_pin_case(true);
}

/// A dev component dependency's pin in the hoisted layout.
#[test]
fn a_dev_component_dependency_pins_its_version_hoisted() {
    let h = ws_opts("dev", false, "~0.0.27", true);
    assert_component_pins_its_theme(&h);
    let lock = h.read("bit.lock");
    h.bit("install");
    assert_component_pins_its_theme(&h);
    assert_eq!(h.read("bit.lock"), lock);
}

fn config_pin_case(hoisted_layout: bool) {
    let h = Helper::new();
    if hoisted_layout {
        hoisted(&h);
    }
    let reg = h.npm_registry(&[]);
    for p in [
        theme("1.0.22"),
        theme("2.0.0"),
        Package::new("dividerish", "1.0.0").manifest(json!({ "peerDependencies": { THEME: "^1.0.21" } })),
        Package::new("cardish", "1.0.0").manifest(json!({ "dependencies": { "dividerish": "1.0.0" } })),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.ts", &format!("import 'dividerish';\nimport 'cardish';\nimport '{THEME}';\n\nexport const a = 1;\n"));
    for c in ["comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), &format!("import '{THEME}';\nimport 'cardish';\n\nexport const b = 1;\n"));
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit(&format!("deps set comp2 {THEME}@2.0.0 cardish@1.0.0"));
    h.bit(&format!("deps set comp3 {THEME}@2.0.0 cardish@1.0.0"));
    h.bit(&format!("deps set comp1 dividerish@1.0.0 cardish@1.0.0 {THEME}@1.0.22"));
    h.bit("install");
    let check = |h: &Helper| {
        assert_eq!(version_at(&h.path(&format!("node_modules/{THEME}"))).as_deref(), Some("2.0.0"), "the root keeps the workspace's theme");
        assert_eq!(own_theme(h, "comp1").as_deref(), Some("1.0.22"), "comp1's own theme");
        let divider = resolved(h, "comp1", "dividerish");
        assert_eq!(version_at(&divider.parent().unwrap().join(THEME)).as_deref(), Some("1.0.22"), "comp1's dividerish on comp1's theme");
        let card = resolved(h, "comp1", "cardish");
        let card_divider = card.parent().unwrap().join("dividerish").canonicalize().expect("cardish's dividerish");
        assert_eq!(version_at(&card_divider.parent().unwrap().join(THEME)).as_deref(), Some("1.0.22"), "comp1's cardish's dividerish on comp1's theme");
        let root_card = h.path("node_modules/cardish").canonicalize().unwrap();
        let root_divider = root_card.parent().unwrap().join("dividerish").canonicalize().unwrap();
        assert_eq!(version_at(&root_divider.parent().unwrap().join(THEME)).as_deref(), Some("2.0.0"), "the root's cardish keeps the root's theme");
    };
    check(&h);
    let lock = h.read("bit.lock");
    h.bit("install");
    check(&h);
    assert_eq!(h.read("bit.lock"), lock);
}

/// A workspace an earlier bitx installed (its install state recorded with the rule version before this fix, `fp28`, and
/// node_modules laid out without the component's own version) is planned and laid out again by the next install, not
/// "already up to date": the component gets its own version then. bit.lock doesn't change.
#[test]
fn an_install_by_an_earlier_rule_version_is_laid_out_again() {
    let h = ws("dev", false);
    assert_component_pins_its_theme(&h);
    let lock = h.read("bit.lock");
    // the inputs this version fingerprints; the same with the earlier rule version
    let r = h.run_with("install", &[("BITX_INSTALL_FP", "1")]);
    assert!(r.ok && r.out.contains("already up to date"), "nothing changed:\n{}", r.out);
    let inputs = h.read("node_modules/.bitx-install-fp.txt");
    let (first, rest) = inputs.split_once('\n').unwrap();
    assert!(first.starts_with("fp") && first != "fp28", "the fingerprint's rule version: {first}");
    let old = format!("fp28\n{rest}");
    let state_path = "node_modules/.bitx-install.json";
    let mut state: Value = serde_json::from_str(&h.read(state_path)).unwrap();
    state["fingerprint"] = json!(sha1_smol::Sha1::from(old.as_bytes()).digest().to_string());
    h.write(state_path, &state.to_string());
    let _ = std::fs::remove_file(h.path("node_modules/.bitx-install-fp.txt"));
    // the earlier layout: no own versions in the component's folder
    std::fs::remove_dir_all(h.path("comp1/node_modules")).unwrap();
    let out = h.bit("install");
    assert!(!out.contains("already up to date"), "an earlier rule version's install is planned again:\n{out}");
    assert_component_pins_its_theme(&h);
    assert_eq!(h.read("bit.lock"), lock, "bit.lock doesn't change");
    // ...and the next one is up to date again
    assert!(h.bit("install").contains("already up to date"));
}
