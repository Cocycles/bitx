//! `bitx test` on an aspect-based env (Harmony-style, before env classes): an aspect whose provider registers an
//! env composed on a core env, like bit-cloud's `teambit.dot-symphony/envs/symphony-node`
//! (`envs.registerEnv(node.compose([node.overrideTsConfig(tsconfig), node.overrideBuildTsConfig(tsconfig)]))`).
//! Its tester is the node env's Jest (NodeEnv.getTester): a node test environment, with the base Jest
//! transformer's decorator metadata (what typegoose models need). The env package is a stand-in written into
//! node_modules with the published package's shape (its dist), so nothing is fetched.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;

const R: &str = "remote-scope";
const ENV: &str = "teambit.dot-symphony/envs/symphony-node";
const PKG: &str = "node_modules/@teambit/dot-symphony.envs.symphony-node";

/// The published env's dist/node.extension.js (Babel's CJS output), as installed.
const EXTENSION: &str = r#""use strict";

Object.defineProperty(exports, "__esModule", {
  value: true
});
exports.NodeExtension = void 0;
function _node() {
  const data = require("@teambit/node");
  _node = function () {
    return data;
  };
  return data;
}
function _envs() {
  const data = require("@teambit/envs");
  _envs = function () {
    return data;
  };
  return data;
}
const tsconfig = require('./typescript/tsconfig');
class NodeExtension {
  static async provider([node, envs]) {
    const nodeEnv = node.compose([node.overrideTsConfig(tsconfig), node.overrideBuildTsConfig(tsconfig)]);
    envs.registerEnv(nodeEnv);
    return new NodeExtension();
  }
}
exports.NodeExtension = NodeExtension;
NodeExtension.dependencies = [_node().NodeAspect, _envs().EnvsAspect];
"#;

const INDEX: &str = r#""use strict";

Object.defineProperty(exports, "__esModule", {
  value: true
});
exports.default = require("./node.extension").NodeExtension;
"#;

/// comp1 on the stand-in symphony-node env (installed in node_modules), with `spec` as its spec file.
fn ws(spec: &str) -> Helper {
    let h = Helper::new_with_scope(R);
    no_bit_cloud(&h);
    h.populate_in(R, 1);
    h.write(
        &format!("{PKG}/package.json"),
        &serde_json::to_string_pretty(&json!({
            "name": "@teambit/dot-symphony.envs.symphony-node",
            "version": "0.0.2",
            "main": "dist/index.js",
            "componentId": { "scope": "teambit.dot-symphony", "name": "envs/symphony-node", "version": "0.0.2" }
        }))
        .unwrap(),
    );
    h.write(&format!("{PKG}/dist/index.js"), INDEX);
    h.write(&format!("{PKG}/dist/node.extension.js"), EXTENSION);
    h.write(&format!("{PKG}/dist/typescript/tsconfig.json"), r#"{ "compilerOptions": { "experimentalDecorators": true, "emitDecoratorMetadata": true } }"#);
    add_ext_to_variant(&h, "comp1", "teambit.envs/envs", json!({ "env": ENV }));
    h.write("comp1/comp1.spec.ts", spec);
    h
}

/// A decorated model, the way typegoose models are: a property decorator reading the `design:type` metadata.
const MODEL: &str = "import { prop } from './prop';\n\nexport class User {\n  @prop()\n  name: string;\n\n  @prop()\n  age: number;\n}\n";
/// `@prop()`: records the property's type from its `design:type` metadata (a minimal Reflect metadata shim, like
/// reflect-metadata's).
const PROP: &str = "const store = new Map<any, Record<string, any>>();\n(Reflect as any).metadata = (key: string, value: any) => (target: any, prop?: string) => {\n  if (key === 'design:type' && prop) store.set(target, { ...(store.get(target) || {}), [prop]: value });\n};\nexport const types = (cls: any) => store.get(cls.prototype) || {};\nexport const prop = () => (_target: any, _key: string) => {};\n";

const PASSING: &str = "import { User } from './model';\nimport { types } from './prop';\n\ndescribe('symphony-node', () => {\n  it('runs in a node environment', () => {\n    expect(typeof window).toBe('undefined');\n  });\n  it('emits decorator metadata', () => {\n    expect(types(User)).toEqual({ name: String, age: Number });\n  });\n});\n";
const FAILING: &str = "describe('symphony-node', () => {\n  it('should fail', () => {\n    expect(false).toBeTruthy();\n  });\n});\n";

#[test]
fn a_passing_spec_passes_on_the_node_env_jest() {
    let h = ws(PASSING);
    h.write("comp1/prop.ts", PROP);
    h.write("comp1/model.ts", MODEL);
    let out = h.bit("test");
    assert!(!out.contains("no tester bitx can run"), "{out}");
    assert!(jest_has(&out, "✓ runs in a node environment"), "{out}");
    assert!(jest_has(&out, "✓ emits decorator metadata"), "{out}");
}

#[test]
fn a_failing_spec_fails() {
    let h = ws(FAILING);
    let out = h.fails("test");
    assert!(jest_has(&out, "✕ should fail"), "{out}");
}

/// An env with no tester bitx can run: its line names the env once (the label), not again in the reason.
#[test]
fn an_env_without_a_tester_is_named_once() {
    const NONE: &str = "teambit.dot-symphony/envs/no-tester";
    let h = ws(PASSING);
    let pkg = "node_modules/@teambit/dot-symphony.envs.no-tester";
    h.write(
        &format!("{pkg}/package.json"),
        &serde_json::to_string_pretty(&json!({
            "name": "@teambit/dot-symphony.envs.no-tester",
            "version": "0.0.1",
            "main": "dist/index.js",
            "componentId": { "scope": "teambit.dot-symphony", "name": "envs/no-tester", "version": "0.0.1" }
        }))
        .unwrap(),
    );
    h.write(&format!("{pkg}/dist/index.js"), "\"use strict\";\nmodule.exports = {};\n");
    add_ext_to_variant(&h, "comp1", "teambit.envs/envs", json!({ "env": NONE }));
    let out = h.run("test").out;
    let line = out.lines().find(|l| l.contains("not run")).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("no tester bitx can run"), "{out}");
    assert_eq!(line.matches(NONE).count(), 1, "{line}");
    // --json: the message names the env, as a consumer reading only it needs (at the version installed: configured
    // without one, the env loads from its package, as in Bit)
    let json = h.run("test --json").out;
    assert!(json.contains(&format!("{NONE}@0.0.1: no tester bitx can run")), "{json}");
}
