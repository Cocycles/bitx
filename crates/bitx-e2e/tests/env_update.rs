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
    let missing = w.fails(&format!("cat-component {}@0.0.1", env_id()));
    let out = w.bit(&format!("env update {}@0.0.1", env_id()));
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.1", env_id())]);
    assert_eq!(w.bitmap()["comp1"]["config"][ENVS]["env"], env_id().as_str());
    assert!(out.contains(&format!("{}@0.0.1", env_id())), "{out}");
    // the version moved to is fetched into the local scope (as `env set` fetches the one it records)
    w.bit(&format!("cat-component {}@0.0.1", env_id()));
    assert!(!missing.is_empty());
    assert!(env_of(&w, "comp1").contains(&format!("{}@0.0.1", env_id())), "{}", env_of(&w, "comp1"));
}

/// an exact version up, too: from 0.0.1 to the given 0.0.2.
#[test]
fn update_to_a_given_later_version() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 2, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    w.bit(&format!("env set comp2 {}@0.0.1", env_id()));
    let out = w.bit(&format!("env update {}@0.0.2 comp2", env_id()));
    assert_eq!(env_keys(&w, "comp2"), vec![format!("{}@0.0.2", env_id())]);
    assert_eq!(env_keys(&w, "comp1"), vec![format!("{}@0.0.1", env_id())]);
    assert!(out.contains("comp2") && !out.contains("comp1"), "{out}");
    w.bit(&format!("cat-component {}@0.0.2", env_id()));
}

#[test]
fn update_to_a_version_missing_from_the_remote_fails() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    w.bit(&format!("env set comp1 {}@0.0.1", env_id()));
    let before = w.bitmap();
    let out = w.fails(&format!("env update {}@0.0.9", env_id()));
    assert!(out.contains(&format!("unable to find {}@0.0.9 in the remote", env_id())), "{out}");
    assert_eq!(w.bitmap(), before);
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

/// Bit's core envs come with Bit's runtime, without versions: nothing to update to.
#[test]
fn update_of_a_bit_core_env_fails() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    let out = w.fails("env update teambit.react/react");
    assert!(out.contains("core env"), "{out}");
}

// ---------------------------------------------------------------- bitx's core envs (cocycles.envs/<lang>)

fn has_python() -> bool {
    std::process::Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// The Python env's version this bitx has (its crate's).
fn python_env_version() -> String {
    let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../envs/python/Cargo.toml")).unwrap();
    src.lines().find_map(|l| l.strip_prefix("version = \"").and_then(|v| v.strip_suffix('"'))).unwrap().to_string()
}

fn python_env_keys(h: &Helper, comp: &str) -> Vec<String> {
    let b = h.bitmap();
    b[comp]["config"].as_object().into_iter().flatten().map(|(k, _)| k.clone()).filter(|k| k.starts_with("cocycles.envs/python")).collect()
}

/// A Python component on its implied core env (this bitx's version) is up to date; the env named at another version
/// moves it there in .bitmap, and named alone moves it back to this bitx's version - as `env set` records it - leaving
/// .bitmap as it was (the implied env isn't written).
#[test]
fn update_of_a_bitx_core_env_moves_to_the_version_given_else_this_bitxs() {
    if !has_python() {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    let before = h.read(".bitmap");
    let out = h.bit("env update cocycles.envs/python");
    assert!(out.contains("all 1 component(s) that use this env are already up to date"), "{out}");
    assert_eq!(h.read(".bitmap"), before);

    let out = h.bit("env update cocycles.envs/python@0.9.0");
    assert!(out.contains("cocycles.envs/python@0.9.0"), "{out}");
    assert_eq!(python_env_keys(&h, "money"), vec!["cocycles.envs/python@0.9.0".to_string()]);
    assert_eq!(h.bitmap()["money"]["config"][ENVS]["env"], "cocycles.envs/python");

    let out = h.bit("env update cocycles.envs/python");
    assert!(out.contains(&format!("cocycles.envs/python@{}", python_env_version())), "{out}");
    assert_eq!(h.read(".bitmap"), before);
}

/// Every core env, in a .bitmap and in a bit.lock workspace: named at another version and then alone, the component's
/// workspace file ends as it began (the version this bitx ships loads for the other one, and still it moves back); so
/// it does after `env set` to the env, in a bit.lock an older bitx wrote too.
#[test]
fn update_back_to_this_bitxs_core_env_leaves_the_workspace_file_as_it_was() {
    let has = |tool: &str| std::process::Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success());
    let mut langs = Vec::new();
    if has_python() {
        langs.push(("python-lib", "money", "python"));
    }
    if has("cargo") {
        langs.push(("rust-lib", "ledger", "rust"));
    }
    if has("mvn") && has("java") {
        langs.push(("java-lib", "invoices", "java"));
    }
    for (template, name, lang) in langs {
        for manifest_mode in [false, true] {
            let h = Helper::new();
            let file = if manifest_mode {
                h.remove(".bitmap");
                "bit.lock"
            } else {
                ".bitmap"
            };
            h.bit(&format!("create {template} {name}"));
            let before = h.read(file);
            h.bit(&format!("env update cocycles.envs/{lang}@0.9.0"));
            assert!(h.read(file).contains(&format!("cocycles.envs/{lang}@0.9.0")), "{lang} manifest mode {manifest_mode}");
            let out = h.bit(&format!("env update cocycles.envs/{lang}"));
            assert!(out.contains("env has been updated"), "{lang} manifest mode {manifest_mode}: {out}");
            assert_eq!(h.read(file), before, "{lang} manifest mode {manifest_mode}");

            // `env set` to the env moves it back as well
            h.bit(&format!("env update cocycles.envs/{lang}@0.9.0"));
            let out = h.bit(&format!("env set my-scope/{name} cocycles.envs/{lang}"));
            assert!(!out.contains("nothing to change"), "{lang} manifest mode {manifest_mode}: {out}");
            assert_eq!(h.read(file), before, "env set: {lang} manifest mode {manifest_mode}");

            // a bit.lock an older bitx wrote: the other version without the envs aspect
            if manifest_mode {
                h.bit(&format!("env update cocycles.envs/{lang}@0.9.0"));
                let lock = h.read(file);
                let at = lock.find('{').unwrap();
                let mut v: serde_json::Value = serde_json::from_str(&lock[at..]).unwrap();
                for (_, c) in v["components"].as_object_mut().unwrap() {
                    if let Some(config) = c.get_mut("config").and_then(|c| c.as_object_mut()) {
                        config.remove(ENVS);
                    }
                }
                h.write(file, &format!("{}{}\n", &lock[..at], serde_json::to_string_pretty(&v).unwrap()));
                let out = h.bit(&format!("env set my-scope/{name} cocycles.envs/{lang}"));
                assert!(!out.contains("nothing to change"), "{lang}: {out}");
                assert_eq!(h.read(file), before, "env set over an older bit.lock: {lang}");
            }
        }
    }
}

/// Without an env, bitx's core envs are skipped as Bit's are: they move only when named.
#[test]
fn update_without_an_env_skips_the_bitx_core_envs() {
    if !has_python() {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    h.bit("env update cocycles.envs/python@0.9.0");
    let before = h.read(".bitmap");
    let out = h.bit("env update");
    assert!(out.contains("unable to find any components using env"), "{out}");
    assert_eq!(h.read(".bitmap"), before);
}

#[test]
fn update_of_an_env_missing_from_the_remote_fails() {
    let (_h, w) = exported_env("remote-scope");
    populate(&w, 1, true);
    let out = w.fails("env update remote-scope/no-such-env");
    assert!(out.contains("unable to find remote-scope/no-such-env in the remote"), "{out}");
}
