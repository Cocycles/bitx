//! Install's peers and overrides, as pnpm (legacy's installer) resolves them:
//! - an optional peer comes from the dependent's own context (its parent's dependencies, up to the importer): a
//!   package reached from contexts with different versions is a variant per context, and none is linked when nothing
//!   above provides it; a bit.lock entry never lists two versions of one dependency (one that does - merged peer
//!   variants an older bitx seeded - heals on the next install, and so do the links it made);
//! - a required peer whose declared range rejects the root's version comes from the context all the same (pnpm only
//!   warns): one React for a component's dependencies and the component, and links an older bitx made heal;
//! - the workspace's `overrides` apply to every dependency, transitive and peer ones included: nothing else of an
//!   overridden package is installed or locked, and a lock resolved before the override is resolved again;
//! - a dependency the lock names without describing it is resolved at its version, with its own dependencies;
//! - pnpm's hidden hoist leaves out the packages the root links, so an undeclared dependency resolves to the root's;
//! - a component's own declared version (its env's too) of a package other packages peer on is in its node_modules;
//! - offline, a locked version already installed is used as it is, and one the registry is needed for fails the
//!   install without changing anything.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;
use std::path::{Path, PathBuf};

const DR: &str = "teambit.dependencies/dependency-resolver";

fn registry(h: &Helper, packages: &[Package]) {
    let reg = h.npm_registry(&[]);
    for p in packages {
        reg.publish(h, p);
    }
    reg.route_all(h);
    h.keep(reg);
}

fn pkg(name: &str, version: &str, manifest: Value) -> Package {
    Package::new(name, version).manifest(manifest)
}

fn edit_dr(h: &Helper, f: impl FnOnce(&mut Value)) {
    let src = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_comments(&src)).unwrap();
    f(&mut v[DR]);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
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
    out.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The real directory of the package linked at `node_modules/<name>`, then of each dependency down `chain` (siblings
/// in its `.pnpm` node, as Node resolves them).
fn package_dir(h: &Helper, chain: &[&str]) -> Option<PathBuf> {
    let mut dir = h
        .path(&format!("node_modules/{}", chain[0]))
        .canonicalize()
        .ok()?;
    for dep in &chain[1..] {
        dir = node_modules_of(&dir, &chain_name(&dir))
            .join(dep)
            .canonicalize()
            .ok()?;
    }
    Some(dir)
}

fn chain_name(dir: &Path) -> String {
    let pj: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap()).unwrap();
    pj["name"].as_str().unwrap().to_string()
}

/// `…/node_modules/<name>` → `…/node_modules`
fn node_modules_of(dir: &Path, name: &str) -> PathBuf {
    let mut d = dir.to_path_buf();
    for _ in name.split('/') {
        d = d.parent().unwrap().to_path_buf();
    }
    d
}

/// The version of `dep` the package at the end of `chain` gets (None: nothing linked next to it).
fn sees(h: &Helper, chain: &[&str], dep: &str) -> Option<String> {
    let dir = package_dir(h, chain).unwrap_or_else(|| panic!("{chain:?} isn't installed"));
    let pj = node_modules_of(&dir, &chain_name(&dir))
        .join(dep)
        .join("package.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(pj).ok()?).ok()?;
    v["version"].as_str().map(String::from)
}

/// bit.lock's packages section (the file is a comment line, then JSON).
fn lock(h: &Helper) -> Value {
    let s = h.read("bit.lock");
    serde_json::from_str::<Value>(&s[s.find('{').unwrap()..]).unwrap()["packages"].clone()
}

fn write_lock_entry(h: &Helper, id: &str, deps: Value) {
    let s = h.read("bit.lock");
    let (head, body) = s.split_at(s.find('{').unwrap());
    let mut v: Value = serde_json::from_str(body).unwrap();
    v["packages"]["resolved"][id]["deps"] = deps;
    h.write(
        "bit.lock",
        &format!("{head}{}\n", serde_json::to_string_pretty(&v).unwrap()),
    );
}

/// tsish (two versions) is an optional peer of parserish and of its estreeish; three hosts depend on parserish, two
/// with their own tsish.
fn optional_peer_ws() -> Helper {
    let h = Helper::new();
    let optional = |deps: Value| json!({ "dependencies": deps, "peerDependencies": { "tsish": "*" }, "peerDependenciesMeta": { "tsish": { "optional": true } } });
    registry(
        &h,
        &[
            pkg("tsish", "1.0.0", json!({})),
            pkg("tsish", "2.0.0", json!({})),
            pkg("estreeish", "1.0.0", optional(json!({}))),
            pkg(
                "parserish",
                "1.0.0",
                optional(json!({ "estreeish": "1.0.0" })),
            ),
            pkg(
                "host-a",
                "1.0.0",
                json!({ "dependencies": { "parserish": "1.0.0", "tsish": "1.0.0" } }),
            ),
            pkg(
                "host-b",
                "1.0.0",
                json!({ "dependencies": { "parserish": "1.0.0", "tsish": "2.0.0" } }),
            ),
            pkg(
                "host-c",
                "1.0.0",
                json!({ "dependencies": { "parserish": "1.0.0" } }),
            ),
        ],
    );
    h.bit("install host-a@1.0.0 host-b@1.0.0 host-c@1.0.0");
    h
}

#[test]
fn an_optional_peer_comes_from_the_dependents_context() {
    let h = optional_peer_ws();
    assert_eq!(
        sees(&h, &["host-a", "parserish"], "tsish").as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        sees(&h, &["host-a", "parserish", "estreeish"], "tsish").as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        sees(&h, &["host-b", "parserish"], "tsish").as_deref(),
        Some("2.0.0")
    );
    assert_eq!(
        sees(&h, &["host-b", "parserish", "estreeish"], "tsish").as_deref(),
        Some("2.0.0")
    );
    // nothing above host-c's parser provides one: none linked
    assert_eq!(sees(&h, &["host-c", "parserish"], "tsish"), None);
    assert_eq!(
        sees(&h, &["host-c", "parserish", "estreeish"], "tsish"),
        None
    );
    // the lock records the package once, without the peer
    assert_eq!(
        lock(&h)["resolved"]["parserish@1.0.0"]["deps"],
        json!(["estreeish@1.0.0"])
    );
}

/// A component's own version of a package (its config pins one the root doesn't have) is installed in the component's
/// context - its peers from the component and the workspace root, as pnpm resolves a component importer's - not
/// whichever context reached that version first: here host-b's, whose tsish 2 isn't the component's. (bit-cloud's
/// cloud-provider@0.0.49 came with an env's @apollo/client while the component had the root's: two @apollo/client
/// copies in one type check.)
#[test]
fn a_components_own_version_gets_its_peers_from_the_components_context() {
    let h = Helper::new();
    let optional = |deps: Value| json!({ "dependencies": deps, "peerDependencies": { "tsish": "*" }, "peerDependenciesMeta": { "tsish": { "optional": true } } });
    registry(
        &h,
        &[
            pkg("tsish", "1.0.0", json!({})),
            pkg("tsish", "2.0.0", json!({})),
            pkg("parserish", "1.0.0", optional(json!({}))),
            pkg("parserish", "2.0.0", optional(json!({}))),
            pkg(
                "host-b",
                "1.0.0",
                json!({ "dependencies": { "parserish": "1.0.0", "tsish": "2.0.0" } }),
            ),
        ],
    );
    h.write(
        "comp1/index.ts",
        "import 'parserish';\nimport 'tsish';\n\nexport const a = 1;\n",
    );
    h.bit("add comp1");
    h.bit("install tsish@1.0.0 parserish@2.0.0 host-b@1.0.0");
    h.bit("deps set comp1 parserish@^1.0.0");
    h.bit("install");
    assert_eq!(sees(&h, &["parserish"], "tsish").as_deref(), Some("1.0.0"));
    assert_eq!(
        sees(&h, &["host-b", "parserish"], "tsish").as_deref(),
        Some("2.0.0")
    );
    // the component's own parserish 1.0.0, in its dir, sees the root's tsish (the component's), not host-b's
    let own = h
        .path("comp1/node_modules/parserish")
        .canonicalize()
        .expect("comp1's own parserish");
    assert_eq!(chain_name(&own), "parserish");
    let pj: Value =
        serde_json::from_str(&std::fs::read_to_string(own.join("package.json")).unwrap()).unwrap();
    assert_eq!(pj["version"], "1.0.0");
    let tsish: Value = serde_json::from_str(
        &std::fs::read_to_string(node_modules_of(&own, "parserish").join("tsish/package.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tsish["version"], "1.0.0");
}

#[test]
fn a_lock_with_merged_peer_variants_heals() {
    let h = optional_peer_ws();
    // what an older bitx left: a lock listing every tsish on the parser, and the link it made from that
    write_lock_entry(
        &h,
        "parserish@1.0.0",
        json!(["estreeish@1.0.0", "tsish@1.0.0", "tsish@2.0.0"]),
    );
    let c_parser = package_dir(&h, &["host-c", "parserish"]).unwrap();
    let nm = node_modules_of(&c_parser, "parserish");
    let tsish_2 = package_dir(&h, &["host-b", "parserish"])
        .map(|d| node_modules_of(&d, "parserish").join("tsish"))
        .unwrap()
        .canonicalize()
        .unwrap();
    symlink(&tsish_2, nm.join("tsish")).unwrap();
    assert_eq!(
        sees(&h, &["host-c", "parserish"], "tsish").as_deref(),
        Some("2.0.0")
    );
    // (and the record of the layout it planned: not this bitx's)
    h.remove("node_modules/.bitx-install.json");

    h.bit("install");
    let parser = &lock(&h)["resolved"]["parserish@1.0.0"];
    assert_eq!(parser["deps"], json!(["estreeish@1.0.0"]), "{parser}");
    assert_eq!(sees(&h, &["host-c", "parserish"], "tsish"), None);
    assert_eq!(
        sees(&h, &["host-a", "parserish"], "tsish").as_deref(),
        Some("1.0.0")
    );
    assert_eq!(
        sees(&h, &["host-b", "parserish"], "tsish").as_deref(),
        Some("2.0.0")
    );
}

/// A dependency bit.lock names but doesn't describe - no `resolved` entry of its own, what an older bitx wrote when it
/// reused a version a graph only named as a neighbour - is resolved at its version and installed with its own
/// dependencies, then recorded. Installed bare, Node found whatever was hoisted in their place: execa 10 (ESM, no default
/// export) for an env's linter declaring execa ^5, so the env couldn't lint.
#[test]
fn a_locked_dependency_nothing_describes_gets_its_dependencies() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("execish", "5.0.0", json!({})),
            pkg("execish", "10.0.0", json!({})),
            pkg(
                "linterish",
                "2.0.0",
                json!({ "dependencies": { "execish": "^5.0.0" } }),
            ),
            pkg(
                "envish",
                "1.0.0",
                json!({ "dependencies": { "linterish": "2.0.0" } }),
            ),
        ],
    );
    h.bit("install envish@1.0.0 execish@10.0.0");
    assert_eq!(
        sees(&h, &["envish", "linterish"], "execish").as_deref(),
        Some("5.0.0")
    );
    // the lock an older bitx left: envish names linterish, nothing describes it
    let s = h.read("bit.lock");
    let (head, body) = s.split_at(s.find('{').unwrap());
    let mut v: Value = serde_json::from_str(body).unwrap();
    v["packages"]["resolved"]
        .as_object_mut()
        .unwrap()
        .remove("linterish@2.0.0");
    h.write(
        "bit.lock",
        &format!("{head}{}\n", serde_json::to_string_pretty(&v).unwrap()),
    );
    h.remove("node_modules");

    h.bit("install");
    assert_eq!(
        sees(&h, &["envish", "linterish"], "execish").as_deref(),
        Some("5.0.0")
    );
    assert_eq!(
        lock(&h)["resolved"]["linterish@2.0.0"]["deps"],
        json!(["execish@5.0.0"])
    );
    // not a root: the root keeps the workspace's own version
    let root: Value = serde_json::from_str(&h.read("node_modules/execish/package.json")).unwrap();
    assert_eq!(root["version"], "10.0.0");
    assert!(!h.path("node_modules/linterish").exists());
    // recorded once: the next install has nothing to do
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

/// `@types/bitx-e2e-react` in four versions; lib-a and lib-b depend on a 17 and a 19, lib-c peer-depends on it.
fn overridden_ws() -> Helper {
    let h = Helper::new();
    let types = "@types/bitx-e2e-react";
    registry(
        &h,
        &[
            pkg(types, "17.0.0", json!({})),
            pkg(types, "18.0.0", json!({})),
            pkg(types, "18.1.0", json!({})),
            pkg(types, "19.0.0", json!({})),
            pkg(
                "lib-a",
                "1.0.0",
                json!({ "dependencies": { types: "^17.0.0" } }),
            ),
            pkg(
                "lib-b",
                "1.0.0",
                json!({ "dependencies": { types: "^19.0.0" } }),
            ),
            pkg(
                "lib-c",
                "1.0.0",
                json!({ "peerDependencies": { types: ">=16" } }),
            ),
        ],
    );
    h
}

fn types_versions_installed(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter_map(|d| d.strip_prefix("@types+bitx-e2e-react@").map(String::from))
        .collect();
    v.sort();
    v
}

fn types_versions_locked(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = lock(h)["resolved"]
        .as_object()
        .unwrap()
        .keys()
        .filter_map(|k| k.strip_prefix("@types/bitx-e2e-react@").map(String::from))
        .collect();
    v.sort();
    v
}

#[test]
fn overrides_apply_to_every_dependency() {
    let h = overridden_ws();
    edit_dr(&h, |dr| {
        dr["overrides"] = json!({ "@types/bitx-e2e-react": "^18.0.0" })
    });
    h.bit("install lib-a@1.0.0 lib-b@1.0.0 lib-c@1.0.0");
    assert_eq!(types_versions_installed(&h), ["18.1.0"]);
    assert_eq!(types_versions_locked(&h), ["18.1.0"]);
    assert_eq!(
        sees(&h, &["lib-a"], "@types/bitx-e2e-react").as_deref(),
        Some("18.1.0")
    );
    assert_eq!(
        sees(&h, &["lib-b"], "@types/bitx-e2e-react").as_deref(),
        Some("18.1.0")
    );
    assert_eq!(
        sees(&h, &["lib-c"], "@types/bitx-e2e-react").as_deref(),
        Some("18.1.0")
    );
    // nothing declares the type package (an override isn't a dependency): legacy keeps @types out of the public hoist
    // (Bit's publicHoistPattern, pnpm.package-manager.ts), so it's in the hidden hoist only, at the override's version.
    // (This test asserted it at the root before: that was bitx's peer plan, not legacy's layout.)
    assert!(
        std::fs::symlink_metadata(h.path("node_modules/@types/bitx-e2e-react")).is_err(),
        "an undeclared @types package isn't at the root"
    );
    let hoisted: Value = serde_json::from_str(
        &h.read("node_modules/.pnpm/node_modules/@types/bitx-e2e-react/package.json"),
    )
    .unwrap();
    assert_eq!(hoisted["version"], "18.1.0");
}

/// Only the type packages something declares are at the root (the workspace policy here, components otherwise), as
/// legacy's install links them; one only other packages depend on stays out - an older bitx's root link included,
/// removed on the next install - since TypeScript loads every `node_modules/@types` package into each compile.
#[test]
fn only_declared_types_are_at_the_root() {
    let h = overridden_ws();
    h.bit("install lib-a@1.0.0 lib-c@1.0.0");
    assert!(std::fs::symlink_metadata(h.path("node_modules/@types/bitx-e2e-react")).is_err());
    assert!(
        h.path("node_modules/.pnpm/node_modules/@types/bitx-e2e-react/package.json")
            .exists(),
        "still found by the packages' undeclared lookups"
    );
    // what an older bitx linked there (its peer plan put every @types package at the root) goes
    let hoisted =
        std::fs::read_link(h.path("node_modules/.pnpm/node_modules/@types/bitx-e2e-react"))
            .unwrap();
    // (relative on Unix; on Windows a junction, which holds the absolute path)
    let pnpm = h.path("node_modules/.pnpm");
    let node = hoisted
        .strip_prefix("../..")
        .or_else(|_| hoisted.strip_prefix(&pnpm))
        .expect("a link into a .pnpm node");
    std::fs::create_dir_all(h.path("node_modules/@types")).unwrap();
    symlink(
        Path::new("../.pnpm").join(node),
        h.path("node_modules/@types/bitx-e2e-react"),
    )
    .unwrap();
    assert!(h
        .path("node_modules/@types/bitx-e2e-react/package.json")
        .exists());
    std::fs::remove_file(h.path("node_modules/.bitx-install.json")).unwrap();
    h.bit("install");
    assert!(
        std::fs::symlink_metadata(h.path("node_modules/@types/bitx-e2e-react")).is_err(),
        "an older install's root link is removed"
    );
    // declared by the workspace policy: the root's
    h.bit("install @types/bitx-e2e-react@18.0.0");
    let root: Value =
        serde_json::from_str(&h.read("node_modules/@types/bitx-e2e-react/package.json")).unwrap();
    assert_eq!(root["version"], "18.0.0");
}

#[test]
fn an_override_added_later_resolves_the_lock_again() {
    let h = overridden_ws();
    h.bit("install lib-a@1.0.0 lib-b@1.0.0 lib-c@1.0.0");
    assert!(
        types_versions_locked(&h).len() > 1,
        "{:?}",
        types_versions_locked(&h)
    );
    edit_dr(&h, |dr| {
        dr["overrides"] = json!({ "@types/bitx-e2e-react": "^18.0.0" })
    });
    h.bit("install");
    assert_eq!(types_versions_locked(&h), ["18.1.0"]);
    assert_eq!(types_versions_installed(&h), ["18.1.0"]);
    assert_eq!(
        sees(&h, &["lib-a"], "@types/bitx-e2e-react").as_deref(),
        Some("18.1.0")
    );
    assert_eq!(
        sees(&h, &["lib-b"], "@types/bitx-e2e-react").as_deref(),
        Some("18.1.0")
    );
}

/// Bit's own harmony and legacy are never a package's own dependency (legacy's install overrides them to `-` in every
/// manifest and links the running Bit's): an aspect package keeps no harmony 0.4.6 of its own - a component reaching it
/// and Bit's harmony would have two `Aspect` types. A workspace policy pinning harmony makes it that version for
/// every package (legacy's forcedHarmonyVersion).
#[test]
fn no_package_gets_its_own_harmony_or_legacy() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("@teambit/harmony", "0.4.6", json!({})),
            pkg("@teambit/harmony", "0.4.12", json!({})),
            pkg("@teambit/legacy", "1.0.0", json!({})),
            pkg(
                "aspectish",
                "1.0.0",
                json!({ "dependencies": { "@teambit/harmony": "0.4.6", "@teambit/legacy": "1.0.0", "tsish": "1.0.0" } }),
            ),
            pkg("tsish", "1.0.0", json!({})),
        ],
    );
    h.bit("install aspectish@1.0.0");
    assert_eq!(sees(&h, &["aspectish"], "tsish").as_deref(), Some("1.0.0"));
    assert_eq!(sees(&h, &["aspectish"], "@teambit/harmony"), None);
    assert_eq!(sees(&h, &["aspectish"], "@teambit/legacy"), None);
    let nodes: Vec<String> = std::fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        !nodes
            .iter()
            .any(|n| n.starts_with("@teambit+harmony@") || n.starts_with("@teambit+legacy@")),
        "{nodes:?}"
    );
    // the policy pins harmony: that version, for the root and the packages
    h.bit("install @teambit/harmony@0.4.12");
    assert_eq!(
        sees(&h, &["aspectish"], "@teambit/harmony").as_deref(),
        Some("0.4.12")
    );
    assert_eq!(sees(&h, &["aspectish"], "@teambit/legacy"), None);
}

/// Every entry under `node_modules` (links not followed): its path and what it is - a link's target, a file's size.
fn snapshot(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(dir).unwrap().display().to_string();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.file_type().is_symlink() {
                out.push(format!(
                    "{rel} -> {}",
                    std::fs::read_link(&p).unwrap().display()
                ));
            } else if m.is_dir() {
                out.push(format!("{rel}/"));
                stack.push(p);
            } else {
                out.push(format!("{rel} {}", m.len()));
            }
        }
    }
    out.sort();
    out
}

/// A package that can't be fetched stops the install before node_modules (as pnpm does): nothing is pruned or
/// relinked and bit.lock isn't written - not a layout without it that drops what the last install linked - and the
/// install fails.
#[test]
fn a_package_that_cant_be_fetched_changes_nothing() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("lib-a", "1.0.0", json!({})),
            pkg("lib-b", "1.0.0", json!({})),
            pkg("lib-c", "1.0.0", json!({})),
        ],
    );
    h.bit("install lib-a@1.0.0 lib-b@1.0.0");
    // lib-b's recorded integrity is one no tarball has (and the store doesn't): its download fails
    let s = h.read("bit.lock");
    let (head, body) = s.split_at(s.find('{').unwrap());
    let mut v: Value = serde_json::from_str(body).unwrap();
    let bogus = format!("sha512-{}", "A".repeat(86) + "==");
    v["packages"]["resolved"]["lib-b@1.0.0"]["integrity"] = json!(bogus);
    if v["packages"]["integrity"].is_object() {
        v["packages"]["integrity"]["lib-b@1.0.0"] = json!(bogus);
    }
    h.write(
        "bit.lock",
        &format!("{head}{}\n", serde_json::to_string_pretty(&v).unwrap()),
    );
    let lock_before = h.read("bit.lock");
    let before = snapshot(&h.path("node_modules"));

    let out = h.run("install lib-c@1.0.0");
    assert!(!out.ok, "the install fails: {}", out.out);
    assert!(
        out.out.contains("install failed") && out.out.contains("lib-b@1.0.0"),
        "{}",
        out.out
    );
    assert_eq!(h.read("bit.lock"), lock_before, "bit.lock isn't written");
    assert_eq!(
        snapshot(&h.path("node_modules")),
        before,
        "node_modules is as it was"
    );
}

/// A component's own declared version of a package - its env's, as bit-cloud's @types/node 12.20.4 - is the
/// component's, in its node_modules, though other packages peer on that package and get the workspace's version
/// (jest-tester's @types/node 22.10.5): pnpm installs a component importer's own dependency, and the packages' peers
/// still converge.
#[test]
fn a_components_env_version_of_a_workspace_peer_is_its_own() {
    const TYPES: &str = "@types/bitx-e2e-nodeish";
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg(TYPES, "1.0.0", json!({})),
            pkg(TYPES, "2.0.0", json!({})),
            pkg(
                "testerish",
                "1.0.0",
                json!({ "peerDependencies": { TYPES: "*" } }),
            ),
        ],
    );
    // two envs, each with its version of the type package
    for (env, version) in [("old-env", "1.0.0"), ("new-env", "2.0.0")] {
        h.write(
            &format!("{env}/{env}.bit-env.ts"),
            "export class TypedEnv {}\nexport default new TypedEnv();\n",
        );
        h.write(
            &format!("{env}/index.ts"),
            &format!("export {{ TypedEnv }} from './{env}.bit-env';\n"),
        );
        h.write(
            &format!("{env}/env.jsonc"),
            &json!({ "policy": { "dev": [{ "name": TYPES, "version": version, "force": true }] } })
                .to_string(),
        );
        h.bit(&format!("add {env}"));
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), "export const a = 1;\n");
        h.bit(&format!("add {c}"));
    }
    // the workspace's version: the one most components have
    h.bit("envs set comp1 old-env");
    h.bit("envs set comp2 new-env");
    h.bit("envs set comp3 new-env");
    h.bit("install testerish@1.0.0");
    let version = |p: &str| {
        std::fs::read_to_string(h.path(&format!("{p}/package.json")))
            .ok()
            .and_then(|s| {
                serde_json::from_str::<Value>(&s).ok()?["version"]
                    .as_str()
                    .map(String::from)
            })
    };
    assert_eq!(
        version("node_modules/@types/bitx-e2e-nodeish").as_deref(),
        Some("2.0.0")
    );
    assert_eq!(
        sees(&h, &["testerish"], TYPES).as_deref(),
        Some("2.0.0"),
        "the package's peer: the workspace's"
    );
    assert_eq!(
        version("comp1/node_modules/@types/bitx-e2e-nodeish").as_deref(),
        Some("1.0.0"),
        "the component's own, from its env"
    );
    assert!(!h
        .path("comp2/node_modules/@types/bitx-e2e-nodeish")
        .exists());
}

/// `home/.npmrc`'s registry made one nothing answers at: offline.
fn go_offline(h: &Helper) {
    let p = h.root.join("home/.npmrc");
    let src = std::fs::read_to_string(&p).unwrap();
    let lines: Vec<String> = src
        .lines()
        .map(|l| {
            if l.starts_with("registry=") {
                "registry=http://127.0.0.1:9/".to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
}

/// bit.lock without the `resolved` entries of `ids` (and their recorded integrity): what an older bitx wrote, a root
/// pinned with nothing describing it.
fn drop_lock_entries(h: &Helper, ids: &[&str]) {
    let s = h.read("bit.lock");
    let (head, body) = s.split_at(s.find('{').unwrap());
    let mut v: Value = serde_json::from_str(body).unwrap();
    for id in ids {
        v["packages"]["resolved"]
            .as_object_mut()
            .unwrap()
            .remove(*id);
        if let Some(i) = v["packages"]["integrity"].as_object_mut() {
            i.remove(*id);
        }
    }
    h.write(
        "bit.lock",
        &format!("{head}{}\n", serde_json::to_string_pretty(&v).unwrap()),
    );
}

/// Offline, a version bit.lock pins without describing it whose copy an earlier install laid out is used as it is,
/// with the dependencies linked next to it - not dropped because the registry can't be asked. (A workspace's
/// libphonenumber-js@1.12.25 was removed from node_modules by an offline install that exited 0.)
#[test]
fn offline_a_locked_version_already_installed_is_kept() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("lib-a", "1.0.0", json!({})),
            pkg("lib-c", "1.0.0", json!({})),
            pkg(
                "lib-b",
                "1.0.0",
                json!({ "dependencies": { "lib-c": "1.0.0" } }),
            ),
        ],
    );
    h.bit("install lib-a@1.0.0 lib-b@1.0.0");
    drop_lock_entries(&h, &["lib-a@1.0.0", "lib-b@1.0.0"]);
    h.remove("node_modules/.bitx-install.json");
    go_offline(&h);
    let out = h.run("install");
    assert!(out.ok, "{}", out.out);
    let lib_a: Value = serde_json::from_str(&h.read("node_modules/lib-a/package.json"))
        .expect("lib-a stays installed");
    assert_eq!(lib_a["version"], "1.0.0");
    assert_eq!(sees(&h, &["lib-b"], "lib-c").as_deref(), Some("1.0.0"));
}

/// Offline, a package the registry is needed for (here a new one) fails the install as a failed download does: nothing
/// is pruned or relinked, bit.lock isn't written - not a warning and a layout without it.
#[test]
fn offline_a_package_that_cant_be_resolved_changes_nothing() {
    let h = Helper::new();
    registry(
        &h,
        &[
            pkg("lib-a", "1.0.0", json!({})),
            pkg("lib-b", "1.0.0", json!({})),
        ],
    );
    h.bit("install lib-a@1.0.0");
    // a root bit.lock pins with nothing describing it, not installed: the registry has to describe it
    h.bit("install lib-b@1.0.0");
    drop_lock_entries(&h, &["lib-b@1.0.0"]);
    std::fs::remove_dir_all(h.path("node_modules/.pnpm/lib-b@1.0.0")).unwrap();
    h.remove("node_modules/.bitx-install.json");
    go_offline(&h);
    let lock_before = h.read("bit.lock");
    let before = snapshot(&h.path("node_modules"));
    let out = h.run("install");
    assert!(!out.ok, "the install fails: {}", out.out);
    assert!(
        out.out.contains("install failed") && out.out.contains("lib-b"),
        "{}",
        out.out
    );
    assert_eq!(h.read("bit.lock"), lock_before, "bit.lock isn't written");
    assert_eq!(
        snapshot(&h.path("node_modules")),
        before,
        "node_modules is as it was"
    );
}

/// A registry package pinning a version of a package the workspace has as a component gets that version from the
/// registry when the component's version isn't it (pnpm links a workspace package only when it satisfies the range):
/// not a link to the workspace's component.
#[test]
fn a_dependencys_pinned_version_of_a_workspace_package_comes_from_the_registry() {
    let h = Helper::new();
    h.write("spinner/index.ts", "export const spinner = 6;\n");
    h.bit("add spinner");
    let name = component_package(&h, "spinner");
    let reg = h.npm_registry(&[]);
    reg.publish(
        &h,
        &pkg(&name, "1.0.213", json!({})).file("index.js", "exports.version = '1.0.213';\n"),
    );
    reg.publish(
        &h,
        &pkg(
            "playerish",
            "1.0.26",
            json!({ "dependencies": { name.as_str(): "1.0.213" } }),
        ),
    );
    reg.route_all(&h);
    // (the component's scope too: a scope's packages come from its own registry)
    reg.route_scope(&h, name.split('/').next().unwrap());
    h.keep(reg);
    h.bit("install playerish@1.0.26");
    assert_eq!(
        sees(&h, &["playerish"], &name).as_deref(),
        Some("1.0.213"),
        "the registry's version, not the workspace component"
    );
    // the workspace's own copy stays the component
    let own = h
        .path(&format!("node_modules/{name}"))
        .canonicalize()
        .unwrap();
    assert!(
        !own.to_string_lossy().contains(".pnpm"),
        "{}",
        own.display()
    );
    // and a lock recorded before (the dependency without its own record) heals on the next install
    let s = h.read("bit.lock");
    let (head, body) = s.split_at(s.find('{').unwrap());
    let mut v: Value = serde_json::from_str(body).unwrap();
    v["packages"]["resolved"]
        .as_object_mut()
        .unwrap()
        .remove(&format!("{name}@1.0.213"));
    if let Some(i) = v["packages"]["integrity"].as_object_mut() {
        i.remove(&format!("{name}@1.0.213"));
    }
    h.write(
        "bit.lock",
        &format!("{head}{}\n", serde_json::to_string_pretty(&v).unwrap()),
    );
    h.remove("node_modules/.bitx-install.json");
    h.bit("install");
    assert_eq!(sees(&h, &["playerish"], &name).as_deref(), Some("1.0.213"));
}

/// The package name of the workspace component `name` (`node_modules/@<scope>/<name>` after an install).
fn component_package(h: &Helper, name: &str) -> String {
    h.bit("install");
    let nm = h.path("node_modules");
    let scope = std::fs::read_dir(&nm)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .find(|s| s.starts_with('@') && nm.join(s).join(name).join("package.json").exists());
    format!("{}/{name}", scope.expect("the component's package"))
}

/// The real directory a package's phantom (undeclared) `require(dep)` lands on: Node's lookup from the package's real
/// dir, past its `.pnpm` node, through pnpm's hidden hoist (`node_modules/.pnpm/node_modules`) to the root.
fn phantom_sees(h: &Helper, pkg: &str, dep: &str) -> Option<String> {
    let mut at = h.path(&format!("node_modules/{pkg}")).canonicalize().ok()?;
    // Node's lookup: `<dir>/node_modules/<dep>` for the package's dir and each one above it
    loop {
        if at.file_name().is_some_and(|n| n != "node_modules") {
            if let Ok(s) =
                std::fs::read_to_string(at.join("node_modules").join(dep).join("package.json"))
            {
                return serde_json::from_str::<Value>(&s).ok()?["version"]
                    .as_str()
                    .map(String::from);
            }
        }
        at = at.parent()?.to_path_buf();
    }
}

/// pnpm's hidden hoist (hoistGraph) leaves out what the root links itself: a package's undeclared dependency
/// resolves to the root's version, not to another version some package declares - two copies of one types package
/// in a TypeScript program ("ReactNode is not assignable to ReactNode") otherwise.
#[test]
fn the_hidden_hoist_leaves_out_what_the_root_links() {
    let h = Helper::new();
    let types = "@types/bitx-e2e-hoisted";
    registry(
        &h,
        &[
            pkg(types, "1.0.0", json!({})),
            pkg(types, "2.0.0", json!({})),
            pkg("helperish", "1.0.0", json!({})),
            pkg(
                "lib-old",
                "1.0.0",
                json!({ "dependencies": { types: "1.0.0", "helperish": "1.0.0" } }),
            ),
            pkg("lib-phantom", "1.0.0", json!({})),
        ],
    );
    h.bit(&format!(
        "install {types}@2.0.0 lib-old@1.0.0 lib-phantom@1.0.0"
    ));
    assert!(!h
        .path(&format!("node_modules/.pnpm/node_modules/{types}"))
        .exists());
    assert_eq!(
        phantom_sees(&h, "lib-phantom", types).as_deref(),
        Some("2.0.0")
    );
    // what the root doesn't link is hoisted still, and a declared dependency keeps its own version
    assert!(h.path("node_modules/.pnpm/node_modules/helperish").exists());
    assert_eq!(sees(&h, &["lib-old"], types).as_deref(), Some("1.0.0"));
    // a previous install's hoisted link (what an older bitx made) is removed
    let old = package_dir(&h, &["lib-old", types]).unwrap();
    std::fs::create_dir_all(h.path("node_modules/.pnpm/node_modules/@types")).unwrap();
    symlink(
        &old,
        h.path(&format!("node_modules/.pnpm/node_modules/{types}")),
    )
    .unwrap();
    assert_eq!(
        phantom_sees(&h, "lib-phantom", types).as_deref(),
        Some("1.0.0")
    );
    // (an install by that bitx: its layout isn't this one's, so node_modules is laid out again)
    std::fs::remove_file(h.path("node_modules/.bitx-install.json")).unwrap();
    h.bit("install");
    assert_eq!(
        phantom_sees(&h, "lib-phantom", types).as_deref(),
        Some("2.0.0")
    );
}

/// reactish 17 and 19; swipeish peer-depends on it with a range only 17 satisfies (react-swipeable's `^16.8.3 || ^17`),
/// themeish too, through its brandish; legacy-lib depends on reactish 17 itself.
fn out_of_range_peer_ws() -> Helper {
    let h = Helper::new();
    let peer = |deps: Value| json!({ "dependencies": deps, "peerDependencies": { "reactish": "^16.8.3 || ^17" } });
    registry(
        &h,
        &[
            pkg("reactish", "17.0.0", json!({})),
            pkg("reactish", "19.0.0", json!({})),
            pkg(
                "react-domish",
                "19.0.0",
                json!({ "peerDependencies": { "reactish": "^19.0.0" } }),
            ),
            pkg("swipeish", "6.0.0", peer(json!({}))),
            pkg("brandish", "1.0.0", peer(json!({}))),
            pkg("themeish", "1.0.0", peer(json!({ "brandish": "1.0.0" }))),
            pkg(
                "legacy-lib",
                "1.0.0",
                json!({ "dependencies": { "reactish": "17.0.0", "swipeish": "6.0.0" } }),
            ),
        ],
    );
    h.bit("install reactish@19.0.0 react-domish@19.0.0 swipeish@6.0.0 themeish@1.0.0 legacy-lib@1.0.0");
    h
}

/// A peer resolves from the dependent's context even when the version there is outside its declared range (pnpm only
/// warns): the root's packages get the root's reactish - one copy with react-domish's - and so do their dependencies,
/// while a package that depends on another version itself provides that one to what's under it. Two Reacts in one test
/// otherwise ("Cannot read properties of null (reading 'useRef')").
#[test]
fn an_out_of_range_peer_comes_from_the_dependents_context() {
    let h = out_of_range_peer_ws();
    assert_eq!(
        sees(&h, &["swipeish"], "reactish").as_deref(),
        Some("19.0.0")
    );
    assert_eq!(
        sees(&h, &["themeish"], "reactish").as_deref(),
        Some("19.0.0")
    );
    assert_eq!(
        sees(&h, &["themeish", "brandish"], "reactish").as_deref(),
        Some("19.0.0")
    );
    assert_eq!(
        sees(&h, &["react-domish"], "reactish").as_deref(),
        Some("19.0.0")
    );
    // legacy-lib's own reactish is what its swipeish gets
    assert_eq!(
        sees(&h, &["legacy-lib", "swipeish"], "reactish").as_deref(),
        Some("17.0.0")
    );
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

/// What an older bitx linked - the root's swipeish with reactish 17 next to it - heals on the next install.
#[test]
fn an_out_of_range_peer_variant_heals() {
    let h = out_of_range_peer_ws();
    let swipe = package_dir(&h, &["swipeish"]).unwrap();
    let link = node_modules_of(&swipe, "swipeish").join("reactish");
    let old = package_dir(&h, &["legacy-lib", "swipeish", "reactish"]).unwrap();
    unlink(&link);
    symlink(&old, &link).unwrap();
    assert_eq!(
        sees(&h, &["swipeish"], "reactish").as_deref(),
        Some("17.0.0")
    );
    h.remove("node_modules/.bitx-install.json");

    h.bit("install");
    assert_eq!(
        sees(&h, &["swipeish"], "reactish").as_deref(),
        Some("19.0.0")
    );
    assert_eq!(
        sees(&h, &["legacy-lib", "swipeish"], "reactish").as_deref(),
        Some("17.0.0")
    );
}

/// The workspace's version of a package an env gives its components (a dev tool: vitest 3.2.4) is what most components
/// have, as legacy's root takes the version most components use - though another env, used by one component, forces an
/// older one as its peer and old packages peer on the older one. (The case this guards came from imported components
/// whose stored graphs voted for vitest 2: the env-given versions weren't counted, and the env of most components
/// loaded vitest 2, whose config loader can't load the ESM-only plugins its config imports.)
#[test]
fn the_root_has_the_version_most_components_envs_give_them() {
    let h = Helper::new();
    // (old packages peering on toolish 1: their references outnumber the components)
    let plugins: Vec<String> = (1..=6).map(|i| format!("plugin-{i}")).collect();
    let mut packages = vec![
        pkg("toolish", "1.0.0", json!({})),
        pkg("toolish", "2.0.0", json!({})),
    ];
    packages.extend(plugins.iter().map(|p| {
        pkg(
            p,
            "1.0.0",
            json!({ "peerDependencies": { "toolish": "^1.0.0" } }),
        )
    }));
    registry(&h, &packages);
    let env = |name: &str, policy: Value| {
        h.write(
            &format!("{name}/{name}.bit-env.ts"),
            "export class ToolEnv {}\nexport default new ToolEnv();\n",
        );
        h.write(
            &format!("{name}/index.ts"),
            &format!("export {{ ToolEnv }} from './{name}.bit-env';\n"),
        );
        h.write(
            &format!("{name}/env.jsonc"),
            &json!({ "policy": policy }).to_string(),
        );
        h.bit(&format!("add {name}"));
    };
    env(
        "new-env",
        json!({ "dev": [{ "name": "toolish", "version": "2.0.0", "force": true }] }),
    );
    env(
        "old-env",
        json!({ "peers": [{ "name": "toolish", "version": "^1.0.0", "supportedRange": "^1.0.0" }] }),
    );
    for (c, e) in [
        ("comp1", "new-env"),
        ("comp2", "new-env"),
        ("comp3", "new-env"),
        ("legacy", "old-env"),
    ] {
        h.write(&format!("{c}/index.ts"), "export const a = 1;\n");
        h.bit(&format!("add {c}"));
        h.bit(&format!("envs set {c} {e}"));
    }
    h.bit(&format!(
        "deps set legacy {}",
        plugins
            .iter()
            .map(|p| format!("{p}@1.0.0"))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    h.bit("install");
    let version = |p: &str| {
        std::fs::read_to_string(h.path(&format!("{p}/package.json")))
            .ok()
            .and_then(|s| {
                serde_json::from_str::<Value>(&s).ok()?["version"]
                    .as_str()
                    .map(String::from)
            })
    };
    assert_eq!(
        version("node_modules/toolish").as_deref(),
        Some("2.0.0"),
        "the version most components have"
    );
}

/// A fresh checkout's first install (a CI runner: no node_modules) installs the components' env and only then reads
/// the env's peers - a second planning. The committed bit.lock, which already records them, comes out as it was: not
/// reported "updated" (in CI, a lockfile to commit), and none of the first pass's packages reported "removed".
#[test]
fn a_fresh_checkouts_first_install_leaves_the_committed_lock_alone() {
    let h = Helper::new();
    let env_jsonc = json!({ "policy": { "peers": [{ "name": "peerish", "version": "1.0.0", "supportedRange": "^1.0.0" }] } }).to_string();
    registry(
        &h,
        &[
            pkg("peerish", "1.0.0", json!({})),
            pkg("peerish", "2.0.0", json!({})),
            Package::new("@myorg/envs.peer-env", "1.0.0").file("env.jsonc", &env_jsonc),
        ],
    );
    h.write("comp1/index.ts", "export const a = 1;\n");
    h.bit("add comp1");
    h.bit("envs set comp1 myorg.envs/peer-env@1.0.0");
    h.bit("install");
    let lock = h.read("bit.lock");
    assert!(
        lock.contains("\"peerish\": \"peerish@1.0.0\""),
        "the env's peer at the root: {lock}"
    );
    // the checkout CI gets: the committed files, no node_modules
    std::fs::remove_dir_all(h.path("node_modules")).unwrap();
    let out = h.bit("install");
    assert_eq!(h.read("bit.lock"), lock, "{out}");
    assert!(!out.contains("updated"), "bit.lock didn't change: {out}");
    assert!(
        !out.contains("removed"),
        "a fresh install removes nothing: {out}"
    );
    assert!(
        h.path("node_modules/peerish/package.json").exists(),
        "{out}"
    );
}
