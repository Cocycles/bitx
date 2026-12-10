//! `bitx build`'s build directory holds its own copy of the workspace's package store, as legacy's capsules root
//! holds its isolated install: every package a component resolves has its real path under the build root. A
//! declaration emit that names a type from a package the component reaches only through another package (TS2742,
//! "The inferred type of … cannot be named without a reference to …", when the package lives outside the root)
//! builds, and builds again from the reused store.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;

const R: &str = "remote-scope";

/// `@ci/maker`'s `make()` returns `@ci/shape`'s `Shape`; the component imports only `@ci/maker`, so its inferred
/// `made` is named through `@ci/shape`. `@ci/maker` doesn't declare `@ci/shape`: it finds it at the top of
/// node_modules, as the packages using Bit's own aspects find those (Bit links them there, they're left out of the
/// packages' installs). Through the workspace's install, that top is outside the build root: not portable.
fn workspace_with_a_transitive_type() -> Helper {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(
        &h,
        &Package::new("@ci/shape", "1.0.0")
            .manifest(json!({ "types": "index.d.ts" }))
            .file("index.js", "exports.shapeOf = (size) => ({ size });\n")
            .file("index.d.ts", "export interface Shape {\n  size: number;\n}\nexport declare function shapeOf(size: number): Shape;\n"),
    );
    reg.publish(
        &h,
        &Package::new("@ci/maker", "1.0.0")
            .manifest(json!({ "types": "index.d.ts" }))
            .file("index.js", "const { shapeOf } = require('@ci/shape');\nexports.make = () => ({ shape: shapeOf(1) });\n")
            .file("index.d.ts", "import type { Shape } from '@ci/shape';\nexport declare function make(): { shape: Shape };\n"),
    );
    h.write("comp1/index.ts", "import { make } from '@ci/maker';\n\nexport const made = make();\n");
    h.bit("add comp1");
    h.bit("install @ci/maker @ci/shape");
    h
}

#[test]
fn build_names_an_inferred_type_from_a_package_reached_through_another() {
    let h = workspace_with_a_transitive_type();
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("TS2742"), "{}", out.out);
    let dts = fs::read_to_string(h.path("build/comp1/dist/index.d.ts")).unwrap();
    assert!(dts.contains("@ci/shape"), "{dts}");
    // a second build reuses the store and builds the same
    let _ = fs::remove_dir_all(h.path("build"));
    let again = h.run("build --dir build");
    assert!(again.ok, "{}", again.out);
    assert_eq!(fs::read_to_string(h.path("build/comp1/dist/index.d.ts")).unwrap(), dts);
}

/// legacy's `excluded-fixtures/extensions/node-env`: an env composing Bit's node env.
const NODE_ENV_INDEX: &str = "import { NodeEnv } from './node-env.extension';\n\nexport default NodeEnv;\nexport { NodeEnv };";
const NODE_ENV_EXT: &str = "import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class NodeEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {
    const nodeEnv = node.compose([]);
    envs.registerEnv(nodeEnv);
    return new NodeEnv(node);
  }
}
";

/// The component `name`'s .bitmap config set to `config`.
fn set_bitmap_config(h: &Helper, name: &str, config: Value) {
    let mut bitmap = h.bitmap();
    let key = bitmap.as_object().unwrap().keys().find(|k| k.ends_with(name)).unwrap().clone();
    bitmap[&key]["config"] = config;
    h.write(".bitmap", &serde_json::to_string_pretty(&bitmap).unwrap());
}

/// an env bitx resolves for a component that Bit's runtime can't load (here its code throws, as a package out of
/// date with its dependencies does; Bit then builds the component with its default env, teambit.harmony/node) is
/// named in a warning that says to run `bitx install`
#[test]
fn build_warns_about_an_env_bit_cannot_load() {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 1);
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", &format!("{NODE_ENV_EXT}\nthrow new Error('a dependency of the env is missing');\n"));
    h.bit("add node-env");
    set_bitmap_config(&h, "node-env", json!({ "teambit.envs/env": {} }));
    h.bit(&format!("env set comp1 {R}/node-env"));
    h.bit("install");
    let out = h.run("build --dir build");
    assert!(out.out.contains(&format!("couldn't load the env {R}/node-env")) && out.out.contains("bitx install"), "{}", out.out);
}
