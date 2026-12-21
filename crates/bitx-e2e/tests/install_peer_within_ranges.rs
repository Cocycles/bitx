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
