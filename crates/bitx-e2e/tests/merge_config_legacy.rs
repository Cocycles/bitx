//! Merge config scenarios (e2e/harmony/merge-config.e2e.ts): a component's config (deprecation, dependencies set by
//! `deps set`, auto-detected dependency versions, envs) diverged between a lane and main, merged by `lane merge`: a
//! merge-able config is merged silently, a conflicted one is written to `<ws>/merge-conflict` and reported as the
//! `MergeConfigHasConflict` issue until resolved (ours / theirs, or `--auto-merge-resolve`).
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Skipped (need legacy's private npm registry, `supportNpmCiRegistryTesting`: components published as packages and
//! installed from a Verdaccio registry):
//! - `diverge with different component versions` (4 cases: merging the lane to main › should keep the configuration
//!   from the lane; switching to the lane › should not show the component as modified / should be able to install the
//!   correct versions after deleting node-modules; merge from main to the lane › bit status should show all components
//!   as componentsDuringMergeState …).
//! - `diverge with different component dependencies versions` (8 cases: workspace.jsonc updated / conflicted by the
//!   merge of a component package version, resolving from workspace.jsonc over the unmerged file, status issues).
//! - `diverge with multiple components, each has a different dependency version` (2 cases: workspace.jsonc not
//!   updated, and the merge output telling why - the latter is also console wording).
//!
//! Translation notes: `setCustomEnv()` (a node-env aspect fixture that needs `bit install` + `compile` of
//! `@teambit/node`) is replaced by a workspace env written like `setEmptyEnv()` (a `*.bit-env.ts`, its own env
//! `teambit.envs/env`): the scenario is about the env's id/version in comp1's config, not what the env provides.
//! `reInitWorkspace()` + `addRemoteScope()` is a second workspace of the case, connected to the remote.
//! Workarounds for bitx gaps, each pinned by its own ignored case: `--no-snap` stands in for `--no-auto-snap`
//! (`NAS`), `lane merge main` for `lane merge <remote>/main` (`MAIN`), `.bitmap` edits for `envs set` of a workspace
//! env (`set_env_in_bitmap`), and the env scenarios snap/tag with `-i NonLoadedEnv` (`ENV_ISSUE`).

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const DEPRECATION: &str = "teambit.component/deprecation";
const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
const ENVS: &str = "teambit.envs/envs";
const ISSUE: &str = "MergeConfigHasConflict";
/// legacy's `lane merge --no-auto-snap`: diverged merges aren't snapped.
const NAS: &str = "--no-auto-snap";
/// `mergeLaneWithoutBuild('main')` passes `<remote>/main`, which is main.
const MAIN: &str = "remote-scope/main";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a snapshot doesn't race it.
fn settle() {
    settle_all();
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", h.ws.display());
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", snap.display());
}

/// `showAspectConfig(id, aspectId)`: the aspect's entry in `show --json`'s configuration section, if any.
fn aspect(h: &Helper, id: &str, aspect_id: &str) -> Option<Value> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "configuration")
        .and_then(|s| s["json"].as_array().cloned())
        .into_iter()
        .flatten()
        .find(|c| c["id"] == aspect_id)
}

fn must_aspect(h: &Helper, id: &str, aspect_id: &str) -> Value {
    aspect(h, id, aspect_id).unwrap_or_else(|| {
        panic!(
            "no {aspect_id} config in show {id}: {}",
            h.json(&format!("show {id}"))
        )
    })
}

/// `showAspectConfig(id, teambit.component/deprecation).config.deprecate`.
fn deprecate_flag(h: &Helper, id: &str) -> Value {
    must_aspect(h, id, DEPRECATION)["config"]["deprecate"].clone()
}

/// `showAspectConfig(id, dependency-resolver).data.dependencies`.
fn deps_data(h: &Helper, id: &str) -> Vec<Value> {
    must_aspect(h, id, DEP_RESOLVER)["data"]["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The dependency `dep_id` of `deps_data`.
fn dep(h: &Helper, id: &str, dep_id: &str) -> Value {
    let deps = deps_data(h, id);
    deps.iter()
        .find(|d| d["id"] == dep_id)
        .cloned()
        .unwrap_or_else(|| panic!("no dependency {dep_id} in {id}: {deps:?}"))
}

/// `getCompDepsIdsFromData(id)`.
fn dep_ids(h: &Helper, id: &str) -> Vec<String> {
    deps_data(h, id)
        .iter()
        .filter_map(|d| d["id"].as_str().map(String::from))
        .collect()
}

/// Whether `status --json` reports the issue `ISSUE` on any component.
fn has_merge_config_issue(h: &Helper) -> bool {
    h.status()["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| {
            c["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|i| i["type"] == ISSUE || i.as_str() == Some(ISSUE))
        })
}

/// `getConfigMergePath()`.
fn merge_conflict_path(h: &Helper) -> PathBuf {
    h.path("merge-conflict")
}

/// `fixMergeConfigConflict(strategy)`: keeps one side of each conflict block of the merge-conflict file.
fn fix_merge_config_conflict(h: &Helper, strategy: &str) {
    let content = fs::read_to_string(merge_conflict_path(h)).expect("merge-conflict file");
    let (to_remove, to_keep) = if strategy == "ours" {
        (">>>>>>>", "<<<<<<<")
    } else {
        ("<<<<<<<", ">>>>>>>")
    };
    let (mut removing, mut keep) = (false, false);
    let mut out = Vec::new();
    for line in content.split('\n') {
        if line.starts_with(to_remove) {
            removing = !removing;
            continue;
        }
        if line.starts_with("=======") {
            if keep {
                keep = false;
                removing = true;
            } else {
                keep = true;
                removing = false;
            }
            continue;
        }
        if line.starts_with(to_keep) {
            keep = !keep;
            continue;
        }
        if !removing && !line.is_empty() {
            out.push(line);
        }
    }
    fs::write(merge_conflict_path(h), out.join("\n")).unwrap();
}

/// `npm.addFakeNpmPackage(name, version)`: a package in node_modules, not installed.
fn fake_package(h: &Helper, name: &str, version: &str) {
    h.write(&format!("node_modules/{name}/index.js"), "");
    h.write(
        &format!("node_modules/{name}/package.json"),
        &serde_json::to_string_pretty(&json!({"name": name, "version": version})).unwrap(),
    );
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `workspaceJsonc.addPolicyToDependencyResolver(policy)`: a shallow assign into the policy (each lifecycle replaced).
fn add_policy(h: &Helper, policy: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DEP_RESOLVER].is_object() {
        v[DEP_RESOLVER] = json!({});
    }
    if !v[DEP_RESOLVER]["policy"].is_object() {
        v[DEP_RESOLVER]["policy"] = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        v[DEP_RESOLVER]["policy"][k] = val.clone();
    }
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `workspaceJsonc.addToVariant(variant, key, val)`.
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `env.setEmptyEnv()` under the name `name`: a workspace env component whose own env is `teambit.envs/env`.
fn workspace_env(h: &Helper, name: &str) {
    h.write(
        &format!("{name}/{name}.bit-env.ts"),
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        &format!("{name}/index.ts"),
        "export { EmptyEnv } from './empty-env.bit-env';\n"
            .replace("empty-env", name)
            .as_str(),
    );
    h.bit(&format!("add {name}"));
    h.bit(&format!("env set {name} teambit.envs/env"));
}

/// `setEnv(comp, env)` for a new workspace env (bitx's `env set` refuses one, see
/// `env_set_accepts_a_new_workspace_env`): what legacy's `envs set` writes to .bitmap - the env's entry (`env` may
/// carry a version) and `teambit.envs/envs` with the id alone.
fn set_env_in_bitmap(h: &Helper, comp: &str, env: &str) {
    let mut b = h.bitmap();
    b[comp]["config"][env] = json!({});
    b[comp]["config"][ENVS] = json!({"env": env.split('@').next().unwrap()});
    let text = h.read(".bitmap");
    let header = &text[..text.find('{').unwrap()];
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(&b).unwrap()),
    );
}

/// `setWorkspaceWithRemoteScope()` + `populateComponents(1)`.
fn ws_with_comp1() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h
}

/// `reInitWorkspace()` + `addRemoteScope()` + `importLane('dev', flags)`.
fn fresh_ws_on_dev(h: &Helper, flags: &str) -> Helper {
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/dev {flags}"));
    w
}

/// The `--no-auto-snap` flag every lane merge of merge-config.e2e.ts passes.
#[test]
fn lane_merge_accepts_no_auto_snap() {
    let h = mergeable_config_before_merge();
    h.bit(&format!("lane merge {R}/dev --no-auto-snap -x --no-squash"));
    // the diverged component isn't snapped: it stays during the merge
    assert_eq!(
        h.status()["componentsDuringMergeState"]
            .as_array()
            .map_or(0, |a| a.len()),
        1,
        "{}",
        h.status()
    );
}

/// `mergeLaneWithoutBuild('main')`: `bit lane merge <remote>/main` merges main.
#[test]
fn lane_merge_scope_slash_main_is_main() {
    let (_h, w) = conflicted_config_before_merge();
    w.bit(&format!("lane merge {R}/main --no-snap -x"));
    assert!(merge_conflict_path(&w).is_file());
}

/// `setEnv(comp, env)` runs `bit envs set` (legacy's `envs` command, alias `env`).
#[test]
fn envs_set_is_env_set() {
    let h = ws_with_comp1();
    h.bit("envs set comp1 teambit.harmony/node");
    assert_eq!(
        h.bitmap()["comp1"]["config"][ENVS]["env"],
        "teambit.harmony/node"
    );
}

/// `setCustomEnv()` / `setEmptyEnv()` + `setEnv('comp1', '<remote>/<env>')`: a new workspace env set by its full id.
#[test]
fn env_set_accepts_a_new_workspace_env() {
    let h = ws_with_comp1();
    workspace_env(&h, "empty-env");
    h.bit(&format!("env set comp1 {R}/empty-env"));
    assert_eq!(
        h.bitmap()["comp1"]["config"][ENVS]["env"],
        format!("{R}/empty-env").as_str()
    );
}

// ---------------------------------------------------------------- diverge with config that is possible to merge

fn mergeable_config() -> Helper {
    let h = mergeable_config_before_merge();
    h.bit(&format!(
        "lane merge {R}/dev {NAS} --skip-dependency-installation --no-squash"
    ));
    h
}

/// `mergeable_config` up to the merge: main and dev diverged.
fn mergeable_config_before_merge() -> Helper {
    let h = ws_with_comp1();
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("deprecate comp1");
    h.bit("snap");
    h.bit("export");
    restore(&h, &main_before);
    h.bit("snap --unmodified");
    h.bit("export");
    h
}

/// merge config scenarios › diverge with config that is possible to merge › bit status should not show the component
/// with an issue of MergeConfigHasConflict; should show the component deprecated due to the successful merge-config;
/// should not generate merge-conflict file, instead, the merge data should be in unmerged file
#[test]
fn diverge_with_mergeable_config() {
    let h = mergeable_config();
    assert!(!has_merge_config_issue(&h), "{}", h.status());
    assert_eq!(deprecate_flag(&h, "comp1"), true);
    assert!(
        !merge_conflict_path(&h).exists(),
        "{}",
        h.read("merge-conflict")
    );
}

// ---------------------------------------------------------------- diverge with conflicted config

/// dev deprecated comp1, main deprecated then undeprecated it; a fresh workspace imported dev.
fn conflicted_config_before_merge() -> (Helper, Helper) {
    let h = ws_with_comp1();
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("deprecate comp1");
    h.bit("snap");
    h.bit("export");
    restore(&h, &main_before);
    h.bit("deprecate comp1");
    h.bit("snap");
    h.bit("undeprecate comp1");
    h.bit("snap");
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "");
    (h, w)
}

/// The `beforeConfigResolved` workspace: `conflicted_config_before_merge`, then dev merges main.
fn conflicted_config() -> (Helper, Helper) {
    let (h, w) = conflicted_config_before_merge();
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation"
    ));
    (h, w)
}

/// merge config scenarios › diverge with conflicted config › bit status should show the component with an issue of
/// MergeConfigHasConflict
#[test]
fn diverge_with_conflicted_config_shows_the_issue() {
    let (_h, w) = conflicted_config();
    assert!(merge_conflict_path(&w).is_file());
    assert!(has_merge_config_issue(&w), "{}", w.status());
}

/// merge config scenarios › diverge with conflicted config › fixing the conflict with ours › should show the component
/// deprecated
#[test]
fn diverge_with_conflicted_config_fix_ours() {
    let (_h, w) = conflicted_config();
    fix_merge_config_conflict(&w, "ours");
    assert_eq!(deprecate_flag(&w, "comp1"), true);
}

/// merge config scenarios › diverge with conflicted config › fixing the conflict with theirs › should show the
/// component as undeprecated; should delete the config-merge file after snapping
#[test]
fn diverge_with_conflicted_config_fix_theirs_then_snap() {
    let (_h, w) = conflicted_config();
    fix_merge_config_conflict(&w, "theirs");
    assert_eq!(deprecate_flag(&w, "comp1"), false);
    w.bit("snap");
    assert!(
        !merge_conflict_path(&w).exists(),
        "{}",
        w.read("merge-conflict")
    );
}

// ---------------------------------------------------------------- diverge with different dependencies config

/// (case, the merging workspace after `lane merge main` with `merge_flags`: `beforeConfigResolved` when none).
fn deps_config(merge_flags: Option<&str>) -> (Helper, Helper) {
    let h = ws_with_comp1();
    h.bit("deps set comp1 lodash@3.3.1");
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("deprecate comp1");
    h.bit("deps set comp1 ramda@0.0.20 --dev");
    h.bit("snap");
    h.bit("export");
    restore(&h, &main_before);
    h.bit("deprecate comp1");
    h.bit("snap");
    h.bit("undeprecate comp1");
    h.bit("deps set comp1 ramda@0.0.21 --dev");
    h.bit("snap");
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "--skip-dependency-installation");
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation {}",
        merge_flags.unwrap_or("")
    ));
    (h, w)
}

/// merge config scenarios › diverge with different dependencies config › bit status should show the component with an
/// issue of MergeConfigHasConflict
#[test]
fn diverge_deps_config_shows_the_issue() {
    let (_h, w) = deps_config(None);
    assert!(has_merge_config_issue(&w), "{}", w.status());
}

/// merge config scenarios › diverge with different dependencies config › fixing the conflict with ours › should show
/// the dev-dependency as it was set on the lane
#[test]
fn diverge_deps_config_fix_ours() {
    let (_h, w) = deps_config(None);
    fix_merge_config_conflict(&w, "ours");
    let ramda = dep(&w, "comp1", "ramda");
    assert_eq!(ramda["version"], "0.0.20", "{ramda}");
    assert_eq!(ramda["lifecycle"], "dev", "{ramda}");
}

/// merge config scenarios › diverge with different dependencies config › fixing the conflict with theirs › should show
/// the dev-dependency as it was set on main; running bit deps set of another pkg, should work
#[test]
fn diverge_deps_config_fix_theirs_then_deps_set() {
    let (_h, w) = deps_config(None);
    fix_merge_config_conflict(&w, "theirs");
    assert_eq!(dep(&w, "comp1", "ramda")["version"], "0.0.21");
    w.bit("deps set comp1 lodash@1.0.0 --dev");
    assert_eq!(dep(&w, "comp1", "lodash")["version"], "1.0.0");
}

/// merge config scenarios › diverge with different dependencies config › merging with --auto-merge-resolve ours ›
/// should not generate the config-merge file; should show the dev-dependency as it was set on the lane
#[test]
fn diverge_deps_config_auto_merge_resolve_ours() {
    let (_h, w) = deps_config(Some("--auto-merge-resolve=ours"));
    assert!(
        !merge_conflict_path(&w).exists(),
        "{}",
        w.read("merge-conflict")
    );
    let ramda = dep(&w, "comp1", "ramda");
    assert_eq!(ramda["version"], "0.0.20", "{ramda}");
    assert_eq!(ramda["lifecycle"], "dev", "{ramda}");
}

/// merge config scenarios › diverge with different dependencies config › merging with --auto-merge-resolve theirs ›
/// should not generate the config-merge file; should show the dev-dependency as it was set on main
#[test]
fn diverge_deps_config_auto_merge_resolve_theirs() {
    let (_h, w) = deps_config(Some("--auto-merge-resolve=theirs"));
    assert!(
        !merge_conflict_path(&w).exists(),
        "{}",
        w.read("merge-conflict")
    );
    assert_eq!(dep(&w, "comp1", "ramda")["version"], "0.0.21");
}

// ---------------------------------------------------------------- "other" adds a package (current === base)

/// merge config scenarios › diverge with different dependencies config when "other" adds a package (current === base)
/// › should not remove the packages it had previously via deps set
#[test]
fn other_adds_a_package_keeps_previous_deps_set() {
    let h = ws_with_comp1();
    h.bit("deps set comp1 lodash@3.3.1");
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("deps set comp1 ramda@0.0.20");
    h.bit("snap");
    h.bit("export");
    restore(&h, &main_before);
    h.bit("snap --unmodified");
    h.bit("export");
    h.bit(&format!("lane merge {R}/dev {NAS} -x --no-squash"));
    let ids = dep_ids(&h, "comp1");
    assert!(ids.contains(&"lodash".to_string()), "{ids:?}");
}

// ---------------------------------------------------------------- diverge with different auto-detected dependencies config

fn auto_detected_deps_config() -> (Helper, Helper) {
    let h = ws_with_comp1();
    h.write("comp1/index.js", "import R from 'ramda';");
    fake_package(&h, "ramda", "0.0.19");
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    fake_package(&h, "ramda", "0.0.20");
    add_policy(&h, json!({"dependencies": {"ramda": "0.0.20"}}));
    h.bit("snap");
    h.bit("export");
    restore(&h, &main_before);
    fake_package(&h, "ramda", "0.0.21");
    add_policy(&h, json!({"dependencies": {"ramda": "0.0.21"}}));
    h.bit("snap");
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "--skip-dependency-installation");
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation --ignore-config-changes"
    ));
    (h, w)
}

/// merge config scenarios › diverge with different auto-detected dependencies config › bit status should show the
/// component with an issue of MergeConfigHasConflict
#[test]
fn auto_detected_deps_config_shows_the_issue() {
    let (_h, w) = auto_detected_deps_config();
    assert!(has_merge_config_issue(&w), "{}", w.status());
}

/// merge config scenarios › diverge with different auto-detected dependencies config › fixing the conflict with ours ›
/// should show the dev-dependency as it was set on the lane
#[test]
fn auto_detected_deps_config_fix_ours() {
    let (_h, w) = auto_detected_deps_config();
    fix_merge_config_conflict(&w, "ours");
    let ramda = dep(&w, "comp1", "ramda");
    assert_eq!(ramda["version"], "0.0.20", "{ramda}");
    assert_eq!(ramda["lifecycle"], "runtime", "{ramda}");
}

/// merge config scenarios › diverge with different auto-detected dependencies config › fixing the conflict with
/// theirs › should show the dev-dependency as it was set on main
#[test]
fn auto_detected_deps_config_fix_theirs() {
    let (_h, w) = auto_detected_deps_config();
    fix_merge_config_conflict(&w, "theirs");
    assert_eq!(dep(&w, "comp1", "ramda")["version"], "0.0.21");
}

// ---------------------------------------------------------------- diverge with envs changes

const ENV_NAME: &str = "node-env";
/// (no issue to ignore: a tagged workspace env is a loaded env, see `tagged_workspace_env_is_not_a_non_loaded_env`)
const ENV_ISSUE: &str = "";

/// A tagged workspace env (`setEmptyEnv()` + tag) is a loaded env: no NonLoadedEnv issue, as in legacy.
#[test]
fn tagged_workspace_env_is_not_a_non_loaded_env() {
    let h = ws_with_comp1();
    workspace_env(&h, "empty-env");
    set_env_in_bitmap(&h, "comp1", &format!("{R}/empty-env"));
    h.bit("tag");
    let s = h.status();
    assert!(!s.to_string().contains("NonLoadedEnv"), "{s}");
}

fn env_id() -> String {
    format!("{R}/{ENV_NAME}")
}

fn envs_changes() -> (Helper, Helper) {
    envs_changes_with(false)
}

/// `explicit_main_env`: main sets comp1's env to 0.0.3 explicitly (the legacy test's commented-out
/// `setEnv('comp1', envId@0.0.3)`), which sidesteps bitx not seeing the env bump by itself.
fn envs_changes_with(explicit_main_env: bool) -> (Helper, Helper) {
    let h = ws_with_comp1();
    workspace_env(&h, ENV_NAME);
    set_env_in_bitmap(&h, "comp1", &env_id());
    h.bit(&format!("tag {ENV_ISSUE}"));
    h.bit("export");
    h.bit(&format!(
        "tag {ENV_NAME} --skip-auto-tag --unmodified {ENV_ISSUE}"
    )); // 0.0.2
    h.bit(&format!(
        "tag {ENV_NAME} --skip-auto-tag --unmodified {ENV_ISSUE}"
    )); // 0.0.3
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    set_env_in_bitmap(&h, "comp1", &format!("{}@0.0.2", env_id()));
    h.bit(&format!("snap {ENV_ISSUE}"));
    h.bit("export");
    restore(&h, &main_before);
    // comp1's workspace env is at 0.0.3 now, its last tag used 0.0.1: legacy snaps it (snapAllComponentsWithoutBuild
    // asserts something was snapped)
    if explicit_main_env {
        set_env_in_bitmap(&h, "comp1", &format!("{}@0.0.3", env_id()));
    }
    h.bit(&format!("snap {ENV_ISSUE}"));
    let staged = h.status()["stagedComponents"].clone();
    assert!(
        staged.to_string().contains("comp1"),
        "comp1 should be snapped on main: {staged}"
    );
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "--skip-dependency-installation");
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation"
    ));
    (h, w)
}

/// merge config scenarios › diverge with envs changes › bit status should show the component with an issue of
/// MergeConfigHasConflict; the conflict file should only contain env data and not dependencyResolver data
#[test]
fn envs_changes_conflict() {
    let (_h, w) = envs_changes();
    assert!(has_merge_config_issue(&w), "{}", w.status());
    let content = w.read("merge-conflict");
    assert!(content.contains(ENVS), "{content}");
    assert!(!content.contains(DEP_RESOLVER), "{content}");
}

/// merge config scenarios › diverge with envs changes › fixing the conflict with ours › should set the env according
/// to the lane; should show the dev-dependency as it was set on the lane
#[test]
fn envs_changes_fix_ours() {
    let (_h, w) = envs_changes();
    let env = env_id();
    fix_merge_config_conflict(&w, "ours");
    assert_eq!(
        must_aspect(&w, "comp1", ENVS)["config"]["env"],
        env.as_str()
    );
    assert_eq!(
        must_aspect(&w, "comp1", &format!("{env}@0.0.2"))["config"],
        json!({})
    );
    assert!(aspect(&w, "comp1", &format!("{env}@0.0.3")).is_none());
    let env_dep = dep(&w, "comp1", &format!("{env}@0.0.2"));
    assert_eq!(env_dep["version"], "0.0.2", "{env_dep}");
    assert_eq!(env_dep["lifecycle"], "dev", "{env_dep}");
    assert!(!dep_ids(&w, "comp1").contains(&format!("{env}@0.0.3")));
}

/// merge config scenarios › diverge with envs changes › fixing the conflict with theirs › should set the env according
/// to the lane (main's version); should show the dev-dependency as it was set on main
#[test]
fn envs_changes_fix_theirs() {
    let (_h, w) = envs_changes();
    let env = env_id();
    fix_merge_config_conflict(&w, "theirs");
    w.bit("status");
    assert_eq!(
        must_aspect(&w, "comp1", ENVS)["config"]["env"],
        env.as_str()
    );
    assert_eq!(
        must_aspect(&w, "comp1", &format!("{env}@0.0.3"))["config"],
        json!({})
    );
    assert!(aspect(&w, "comp1", &format!("{env}@0.0.2")).is_none());
    let env_dep = dep(&w, "comp1", &format!("{env}@0.0.3"));
    assert_eq!(env_dep["version"], "0.0.3", "{env_dep}");
    assert_eq!(env_dep["lifecycle"], "dev", "{env_dep}");
    assert!(!dep_ids(&w, "comp1").contains(&format!("{env}@0.0.2")));
}

/// The `diverge with envs changes` cases with main's env version set explicitly (see `envs_changes_with`), so bitx's
/// env config merge is covered despite the env-bump bug above: the conflict file holds env data only; ours keeps the
/// lane's env version. (Only the env entry's presence: legacy's `config: {}` vs bitx's `{__specific: true}` is left
/// to the legacy cases.)
#[test]
fn envs_changes_explicit_main_env_ours() {
    let (_h, w) = envs_changes_with(true);
    let env = env_id();
    let content = w.read("merge-conflict");
    assert!(content.contains(ENVS), "{content}");
    assert!(!content.contains(DEP_RESOLVER), "{content}");
    fix_merge_config_conflict(&w, "ours");
    assert_eq!(
        must_aspect(&w, "comp1", ENVS)["config"]["env"],
        env.as_str()
    );
    must_aspect(&w, "comp1", &format!("{env}@0.0.2"));
    assert!(aspect(&w, "comp1", &format!("{env}@0.0.3")).is_none());
    assert_eq!(
        dep(&w, "comp1", &format!("{env}@0.0.2"))["lifecycle"],
        "dev"
    );
}

/// As `envs_changes_explicit_main_env_ours`, resolved to theirs: main's env version.
#[test]
fn envs_changes_explicit_main_env_theirs() {
    let (_h, w) = envs_changes_with(true);
    let env = env_id();
    fix_merge_config_conflict(&w, "theirs");
    assert_eq!(
        must_aspect(&w, "comp1", ENVS)["config"]["env"],
        env.as_str()
    );
    must_aspect(&w, "comp1", &format!("{env}@0.0.3"));
    assert!(aspect(&w, "comp1", &format!("{env}@0.0.2")).is_none());
    assert_eq!(
        dep(&w, "comp1", &format!("{env}@0.0.3"))["version"],
        "0.0.3"
    );
}

// ---------------------------------------------------------------- other lane bumped the env VERSION only

/// merge config scenarios › other lane bumped the env VERSION only, current lane kept a workspace env › should NOT
/// sync the other lane's env version onto the lane (keep the workspace env version)
#[test]
fn other_lane_bumped_workspace_env_version_only() {
    let h = ws_with_comp1();
    workspace_env(&h, "empty-env");
    let env = format!("{R}/empty-env");
    set_env_in_bitmap(&h, "comp1", &env);
    h.bit(&format!("tag {ENV_ISSUE}"));
    h.bit("export");
    let base = snapshot(&h, "base");
    h.bit("lane create dev");
    h.bit(&format!("snap --unmodified {ENV_ISSUE}"));
    h.bit("export");
    let lane_ws = snapshot(&h, "lane");
    restore(&h, &base);
    h.bit(&format!(
        "tag empty-env --skip-auto-tag --unmodified {ENV_ISSUE}"
    )); // 0.0.2
    set_env_in_bitmap(&h, "comp1", &format!("{env}@0.0.2"));
    h.bit(&format!("tag {ENV_ISSUE}"));
    h.bit("export");
    restore(&h, &lane_ws);
    h.bit("import");
    h.bit(&format!("lane merge {MAIN} {NAS} --ignore-config-changes"));
    assert!(
        aspect(&h, "comp1", &format!("{env}@0.0.2")).is_none(),
        "{}",
        h.json("show comp1")
    );
    assert_eq!(
        must_aspect(&h, "comp1", ENVS)["config"]["env"],
        env.as_str()
    );
}

// ---------------------------------------------------------------- merge-able auto-detected deps + pre-config deps set

/// merge config scenarios › diverge with merge-able auto-detected dependencies config and pre-config explicitly set ›
/// should not delete the previously deps set
#[test]
fn mergeable_auto_detected_deps_keeps_deps_set() {
    let h = ws_with_comp1();
    h.write("comp1/index.js", "import R from 'ramda';");
    fake_package(&h, "ramda", "0.0.19");
    fake_package(&h, "lodash", "4.2.4");
    h.bit("deps set comp1 lodash@4.2.4");
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    restore(&h, &main_before);
    fake_package(&h, "ramda", "0.0.21");
    add_policy(&h, json!({"dependencies": {"ramda": "0.0.21"}}));
    h.bit("snap");
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "--skip-dependency-installation");
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation --ignore-config-changes"
    ));
    let ids = dep_ids(&w, "comp1");
    assert!(ids.contains(&"lodash".to_string()), "{ids:?}");
}

// ---------------------------------------------------------------- config unchanged, auto-dep bumped (variants)

fn variant_deps_auto_bump() -> (Helper, Helper) {
    let h = ws_with_comp1();
    h.write("comp1/index.js", "import R from 'ramda';");
    fake_package(&h, "ramda", "0.31.0");
    fake_package(&h, "@types/express", "4.17.21");
    add_to_variant(
        &h,
        "comp1",
        DEP_RESOLVER,
        json!({"policy": {"devDependencies": {"@types/express": "4.17.21"}}}),
    );
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-before-diverge");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    restore(&h, &main_before);
    fake_package(&h, "ramda", "0.32.0");
    add_policy(&h, json!({"dependencies": {"ramda": "0.32.0"}}));
    h.bit("snap");
    h.bit("export");
    let w = fresh_ws_on_dev(&h, "--skip-dependency-installation");
    fake_package(&w, "ramda", "0.31.0");
    w.bit(&format!(
        "lane merge {MAIN} {NAS} --skip-dependency-installation"
    ));
    (h, w)
}

/// merge config scenarios › diverge: lane merges main when config unchanged but auto-dep bumped (deps set via
/// variants) › should preserve the manual devDependency (force:true) in the merged config; should also include the
/// bumped auto dependency from main
#[test]
fn variant_deps_preserved_and_auto_dep_bumped() {
    let (_h, w) = variant_deps_auto_bump();
    let types = dep(&w, "comp1", "@types/express");
    assert_eq!(types["version"], "4.17.21", "{types}");
    assert_eq!(types["lifecycle"], "dev", "{types}");
    assert_eq!(dep(&w, "comp1", "ramda")["version"], "0.32.0");
}
