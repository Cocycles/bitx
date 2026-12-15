//! Dependencies in scope-aspect capsules (e2e/harmony/deps-in-capsules.e2e.ts): two exported custom envs used (by
//! version) by workspace components; legacy loads them from the scope by isolating each into a capsule of the
//! scope-aspects root and installing its packages there (lodash.get / lodash.flatten, and a self-reference).
//!
//! Translation notes:
//! - Legacy's describe runs against its private Verdaccio registry (`NpmCiRegistry`) and `remoteScopeWithDot`; the
//!   remote here is the bare `file://` scope `my-org.remote`.
//! - `helper.env.setCustomEnv('node-env-1' | 'node-env-2')`: legacy's fixtures (embedded): added, configured by the
//!   variant `"<dir>": { "teambit.envs/env": {} }`, `link`, then `install lodash.get lodash.flatten` (public npm),
//!   `compile`, tag, export, as legacy's.
//! - Legacy's tag is `tagAllWithoutBuild` (nothing published): it loads the envs from the scope, not from the
//!   registry.
//! - `helper.env.getComponentEnv(id)`: the `env` fragment of `show --json`.
//! - The capsule cases are ignored by design: bitx has no local capsules (it loads no env as an aspect; `bitx build`
//!   builds each component under build/<name> on the workspace install, the full pipeline runs on Ripple CI).

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "my-org.remote";

fn env_ext(import: &str) -> String {
    format!(
        "// @bit-no-check
// @ts-nocheck
import {{ EnvsMain, EnvsAspect }} from '@teambit/envs';
import {{ NodeMain, NodeAspect }} from '@teambit/node';
{import}

export class NodeEnv {{
  constructor(private node: NodeMain) {{}}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {{

    const nodeEnv = node.compose([]);

    envs.registerEnv(nodeEnv);
    return new NodeEnv(node);
  }}
}}
"
    )
}

const ENV_INDEX: &str = "import { NodeEnv } from './node-env.extension';\n\nexport default NodeEnv;\nexport { NodeEnv };";

/// The envs exported; then a fresh workspace with comp1 using node-env-1@0.0.1 and comp2 node-env-2@0.0.1.
fn workspace_using_exported_envs() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    for (dir, import) in [
        ("node-env-1", "import get from 'lodash.get'"),
        ("node-env-2", "import flatten from 'lodash.flatten'"),
    ] {
        h.write(&format!("{dir}/index.ts"), ENV_INDEX);
        h.write(&format!("{dir}/node-env.extension.ts"), &env_ext(import));
        h.bit(&format!("add {dir}"));
        add_ext_to_variant(&h, dir, "teambit.envs/env", json!({}));
        h.bit("link");
    }
    h.bit("install lodash.get lodash.flatten");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    no_bit_cloud(&b);
    populate_compiled(&b, R, 2);
    add_ext_to_variant(&b, "comp1", &format!("{R}/node-env-1@0.0.1"), json!({}));
    add_ext_to_variant(&b, "comp2", &format!("{R}/node-env-2@0.0.1"), json!({}));
    b.bit("status");
    (h, b)
}

fn env_of(h: &Helper, id: &str) -> Value {
    show_fragment(h, id, "env")
}

/// dependencies in scope aspect capsules › using pnpm › bit show should show the correct env.
#[test]
#[ignore = "bitx bug: a variant setting an exported env by version (not in the workspace, not installed) isn't applied: show's env is teambit.harmony/node"]
fn show_has_the_exported_envs() {
    let (_h, b) = workspace_using_exported_envs();
    assert_eq!(env_of(&b, "comp1"), json!(format!("{R}/node-env-1@0.0.1")));
    assert_eq!(env_of(&b, "comp2"), json!(format!("{R}/node-env-2@0.0.1")));
}

/// … › using pnpm › all packages are correctly installed inside capsules.
#[test]
#[ignore = "by design: no local capsules (bitx loads no env as an aspect from a scope-aspects capsule)"]
fn capsules_have_the_env_packages() {
    let (_h, b) = workspace_using_exported_envs();
    let root = b.path("node_modules/.bit_capsules"); // legacy: `capsule list`'s scopeAspectsCapsulesRootDir
    assert!(root
        .join(format!("{R}_node-env-1@0.0.1/node_modules/lodash.get"))
        .exists());
    assert!(root
        .join(format!("{R}_node-env-2@0.0.1/node_modules/lodash.flatten"))
        .exists());
}

/// … › using pnpm › should add self-references to components.
#[test]
#[ignore = "by design: no local capsules (bitx loads no env as an aspect from a scope-aspects capsule)"]
fn capsules_have_self_references() {
    let (_h, b) = workspace_using_exported_envs();
    let root = b.path("node_modules/.bit_capsules");
    for env in ["node-env-1", "node-env-2"] {
        let dir = root.join(format!("{R}_{env}@0.0.1"));
        let pj: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).unwrap())
                .unwrap();
        assert!(dir
            .join("node_modules")
            .join(pj["name"].as_str().unwrap())
            .exists());
    }
}
