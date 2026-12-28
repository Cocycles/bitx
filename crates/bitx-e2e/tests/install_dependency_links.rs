//! Every package an install lays out has its own dependencies linked next to it, as pnpm (legacy's installer) links
//! them - whatever brought the package in:
//! - a version a package depends on, and also peers on, whose range rejects the workspace's version of that peer keeps
//!   its own version - with that version's dependencies (a tester's `vitest: ^2` with vitest 3 in the workspace: the
//!   vitest 2 node was laid out bare, and its `import { execa } from 'execa'` found a hoisted execa 2);
//! - an npm alias (`"ramda": "npm:@pnpm/ramda@0.28.1"`) at any depth is linked under the alias, from the registry and
//!   from a component's stored graph (which records a transitive dependency by its package id only);
//! - a peer range pnpm reads loosely (`<9 && ^8.0.0`, `>=3.0.0 || insiders`) is satisfied by the workspace's version,
//!   never reported as a package that couldn't be resolved;
//! - the root's version of a package components declare differently (`*` in one, `^5.4.5` in another) is the one
//!   legacy's root manifest asks for (their intersection), not the newest release `*` allows - and a peer gets a version
//!   inside its range;
//! - with legacy's `rootComponents`, a component's own declared range resolving to another version than legacy's root
//!   importer has is linked in the component's node_modules (pnpm's dedupeDirectDeps), as legacy lays it out - Nuxt
//!   resolves vue from the app's own `node_modules` only.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;
use std::fs;
use std::path::Path;

fn registry(h: &Helper, packages: &[Package]) {
    let reg = h.npm_registry(&[]);
    for p in packages {
        reg.publish(h, p);
    }
    reg.publish_default_env_types(h);
    reg.route_all(h);
    h.keep(reg);
}

fn pkg(name: &str, version: &str, manifest: Value) -> Package {
    Package::new(name, version).manifest(manifest)
}

/// bit.lock's packages section (the file is a comment line, then JSON).
fn lock(h: &Helper) -> Value {
    let s = h.read("bit.lock");
    serde_json::from_str::<Value>(&s[s.find('{').unwrap()..]).unwrap()["packages"].clone()
}

/// `name@version` → its `.pnpm` directory name prefix (`@scope/x` → `@scope+x`)
fn node_dir_prefix(id: &str) -> String {
    id.replace('/', "+")
}

/// The install's invariant: every `.pnpm` node of a package bit.lock describes has each of its recorded dependencies
/// linked next to it (by the name it requires it under). The nodes missing some, with what they miss.
fn nodes_missing_dependencies(h: &Helper) -> Vec<String> {
    let lock = lock(h);
    let pnpm = h.path("node_modules/.pnpm");
    let dirs: Vec<String> = fs::read_dir(&pnpm).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    let mut bad = Vec::new();
    for (id, entry) in lock["resolved"].as_object().into_iter().flatten() {
        let Some((name, _)) = id.rsplit_once('@').filter(|(n, _)| !n.is_empty()) else { continue };
        let prefix = node_dir_prefix(id);
        for d in dirs.iter().filter(|d| **d == prefix || d.starts_with(&format!("{prefix}_"))) {
            let nm = pnpm.join(d).join("node_modules");
            if !nm.join(name).is_dir() {
                continue;
            }
            let missing: Vec<String> = entry["deps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|dep| dep.as_str())
                .filter_map(|dep| {
                    let link = entry["aliases"][dep].as_str().map(String::from).unwrap_or_else(|| dep.split('(').next().unwrap().rsplit_once('@').unwrap().0.to_string());
                    (link != name && fs::symlink_metadata(nm.join(&link)).is_err()).then(|| dep.to_string())
                })
                .collect();
            if !missing.is_empty() {
                bad.push(format!("{d}: {missing:?}"));
            }
        }
    }
    bad
}

/// The version of the package `name` resolves to from the directory `from` (Node's lookup: each `node_modules` up).
fn resolves_from(from: &Path, name: &str) -> Option<String> {
    for dir in from.ancestors() {
        let pj = dir.join("node_modules").join(name).join("package.json");
        if let Ok(s) = fs::read_to_string(&pj) {
            return serde_json::from_str::<Value>(&s).ok()?["version"].as_str().map(String::from);
        }
    }
    None
}

/// The real directory of the package `.pnpm/<node>/node_modules/<name>` for the one node of `id` there.
fn node_package_dir(h: &Helper, id: &str) -> std::path::PathBuf {
    let prefix = node_dir_prefix(id);
    let name = id.rsplit_once('@').unwrap().0;
    let pnpm = h.path("node_modules/.pnpm");
    let dirs: Vec<String> = fs::read_dir(&pnpm)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|d| *d == prefix || d.starts_with(&format!("{prefix}_")))
        .collect();
    assert_eq!(dirs.len(), 1, "{id}: {dirs:?}");
    pnpm.join(&dirs[0]).join("node_modules").join(name)
}

/// A tester depends on `@types/kit` 1 and peers on `^1` (as vitest-tester does vitest); the workspace's @types/kit is 2
/// (one version for every @types package). The tester keeps its @types/kit 1 - laid out with its own dependencies.
#[test]
fn a_peer_version_the_workspace_version_doesnt_satisfy_keeps_its_dependencies() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("kit-helper", "1.0.0", json!({})),
            pkg("kit-helper", "2.0.0", json!({})),
            pkg("@types/kit", "1.0.0", json!({ "dependencies": { "kit-helper": "^1.0.0" } })),
            pkg("@types/kit", "2.0.0", json!({ "dependencies": { "kit-helper": "^2.0.0" } })),
            pkg("kit-tester", "1.0.0", json!({ "dependencies": { "@types/kit": "1.0.0" }, "peerDependencies": { "@types/kit": "^1.0.0" } })),
        ],
    );
    h.write("comp1/index.ts", "import 'kit-tester';\n\nexport const a = 1;\n");
    h.bit("add comp1");
    h.bit("install @types/kit@2.0.0 kit-tester@1.0.0");
    // the tester's own @types/kit 1, with its kit-helper 1
    let tester = node_package_dir(&h, "kit-tester@1.0.0");
    assert_eq!(resolves_from(&tester, "@types/kit").as_deref(), Some("1.0.0"));
    let kit1 = node_package_dir(&h, "@types/kit@1.0.0");
    assert_eq!(resolves_from(&kit1, "kit-helper").as_deref(), Some("1.0.0"));
    assert_eq!(nodes_missing_dependencies(&h), Vec::<String>::new());
    // and so does an install over it, from bit.lock
    h.remove("node_modules");
    h.bit("install");
    assert_eq!(resolves_from(&node_package_dir(&h, "@types/kit@1.0.0"), "kit-helper").as_deref(), Some("1.0.0"));
    assert_eq!(nodes_missing_dependencies(&h), Vec::<String>::new());
}

fn alias_packages() -> Vec<Package> {
    vec![
        pkg("@alias/ramda", "0.28.1", json!({})).file("src/isEmpty.js", "module.exports = (x) => x == null || x.length === 0;\n"),
        pkg("hasher", "1.0.0", json!({ "dependencies": { "ramda": "npm:@alias/ramda@0.28.1" } }))
            .file("index.js", "module.exports = require('ramda/src/isEmpty');\n"),
        // two versions of one package, one under an alias (@isaacs/cliui's `string-width-cjs`)
        pkg("str-width", "4.2.3", json!({})).file("index.js", "module.exports = 4;\n"),
        pkg("str-width", "5.1.2", json!({})).file("index.js", "module.exports = 5;\n"),
        pkg("cli-wrap", "8.0.2", json!({ "dependencies": { "str-width": "^5.1.2", "str-width-cjs": "npm:str-width@^4.2.0" } }))
            .file("index.js", "module.exports = [require('str-width'), require('str-width-cjs')];\n"),
        pkg("calc-state", "1.0.0", json!({ "dependencies": { "hasher": "^1.0.0", "cli-wrap": "^8.0.0" } }))
            .file("index.js", "const h = require('hasher');\nmodule.exports = (x) => [h(x), ...require('cli-wrap')].join(',');\n"),
    ]
}

fn assert_alias_linked(h: &Helper) {
    let hasher = node_package_dir(h, "hasher@1.0.0");
    let link = hasher.parent().unwrap().join("ramda");
    assert!(link.join("src/isEmpty.js").is_file(), "ramda isn't linked next to hasher: {:?}", fs::read_dir(hasher.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect::<Vec<_>>());
    let out = std::process::Command::new("node").arg("-e").arg("console.log(require('calc-state')([]))").current_dir(h.path("")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true,5,4", "{out:?}");
}

/// An npm alias two levels down, resolved from the registry: recorded in bit.lock and linked under the alias.
#[test]
fn a_transitive_npm_alias_is_linked_under_its_alias() {
    let h = Helper::new();
    registry(&h, &alias_packages());
    h.write("comp1/index.js", "module.exports = require('calc-state');\n");
    h.bit("add comp1");
    h.bit("install calc-state@1.0.0");
    let l = lock(&h);
    assert_eq!(l["resolved"]["hasher@1.0.0"]["aliases"]["@alias/ramda@0.28.1"], "ramda", "{l}");
    assert!(l["resolved"]["@alias/ramda@0.28.1"].is_object(), "{l}");
    assert_alias_linked(&h);
    assert_eq!(nodes_missing_dependencies(&h), Vec::<String>::new());
}

/// The same alias from a tagged component's stored graph alone (no bit.lock): a graph records hasher's dependency as
/// `@alias/ramda@0.28.1`, without the name hasher requires it by - the manifest has it.
#[test]
fn a_transitive_npm_alias_from_a_stored_graph_is_linked_under_its_alias() {
    let h = Helper::new();
    let mut packages = alias_packages();
    // the default env's dev packages: a component's graph is recorded only when its whole tree is installed
    packages.push(Package::new("@types/jest", "26.0.20"));
    packages.push(Package::new("@types/node", "22.10.5"));
    registry(&h, &packages);
    h.write("comp1/index.js", "module.exports = require('calc-state');\n");
    h.bit("add comp1");
    h.bit("install calc-state@1.0.0 @types/jest@26.0.20 @types/node@22.10.5");
    h.bit("tag -m first");
    h.remove("node_modules");
    h.remove("bit.lock");
    h.bit("install");
    assert_alias_linked(&h);
}

/// `eslint: "<9 && ^8.0.0"` isn't a range node-semver parses, nor is `>=3.0.0 || insiders` (a dist-tag): pnpm reads an
/// invalid alternative as `*`, so the workspace's version satisfies them - linked, nothing reported.
#[test]
fn loosely_written_peer_ranges_take_the_workspace_version() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("lintish", "8.1.0", json!({})),
            pkg("lintish", "9.0.0", json!({})),
            pkg("csstool", "3.4.0", json!({})),
            pkg("lint-plugin", "1.0.0", json!({ "peerDependencies": { "lintish": "<9 && ^8.0.0" } })),
            pkg("anim-plugin", "1.0.0", json!({ "peerDependencies": { "csstool": ">=3.0.0 || insiders" } })),
        ],
    );
    h.write("comp1/index.js", "require('lint-plugin');\nrequire('anim-plugin');\n");
    h.bit("add comp1");
    let out = h.bit("install lintish@8.1.0 csstool@3.4.0 lint-plugin@1.0.0 anim-plugin@1.0.0");
    assert!(!out.contains("couldn't resolve") && !out.contains("no published version"), "{out}");
    assert_eq!(resolves_from(&node_package_dir(&h, "lint-plugin@1.0.0"), "lintish").as_deref(), Some("8.1.0"));
    assert_eq!(resolves_from(&node_package_dir(&h, "anim-plugin@1.0.0"), "csstool").as_deref(), Some("3.4.0"));
    // and a fresh install from bit.lock says nothing either
    h.remove("node_modules");
    let again = h.bit("install");
    assert!(!again.contains("couldn't resolve") && !again.contains("no published version"), "{again}");
}

/// Two components declare `tsish` as `*` and one as `^5.4.5`: the root's version is legacy's root manifest's - the
/// intersection, 5.x - not tsish 7 (`*`'s newest), and a plugin peering on `^4.9 || ^5` gets that 5.x.
#[test]
fn the_root_version_satisfies_every_components_range() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("tsish", "5.4.5", json!({})),
            pkg("tsish", "5.9.3", json!({})),
            pkg("tsish", "7.0.2", json!({})),
            pkg("dts-plugin", "1.0.0", json!({ "peerDependencies": { "tsish": "^4.9.0 || ^5.0.0" } })),
        ],
    );
    for c in ["comp1", "comp2", "comp3"] {
        h.write(&format!("{c}/index.js"), "require('tsish');\nrequire('dts-plugin');\n");
        h.bit(&format!("add {c}"));
    }
    h.bit("deps set comp1 tsish@* dts-plugin@1.0.0");
    h.bit("deps set comp2 tsish@* dts-plugin@1.0.0");
    h.bit("deps set comp3 tsish@^5.4.5 dts-plugin@1.0.0");
    h.bit("install");
    let root: Value = serde_json::from_str(&h.read("node_modules/tsish/package.json")).unwrap();
    assert_eq!(root["version"], "5.9.3", "{}", h.read("bit.lock"));
    assert_eq!(resolves_from(&node_package_dir(&h, "dts-plugin@1.0.0"), "tsish").as_deref(), Some("5.9.3"));
    // the second install has nothing to do
    let again = h.bit("install");
    assert!(!again.contains("bit.lock   updated"), "{again}");
}

/// workspace.jsonc without its comments (`//` lines and `/* */` blocks; none sit inside strings in bitx's template).
fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    out.push_str(rest);
    out.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n")
}

/// `rootComponents`: two components pin `vueish` 3.2.47 (legacy's root takes it), a third declares `^3.0.0`, which
/// resolves to 3.5.46 (another package has it): only the third gets its own vueish, in its dir.
#[test]
fn root_components_link_a_components_own_version_next_to_it() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("vueish", "3.2.47", json!({})),
            pkg("vueish", "3.5.46", json!({})),
            pkg("router-ish", "1.0.0", json!({ "dependencies": { "vueish": "3.5.46" } })),
        ],
    );
    for c in ["comp1", "comp2", "comp3"] {
        h.write(&format!("{c}/index.js"), "require('vueish');\nrequire('router-ish');\n");
        h.bit(&format!("add {c}"));
    }
    let src = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_comments(&src)).unwrap();
    v["teambit.dependencies/dependency-resolver"]["rootComponents"] = json!(true);
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
    h.bit("deps set comp1 vueish@3.2.47 router-ish@1.0.0");
    h.bit("deps set comp2 vueish@3.2.47 router-ish@1.0.0");
    h.bit("deps set comp3 vueish@^3.0.0 router-ish@1.0.0");
    h.bit("install");
    let own = |c: &str| fs::read_to_string(h.path(&format!("{c}/node_modules/vueish/package.json"))).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v["version"].as_str().map(String::from));
    assert_eq!(own("comp3").as_deref(), Some("3.5.46"));
    assert_eq!(own("comp1"), None);
    assert_eq!(own("comp2"), None);
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

fn set_root_components(h: &Helper) {
    let src = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_comments(&src)).unwrap();
    v["teambit.dependencies/dependency-resolver"]["rootComponents"] = json!(true);
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

/// The version a component's own `node_modules/<name>` link resolves to (None: no link of its own).
fn own_version(h: &Helper, comp: &str, name: &str) -> Option<String> {
    let at = h.path(&format!("{comp}/node_modules/{name}"));
    fs::symlink_metadata(&at).ok()?;
    serde_json::from_str::<Value>(&fs::read_to_string(at.join("package.json")).ok()?).ok()?["version"].as_str().map(String::from)
}

/// Two components pin `provider-ish` 1.0.0 (the root's); the app has no dependency on it. Then the app starts
/// declaring 2.0.0 (a lane switch brought that version of it): the install over the existing node_modules links the
/// app's own 2.0.0 in its dir - Node would otherwise find the root's 1.0.0 - and an install after it keeps it.
fn a_component_declaring_another_version_than_the_root_gets_its_own_link(root_components: bool) {
    let h = Helper::new();
    registry(&h, &[pkg("provider-ish", "1.0.0", json!({})), pkg("provider-ish", "2.0.0", json!({})), pkg("other-ish", "1.0.0", json!({}))]);
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "require('provider-ish');\n");
        h.bit(&format!("add {c}"));
    }
    h.write("app/index.js", "require('other-ish');\n");
    h.bit("add app");
    if root_components {
        set_root_components(&h);
    }
    h.bit("deps set comp1 provider-ish@1.0.0");
    h.bit("deps set comp2 provider-ish@1.0.0");
    h.bit("deps set app other-ish@1.0.0");
    h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish"), None);
    assert_eq!(resolves_from(&h.path("app"), "provider-ish").as_deref(), Some("1.0.0"));
    // the app now declares provider-ish 2.0.0
    h.write("app/index.js", "require('other-ish');\nrequire('provider-ish');\n");
    h.bit("deps set app provider-ish@2.0.0");
    let out = h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish").as_deref(), Some("2.0.0"), "{out}");
    assert_eq!(resolves_from(&h.path("comp1"), "provider-ish").as_deref(), Some("1.0.0"));
    let again = h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish").as_deref(), Some("2.0.0"), "{again}");
}

/// Every component pins `provider-ish` 2.0.0 (the root's, so the app has no link of its own). Then the others move to
/// 1.0.0 (a lane switch brought their older versions): the root moves to 1.0.0, and the app - still on 2.0.0 - gets its
/// own link to 2.0.0.
fn the_root_moving_away_from_a_components_version_links_it_next_to_it(root_components: bool) {
    let h = Helper::new();
    registry(&h, &[pkg("provider-ish", "1.0.0", json!({})), pkg("provider-ish", "2.0.0", json!({}))]);
    for c in ["comp1", "comp2", "comp3", "app"] {
        h.write(&format!("{c}/index.js"), "require('provider-ish');\n");
        h.bit(&format!("add {c}"));
    }
    if root_components {
        set_root_components(&h);
    }
    for c in ["comp1", "comp2", "comp3", "app"] {
        h.bit(&format!("deps set {c} provider-ish@2.0.0"));
    }
    h.bit("install");
    assert_eq!(resolves_from(&h.path("app"), "provider-ish").as_deref(), Some("2.0.0"));
    assert_eq!(own_version(&h, "app", "provider-ish"), None);
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("deps set {c} provider-ish@1.0.0"));
    }
    let out = h.bit("install");
    assert_eq!(resolves_from(&h.path("comp1"), "provider-ish").as_deref(), Some("1.0.0"), "{out}");
    assert_eq!(resolves_from(&h.path("app"), "provider-ish").as_deref(), Some("2.0.0"), "{out}");
    let again = h.bit("install");
    assert_eq!(resolves_from(&h.path("app"), "provider-ish").as_deref(), Some("2.0.0"), "{again}");
}

/// The version the app starts declaring is one the install already lays out (another package depends on it), so the
/// packages - and the plan's nodes - stay as they were: the app's own link to it is made all the same.
fn a_component_declaring_an_installed_version_gets_its_own_link(root_components: bool) {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("provider-ish", "1.0.0", json!({})),
            pkg("provider-ish", "2.0.0", json!({})),
            pkg("uses-provider", "1.0.0", json!({ "dependencies": { "provider-ish": "2.0.0" } })),
        ],
    );
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "require('provider-ish');\nrequire('uses-provider');\n");
        h.bit(&format!("add {c}"));
    }
    h.write("app/index.js", "require('uses-provider');\n");
    h.bit("add app");
    if root_components {
        set_root_components(&h);
    }
    h.bit("deps set comp1 provider-ish@1.0.0 uses-provider@1.0.0");
    h.bit("deps set comp2 provider-ish@1.0.0 uses-provider@1.0.0");
    h.bit("deps set app uses-provider@1.0.0");
    h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish"), None);
    h.write("app/index.js", "require('uses-provider');\nrequire('provider-ish');\n");
    h.bit("deps set app provider-ish@2.0.0");
    let out = h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish").as_deref(), Some("2.0.0"), "{out}");
    assert_eq!(resolves_from(&h.path("comp1"), "provider-ish").as_deref(), Some("1.0.0"));
    let again = h.bit("install");
    assert_eq!(own_version(&h, "app", "provider-ish").as_deref(), Some("2.0.0"), "{again}");
}

#[test]
fn a_component_declaring_an_installed_version_gets_its_own_link_isolated() {
    a_component_declaring_an_installed_version_gets_its_own_link(false);
}

#[test]
fn root_components_a_component_declaring_an_installed_version_gets_its_own_link() {
    a_component_declaring_an_installed_version_gets_its_own_link(true);
}

#[test]
fn the_root_moving_away_from_a_components_version_links_it_next_to_it_isolated() {
    the_root_moving_away_from_a_components_version_links_it_next_to_it(false);
}

#[test]
fn root_components_the_root_moving_away_from_a_components_version_links_it_next_to_it() {
    the_root_moving_away_from_a_components_version_links_it_next_to_it(true);
}

#[test]
fn a_component_declaring_another_version_than_the_root_gets_its_own_link_on_the_next_install() {
    a_component_declaring_another_version_than_the_root_gets_its_own_link(false);
}

#[test]
fn root_components_a_component_declaring_another_version_than_the_root_gets_its_own_link_on_the_next_install() {
    a_component_declaring_another_version_than_the_root_gets_its_own_link(true);
}
