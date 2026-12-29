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
/// packages' installs). The component depends on `@ci/shape` (its policy), so the build root has it at its top, as
/// legacy's capsules root has the components' dependencies. Through the workspace's install, that top is outside the
/// build root: not portable.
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
    h.bit("deps set comp1 @ci/shape@1.0.0");
    h.bit("install");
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

/// A workspace component the build doesn't cover (`build comp1`: its dependency comp2 isn't built) resolves inside
/// the build root what it resolves in the workspace, as legacy's capsule of it would: its package's files - which
/// bitx links to the component's sources - are copies there, and it gets its component's own versions (a pin in its
/// dir's node_modules) from the build's store. A link into the workspace had a test that loads the dependency's
/// source (`@remote-scope/comp2/index.js`, what an env's `^@scope/(.*)$ → @scope/$1/index.ts` Jest mapping resolves
/// to) take it, and its imports, from the workspace: a second copy of a package the build's own code loads (two
/// Reacts: "Invalid hook call"); a copy without its own versions loads the root's version instead of its pin (React
/// 18 beside the capsule's 19). The spec checks one instance, of the pinned version.
#[test]
fn a_dependency_outside_the_build_loads_its_packages_from_the_build_root() {
    dependency_outside_the_build(false);
}

/// The same with `nodeLinker: "hoisted"` (an npm-style node_modules of real dirs, no `.pnpm` store to clone), on the
/// root's version (React at the root, as a hoisted workspace has it): the build root links the workspace's packages
/// by their real paths, so the dependency's source in the workspace and the capsule load the same copy.
#[test]
fn a_dependency_outside_the_build_loads_its_packages_from_the_build_root_hoisted() {
    dependency_outside_the_build(true);
}

fn dependency_outside_the_build(hoisted: bool) {
    let h = Helper::new_with_scope(R);
    if hoisted {
        crate::harmony_helpers::set_dependency_resolver(&h, "nodeLinker", json!("hoisted"));
    }
    let reg = h.npm_registry(&["@ci"]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(&h, &Package::new("@ci/single", v).file("index.js", &format!("module.exports = {{ version: '{v}', instance: Symbol('single') }};\n")));
    }
    h.write("comp2/index.js", "const single = require('@ci/single');\nmodule.exports = { single };\n");
    h.write("comp1/index.js", "const { single } = require('@remote-scope/comp2');\nmodule.exports = { single };\n");
    h.write(
        "comp1/comp1.spec.js",
        &format!("const single = require('@ci/single');\nconst fromSource = require('@remote-scope/comp2/index.js');\nconst {{ single: fromDist }} = require('./index');\n\ndescribe('comp1', () => {{\n  it('loads one instance of a package', () => {{\n    expect(single.version).toBe('{}');\n    expect(fromDist).toBe(single);\n    expect(fromSource.single).toBe(single);\n  }});\n}});\n", if hoisted { "1.0.0" } else { "2.0.0" }),
    );
    h.bit("add comp1");
    h.bit("add comp2");
    // the root's version is 1.0.0; both components pin 2.0.0 (isolated layout)
    h.bit("install @ci/single@1.0.0");
    if !hoisted {
        h.bit("deps set comp1 @ci/single@2.0.0");
        h.bit("deps set comp2 @ci/single@2.0.0");
        h.bit("install");
    }
    h.bit("compile");
    let out = h.run("build comp1");
    assert!(out.ok, "{}", out.out);
    assert!(jest_has(&out.out, "✓ loads one instance of a package"), "{}", out.out);
    if hoisted {
        assert!(!h.path("node_modules/.pnpm").exists(), "a hoisted install");
    }
    // the workspace's own package dir keeps its links to the sources
    assert!(fs::symlink_metadata(h.path("node_modules/@remote-scope/comp2/index.js")).unwrap().file_type().is_symlink());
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

/// an env bitx resolves for a component that Bit's runtime can't load (here a workspace env whose code throws, as a
/// package out of date with its dependencies does) stops the build before any task runs: Bit would leave the
/// component on its default env, teambit.harmony/node, and run that env's pipeline on it (its TypeScript compile and
/// type check, where the env has its own compiler) - hundreds of errors from the wrong env, or a wrong build that
/// passes. The error names the env, its components and Bit's reason, and says to run `bitx install`.
#[test]
fn build_fails_on_an_env_bit_cannot_load_naming_it_and_why() {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 1);
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", &format!("{NODE_ENV_EXT}\nthrow new Error('a dependency of the env is missing');\n"));
    h.bit("add node-env");
    set_bitmap_config(&h, "node-env", json!({ "teambit.envs/env": {} }));
    h.bit(&format!("env set comp1 {R}/node-env"));
    h.bit("install");
    let out = h.run("build --dir build");
    assert!(!out.ok, "{}", out.out);
    assert!(out.out.contains(&format!("couldn't load the env {R}/node-env")) && out.out.contains(&format!("{R}/comp1")), "{}", out.out);
    assert!(out.out.contains("a dependency of the env is missing") && out.out.contains("bitx install"), "{}", out.out);
    // nothing ran on comp1 with the default env's pipeline
    assert!(!out.out.contains("of env teambit.harmony/node") && !out.out.contains("TSCompiler"), "{}", out.out);
}

/// An env with its own pipeline and no TypeScript compile or type check in it (as a babel-only env has), a workspace
/// component, builds its components with that pipeline: Bit's runtime loads the env from the workspace (its compiled
/// package), as legacy's build does - never with teambit.harmony/node's, whose TSCompiler type-checks them with
/// another env's tsconfig and types.
#[test]
fn a_workspace_env_builds_its_components_with_its_own_pipeline() {
    let h = Helper::new_with_scope(R);
    h.populate_in(R, 1);
    h.write("own-env/index.ts", "export { OwnPipelineEnv } from './own-env.bit-env';\n");
    h.write("own-env/own-env.bit-env.ts", OWN_PIPELINE_ENV);
    h.bit("add own-env");
    h.bit("env set own-env teambit.envs/env");
    h.bit("install");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/own-env"));
    h.bit("install");
    let out = h.run("build --dir build comp1");
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains(&format!("of env {R}/own-env")) && !out.out.contains("of env teambit.harmony/node"), "{}", out.out);
    // the build's tasks are the env's (and Bit's own): no TypeScript compile. (The env's own compile, as a dependency
    // of the build's, runs before it with the env's env, teambit.envs/env: its lines say `[dependency]`.)
    let tasks: Vec<&str> = out.out.lines().filter(|l| l.starts_with("✔ (") || l.starts_with("✖ (")).collect();
    assert!(tasks.iter().any(|l| l.contains("[Own Env: Transpile]")) && !tasks.iter().any(|l| l.contains("TSCompiler")), "{}", out.out);
}

/// A harmony-style env whose pipeline is one task of its own (no compiler task).
const OWN_PIPELINE_ENV: &str = r#"import * as fs from 'fs';
import * as path from 'path';

class Transpile {
  readonly aspectId = 'remote-scope/own-env';
  readonly name = 'Transpile';
  readonly description = 'stands in for a babel compile';
  async execute(context: any) {
    const componentsResults = context.capsuleNetwork.seedersCapsules.map((c: any) => {
      fs.mkdirSync(path.join(c.path, 'dist'), { recursive: true });
      fs.copyFileSync(path.join(c.path, 'index.js'), path.join(c.path, 'dist', 'index.js'));
      return { component: c.component };
    });
    return { componentsResults };
  }
}

export class OwnPipelineEnv {
  name = 'own-pipeline';
  build() {
    return { compute: () => [new Transpile()] };
  }
}

export default new OwnPipelineEnv();
"#;

/// A package the workspace's root holds at another version than the components declare - here a deprecated, empty
/// stub of an `@types` package the workspace's policy pins at the root, while the env gives its components the real
/// one - is at the components' version in the build root, as legacy's isolator installs its capsules root (the
/// components' dependencies and the workspace's peers, not the workspace's own policy). The workspace's install keeps
/// one version of an `@types` package (the pin), so the build root takes the env's from the registry. With the root's
/// stub, every capsule's TypeScript compile took it as an implicit type library - comp2's too, which doesn't depend on
/// it - and failed on TS2688 ("Cannot find type definition file").
#[test]
fn the_build_root_holds_the_envs_version_of_a_package_not_the_workspace_roots() {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@types"]);
    reg.publish_default_env_types(&h);
    reg.publish(&h, &Package::new("@types/ci-matchers", "5.9.5").manifest(json!({ "types": "index.d.ts" })).file("index.d.ts", "declare const ciMatchers: number;\n"));
    reg.publish(&h, &Package::new("@types/ci-matchers", "6.0.0").manifest(json!({ "deprecated": "a stub: ci-matchers has its own types now" })).file("README.md", "stub\n"));
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", NODE_ENV_EXT);
    h.write("node-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "dev": [{ "name": "@types/ci-matchers", "version": "5.9.5", "hidden": true, "force": true }] } })).unwrap());
    h.bit("add node-env");
    set_bitmap_config(&h, "node-env", json!({ "teambit.envs/env": {} }));
    h.write("comp1/index.ts", "export const one = 1;\n");
    h.write("comp2/index.ts", "export const two = 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit(&format!("env set comp1 {R}/node-env"));
    // the workspace's policy pins the stub at its root
    h.bit("install @types/ci-matchers@6.0.0");
    assert_eq!(package_version(&h.path("node_modules/@types/ci-matchers")), "6.0.0");
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("TS2688"), "{}", out.out);
    assert_eq!(package_version(&capsules_root(&h).join("node_modules/@types/ci-matchers")), "5.9.5");
}

/// The capsules root as legacy's isolator lays it out (the version most of the components' ranges agree on, legacy's
/// dedupeDependencies), and each capsule its own declared version: eight components declare `@types/ci-matchers` as
/// 6.0.0 (three), ^6.0.0, 5.9.5, ^5.9.5 (two) and ~5.9.5, and the workspace's policy pins 6.0.0. Legacy's root takes
/// 5.9.5 - the four 5.x ranges intersect there and outcount the most common exact version (6.0.0, three) - though the
/// workspace's install has only 6.0.0 (one `@types` version per workspace): the build root fetches 5.9.5. The
/// components on 6.x get 6.0.0 in their own capsule.
#[test]
fn the_build_root_dedupes_the_components_ranges_as_legacy() {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@types"]);
    reg.publish_default_env_types(&h);
    for (v, name) in [("5.9.5", "ciMatchersFive"), ("6.0.0", "ciMatchersSix")] {
        reg.publish(&h, &Package::new("@types/ci-matchers", v).manifest(json!({ "types": "index.d.ts" })).file("index.d.ts", &format!("declare const {name}: number;\n")));
    }
    let specs = ["6.0.0", "6.0.0", "6.0.0", "^6.0.0", "5.9.5", "^5.9.5", "^5.9.5", "~5.9.5"];
    for (i, _) in specs.iter().enumerate() {
        h.write(&format!("c{}/index.ts", i + 1), &format!("export const n{} = {};\n", i + 1, i + 1));
        h.bit(&format!("add c{}", i + 1));
    }
    h.bit("install @types/ci-matchers@6.0.0");
    for (i, spec) in specs.iter().enumerate() {
        h.bit(&format!("deps set c{} @types/ci-matchers@{spec}", i + 1));
    }
    h.bit("install");
    let out = h.run("build --dir build");
    assert!(out.ok, "{}", out.out);
    let root = capsules_root(&h);
    assert_eq!(package_version(&root.join("node_modules/@types/ci-matchers")), "5.9.5");
    // a capsule on 6.x: its own 6.0.0; one on 5.x: the root's
    assert_eq!(package_version(&root.join("c1/node_modules/@types/ci-matchers")), "6.0.0");
    assert_eq!(package_version(&root.join("c4/node_modules/@types/ci-matchers")), "6.0.0");
    assert!(!root.join("c6/node_modules/@types/ci-matchers").exists());
}

/// Components' dependencies on components outside the workspace are packages of the capsules root, as legacy's
/// isolator installs them: a workspace env whose code imports an external env package (`@ci/envs.base`, a component's
/// package: its package.json names its componentId) and a component importing an exported component it doesn't have
/// in the workspace (`@ci/ui.button`). Without them every capsule's TypeScript compile fails on TS2307. The versions'
/// pipeline (`snap --build`, as CI's merge builds) lays out its capsules root the same way.
/// (comp1 stays on the default env: the env can't load here - `an_env_whose_component_dependency_bit_cannot_fetch_fails_the_build`)
#[test]
fn the_build_root_has_the_components_external_component_packages() {
    let h = workspace_with_external_component_packages(false);
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("TS2307"), "{}", out.out);
    let root = capsules_root(&h);
    for p in ["@ci/envs.base", "@ci/ui.button"] {
        assert_eq!(package_version(&root.join("node_modules").join(p)), "1.0.0", "{p}");
    }
    let out = h.run("snap --build -m first");
    assert!(out.ok && !out.out.contains("TS2307"), "{}", out.out);
    // (the versions are kept once their build passes: announced as pending, before it runs)
    assert!(out.out.contains("kept once the build passes"), "{}", out.out);
}

/// A workspace env importing `@ci/envs.base` (a component package) and comp1 importing `@ci/ui.button`, both
/// installed from the registry; the scopes of their components don't exist. `env_on_comp1`: comp1 on the env.
fn workspace_with_external_component_packages(env_on_comp1: bool) -> Helper {
    let h = Helper::new_with_scope(R);
    let reg = h.npm_registry(&["@ci", "@types"]);
    reg.publish_default_env_types(&h);
    let component = |name: &str, scope: &str, comp: &str, js: &str, dts: &str| {
        Package::new(name, "1.0.0").manifest(json!({ "types": "index.d.ts", "componentId": { "scope": scope, "name": comp, "version": "1.0.0" } })).file("index.js", js).file("index.d.ts", dts)
    };
    reg.publish(&h, &component("@ci/envs.base", "ci.envs", "base", "exports.baseName = 'base';\n", "export declare const baseName: string;\n"));
    reg.publish(&h, &component("@ci/ui.button", "ci.ui", "button", "exports.button = () => 'button';\n", "export declare function button(): string;\n"));
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", NODE_ENV_EXT);
    h.write("node-env/base.ts", "import { baseName } from '@ci/envs.base';\n\nexport const envBase: string = baseName;\n");
    h.bit("add node-env");
    set_bitmap_config(&h, "node-env", json!({ "teambit.envs/env": {} }));
    h.write("comp1/index.ts", "import { button } from '@ci/ui.button';\n\nexport const label: string = button();\n");
    h.bit("add comp1");
    if env_on_comp1 {
        h.bit(&format!("env set comp1 {R}/node-env"));
    }
    h.bit("install @ci/envs.base@1.0.0 @ci/ui.button@1.0.0");
    h
}

/// A workspace env that imports a component package whose component Bit's runtime can't fetch (here its scope
/// doesn't exist; a scope it can't reach, or a version that was never exported, alike): Bit loads a workspace env
/// after building its graph, which imports the objects of the components it depends on, and the failed import left
/// the env unloaded without a word - its components built with teambit.harmony/node's pipeline. The build stops,
/// naming the env and the import that failed.
#[test]
fn an_env_whose_component_dependency_bit_cannot_fetch_fails_the_build() {
    let h = workspace_with_external_component_packages(true);
    let out = h.run("build --dir build");
    assert!(!out.ok, "{}", out.out);
    assert!(out.out.contains(&format!("couldn't load the env {R}/node-env")) && out.out.contains("ci.envs/base"), "{}", out.out);
    assert!(!out.out.contains("of env teambit.harmony/node"), "{}", out.out);
}

/// The workspace's capsules root (not the preview bundle's dir beside it).
fn capsules_root(h: &Helper) -> std::path::PathBuf {
    let capsules = ["home/Library/Caches", "home/AppData/Local"].iter().map(|b| h.root.join(b).join("bitx/capsules")).find(|d| d.is_dir()).expect("no capsules root");
    fs::read_dir(&capsules).unwrap().flatten().map(|e| e.path()).find(|p| p.is_dir() && !p.file_name().unwrap().to_string_lossy().contains('.')).unwrap()
}

/// A package dir's version (its package.json's), through links.
fn package_version(dir: &std::path::Path) -> String {
    let pj = dir.join("package.json");
    serde_json::from_str::<Value>(&fs::read_to_string(&pj).unwrap_or_else(|e| panic!("{}: {e}", pj.display()))).unwrap()["version"].as_str().unwrap().to_string()
}

/// An exported, unmodified dependency the build doesn't cover is its published package in the build root, as legacy's
/// isolator installs it from the registry: its dist and declarations as its env built them. The workspace's copy holds
/// bitx's workspace compile, without declarations: through a `types` entry at dist/*.d.ts (an `exports` `types`
/// condition), a dependent's type-check missed the dependency's type-only exports.
#[test]
fn a_published_dependency_outside_the_build_brings_its_declarations() {
    let h = Helper::with_remote(R);
    h.write("comp2/src/shape.ts", "export type Shape = 'round' | 'square';\n\nexport const SHAPES: readonly Shape[] = ['round', 'square'];\n");
    h.write("comp2/src/index.ts", "export type { Shape } from './shape';\nexport { SHAPES } from './shape';\n");
    h.bit("add comp2 --main src/index.ts");
    set_bitmap_config(&h, "comp2", json!({ "teambit.pkg/pkg": { "packageJson": { "types": "dist/src/index.d.ts", "exports": { ".": { "types": "./dist/src/index.d.ts", "default": "./dist/src/index.js" } } } } }));
    h.bit("install");
    // tagged (a file scope's tag builds it: its package with the env's declarations), exported
    h.bit("tag comp2");
    h.bit("export");
    h.write("comp1/index.ts", "import type { Shape } from '@remote-scope/comp2';\nimport { SHAPES } from '@remote-scope/comp2';\n\nexport const first: Shape = SHAPES[0];\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("compile");
    // the workspace's copy of comp2 has no declarations: what the build root got before
    let _ = fs::remove_file(h.path("node_modules/@remote-scope/comp2/dist/src/index.d.ts"));
    let _ = fs::remove_file(h.path("node_modules/@remote-scope/comp2/dist/src/shape.d.ts"));
    let out = h.run("build comp1");
    assert!(out.ok && !out.out.contains("TS2305") && !out.out.contains("TS7016"), "{}", out.out);
}

/// The packages taken from the registry are dependency-closed, as legacy's enforceDependencyClosedPackageSet keeps
/// them: comp3 is published and unmodified, but it depends on comp2, which is modified (the workspace's copy) - so comp3
/// stays the workspace's copy too, rather than a package that would load another comp2.
#[test]
fn a_published_dependency_reaching_a_workspace_copy_stays_a_workspace_copy() {
    let h = Helper::with_remote(R);
    h.write("comp2/index.ts", "export const two = 2;\n");
    h.write("comp3/index.ts", "import { two } from '@remote-scope/comp2';\n\nexport const three = two + 1;\n");
    h.bit("add comp2");
    h.bit("add comp3");
    h.bit("install");
    h.bit("tag");
    h.bit("export");
    h.write("comp2/index.ts", "export const two = 2;\nexport const alsoTwo = 2;\n");
    h.write("comp1/index.ts", "import { three } from '@remote-scope/comp3';\n\nexport const four = three + 1;\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("compile");
    let out = h.run("build comp1 --log");
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains("@remote-scope/comp3 depends on a component the build builds or takes from the workspace"), "{}", out.out);
    assert!(!out.out.contains("@remote-scope/comp2@0.0.1 as its published package"), "{}", out.out);
}

/// comp2, never exported, with a type-only export comp1 uses and a test that leaves a marker when it runs. Its
/// workspace copy as an env pointing `types` at its dist leaves it: declarations from the workspace compile that lack
/// the type-only export, which a dependent reading that copy misses (TS2724). Returns the marker's path.
fn an_unexported_dependency_with_dist_types(h: &Helper, shape: &str, env: Option<&str>) -> std::path::PathBuf {
    let marker = h.root.join("comp2-tests-ran");
    h.write("comp2/src/shape.ts", shape);
    h.write("comp2/src/index.ts", "export type { Shape } from './shape';\nexport { SHAPES } from './shape';\n");
    h.write(
        "comp2/src/shape.spec.ts",
        &format!("import {{ writeFileSync }} from 'fs';\n\nit('runs only when comp2 is built', () => {{\n  writeFileSync({:?}, 'ran');\n}});\n", marker.to_string_lossy()),
    );
    h.bit("add comp2 --main src/index.ts");
    set_bitmap_config(h, "comp2", json!({ "teambit.pkg/pkg": { "packageJson": { "types": "dist/src/index.d.ts", "exports": { ".": { "types": "./dist/src/index.d.ts", "default": "./dist/src/index.js" } } } } }));
    if let Some(env) = env {
        h.bit(&format!("env set comp2 {env}"));
    }
    h.write("comp1/index.ts", "import type { Shape } from '@remote-scope/comp2';\nimport { SHAPES } from '@remote-scope/comp2';\n\nexport const first: Shape = SHAPES[0];\n");
    h.bit("add comp1");
    h.bit("install");
    h.bit("compile");
    let link = "node_modules/@remote-scope/comp2";
    let mut pj: Value = serde_json::from_str(&fs::read_to_string(h.path(&format!("{link}/package.json"))).unwrap()).unwrap();
    pj["types"] = json!("dist/src/index.d.ts");
    h.write(&format!("{link}/package.json"), &serde_json::to_string_pretty(&pj).unwrap());
    h.write(&format!("{link}/dist/src/index.d.ts"), "export { SHAPES } from './shape';\n");
    h.write(&format!("{link}/dist/src/shape.d.ts"), "export declare const SHAPES: readonly string[];\n");
    marker
}

/// A dependency outside a partial build that has no published package (never exported; the same for a registry the
/// build can't reach) is compiled with its own env's compiler before the build's compile, as legacy's compiler task
/// compiles its dependency capsules: its declarations exist when comp1 type-checks against them (before, its
/// workspace copy had none: TS2305 on the type-only export). Only its compile runs - not its tests, nor any other
/// task - and it isn't one of the build's components.
#[test]
fn an_unexported_dependency_outside_the_build_is_compiled_for_its_declarations() {
    let h = Helper::with_remote(R);
    let marker = an_unexported_dependency_with_dist_types(&h, "export type Shape = 'round' | 'square';\n\nexport const SHAPES: readonly Shape[] = ['round', 'square'];\n", None);
    let out = h.run("build comp1");
    assert!(out.ok && !out.out.contains("TS2305") && !out.out.contains("TS2724"), "{}", out.out);
    assert!(out.out.contains("✓ 1 component ·"), "{}", out.out);
    assert!(!out.out.contains("note:"), "{}", out.out);
    assert!(!marker.exists(), "comp2's tests ran:\n{}", out.out);
    // (its compile, as legacy's `[dependency]` task, and nothing else)
    let dependency: Vec<&str> = out.out.lines().filter(|l| l.starts_with("[dependency]") && l.contains("] ") && l.contains(": ")).collect();
    assert!(dependency.iter().any(|l| l.contains("Compiler")), "{}", out.out);
    assert!(!dependency.iter().any(|l| ["Tester", "Linter", "Preview", "Pkg", "Schema"].iter().any(|t| l.contains(&format!("[{t}")))), "{}", out.out);
    // its declarations written in the build root's copy, never into the workspace's
    assert!(!fs::read_to_string(h.path("node_modules/@remote-scope/comp2/dist/src/index.d.ts")).unwrap().contains("Shape"));
    // a full build is the same as ever: both components built, nothing compiled on the side
    let full = h.run("build");
    assert!(full.ok && full.out.contains("✓ 2 components ·") && !full.out.contains("[dependency]"), "{}", full.out);
}

/// The dependency's own compile fails: as legacy's compiler task on its dependency capsule, the build's compile task
/// fails with the error on the dependency, the tasks after it are skipped and the build fails. comp1 is still compiled
/// (against what the dependency has), and the dependency's tests never run.
#[test]
fn a_dependency_outside_the_build_that_fails_to_compile_fails_the_build() {
    let h = Helper::with_remote(R);
    let marker = an_unexported_dependency_with_dist_types(&h, "export type Shape = 'round' | 'square';\n\nexport const SHAPES: readonly Shape[] = ['round', 'square'];\n\nexport const size: number = 'large';\n", None);
    let out = h.run("build comp1");
    assert!(!out.ok, "{}", out.out);
    assert!(out.out.contains("TS2322") && out.out.contains("remote-scope/comp2"), "{}", out.out);
    // (one failure line, as legacy's: the build's compile task of comp2's env failed - no `[dependency]` mark, no success)
    assert!(out.out.contains("env: teambit.harmony/node, task \"teambit.compilation/compiler:TSCompiler\" has failed"), "{}", out.out);
    assert!(!out.out.contains("✖ [dependency]") && !out.out.contains("[Compiler: TSCompiler] Completed successfully"), "{}", out.out);
    assert!(out.out.contains("has skipped due to \"teambit.compilation/compiler:TSCompiler\" failure"), "{}", out.out);
    assert!(!out.out.contains("TS2724") && !out.out.contains("TS2305"), "{}", out.out);
    assert!(!marker.exists(), "comp2's tests ran:\n{}", out.out);
}

/// `--log` takes a log level only, as legacy's logger reads it: `bitx build --log comp1` builds comp1 alone, with the
/// log on (legacy's argument parser takes comp1 for the level and builds the default selection).
#[test]
fn build_log_before_an_id_builds_only_that_id() {
    let h = Helper::new_with_scope(R);
    h.write("comp1/index.ts", "export const one = 1;\n");
    h.write("comp2/index.ts", "export const two = 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install");
    let out = h.run("build --log comp1 --tasks teambit.compilation/compiler");
    assert!(out.ok && out.out.contains("build ·  1 component,") && out.out.contains("started a new command"), "{}", out.out);
    let level = h.run("build --log error comp2 --tasks teambit.compilation/compiler");
    assert!(level.ok && level.out.contains("build ·  1 component,"), "{}", level.out);
}

/// The dependency's env has no component in the build (legacy's `[dependency]` env): its failed compile is that env's
/// compile task in the build, marked `[dependency]`, and the build fails as legacy's does - the tasks after it skipped.
#[test]
fn a_dependency_of_another_env_that_fails_to_compile_fails_the_build() {
    let h = Helper::with_remote(R);
    let marker = an_unexported_dependency_with_dist_types(&h, "export type Shape = 'round' | 'square';\n\nexport const SHAPES: readonly Shape[] = ['round', 'square'];\n\nexport const size: number = 'large';\n", Some("teambit.harmony/aspect"));
    let out = h.run("build comp1");
    assert!(!out.ok, "{}", out.out);
    assert!(out.out.contains("TS2322") && out.out.contains("remote-scope/comp2"), "{}", out.out);
    assert!(out.out.contains("✖ [dependency] env: teambit.harmony/aspect, task \"teambit.compilation/compiler:"), "{}", out.out);
    assert!(out.out.contains("has skipped due to \"teambit.compilation/compiler:"), "{}", out.out);
    assert!(!marker.exists(), "comp2's tests ran:\n{}", out.out);
}
