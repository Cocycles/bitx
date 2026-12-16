//! Every component's env is linked at the workspace's root node_modules - the link status (NonLoadedEnv) and Bit's
//! runtime find an env by - even when another env already depends on it, and a new component whose env isn't
//! installed has the NonLoadedEnv issue, which blocks its first snap (legacy loads a new component's env too) - in a
//! workspace with both `resolveEnvsFromRoots` and `rootComponents`: without both, legacy loads the env from its capsule.
//!
//! The envs are packages from the case's registry (`@ci/envs.env-a` depends on `@ci/envs.env-b`, as
//! `@bitdev/node.node-env` depends on `@bitdev/react.react-env`), set in .bitmap as `env set` writes an external env.

use crate::ci_sync;
use crate::common;

use common::*;

const ENV_A: &str = "ci.envs/env-a";
const ENV_B: &str = "ci.envs/env-b";

/// `@ci/envs.env-b` 1.0.0, and `@ci/envs.env-a` 1.0.0 depending on it.
fn registry(h: &Helper) -> NpmRegistry {
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(h, &Package::new("@ci/envs.env-b", "1.0.0"));
    reg.publish(h, &Package::new("@ci/envs.env-a", "1.0.0").manifest(json!({ "dependencies": { "@ci/envs.env-b": "1.0.0" } })));
    reg
}

/// A component `name` (`<name>/index.ts`) on `env`@1.0.0, as `env set` records an external env.
fn component_on(h: &Helper, name: &str, env: &str) {
    h.write(&format!("{name}/index.ts"), &format!("export const {} = 1;\n", name.replace('-', "_")));
    h.bit(&format!("add {name}"));
    let mut bitmap = h.bitmap();
    let key = bitmap.as_object().unwrap().keys().find(|k| k.ends_with(name)).unwrap().clone();
    bitmap[&key]["config"] = json!({ format!("{env}@1.0.0"): {}, "teambit.envs/envs": { "env": env } });
    h.write(".bitmap", &serde_json::to_string_pretty(&bitmap).unwrap());
}

/// workspace.jsonc's two flags that, both on, have legacy load envs from the workspace only.
fn set_env_root_flags(h: &Helper, resolve_envs_from_roots: bool, root_components: bool) {
    let mut config = ci_sync::read_workspace_jsonc(&h.ws);
    config["teambit.workspace/workspace"]["resolveEnvsFromRoots"] = json!(resolve_envs_from_roots);
    config["teambit.dependencies/dependency-resolver"]["rootComponents"] = json!(root_components);
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&config).unwrap());
}

fn issue_types(h: &Helper) -> Vec<String> {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(String::from).or_else(|| i.as_str().map(String::from)))
        .collect()
}

#[test]
fn an_env_another_env_depends_on_is_linked_at_the_root_when_a_component_uses_it() {
    let h = Helper::new();
    let _reg = registry(&h);
    set_env_root_flags(&h, true, true);
    component_on(&h, "comp-a", ENV_A);
    h.bit("install");
    assert!(h.path("node_modules/@ci/envs.env-a/package.json").exists(), "env-a isn't linked at the root");
    // env-b is in the install now, only as env-a's dependency: a component on it still gets it at the root
    component_on(&h, "comp-b", ENV_B);
    h.bit("install");
    assert!(h.path("node_modules/@ci/envs.env-b/package.json").exists(), "env-b isn't linked at the root");
    assert!(!issue_types(&h).contains(&"NonLoadedEnv".to_string()), "{}", h.status());
}

#[test]
fn a_new_component_whose_env_isnt_installed_has_the_issue_and_isnt_snapped() {
    let h = Helper::new();
    let _reg = registry(&h);
    set_env_root_flags(&h, true, true);
    component_on(&h, "comp-a", ENV_A);
    // never installed: the env isn't in node_modules
    assert!(issue_types(&h).contains(&"NonLoadedEnv".to_string()), "{}", h.status());
    let out = h.fails("snap --skip-build -m first");
    assert!(out.contains("failed loading env") || out.contains("env not installed"), "{out}");
    assert!(h.status()["newComponents"].to_string().contains("comp-a"), "{}", h.status());
    // installed: no issue, and the snap goes through
    h.bit("install");
    assert!(!issue_types(&h).contains(&"NonLoadedEnv".to_string()), "{}", h.status());
    h.bit("snap --skip-build -m first");
}

#[test]
fn without_both_flags_a_new_component_whose_env_isnt_installed_is_snapped() {
    for (resolve_envs_from_roots, root_components) in [(false, false), (true, false), (false, true)] {
        let h = Helper::new();
        let _reg = registry(&h);
        set_env_root_flags(&h, resolve_envs_from_roots, root_components);
        component_on(&h, "comp-a", ENV_A);
        assert!(!issue_types(&h).contains(&"NonLoadedEnv".to_string()), "{}", h.status());
        h.bit("snap --skip-build -m first");
    }
}
