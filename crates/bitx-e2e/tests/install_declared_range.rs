//! A declared range the installed (locked) version no longer satisfies is resolved again, as pnpm resolves a
//! specifier its lockfile's version doesn't satisfy:
//! - a component's own range on a package its env peers (react-env's react 19.2.4, a component moving to ^19.3.0):
//!   the workspace takes a version the component's range and the env's supportedRange both allow - not the env's
//!   version, reported as a peer conflict;
//! - the workspace policy's range.
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;

/// The local registry: @ci/peer at 1.0.0, 1.1.0 and 2.0.0. (returned: it serves while it lives)
fn registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    for v in ["1.0.0", "1.1.0", "2.0.0"] {
        reg.publish(h, &Package::new("@ci/peer", v));
    }
    reg
}

/// ci.envs/peer-env@1.0.0 (`@ci/envs.peer-env`), whose env.jsonc gives its components @ci/peer at 1.0.0, supporting ^1
/// and ^2 - as an env from bit.cloud comes.
fn publish_env(h: &Helper, reg: &NpmRegistry) {
    let env_jsonc = json!({ "policy": { "peers": [{ "name": "@ci/peer", "version": "1.0.0", "supportedRange": "^1.0.0 || ^2.0.0" }] } });
    let env = Package::new("@ci/envs.peer-env", "1.0.0")
        .manifest(json!({ "main": "dist/index.js", "componentId": { "scope": "ci.envs", "name": "peer-env", "version": "1.0.0" } }))
        .file("dist/index.js", "\"use strict\";\nmodule.exports = {};\n")
        .file("env.jsonc", &serde_json::to_string_pretty(&env_jsonc).unwrap());
    reg.publish(h, &env);
}

/// The version of the package node_modules resolves at `rel`.
fn version_at(h: &Helper, rel: &str) -> String {
    let pj: Value = serde_json::from_str(&h.read(&format!("{rel}/package.json")))
        .unwrap_or_else(|e| panic!("{rel}: {e}"));
    pj["version"].as_str().unwrap().to_string()
}

/// comp1 and comp2 on ci.envs/peer-env@1.0.0 (from the case's registry, as an env from bit.cloud comes), whose env.jsonc
/// gives its components @ci/peer at 1.0.0 (supporting ^1 and ^2), both declaring @ci/peer ^1.0.0; installed and
/// snapped.
fn on_an_env_peering_it() -> Helper {
    let h = Helper::new();
    let reg = registry(&h);
    publish_env(&h, &reg);
    h.keep(reg);
    h.bit("install @ci/envs.peer-env@1.0.0");
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            "module.exports = require('@ci/peer');\n",
        );
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/peer-env@1.0.0"));
        h.bit(&format!("deps set {c} @ci/peer@^1.0.0"));
    }
    h.bit("install");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.0.0");
    // (snapped: the components' stored env versions, whose peers the workspace plans one version of)
    h.bit("snap --skip-build -m first");
    h
}

/// comp2 moves to ^1.1.0: the env's 1.0.0 no longer satisfies it, so @ci/peer is resolved again - 1.1.0, which comp1's
/// ^1.0.0, comp2's ^1.1.0 and the env's supportedRange all allow - for the workspace and both components, with no
/// peer conflict. The next install keeps it, and so does one from scratch with bit.lock.
#[test]
fn a_components_range_the_envs_peer_version_is_outside_of_is_resolved_again() {
    let h = on_an_env_peering_it();
    h.bit("deps set comp2 @ci/peer@^1.1.0");
    let out = h.bit("install --verbose");
    assert!(!out.contains("peer conflict"), "{out}");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.1.0", "{out}");
    // (neither component has a copy of its own: both resolve the root's)
    for c in ["comp1", "comp2"] {
        assert!(
            !h.path(&format!("{c}/node_modules/@ci/peer")).exists(),
            "{c}"
        );
    }
    assert!(h.read("bit.lock").contains("@ci/peer@1.1.0"));
    let again = h.bit("install");
    assert!(!again.contains("peer conflict"), "{again}");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.1.0", "{again}");
    h.remove("node_modules");
    let fresh = h.bit("install");
    assert!(!fresh.contains("peer conflict"), "{fresh}");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.1.0", "{fresh}");
}

/// The same in a workspace without a .bitmap, components not snapped yet (their package.json files declare the ranges):
/// a on Bit's node env declaring ^1.0.0, b on the env peering @ci/peer, moving to ^1.1.0 - legacy's root range for the
/// two is >=1.1.0 <2.0.0, which the env's 1.0.0 is outside of. b gets a version its range allows, after a plain install
/// and one from scratch.
#[test]
fn a_manifest_components_range_the_envs_peer_version_is_outside_of_is_resolved_again() {
    let h = Helper::new();
    let reg = registry(&h);
    publish_env(&h, &reg);
    h.keep(reg);
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    let manifest = |name: &str, range: &str| {
        let env = if name == "a" {
            "teambit.harmony/node"
        } else {
            "ci.envs/peer-env@1.0.0"
        };
        json!({
            "name": format!("@my-scope/{name}"),
            "version": "1.0.0",
            "main": "index.js",
            "bit": { "env": env },
            "dependencies": { "@ci/peer": range },
            "devDependencies": { "@ci/envs.peer-env": "1.0.0" }
        })
        .to_string()
    };
    for name in ["a", "b"] {
        h.write(
            &format!("packages/{name}/package.json"),
            &manifest(name, "^1.0.0"),
        );
        h.write(
            &format!("packages/{name}/index.js"),
            "module.exports = require('@ci/peer');\n",
        );
    }
    h.bit("install");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.0.0");
    h.write("packages/b/package.json", &manifest("b", "^1.1.0"));
    for fresh in [false, true] {
        if fresh {
            h.remove("node_modules");
        }
        let out = h.bit("install");
        // (what b's code gets: its own node_modules, else the root's)
        let seen = ["packages/b/node_modules/@ci/peer", "node_modules/@ci/peer"]
            .into_iter()
            .find(|p| h.path(p).exists())
            .unwrap();
        let v = version_at(&h, seen);
        assert!(v == "1.1.0", "b gets {v} from {seen}:\n{out}");
        assert!(!out.contains("peer conflict"), "{out}");
    }
}

/// A manifest workspace (no .bitmap) whose packages declare @ci/peer: (name, range, on the env peering it).
fn manifest_ws(h: &Helper, packages: &[(&str, &str, bool)]) {
    let reg = registry(h);
    publish_env(h, &reg);
    h.keep(reg);
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    for (name, range, on_env) in packages {
        let env = if *on_env {
            "ci.envs/peer-env@1.0.0"
        } else {
            "teambit.harmony/node"
        };
        let manifest = json!({
            "name": format!("@my-scope/{name}"),
            "version": "1.0.0",
            "main": "index.js",
            "bit": { "env": env },
            "dependencies": { "@ci/peer": range },
            "devDependencies": { "@ci/envs.peer-env": "1.0.0" }
        });
        h.write(
            &format!("packages/{name}/package.json"),
            &manifest.to_string(),
        );
        h.write(
            &format!("packages/{name}/index.js"),
            "module.exports = require('@ci/peer');\n",
        );
    }
}

/// The version of @ci/peer a package's code gets: its own node_modules', else the root's.
fn seen_by(h: &Helper, name: &str) -> String {
    let own = format!("packages/{name}/node_modules/@ci/peer");
    version_at(
        h,
        if h.path(&own).exists() {
            &own
        } else {
            "node_modules/@ci/peer"
        },
    )
}

/// A first install (no bit.lock, no graph: nothing votes for a version yet): a declares ^1.0.0, b - on the env, whose
/// peer version is 1.0.0 - declares ^1.1.0, or ^2.0.0. Their merged range (>=1.1.0 <2.0.0; for ^2 none) was replaced
/// by the env's 1.0.0, and b silently got 1.0.0, outside its range; now b gets a version its range allows and a keeps
/// one its range allows.
#[test]
fn a_first_install_gives_each_package_a_version_its_range_allows() {
    for (b_range, b_wants) in [("^1.1.0", "1.1.0"), ("^2.0.0", "2.0.0")] {
        let h = Helper::new();
        manifest_ws(&h, &[("a", "^1.0.0", false), ("b", b_range, true)]);
        let out = h.bit("install");
        assert_eq!(seen_by(&h, "b"), b_wants, "b ({b_range}):\n{out}");
        let a = seen_by(&h, "a");
        assert!(a.starts_with("1."), "a (^1.0.0) gets {a}:\n{out}");
    }
}

/// The same first install in a .bitmap workspace, comp2's range set in its config (`deps set`): comp2 should get a
/// version its range allows. A known gap: the env makes @ci/peer a peer of its components, so comp2's manifest lists it
/// as a peer (legacy's too), resolved from the root's 1.0.0 - legacy at least warns about the unmet peer; bitx doesn't.
#[test]
#[ignore = "known gap: an env-peered package's configured range on a first .bitmap install resolves from the root (1.0.0), with no warning"]
fn a_first_install_gives_a_configured_range_a_version_it_allows() {
    let h = Helper::new();
    let reg = registry(&h);
    publish_env(&h, &reg);
    h.keep(reg);
    h.bit("install @ci/envs.peer-env@1.0.0");
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            "module.exports = require('@ci/peer');\n",
        );
        h.bit(&format!("add {c}"));
        h.bit(&format!("env set {c} ci.envs/peer-env@1.0.0"));
    }
    h.bit("deps set comp2 @ci/peer@^1.1.0");
    let out = h.bit("install");
    // (its package's own node_modules, else the root's: what the component's package resolves)
    let own = "node_modules/@my-scope/comp2/node_modules/@ci/peer";
    let v = version_at(
        &h,
        if h.path(own).exists() {
            own
        } else {
            "node_modules/@ci/peer"
        },
    );
    let src = h.path("comp2/node_modules/@ci/peer").exists();
    assert_eq!(
        v, "1.1.0",
        "comp2 (^1.1.0), own copy in its dir: {src}:\n{out}"
    );
}

/// The workspace policy's range moving past the locked version (edited in workspace.jsonc, as a merge brings it) is
/// resolved again, not kept from bit.lock.
#[test]
fn a_policy_range_the_locked_version_is_outside_of_is_resolved_again() {
    let h = Helper::new();
    let _reg = registry(&h);
    h.write("comp1/index.js", "module.exports = require('@ci/peer');\n");
    h.bit("add comp1");
    h.bit("install @ci/peer@^1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.1.0");
    // (pinned down to 1.0.0 first, so the lock holds a version a later ^1.1.0 is outside of)
    h.bit("install @ci/peer@1.0.0");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.0.0");
    let src = h.read("workspace.jsonc");
    assert!(src.contains("\"@ci/peer\": \"1.0.0\""), "{src}");
    h.write(
        "workspace.jsonc",
        &src.replace("\"@ci/peer\": \"1.0.0\"", "\"@ci/peer\": \"^1.1.0\""),
    );
    let out = h.bit("install");
    assert_eq!(version_at(&h, "node_modules/@ci/peer"), "1.1.0", "{out}");
    let lock = h.read("bit.lock");
    assert!(lock.contains("\"@ci/peer\": \"@ci/peer@1.1.0\""), "{lock}");
}
