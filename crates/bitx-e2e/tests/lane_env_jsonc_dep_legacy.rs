//! An env.jsonc peer dependency that is also a workspace component, on a lane
//! (e2e/harmony/lanes/lane-env-jsonc-dep.e2e.ts): after snapping the component on a lane, the env must not become
//! modified (its dependency on the component follows the workspace snap, not the env.jsonc tag), snap after snap; and
//! a `+` / `+^` env.jsonc peer that is a lane component follows the lane snap, then the release tag.
//!
//! Translation notes:
//! - `extensions.addExtensionToVariant('my-env', 'teambit.envs/env')`: workspace.jsonc's
//!   `teambit.workspace/variants["my-env"]["teambit.envs/env"] = {}`. `env.setEmptyEnv()`: `empty-env.bit-env.ts` +
//!   `envs set empty-env teambit.envs/env`. `fixtures.generateEnvJsoncFile(dir, { policy })`: env.jsonc with the
//!   default patterns and the policy.
//! - `getPackageNameByCompName(name, false)`: `@remote-scope/<name>`. `getHeadOfLane('dev', name)`: the component's
//!   head in `cat-lane dev`. `showDependenciesData(id)`: dependency-resolver data of `show --json`.
//! - Mocha runs a describe's `before` hooks in order, so `after a third snap` sees the second snap too: each case
//!   replays the snaps before it.
//! - `setFeatures(PLUS_RANGE_VERSIONS_FEATURE)` is `BIT_FEATURES=plus-range-versions` on every command of that
//!   scenario (bitx doesn't read it).
//! - `mergeLane('dev', '-x')` passes `--build` (bitx builds on Ripple, not locally): dropped.
//! - The release part of the `+^` scenario tags comp1, comp2 and empty-env in a bare scope with
//!   `helper.snapping.snapFromScope(bareScope, …, { tag: true, push: true })` (an in-process `SnappingMain.snapFromScope`,
//!   what bit.cloud runs to release a change request). bitx has no snap/tag from a bare scope, and the bug it covers
//!   (the bare-scope release dropping the component peers from the dependency-resolver data) lives in that path, so
//!   its 3 cases are ignored.

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const PLUS_RANGE_VERSIONS_FEATURE: &str = "plus-range-versions";

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// `extensions.addExtensionToVariant(variant, ext)`.
fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `fixtures.generateEnvJsoncFile(dir, { policy })`.
fn generate_env_jsonc(h: &Helper, dir: &str, policy: Value) {
    let content = json!({
        "policy": policy,
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"]
        }
    });
    h.write(
        &format!("{dir}/env.jsonc"),
        &serde_json::to_string_pretty(&content).unwrap(),
    );
}

/// The ids in `status --json`'s modifiedComponents (strings, or objects with an `id`).
fn modified_names(h: &Helper) -> Vec<String> {
    h.status()["modifiedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            c.as_str()
                .map(String::from)
                .or_else(|| c["id"].as_str().map(String::from))
        })
        .collect()
}

// ---------------------------------------------------------------- snap on a lane, env-own dep in the workspace

const ENV_NAME: &str = "my-env";

/// The `snap on a lane with env-own dep that is also in the workspace` fixture, then `extra_snaps` more snaps of
/// comp1 on the lane (`v3`, `v4`, …).
fn env_dep_on_lane(extra_snaps: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const comp1 = \"v1\";");
    h.bit("add comp1");
    h.write(
        &format!("{ENV_NAME}/{ENV_NAME}.bit-env.ts"),
        "export class MyEnv {}\nexport default new MyEnv();\n",
    );
    h.write(
        &format!("{ENV_NAME}/index.ts"),
        &format!("export {{ MyEnv }} from './{ENV_NAME}.bit-env';"),
    );
    h.bit(&format!("add {ENV_NAME}"));
    add_ext_to_variant(&h, ENV_NAME, "teambit.envs/env");
    h.write("comp2/index.ts", "export const comp2 = \"v1\";");
    h.bit("add comp2");
    h.bit(&format!("envs set comp2 {ENV_NAME}"));
    h.bit("tag");
    let comp1_pkg = format!("@{R}/comp1");
    generate_env_jsonc(
        &h,
        ENV_NAME,
        json!({ "peers": [{ "name": comp1_pkg, "version": "0.0.1", "supportedRange": "^0.0.1" }] }),
    );
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const comp1 = \"v2\";");
    h.bit("snap");
    for i in 0..extra_snaps {
        h.write(
            "comp1/index.ts",
            &format!("export const comp1 = \"v{}\";", i + 3),
        );
        h.bit("snap");
    }
    h
}

fn assert_env_not_modified(h: &Helper) {
    let modified = modified_names(h);
    assert!(
        !modified.contains(&format!("{R}/{ENV_NAME}")),
        "{modified:?}\n{}",
        h.status()
    );
}

fn assert_env_diff_has_no_tag(h: &Helper) {
    let diff = h.bit(&format!("diff {ENV_NAME}"));
    assert!(!diff.contains("0.0.1"), "{diff}");
}

/// env with workspace component as peer dep in env.jsonc on lane › snap on a lane with env-own dep that is also in the
/// workspace › should not show the env as modified after snapping on lane.
#[test]
fn env_dep_first_snap_env_not_modified() {
    let h = env_dep_on_lane(0);
    assert_env_not_modified(&h);
}

/// … › bit diff should not show dependency version changes between snap and tag for the env.
#[test]
fn env_dep_first_snap_diff_has_no_tag() {
    let h = env_dep_on_lane(0);
    assert_env_diff_has_no_tag(&h);
}

/// … › after a second snap on the lane › should not show the env as modified.
#[test]
fn env_dep_second_snap_env_not_modified() {
    let h = env_dep_on_lane(1);
    assert_env_not_modified(&h);
}

/// … › after a second snap on the lane › bit diff should not show dependency version changes for the env.
#[test]
fn env_dep_second_snap_diff_has_no_tag() {
    let h = env_dep_on_lane(1);
    assert_env_diff_has_no_tag(&h);
}

/// … › after a third snap on the lane (verifying no flip-flop) › should not show the env as modified.
#[test]
fn env_dep_third_snap_env_not_modified() {
    let h = env_dep_on_lane(2);
    assert_env_not_modified(&h);
}

/// … › after a third snap on the lane (verifying no flip-flop) › bit diff should not show dependency version changes
/// for the env.
#[test]
fn env_dep_third_snap_diff_has_no_tag() {
    let h = env_dep_on_lane(2);
    assert_env_diff_has_no_tag(&h);
}

// ---------------------------------------------------------------- "+^" peer that is a lane component

/// `bit <line>` with legacy's feature toggle (`BIT_FEATURES`), which must succeed; its output.
fn featured(h: &Helper, line: &str) -> String {
    let out = Command::new(bin())
        .current_dir(&h.ws)
        .args(line.split_whitespace())
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BIT_FEATURES", PLUS_RANGE_VERSIONS_FEATURE)
        .output()
        .unwrap();
    let text = strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(out.status.success(), "bit {line} failed:\n{text}");
    text
}

/// The `+^` scenario up to the lane state (before the merge to main and the release): returns comp2's package name,
/// its lane snap and comp1's dependency-resolver dependencies on the lane.
fn plus_peer_on_lane() -> (Helper, String, String, Vec<Value>) {
    let h = Helper::with_remote(R);
    // populateComponents(2): comp1 requires comp2
    for (i, body) in [(1, format!("const comp2 = require('@{R}/comp2');\n\nmodule.exports = () => `comp1 and ${{comp2()}}`;")), (2, "module.exports = () => 'comp2';".to_string())] {
        h.write(&format!("comp{i}/index.js"), &body);
        featured(&h, &format!("add comp{i}"));
    }
    h.write(
        "app.js",
        "const comp1 = require('./comp1');\nconsole.log(comp1())",
    );
    featured(&h, "link");
    featured(&h, "compile");
    // setEmptyEnv()
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';",
    );
    featured(&h, "add empty-env");
    featured(&h, "envs set empty-env teambit.envs/env");
    featured(&h, "envs set comp1 empty-env");
    featured(&h, "tag");
    let comp2_pkg = format!("@{R}/comp2");
    generate_env_jsonc(
        &h,
        "empty-env",
        json!({ "peers": [{ "name": comp2_pkg, "version": "+", "supportedRange": "+^" }] }),
    );
    featured(&h, "tag");
    featured(&h, "export");
    featured(&h, "lane create dev");
    let body = h.read("comp2/index.js");
    h.write("comp2/index.js", &format!("{body}\n// v2"));
    featured(&h, "snap");
    featured(&h, "export");
    let lane: Value = serde_json::from_str(&featured(&h, "cat-lane dev")).unwrap();
    let snap = lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == "comp2")
        .and_then(|c| c["head"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("no comp2 in lane dev: {lane}"));
    let show: Value = serde_json::from_str(&featured(&h, "show comp1 --json")).unwrap();
    let deps = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["id"] == DR))
                .cloned()
        })
        .unwrap_or_else(|| panic!("no {DR} in show comp1: {show}"))["data"]["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    (h, comp2_pkg, snap, deps)
}

/// … › env.jsonc peer with "+^" that is a lane component, merged and released from a bare scope › on the lane, the
/// peer should be the lane snap and keep the "+^" as the range.
#[test]
fn plus_peer_on_lane_is_the_lane_snap() {
    let (_h, comp2_pkg, snap, deps) = plus_peer_on_lane();
    let dep = deps
        .iter()
        .find(|d| d["packageName"] == comp2_pkg.as_str())
        .unwrap_or_else(|| panic!("no {comp2_pkg}: {deps:?}"));
    assert_eq!(dep["lifecycle"], "peer", "{dep}");
    assert_eq!(dep["version"], snap.as_str(), "{dep}");
    assert_eq!(dep["versionRange"], "+^", "{dep}");
}

/// … › after the release › should keep the component peer in the dependency-resolver data, pointing to the new tag.
#[test]
#[ignore = "bitx missing: snap/tag from a bare scope (SnappingMain.snapFromScope, the bit.cloud release)"]
fn plus_peer_after_release_keeps_the_peer() {}

/// … › after the release › checking out the released versions in the workspace › should not show any component as
/// modified.
#[test]
#[ignore = "bitx missing: snap/tag from a bare scope (SnappingMain.snapFromScope, the bit.cloud release)"]
fn plus_peer_after_release_checkout_is_clean() {}

/// … › after the release › checking out the released versions in the workspace › should write the peer with "^" and
/// the new tag into the package.json of the capsule.
#[test]
#[ignore = "bitx missing: snap/tag from a bare scope (SnappingMain.snapFromScope, the bit.cloud release)"]
fn plus_peer_after_release_capsule_package_json() {}
