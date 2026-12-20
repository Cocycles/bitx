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

/// `@types/ci-react` 18.0.0 and 19.0.0 (each copy's `Element` branded by its own `unique symbol`: two copies don't
/// type-check together), and `@ci/ui`, a UI library whose `ui()` returns `ci-react`'s `Element`, peering on it.
fn registry(h: &Helper) {
    let reg = h.npm_registry(&["@types", "@ci"]);
    reg.publish_default_env_types(h);
    for v in ["18.0.0", "19.0.0"] {
        let major = v.split('.').next().unwrap();
        reg.publish(
            h,
            &Package::new("@types/ci-react", v)
                .manifest(json!({ "types": "index.d.ts" }))
                .file("index.d.ts", &format!("declare const brand: unique symbol;\nexport interface Element {{\n  readonly [brand]: {major};\n}}\nexport declare function element(): Element;\n")),
        );
    }
    reg.publish(
        h,
        &Package::new("@ci/ui", "1.0.0")
            .manifest(json!({ "types": "index.d.ts", "peerDependencies": { "@types/ci-react": "*" } }))
            .file("index.d.ts", "import type { Element } from 'ci-react';\nexport declare function ui(): Element;\n")
            .file("index.js", "exports.ui = () => ({});\n"),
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
/// each output returned.
fn builds(h: &Helper) -> Vec<String> {
    h.bit("compile");
    ["build --dir build", "build comp1"]
        .iter()
        .map(|line| {
            let out = h.run(line);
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

/// The components' env gives them `@types/ci-react` 18.0.0 (as a React env's policy gives `@types/react`) and Bit
/// can't load it (they build with teambit.harmony/node); the workspace's install keeps its root's 19.0.0, `@ci/ui`
/// bound to it. The build's components' versions dedupe to 18.0.0, which the build root fetched for its top - beside
/// the root's `@ci/ui`, bound to 19.0.0, which comp1 reaches through comp2: two copies in comp1's compile (TS2741).
/// With no copy of `@ci/ui` bound to 18.0.0 anywhere, the root keeps the workspace's 19.0.0, what the workspace
/// compiles with.
#[test]
fn the_build_root_keeps_the_type_library_the_packages_it_holds_are_bound_to() {
    let h = Helper::new_with_scope(R);
    registry(&h);
    h.write("node-env/index.ts", NODE_ENV_INDEX);
    h.write("node-env/node-env.extension.ts", &format!("{NODE_ENV_EXT}\nthrow new Error('a dependency of the env is missing');\n"));
    h.write("node-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "dev": [{ "name": "@types/ci-react", "version": "18.0.0", "hidden": true, "force": true }] } })).unwrap());
    h.bit("add node-env");
    let mut bitmap = h.bitmap();
    let key = bitmap.as_object().unwrap().keys().find(|k| k.ends_with("node-env")).unwrap().clone();
    bitmap[&key]["config"] = json!({ "teambit.envs/env": {} });
    h.write(".bitmap", &serde_json::to_string_pretty(&bitmap).unwrap());
    components(&h, "");
    h.bit(&format!("env set comp1 {R}/node-env"));
    h.bit(&format!("env set comp2 {R}/node-env"));
    h.bit("install");
    builds(&h);
    let root = capsules_root(&h).join("node_modules");
    assert_eq!(package_version(&root.join("@types/ci-react")), "19.0.0");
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

/// comp1 has its own `@types/ci-react` 18.0.0 in the workspace (it declares it; else a link the install left it,
/// which it no longer declares), but comp2, which it imports, resolves the root's `@ci/ui`, bound to the root's
/// 19.0.0, and the workspace has no `@ci/ui` bound to 18.0.0. comp1 builds with the root's 19.0.0, as the packages it
/// uses do, and the build says so - its own copy beside theirs doesn't type-check (TS2741).
#[test]
fn a_components_own_type_library_gives_way_to_the_one_its_dependencies_are_bound_to() {
    for declared in [true, false] {
        let h = Helper::new_with_scope(R);
        registry(&h);
        components(&h, "");
        h.bit("deps set comp1 @types/ci-react@18.0.0");
        h.bit("install");
        if !declared {
            h.bit("deps remove comp1 @types/ci-react");
        }
        assert_eq!(package_version(&h.path(&format!("node_modules/@{R}/comp1/node_modules/@types/ci-react"))), "18.0.0", "declared: {declared}");
        for out in builds(&h) {
            assert!(out.contains(&format!("@{R}/comp1 builds with the build root's @types/ci-react@19.0.0, not its own 18.0.0")), "declared: {declared}\n{out}");
        }
        assert!(!capsules_root(&h).join("comp1/node_modules/@types/ci-react").exists(), "declared: {declared}");
    }
}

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

fn real(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The `@types/ci-react` a scoped package at `dir` is bound to: the one beside it in its store dir.
fn bound_types(dir: &Path) -> PathBuf {
    real(&real(dir).parent().unwrap().parent().unwrap().join("@types/ci-react"))
}
