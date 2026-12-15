//! `bit ci merge --no-bitmap-commit` and the `bitmapAutoSync` workspace flag (e2e/harmony/ci-bitmap-auto-sync.e2e.ts).
//! The CI side tags and exports after a PR merge without committing `.bitmap` to the default branch; the developer
//! side (`"teambit.workspace/workspace": { "bitmapAutoSync": true }`) reconciles `.bitmap` with the scope's heads on
//! the first bit command after git HEAD moved, recording the synced HEAD in `.bit/last-pull-sync` (the sentinel).
//!
//! Not covered elsewhere: ci.rs covers `ci pr` / `ci merge` (with the `.bitmap` commit) but neither
//! `--no-bitmap-commit` nor the auto-sync; the ci_sync_*_legacy.rs suites are `ci sync`, a different command.
//!
//! Every scenario: a workspace whose defaultScope is a bare `file://` remote scope, a git repository with a local bare
//! `origin`, comp1 -> comp2 (-> comp3) tagged, exported, committed and pushed (legacy's `populateComponents`). Shell
//! lines run through the ci_sync drivers (common/ci_sync.rs: `bit` on PATH is the bitx under test, a git identity in
//! the case's HOME, no git-host env).
//!
//! Translation notes:
//! - A legacy `describe` is a fixture (`before`) plus cells sharing its state; here each cell is a test that builds
//!   the fixture (and replays the earlier cells it depends on), then asserts its own.
//! - `scopeHelper.cloneWorkspace()` + `getClonedWorkspace(clone)`: `clone_workspace` (a `cp -a` copy of the workspace,
//!   `.git` and `.bit` included) taken at the same point; the test then works in the copy.
//! - `helper.command.runCmd('bit ci merge …')` (throws on failure): the run must succeed. "Merged PR" in its output:
//!   the exit code plus the case-insensitive "merged pr" line bitx prints.
//! - `listParsed()` / `listRemoteScopeParsed()`: `bit list --json` / `bit list <remote> --json`.
//! - `mimicGitCloneLocalProjectHarmony()` (delete `.bit`, node_modules, `bit init`): the same steps.
//! - `helper.fs.deletePath(helper.scopes.remotePath)`: the remote scope directory removed.

use crate::ci_sync;
#[allow(unused_imports)]
use crate::common;

use ci_sync::*;
use common::*;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- helpers

/// One case: the CI workspace (`h`, also the dev workspace where legacy never clones) and its default branch.
struct Case {
    h: Helper,
    branch: String,
}

/// `setWorkspaceWithRemoteScope` + `setupGitRemote` + `setupComponentsAndInitialCommit(n)`, then (when `auto_sync`)
/// `enableBitmapAutoSync` + `commitAndPushWorkspaceJsonc`.
fn setup(n: usize, auto_sync: bool) -> Case {
    let h = Helper::with_remote(R);
    prepare_case(&h);
    let bare = h.root.join("origin.git");
    sh(&h, &format!("git init --bare {}", shell_path(&bare)));
    sh(&h, "git init");
    sh(&h, "git config --local user.name \"Test User\"");
    sh(&h, "git config --local user.email test@example.com");
    sh(&h, &format!("git remote add origin {}", shell_path(&bare)));
    h.populate_in(R, n);
    sh(&h, "bit tag");
    sh(&h, "bit export");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    sh(&h, "git add .");
    sh(&h, "git commit -m \"initial commit\"");
    let branch = sh(&h, "git branch --show-current").trim().to_string();
    sh(&h, &format!("git push -u origin {branch}"));
    if auto_sync {
        enable_bitmap_auto_sync(&h.ws);
        sh(&h, "git add workspace.jsonc");
        sh(&h, "git commit -m \"chore: enable bitmapAutoSync\"");
        sh(&h, &format!("git push origin {branch}"));
    }
    Case { h, branch }
}

/// legacy's `workspaceJsonc.addKeyValToWorkspace('bitmapAutoSync', true)`.
fn enable_bitmap_auto_sync(dir: &Path) {
    let mut ws = read_workspace_jsonc(dir)["teambit.workspace/workspace"].clone();
    ws["bitmapAutoSync"] = json!(true);
    workspace_jsonc_add_key_val(dir, "teambit.workspace/workspace", &ws);
}

/// `simulatePrMergedOnDefaultBranch`: a feature branch with `files`, merged `--no-ff` into the default branch, pushed.
fn pr_merged(h: &Helper, branch: &str, feature: &str, files: &[(&str, &str)], message: &str) {
    sh(h, &format!("git checkout -b feature/{feature}"));
    for (p, c) in files {
        h.write(p, c);
    }
    sh(h, "git add .");
    sh(h, &format!("git commit -m \"{message}\""));
    sh(h, &format!("git checkout {branch}"));
    sh(
        h,
        &format!("git merge feature/{feature} --no-ff -m \"Merge {feature}\""),
    );
    sh(h, &format!("git push origin {branch}"));
}

/// `bit ci merge <args>` (must succeed): its output.
fn ci_merge(h: &Helper, args: &str) -> String {
    let r = sh_try(h, &h.ws, &format!("bit ci merge {args}"), &[]);
    assert_eq!(r.exit_code, 0, "bit ci merge {args}:\n{}", r.output);
    r.output
}

fn sentinel(h: &Helper) -> PathBuf {
    h.ws.join(".bit").join("last-pull-sync")
}

fn sentinel_text(h: &Helper) -> String {
    fs::read_to_string(sentinel(h))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn git_head(h: &Helper) -> String {
    sh(h, "git rev-parse HEAD").trim().to_string()
}

/// The `.bitmap` entry of `name` (keyed by name, or by `<remote>/<name>`).
fn bitmap_entry(h: &Helper, name: &str) -> Value {
    let bm = h.bitmap();
    let by_key = bm
        .get(name)
        .or_else(|| bm.get(format!("{R}/{name}")))
        .cloned();
    by_key
        .or_else(|| {
            bm.as_object()
                .unwrap()
                .values()
                .find(|v| v["name"] == name)
                .cloned()
        })
        .unwrap_or(Value::Null)
}

fn bitmap_version(h: &Helper, name: &str) -> String {
    bitmap_entry(h, name)["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn list_find(list: &Value, needle: &str) -> Value {
    list.as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"].as_str().is_some_and(|i| i.contains(needle)))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `listParsed()`: the `bit list --json` entry whose id includes `needle`.
fn local_comp(h: &Helper, needle: &str) -> Value {
    list_find(&h.json("list"), needle)
}

/// `listRemoteScopeParsed()`: the `bit list <remote> --json` entry whose id includes `needle`.
fn remote_comp(h: &Helper, needle: &str) -> Value {
    list_find(&h.json(&format!("list {R}")), needle)
}

/// legacy's `expectStatusToBeClean()`: every section of `status --json` empty but componentsWithIssues and the lane ids.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if ["componentsWithIssues", "currentLaneId", "forkedLaneId"].contains(&k.as_str()) {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status.{k} should be empty: {s}");
        }
    }
}

/// legacy's `/skip ci|update .bitmap|Bit CI/i` on `git log <branch> --oneline -n 5`.
fn log_has_ci_commit(log: &str) -> bool {
    let l = log.to_lowercase();
    let update_any_bitmap = l.match_indices("update").any(|(i, _)| {
        l[i + 6..].chars().nth(1).is_some() && {
            let rest = &l[i + 6..];
            let skip = rest.chars().next().map_or(0, char::len_utf8);
            rest[skip..].starts_with("bitmap")
        }
    });
    l.contains("skip ci") || l.contains("bit ci") || update_any_bitmap
}

/// legacy's "Merged PR" closing line: bitx's "merge completed" (it says "merged PR #N" only for a pull request's merge,
/// and these merges have none)
fn merged_pr(out: &str) -> bool {
    out.contains("merge completed")
}

// ---------------------------------------------------------------- regression: workspace WITHOUT bitmapAutoSync flag

fn regression() -> (Case, String, String) {
    let c = setup(2, false);
    pr_merged(
        &c.h,
        &c.branch,
        "regression-test",
        &[("comp1/comp1.js", "console.log(\"regression\");")],
        "fix: comp1 update",
    );
    let out = ci_merge(&c.h, "");
    let log = sh(&c.h, &format!("git log {} --oneline -n 5", c.branch));
    (c, out, log)
}

#[test]
fn regression_should_complete_successfully() {
    let (_c, out, _) = regression();
    assert!(merged_pr(&out), "{out}");
}

#[test]
fn regression_should_still_create_a_ci_commit_on_the_default_branch() {
    let (_c, _, log) = regression();
    assert!(log_has_ci_commit(&log), "{log}");
}

#[test]
fn regression_should_still_tag_the_component() {
    let (c, _, _) = regression();
    assert_eq!(local_comp(&c.h, "comp1")["currentVersion"], "0.0.2");
}

// ---------------------------------------------------------------- with bitmapAutoSync enabled and --no-bitmap-commit flag

struct NoCommit {
    c: Case,
    out: String,
    origin_before: String,
    origin_after: String,
    local_after: String,
}

fn no_commit() -> NoCommit {
    let c = setup(2, true);
    pr_merged(
        &c.h,
        &c.branch,
        "no-commit-test",
        &[("comp1/comp1.js", "console.log(\"no-commit\");")],
        "feat: comp1 update for no-commit",
    );
    let origin_before = sh(&c.h, &format!("git rev-parse origin/{}", c.branch))
        .trim()
        .to_string();
    let out = ci_merge(&c.h, "--no-bitmap-commit --message \"test\"");
    let origin_after = sh(&c.h, &format!("git rev-parse origin/{}", c.branch))
        .trim()
        .to_string();
    let local_after = git_head(&c.h);
    NoCommit {
        c,
        out,
        origin_before,
        origin_after,
        local_after,
    }
}

#[test]
fn no_bitmap_commit_should_complete_successfully() {
    let n = no_commit();
    assert!(merged_pr(&n.out), "{}", n.out);
}

#[test]
fn no_bitmap_commit_should_explicitly_indicate_the_bitmap_commit_was_skipped() {
    // legacy: /Skipping .*bitmap commit|--no-bitmap-commit/i
    let n = no_commit();
    let o = n.out.to_lowercase();
    let skipping = o
        .find("skipping ")
        .is_some_and(|i| o[i..].lines().next().unwrap().contains("bitmap commit"));
    assert!(skipping || o.contains("--no-bitmap-commit"), "{}", n.out);
}

#[test]
fn no_bitmap_commit_should_not_push_any_new_commit_to_origin() {
    let n = no_commit();
    assert_eq!(n.origin_after, n.origin_before);
}

#[test]
fn no_bitmap_commit_local_head_should_equal_origin_head() {
    let n = no_commit();
    assert_eq!(n.local_after, n.origin_after);
}

#[test]
fn no_bitmap_commit_should_still_tag_the_component_locally() {
    let n = no_commit();
    assert_eq!(local_comp(&n.c.h, "comp1")["currentVersion"], "0.0.2");
}

#[test]
fn no_bitmap_commit_should_still_export_the_new_version_to_the_remote_scope() {
    let n = no_commit();
    assert_eq!(remote_comp(&n.c.h, "comp1")["localVersion"], "0.0.2");
}

// ---------------------------------------------------------------- downstream developer workspace auto-syncs after git pull

/// The CI workspace merged (scope at 0.0.2); the developer's clone taken before, still at 0.0.1.
fn downstream() -> (Case, Helper) {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "downstream-sync",
        &[("comp1/comp1.js", "console.log(\"downstream\");")],
        "feat: comp1 update for downstream sync",
    );
    ci_merge(&c.h, "--no-bitmap-commit --message \"downstream\"");
    (c, dev)
}

/// downstream + `git pull` in the developer's clone.
fn downstream_pulled() -> (Case, Helper) {
    let (c, dev) = downstream();
    sh(&dev, &format!("git pull origin {}", c.branch));
    (c, dev)
}

/// downstream_pulled + `bit status` (the first command after the pull).
fn downstream_synced() -> (Case, Helper) {
    let (c, dev) = downstream_pulled();
    dev.status();
    (c, dev)
}

#[test]
fn downstream_before_git_pull_local_bitmap_reflects_the_old_version() {
    let (_c, dev) = downstream();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.1");
}

#[test]
fn downstream_after_git_pull_the_bitmap_has_not_yet_been_updated_by_bit() {
    let (_c, dev) = downstream_pulled();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.1");
}

#[test]
fn downstream_first_command_triggers_auto_sync_updating_bitmap_to_scope_head() {
    let (_c, dev) = downstream_synced();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.2");
}

#[test]
fn downstream_first_command_writes_the_sentinel_file_recording_the_synced_git_head() {
    let (_c, dev) = downstream_synced();
    assert!(sentinel(&dev).is_file(), "no {}", sentinel(&dev).display());
    assert!(sentinel_text(&dev).contains(&git_head(&dev)));
}

#[test]
fn downstream_first_command_reports_a_clean_status() {
    let (_c, dev) = downstream_synced();
    assert_status_clean(&dev);
}

#[test]
fn downstream_first_command_leaves_bitmap_as_a_local_working_tree_modification() {
    let (_c, dev) = downstream_synced();
    let st = sh(&dev, "git status --porcelain .bitmap");
    let st = st.trim();
    assert!(
        st.starts_with('M') && st.ends_with(".bitmap"),
        "git status --porcelain .bitmap: {st:?}"
    );
}

// ---------------------------------------------------------------- auto-sync works regardless of which command runs first

/// `runAsFirstCommand`: the developer's pre-CI clone, `git pull`, `line` as its first command; comp1's `.bitmap` version.
fn run_as_first_command(line: &str) -> String {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "first-command",
        &[("comp1/comp1.js", "console.log(\"first-cmd\");")],
        "feat: comp1 update",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, &format!("git pull origin {}", c.branch));
    sh(&dev, line);
    bitmap_version(&dev, "comp1")
}

#[test]
fn bit_list_as_first_command_syncs_bitmap() {
    assert_eq!(run_as_first_command("bit list"), "0.0.2");
}

#[test]
fn bit_show_as_first_command_syncs_bitmap() {
    assert_eq!(run_as_first_command("bit show comp1"), "0.0.2");
}

#[test]
fn bit_log_as_first_command_syncs_bitmap() {
    assert_eq!(run_as_first_command("bit log comp1"), "0.0.2");
}

#[test]
fn bit_compile_as_first_command_syncs_bitmap() {
    assert_eq!(run_as_first_command("bit compile"), "0.0.2");
}

// ---------------------------------------------------------------- sentinel caching across commands at the same git HEAD

#[test]
fn sentinel_file_should_be_untouched_after_the_second_command_at_the_same_git_head() {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "sentinel-cache",
        &[("comp1/comp1.js", "console.log(\"cache\");")],
        "feat: cache test",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, &format!("git pull origin {}", c.branch));
    dev.status();
    let meta = fs::metadata(sentinel(&dev)).expect("the sentinel after the first command");
    let mtime = meta.modified().unwrap();
    let content = fs::read_to_string(sentinel(&dev)).unwrap();
    dev.json("list");
    assert_eq!(
        fs::metadata(sentinel(&dev)).unwrap().modified().unwrap(),
        mtime
    );
    assert_eq!(fs::read_to_string(sentinel(&dev)).unwrap(), content);
}

// ---------------------------------------------------------------- multiple sequential PR cycles

fn ci_cycle(h: &Helper, branch: &str, feature: &str, marker: &str, message: &str) {
    pr_merged(
        h,
        branch,
        feature,
        &[("comp1/comp1.js", &format!("console.log(\"{marker}\");"))],
        message,
    );
    ci_merge(h, "--no-bitmap-commit");
}

/// cycle 1: CI merges; a fresh copy of the pre-CI developer clone pulls and runs `bit status`. Returns the CI case,
/// the pristine clone and the synced copy.
fn cycle_1() -> (Case, Helper, Helper) {
    let c = setup(2, true);
    let pristine = clone_workspace(&c.h);
    ci_cycle(&c.h, &c.branch, "cycle-1", "cycle-1", "feat: cycle 1");
    let dev = clone_workspace(&pristine);
    sh(&dev, &format!("git pull origin {}", c.branch));
    dev.status();
    (c, pristine, dev)
}

#[test]
fn multiple_cycles_cycle_1_dev_syncs_to_0_0_2() {
    let (_c, _p, dev) = cycle_1();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.2");
}

#[test]
fn multiple_cycles_cycle_2_dev_syncs_to_0_0_3() {
    // legacy runs cycle 2's CI in the (synced) dev clone, then restores the pristine clone and pulls both cycles
    let (c, pristine, dev) = cycle_1();
    ci_cycle(&dev, &c.branch, "cycle-2", "cycle-2", "feat: cycle 2");
    let dev2 = clone_workspace(&pristine);
    sh(&dev2, &format!("git pull origin {}", c.branch));
    dev2.status();
    assert_eq!(bitmap_version(&dev2, "comp1"), "0.0.3");
}

// ---------------------------------------------------------------- continuous developer flow in the same workspace

/// Cycles 1..=n in the same workspace (CI merge, then `bit status`); each checks its version, as legacy's cells do.
fn continuous(n: usize) -> Case {
    let c = setup(2, true);
    for i in 1..=n {
        pr_merged(
            &c.h,
            &c.branch,
            &format!("cont-cycle-{i}"),
            &[("comp1/comp1.js", &format!("console.log(\"c{i}\");"))],
            &format!("feat: cycle {i}"),
        );
        ci_merge(&c.h, "--no-bitmap-commit");
        c.h.status();
        assert_eq!(
            bitmap_version(&c.h, "comp1"),
            format!("0.0.{}", i + 1),
            "cycle {i}"
        );
    }
    c
}

#[test]
fn continuous_cycle_1_bitmap_syncs_to_0_0_2() {
    continuous(1);
}

#[test]
fn continuous_cycle_2_same_workspace_syncs_to_0_0_3() {
    continuous(2);
}

#[test]
fn continuous_cycle_3_continues_advancing_without_state_corruption() {
    continuous(3);
}

#[test]
fn continuous_the_sentinel_reflects_the_latest_synced_head_after_the_chain_of_cycles() {
    // legacy's cell runs after cycles 1-3 (whose own assertions are separate cells); replay them without asserting
    let c = setup(2, true);
    for i in 1..=3 {
        pr_merged(
            &c.h,
            &c.branch,
            &format!("cont-cycle-{i}"),
            &[("comp1/comp1.js", &format!("console.log(\"c{i}\");"))],
            &format!("feat: cycle {i}"),
        );
        ci_merge(&c.h, "--no-bitmap-commit");
        c.h.status();
    }
    assert_eq!(sentinel_text(&c.h), git_head(&c.h));
}

// ---------------------------------------------------------------- developer on a git feature branch (Bit on main), merging main in

/// The teammate's PR merged on main (scope 0.0.2); the developer's pre-teammate clone on `feature/dev-work` with a
/// local commit.
fn feature_branch() -> (Case, Helper) {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "teammate-work",
        &[("comp1/comp1.js", "console.log(\"teammate\");")],
        "feat: teammate update",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, "git checkout -b feature/dev-work");
    dev.write("comp2/comp2.js", "console.log(\"dev local work\");");
    sh(&dev, "git add .");
    sh(&dev, "git commit -m \"wip: dev work on feature branch\"");
    (c, dev)
}

fn feature_branch_merged_main() -> (Case, Helper) {
    let (c, dev) = feature_branch();
    sh(&dev, &format!("git fetch origin {}", c.branch));
    sh(&dev, &format!("git merge origin/{} --no-edit", c.branch));
    (c, dev)
}

#[test]
fn feature_branch_before_merging_main_dev_bitmap_is_still_at_0_0_1() {
    let (_c, dev) = feature_branch();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.1");
}

#[test]
fn feature_branch_after_merging_main_still_on_the_feature_branch_and_bit_lane_main() {
    let (_c, dev) = feature_branch_merged_main();
    assert_eq!(
        sh(&dev, "git branch --show-current").trim(),
        "feature/dev-work"
    );
    assert_eq!(list_lanes_parsed(&dev, &dev.ws)["currentLane"], "main");
}

#[test]
fn feature_branch_first_command_after_the_merge_syncs_bitmap_to_0_0_2() {
    let (_c, dev) = feature_branch_merged_main();
    dev.status();
    assert_eq!(bitmap_version(&dev, "comp1"), "0.0.2");
}

#[test]
fn feature_branch_sentinel_records_the_feature_branch_head() {
    let (_c, dev) = feature_branch_merged_main();
    dev.status();
    assert_eq!(sentinel_text(&dev), git_head(&dev));
}

// ---------------------------------------------------------------- first bit command is `bit ci pr` on a stale feature branch

fn stale_ci_pr() -> (Case, Helper, Res) {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "teammate-merged",
        &[("comp1/comp1.js", "console.log(\"teammate\");")],
        "feat: teammate update",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, "git checkout -b feature/no-local-bit");
    dev.write("comp1/comp1.js", "console.log(\"dev\");");
    sh(&dev, "git add .");
    sh(&dev, "git commit -m \"feat: dev change\"");
    sh(&dev, "git push -u origin feature/no-local-bit");
    let pr = sh_try(
        &dev,
        &dev.ws,
        "bit ci pr --message \"stale-branch PR\"",
        &[],
    );
    (c, dev, pr)
}

#[test]
fn stale_ci_pr_bitmap_reflects_the_post_sync_version() {
    let (_c, dev, _pr) = stale_ci_pr();
    let v = bitmap_version(&dev, "comp1");
    assert!(
        v == "0.0.2" || (v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit())),
        "comp1 at {v:?}"
    );
}

#[test]
fn stale_ci_pr_completes_successfully_despite_the_stale_starting_state() {
    // legacy: "PR command executed successfully" (bitx: the exit code)
    let (_c, _dev, pr) = stale_ci_pr();
    assert_eq!(pr.exit_code, 0, "{}", pr.output);
}

#[test]
fn stale_ci_pr_creates_the_lane_and_exports_it() {
    let (_c, dev, pr) = stale_ci_pr();
    let lanes = list_remote_lanes_parsed(&dev);
    let lane = lanes["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["name"] == "feature-no-local-bit")
        .cloned();
    let lane = lane.unwrap_or_else(|| {
        panic!(
            "no remote lane feature-no-local-bit: {lanes}\n{}",
            pr.output
        )
    });
    assert_eq!(
        lane["components"].as_array().map(Vec::len),
        Some(1),
        "{lane}"
    );
}

#[test]
fn stale_ci_pr_the_sentinel_was_advanced() {
    let (_c, dev, _pr) = stale_ci_pr();
    assert!(sentinel(&dev).is_file(), "no {}", sentinel(&dev).display());
}

// ---------------------------------------------------------------- first sync after a PR introduces a brand-new component

/// A PR adding `name` (an untracked-in-scope new component) merged; CI tags it 0.0.1. Returns the CI case and the
/// workspace the cells read (`fresh_clone`: the CI workspace turned into a fresh clone; else the dev's clone pulled).
fn new_comp(name: &str, fresh_clone: bool) -> (Case, Helper) {
    let c = setup(2, true);
    let dev = if fresh_clone {
        None
    } else {
        Some(clone_workspace(&c.h))
    };
    let feature = if fresh_clone {
        "add-new-comp-clone"
    } else {
        "add-new-comp"
    };
    sh(&c.h, &format!("git checkout -b feature/{feature}"));
    c.h.write(
        &format!("{name}/{name}.js"),
        &format!("console.log(\"{name}\");"),
    );
    sh(&c.h, &format!("bit add {name}"));
    sh(&c.h, "git add .");
    sh(&c.h, &format!("git commit -m \"feat: add {name}\""));
    sh(&c.h, &format!("git checkout {}", c.branch));
    sh(
        &c.h,
        &format!("git merge feature/{feature} --no-ff -m \"Merge {feature}\""),
    );
    sh(&c.h, &format!("git push origin {}", c.branch));
    ci_merge(&c.h, "--no-bitmap-commit");
    match dev {
        Some(dev) => {
            sh(&dev, &format!("git pull origin {}", c.branch));
            (c, dev)
        }
        None => {
            // mimicGitCloneLocalProjectHarmony: .bit and node_modules gone, `bit init`; then the working tree reset
            // to origin's HEAD and the remote scope added
            settle();
            c.h.remove(".bit");
            if c.h.path("node_modules").exists() {
                c.h.remove("node_modules");
            }
            sh(&c.h, "bit init");
            sh(&c.h, &format!("git fetch origin {}", c.branch));
            sh(&c.h, &format!("git reset --hard origin/{}", c.branch));
            add_remote_scope(&c.h, &c.h.ws);
            // the cells read this workspace; a copy is an independent handle on the identical state
            let ws = clone_workspace(&c.h);
            (c, ws)
        }
    }
}

fn assert_unsynced_new(h: &Helper, name: &str) {
    let e = bitmap_entry(h, name);
    assert!(!e.is_null(), "{name} should be in .bitmap: {}", h.bitmap());
    assert_eq!(e["scope"].as_str().unwrap_or_default(), "", "{e}");
    assert_eq!(e["version"].as_str().unwrap_or_default(), "", "{e}");
}

fn assert_promoted(h: &Helper, name: &str) {
    let e = bitmap_entry(h, name);
    assert!(!e.is_null(), "{name} should be in .bitmap: {}", h.bitmap());
    assert_eq!(e["scope"], R, "{e}");
    assert_eq!(e["version"], "0.0.1", "{e}");
}

#[test]
fn new_comp_after_pull_bitmap_entry_has_no_scope_or_version_yet() {
    let (_c, dev) = new_comp("comp-new", false);
    assert_unsynced_new(&dev, "comp-new");
}

#[test]
fn new_comp_first_command_promotes_it_to_its_tagged_state() {
    let (_c, dev) = new_comp("comp-new", false);
    dev.status();
    assert_promoted(&dev, "comp-new");
}

#[test]
fn new_comp_bit_list_shows_it_at_0_0_1() {
    let (_c, dev) = new_comp("comp-new", false);
    dev.status();
    assert_eq!(local_comp(&dev, "comp-new")["currentVersion"], "0.0.1");
}

#[test]
fn fresh_clone_bitmap_shows_the_new_component_in_its_untagged_form() {
    let (_c, ws) = new_comp("comp-new-clone", true);
    assert_unsynced_new(&ws, "comp-new-clone");
}

#[test]
fn fresh_clone_first_command_promotes_the_new_component_to_its_tagged_state() {
    let (_c, ws) = new_comp("comp-new-clone", true);
    ws.status();
    assert_promoted(&ws, "comp-new-clone");
}

// ---------------------------------------------------------------- developer on a Bit lane: auto-sync is skipped

fn on_lane() -> (Case, String) {
    let c = setup(2, true);
    sh(&c.h, "bit lane create feature-lane");
    let before = sentinel_text(&c.h);
    c.h.write("comp1/comp1.js", "console.log(\"on lane\");");
    sh(&c.h, "git add .");
    sh(&c.h, "git commit -m \"wip on lane\"");
    c.h.status();
    (c, before)
}

#[test]
fn on_lane_we_are_on_the_bit_lane_not_main() {
    let (c, _) = on_lane();
    assert_eq!(
        list_lanes_parsed(&c.h, &c.h.ws)["currentLane"],
        "feature-lane"
    );
}

#[test]
fn on_lane_sentinel_did_not_advance_to_the_lane_side_git_head() {
    let (c, before) = on_lane();
    let after = sentinel_text(&c.h);
    assert_eq!(after, before);
    assert_ne!(after, git_head(&c.h));
}

// ---------------------------------------------------------------- --no-bitmap-commit CLI flag without the workspace flag

fn cli_flag_only() -> (Case, String, String) {
    let c = setup(2, false);
    pr_merged(
        &c.h,
        &c.branch,
        "cli-flag-only",
        &[("comp1/comp1.js", "console.log(\"cli-only\");")],
        "feat: cli flag only",
    );
    let before = sh(&c.h, &format!("git rev-parse origin/{}", c.branch))
        .trim()
        .to_string();
    ci_merge(&c.h, "--no-bitmap-commit");
    let after = sh(&c.h, &format!("git rev-parse origin/{}", c.branch))
        .trim()
        .to_string();
    (c, before, after)
}

#[test]
fn cli_flag_only_should_skip_the_commit() {
    let (_c, before, after) = cli_flag_only();
    assert_eq!(after, before);
}

#[test]
fn cli_flag_only_should_still_tag_and_export_to_remote_scope() {
    let (c, _, _) = cli_flag_only();
    assert_eq!(remote_comp(&c.h, "comp1")["localVersion"], "0.0.2");
}

#[test]
fn cli_flag_only_should_not_create_a_sentinel_file() {
    let (c, _, _) = cli_flag_only();
    assert!(!sentinel(&c.h).exists());
}

// ---------------------------------------------------------------- multiple components: all bitmap entries mirror scope HEAD

fn multi_comp() -> (Case, Helper) {
    let c = setup(3, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "multi-comp",
        &[
            ("comp1/comp1.js", "console.log(\"c1 updated\");"),
            ("comp3/comp3.js", "console.log(\"c3 updated\");"),
        ],
        "feat: update components",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, &format!("git pull origin {}", c.branch));
    dev.status();
    (c, dev)
}

#[test]
fn multi_comp_every_component_in_the_bitmap_should_match_its_scope_head() {
    let (_c, dev) = multi_comp();
    let remote = dev.json(&format!("list {R}"));
    let local = dev.json("list");
    let local = local.as_array().unwrap();
    assert!(!local.is_empty());
    for l in local {
        let Some(r) = remote
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == l["id"])
        else {
            continue;
        };
        assert_eq!(
            l["currentVersion"], r["localVersion"],
            "bitmap version for {} does not match its scope HEAD",
            l["id"]
        );
    }
}

#[test]
fn multi_comp_the_modified_components_should_be_at_the_new_tag() {
    let (_c, dev) = multi_comp();
    assert_eq!(local_comp(&dev, "comp1")["currentVersion"], "0.0.2");
    assert_eq!(local_comp(&dev, "comp3")["currentVersion"], "0.0.2");
}

#[test]
fn multi_comp_status_should_be_clean_across_all_components() {
    let (_c, dev) = multi_comp();
    assert_status_clean(&dev);
}

// ---------------------------------------------------------------- workspace without git: graceful skip

fn no_git() -> Helper {
    let h = Helper::with_remote(R);
    prepare_case(&h);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    enable_bitmap_auto_sync(&h.ws);
    h
}

#[test]
fn no_git_bit_status_should_run_successfully_without_erroring_on_the_missing_git() {
    let h = no_git();
    let out = h.bit("status");
    for bad in ["error", "Error", "ENOENT"] {
        assert!(!out.contains(bad), "{out}");
    }
}

#[test]
fn no_git_should_not_create_a_sentinel_file() {
    let h = no_git();
    h.bit("status");
    assert!(!h.ws.join(".bit").join("last-pull-sync").exists());
}

#[test]
fn no_git_bit_list_should_report_the_locally_known_version() {
    let h = no_git();
    h.bit("status");
    assert_eq!(local_comp(&h, "comp1")["currentVersion"], "0.0.1");
}

// ---------------------------------------------------------------- git HEAD changed but no actual scope-vs-bitmap drift

fn no_drift() -> (Case, Helper, Value) {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    c.h.write("README.md", "# updated docs only\n");
    sh(&c.h, "git add README.md");
    sh(&c.h, "git commit -m \"docs: update readme\"");
    sh(&c.h, &format!("git push origin {}", c.branch));
    let before = dev.bitmap();
    sh(&dev, &format!("git pull origin {}", c.branch));
    dev.status();
    (c, dev, before)
}

#[test]
fn no_drift_bitmap_should_be_identical_to_before_the_sync() {
    let (_c, dev, before) = no_drift();
    assert_eq!(dev.bitmap(), before);
}

#[test]
fn no_drift_the_sentinel_should_still_advance_to_the_current_git_head() {
    let (_c, dev, _) = no_drift();
    assert!(sentinel(&dev).is_file(), "no {}", sentinel(&dev).display());
    assert_eq!(sentinel_text(&dev), git_head(&dev));
}

// ---------------------------------------------------------------- graceful degradation when the remote scope is unreachable

fn unreachable_remote() -> (Case, Helper, Value) {
    let c = setup(2, true);
    let dev = clone_workspace(&c.h);
    pr_merged(
        &c.h,
        &c.branch,
        "remote-unreachable",
        &[("comp1/comp1.js", "console.log(\"unreachable\");")],
        "feat: simulate remote loss",
    );
    ci_merge(&c.h, "--no-bitmap-commit");
    sh(&dev, &format!("git pull origin {}", c.branch));
    settle();
    fs::remove_dir_all(c.h.root.join(R)).unwrap();
    let before = dev.bitmap();
    (c, dev, before)
}

#[test]
fn unreachable_remote_bit_status_should_complete_without_throwing() {
    let (_c, dev, _) = unreachable_remote();
    sh(&dev, "bit status");
}

#[test]
fn unreachable_remote_local_bitmap_should_not_be_corrupted() {
    let (_c, dev, before) = unreachable_remote();
    // legacy's cell runs after `bit status` (the previous cell)
    sh(&dev, "bit status");
    let after = dev.bitmap();
    for k in before
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('$'))
    {
        assert!(after.get(k).is_some(), "{k} missing from .bitmap: {after}");
    }
}

// ---------------------------------------------------------------- bitmapAutoSync enabled but the commit + push `ci merge`

fn transitional() -> (Case, String) {
    let c = setup(2, true);
    pr_merged(
        &c.h,
        &c.branch,
        "transitional",
        &[("comp1/comp1.js", "console.log(\"transitional\");")],
        "feat: transitional path",
    );
    let out = ci_merge(&c.h, "--message \"transitional\"");
    (c, out)
}

#[test]
fn transitional_commit_and_push_still_works_without_no_bitmap_commit() {
    let (c, out) = transitional();
    assert!(merged_pr(&out), "{out}");
    let log = sh(&c.h, &format!("git log {} --oneline -n 5", c.branch));
    assert!(log_has_ci_commit(&log), "{log}");
}

#[test]
fn transitional_component_is_tagged_and_exported() {
    let (c, _) = transitional();
    assert_eq!(remote_comp(&c.h, "comp1")["localVersion"], "0.0.2");
}
