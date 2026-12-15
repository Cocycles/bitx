//! Root components (e2e/harmony/root-components.e2e.ts): with `dependency-resolver.rootComponents: true`, legacy's
//! install creates one "root" per app/env under `node_modules/.bit_roots/<id with / → _>` holding an injected copy of
//! every component that app/env uses, each copy resolving its peers (react, is-odd) the way that root needs them.
//! Assertions are on node_modules: the paths legacy's helpers compute and the versions in the resolved
//! `package.json`s.
//!
//! Translation notes:
//! - `helper.env.rootCompDir(id)` = `getRootComponentDir('node_modules/.bit_roots', id)` = `.bit_roots/<id, / → _>`;
//!   `rootCompDirDep(id, name)` = `<rootCompDir>/node_modules/@remote-scope/<name>`.
//! - `resolveFrom(base, [a, b, c])` (`@teambit/toolbox.modules.module-resolver`): node resolution of `a` from `base`,
//!   then of `b` from where `a` really is (symlinks followed, as node does), …: `resolve_from` below walks the
//!   `node_modules` dirs up from each real directory.
//! - `setWorkspaceWithRemoteScope()` + `setupDefault()`: a workspace with the remote as its default scope, preview
//!   disabled and `MissingManuallyConfiguredPackages` ignored (the bit.cloud registry `.npmrc` other ports add is
//!   left out: these cases install only public npm packages).
//! - `workspaceJsonc.addKeyVal('<remote>/comp3', {})`: the component id as a workspace.jsonc key (an app root).
//! - bitx writes roots only when asked (`install --legacy-roots` or dependency-resolver `legacyRoots: true`: legacy's
//!   `rootComponents: true` is on in almost every legacy workspace, so it isn't the opt-in): every case here sets
//!   `legacyRoots` next to `rootComponents` (`roots_on`).
//! - `it.skip` cases (the non-root components' default versions, "should not add new or remove old deps") are
//!   skipped in legacy and not ported.
//! - `build` cases (`capsule list`'s workspace capsules dir): bitx has no local capsules - ignored by design.
//! - `env root components` / `env peer dependencies hoisting when the env is in the workspace` use
//!   `env.setCustomNewEnv` (a `@teambit/react.react-env` based env; legacy pins `@teambit/react.react-env@1.3.5` in
//!   the workspace policy, and `install --add-missing-deps` / `install` fetch it). That package is only on bit.cloud's
//!   registry; the harness serves an offline stand-in (`common::standins`), but bitx creates no root component dirs
//!   for envs: ignored, `bitx missing`.
//! - `root components for scope aspect capsules` needs legacy's private Verdaccio (`NpmCiRegistry`, the harness has
//!   one) and scope aspect capsules, which bitx has none of: ignored by design.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const VARIANTS: &str = "teambit.workspace/variants";

// ---------------------------------------------------------------- workspace.jsonc

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn edit_ws(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `addKeyValToDependencyResolver(key, val)`.
fn add_dr_key(h: &Helper, key: &str, val: Value) {
    edit_ws(h, |v| {
        if !v[DR].is_object() {
            v[DR] = json!({});
        }
        v[DR][key] = val;
    });
}

/// `addKeyValToWorkspace(key, val)`.
fn add_workspace_key(h: &Helper, key: &str, val: Value) {
    edit_ws(h, |v| v["teambit.workspace/workspace"][key] = val);
}

/// `workspaceJsonc.addKeyVal(key, val)`.
fn add_key(h: &Helper, key: &str, val: Value) {
    edit_ws(h, |v| v[key] = val);
}

/// `extensions.addExtensionToVariant(variant, ext, config)`: merged into the variant.
fn add_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    edit_ws(h, |v| {
        if !v[VARIANTS].is_object() {
            v[VARIANTS] = json!({});
        }
        if !v[VARIANTS][variant].is_object() {
            v[VARIANTS][variant] = json!({});
        }
        v[VARIANTS][variant][ext] = config;
    });
}

/// `addKeyValToDependencyResolver('rootComponents', true)`, with bitx's opt-in to roots.
fn roots_on(h: &Helper) {
    add_dr_key(h, "rootComponents", json!(true));
    add_dr_key(h, "legacyRoots", json!(true));
}

/// `setWorkspaceWithRemoteScope()` with `setupDefault()`.
fn ws() -> Helper {
    let h = Helper::with_remote(R);
    add_key(&h, "teambit.preview/preview", json!({ "disabled": true }));
    add_key(
        &h,
        "teambit.component/issues",
        json!({ "ignoreIssues": ["MissingManuallyConfiguredPackages"] }),
    );
    h
}

// ---------------------------------------------------------------- node_modules

/// `getRootComponentDir('<ws>/node_modules/.bit_roots', id)`.
fn root_comp_dir(h: &Helper, id: &str) -> PathBuf {
    h.path("node_modules/.bit_roots").join(id.replace('/', "_"))
}

/// `helper.env.rootCompDirDep(id, name)`.
fn root_comp_dir_dep(h: &Helper, id: &str, name: &str) -> PathBuf {
    root_comp_dir(h, id)
        .join("node_modules")
        .join(format!("@{R}"))
        .join(name)
}

/// A request's package name (`@s/p` or `p`) and the rest of its path.
fn split_request(req: &str) -> (String, String) {
    let parts: Vec<&str> = req.split('/').collect();
    let n = if req.starts_with('@') { 2 } else { 1 };
    (
        parts[..n.min(parts.len())].join("/"),
        parts[n.min(parts.len())..].join("/"),
    )
}

/// The package dir node finds for `pkg` from `dir`: the first `node_modules/<pkg>` walking up.
fn find_package(dir: &Path, pkg: &str) -> Option<PathBuf> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        let p = d.join("node_modules").join(pkg);
        if p.exists() {
            return Some(p);
        }
        cur = d.parent();
    }
    None
}

/// `resolveFrom(base, chain)`: each request resolved from the real location of the previous one.
fn resolve_from(base: &Path, chain: &[&str]) -> PathBuf {
    let mut cur = base.to_path_buf();
    for (i, req) in chain.iter().enumerate() {
        let real = fs::canonicalize(&cur)
            .unwrap_or_else(|e| panic!("resolveFrom: {} ({e}), chain {chain:?}", cur.display()));
        let (pkg, rest) = split_request(req);
        let found = find_package(&real, &pkg).unwrap_or_else(|| {
            panic!(
                "resolveFrom: no {pkg} from {}, chain {chain:?}",
                real.display()
            )
        });
        if i + 1 == chain.len() {
            return if rest.is_empty() {
                found
            } else {
                found.join(rest)
            };
        }
        cur = found;
    }
    cur
}

fn version_at(base: &Path, chain: &[&str]) -> String {
    let p = resolve_from(base, chain);
    let v: Value = serde_json::from_str(
        &fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap();
    v["version"].as_str().unwrap_or_default().to_string()
}

fn name_at(base: &Path, chain: &[&str]) -> String {
    let p = resolve_from(base, chain);
    let v: Value = serde_json::from_str(
        &fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap();
    v["name"].as_str().unwrap_or_default().to_string()
}

fn assert_path(p: &Path) {
    assert!(p.exists(), "{} should exist", p.display());
}

// ---------------------------------------------------------------- app root components

/// `app root components` › `pnpm isolated linker` (`pkg` = react, versions 16/17) or `pnpm hoisted linker`
/// (`pkg` = is-odd, versions 1/2): comp3 and comp4 are apps (aspects with a node-app) depending on comp2 → comp1,
/// both of which have the package as a peer; comp3 depends on `<v_old>`, comp4 and the workspace on `<v_new>`.
fn app_roots(hoisted: bool) -> Helper {
    let h = app_roots_setup(hoisted, true);
    h.bit("install");
    h
}

/// `app_roots` before its install; `roots`: bitx's opt-in (`legacyRoots`) next to legacy's `rootComponents`.
fn app_roots_setup(hoisted: bool, roots: bool) -> Helper {
    let (pkg, peer, v_old, v_new) = if hoisted {
        ("is-odd", "1 || 2", "1", "2")
    } else {
        ("react", "16 || 17", "16", "17")
    };
    let var = if hoisted { "isOdd" } else { "React" };
    let h = ws();
    h.populate_in(R, 4);
    if hoisted {
        add_dr_key(&h, "nodeLinker", json!("hoisted"));
    }
    if roots {
        roots_on(&h);
    } else {
        add_dr_key(&h, "rootComponents", json!(true));
    }
    add_key(&h, &format!("{R}/comp3"), json!({}));
    add_key(&h, &format!("{R}/comp4"), json!({}));
    h.write(
        "comp1/index.js",
        &format!("const {var} = require(\"{pkg}\")"),
    );
    h.write(
        "comp2/index.js",
        &format!("const {var} = require(\"{pkg}\");const comp1 = require(\"@{R}/comp1\");"),
    );
    for c in ["comp3", "comp4"] {
        h.write(
            &format!("{c}/index.js"),
            &format!("const {var} = require(\"{pkg}\");const comp2 = require(\"@{R}/comp2\");"),
        );
        h.write(
            &format!("{c}/{c}.node-app.js"),
            &format!("const {var} = require(\"{pkg}\");\nmodule.exports.default = {{\n  name: '{c}',\n  entry: require.resolve('./index.js'),\n}}"),
        );
    }
    add_to_variant(
        &h,
        "comp1",
        DR,
        json!({ "policy": { "peerDependencies": { pkg: peer } } }),
    );
    add_to_variant(
        &h,
        "comp2",
        DR,
        json!({ "policy": { "peerDependencies": { pkg: peer } } }),
    );
    add_to_variant(
        &h,
        "comp3",
        DR,
        json!({ "policy": { "dependencies": { pkg: v_old } } }),
    );
    add_to_variant(
        &h,
        "comp4",
        DR,
        json!({ "policy": { "dependencies": { pkg: v_new } } }),
    );
    add_to_variant(&h, "comp3", "teambit.harmony/aspect", json!({}));
    add_to_variant(&h, "comp4", "teambit.harmony/aspect", json!({}));
    add_dr_key(&h, "policy", json!({ "dependencies": { pkg: v_new } }));
    h
}

fn check_install_root_components(h: &Helper, with_app_roots: bool) {
    assert_path(&root_comp_dir_dep(h, "teambit.harmony/node", "comp3"));
    assert_path(&root_comp_dir_dep(h, "teambit.harmony/node", "comp4"));
    if with_app_roots {
        for app in ["comp3", "comp4"] {
            for dep in ["comp3", "comp4"] {
                assert_path(&root_comp_dir_dep(h, &format!("{R}/{app}"), dep));
            }
        }
    }
}

/// comp4's root resolves `pkg` at `major` through comp2 and comp2 → comp1 (`app` = comp4 or comp3).
fn check_root_version(h: &Helper, app: &str, pkg: &str, major: &str) {
    let base = root_comp_dir(h, &format!("{R}/{app}"));
    let (a, c2, c1) = (
        format!("@{R}/{app}"),
        format!("@{R}/comp2"),
        format!("@{R}/comp1"),
    );
    let pj = format!("{pkg}/package.json");
    let v = version_at(&base, &[&a, &c2, &pj]);
    assert!(
        v.starts_with(&format!("{major}.")),
        "{pkg} through {app} → comp2: {v}, expected ^{major}."
    );
    let v = version_at(&base, &[&a, &c2, &c1, &pj]);
    assert!(
        v.starts_with(&format!("{major}.")),
        "{pkg} through {app} → comp2 → comp1: {v}, expected ^{major}."
    );
}

fn check_package_json_in_every_variation(h: &Helper) {
    for app in ["comp3", "comp4"] {
        let base = root_comp_dir(h, &format!("{R}/{app}"));
        let a = format!("@{R}/{app}");
        assert_eq!(
            name_at(&base, &[&a, &format!("@{R}/comp2/package.json")]),
            format!("@{R}/comp2")
        );
        assert_eq!(
            name_at(
                &base,
                &[
                    &a,
                    &format!("@{R}/comp2"),
                    &format!("@{R}/comp1/package.json")
                ]
            ),
            format!("@{R}/comp1")
        );
    }
}

/// the `compilation` describe: `comp1/foo.ts` added, `compile`.
fn compiled(h: &Helper) {
    h.write("comp1/foo.ts", "");
    h.bit("compile");
}

fn check_dist_in_linked_dirs(h: &Helper) {
    let ws = h.ws.clone();
    assert_path(&resolve_from(&ws, &[&format!("@{R}/comp1/dist/index.js")]));
    assert_path(&resolve_from(&ws, &[&format!("@{R}/comp1/dist/foo.js")]));
    for c in ["comp2", "comp3", "comp4"] {
        assert_path(&resolve_from(&ws, &[&format!("@{R}/{c}/dist/index.js")]));
    }
}

fn check_dist_in_root_injected(h: &Helper) {
    assert_path(&root_comp_dir_dep(h, &format!("{R}/comp3"), "comp1").join("dist/foo.js"));
}

fn check_dist_in_nested_injected(h: &Helper) {
    for app in ["comp3", "comp4"] {
        let base = root_comp_dir(h, &format!("{R}/{app}"));
        let a = format!("@{R}/{app}");
        assert_path(&resolve_from(&base, &[&format!("{a}/dist/index.js")]));
        assert_path(&resolve_from(
            &base,
            &[&a, &format!("@{R}/comp2/dist/index.js")],
        ));
        assert_path(&resolve_from(
            &base,
            &[
                &a,
                &format!("@{R}/comp2"),
                &format!("@{R}/comp1/dist/index.js"),
            ],
        ));
        if app == "comp3" {
            assert_path(&resolve_from(
                &base,
                &[
                    &a,
                    &format!("@{R}/comp2"),
                    &format!("@{R}/comp1/dist/foo.js"),
                ],
            ));
        }
    }
}

// ---- pnpm isolated linker

/// app root components › pnpm isolated linker › should install root components
#[test]
fn isolated_should_install_root_components() {
    let h = app_roots(false);
    check_install_root_components(&h, true);
}

/// app root components › pnpm isolated linker › should not link components into node_modules directories of other
/// components
#[test]
fn isolated_should_not_link_components_into_other_components_node_modules() {
    let h = app_roots(false);
    assert!(!h.path(&format!("comp3/node_modules/@{R}/comp2")).exists());
}

/// app root components › pnpm isolated linker › should hoist dependencies to the root of the workspace
#[test]
fn isolated_should_hoist_dependencies_to_the_root() {
    let h = app_roots(false);
    assert_path(&h.path("node_modules/@types/jest"));
}

/// app root components › pnpm isolated linker › should not nest a dependency to a component directory if it is already
/// in the root
#[test]
fn isolated_should_not_nest_a_dependency_already_in_the_root() {
    let h = app_roots(false);
    assert!(!h.path("comp4/node_modules/react").exists());
    assert!(!h.path("comp4/node_modules/react-dom").exists());
}

/// app root components › pnpm isolated linker › should install the dependencies of the root component that has react
/// 17 in the dependencies with react 17
#[test]
fn isolated_root_with_react_17() {
    let h = app_roots(false);
    check_root_version(&h, "comp4", "react", "17");
}

/// app root components › pnpm isolated linker › should install the dependencies of the root component that has react
/// 16 in the dependencies with react 16
#[test]
fn isolated_root_with_react_16() {
    let h = app_roots(false);
    check_root_version(&h, "comp3", "react", "16");
}

/// app root components › pnpm isolated linker › should create package.json file in every variation of the component
#[test]
fn isolated_package_json_in_every_variation() {
    let h = app_roots(false);
    check_package_json_in_every_variation(&h);
}

/// app root components › pnpm isolated linker › repeat install › should install the dependencies of the root component
/// that has react 17 in the dependencies with react 17
#[test]
fn isolated_repeat_install_root_with_react_17() {
    let h = app_roots(false);
    h.bit("install");
    check_root_version(&h, "comp4", "react", "17");
}

/// app root components › pnpm isolated linker › repeat install › should install the dependencies of the root component
/// that has react 16 in the dependencies with react 16
#[test]
fn isolated_repeat_install_root_with_react_16() {
    let h = app_roots(false);
    h.bit("install");
    check_root_version(&h, "comp3", "react", "16");
}

/// app root components › pnpm isolated linker › repeat install › should create package.json file in every variation
/// of the component
#[test]
fn isolated_repeat_install_package_json_in_every_variation() {
    let h = app_roots(false);
    h.bit("install");
    check_package_json_in_every_variation(&h);
}

/// app root components › pnpm isolated linker › compilation › should create the dist folder in the linked directories
#[test]
fn isolated_compilation_dist_in_linked_dirs() {
    let h = app_roots(false);
    h.bit("install");
    compiled(&h);
    check_dist_in_linked_dirs(&h);
}

/// app root components › pnpm isolated linker › compilation › should create the dist folder in the root injected folder
#[test]
fn isolated_compilation_dist_in_root_injected() {
    let h = app_roots(false);
    h.bit("install");
    compiled(&h);
    check_dist_in_root_injected(&h);
}

/// app root components › pnpm isolated linker › compilation › should create the dist folders in nested injected
/// directories of the components
#[test]
fn isolated_compilation_dist_in_nested_injected() {
    let h = app_roots(false);
    h.bit("install");
    compiled(&h);
    check_dist_in_nested_injected(&h);
}

/// app root components › pnpm isolated linker › build › should create root components for workspace capsules
#[test]
#[ignore = "by design: no local capsules (bitx build builds each component isolated under build/<name>; the full pipeline runs on Ripple CI)"]
fn isolated_build_root_components_for_workspace_capsules() {}

/// app root components › pnpm isolated linker › build › should link build side-effects to all instances of the
/// component in the capsule directory
#[test]
#[ignore = "by design: no local capsules (bitx build builds each component isolated under build/<name>; the full pipeline runs on Ripple CI)"]
fn isolated_build_side_effects_in_capsules() {}

// ---- pnpm hoisted linker

/// app root components › pnpm hoisted linker › should install root components
#[test]
fn hoisted_should_install_root_components() {
    let h = app_roots(true);
    check_install_root_components(&h, false);
}

/// app root components › pnpm hoisted linker › should install the dependencies of the root component that has react 17
/// in the dependencies with react 17 (is-odd 2)
#[test]
fn hoisted_root_with_is_odd_2() {
    let h = app_roots(true);
    check_root_version(&h, "comp4", "is-odd", "2");
}

/// app root components › pnpm hoisted linker › should install the dependencies of the root component that has react 16
/// in the dependencies with react 16 (is-odd 1)
#[test]
fn hoisted_root_with_is_odd_1() {
    let h = app_roots(true);
    check_root_version(&h, "comp3", "is-odd", "1");
}

/// app root components › pnpm hoisted linker › should create package.json file in every variation of the component
#[test]
fn hoisted_package_json_in_every_variation() {
    let h = app_roots(true);
    check_package_json_in_every_variation(&h);
}

/// app root components › pnpm hoisted linker › repeat install › … react 17 (is-odd 2)
#[test]
fn hoisted_repeat_install_root_with_is_odd_2() {
    let h = app_roots(true);
    h.bit("install");
    check_root_version(&h, "comp4", "is-odd", "2");
}

/// app root components › pnpm hoisted linker › repeat install › … react 16 (is-odd 1)
#[test]
fn hoisted_repeat_install_root_with_is_odd_1() {
    let h = app_roots(true);
    h.bit("install");
    check_root_version(&h, "comp3", "is-odd", "1");
}

/// app root components › pnpm hoisted linker › repeat install › should create package.json file in every variation of
/// the component
#[test]
fn hoisted_repeat_install_package_json_in_every_variation() {
    let h = app_roots(true);
    h.bit("install");
    check_package_json_in_every_variation(&h);
}

/// app root components › pnpm hoisted linker › compilation › should create the dist folder in the linked directories
#[test]
fn hoisted_compilation_dist_in_linked_dirs() {
    let h = app_roots(true);
    h.bit("install");
    compiled(&h);
    check_dist_in_linked_dirs(&h);
}

/// app root components › pnpm hoisted linker › compilation › should create the dist folder in the root injected folder
#[test]
fn hoisted_compilation_dist_in_root_injected() {
    let h = app_roots(true);
    h.bit("install");
    compiled(&h);
    check_dist_in_root_injected(&h);
}

/// app root components › pnpm hoisted linker › compilation › should create the dist folders in nested injected
/// directories of the components
#[test]
fn hoisted_compilation_dist_in_nested_injected() {
    let h = app_roots(true);
    h.bit("install");
    compiled(&h);
    check_dist_in_nested_injected(&h);
}

/// app root components › pnpm hoisted linker › build › should create root components for workspace capsules
#[test]
#[ignore = "by design: no local capsules (bitx build builds each component isolated under build/<name>; the full pipeline runs on Ripple CI)"]
fn hoisted_build_root_components_for_workspace_capsules() {}

/// app root components › pnpm hoisted linker › build › should link build side-effects to all instances of the
/// component in the capsule directory
#[test]
#[ignore = "by design: no local capsules (bitx build builds each component isolated under build/<name>; the full pipeline runs on Ripple CI)"]
fn hoisted_build_side_effects_in_capsules() {}

// ---------------------------------------------------------------- env root components

/// env root components › pnpm isolated linker › should install root components
#[test]
#[ignore = "bitx missing: root components for envs (no node_modules/.bit_roots/<env> dir: custom_env_legacy env_root_has_the_env_installed); setCustomNewEnv's @teambit/react.react-env is served offline now (common::standins)"]
fn env_roots_should_install_root_components() {}

/// env root components › pnpm isolated linker › should install the right version of react to components that have a
/// custom react environment
#[test]
#[ignore = "bitx missing: root components for envs (no node_modules/.bit_roots/<env> dir: custom_env_legacy env_root_has_the_env_installed); setCustomNewEnv's @teambit/react.react-env is served offline now (common::standins)"]
fn env_roots_right_react_for_components_of_custom_envs() {}

/// env root components › pnpm isolated linker › should install the right version of react to custom environment
/// components
#[test]
#[ignore = "bitx missing: root components for envs (no node_modules/.bit_roots/<env> dir: custom_env_legacy env_root_has_the_env_installed); setCustomNewEnv's @teambit/react.react-env is served offline now (common::standins)"]
fn env_roots_right_react_for_custom_env_components() {}

// ---------------------------------------------------------------- scope aspect capsules

/// root components for scope aspect capsules › using pnpm › should install components with the right peer
/// dependencies
#[test]
#[ignore = "by design: no scope aspect capsules in bitx (legacy installs the published aspects into them); the registry is the harness's (common::npm_registry)"]
fn scope_aspect_capsules_right_peer_dependencies() {}

// ---------------------------------------------------------------- env peer dependencies hoisting

/// env peer dependencies hoisting › pnpm isolated linker › should hoist react to the root of the workspace
#[test]
#[ignore = "bitx missing: the env's peers (teambit.react/react's react) aren't linked at the workspace root node_modules (react@19.3.1 only in node_modules/.pnpm)"]
fn env_peers_hoist_react_to_the_root() {
    let h = ws();
    roots_on(&h);
    h.bit("create react my-button -p my-button --env teambit.react/react");
    h.bit("install");
    assert_path(&h.path("node_modules/react"));
}

/// env peer dependencies hoisting when the env is in the workspace › pnpm isolated linker › should install react to
/// the root of the component
#[test]
#[ignore = "bitx missing: root components for envs (no node_modules/.bit_roots/<env> dir: custom_env_legacy env_root_has_the_env_installed); setCustomNewEnv's @teambit/react.react-env is served offline now (common::standins)"]
fn workspace_env_peers_react_at_component_root() {}

// ---------------------------------------------------------------- create / custom directory

/// create with root components on › should create the runtime component directory for the created component
#[test]
fn create_makes_the_runtime_component_directory() {
    let h = ws();
    roots_on(&h);
    h.bit("create react card --env teambit.react/react");
    h.bit("install");
    h.bit("create react my-button --env teambit.react/react");
    assert_path(&root_comp_dir_dep(&h, "teambit.react/react", "my-button").join("index.ts"));
}

/// custom root components directory › set a valid custom location › should create the root component directory at the
/// specified location
#[test]
fn custom_root_components_directory() {
    let h = ws();
    add_workspace_key(&h, "rootComponentsDirectory", json!(""));
    roots_on(&h);
    h.bit("create react card --env teambit.react/react");
    h.bit("install");
    assert_path(&h.path(".bit_roots").join("teambit.react_react"));
}

// ---------------------------------------------------------------- bitx: roots are opt-in (not in legacy's suite)

/// Every file under `dir` by relative path: a link is its target, a file its bytes.
fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let ft = e.file_type().unwrap();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            if ft.is_symlink() {
                out.insert(
                    rel,
                    fs::read_link(&p)
                        .unwrap()
                        .to_string_lossy()
                        .as_bytes()
                        .to_vec(),
                );
            } else if ft.is_dir() {
                stack.push(p);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// A default install of a `rootComponents: true` workspace (legacy's default) writes no roots: no env root, no app
/// roots.
#[test]
fn default_install_with_root_components_writes_no_roots() {
    let h = app_roots_setup(false, false);
    h.bit("install");
    for id in [
        "teambit.harmony/node",
        &format!("{R}/comp3"),
        &format!("{R}/comp4"),
    ] {
        assert!(
            !root_comp_dir(&h, id).exists(),
            "{} should not exist",
            root_comp_dir(&h, id).display()
        );
    }
}

/// Without roots, two apps getting different versions of a peer through the components they share: one hint line.
#[test]
fn default_install_hints_at_roots_for_conflicting_peers() {
    let h = app_roots_setup(false, false);
    let out = h.bit("install");
    let line = out
        .lines()
        .find(|l| l.contains("through shared components"))
        .unwrap_or_else(|| panic!("no roots hint:\n{out}"));
    assert!(
        line.contains(&format!("{R}/comp3 needs react@16."))
            && line.contains(&format!("{R}/comp4 needs react@17.")),
        "{line}"
    );
    assert!(
        line.contains("--legacy-roots") && line.contains("legacyRoots"),
        "{line}"
    );
    assert_eq!(out.matches("through shared components").count(), 1, "{out}");
}

/// The roots one install writes are what the next install leaves, and what a forced one writes again.
#[test]
fn roots_install_is_idempotent() {
    let h = app_roots(false);
    let roots = h.path("node_modules/.bit_roots");
    let before = snapshot(&roots);
    assert!(
        before.keys().any(|p| p.starts_with(format!("{R}_comp3"))),
        "no app root: {:?}",
        before.keys().collect::<Vec<_>>()
    );
    h.bit("install");
    assert_eq!(
        snapshot(&roots),
        before,
        "a second install changed the roots"
    );
    h.bit("install --force");
    assert_eq!(
        snapshot(&roots),
        before,
        "a forced install changed the roots"
    );
}

/// The --legacy-roots flag turns roots on without the setting.
#[test]
fn legacy_roots_flag_writes_roots() {
    let h = app_roots_setup(false, false);
    h.bit("install --legacy-roots");
    check_install_root_components(&h, true);
    check_root_version(&h, "comp3", "react", "16");
}

/// Writing roots (injected copies, the roots' own package versions, both layouts) and compiling into them never
/// changes a file of the package store: the case has a store of its own, compared byte for byte.
#[test]
fn roots_never_modify_the_store() {
    for hoisted in [false, true] {
        let h = app_roots_setup(hoisted, true);
        let store = h.root.join("home/.bitx/store");
        unlink(&store);
        fs::create_dir_all(&store).unwrap();
        h.bit("install");
        let before = snapshot(&store);
        assert!(!before.is_empty(), "nothing in the case's store");
        compiled(&h);
        h.bit("install --force");
        h.bit("compile");
        // (packages added are fine: no file that was there may change)
        let after = snapshot(&store);
        let changed: Vec<&PathBuf> = before
            .iter()
            .filter(|(p, b)| after.get(*p) != Some(*b))
            .map(|(p, _)| p)
            .collect();
        assert!(
            changed.is_empty(),
            "store files changed (hoisted: {hoisted}): {changed:?}"
        );
    }
}

/// A workspace whose components use two versions of an env exported to the remote (comp1 on empty-env@0.0.1, comp2 on
/// 0.0.2), imported into a second workspace whose workspace.jsonc gets `config` ((aspect, key, value)): (the first
/// workspace, which owns the case's directory, and the second).
fn two_env_versions_imported(config: &[(&str, &str, Value)]) -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';\n",
    );
    h.write("comp1/index.ts", "export const a = 1;\n");
    h.write("comp2/index.ts", "export const b = 2;\n");
    h.bit("add empty-env comp1 comp2");
    h.bit("envs set empty-env teambit.envs/env");
    h.bit(&format!("envs set comp1 {R}/empty-env"));
    h.bit(&format!("envs set comp2 {R}/empty-env"));
    h.bit("tag -m first");
    // (the env's new tag auto-tags its users: comp1@0.0.1 stays on env 0.0.1)
    h.bit("tag empty-env --unmodified -m second");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    edit_ws(&w, |v| {
        for (aspect, key, val) in config {
            v[*aspect][*key] = val.clone();
        }
    });
    w.bit(&format!("import {R}/comp1@0.0.1 {R}/comp2"));
    (h, w)
}

/// `resolveEnvsFromRoots: true` (Bit's runtime loads each env version from its root): a plain install writes every env
/// version's root as links - the env's package and the components using it - with no flag, and keeps them.
#[test]
fn env_roots_from_a_plain_install_when_envs_resolve_from_roots() {
    let (_h, w) = two_env_versions_imported(&[
        (
            "teambit.workspace/workspace",
            "resolveEnvsFromRoots",
            json!(true),
        ),
        (DR, "rootComponents", json!(false)),
    ]);
    let roots = w.path("node_modules/.bit_roots");
    for (ver, comp) in [("0.0.1", "comp1"), ("0.0.2", "comp2")] {
        let rnm = roots
            .join(format!("{R}_empty-env@{ver}"))
            .join("node_modules");
        let env = rnm.join(format!("@{R}/empty-env"));
        assert!(
            fs::symlink_metadata(&env).is_ok_and(|m| m.file_type().is_symlink()),
            "{} isn't a link",
            env.display()
        );
        let pj: Value =
            serde_json::from_str(&fs::read_to_string(env.join("package.json")).unwrap()).unwrap();
        assert_eq!(pj["version"], ver, "{}", env.display());
        let user = rnm.join(format!("@{R}/{comp}"));
        assert!(
            fs::symlink_metadata(&user).is_ok_and(|m| m.file_type().is_symlink()),
            "{} isn't a link",
            user.display()
        );
        assert_eq!(
            fs::canonicalize(&user).unwrap(),
            fs::canonicalize(w.path(&format!("node_modules/@{R}/{comp}"))).unwrap()
        );
    }
    // a missing root comes back on an install with nothing else to do; the others stay as they are
    let kept = snapshot(&roots.join(format!("{R}_empty-env@0.0.2")));
    fs::remove_dir_all(roots.join(format!("{R}_empty-env@0.0.1"))).unwrap();
    // (and a root this install doesn't plan, e.g. one another lane needs, isn't deleted)
    fs::create_dir_all(roots.join("org.scope_other-env@1.0.0/node_modules")).unwrap();
    w.bit("install");
    assert!(roots
        .join(format!(
            "{R}_empty-env@0.0.1/node_modules/@{R}/empty-env/package.json"
        ))
        .is_file());
    assert_eq!(snapshot(&roots.join(format!("{R}_empty-env@0.0.2"))), kept);
    assert!(roots
        .join("org.scope_other-env@1.0.0/node_modules")
        .is_dir());
}

/// Without either setting (a new workspace has both), a plain install writes no env roots.
#[test]
fn no_env_roots_without_the_setting() {
    let (_h, w) = two_env_versions_imported(&[
        (
            "teambit.workspace/workspace",
            "resolveEnvsFromRoots",
            json!(false),
        ),
        (DR, "rootComponents", json!(false)),
    ]);
    assert!(!w
        .path(&format!("node_modules/.bit_roots/{R}_empty-env@0.0.1"))
        .exists());
}
