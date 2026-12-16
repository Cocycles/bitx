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
