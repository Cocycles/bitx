//! Lane merge main when the component's env has a dependency policy and is a package, not in the workspace
//! (e2e/harmony/lanes/merge-main-env-policy.e2e.ts): a fresh workspace on the lane is clean, and `lane merge main`
//! must not fail with a "component has config changes" false positive (the merge flow used to load the component
//! before its env, missing the env's policy), snapping the diverged component instead.
//!
//! Translation notes:
//! - The whole suite is `supportNpmCiRegistryTesting`-gated: the env (legacy's `node-env-dev-dep` aspect fixture,
//!   whose `getDependencies()` forces the dev dependency `is-positive@1.0.0`) is tagged with a build, published to
//!   legacy's private Verdaccio registry, and installed as a package by `lane import dev` in the fresh workspace
//!   (`npmCiRegistry.setResolver()`). Legacy notes that the env being loadable there is required to reproduce the
//!   bug. Here the bare `file://` remote builds the env on tag and serves its package, so `lane import dev` installs
//!   it from there (fixture embedded, `setCustomEnv('node-env-dev-dep')` = add + variant `teambit.envs/env` + link +
//!   install + compile).
//! - `mergeLaneWithoutBuild('main', '-x')`: `lane merge remote-scope/main -x`; `switchLocalLane('main', '-x')`:
//!   `switch main -x`. Wording (`successfully merged`, `merge-snapped components`, `config changes`): the merge exits
//!   0, comp1's lane head is a new merge snap with two parents.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// legacy's `excluded-fixtures/extensions/node-env-dev-dep/index.ts`.
const ENV_INDEX: &str = "import { NodeEnv } from './node-env.extension';\n\nexport default NodeEnv;\nexport { NodeEnv };";
/// legacy's `excluded-fixtures/extensions/node-env-dev-dep/node-env.extension.ts`.
const ENV_EXT: &str = "// @ts-nocheck
// the e2e runs inside the bit repo, where core-aspect types (e.g. @teambit/envs) resolve to the
// repo sources while the env tree in the capsule brings the published packages. the types are
// structurally identical but nominally different - skip checking.
import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class NodeEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {

    const nodeEnv = node.compose([]);

    nodeEnv.getDependencies = () => {
      return {
        devDependencies: {
          \"is-positive\": \"1.0.0\"
        },
      };
    }

    envs.registerEnv(nodeEnv);
    return new NodeEnv(node);
  }
}
";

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

/// The suite's `before`: comp1 on the custom env tagged and exported, snapped on lane `dev` and exported, main
/// diverged (a new file, tagged and exported), then a fresh workspace that imported the lane.
fn fresh_ws_on_lane() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const comp1 = \"v1\";");
    h.bit("add comp1");
    // setCustomEnv('node-env-dev-dep')
    h.write("node-env-dev-dep/index.ts", ENV_INDEX);
    h.write("node-env-dev-dep/node-env.extension.ts", ENV_EXT);
    h.bit("add node-env-dev-dep");
    add_ext_to_variant(&h, "node-env-dev-dep", "teambit.envs/env");
    h.bit("link");
    h.bit("install");
    h.bit("compile");
    h.bit("envs set comp1 node-env-dev-dep");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const comp1 = \"v1-lane\";");
    h.bit("snap");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp1/main-change.ts", "export const mainChange = true;");
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/dev"));
    (h, w)
}

/// lane merge main when the comp env with deps policy is a package and not in the workspace › bit status should not
/// show the component as modified before the merge.
#[test]
fn fresh_ws_on_lane_is_not_modified() {
    let (_h, w) = fresh_ws_on_lane();
    let status = w.status();
    assert_eq!(
        status["modifiedComponents"]
            .as_array()
            .map_or(0, |a| a.len()),
        0,
        "{status}"
    );
}

/// … › bit lane merge main › should not fail with a "config changes" false positive.
#[test]
fn lane_merge_main_has_no_config_changes_false_positive() {
    let (_h, w) = fresh_ws_on_lane();
    let out = w.bit(&format!("lane merge {R}/main -x"));
    assert!(!out.contains("config changes"), "{out}");
}

/// … › bit lane merge main › should snap the diverged component.
#[test]
fn lane_merge_main_snaps_the_diverged_component() {
    let (_h, w) = fresh_ws_on_lane();
    w.bit(&format!("lane merge {R}/main -x"));
    let lane: Value = serde_json::from_str(&w.bit("cat-lane dev")).unwrap();
    let head = lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == "comp1")
        .and_then(|c| c["head"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("no comp1 in lane dev: {lane}"));
    let version: Value = serde_json::from_str(&w.bit(&format!("cat-object {head}"))).unwrap();
    assert_eq!(
        version["parents"].as_array().map_or(0, |a| a.len()),
        2,
        "{version}"
    );
}
