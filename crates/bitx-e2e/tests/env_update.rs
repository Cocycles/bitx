//! `bitx env update [env] [pattern]` (legacy EnvsUpdateCmd / workspace.updateEnvForComponents): the components using
//! an env move to a version of it - the one given, else its latest on the remote; with no env, every env the
//! components use. The env is legacy's `node-env` fixture, tagged 0.0.1 and 0.0.2 and exported to a `file://` remote
//! (`custom_env_legacy::exported_env`), so "latest" is resolved offline.

use crate::common;
use crate::custom_env_legacy::{add_ext_to_variant, env_id, env_of, exported_env, populate, workspace_jsonc};

use common::*;

const ENVS: &str = "teambit.envs/envs";

fn env_keys(h: &Helper, comp: &str) -> Vec<String> {
    let b = h.bitmap();
    b[comp]["config"].as_object().into_iter().flatten().map(|(k, _)| k.clone()).filter(|k| k.starts_with(&env_id())).collect()
}

/// comp1 on node-env@0.0.1 (set with `env set`), then `env update <env>`.
fn updated_to_latest() -> (Helper, Helper, String) {
    let (h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    let out = w.bit(&format!("env update {}", env_id()));
    (h, w, out)
}

#[test]
fn update_moves_the_env_to_its_latest_version() {
    let (_h, w, out) = updated_to_latest();
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.2", env_id())]);
    // the envs entry stays as env set writes it: the env without a version
    assert_eq!(w.bitmap()["comp1"]["config"][ENVS]["env"], env_id().as_str());
    assert!(out.contains("the following component(s) env has been updated"), "{out}");
    assert!(out.contains(&format!("{}@0.0.2", env_id())), "{out}");
    assert!(out.contains("comp1"), "{out}");
    assert!(env_of(&w, "comp1").contains(&format!("{}@0.0.2", env_id())), "{}", env_of(&w, "comp1"));
}

#[test]
fn update_again_is_up_to_date() {
    let (_h, w, _) = updated_to_latest();
    let before = w.bitmap();
    let out = w.bit(&format!("env update {}", env_id()));
    assert!(out.contains("all 1 component(s) that use this env are already up to date"), "{out}");
    assert_eq!(w.bitmap(), before);
}

#[test]
fn update_to_a_given_version() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    w.bit(&format!("env set comp1 {}@0.0.2", env_id()));
    w.bit(&format!("env update {}@0.0.1", env_id()));
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.1", env_id())]);
    assert_eq!(w.bitmap()["comp1"]["config"][ENVS]["env"], env_id().as_str());
}

#[test]
fn update_without_an_env_updates_every_env_in_use() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    let out = w.bit("env update");
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.2", env_id())]);
    assert!(out.contains(&format!("{}@0.0.2", env_id())), "{out}");
}

#[test]
fn update_with_a_pattern_leaves_other_components() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 2, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    w.bit(&format!("env set comp2 {}@0.0.1", env_id()));
    w.bit(&format!("env update {} comp1", env_id()));
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.2", env_id())]);
    assert_eq!(env_keys(&w, "comp2"), vec![format!("{}@0.0.1", env_id())]);
}

/// legacy writes the new version to the component's own config (.bitmap); workspace.jsonc's variant is left as is.
#[test]
fn update_of_an_env_set_by_variants_writes_bitmap() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    add_ext_to_variant(&w, "*", &format!("{}@0.0.1", env_id()), json!({}), false);
    add_ext_to_variant(&w, "*", ENVS, json!({ "env": env_id() }), false);
    assert!(env_of(&w, "comp1").contains(&format!("{}@0.0.1", env_id())), "{}", env_of(&w, "comp1"));
    let variants = workspace_jsonc(&w)["teambit.workspace/variants"].clone();
    w.bit(&format!("env update {}", env_id()));
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.2", env_id())]);
    assert_eq!(workspace_jsonc(&w)["teambit.workspace/variants"], variants);
    assert!(env_of(&w, "comp1").contains(&format!("{}@0.0.2", env_id())), "{}", env_of(&w, "comp1"));
}

/// an env written without a version (the leak `env set` never makes) is replaced by the versioned one.
#[test]
fn update_replaces_an_unversioned_env_entry() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    let mut b = w.bitmap();
    let cfg = b["comp1"]["config"].as_object_mut().unwrap();
    cfg.remove(&format!("{}@0.0.1", env_id()));
    cfg.insert(env_id(), json!({}));
    cfg.insert(ENVS.into(), json!({ "env": format!("{}@0.0.1", env_id()) }));
    w.write(".bitmap", &serde_json::to_string_pretty(&b).unwrap());
    w.bit(&format!("env update {}", env_id()));
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.2", env_id())]);
    assert_eq!(w.bitmap()["comp1"]["config"][ENVS]["env"], env_id().as_str());
}

#[test]
fn update_of_an_unused_env_says_so() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    let before = w.bitmap();
    let out = w.bit(&format!("env update {}", env_id()));
    assert!(out.contains(&format!("unable to find any components using env {}", env_id())), "{out}");
    assert_eq!(w.bitmap(), before);
}

#[test]
fn update_of_a_core_env_fails() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    let out = w.fails("env update teambit.react/react");
    assert!(out.contains("core env"), "{out}");
}

#[test]
fn update_of_an_env_missing_from_the_remote_fails() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    let out = w.fails("env update remote-scope/no-such-env");
    assert!(out.contains("unable to find remote-scope/no-such-env in the remote"), "{out}");
}
