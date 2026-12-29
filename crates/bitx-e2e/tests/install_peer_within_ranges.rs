//! The workspace's one version of an env peer satisfies what its requesters ask for: the highest version every
//! range allows - never the registry's latest when that's outside them. An env asking for `^13.5.0` (in env.jsonc's
//! `{ name, version, supportedRange }` form, or a plain range), its components declaring `^13.5.0`, and a registry
//! serving 13.5.0 and 14.6.15: the workspace gets 13.5.0 on a first install, after bit.lock is deleted, and on an
//! install that resolves again (`--accept-registry-integrity`). Only when no version satisfies every range is one
//! picked and reported as a peer conflict.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;

const PEER: &str = "@ci/user-event";

/// The local registry: the peer at 13.5.0 and 14.6.15 (the latest). (returned: it serves while it lives)
fn registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    for v in ["13.5.0", "14.6.15"] {
        reg.publish(h, &Package::new(PEER, v));
    }
    reg
}

/// ci.envs/test-env@1.0.0 (`@ci/envs.test-env`), whose env.jsonc gives its components the peer as `peer` (an entry of
/// env.jsonc's `policy.peers`).
fn publish_env(h: &Helper, reg: &NpmRegistry, peer: Value) {
    publish_env_at(h, reg, "1.0.0", peer);
}

fn publish_env_at(h: &Helper, reg: &NpmRegistry, version: &str, peer: Value) {
    let env_jsonc = json!({ "policy": { "peers": [peer] } });
    let env = Package::new("@ci/envs.test-env", version)
        .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": "test-env", "version": version } }))
        .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
        .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap());
    reg.publish(h, &env);
}

/// The version of the package node_modules resolves at `rel`.
fn version_at(h: &Helper, rel: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("{rel}/package.json"))).unwrap_or_else(|e| panic!("{rel}: {e}"));
    pj["version"].as_str().unwrap().to_string()
}

/// The version comp1's code gets: its own node_modules', else the root's.
fn seen_by_comp1(h: &Helper) -> String {
    let own = format!("comp1/node_modules/{PEER}");
    let root = format!("node_modules/{PEER}");
    version_at(h, if h.path(&own).exists() { &own } else { &root })
}

/// The env peer forms: env.jsonc's with a range for both its version and supportedRange, a plain range (a version, no
/// supportedRange), an exact version supporting a range.
fn peer_forms() -> Vec<Value> {
    vec![
        json!({ "name": PEER, "version": "^13.5.0", "supportedRange": "^13.5.0" }),
        json!({ "name": PEER, "version": "^13.5.0" }),
        json!({ "name": PEER, "version": "13.5.0", "supportedRange": "^13.5.0" }),
    ]
}

/// comp1 and comp2 on the env (whose peer is `peer`), comp1's spec importing the peer and declaring `^13.5.0`.
fn ws(peer: Value) -> Helper {
    let h = Helper::new();
    let reg = registry(&h);
    publish_env(&h, &reg, peer);
    h.keep(reg);
    h.bit("install @ci/envs.test-env@1.0.0");
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.write(&format!("{c}/index.spec.js"), &format!("require('{PEER}');\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/test-env@1.0.0"));
    }
    h.bit(&format!("deps set comp1 {PEER}@^13.5.0"));
    h
}

/// A first install, one with bit.lock deleted, and one resolving again with `--accept-registry-integrity`: 13.5.0, the
/// highest version ^13.5.0 allows - not 14.6.15, the latest - with no peer conflict.
#[test]
fn the_workspace_version_of_an_env_peer_is_within_what_its_requesters_ask_for() {
    for peer in peer_forms() {
        let h = ws(peer.clone());
        let out = h.bit("install --verbose");
        assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "13.5.0", "{peer}:\n{out}");
        assert_eq!(seen_by_comp1(&h), "13.5.0", "{peer}:\n{out}");
        assert!(!out.contains("peer conflict"), "{peer}:\n{out}");
        assert!(!h.read("bit.lock").contains(&format!("{PEER}@14.6.15")), "{peer}");
        h.bit("snap --skip-build -m first");
        for (step, line) in [("again", "install"), ("re-resolved", "install --accept-registry-integrity")] {
            let out = h.bit(line);
            assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "13.5.0", "{peer} ({step}):\n{out}");
            assert!(!out.contains("peer conflict"), "{peer} ({step}):\n{out}");
        }
        h.remove("bit.lock");
        h.remove("node_modules");
        let out = h.bit("install --accept-registry-integrity");
        assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "13.5.0", "{peer} (no bit.lock):\n{out}");
        assert_eq!(seen_by_comp1(&h), "13.5.0", "{peer} (no bit.lock):\n{out}");
        assert!(!out.contains("peer conflict"), "{peer} (no bit.lock):\n{out}");
        let why = h.bit(&format!("why {PEER}"));
        assert!(why.contains(&format!("{PEER} 13.5.0")) && !why.contains("is outside what these ask for"), "{peer}:\n{why}");
    }
}

/// Snapped components whose stored graphs recorded 14.6.15 (their env then peered `^14.0.0`), moved to an env version
/// peering `^13.5.0`: the graphs' 14.6.15 is outside every range asked for now, so the range is resolved again - 13.5.0,
/// with no peer conflict - on a plain install, one resolving again, and one without bit.lock. With every env peer form,
/// whether or not a component declares the range itself (`own`). (Before: the graphs' 14.6.15 stayed the only root
/// version, so the workspace got it, reported as a conflict with the env's ^13.5.0.)
#[test]
fn a_recorded_version_outside_the_env_peers_range_is_resolved_again() {
    for peer in peer_forms() {
        for own in [false, true] {
            recorded_version_outside_the_env_peers_range(peer.clone(), own);
        }
    }
}

fn recorded_version_outside_the_env_peers_range(peer: Value, own: bool) {
    let h = Helper::new();
    let reg = registry(&h);
    publish_env_at(&h, &reg, "1.0.0", json!({ "name": PEER, "version": "^14.0.0", "supportedRange": "^14.0.0" }));
    publish_env_at(&h, &reg, "2.0.0", peer.clone());
    h.keep(reg);
    h.bit("install @ci/envs.test-env@1.0.0");
    for c in ["comp1", "comp2"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.write(&format!("{c}/index.spec.js"), &format!("require('{PEER}');\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/test-env@1.0.0"));
    }
    h.bit("install");
    assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "14.6.15");
    h.bit("snap --skip-build -m first");
    h.bit("install @ci/envs.test-env@2.0.0");
    for c in ["comp1", "comp2"] {
        h.bit(&format!("env set {c} ci.envs/test-env@2.0.0"));
    }
    if own {
        h.bit(&format!("deps set comp1 {PEER}@^13.5.0"));
    }
    for (step, line) in [("install", "install --verbose"), ("re-resolved", "install --accept-registry-integrity"), ("no bit.lock", "install --accept-registry-integrity")] {
        if step == "no bit.lock" {
            h.remove("bit.lock");
            h.remove("node_modules");
        }
        let out = h.bit(line);
        assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "13.5.0", "{peer} own {own} ({step}):\n{out}");
        assert_eq!(seen_by_comp1(&h), "13.5.0", "{peer} own {own} ({step}):\n{out}");
        // (an env peer without a supportedRange gives its components no peer range - legacy's too - so they keep the
        // ^14.0.0 their snap recorded from env 1.0.0: a real conflict, reported)
        if peer.get("supportedRange").is_some() {
            assert!(!out.contains("peer conflict"), "{peer} own {own} ({step}):\n{out}");
        }
    }
    if peer.get("supportedRange").is_some() {
        let why = h.bit(&format!("why {PEER}"));
        assert!(!why.contains("is outside what these ask for"), "{peer} own {own}:\n{why}");
    }
}

const MY_ENV: &str = "export class MyEnv {\n  name = 'my-env';\n}\n\nexport default new MyEnv();\n";

/// The env is a workspace component (its env.jsonc in the workspace) that uses the peer itself, as comp1's spec does:
/// 13.5.0 for the workspace on a first install, after a snap, on an install resolving again and one without bit.lock.
#[test]
fn a_workspace_envs_peer_is_within_what_its_requesters_ask_for() {
    for peer in peer_forms() {
        let h = Helper::new();
        let reg = registry(&h);
        h.keep(reg);
        h.write("my-env/my-env.bit-env.ts", MY_ENV);
        h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
        h.write("my-env/my-env.spec.ts", &format!("import '{PEER}';\n"));
        h.write("my-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "peers": [peer.clone()] } })).unwrap());
        h.bit("add my-env");
        h.bit("env set my-env teambit.envs/env");
        h.write("comp1/index.js", "module.exports = 1;\n");
        h.write("comp1/index.spec.js", &format!("require('{PEER}');\n"));
        h.bit("add comp1");
        h.bit("env set comp1 my-scope/my-env");
        for (step, line) in [("first", "install --verbose"), ("snapped", "install"), ("re-resolved", "install --accept-registry-integrity"), ("no bit.lock", "install --accept-registry-integrity")] {
            match step {
                "snapped" => {
                    h.bit("snap --skip-build -m first");
                }
                "no bit.lock" => {
                    h.remove("bit.lock");
                    h.remove("node_modules");
                }
                _ => {}
            }
            let out = h.bit(line);
            assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "13.5.0", "{peer} ({step}):\n{out}");
            assert_eq!(seen_by_comp1(&h), "13.5.0", "{peer} ({step}):\n{out}");
            assert!(!out.contains("peer conflict"), "{peer} ({step}):\n{out}");
        }
        let why = h.bit(&format!("why {PEER}"));
        assert!(!why.contains("is outside what these ask for"), "{peer}:\n{why}");
    }
}

// ---------------------------------------------------------------- rootComponents: env peers come from the env's root

const DR: &str = "teambit.dependencies/dependency-resolver";

/// workspace.jsonc's dependency-resolver, edited (the file without its comments: `//` lines and `/* */` blocks).
fn edit_dr(h: &Helper, f: impl FnOnce(&mut Value)) {
    let src = h.read("workspace.jsonc");
    let mut plain = String::new();
    let mut rest = src.as_str();
    while let Some(i) = rest.find("/*") {
        plain.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    plain.push_str(rest);
    let plain: String = plain.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let mut v: Value = serde_json::from_str(&plain).unwrap();
    f(&mut v[DR]);
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

/// The version of `pkg` a component's code gets: its folder's node_modules, else the root's.
fn seen_by(h: &Helper, comp: &str, pkg: &str) -> String {
    let own = format!("{comp}/node_modules/{pkg}");
    let root = format!("node_modules/{pkg}");
    version_at(h, if h.path(&own).exists() { &own } else { &root })
}

/// The steps every case checks: a first install, after a snap, one resolving again, and one without bit.lock.
fn install_steps(h: &Helper, check: impl Fn(&str, &str)) {
    for (step, line) in [("first", "install --verbose"), ("snapped", "install"), ("re-resolved", "install --accept-registry-integrity"), ("no bit.lock", "install --accept-registry-integrity")] {
        match step {
            "snapped" => {
                h.bit("snap --skip-build -m first");
            }
            "no bit.lock" => {
                h.remove("bit.lock");
                h.remove("node_modules");
            }
            _ => {}
        }
        let out = h.bit(line);
        check(step, &out);
    }
}

/// A rootComponents workspace whose policy pins the peer at `^14.6.1` while an env peers `^13.5.0` (legacy installs each
/// env's root with its own peers - install.main.runtime `_getEnvManifests` - and the workspace policy at the workspace
/// root only): comp1, on the env, gets 13.5.0 in its own node_modules; comp2, on a core env, the policy's 14.6.15 at
/// the root - and no peer conflict is reported (each gets what it asks for). Before: 14.6.15 for both, comp1's spec
/// written for 13 failing, reported as a conflict.
#[test]
fn an_env_peer_beside_a_conflicting_policy_range_comes_from_the_envs_root() {
    for peer in [json!({ "name": PEER, "version": "^13.5.0", "supportedRange": "^13.5.0" }), json!({ "name": PEER, "version": "13.5.0", "supportedRange": "^13.5.0" })] {
        let h = Helper::new();
        let reg = registry(&h);
        publish_env(&h, &reg, peer.clone());
        h.keep(reg);
        edit_dr(&h, |dr| {
            dr["rootComponents"] = json!(true);
            dr["policy"]["dependencies"][PEER] = json!("^14.6.1");
        });
        h.bit("install @ci/envs.test-env@1.0.0");
        for c in ["comp1", "comp2"] {
            h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
            h.write(&format!("{c}/index.spec.js"), &format!("require('{PEER}');\n"));
            h.bit(&format!("add {c}"));
        }
        h.bit("env set comp1 ci.envs/test-env@1.0.0");
        h.bit("env set comp2 teambit.harmony/node");
        install_steps(&h, |step, out| {
            assert_eq!(version_at(&h, &format!("node_modules/{PEER}")), "14.6.15", "{peer} ({step}): the policy's at the root:\n{out}");
            assert_eq!(seen_by(&h, "comp1", PEER), "13.5.0", "{peer} ({step}): comp1, on the env:\n{out}");
            assert_eq!(seen_by(&h, "comp2", PEER), "14.6.15", "{peer} ({step}): comp2, on a core env:\n{out}");
            assert!(!out.contains("peer conflict"), "{peer} ({step}):\n{out}");
        });
    }
}

const LIB: &str = "@ci/ui-lib";
const DOM: &str = "@ci/ui-dom";
const TESTING: &str = "@ci/ui-testing";

/// What `pkg` resolves to at runtime from `comp`'s directory (Node's resolution, through every link).
fn runtime(h: &Helper, comp: &str, pkg: &str) -> String {
    let out = std::process::Command::new("node").current_dir(h.path(comp)).args(["-p", &format!("JSON.stringify(require('{pkg}'))")]).output().unwrap();
    assert!(out.status.success(), "{comp}: require('{pkg}'): {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Envs disagreeing on a react-like stack in a rootComponents workspace - a library and its dom renderer (react,
/// react-dom), env A at ~19.2.0 supporting ^18.3 || ^19.2, env B at ^18.0.0 supporting ^17 || ^18, as a stock env does -
/// and a testing library both envs give their components (`dev`), peering on the library and the renderer (as
/// `@testing-library/react` peers on react and react-dom). The components import the library, and the testing
/// library in their specs - never the renderer. Each env's components get their env's whole peer set, as legacy's env
/// roots give it: A's 19.2.8 for both, B's 18.3.1 for both, also as the testing library sees them at runtime (one
/// stack: react 18 with react-dom 19 is "Cannot read properties of undefined"). Each env's root links its peers.
#[test]
fn envs_disagreeing_on_a_peer_give_each_its_components_its_version() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    for v in ["18.3.1", "19.2.8"] {
        reg.publish(&h, &Package::new(LIB, v));
        reg.publish(&h, &Package::new(DOM, v).manifest(json!({ "peerDependencies": { LIB: v } })));
    }
    let testing_js = format!("module.exports = {{ lib: require('{LIB}/package.json').version, dom: require('{DOM}/package.json').version }};\n");
    reg.publish(&h, &Package::new(TESTING, "1.0.0").manifest(json!({ "peerDependencies": { LIB: ">=17", DOM: ">=17" } })).file("index.js", &testing_js));
    let env = |name: &str, version: &str, supported: &str| {
        let peer = |n: &str| json!({ "name": n, "version": version, "supportedRange": supported });
        let env_jsonc = json!({ "policy": { "peers": [peer(LIB), peer(DOM)], "dev": [{ "name": TESTING, "version": "^1.0.0" }] } });
        Package::new(&format!("@ci/envs.{name}"), "1.0.0")
            .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": name, "version": "1.0.0" } }))
            .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
            .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap())
    };
    reg.publish(&h, &env("env-a", "~19.2.0", "^18.3.0 || ^19.2.0"));
    reg.publish(&h, &env("env-b", "^18.0.0", "^17.0.0 || ^18.0.0"));
    h.keep(reg);
    edit_dr(&h, |dr| dr["rootComponents"] = json!(true));
    h.bit("install @ci/envs.env-a@1.0.0 @ci/envs.env-b@1.0.0");
    for (c, env) in [("comp1", "env-a"), ("comp2", "env-a"), ("comp3", "env-b")] {
        h.write(&format!("{c}/index.js"), &format!("module.exports = require('{LIB}');\n"));
        h.write(&format!("{c}/index.spec.js"), &format!("require('{TESTING}');\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/{env}@1.0.0"));
    }
    install_steps(&h, |step, out| {
        for (c, want) in [("comp1", "19.2.8"), ("comp2", "19.2.8"), ("comp3", "18.3.1")] {
            assert_eq!(seen_by(&h, c, LIB), want, "({step}) {c}:\n{out}");
            assert_eq!(runtime(&h, c, TESTING), format!("{{\"lib\":\"{want}\",\"dom\":\"{want}\"}}"), "({step}) {c}: the testing library's stack:\n{out}");
        }
        for (root, want) in [("ci.envs_env-a@1.0.0", "19.2.8"), ("ci.envs_env-b@1.0.0", "18.3.1")] {
            for pkg in [LIB, DOM] {
                assert_eq!(version_at(&h, &format!("node_modules/.bit_roots/{root}/node_modules/{pkg}")), want, "({step}) {root}'s {pkg}:\n{out}");
            }
        }
        assert!(!out.contains("peer conflict"), "({step}):\n{out}");
    });
}

const TSC: &str = "@ci/tsc";
const TSC_UTILS: &str = "@ci/tsc-utils";
const CORE: &str = "@ci/core";
const CORE_PLUGIN: &str = "@ci/core-plugin";
const TRANSFORM: &str = "@ci/transform";
const LOADER: &str = "@ci/loader";

/// A node's `.pnpm` directory as bitx names it (bit-core's `install::node_dir`): pnpm's `depPathToFilename` at Bit's
/// virtual store limit, 120 characters, 60 on Windows - peers `_`-joined (`a@1(b@2)` → `a@1_b@2`), path characters `+`,
/// and a longer name, or one with capitals, cut and suffixed with a hash of the whole (`a@1_b@_<32 hex>`).
fn node_dir_at(id: &str, max: usize) -> String {
    use sha2::Digest;
    let unescaped = match id.strip_prefix("file:") {
        Some(rest) => format!("file+{rest}"),
        None => id.strip_prefix('/').unwrap_or(id).to_string(),
    };
    let mut f: String = unescaped.chars().map(|c| if "\\/:*?\"<>|#".contains(c) { '+' } else { c }).collect();
    if f.contains('(') {
        if f.ends_with(')') {
            f.pop();
        }
        f = f.replace(")(", "_").replace(['(', ')'], "_");
    }
    if f.chars().count() > max || (f != f.to_lowercase() && !f.starts_with("file+")) {
        let hash: String = sha2::Sha256::digest(f.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let head: String = f.chars().take(max - 33).collect();
        return format!("{head}_{}", &hash[..32]);
    }
    f
}

fn node_dir(id: &str) -> String {
    node_dir_at(id, if cfg!(windows) { 60 } else { 120 })
}

/// The `.pnpm` slots of the case's own packages (`@ci/…`, not its envs), each with the node id the install laid it out
/// for (`@ci/a@1.0.0(@ci/b@2.0.0)`, from the installed graph), or none. By id, not parsed from the slot's name: a long
/// name is cut and hashed (Windows cuts at 60 characters), and what's left of it may not name a peer's version.
fn case_slots(h: &Helper) -> Vec<(String, Option<String>)> {
    let by_dir = slot_ids(h);
    let mut slots: Vec<(String, Option<String>)> = std::fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|slot| slot.starts_with("@ci+") && !slot.starts_with("@ci+envs."))
        .map(|slot| {
            let id = by_dir.get(&slot).cloned();
            (slot, id)
        })
        .collect();
    slots.sort();
    slots
}

/// Every installed node's `.pnpm` slot → its node id (from the installed graph).
fn slot_ids(h: &Helper) -> std::collections::HashMap<String, String> {
    let graph: Value = serde_json::from_str(&h.read("node_modules/.bitx-graph.json")).unwrap();
    graph["nodes"].as_object().into_iter().flatten().map(|(id, _)| (node_dir(id), id.clone())).collect()
}

/// `name@version(groups)` → its name and version (`@ci/a@1.0.0(@ci/b@2.0.0)` → `@ci/a`, `1.0.0`).
fn name_version(id: &str) -> (&str, &str) {
    let base = &id[..id.find('(').unwrap_or(id.len())];
    let at = base.rfind('@').filter(|i| *i > 0).unwrap_or(base.len());
    (&base[..at], base.get(at + 1..).unwrap_or_default())
}

/// A node id's top-level peer groups (`a@1(b@2(c@3))(d@4)` → `b@2(c@3)`, `d@4`).
fn peer_groups(id: &str) -> Vec<&str> {
    let (mut groups, mut depth, mut start) = (Vec::new(), 0, 0);
    for (i, c) in id.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    groups.push(&id[start..i]);
                }
            }
            _ => {}
        }
    }
    groups
}

/// Every `.pnpm` slot of the case's whose node pins a peer (`@ci/a@1.0.0(@ci/b@2.0.0(@ci/c@3.0.0))`): the slot its link
/// to that peer resolves to, where that slot's node is another version than the pinned one, or doesn't have the peers
/// the pin nests at the versions it names (`@ci/b@2.0.0(@ci/c@3.0.0)` linking the `@ci/b@2.0.0` slot laid out without
/// `@ci/c`; it may have more peers of its own); and a slot no installed node names.
fn mislinked_slots(h: &Helper) -> Vec<String> {
    let store = h.path("node_modules/.pnpm");
    let real_store = std::fs::canonicalize(&store).unwrap();
    let ids = slot_ids(h);
    let mut bad = Vec::new();
    for (slot, id) in case_slots(h) {
        let Some(id) = id else {
            bad.push(format!("{slot}: no installed node is laid out here"));
            continue;
        };
        for group in peer_groups(&id) {
            let (name, version) = name_version(group);
            if !name.starts_with("@ci/") || name.starts_with("@ci/envs.") {
                continue;
            }
            let link = store.join(&slot).join("node_modules").join(name);
            if !link.is_symlink() {
                continue;
            }
            let target = std::fs::canonicalize(&link).unwrap();
            let linked_slot = target.strip_prefix(&real_store).ok().and_then(|p| p.components().next()).map(|c| c.as_os_str().to_string_lossy().to_string());
            let Some(linked) = linked_slot.as_ref().and_then(|s| ids.get(s)) else {
                bad.push(format!("{slot} ({id}): pins {group}, links {} (no installed node's slot)", target.display()));
                continue;
            };
            if name_version(linked).1 != version {
                bad.push(format!("{slot} ({id}): pins {name}@{version}, links {linked}"));
                continue;
            }
            let has: Vec<(&str, &str)> = peer_groups(linked).into_iter().map(name_version).collect();
            let off: Vec<&str> = peer_groups(group).into_iter().filter(|g| !has.contains(&name_version(g))).collect();
            if !off.is_empty() {
                bad.push(format!("{slot} ({id}): pins {group}, links {linked} (its {} differ)", off.join(", ")));
            }
        }
    }
    bad.sort();
    bad
}

/// Slot names as bitx cuts them past the limit: Windows' 60 characters (as a Windows CI run laid them out), so the
/// checks above read the ids behind them on every OS.
#[test]
fn a_long_node_id_names_its_slot_as_bitx_cuts_it() {
    for (id, dir) in [
        ("@ci/minifier@1.0.0(@ci/css@1.0.0)(@ci/node-types@1.0.0)(@ci/postcss@2.1.0)", "@ci+minifier@1.0.0_@ci+css@_c57abc39921280e42e3ce63821c9e5aa"),
        ("@ci/minifier@1.0.0(@ci/css@1.1.0)(@ci/node-types@2.0.0)(@ci/postcss@2.1.0)", "@ci+minifier@1.0.0_@ci+css@_6c107095c8ac5e60783ed5dcffae713c"),
    ] {
        assert_eq!(node_dir_at(id, 60), dir);
        assert_eq!(node_dir_at(id, 120), id.replace('/', "+").replace(")(", "_").replace('(', "_").trim_end_matches(')'));
    }
    assert_eq!(node_dir_at("a@1.0.0(b@2.0.0(c@3.0.0))(d@4.0.0)", 120), "a@1.0.0_b@2.0.0_c@3.0.0__d@4.0.0");
    assert_eq!(node_dir_at("JSONStream@1.3.5", 120), "JSONStream@1.3.5_fb8f73c374dcf7070ffed90b688edabd");
    assert_eq!(peer_groups("a@1(b@2(c@3))(d@4)"), vec!["b@2(c@3)", "d@4"]);
    assert_eq!(name_version("@ci/a@1.0.0(@ci/b@2.0.0(@ci/c@3.0.0))"), ("@ci/a", "1.0.0"));
}

/// A rootComponents workspace whose policy pins a compiler at 5.0.0 and a core at 7.28.0, a component on another env
/// declaring a loader at 13.0.0, and an env peering the newer compiler 6.0.0, the older core ~7.26.0 and the loader at
/// ^16.0.0 - typescript, @babel/core and sass-loader in an env beside Bit's own policy and components. Its components use a
/// utility peering on the compiler (ts-api-utils) and a transform depending on the core itself, with a plugin peering on
/// it (@jest/transform). Installed over the tree each install leaves: a slot whose name pins a peer version links exactly
/// that version (the utility's `_@ci+tsc@5.0.0` slot never links the env's 6.0.0; the transform's own core is what its
/// plugin gets - no slot named after the env's core linking 7.28.0), and the workspace root keeps the policy's versions
/// and the components' loader, not an env root's. The env's components still get its versions.
#[test]
fn an_env_roots_newer_peer_leaves_pinned_slots_and_the_policys_root_versions_alone() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    for (name, versions) in [(TSC, ["5.0.0", "6.0.0"]), (CORE, ["7.26.0", "7.28.0"]), (LOADER, ["13.0.0", "16.0.0"])] {
        for v in versions {
            reg.publish(&h, &Package::new(name, v));
        }
    }
    let utils_js = format!("module.exports = require('{TSC}/package.json').version;\n");
    reg.publish(&h, &Package::new(TSC_UTILS, "1.0.0").manifest(json!({ "peerDependencies": { TSC: ">=4.0.0" } })).file("index.js", &utils_js));
    reg.publish(&h, &Package::new(CORE_PLUGIN, "1.0.0").manifest(json!({ "peerDependencies": { CORE: "^7.0.0" } })));
    let transform_js = format!("module.exports = require('{CORE}/package.json').version;\n");
    reg.publish(&h, &Package::new(TRANSFORM, "1.0.0").manifest(json!({ "dependencies": { CORE: "^7.28.0", CORE_PLUGIN: "^1.0.0" } })).file("index.js", &transform_js));
    let env = |name: &str, peers: Value, dev: Value| {
        let env_jsonc = json!({ "policy": { "peers": peers, "dev": dev } });
        Package::new(&format!("@ci/envs.{name}"), "1.0.0")
            .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": name, "version": "1.0.0" } }))
            .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
            .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap())
    };
    let peer = |n: &str, v: &str, s: &str| json!({ "name": n, "version": v, "supportedRange": s });
    reg.publish(
        &h,
        &env(
            "env-new",
            json!([peer(TSC, "6.0.0", "^6.0.0"), peer(CORE, "~7.26.0", "^7.26.0"), peer(LOADER, "^16.0.0", "^16.0.0")]),
            json!([{ "name": TSC_UTILS, "version": "^1.0.0" }, { "name": TRANSFORM, "version": "^1.0.0" }]),
        ),
    );
    reg.publish(&h, &env("env-old", json!([]), json!([])));
    h.keep(reg);
    edit_dr(&h, |dr| {
        dr["rootComponents"] = json!(true);
        for (name, v) in [(TSC, "5.0.0"), (CORE, "7.28.0"), (TSC_UTILS, "^1.0.0"), (TRANSFORM, "^1.0.0")] {
            dr["policy"]["dependencies"][name] = json!(v);
        }
    });
    h.bit("install @ci/envs.env-new@1.0.0 @ci/envs.env-old@1.0.0");
    for (c, env) in [("comp1", "env-new"), ("comp2", "env-old")] {
        h.write(&format!("{c}/index.js"), &format!("module.exports = require('{LOADER}');\n"));
        h.write(&format!("{c}/index.spec.js"), &format!("require('{TSC_UTILS}');\nrequire('{TRANSFORM}');\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/{env}@1.0.0"));
    }
    h.bit(&format!("deps set comp2 {LOADER}@13.0.0"));
    let steps = [
        ("first", "install --verbose"),
        ("again", "install"),
        ("snapped", "install"),
        ("re-resolved", "install --accept-registry-integrity"),
        ("over the tree, no bit.lock", "install --accept-registry-integrity"),
        ("no bit.lock", "install --accept-registry-integrity"),
    ];
    for (step, line) in steps {
        match step {
            "snapped" => {
                h.bit("snap --skip-build -m first");
            }
            "over the tree, no bit.lock" => h.remove("bit.lock"),
            "no bit.lock" => {
                h.remove("bit.lock");
                h.remove("node_modules");
            }
            _ => {}
        }
        let out = h.bit(line);
        assert_eq!(mislinked_slots(&h), Vec::<String>::new(), "({step}) slots linking another version than their name pins:\n{out}");
        for (name, want) in [(TSC, "5.0.0"), (CORE, "7.28.0"), (LOADER, "13.0.0")] {
            assert_eq!(version_at(&h, &format!("node_modules/{name}")), want, "({step}) the root's {name}: the policy's:\n{out}");
        }
        // (the env's peers nobody imports - the compiler, the core - are laid out for its root only before a snap
        // records the components' graphs: a known gap, not this case's)
        let unsnapped = matches!(step, "first" | "again");
        for (name, want) in [(TSC, "6.0.0"), (CORE, "7.26.0"), (LOADER, "16.0.0")].into_iter().filter(|(n, _)| unsnapped || *n == LOADER) {
            let rel = format!("node_modules/.bit_roots/ci.envs_env-new@1.0.0/node_modules/{name}");
            let got = if h.path(&rel).exists() { version_at(&h, &rel) } else { "none".to_string() };
            assert_eq!(got, want, "({step}) env-new's root's {name}:\n{out}");
        }
        assert_eq!(seen_by(&h, "comp1", LOADER), "16.0.0", "({step}) comp1's loader: its env's:\n{out}");
        assert_eq!(seen_by(&h, "comp2", LOADER), "13.0.0", "({step}) comp2's loader:\n{out}");
        // (the utility comp1 uses, built against its env's compiler)
        if unsnapped {
            assert_eq!(runtime(&h, "comp1", TSC_UTILS), "\"6.0.0\"", "({step}) comp1's utility's compiler:\n{out}");
        }
        // (the transform's own core, ^7.28.0 - not the env's)
        assert_eq!(runtime(&h, "comp1", TRANSFORM), "\"7.28.0\"", "({step}) the transform's core:\n{out}");
    }
}

const PEER_A: &str = "@ci/peer-a";
const PEER_Z: &str = "@ci/zz-peer";
const INNER: &str = "@ci/inner";
const WRAP: &str = "@ci/wrap";
const Z_USER: &str = "@ci/zz-user";

/// The planned packages: the `.pnpm` slots, by name.
fn slots(h: &Helper) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(h.path("node_modules/.pnpm")).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    all.sort();
    all
}

/// The case's `.pnpm` slots whose node's peer groups aren't in pnpm's order (sorted), or that no installed node names.
fn unsorted_slots(h: &Helper) -> Vec<String> {
    case_slots(h)
        .into_iter()
        .filter(|(_, id)| id.as_deref().is_none_or(|id| peer_groups(id).windows(2).any(|w| w[0] > w[1])))
        .map(|(slot, _)| slot)
        .collect()
}

/// An env whose peer set has two peers - `@ci/peer-a` ^1 beside the policy's ^2, and `@ci/zz-peer` ^1, the policy's
/// too - and a package its components use (`@ci/wrap`, peering on zz-peer) whose dependency peers on peer-a. The root's
/// wrapper names zz-peer (`@ci+wrap@1.0.0_@ci+zz-peer@1.0.0`: another package brings zz-peer 2.0.0 too); in the env's
/// components' context it's a variant naming peer-a as well, its peer groups in pnpm's sorted order
/// (`@ci+wrap@1.0.0_@ci+peer-a@1.0.0_@ci+zz-peer@1.0.0`), and installs from scratch plan the same packages and write the
/// same bit.lock every time. Before: the variant's new group went after the one it had (`_@ci+zz-peer@1.0.0_@ci+peer-a@1.0.0`),
/// so its name depended on the id the walk started from, and the env's peers were walked in a HashMap's order, which
/// changes from run to run: on a large workspace the same install planned a package once as
/// `x(@types/node@22)(jsdom@24)` and once as `x(jsdom@24)(@types/node@22)` - two copies of one package - and the number
/// of packages changed from one install to the next.
#[test]
fn an_env_with_several_peers_plans_the_same_variants_every_time() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new(PEER_A, v));
    }
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new(PEER_Z, v));
    }
    // (another version of zz-peer in the workspace: the wrapper's slots name the one they peer on)
    reg.publish(&h, &Package::new(Z_USER, "1.0.0").manifest(json!({ "dependencies": { PEER_Z: "2.0.0", WRAP: "1.0.0" } })));
    let inner_js = format!("module.exports = require('{PEER_A}/package.json').version;\n");
    reg.publish(&h, &Package::new(INNER, "1.0.0").manifest(json!({ "peerDependencies": { PEER_A: ">=1.0.0" } })).file("index.js", &inner_js));
    let wrap_js = format!("module.exports = require('{INNER}');\n");
    reg.publish(&h, &Package::new(WRAP, "1.0.0").manifest(json!({ "dependencies": { INNER: "1.0.0" }, "peerDependencies": { PEER_Z: "^1.0.0" } })).file("index.js", &wrap_js));
    let peer = |n: &str| json!({ "name": n, "version": "^1.0.0", "supportedRange": "^1.0.0" });
    let env_jsonc = json!({ "policy": { "peers": [peer(PEER_A), peer(PEER_Z)], "dev": [{ "name": WRAP, "version": "^1.0.0" }] } });
    reg.publish(
        &h,
        &Package::new("@ci/envs.multi-peer", "1.0.0")
            .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": "multi-peer", "version": "1.0.0" } }))
            .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
            .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap()),
    );
    h.keep(reg);
    edit_dr(&h, |dr| {
        dr["rootComponents"] = json!(true);
        for (name, v) in [(PEER_A, "^2.0.0"), (PEER_Z, "^1.0.0"), (Z_USER, "^1.0.0")] {
            dr["policy"]["dependencies"][name] = json!(v);
        }
    });
    h.bit("install @ci/envs.multi-peer@1.0.0");
    for (c, env) in [("comp1", "ci.envs/multi-peer@1.0.0"), ("comp2", "teambit.harmony/node")] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.write(&format!("{c}/index.spec.js"), &format!("require('{WRAP}');\n"));
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} {env}"));
    }
    let out = h.bit("install --verbose");
    let (first_slots, first_lock) = (slots(&h), h.read("bit.lock"));
    assert!(first_slots.iter().any(|s| s == "@ci+wrap@1.0.0_@ci+peer-a@1.0.0_@ci+zz-peer@1.0.0"), "comp1's wrapper, naming its env's peer-a:\n{first_slots:#?}\n{out}");
    assert_eq!(unsorted_slots(&h), Vec::<String>::new(), "slots whose peer groups aren't sorted:\n{out}");
    // (comp1's wrapper is built against its env's peer-a)
    assert_eq!(runtime(&h, "comp1", WRAP), "\"1.0.0\"", "{out}");
    for run in 1..=4 {
        h.remove("node_modules");
        h.remove("bit.lock");
        let out = h.bit("install");
        assert_eq!(slots(&h), first_slots, "(install {run} from scratch) other packages planned:\n{out}");
        assert_eq!(h.read("bit.lock"), first_lock, "(install {run} from scratch) another bit.lock:\n{out}");
    }
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}

const NODE_TYPES: &str = "@ci/node-types";
const BUNDLER: &str = "@ci/bundler";
const MINIFIER: &str = "@ci/minifier";
const CSS: &str = "@ci/css";
const POSTCSS: &str = "@ci/postcss";
const CSS_LOADER: &str = "@ci/css-loader";
const MIDDLEWARE: &str = "@ci/middleware";

/// Every stored dependency graph in `objects_dir` (a scope's `objects`) whose edges name the node `from`, with that
/// node named `to` instead (its edge and the references to it; its package entry stays) - the object's header length
/// updated, its hash and path kept; how many.
fn rename_graph_node(objects_dir: &std::path::Path, from: &str, to: &str) -> usize {
    use std::io::{Read, Write};
    let mut n = 0;
    for f in std::fs::read_dir(objects_dir).unwrap().flatten().flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten()) {
        let mut plain = Vec::new();
        if flate2::read::ZlibDecoder::new(std::fs::File::open(f.path()).unwrap()).read_to_end(&mut plain).is_err() {
            continue;
        }
        let Some(nul) = plain.iter().position(|b| *b == 0) else { continue };
        let header = String::from_utf8_lossy(&plain[..nul]).to_string();
        let Ok(mut graph) = serde_json::from_slice::<Value>(&plain[nul + 1..]) else { continue };
        let mut renamed = false;
        for e in graph.get_mut("edges").and_then(|e| e.as_array_mut()).into_iter().flatten() {
            if e["id"] == from {
                e["id"] = json!(to);
                e["attr"]["pkgId"] = json!(from);
                renamed = true;
            }
            for nb in e["neighbours"].as_array_mut().into_iter().flatten().filter(|nb| nb["id"] == from) {
                nb["id"] = json!(to);
                renamed = true;
            }
        }
        if !renamed {
            continue;
        }
        let body = graph.to_string();
        let mut out = format!("{} {}\0", header.rsplit_once(' ').unwrap().0, body.len()).into_bytes();
        out.extend_from_slice(body.as_bytes());
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(&out).unwrap();
        std::fs::write(f.path(), e.finish().unwrap()).unwrap();
        n += 1;
    }
    n
}

/// An env (rootComponents) peering older versions of packages the policy has newer ones of (type definitions and a
/// CSS minifier's engine: `@types/node` 18 beside 22, cssnano's 6 beside 7) and giving its components a bundler and a
/// CSS loader (webpack, css-loader). The bundler peers on the types optionally and depends on a minifier
/// (terser-webpack-plugin) that peers on the bundler and, optionally, on the engine and on a CSS processor (postcss);
/// the loader peers on the bundler and depends on the CSS processor itself, at 2.1.0; a dev-server middleware peers on
/// the bundler only. comp1 is snapped on the env - its stored graph records variants of its context
/// (`@ci/minifier@1.0.0(@ci/css@1.0.0)`), and the loader and the middleware as a graph legacy recorded them, their
/// peer's own peers nested in their group (`@ci/css-loader@1.0.0(@ci/bundler@1.0.0(@ci/postcss@2.0.0))`) - then moves to
/// a core env. The installs after resolve those variants in other contexts, and every slot links the versions its name
/// pins, nested ones too. Before: a variant reached in one context kept the id its graph recorded while its optional
/// peer resolved to another version (`@ci+minifier@1.0.0_@ci+css@1.0.0` linking the engine 1.1.0, as a large
/// workspace's vite named after `@types/node` 18 linked 22); one whose peer was laid out as another variant kept the
/// group it had (`@ci+css-loader@1.0.0_@ci+bundler@1.0.0_@ci+postcss@2.0.0_` linking the bundler built with the processor
/// 2.1.0, as css-loader's slot named after postcss 8.4 in webpack's group linked the webpack built with 8.5); and one
/// whose peer was laid out where nothing provides the processor kept naming it
/// (`@ci+middleware@1.0.0_@ci+bundler@1.0.0_@ci+postcss@2.0.0_` linking the root's bundler, built with none - as
/// webpack-dev-middleware's slot named after postcss 8.4 in webpack's group linked the webpack without postcss).
#[test]
fn a_variants_peer_groups_name_the_versions_it_links() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    for (name, versions) in [(NODE_TYPES, ["1.0.0", "2.0.0"]), (CSS, ["1.0.0", "1.1.0"]), (POSTCSS, ["2.0.0", "2.1.0"])] {
        for v in versions {
            reg.publish(&h, &Package::new(name, v));
        }
    }
    let optional = json!({ "optional": true });
    reg.publish(
        &h,
        &Package::new(MINIFIER, "1.0.0").manifest(json!({
            "peerDependencies": { BUNDLER: "^1.0.0", CSS: "^1.0.0", POSTCSS: "^2.0.0" },
            "peerDependenciesMeta": { CSS: optional, POSTCSS: optional }
        })),
    );
    reg.publish(
        &h,
        &Package::new(BUNDLER, "1.0.0").manifest(json!({ "dependencies": { MINIFIER: "1.0.0" }, "peerDependencies": { NODE_TYPES: "*" }, "peerDependenciesMeta": { NODE_TYPES: optional } })),
    );
    reg.publish(&h, &Package::new(CSS_LOADER, "1.0.0").manifest(json!({ "dependencies": { POSTCSS: "2.1.0" }, "peerDependencies": { BUNDLER: "^1.0.0" } })));
    reg.publish(&h, &Package::new(MIDDLEWARE, "1.0.0").manifest(json!({ "peerDependencies": { BUNDLER: "^1.0.0" } })));
    let peer = |n: &str, v: &str| json!({ "name": n, "version": v, "supportedRange": format!("^{v}") });
    let env_jsonc = json!({
        "policy": {
            "peers": [peer(NODE_TYPES, "1.0.0"), peer(CSS, "1.0.0")],
            "dev": [{ "name": BUNDLER, "version": "^1.0.0" }, { "name": CSS_LOADER, "version": "^1.0.0" }, { "name": MIDDLEWARE, "version": "^1.0.0" }]
        }
    });
    reg.publish(
        &h,
        &Package::new("@ci/envs.old-tools", "1.0.0")
            .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": "old-tools", "version": "1.0.0" } }))
            .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
            .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap()),
    );
    h.keep(reg);
    edit_dr(&h, |dr| {
        dr["rootComponents"] = json!(true);
        for (name, v) in [(NODE_TYPES, "2.0.0"), (CSS, "1.1.0"), (BUNDLER, "^1.0.0")] {
            dr["policy"]["dependencies"][name] = json!(v);
        }
    });
    h.bit("install @ci/envs.old-tools@1.0.0");
    // (the loader only comp1's: the root has no copy of it to dedupe the legacy-named one into)
    for (c, env, uses) in [("comp1", "ci.envs/old-tools@1.0.0", vec![BUNDLER, CSS_LOADER, MIDDLEWARE, NODE_TYPES, CSS]), ("comp2", "teambit.harmony/node", vec![BUNDLER, NODE_TYPES, CSS])] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.write(&format!("{c}/index.spec.js"), &uses.iter().map(|p| format!("require('{p}');\n")).collect::<String>());
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} {env}"));
    }
    let steps = [
        ("first", "install --verbose"),
        ("snapped", "install"),
        ("moved", "install"),
        ("again", "install"),
        ("re-resolved", "install --accept-registry-integrity"),
        ("no bit.lock", "install --accept-registry-integrity"),
    ];
    for (step, line) in steps {
        match step {
            "snapped" => {
                h.bit("snap --skip-build -m first");
                // (the loader and the middleware as legacy's graph names them: their peer with that peer's own peers,
                // nested)
                for pkg in [CSS_LOADER, MIDDLEWARE] {
                    let (bitx_id, legacy_id) = (format!("{pkg}@1.0.0"), format!("{pkg}@1.0.0({BUNDLER}@1.0.0({POSTCSS}@2.0.0))"));
                    assert!(rename_graph_node(&h.path(".bit/objects"), &bitx_id, &legacy_id) > 0, "no stored graph records {bitx_id}");
                }
            }
            "moved" => {
                h.bit("env set comp1 teambit.harmony/node");
            }
            "no bit.lock" => {
                h.remove("bit.lock");
                h.remove("node_modules");
            }
            _ => {}
        }
        let out = h.bit(line);
        assert_eq!(mislinked_slots(&h), Vec::<String>::new(), "({step}) slots linking another version than their name pins:\n{out}");
    }
    let again = h.bit("install");
    assert!(again.contains("already up to date"), "{again}");
}
