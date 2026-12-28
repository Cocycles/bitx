//! One copy of each type library per compile in `bitx build`: an `@types` package the capsules root and a component's
//! own `node_modules` give, and the packages the component's compile reaches (a UI library peering on it, bound by the
//! workspace's install to one copy of it), all agree - as legacy's isolated install binds every package's peers to the
//! one copy its capsule resolves. Two copies of one type library in a program fail its compile on types that are the
//! same by name only (TS2786 "'X' cannot be used as a JSX component", "Type 'Element' is not assignable to type
//! 'ReactNode'" in the dependencies' sources) - here TS2741 on a branded `Element` (a `unique symbol` per copy).

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote-scope";

/// `@types/ci-react` 17.0.0, 18.0.0 and 19.0.0 (each copy's `Element` branded by its own `unique symbol`: two copies don't
/// type-check together; 18's `Only18` an API 19 doesn't have); `@ci/ui` 1.0.0 and 2.0.0, a UI library whose `ui()`
/// returns `ci-react`'s `Element`, peering on it; `@ci/ui3`, the same finding `ci-react` up the dirs; `@ci/self`, the
/// same importing itself by name, re-exported by `@ci/wrap`; and `@ci/tool`, whose code uses `@ci/ui` but whose
/// declarations don't.
fn registry(h: &Helper) {
    let reg = h.npm_registry(&["@types", "@ci"]);
    reg.publish_default_env_types(h);
    for v in ["17.0.0", "18.0.0", "19.0.0"] {
        let major = v.split('.').next().unwrap();
        let only = if major == "18" { "export interface Only18 {\n  readonly only: 18;\n}\n" } else { "" };
        reg.publish(
            h,
            &Package::new("@types/ci-react", v)
                .manifest(json!({ "types": "index.d.ts" }))
                .file("index.d.ts", &format!("declare const brand: unique symbol;\nexport interface Element {{\n  readonly [brand]: {major};\n}}\nexport declare function element(): Element;\n{only}")),
        );
    }
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(
            h,
            &Package::new("@ci/ui", v)
                .manifest(json!({ "types": "index.d.ts", "peerDependencies": { "@types/ci-react": "*" } }))
                .file("index.d.ts", "import type { Element } from 'ci-react';\nexport declare function ui(): Element;\n")
                .file("index.js", "exports.ui = () => ({});\n"),
        );
    }
    // (its declarations import `ci-react` without depending or peering on it: TypeScript finds it up the dirs)
    reg.publish(
        h,
        &Package::new("@ci/ui3", "1.0.0")
            .manifest(json!({ "types": "index.d.ts" }))
            .file("index.d.ts", "import type { Element } from 'ci-react';\nexport declare function ui(): Element;\n")
            .file("index.js", "exports.ui = () => ({});\n"),
    );
    // (`@ci/self`'s code imports itself by name, as a package's compositions or dist can; its declarations find
    // `ci-react` up the dirs, as `@ci/ui3`'s. `@ci/wrap` re-exports it: `@ci/self` is no root package)
    reg.publish(
        h,
        &Package::new("@ci/self", "1.0.0")
            .manifest(json!({ "types": "index.d.ts" }))
            .file("index.d.ts", "import type { Element } from 'ci-react';\nexport declare function self(): Element;\n")
            .file("index.js", "exports.self = () => require('@ci/self/impl').impl();\n")
            .file("impl.js", "exports.impl = () => ({ from: 'impl' });\n"),
    );
    reg.publish(
        h,
        &Package::new("@ci/wrap", "1.0.0")
            .manifest(json!({ "types": "index.d.ts", "dependencies": { "@ci/self": "1.0.0" } }))
            .file("index.d.ts", "export { self } from '@ci/self';\n")
            .file("index.js", "exports.self = require('@ci/self').self;\n"),
    );
    reg.publish(
        h,
        &Package::new("@ci/tool", "1.0.0")
            .manifest(json!({ "types": "index.d.ts", "dependencies": { "@ci/ui": "1.0.0" } }))
            .file("index.d.ts", "export declare function tool(): number;\n")
            .file("index.js", "const { ui } = require('@ci/ui');\nexports.tool = () => (ui(), 1);\n"),
    );
    h.keep(reg);
}

/// comp2 re-exports `@ci/ui`'s `ui`; comp1 takes its `Element` as `ci-react`'s (`extra`: more of comp1's code). The
/// workspace's root has `@types/ci-react` 19.0.0 and `@ci/ui` bound to it.
fn components(h: &Helper, extra: &str) {
    h.write("comp2/index.ts", "export { ui } from '@ci/ui';\n");
    h.write("comp1/index.ts", &format!("import type {{ Element }} from 'ci-react';\nimport {{ ui }} from '@{R}/comp2';\n{extra}\nexport const e: Element = ui();\n"));
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install @types/ci-react@19.0.0 @ci/ui@1.0.0");
}

/// `bitx build` of every component and of comp1 alone (comp2 outside the build, compiled for it): both type-check,
/// each output returned. (An `unloadable_env`'s components build with teambit.harmony/node: BITX_BUILD_ENV_FALLBACK.)
fn builds(h: &Helper) -> Vec<String> {
    h.bit("compile");
    ["build --dir build", "build comp1"]
        .iter()
        .map(|line| {
            let out = h.run_with(line, &[FALLBACK]);
            assert!(out.ok && !out.out.contains("error TS"), "{line}:\n{}", out.out);
            out.out
        })
        .collect()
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

/// A build that goes on with teambit.harmony/node for the components of an env Bit can't load, as legacy's does
/// (bitx stops by default).
const FALLBACK: (&str, &str) = ("BITX_BUILD_ENV_FALLBACK", "1");

/// An env at `dir` composing Bit's node env whose policy gives its components `@types/ci-react` at `types` (as a
/// React env's policy gives `@types/react`), and which Bit can't load: its components build with
/// teambit.harmony/node, and the workspace's install doesn't apply its policy.
fn unloadable_env(h: &Helper, dir: &str, types: &str) {
    h.write(&format!("{dir}/index.ts"), NODE_ENV_INDEX);
    h.write(&format!("{dir}/node-env.extension.ts"), &format!("{NODE_ENV_EXT}\nthrow new Error('a dependency of the env is missing');\n"));
    h.write(&format!("{dir}/env.jsonc"), &serde_json::to_string_pretty(&json!({ "policy": { "dev": [{ "name": "@types/ci-react", "version": types, "hidden": true, "force": true }] } })).unwrap());
    h.bit(&format!("add {dir}"));
    let mut bitmap = h.bitmap();
    let key = bitmap.as_object().unwrap().keys().find(|k| k.ends_with(dir)).unwrap().clone();
    bitmap[&key]["config"] = json!({ "teambit.envs/env": {} });
    h.write(".bitmap", &serde_json::to_string_pretty(&bitmap).unwrap());
}

/// The components' env gives them `@types/ci-react` 18.0.0 (as a React env's policy gives `@types/react`) and Bit
/// can't load it (they build with teambit.harmony/node); the workspace's install keeps its root's 19.0.0, `@ci/ui`
/// bound to it. The build's components' versions dedupe to 18.0.0, which the build root fetches for its top - beside
/// the root's `@ci/ui`, bound to 19.0.0, which comp1 reaches through comp2: two copies in comp1's compile (TS2741).
/// With no copy of `@ci/ui` bound to 18.0.0 in the workspace, the build root makes one, as legacy's install binds
/// `@ci/ui`'s peer to the capsules root's `@types/ci-react`.
#[test]
fn the_build_root_binds_the_packages_it_holds_to_its_type_library() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    unloadable_env(&h, "node-env", "18.0.0");
    components(&h, "");
    h.bit(&format!("env set comp1 {R}/node-env"));
    h.bit(&format!("env set comp2 {R}/node-env"));
    h.bit("install");
    for out in builds(&h) {
        assert!(!out.contains(" ⚠ the build's components' versions of @types/ci-react"), "{out}");
    }
    let root = capsules_root(&h).join("node_modules");
    assert_eq!(package_version(&root.join("@types/ci-react")), "18.0.0");
    assert_eq!(bound_types(&root.join("@ci/ui")), real(&root.join("@types/ci-react")));
}

/// comp1 declares `@types/ci-react` 18.0.0 and imports `@ci/ui` itself too, so the workspace's install gives it its
/// own `@ci/ui` bound to 18.0.0. The build root takes 18.0.0 (the build's components' versions) and, for its `@ci/ui`,
/// that copy - as legacy's install binds the capsules root's `@ci/ui` to its `@types/ci-react` - so comp2's `ui`
/// (the root's `@ci/ui`) and comp1's agree.
#[test]
fn a_package_at_the_build_root_is_bound_to_the_roots_type_library() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    components(&h, "import { ui as direct } from '@ci/ui';\n\nexport const d: Element = direct();");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("install");
    builds(&h);
    let root = capsules_root(&h).join("node_modules");
    assert_eq!(package_version(&root.join("@types/ci-react")), "18.0.0");
    assert_eq!(bound_types(&root.join("@ci/ui")), real(&root.join("@types/ci-react")));
}

/// comp1 declares `@types/ci-react` 18.0.0 (the install gives it its own copy; the root has 19.0.0) and imports
/// comp2, which resolves the root's `@ci/ui`, bound to 19.0.0. As legacy's capsules root, the build root takes 18.0.0
/// and a `@ci/ui` bound to it: one copy, the one comp1 declares.
#[test]
fn a_declared_type_library_is_the_one_the_packages_its_compile_reaches_are_bound_to() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    components(&h, "");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("install");
    assert_eq!(package_version(&h.path(&format!("node_modules/@{R}/comp1/node_modules/@types/ci-react"))), "18.0.0");
    for out in builds(&h) {
        assert!(!out.contains(" ⚠ "), "{out}");
    }
    let root = capsules_root(&h).join("node_modules");
    assert_eq!(package_version(&root.join("@types/ci-react")), "18.0.0");
    assert_eq!(bound_types(&root.join("@ci/ui")), real(&root.join("@types/ci-react")));
}

/// comp1 has a link to `@types/ci-react` 18.0.0 the install left it, at no version it declares now, while comp2, which
/// it imports, resolves the root's `@ci/ui`, bound to the root's 19.0.0. Legacy's capsule wouldn't have the link:
/// comp1 builds with the root's 19.0.0, and the build says so.
#[test]
fn a_type_library_link_a_component_no_longer_declares_gives_way_to_the_roots() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    components(&h, "");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("install");
    h.bit("deps remove comp1 @types/ci-react");
    assert_eq!(package_version(&h.path(&format!("node_modules/@{R}/comp1/node_modules/@types/ci-react"))), "18.0.0");
    for out in builds(&h) {
        assert!(out.contains(&format!("@{R}/comp1 builds with the build root's @types/ci-react@19.0.0, not the 18.0.0 the install left it")), "{out}");
    }
    assert!(!capsules_root(&h).join("comp1/node_modules/@types/ci-react").exists());
}

/// comp1 declares `@types/ci-react` 18.0.0 and uses its 18-only API; comp2, which it imports, re-exports `@ci/tool`,
/// whose code uses `@ci/ui` (bound to the root's 19.0.0) but whose declarations don't. No compile reaches `@ci/ui`'s
/// types: the build root takes 18.0.0, without a warning, and keeps the workspace's `@ci/tool`.
#[test]
fn a_dependency_only_a_packages_code_uses_doesnt_hold_the_build_roots_type_library() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    h.write("comp2/index.ts", "export { tool } from '@ci/tool';\n");
    h.write("comp1/index.ts", &format!("import type {{ Only18 }} from 'ci-react';\nimport {{ tool }} from '@{R}/comp2';\n\nexport const only: Only18 = {{ only: 18 }};\nexport const n: number = tool();\n"));
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("install @types/ci-react@19.0.0 @ci/tool@1.0.0");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("install");
    for out in builds(&h) {
        assert!(!out.contains(" ⚠ "), "{out}");
    }
    let root = capsules_root(&h).join("node_modules");
    assert_eq!(package_version(&root.join("@types/ci-react")), "18.0.0");
    assert!(made_node(&real(&root.join("@ci/tool"))).is_none());
}

/// comp3 pins `@ci/ui` 2.0.0 - its own copy, bound by the install to the workspace root's `@types/ci-react` 19.0.0 -
/// while comp1's 18.0.0 is the build root's. comp1 takes comp3's `ui()` as its `Element`: comp3's `@ci/ui` is bound to
/// the build root's 18.0.0, as legacy's install of comp3's capsule binds it.
#[test]
fn a_components_own_package_is_bound_to_the_type_library_it_builds_with() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    h.write("comp3/index.ts", "import { ui } from '@ci/ui';\n\nexport const made: ReturnType<typeof ui> = ui();\n");
    h.write("comp1/index.ts", &format!("import type {{ Element }} from 'ci-react';\nimport {{ made }} from '@{R}/comp3';\n\nexport const e: Element = made;\n"));
    h.bit("add comp1");
    h.bit("add comp3");
    h.bit("install @types/ci-react@19.0.0 @ci/ui@1.0.0");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("deps set comp3 @ci/ui@2.0.0");
    h.bit("install");
    assert_eq!(package_version(&h.path(&format!("node_modules/@{R}/comp3/node_modules/@ci/ui"))), "2.0.0");
    builds(&h);
    let root = capsules_root(&h);
    assert_eq!(package_version(&root.join("node_modules/@types/ci-react")), "18.0.0");
    // (comp3's capsule; when only comp1 is built, its copy beside the capsules)
    let own = [root.join("comp3/node_modules/@ci/ui"), root.join(format!(".bitx-deps/@{R}/comp3/node_modules/@ci/ui"))].into_iter().find(|p| p.exists()).expect("comp3's own @ci/ui");
    assert_eq!(package_version(&own), "2.0.0");
    assert_eq!(bound_types(&own), real(&root.join("node_modules/@types/ci-react")));
}

/// `@ci/ui3`'s declarations import `ci-react` without depending or peering on it (TypeScript finds the root's, up the
/// dirs). comp1 declares `@types/ci-react` 18.0.0 - its own copy - while comp2 and comp3 keep the root at 19.0.0:
/// comp1's `@ci/ui3` is a copy with 18.0.0 beside it, so its compile has one copy.
#[test]
fn a_package_finding_its_type_library_up_the_dirs_gets_the_components_copy() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    h.write("comp1/index.ts", "import type { Element } from 'ci-react';\nimport { ui } from '@ci/ui3';\n\nexport const e: Element = ui();\n");
    for c in ["comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), "import type { Element } from 'ci-react';\n\nexport type E = Element;\n");
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install @types/ci-react@19.0.0 @ci/ui3@1.0.0");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("deps set comp2 @types/ci-react@19.0.0");
    h.bit("deps set comp3 @types/ci-react@19.0.0");
    h.bit("install");
    h.bit("compile");
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("error TS"), "{}", out.out);
    let root = capsules_root(&h);
    assert_eq!(package_version(&root.join("node_modules/@types/ci-react")), "19.0.0");
    let own = root.join("comp1/node_modules/@ci/ui3");
    assert_eq!(package_version(&bound_types(&own)), "18.0.0");
}

/// comp1 (18.0.0) and comp4 (17.0.0) each get a copy of `@ci/ui3` bound to their type library, while comp2 and comp3
/// keep the root at 19.0.0 - two copies of one package the build made. Jest's haste map (its rootDir is the capsules
/// root) takes every package.json outside a `node_modules` as a package by its name: with the copies in
/// `.bitx-packages/<variant>/package.json` (0.1.0-beta.4), `@ci/ui3` had two, and comp1's spec importing it failed
/// ("looked up in the Haste module map … several different files"). As peer variants in the build store
/// (`node_modules/.pnpm/@ci+ui3@1.0.0_@types+ci-react@18.0.0/node_modules/@ci/ui3`, as pnpm names them), the haste
/// map leaves them out, as an install's packages.
#[test]
fn jest_runs_beside_two_copies_of_a_package_the_build_root_made() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    for c in ["comp1", "comp4"] {
        h.write(&format!("{c}/index.ts"), "import type { Element } from 'ci-react';\nimport { ui } from '@ci/ui3';\n\nexport const e: Element = ui();\n");
    }
    h.write("comp1/comp1.spec.ts", &format!("{JEST_GLOBALS}import {{ ui }} from '@ci/ui3';\n\ndescribe('comp1', () => {{\n  it('loads its copy of a package', () => {{\n    expect(typeof ui).toBe('function');\n  }});\n}});\n"));
    for c in ["comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), "import type { Element } from 'ci-react';\n\nexport type E = Element;\n");
    }
    for c in ["comp1", "comp2", "comp3", "comp4"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install @types/ci-react@19.0.0 @ci/ui3@1.0.0");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("deps set comp2 @types/ci-react@19.0.0");
    h.bit("deps set comp3 @types/ci-react@19.0.0");
    h.bit("deps set comp4 @types/ci-react@17.0.0");
    h.bit("install");
    h.bit("compile");
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("error TS") && !out.out.contains("Haste module map"), "{}", out.out);
    assert!(jest_has(&out.out, "✓ loads its copy of a package"), "{}", out.out);
    let root = capsules_root(&h);
    let copies: Vec<PathBuf> = ["comp1", "comp4"].iter().map(|c| real(&root.join(format!("{c}/node_modules/@ci/ui3")))).collect();
    assert_ne!(copies[0], copies[1], "a copy for each binding");
    for (copy, types) in copies.iter().zip(["18.0.0", "17.0.0"]) {
        assert_eq!(made_node(copy).as_deref(), Some(format!("@ci+ui3@1.0.0_@types+ci-react@{types}").as_str()), "a peer variant the build made: {}", copy.display());
        assert!(copy.starts_with(real(&root.join("node_modules/.pnpm"))), "in the build store: {}", copy.display());
        assert_eq!(package_version(&bound_types(copy)), types);
    }
    assert!(!root.join(".bitx-packages").exists());
}

/// comp1 declares `@types/ci-react` 18.0.0 while comp2 and comp3 keep the root at 19.0.0; comp1 uses `@ci/wrap`, whose
/// `@ci/self` finds `ci-react` up the dirs: the build root makes comp1 copies of both, bound to 18.0.0. `@ci/self`'s
/// code imports itself by name (as a component's composition imports its own package): a copy in
/// `.bitx-packages/<variant>/` (0.1.0-beta.4) had no `node_modules/@ci/self` up its dirs ("Cannot find module
/// '@ci/self/impl'" in comp1's spec; "Can't resolve" in a preview's bundle, which resolves the same way). As a peer
/// variant in the build store (`.pnpm/<variant>/node_modules/@ci/self`), it finds itself, as in an install; `@ci/wrap`'s
/// variant is named by its rebound dependency's, nested, as pnpm names a transitive peer.
#[test]
fn a_copy_the_build_root_made_imports_itself_by_name() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    h.write("comp1/index.ts", "import type { Element } from 'ci-react';\nimport { self } from '@ci/wrap';\n\nexport const e: Element = self();\n");
    h.write("comp1/comp1.spec.ts", &format!("{JEST_GLOBALS}import {{ self }} from '@ci/wrap';\n\ndescribe('comp1', () => {{\n  it('loads a package importing itself', () => {{\n    expect(self()).toEqual({{ from: 'impl' }});\n  }});\n}});\n"));
    for c in ["comp2", "comp3"] {
        h.write(&format!("{c}/index.ts"), "import type { Element } from 'ci-react';\n\nexport type E = Element;\n");
    }
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install @types/ci-react@19.0.0 @ci/wrap@1.0.0");
    h.bit("deps set comp1 @types/ci-react@18.0.0");
    h.bit("deps set comp2 @types/ci-react@19.0.0");
    h.bit("deps set comp3 @types/ci-react@19.0.0");
    h.bit("install");
    h.bit("compile");
    let out = h.run("build --dir build");
    assert!(out.ok && !out.out.contains("error TS") && !out.out.contains("Cannot find module"), "{}", out.out);
    assert!(jest_has(&out.out, "✓ loads a package importing itself"), "{}", out.out);
    let root = capsules_root(&h);
    let wrap = real(&root.join("comp1/node_modules/@ci/wrap"));
    assert_eq!(made_node(&wrap).as_deref(), Some("@ci+wrap@1.0.0_@ci+self@1.0.0_@types+ci-react@18.0.0_"), "{}", wrap.display());
    let own = wrap.parent().unwrap().parent().unwrap().join("@ci/self");
    assert_eq!(made_node(&real(&own)).as_deref(), Some("@ci+self@1.0.0_@types+ci-react@18.0.0"), "{}", own.display());
    assert_eq!(package_version(&bound_types(&own)), "18.0.0");
}

/// comp1 lints in its env's build (bit-core's task_cache keeps the results); comp3 and comp5 re-export `@ci/ui` on an
/// env giving them `@types/ci-react` 18.0.0, comp4 on one giving 17.0.0 - none of them in the workspace's install, so
/// the build root fetches the one its components dedupe to and makes a copy of the root's `@ci/ui` bound to it. comp1
/// reaches none of them, but its lint ran beside the build root's packages: a build whose root binds `@ci/ui` to
/// another copy doesn't reuse its results, and one binding it to the same does. What the build root's packages put in
/// the keys (`BITX_TASK_CACHE_DUMP`'s) names the made copy's binding - not only through another input that happens to
/// see it, as the lint env's compile, which sees the root's `@types` - and is the same in every build binding it the
/// same.
#[test]
fn a_cached_lint_is_reused_for_the_build_roots_binding_it_ran_with_only() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    unloadable_env(&h, "env18", "18.0.0");
    unloadable_env(&h, "env17", "17.0.0");
    h.write("lint-env/lint-env.bit-env.ts", crate::build_task_cache::LINT_ENV);
    h.write("lint-env/index.ts", "export { LintEnv } from './lint-env.bit-env';\n");
    h.bit("add lint-env");
    h.bit("env set lint-env teambit.envs/env");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    for c in ["comp3", "comp4", "comp5"] {
        h.write(&format!("{c}/index.ts"), "export { ui } from '@ci/ui';\n");
    }
    for c in ["comp1", "comp3", "comp4", "comp5"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("install @types/ci-react@19.0.0 @ci/ui@1.0.0");
    h.bit("compile");
    h.bit(&format!("env set comp1 {R}/lint-env"));
    h.bit(&format!("env set comp3 {R}/env18"));
    h.bit(&format!("env set comp5 {R}/env18"));
    h.bit(&format!("env set comp4 {R}/env17"));
    h.bit("install");
    let builds = std::cell::Cell::new(0);
    // `build comp1 <with>`: whether its lint reused cached results, the version of `@ci/ui`'s `@types/ci-react`, and
    // what the build root's packages put in the keys
    let lint = |with: &str| {
        builds.set(builds.get() + 1);
        let dump = h.root.join(format!("dumps/{}", builds.get()));
        let out = h.run_with(&format!("build comp1 {with}"), &[("BITX_TASK_CACHE_DUMP", &dump.to_string_lossy()), FALLBACK]);
        assert!(out.ok && !out.out.contains("error TS") && out.out.contains("StandInLint"), "{with}:\n{}", out.out);
        let root = capsules_root(&h);
        let ui = real(&root.join("node_modules/@ci/ui"));
        assert!(made_node(&ui).is_some(), "{with}: the root's @ci/ui is a copy the build made: {}", ui.display());
        let slug = format!("{}_node_modules-", root.file_name().unwrap().to_string_lossy());
        let packages = fs::read_dir(&dump).unwrap().flatten().find(|e| e.file_name().to_string_lossy().contains(&slug)).map(|e| fs::read_to_string(e.path()).unwrap()).expect("the build root's packages in the keys");
        (crate::build_task_cache::reused(&out.out, "StandInLint"), package_version(&bound_types(&root.join("node_modules/@ci/ui"))), packages)
    };
    let (first, bound, key18) = lint("comp3");
    assert!(first.is_none() && bound == "18.0.0", "{first:?} {bound}");
    let (again, _, key) = lint("comp3");
    assert!(again.as_deref().is_some_and(|l| l.contains("1 of 1")), "the same build: {again:?}");
    assert_eq!(key, key18, "the same build's");
    let (other, bound, key17) = lint("comp4");
    assert!(other.is_none() && bound == "17.0.0", "the root's @ci/ui bound to 17.0.0: {other:?} {bound}");
    assert_ne!(key17, key18, "a build binding the root's @ci/ui to 17.0.0");
    let (same, bound, key) = lint("comp5");
    assert!(same.as_deref().is_some_and(|l| l.contains("1 of 1")) && bound == "18.0.0", "another build binding it to 18.0.0: {same:?} {bound}");
    assert_eq!(key, key18, "another build binding it to 18.0.0");
}

/// Jest's globals for a spec's compile (the registry here has no `@types/jest`).
const JEST_GLOBALS: &str = "declare const describe: any, it: any, expect: any;\n";

/// The workspace's capsules root (not the preview bundle's dir beside it).
fn capsules_root(h: &Helper) -> PathBuf {
    let capsules = ["home/Library/Caches", "home/AppData/Local"].iter().map(|b| h.root.join(b).join("bitx/capsules")).find(|d| d.is_dir()).expect("no capsules root");
    fs::read_dir(&capsules).unwrap().flatten().map(|e| e.path()).find(|p| p.is_dir() && !p.file_name().unwrap().to_string_lossy().contains('.')).unwrap()
}

/// A package dir's version (its package.json's), through links.
fn package_version(dir: &Path) -> String {
    let pj = dir.join("package.json");
    serde_json::from_str::<Value>(&fs::read_to_string(&pj).unwrap_or_else(|e| panic!("{}: {e}", pj.display()))).unwrap()["version"].as_str().unwrap().to_string()
}

/// The build store node of a scoped package at its real path `at` (`.pnpm/<node>/node_modules/@scope/name`), when the
/// build made it (marked `.bitx-made`; the install's nodes aren't).
fn made_node(at: &Path) -> Option<String> {
    let node = at.parent()?.parent()?.parent()?;
    (node.parent()?.file_name()? == ".pnpm" && node.join(".bitx-made").is_file()).then(|| node.file_name().unwrap().to_string_lossy().to_string())
}

fn real(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The `@types/ci-react` a scoped package at `dir` is bound to: the one in its own `node_modules` (a package the build
/// root fetched), else the one beside it (in its store dir, or in the `node_modules` of a copy the build root made).
fn bound_types(dir: &Path) -> PathBuf {
    let at = real(dir);
    let own = at.join("node_modules/@types/ci-react");
    real(&if own.exists() { own } else { at.parent().unwrap().parent().unwrap().join("@types/ci-react") })
}
