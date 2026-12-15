//! `bit ci pr` / `bit ci merge` (legacy's e2e/harmony/ci-commands.e2e.ts), one test per legacy `it`. ci.rs has
//! bitx's own smaller ci flows (lane naming, --dry-run, nothing-to-snap, BIT-BUMP-MINOR, `ci verify`, `status
//! --strict`); none of them is shaped like a legacy `it`, so every case of the legacy suite is here. The `ci sync`
//! suites are ported separately (ci_sync_*_legacy.rs).
//!
//! Every case replays its legacy `describe`'s `before` (a workspace with a `file://` bare scope as the remote, a
//! local bare git repository as `origin`, components tagged, exported, committed and pushed), then asserts.
//!
//! Translation notes:
//! - `listLanesParsed()`: `lane list --json` (bitx lists main first, so lanes are found by name, not index);
//!   `listRemoteLanesParsed()`: `lane list --remote <scope> --json`; `bit lane show <id> --remote --json`: the same.
//! - `listParsed()` `currentVersion`: `list --json`. `listRemoteScopeParsed()` `localVersion` (bitx has no `bit list
//!   <remote>`): the version a fresh workspace imports of the component (`import <id> -x`, its `.bitmap` version) -
//!   the remote's latest.
//! - `logParsed(id)` last entry: `log --json`'s newest entry (by date; bitx lists newest first).
//! - `importLane('feature-test-pr')` in a fresh workspace: `lane import remote-scope/feature-test-pr -x` (bitx needs
//!   the lane's full id; legacy completes the default scope).
//! - "should complete successfully" (`PR command executed successfully`, `Merged PR`): the command's exit code.
//!   Cases whose only legacy assertion is a progress line (temporary-lane creation, "reusing it", "Skipping git
//!   push", "Skipping workspace restore", "PR branch is behind", "Skipping tasks from commit message") keep it,
//!   case-insensitively (bitx's lines are lowercase).
//! - "changed components (1)" / "auto-tagged dependents:" (ci merge's tag summary): `status --json` right before
//!   the merge - comp3 the only modified component, comp1 and comp2 auto-tag pending.
//! - `bitx init` after `.bit` is removed in a git repository creates the local scope in `.git/bit` (as legacy
//!   does); `addRemoteScope()` writes the remote into that scope.json.
//! - `helper.npm.addFakeNpmPackage(name, version)`: a package.json + index.js under node_modules.
//! - `showAspectConfig(id, aspect)`: the aspect's entry in `show --json`'s configuration section.
//! - `catVersionHistory(id)`: `cat-object` of the VersionHistory object (`sha1("<id>:VersionHistory")`).
//! - `helper.scopeHelper.cloneWorkspace()` / `getClonedWorkspace()`: `cp -R` of the workspace directory (and back).
//! - `mimicGitCloneLocalProjectHarmony()`: `.bit` and node_modules removed, `bit init` again.
//! - "multi-workspace scenario" has no `setWorkspaceWithRemoteScope()` in legacy (it reuses the previous describe's
//!   workspace); here it starts from a fresh workspace + remote + origin like the others.
//! - `bit scope set <other> comp2` (bitx has no `scope` command): `add comp2 --scope <other>`, the same `.bitmap`
//!   entry for a new component.
//! - The three "concurrent runners" describes serve the remote over http (`bit start`) in legacy; here
//!   `bitx scope serve` serves it (`serve_remote`) and both runners export to it. Legacy's `--build` there only
//!   widens the window in which both runners have snapped but not exported; the runners here run without it,
//!   started together.
//! - `ci pr --build` runs bitx's local pipeline (compile, tests, PackComponents) in the job; ExtractSchema and
//!   PublishComponents aren't in it, so the case asserting they run stays ignored.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

// ---------------------------------------------------------------- helpers

fn git_at(dir: &Path, args: &[&str]) -> Run {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("GITHUB_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    Run {
        out: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        ok: out.status.success(),
    }
}

fn git(h: &Helper, args: &[&str]) -> String {
    let r = git_at(&h.ws, args);
    assert!(r.ok, "git {} failed: {}", args.join(" "), r.out);
    r.out.trim().to_string()
}

/// `bit <args>` in another directory of the case (a cloned workspace).
fn bit_at(h: &Helper, dir: &Path, args: &[&str]) -> Run {
    let out = Command::new(bin())
        .args(args)
        .current_dir(dir)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env_remove("BITX_DEBUG")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
        ok: out.status.success(),
    }
}

fn bit_ok(h: &Helper, dir: &Path, args: &[&str]) -> String {
    let r = bit_at(h, dir, args);
    assert!(
        r.ok,
        "bit {} (in {}) failed:\n{}",
        args.join(" "),
        dir.display(),
        r.out
    );
    r.out
}

/// `setupGitRemote()`: a bare git repository as `origin`, the workspace a git repository.
fn setup_git_remote(h: &Helper) -> PathBuf {
    let bare = h.root.join("origin.git");
    let r = git_at(
        &h.root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    assert!(r.ok, "{}", r.out);
    git(h, &["init", "-q", "-b", "main"]);
    git(h, &["remote", "add", "origin", bare.to_str().unwrap()]);
    bare
}

/// `setupComponentsAndInitialCommit(n)`: comp1 -> comp2 -> … compN tagged, exported, committed and pushed. The
/// default branch.
fn setup_components_and_initial_commit(h: &Helper, n: usize) -> String {
    h.populate_in(R, n);
    h.bit("tag -m tag-message");
    h.bit("export");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(h, &["add", "."]);
    git(h, &["commit", "-q", "-m", "initial commit"]);
    let branch = git(h, &["branch", "--show-current"]);
    git(h, &["push", "-q", "-u", "origin", &branch]);
    branch
}

/// `setWorkspaceWithRemoteScope()` + `setupGitRemote()` + `setupComponentsAndInitialCommit(n)`.
fn repo(n: usize) -> (Helper, String) {
    let h = Helper::with_remote(R);
    setup_git_remote(&h);
    let branch = setup_components_and_initial_commit(&h, n);
    (h, branch)
}

/// Write `file`, `git add` it and commit with `message`.
fn commit_file(h: &Helper, file: &str, content: &str, message: &str) {
    h.write(file, content);
    git(h, &["add", "."]);
    git(h, &["commit", "-q", "-m", message]);
}

fn lanes(h: &Helper) -> Value {
    h.json("lane list")
}

fn current_lane(h: &Helper) -> String {
    lanes(h)["currentLane"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn lane_named(list: &Value, name: &str) -> Option<Value> {
    list["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["name"] == name || l["id"]["name"] == name)
        .cloned()
}

fn remote_lanes(h: &Helper) -> Value {
    h.json(&format!("lane list --remote {R}"))
}

fn remote_lane_names(h: &Helper) -> Vec<String> {
    remote_lanes(h)["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().map(String::from))
        .collect()
}

fn components_len(lane: &Value) -> usize {
    lane["components"].as_array().map_or(0, Vec::len)
}

/// `listParsed()` `currentVersion` of `<R>/<name>`.
fn current_version(h: &Helper, name: &str) -> String {
    h.listed(&format!("{R}/{name}"))["currentVersion"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// `listRemoteScopeParsed()` `localVersion`: the version a fresh workspace imports of `<R>/<name>`.
fn remote_version(h: &Helper, name: &str) -> String {
    let n = NEXT_WS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let other = h.another_workspace(&format!("probe-{n}"), R);
    let r = other.run(&format!("import {R}/{name} -x"));
    if !r.ok {
        return format!("<not importable: {}>", r.out);
    }
    other.bitmap()[name]["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

static NEXT_WS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `logParsed(id)`'s last entry (the newest).
fn newest_log(h: &Helper, id: &str) -> Value {
    newest_log_at(h, &h.ws, id)
}

fn newest_log_at(h: &Helper, dir: &Path, id: &str) -> Value {
    let log = log_at(h, dir, id);
    log.into_iter()
        .max_by_key(|e| {
            e["date"]
                .as_str()
                .and_then(|d| d.parse::<u64>().ok())
                .unwrap_or(0)
        })
        .unwrap_or(Value::Null)
}

fn log_at(h: &Helper, dir: &Path, id: &str) -> Vec<Value> {
    let out = bit_ok(h, dir, &["log", id, "--json"]);
    let v: Value = serde_json::from_str(&out[out.find('[').unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("log {id} --json: {e}\n{out}"));
    v.as_array().cloned().unwrap_or_default()
}

/// `expectStatusToBeClean(except)`: every section of legacy's `status --json` empty, except componentsWithIssues.
fn assert_status_clean_except(h: &Helper, except: &[&str]) {
    let s = h.status();
    for k in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "unavailableOnMain",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "outdatedComponents",
        "mergePendingComponents",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "localOnly",
        "pendingUpdatesFromMain",
        "updatesFromForked",
        "workspaceIssues",
        "pendingUpdateDependents",
    ] {
        if except.contains(&k) {
            continue;
        }
        assert!(
            s[k].as_array().map_or(true, Vec::is_empty),
            "status.{k} should be empty: {s}"
        );
    }
}

fn assert_status_clean(h: &Helper) {
    assert_status_clean_except(h, &[]);
}

/// `npm.addFakeNpmPackage(name, version)`.
fn fake_npm_package(h: &Helper, name: &str, version: &str) {
    h.write(
        &format!("node_modules/{name}/package.json"),
        &format!(r#"{{"name": "{name}", "version": "{version}"}}"#),
    );
    h.write(
        &format!("node_modules/{name}/index.js"),
        "module.exports = {};",
    );
}

/// `//` and `/* */` comments and trailing commas out of JSONC (not inside strings).
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars, mut in_str) = (String::new(), s.chars().peekable(), false);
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
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for n in chars.by_ref() {
                if n == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = ' ';
            for n in chars.by_ref() {
                if prev == '*' && n == '/' {
                    break;
                }
                prev = n;
            }
        } else {
            out.push(c);
        }
    }
    let re: Vec<char> = out.chars().collect();
    let mut cleaned = String::new();
    for (i, c) in re.iter().enumerate() {
        if *c == ','
            && matches!(
                re[i + 1..].iter().find(|c| !c.is_whitespace()),
                Some('}') | Some(']')
            )
        {
            continue;
        }
        cleaned.push(*c);
    }
    cleaned
}

fn read_ws_jsonc(h: &Helper) -> Value {
    let text = h.read("workspace.jsonc");
    serde_json::from_str(&text)
        .unwrap_or_else(|_| serde_json::from_str(&strip_jsonc(&text)).expect("workspace.jsonc"))
}

/// `workspaceJsonc.addPolicyToDependencyResolver({ dependencies: { name: version } })`.
fn add_policy_dep(h: &Helper, name: &str, version: &str) {
    let mut v = read_ws_jsonc(h);
    let dr = &mut v[DR];
    if !dr.is_object() {
        *dr = json!({});
    }
    if !dr["policy"].is_object() {
        dr["policy"] = json!({});
    }
    if !dr["policy"]["dependencies"].is_object() {
        dr["policy"]["dependencies"] = json!({});
    }
    dr["policy"]["dependencies"][name] = Value::String(version.to_string());
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `showAspectConfig(id, aspect)`.
fn aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    let s = h.json(&format!("show {id}"));
    let conf = s
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null);
    conf.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == aspect)
        .cloned()
        .unwrap_or_else(|| panic!("no {aspect} in show {id}: {conf}"))
}

/// `showAspectConfig(id, dependency-resolver).data.dependencies` entry `dep`, if any.
fn dr_dep(h: &Helper, id: &str, dep: &str) -> Option<Value> {
    let c = aspect_config(h, id, DR);
    c["data"]["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"] == dep)
        .cloned()
}

/// A copy of `from` at `to`, once bitx's background remote refresh in `from` (`.bit/.bitx-refresh.pid`) is done.
fn copy_dir(from: &Path, to: &Path) {
    for _ in 0..200 {
        if !from.join(".bit/.bitx-refresh.pid").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = fs::remove_dir_all(to);
    let out = Command::new(posix_tool("cp"))
        .arg("-R")
        .arg(from)
        .arg(to)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cp -R {} {}: {}",
        from.display(),
        to.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `scopeHelper.cloneWorkspace()`: a copy of the workspace directory.
fn clone_workspace(h: &Helper, name: &str) -> PathBuf {
    let to = h.root.join(name);
    copy_dir(&h.ws, &to);
    to
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// `switchLocalLane(lane)`.
fn switch_local_lane(h: &Helper, lane: &str) {
    h.bit(&format!("switch {lane} -x"));
}

// ---------------------------------------------------------------- bit ci pr workflow

fn ci_pr_workflow() -> (Helper, Run) {
    let (h, _) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/test-pr"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"updated component\");",
        "feat: update component",
    );
    let pr = h.run("ci pr --message \"test pr message\"");
    (h, pr)
}

/// bit ci pr workflow › should complete successfully.
#[test]
fn pr_workflow_completes_successfully() {
    let (_h, pr) = ci_pr_workflow();
    assert!(pr.ok, "{}", pr.out);
}

/// bit ci pr workflow › should use a random-suffix temporary lane (default flow, no --keep-lane).
#[test]
fn pr_workflow_uses_a_random_suffix_temporary_lane() {
    let (_h, pr) = ci_pr_workflow();
    let out = lower(&pr.out);
    let marker = format!("created temporary lane {R}/feature-test-pr-");
    let at = out
        .find(&marker)
        .unwrap_or_else(|| panic!("no temporary lane in:\n{}", pr.out));
    let suffix: String = out[at + marker.len()..]
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    assert!(!suffix.is_empty(), "{}", pr.out);
}

/// bit ci pr workflow › should create a lane with the components and switch back to main.
#[test]
fn pr_workflow_creates_a_lane_and_switches_back_to_main() {
    let (h, pr) = ci_pr_workflow();
    assert!(pr.ok, "{}", pr.out);
    let l = lanes(&h);
    assert_eq!(l["currentLane"], "main", "{l}");
    assert_eq!(l["lanes"].as_array().map_or(0, Vec::len), 2, "{l}");
    let lane =
        lane_named(&l, "feature-test-pr").unwrap_or_else(|| panic!("no feature-test-pr: {l}"));
    assert_eq!(components_len(&lane), 1, "{lane}");
}

/// bit ci pr workflow › should export the lane to the remote.
#[test]
fn pr_workflow_exports_the_lane_to_the_remote() {
    let (h, pr) = ci_pr_workflow();
    assert!(pr.ok, "{}", pr.out);
    let rl = remote_lanes(&h);
    assert_eq!(rl["lanes"][0]["name"], "feature-test-pr", "{rl}");
    assert_eq!(components_len(&rl["lanes"][0]), 1, "{rl}");
}

fn ci_pr_workflow_imported() -> (Helper, Helper) {
    let (h, pr) = ci_pr_workflow();
    assert!(pr.ok, "{}", pr.out);
    let other = h.another_workspace("ws2", R);
    other.bit(&format!("lane import {R}/feature-test-pr -x"));
    (h, other)
}

/// bit ci pr workflow › importing the lane to a new workspace › should import the lane successfully.
#[test]
fn pr_workflow_lane_imports_into_a_new_workspace() {
    let (_h, other) = ci_pr_workflow_imported();
    assert_eq!(current_lane(&other), "feature-test-pr");
}

/// bit ci pr workflow › importing the lane to a new workspace › should save the git message into the snap message.
#[test]
fn pr_workflow_saves_the_message_into_the_snap() {
    let (_h, other) = ci_pr_workflow_imported();
    let last = newest_log(&other, "comp1");
    assert!(
        last["message"]
            .as_str()
            .unwrap_or_default()
            .contains("test pr message"),
        "{last}"
    );
}

// ---------------------------------------------------------------- --skip-cleanup (temp-lane flow)

fn skip_cleanup_temp() -> (Helper, Run) {
    let (h, _) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/skip-cleanup-temp"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"updated component\");",
        "feat: update component",
    );
    let pr = h.run("ci pr --skip-cleanup --message \"skip cleanup pr\"");
    (h, pr)
}

/// bit ci pr --skip-cleanup leaves the workspace on the PR lane (default/temp-lane flow) › should complete
/// successfully.
#[test]
fn skip_cleanup_temp_completes_successfully() {
    let (_h, pr) = skip_cleanup_temp();
    assert!(pr.ok, "{}", pr.out);
}

/// … (default/temp-lane flow) › should report that it skipped the workspace restore.
#[test]
fn skip_cleanup_temp_reports_skipping_the_restore() {
    let (_h, pr) = skip_cleanup_temp();
    assert!(
        lower(&pr.out).contains("skipping workspace restore"),
        "{}",
        pr.out
    );
}

/// … (default/temp-lane flow) › should leave the workspace on the PR lane instead of switching back to main.
#[test]
fn skip_cleanup_temp_leaves_the_workspace_on_the_pr_lane() {
    let (h, pr) = skip_cleanup_temp();
    assert!(pr.ok, "{}", pr.out);
    assert_eq!(current_lane(&h), "feature-skip-cleanup-temp", "{}", pr.out);
}

/// … (default/temp-lane flow) › should still export the lane to the remote.
#[test]
fn skip_cleanup_temp_still_exports_the_lane() {
    let (h, pr) = skip_cleanup_temp();
    assert!(pr.ok, "{}", pr.out);
    assert!(
        remote_lane_names(&h).contains(&"feature-skip-cleanup-temp".to_string()),
        "{}",
        remote_lanes(&h)
    );
}

// ---------------------------------------------------------------- --keep-lane --skip-cleanup

fn skip_cleanup_keep() -> (Helper, Run) {
    let (h, _) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/skip-cleanup-keep"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"updated component\");",
        "feat: update component",
    );
    let pr = h.run("ci pr --keep-lane --skip-cleanup --message \"skip cleanup pr\"");
    (h, pr)
}

/// bit ci pr --keep-lane --skip-cleanup leaves the workspace on the PR lane › should complete successfully and
/// report skipping the restore.
#[test]
fn skip_cleanup_keep_completes_and_reports_skipping_the_restore() {
    let (_h, pr) = skip_cleanup_keep();
    assert!(pr.ok, "{}", pr.out);
    assert!(
        lower(&pr.out).contains("skipping workspace restore"),
        "{}",
        pr.out
    );
}

/// bit ci pr --keep-lane --skip-cleanup … › should leave the workspace on the PR lane instead of switching back to
/// main.
#[test]
fn skip_cleanup_keep_leaves_the_workspace_on_the_pr_lane() {
    let (h, pr) = skip_cleanup_keep();
    assert!(pr.ok, "{}", pr.out);
    assert_eq!(current_lane(&h), "feature-skip-cleanup-keep", "{}", pr.out);
}

// ---------------------------------------------------------------- --skip-tasks

fn skip_tasks_run(branch: &str, content: &str, msg: &str, flags: &str) -> (Helper, Run) {
    let (h, _) = repo(2);
    git(&h, &["checkout", "-q", "-b", branch]);
    commit_file(&h, "comp1/comp1.js", content, msg);
    // legacy's `runCmd` throws on a non-zero exit: the describe's `before` fails with the run
    let pr = h.run(&format!("ci pr --build --keep-lane {flags}"));
    assert!(pr.ok, "{}", pr.out);
    (h, pr)
}

fn skip_tasks_control() -> (Helper, Run) {
    skip_tasks_run(
        "feature/skip-tasks-control",
        "console.log(\"control\");",
        "feat: control",
        "--message \"control pr\"",
    )
}

fn skip_tasks_skip() -> (Helper, Run) {
    skip_tasks_run(
        "feature/skip-tasks-skip",
        "console.log(\"skipped\");",
        "feat: skip",
        "--skip-tasks ExtractSchema,PublishComponents --message \"skip tasks pr\"",
    )
}

/// bit ci pr --skip-tasks omits the named tasks from the snap pipeline › runs ExtractSchema and PublishComponents by
/// default (control).
#[test]
fn skip_tasks_control_runs_schema_and_publish() {
    let (_h, pr) = skip_tasks_control();
    assert!(pr.out.contains("ExtractSchema"), "{}", pr.out);
    assert!(pr.out.contains("PublishComponents"), "{}", pr.out);
}

/// bit ci pr --skip-tasks … › completes successfully with --skip-tasks.
#[test]
fn skip_tasks_completes_successfully() {
    let (_h, pr) = skip_tasks_skip();
    assert!(pr.ok, "{}", pr.out);
}

/// bit ci pr --skip-tasks … › does not run the skipped tasks.
#[test]
fn skip_tasks_does_not_run_the_skipped_tasks() {
    let (_h, pr) = skip_tasks_skip();
    assert!(!pr.out.contains("ExtractSchema"), "{}", pr.out);
    assert!(!pr.out.contains("PublishComponents"), "{}", pr.out);
}

/// bit ci pr --skip-tasks … › still runs the non-skipped pipeline tasks (e.g. PackComponents).
#[test]
fn skip_tasks_still_runs_pack() {
    let (_h, pr) = skip_tasks_skip();
    assert!(pr.out.contains("PackComponents"), "{}", pr.out);
}

// ---------------------------------------------------------------- [skip-tasks: …] commit-message token

fn skip_tasks_token() -> (Helper, Run) {
    skip_tasks_run(
        "feature/skip-tasks-token",
        "console.log(\"token\");",
        "feat: ui change [skip-tasks: ExtractSchema,PublishComponents]",
        "",
    )
}

/// bit ci pr skips tasks named by a [skip-tasks: ...] commit-message token › reports it is skipping tasks from the
/// commit message.
#[test]
fn skip_tasks_token_reports_skipping_from_the_commit_message() {
    let (_h, pr) = skip_tasks_token();
    assert!(
        lower(&pr.out).contains("skipping tasks from commit message"),
        "{}",
        pr.out
    );
}

/// … [skip-tasks: ...] commit-message token › does not run the tasks named by the token.
#[test]
fn skip_tasks_token_does_not_run_the_named_tasks() {
    let (_h, pr) = skip_tasks_token();
    assert!(!pr.out.contains("[Schema: ExtractSchema]"), "{}", pr.out);
    assert!(!pr.out.contains("[Pkg: PublishComponents]"), "{}", pr.out);
}

/// … [skip-tasks: ...] commit-message token › still runs the non-skipped pipeline tasks (e.g. PackComponents).
#[test]
fn skip_tasks_token_still_runs_pack() {
    let (_h, pr) = skip_tasks_token();
    assert!(pr.out.contains("[Pkg: PackComponents]"), "{}", pr.out);
}

/// … [skip-tasks: ...] commit-message token › completes successfully.
#[test]
fn skip_tasks_token_completes_successfully() {
    let (_h, pr) = skip_tasks_token();
    assert!(pr.ok, "{}", pr.out);
}

// ---------------------------------------------------------------- reuses the existing remote lane

struct Reuse {
    h: Helper,
    first: Run,
    second: Run,
    comp3_head_first: String,
    comp3_head_second: String,
}

fn comp3_remote_lane_head(h: &Helper) -> String {
    let lane = h.json(&format!("lane show {R}/feature-reuse-lane-test --remote"));
    let c = lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|i| i.ends_with("/comp3") || i.contains("/comp3@"))
        })
        .unwrap_or_else(|| panic!("comp3 was not found on the reused lane: {lane}"));
    c["head"].as_str().unwrap_or_default().to_string()
}

fn reuse() -> Reuse {
    let (h, _) = repo(3);
    git(&h, &["checkout", "-q", "-b", "feature/reuse-lane-test"]);
    commit_file(
        &h,
        "comp3/comp3.js",
        "console.log(\"first commit\");",
        "feat: first commit",
    );
    let first = h.run("ci pr --keep-lane --message first");
    assert!(first.ok, "{}", first.out);
    let comp3_head_first = comp3_remote_lane_head(&h);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"second commit\");",
        "feat: second commit",
    );
    let second = h.run("ci pr --keep-lane --message second");
    assert!(second.ok, "{}", second.out);
    let comp3_head_second = comp3_remote_lane_head(&h);
    Reuse {
        h,
        first,
        second,
        comp3_head_first,
        comp3_head_second,
    }
}

/// bit ci pr reuses the existing remote lane across subsequent PR commits › should report that the lane was reused
/// on the second run.
#[test]
fn reuse_reports_the_lane_was_reused() {
    let r = reuse();
    let out = lower(&r.second.out);
    // legacy: /Lane .+\/feature-reuse-lane-test exists on remote, reusing it/ (bitx: "exists on the remote")
    let at = out
        .find(&format!("lane {R}/feature-reuse-lane-test exists on"))
        .unwrap_or_else(|| panic!("{}", r.second.out));
    assert!(
        out[at..]
            .lines()
            .next()
            .unwrap_or_default()
            .contains("reusing it"),
        "{}",
        r.second.out
    );
}

/// … reuses the existing remote lane … › should not log any temp-lane creation in either run.
#[test]
fn reuse_creates_no_temporary_lane() {
    let r = reuse();
    assert!(
        !lower(&r.first.out).contains("created temporary lane"),
        "{}",
        r.first.out
    );
    assert!(
        !lower(&r.second.out).contains("created temporary lane"),
        "{}",
        r.second.out
    );
}

/// … reuses the existing remote lane … › should leave exactly one lane on the remote with that name.
#[test]
fn reuse_leaves_exactly_one_remote_lane() {
    let r = reuse();
    let n = remote_lane_names(&r.h)
        .iter()
        .filter(|l| *l == "feature-reuse-lane-test")
        .count();
    assert_eq!(n, 1, "{}", remote_lanes(&r.h));
}

/// … reuses the existing remote lane … › should preserve the head of a component that was unchanged in the second
/// run.
#[test]
fn reuse_preserves_the_head_of_an_unchanged_component() {
    let r = reuse();
    assert_eq!(r.comp3_head_second, r.comp3_head_first);
}

// ---------------------------------------------------------------- main's config changes merged into the lane

/// Main moves ahead with `deps set comp1 is-positive@1.0.0`, tagged, exported, committed and pushed.
fn main_sets_dep(h: &Helper, branch: &str) {
    git(h, &["checkout", "-q", branch]);
    fake_npm_package(h, "is-positive", "1.0.0");
    add_policy_dep(h, "is-positive", "1.0.0");
    h.bit("deps set comp1 is-positive@1.0.0");
    h.bit("tag -m tag-message");
    h.bit("export");
    git(h, &["add", "."]);
    git(h, &["commit", "-q", "-m", "chore: bump comp1 deps on main"]);
    git(h, &["push", "-q", "origin", branch]);
}

fn main_merge_into_lane() -> Helper {
    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/main-merge-test"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"pr commit 1\");",
        "feat: pr commit 1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");
    main_sets_dep(&h, &branch);
    git(&h, &["checkout", "-q", "feature/main-merge-test"]);
    git(&h, &["merge", "-q", "--no-edit", &branch]);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"pr commit 2\");",
        "feat: pr commit 2",
    );
    h.bit("ci pr --keep-lane --message \"second pr commit\"");
    h
}

/// bit ci pr merges main into the lane on subsequent runs (config-change propagation) › should propagate main's
/// deps-set config change to comp1 on the lane.
#[test]
fn main_deps_set_propagates_to_the_lane() {
    let h = main_merge_into_lane();
    switch_local_lane(&h, "feature-main-merge-test");
    let dep = dr_dep(&h, "comp1", "is-positive")
        .unwrap_or_else(|| panic!("expected 'is-positive' on comp1's deps after merging main"));
    assert_eq!(dep["version"], "1.0.0", "{dep}");
}

/// The object file of `hash` in the workspace's local scope.
fn object_path(h: &Helper, hash: &str) -> PathBuf {
    h.ws.join(".bit")
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..])
}

fn fork_point_missing() -> (Helper, Run) {
    let (h, branch) = repo(2);
    let fork_point = h.json(&format!("cat-component {R}/comp1"))["versions"]["0.0.1"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(!fork_point.is_empty());
    git(&h, &["checkout", "-q", "-b", "feature/fork-point-test"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"pr commit 1\");",
        "feat: pr commit 1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");
    main_sets_dep(&h, &branch);
    // the fresh CI runner never fetched the fork-point Version object
    let p = object_path(&h, &fork_point);
    assert!(
        p.is_file(),
        "the fork point object {} should exist",
        p.display()
    );
    fs::remove_file(&p).unwrap();
    git(&h, &["checkout", "-q", "feature/fork-point-test"]);
    git(&h, &["merge", "-q", "--no-edit", &branch]);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"pr commit 2\");",
        "feat: pr commit 2",
    );
    let second = h.run("ci pr --keep-lane --message \"second pr commit\"");
    (h, second)
}

/// bit ci pr syncs main config even when the fork-point object is not on the filesystem › should not skip config sync
/// with a "was not found on the filesystem" error.
#[test]
fn fork_point_missing_no_not_found_error() {
    let (_h, second) = fork_point_missing();
    assert!(second.ok, "{}", second.out);
    assert!(
        !second.out.contains("was not found on the filesystem"),
        "{}",
        second.out
    );
}

/// … fork-point object is not on the filesystem › should still propagate main's deps-set config change to comp1 on
/// the lane.
#[test]
fn fork_point_missing_still_propagates_deps_set() {
    let (h, second) = fork_point_missing();
    assert!(second.ok, "{}", second.out);
    switch_local_lane(&h, "feature-fork-point-test");
    let dep = dr_dep(&h, "comp1", "is-positive")
        .unwrap_or_else(|| panic!("expected 'is-positive' on comp1's deps after merging main"));
    assert_eq!(dep["version"], "1.0.0", "{dep}");
}

/// bit ci pr propagates an env-set on main to the lane on subsequent runs › should propagate main's env-set change
/// to comp1 on the lane.
#[test]
fn main_env_set_propagates_to_the_lane() {
    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/main-env-test"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"pr commit 1\");",
        "feat: pr commit 1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");
    git(&h, &["checkout", "-q", &branch]);
    h.bit("env set comp1 teambit.harmony/aspect");
    h.bit("tag -m tag-message");
    h.bit("export");
    git(&h, &["add", "."]);
    git(
        &h,
        &["commit", "-q", "-m", "chore: change comp1 env on main"],
    );
    git(&h, &["push", "-q", "origin", &branch]);
    git(&h, &["checkout", "-q", "feature/main-env-test"]);
    git(&h, &["merge", "-q", "--no-edit", &branch]);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"pr commit 2\");",
        "feat: pr commit 2",
    );
    h.bit("ci pr --keep-lane --message \"second pr commit\"");

    switch_local_lane(&h, "feature-main-env-test");
    let env = aspect_config(&h, "comp1", "teambit.envs/envs");
    assert_eq!(env["config"]["env"], "teambit.harmony/aspect", "{env}");
}

fn behind_main() -> (Helper, Run) {
    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/behind-main-test"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"pr commit 1\");",
        "feat: pr commit 1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");
    main_sets_dep(&h, &branch);
    // the PR branch is NOT brought up to date with main
    git(&h, &["checkout", "-q", "feature/behind-main-test"]);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"pr commit 2\");",
        "feat: pr commit 2",
    );
    let second = h.run("ci pr --keep-lane --message \"second pr commit\"");
    (h, second)
}

/// bit ci pr does NOT merge main into the lane when the PR branch is behind › should report that it skipped merging
/// main because the PR branch is behind.
#[test]
fn behind_main_reports_skipping_the_merge() {
    let (_h, second) = behind_main();
    assert!(
        lower(&second.out).contains("pr branch is behind the default branch"),
        "{}",
        second.out
    );
}

/// bitx: the note names what isn't synced - and a branch behind a main with no newer config (main's code moved, a
/// release's commit) gets none: a stale branch alone is no news on every run.
#[test]
fn behind_main_names_the_config_and_says_nothing_without_any() {
    let (_h, second) = behind_main();
    assert!(
        second
            .out
            .contains("main's newer config of remote-scope/comp1 isn't synced onto the lane"),
        "{}",
        second.out
    );

    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/behind-code-only"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"pr commit 1\");",
        "feat: pr commit 1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");
    git(&h, &["checkout", "-q", &branch]);
    commit_file(
        &h,
        "README.md",
        "# the repository\n",
        "docs: readme on main",
    );
    git(&h, &["push", "-q", "origin", &branch]);
    git(&h, &["checkout", "-q", "feature/behind-code-only"]);
    commit_file(
        &h,
        "comp2/comp2.js",
        "console.log(\"pr commit 2\");",
        "feat: pr commit 2",
    );
    let r = h.run("ci pr --keep-lane --message \"second pr commit\"");
    assert!(r.ok, "{}", r.out);
    assert!(
        !lower(&r.out).contains("behind the default branch"),
        "{}",
        r.out
    );
}

/// … when the PR branch is behind › should NOT propagate main's deps-set change to comp1 on the lane.
#[test]
fn behind_main_does_not_propagate_deps_set() {
    let (h, second) = behind_main();
    assert!(second.ok, "{}", second.out);
    switch_local_lane(&h, "feature-behind-main-test");
    let dep = dr_dep(&h, "comp1", "is-positive");
    assert!(
        dep.is_none(),
        "expected 'is-positive' to be absent on a behind PR, got: {dep:?}"
    );
}

/// bit ci pr keeps the PR's content when main and lane both modified the same component › lane's comp1 should still
/// have the PR's version, not main's.
#[test]
fn conflict_keeps_the_pr_content() {
    let (h, branch) = repo(2);
    git(
        &h,
        &["checkout", "-q", "-b", "feature/conflict-resolution-test"],
    );
    commit_file(
        &h,
        "comp1/index.js",
        "module.exports = () => 'PR-VERSION';",
        "feat: PR changes comp1",
    );
    h.bit("ci pr --keep-lane --message \"first pr commit\"");

    git(&h, &["checkout", "-q", &branch]);
    h.write("comp1/index.js", "module.exports = () => 'MAIN-VERSION';");
    h.bit("tag -m tag-message");
    h.bit("export");
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "fix: main changes comp1 too"]);
    git(&h, &["push", "-q", "origin", &branch]);

    git(&h, &["checkout", "-q", "feature/conflict-resolution-test"]);
    git(&h, &["merge", "-q", &branch, "-X", "ours", "--no-edit"]);
    commit_file(
        &h,
        "comp2/index.js",
        "module.exports = () => 'pr-comp2';",
        "feat: more pr changes",
    );
    h.bit("ci pr --keep-lane --message \"second pr commit\"");

    switch_local_lane(&h, "feature-conflict-resolution-test");
    let content = h.read("comp1/index.js");
    assert!(
        content.contains("PR-VERSION"),
        "expected PR's content on comp1, got: {content}"
    );
    assert!(!content.contains("MAIN-VERSION"), "{content}");
}

// ---------------------------------------------------------------- bit ci merge workflow

fn merge_workflow() -> (Helper, Run) {
    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/test-merge"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"merge test\");",
        "fix: component update for merge",
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/test-merge"]);
    let out = h.run("ci merge --message \"test merge message\"");
    (h, out)
}

/// bit ci merge workflow › should complete successfully.
#[test]
fn merge_workflow_completes_successfully() {
    let (_h, out) = merge_workflow();
    assert!(out.ok, "{}", out.out);
}

/// bit ci merge workflow › should tag the component.
#[test]
fn merge_workflow_tags_the_component() {
    let (h, out) = merge_workflow();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp1"), "0.0.2");
}

/// bit ci merge workflow › status should be clean.
#[test]
fn merge_workflow_status_is_clean() {
    let (h, out) = merge_workflow();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&h);
}

/// bit ci merge workflow › should export tagged components to remote.
#[test]
fn merge_workflow_exports_to_the_remote() {
    let (h, out) = merge_workflow();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp1"), "0.0.2");
}

/// bit ci merge workflow › should save the "ci pr" message into the tag message.
#[test]
fn merge_workflow_saves_the_message_into_the_tag() {
    let (h, out) = merge_workflow();
    assert!(out.ok, "{}", out.out);
    let last = newest_log(&h, "comp1");
    assert!(
        last["message"]
            .as_str()
            .unwrap_or_default()
            .contains("test merge message"),
        "{last}"
    );
}

// ---------------------------------------------------------------- bit ci merge --skip-push

struct SkipPush {
    h: Helper,
    out: Run,
    branch: String,
    local_sha: String,
    remote_sha: String,
}

fn skip_push() -> SkipPush {
    let (h, branch) = repo(2);
    git(&h, &["checkout", "-q", "-b", "feature/test-skip-push"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"skip push test\");",
        "fix: component update for skip-push test",
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/test-skip-push"]);
    let remote_sha = git(&h, &["rev-parse", &format!("origin/{branch}")]);
    let out = h.run("ci merge --skip-push --message \"test skip-push message\"");
    let local_sha = git(&h, &["rev-parse", "HEAD"]);
    SkipPush {
        h,
        out,
        branch,
        local_sha,
        remote_sha,
    }
}

/// bit ci merge with --skip-push flag › should complete successfully.
#[test]
fn skip_push_completes_successfully() {
    let s = skip_push();
    assert!(s.out.ok, "{}", s.out.out);
}

/// bit ci merge with --skip-push flag › should show skip-push message in output.
#[test]
fn skip_push_reports_skipping_the_push() {
    let s = skip_push();
    assert!(
        lower(&s.out.out).contains("skipping git push"),
        "{}",
        s.out.out
    );
}

/// bit ci merge with --skip-push flag › should tag the component.
#[test]
fn skip_push_tags_the_component() {
    let s = skip_push();
    assert!(s.out.ok, "{}", s.out.out);
    assert_eq!(current_version(&s.h, "comp1"), "0.0.2");
}

/// bit ci merge with --skip-push flag › should export tagged components to remote scope.
#[test]
fn skip_push_exports_to_the_remote() {
    let s = skip_push();
    assert!(s.out.ok, "{}", s.out.out);
    assert_eq!(remote_version(&s.h, "comp1"), "0.0.2");
}

/// bit ci merge with --skip-push flag › should create local git commit but NOT push to remote.
#[test]
fn skip_push_commits_locally_without_pushing() {
    let s = skip_push();
    assert!(s.out.ok, "{}", s.out.out);
    assert_ne!(s.local_sha, s.remote_sha);
    assert_eq!(
        git(&s.h, &["rev-parse", &format!("origin/{}", s.branch)]),
        s.remote_sha
    );
}

/// bit ci merge with --skip-push flag › should allow manual push after ci merge.
#[test]
fn skip_push_allows_a_manual_push() {
    let s = skip_push();
    assert!(s.out.ok, "{}", s.out.out);
    git(&s.h, &["push", "-q", "origin", &s.branch]);
    assert_eq!(
        git(&s.h, &["rev-parse", &format!("origin/{}", s.branch)]),
        s.local_sha
    );
}

// ---------------------------------------------------------------- multi-workspace scenario

fn multi_workspace() -> (Helper, Run) {
    let (h, _) = repo(1);
    git(&h, &["checkout", "-q", "-b", "feature/multi-workspace"]);
    commit_file(
        &h,
        "comp1/comp1.js",
        "console.log(\"multi workspace test\");",
        "feat: multi workspace changes",
    );
    git(
        &h,
        &["push", "-q", "-u", "origin", "feature/multi-workspace"],
    );
    // mimicGitCloneLocalProjectHarmony: .bit and node_modules gone, `bit init` again
    h.remove(".bit");
    if h.path("node_modules").exists() {
        h.remove("node_modules");
    }
    h.bit("init");
    // in a git repository the re-created local scope is `.git/bit` (as legacy's): connect the remote there
    let scope_json = h.ws.join(".git/bit/scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&scope_json).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&scope_json, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    git(&h, &["fetch", "-q", "origin"]);
    git(&h, &["checkout", "-q", "feature/multi-workspace"]);
    let pr = h.run(&format!("ci pr --lane {R}/test-clone-lane"));
    (h, pr)
}

/// multi-workspace scenario › should complete successfully.
#[test]
fn multi_workspace_completes_successfully() {
    let (_h, pr) = multi_workspace();
    assert!(pr.ok, "{}", pr.out);
}

/// multi-workspace scenario › should create the specified lane.
#[test]
fn multi_workspace_creates_the_specified_lane() {
    let (h, pr) = multi_workspace();
    assert!(pr.ok, "{}", pr.out);
    let l = lanes(&h);
    assert_eq!(l["currentLane"], "main", "{l}");
    assert_eq!(l["lanes"].as_array().map_or(0, Vec::len), 2, "{l}");
    let lane =
        lane_named(&l, "test-clone-lane").unwrap_or_else(|| panic!("no test-clone-lane: {l}"));
    assert_eq!(components_len(&lane), 1, "{lane}");
}

/// multi-workspace scenario › should export the lane to the remote.
#[test]
fn multi_workspace_exports_the_lane() {
    let (h, pr) = multi_workspace();
    assert!(pr.ok, "{}", pr.out);
    let rl = remote_lanes(&h);
    assert_eq!(rl["lanes"][0]["name"], "test-clone-lane", "{rl}");
    assert_eq!(components_len(&rl["lanes"][0]), 1, "{rl}");
}

// ---------------------------------------------------------------- bit ci merge --versions-file

fn versions_file() -> (Helper, Run) {
    let (h, branch) = repo(3);
    git(&h, &["checkout", "-q", "-b", "feature/test-versions-file"]);
    h.write("comp1/comp1.js", "console.log(\"versions file test\");");
    h.write("comp2/comp2.js", "console.log(\"versions file test 2\");");
    h.write("comp3/comp3.js", "console.log(\"versions file test 3\");");
    git(&h, &["add", "."]);
    git(
        &h,
        &[
            "commit",
            "-q",
            "-m",
            "feat: update components for versions file test",
        ],
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/test-versions-file"]);
    commit_file(
        &h,
        "versions.txt",
        &format!("# Default version for unspecified components\nDEFAULT: minor\n\n# Component-specific versions\n{R}/comp1: 2.0.0\n{R}/comp3: 1.5.0"),
        "add versions file",
    );
    let out = h.run("ci merge --versions-file versions.txt");
    (h, out)
}

/// bit ci merge with versions file › should complete successfully.
#[test]
fn versions_file_completes_successfully() {
    let (_h, out) = versions_file();
    assert!(out.ok, "{}", out.out);
}

/// bit ci merge with versions file › should tag components according to the versions file.
#[test]
fn versions_file_tags_by_the_file() {
    let (h, out) = versions_file();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp1"), "2.0.0");
    assert_eq!(current_version(&h, "comp2"), "0.1.0");
    assert_eq!(current_version(&h, "comp3"), "1.5.0");
}

/// bit ci merge with versions file › status should be clean.
#[test]
fn versions_file_status_is_clean() {
    let (h, out) = versions_file();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&h);
}

/// bit ci merge with versions file › should export tagged components to remote.
#[test]
fn versions_file_exports_to_the_remote() {
    let (h, out) = versions_file();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp1"), "2.0.0");
    assert_eq!(remote_version(&h, "comp2"), "0.1.0");
    assert_eq!(remote_version(&h, "comp3"), "1.5.0");
}

// ---------------------------------------------------------------- bit ci merge --auto-tag-increment

fn auto_tag_increment() -> (Helper, Run) {
    let (h, out, _) = auto_tag_increment_with_status();
    (h, out)
}

/// Also `status --json` right before `ci merge` (what the merge tags: modified vs auto-tag pending).
fn auto_tag_increment_with_status() -> (Helper, Run, Value) {
    let (h, branch) = repo(3);
    git(&h, &["checkout", "-q", "-b", "feature/auto-tag-increment"]);
    // modify only comp3: comp2 (direct) and comp1 (transitive) are auto-tag pending
    let mut s = h.read("comp3/index.js");
    s.push_str("\nconsole.log('appended');\n");
    commit_file(&h, "comp3/index.js", &s, "feat: update comp3");
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/auto-tag-increment"]);
    let status = h.status();
    let out =
        h.run("ci merge --major --auto-tag-increment major --message \"test auto-tag-increment\"");
    (h, out, status)
}

/// bit ci merge with --auto-tag-increment › should complete successfully.
#[test]
fn auto_tag_increment_completes_successfully() {
    let (_h, out) = auto_tag_increment();
    assert!(out.ok, "{}", out.out);
}

/// bit ci merge with --auto-tag-increment › should reach the dependents via auto-tag rather than as modified
/// components.
#[test]
fn auto_tag_increment_reaches_dependents_via_auto_tag() {
    // legacy: the output's "changed components (1)" and "auto-tagged dependents:" sections; here the same split in
    // `status --json` as the merge sees it: only comp3 modified, comp1 and comp2 auto-tag pending
    let (_h, out, status) = auto_tag_increment_with_status();
    assert!(out.ok, "{}", out.out);
    let names = |k: &str| -> Vec<String> {
        let mut v: Vec<String> = status[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                c.as_str()
                    .or(c["id"].as_str())
                    .map(|s| s.split('@').next().unwrap().to_string())
            })
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        names("modifiedComponents"),
        vec![format!("{R}/comp3")],
        "{status}"
    );
    assert_eq!(
        names("autoTagPendingComponents"),
        vec![format!("{R}/comp1"), format!("{R}/comp2")],
        "{status}"
    );
}

/// bit ci merge with --auto-tag-increment › should bump the modified component and its auto-tagged dependents by
/// major.
#[test]
fn auto_tag_increment_bumps_all_by_major() {
    let (h, out) = auto_tag_increment();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp3"), "1.0.0");
    assert_eq!(current_version(&h, "comp2"), "1.0.0");
    assert_eq!(current_version(&h, "comp1"), "1.0.0");
}

/// bit ci merge with --auto-tag-increment › should export the majored components to the remote.
#[test]
fn auto_tag_increment_exports_the_majored_components() {
    let (h, out) = auto_tag_increment();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp3"), "1.0.0");
    assert_eq!(remote_version(&h, "comp2"), "1.0.0");
    assert_eq!(remote_version(&h, "comp1"), "1.0.0");
}

// ---------------------------------------------------------------- bit ci merge when checked out to a lane

fn merge_on_lane() -> (Helper, Run) {
    let (h, branch) = repo(2);
    h.write("comp1/comp1.js", "console.log(\"merge test\");");
    h.bit("lane create test-merge-lane");
    h.bit("snap -m snap-message");
    h.bit("export");
    git(&h, &["checkout", "-q", "-b", "feature/test-merge"]);
    git(&h, &["add", "."]);
    git(
        &h,
        &["commit", "-q", "-m", "fix: component update for merge"],
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/test-merge"]);
    let out = h.run("ci merge");
    (h, out)
}

/// bit ci merge when checked out to a lane › should complete successfully.
#[test]
fn merge_on_lane_completes_successfully() {
    let (_h, out) = merge_on_lane();
    assert!(out.ok, "{}", out.out);
}

/// bit ci merge when checked out to a lane › should tag the component.
#[test]
fn merge_on_lane_tags_the_component() {
    let (h, out) = merge_on_lane();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp1"), "0.0.2");
}

/// bit ci merge when checked out to a lane › status should be clean.
#[test]
fn merge_on_lane_status_is_clean() {
    let (h, out) = merge_on_lane();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&h);
}

/// bit ci merge when checked out to a lane › should export tagged components to remote.
#[test]
fn merge_on_lane_exports_to_the_remote() {
    let (h, out) = merge_on_lane();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp1"), "0.0.2");
}

/// bit ci merge when checked out to a lane › should delete the remote lane.
#[test]
fn merge_on_lane_deletes_the_remote_lane() {
    let (h, out) = merge_on_lane();
    assert!(out.ok, "{}", out.out);
    assert!(remote_lane_names(&h).is_empty(), "{}", remote_lanes(&h));
}

// ---------------------------------------------------------------- merged lane with no change against main

fn no_change_lane() -> (Helper, Run, PathBuf, String) {
    let h = Helper::with_remote(R);
    let bare = setup_git_remote(&h);
    let branch = setup_components_and_initial_commit(&h, 2);
    h.bit("lane create no-change-lane");
    h.bit("snap --unmodified -m snap-message");
    h.bit("export");
    git(&h, &["checkout", "-q", "-b", "no-change-lane"]);
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "chore: lane state"]);
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "no-change-lane"]);
    git(&h, &["push", "-q", "origin", &branch]);
    assert!(git(&h, &["show", "HEAD:.bitmap"]).contains("\"_bit_lane\""));
    let out = h.run("ci merge");
    (h, out, bare, branch)
}

/// bit ci merge when the merged lane has no change against main › should tag nothing.
#[test]
fn no_change_lane_tags_nothing() {
    let (h, out, _, _) = no_change_lane();
    assert!(out.ok, "{}", out.out);
    assert!(
        lower(&out.out).contains("no components were tagged"),
        "{}",
        out.out
    );
    assert_eq!(current_version(&h, "comp1"), "0.0.1");
}

/// … no change against main › should commit and push main's .bitmap: no lane pointer, the main versions.
#[test]
fn no_change_lane_pushes_mains_bitmap() {
    let (_h, out, bare, branch) = no_change_lane();
    assert!(out.ok, "{}", out.out);
    let r = git_at(&bare, &["show", &format!("{branch}:.bitmap")]);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("\"_bit_lane\""), "{}", r.out);
    assert!(r.out.contains("\"version\": \"0.0.1\""), "{}", r.out);
}

/// … no change against main › should leave a clean workspace on main.
#[test]
fn no_change_lane_leaves_a_clean_workspace() {
    let (h, out, _, _) = no_change_lane();
    assert!(out.ok, "{}", out.out);
    assert_eq!(git(&h, &["status", "--porcelain"]), "");
    assert_status_clean(&h);
}

// ---------------------------------------------------------------- lane with config changes (env-set)

fn lane_env_set() -> (Helper, Run) {
    let (h, branch) = repo(2);
    h.bit("lane create config-lane");
    h.bit("env set comp1 teambit.harmony/aspect");
    h.bit("snap -m snap-message");
    h.bit("export");
    git(&h, &["checkout", "-q", "-b", "feature/config-change"]);
    git(&h, &["add", "."]);
    git(
        &h,
        &["commit", "-q", "-m", "feat: env config change on lane"],
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/config-change"]);
    let out = h.run("ci merge");
    (h, out)
}

/// bit ci merge when lane has config changes (env-set) › should preserve the env config from the lane.
#[test]
fn lane_env_set_preserves_the_env() {
    let (h, out) = lane_env_set();
    assert!(out.ok, "{}", out.out);
    let env = aspect_config(&h, "comp1", "teambit.envs/envs");
    assert_eq!(env["config"]["env"], "teambit.harmony/aspect", "{env}");
}

/// … (env-set) › should tag the component.
#[test]
fn lane_env_set_tags_the_component() {
    let (h, out) = lane_env_set();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp1"), "0.0.2");
}

/// … (env-set) › should export tagged components to remote.
#[test]
fn lane_env_set_exports_to_the_remote() {
    let (h, out) = lane_env_set();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp1"), "0.0.2");
}

/// … (env-set) › status should be clean.
#[test]
fn lane_env_set_status_is_clean() {
    let (h, out) = lane_env_set();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&h);
}

/// … (env-set) › should delete the remote lane.
#[test]
fn lane_env_set_deletes_the_remote_lane() {
    let (h, out) = lane_env_set();
    assert!(out.ok, "{}", out.out);
    assert!(remote_lane_names(&h).is_empty(), "{}", remote_lanes(&h));
}

// ---------------------------------------------------------------- components new to the lane

fn new_comps_lane() -> (Helper, Run) {
    let h = Helper::with_remote(R);
    setup_git_remote(&h);
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "initial commit"]);
    let branch = git(&h, &["branch", "--show-current"]);
    git(&h, &["push", "-q", "-u", "origin", &branch]);
    h.bit("lane create new-comps-lane");
    h.populate_in(R, 2);
    h.bit("snap -m snap-message");
    h.bit("export");
    git(&h, &["checkout", "-q", "-b", "feature/new-comps"]);
    git(&h, &["add", "."]);
    git(
        &h,
        &["commit", "-q", "-m", "feat: add new components on lane"],
    );
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/new-comps"]);
    let out = h.run("ci merge --message \"merge new lane components\"");
    (h, out)
}

/// bit ci merge when components are new to the lane (never existed on main) › should complete successfully.
#[test]
fn new_comps_lane_completes_successfully() {
    let (_h, out) = new_comps_lane();
    assert!(out.ok, "{}", out.out);
}

/// … new to the lane › should tag the new components.
#[test]
fn new_comps_lane_tags_the_new_components() {
    let (h, out) = new_comps_lane();
    assert!(out.ok, "{}", out.out);
    assert_eq!(current_version(&h, "comp1"), "0.0.1");
    assert_eq!(current_version(&h, "comp2"), "0.0.1");
}

/// … new to the lane › status should be clean.
#[test]
fn new_comps_lane_status_is_clean() {
    let (h, out) = new_comps_lane();
    assert!(out.ok, "{}", out.out);
    assert_status_clean(&h);
}

/// … new to the lane › should export tagged components to remote.
#[test]
fn new_comps_lane_exports_to_the_remote() {
    let (h, out) = new_comps_lane();
    assert!(out.ok, "{}", out.out);
    assert_eq!(remote_version(&h, "comp1"), "0.0.1");
    assert_eq!(remote_version(&h, "comp2"), "0.0.1");
}

/// … new to the lane › should delete the remote lane.
#[test]
fn new_comps_lane_deletes_the_remote_lane() {
    let (h, out) = new_comps_lane();
    assert!(out.ok, "{}", out.out);
    assert!(remote_lane_names(&h).is_empty(), "{}", remote_lanes(&h));
}

// ---------------------------------------------------------------- cross-scope lane with a foreign new component

/// bit ci merge of a cross-scope lane carrying a NEW component of another scope › should tag and export only the
/// component this workspace tracks.
#[test]
fn cross_scope_lane_tags_only_the_tracked_component() {
    let other = "other-scope";
    let h = Helper::with_remote(R);
    h.remote(other);
    setup_git_remote(&h);
    let branch = setup_components_and_initial_commit(&h, 1);
    h.bit("lane create cross-scope-lane");
    h.write(
        "comp1/index.js",
        "module.exports = () => \"comp1 on the lane\";",
    );
    h.bit("snap -m snap-message");
    h.bit("export");
    git(&h, &["checkout", "-q", "-b", "feature/cross-scope"]);
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "feat: comp1 on the lane"]);

    // another repository adds a NEW component of the other scope, with its own config, to the lane
    let dev = clone_workspace(&h, "dev");
    fs::create_dir_all(dev.join("comp2")).unwrap();
    fs::write(
        dev.join("comp2/index.js"),
        "module.exports = () => \"comp2\";",
    )
    .unwrap();
    bit_ok(&h, &dev, &["add", "comp2", "--scope", other]);
    bit_ok(&h, &dev, &["env", "set", "comp2", "teambit.harmony/node"]);
    bit_ok(&h, &dev, &["snap", "--message", "comp2 on the lane"]);
    bit_ok(&h, &dev, &["export"]);

    // this repository now sees the whole lane, foreign component included
    h.bit("import");
    git(&h, &["checkout", "-q", &branch]);
    git(&h, &["merge", "-q", "feature/cross-scope"]);
    h.bit("ci merge --message \"merge cross-scope lane\"");

    assert_eq!(remote_version(&h, "comp1"), "0.0.2");
    assert!(!h.read(".bitmap").contains(other), "{}", h.read(".bitmap"));
}

// ---------------------------------------------------------------- after lane import --branch

/// bit ci merge after lane import --branch › should tag the components that were created on the lane.
#[test]
#[ignore = "bitx missing: lane import --branch"]
fn after_lane_import_branch_tags_the_lane_components() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create test-merge-lane");
    h.bit("snap -m snap-message");
    h.bit("export");

    let w = h.another_workspace("ws2", R);
    setup_git_remote(&w);
    w.write(".gitignore", "node_modules/\n.bit/\n");
    let main_branch = git(&w, &["branch", "--show-current"]);
    git(&w, &["add", "."]);
    git(&w, &["commit", "-q", "-m", "initial commit"]);
    w.bit("lane import test-merge-lane --branch -x");
    let branch_name = format!("{R}/test-merge-lane");
    w.write(
        &format!("{R}/comp1/comp1.js"),
        "console.log(\"merge test\");",
    );
    git(
        &w,
        &["commit", "-q", "-am", "fix: component update for merge"],
    );
    git(&w, &["push", "-q", "-u", "origin", &branch_name]);
    w.bit("ci pr");
    git(&w, &["checkout", "-q", &main_branch]);
    git(&w, &["merge", "-q", &branch_name]);
    git(&w, &["push", "-q", "origin", &main_branch]);
    let out = w.bit("ci merge");
    assert!(!out.contains("No components to tag"), "{out}");
    assert_eq!(current_version(&w, "comp1"), "0.0.1");
}

// ---------------------------------------------------------------- workspace.jsonc conflicts

/// bit ci merge with workspace.jsonc conflicts due to dependency version changes › should fail with clear error
/// message about workspace.jsonc conflicts.
#[test]
fn workspace_jsonc_conflict_fails_clearly() {
    let h = Helper::with_remote(R);
    setup_git_remote(&h);
    fake_npm_package(&h, "is-positive", "1.0.0");
    h.write(
        "comp-a/comp-a.js",
        "const isPositive = require('is-positive');\nmodule.exports = { isPositive };",
    );
    h.bit("add comp-a");
    add_policy_dep(&h, "is-positive", "1.0.0");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "."]);
    git(
        &h,
        &[
            "commit",
            "-q",
            "-m",
            "initial commit with is-positive@1.0.0",
        ],
    );
    let branch = git(&h, &["branch", "--show-current"]);
    git(&h, &["push", "-q", "-u", "origin", &branch]);
    h.bit("tag -m tag-message");
    h.bit("export");
    git(&h, &["push", "-q", "origin", &branch]);

    let before = clone_workspace(&h, "before-divergence");
    fake_npm_package(&h, "is-positive", "2.0.0");
    add_policy_dep(&h, "is-positive", "2.0.0");
    h.bit("tag --unmodified -m tag-message");
    h.bit("export");

    // back to the cloned workspace (still on 1.0.0)
    copy_dir(&before, &h.ws);
    let err = h.fails("ci merge --auto-merge-resolve manual");
    assert!(err.contains("workspace.jsonc conflicts"), "{err}");
    // legacy names `bit checkout head`; bitx names its own binary (`bitx checkout head`)
    assert!(
        err.contains("bit checkout head") || err.contains("bitx checkout head"),
        "{err}"
    );
}

// ---------------------------------------------------------------- concurrent runners

/// Run `ci pr --keep-lane --message <msg>` in two workspaces at once (legacy adds `--build`, see the header).
fn race(h: &Helper, a: &Path, msg_a: &str, b: &Path, msg_b: &str) -> (Run, Run) {
    std::thread::scope(|s| {
        let ta = s.spawn(|| bit_at(h, a, &["ci", "pr", "--keep-lane", "--message", msg_a]));
        let tb = s.spawn(|| bit_at(h, b, &["ci", "pr", "--keep-lane", "--message", msg_b]));
        (ta.join().unwrap(), tb.join().unwrap())
    })
}

fn git_commit_in(dir: &Path, message: &str) {
    for args in [vec!["add", "."], vec!["commit", "-q", "-m", message]] {
        let r = git_at(dir, &args);
        assert!(r.ok, "git {:?}: {}", args, r.out);
    }
}

fn append(path: &Path, text: &str) {
    let mut s = fs::read_to_string(path).unwrap();
    s.push_str(text);
    fs::write(path, s).unwrap();
}

fn sha1(s: &str) -> String {
    let mut child = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)[..40].to_string()
}

/// `catVersionHistory(id)` `versions`: the local VersionHistory object (hash `sha1("<id>:VersionHistory")`, as
/// legacy's `VersionHistory.hash()`), read with `cat-object`.
fn version_history(h: &Helper, id: &str) -> Vec<Value> {
    let out = h.bit(&format!(
        "cat-object {}",
        sha1(&format!("{id}:VersionHistory"))
    ));
    let v: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    v["versions"].as_array().cloned().unwrap_or_default()
}

fn lane_component_names(h: &Helper, lane: &str) -> Vec<String> {
    let l = h.json(&format!("cat-lane {lane}"));
    assert!(l.get("hash").is_some() || !l["components"].is_null(), "{l}");
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            c["id"]["name"].as_str().or(c["id"].as_str()).map(|s| {
                s.rsplit('/')
                    .next()
                    .unwrap_or(s)
                    .split('@')
                    .next()
                    .unwrap()
                    .to_string()
            })
        })
        .collect()
}

struct Race {
    h: Helper,
    a: Run,
    b: Run,
    /// the remote served over HTTP while the runners race (legacy's `bit start`)
    _server: ScopeServer,
}

fn concurrent_empty_remote() -> Race {
    let h = Helper::with_remote(R);
    let server = h.serve_remote(R);
    setup_git_remote(&h);
    h.populate_in(R, 3);
    h.bit("tag -m tag-message");
    h.bit("export");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "initial commit"]);
    let branch = git(&h, &["branch", "--show-current"]);
    git(&h, &["push", "-q", "-u", "origin", &branch]);
    git(&h, &["checkout", "-q", "-b", "feature/concurrent-ci-pr"]);
    append(
        &h.path("comp1/index.js"),
        "\n// concurrent test - commit A\n",
    );
    git_commit_in(&h.ws, "feat: concurrent commit A");
    let b = clone_workspace(&h, "runner-b");
    append(
        &b.join("comp2/index.js"),
        "\n// concurrent test - commit B\n",
    );
    git_commit_in(&b, "feat: concurrent commit B");
    let ws = h.ws.clone();
    let (ra, rb) = race(&h, &ws, "commit-A", &b, "commit-B");
    Race {
        h,
        a: ra,
        b: rb,
        _server: server,
    }
}

fn imported_lane(h: &Helper, lane: &str, name: &str) -> Helper {
    let w = h.another_workspace(name, R);
    // `--full`: every object (VersionHistory included) before returning, as legacy's import
    w.bit(&format!("lane import {R}/{lane} -x --full"));
    w
}

/// bit ci pr with concurrent runners on the same PR branch › both runners should complete `bit ci pr` successfully.
#[test]
fn concurrent_both_runners_succeed() {
    let r = concurrent_empty_remote();
    assert!(r.a.ok, "runner A output:\n{}", r.a.out);
    assert!(r.b.ok, "runner B output:\n{}", r.b.out);
}

/// … on the same PR branch › should handle the concurrent push via rebase recovery or lane reuse (no fatal conflict).
#[test]
fn concurrent_handled_by_rebase_or_reuse() {
    let r = concurrent_empty_remote();
    let (a, b) = (lower(&r.a.out), lower(&r.b.out));
    let rebased = a.contains("adopting the remote lane and rebasing local snaps")
        || b.contains("adopting the remote lane and rebasing local snaps");
    let reused = [&a, &b].iter().any(|o| {
        o.lines()
            .any(|l| l.contains("exists on") && l.contains("reusing it"))
    });
    assert!(
        rebased || reused,
        "runner A:\n{}\nrunner B:\n{}",
        r.a.out,
        r.b.out
    );
}

/// … on the same PR branch › should leave exactly one final-named lane on the remote.
#[test]
fn concurrent_leaves_one_remote_lane() {
    let r = concurrent_empty_remote();
    let n = remote_lane_names(&r.h)
        .iter()
        .filter(|l| *l == "feature-concurrent-ci-pr")
        .count();
    assert_eq!(n, 1, "{}", remote_lanes(&r.h));
}

/// … on the same PR branch › after the race, the lane on the remote is healthy › should preserve snaps from BOTH
/// runners chained on the lane.
#[test]
fn concurrent_lane_preserves_both_snaps() {
    let r = concurrent_empty_remote();
    let w = imported_lane(&r.h, "feature-concurrent-ci-pr", "fresh");
    let has = |id: &str, m: &str| {
        log_at(&w, &w.ws, id)
            .iter()
            .any(|e| e["message"].as_str().is_some_and(|s| s.contains(m)))
    };
    assert!(
        has(&format!("{R}/comp1"), "commit-A"),
        "{:?}",
        log_at(&w, &w.ws, &format!("{R}/comp1"))
    );
    assert!(
        has(&format!("{R}/comp2"), "commit-B"),
        "{:?}",
        log_at(&w, &w.ws, &format!("{R}/comp2"))
    );
}

/// … after the race … › should have no staged or orphaned components after import.
#[test]
fn concurrent_lane_has_no_staged_or_orphaned_components() {
    let r = concurrent_empty_remote();
    let w = imported_lane(&r.h, "feature-concurrent-ci-pr", "fresh");
    assert_status_clean_except(&w, &["modifiedComponents"]);
}

/// … after the race … › should load the lane object with both components present.
#[test]
fn concurrent_lane_object_has_both_components() {
    let r = concurrent_empty_remote();
    let w = imported_lane(&r.h, "feature-concurrent-ci-pr", "fresh");
    let names = lane_component_names(&w, &format!("{R}/feature-concurrent-ci-pr"));
    assert!(
        names.contains(&"comp1".to_string()) && names.contains(&"comp2".to_string()),
        "{names:?}"
    );
}

fn assert_history_well_formed(versions: &[Value], comp: &str) {
    for v in versions {
        assert!(v.get("hash").is_some(), "{comp} entry missing 'hash': {v}");
        assert!(
            v["parents"].is_array(),
            "{comp} entry {v}: 'parents' should be an array"
        );
    }
}

/// … after the race … › should have a well-formed VersionHistory for each lane component.
#[test]
fn concurrent_lane_version_histories_are_well_formed() {
    let r = concurrent_empty_remote();
    let w = imported_lane(&r.h, "feature-concurrent-ci-pr", "fresh");
    let h1 = version_history(&w, &format!("{R}/comp1"));
    let h2 = version_history(&w, &format!("{R}/comp2"));
    assert!(h1.len() >= 2, "{h1:?}");
    assert!(h2.len() >= 2, "{h2:?}");
    assert_history_well_formed(&h1, "comp1");
    assert_history_well_formed(&h2, "comp2");
}

/// Independent comp1..compN (no dependency chain) tagged, exported, committed and pushed; a PR branch whose first
/// `ci pr --build --keep-lane` created the lane on the remote (`first_file` changed). The remote is served over
/// HTTP.
fn existing_lane_setup(
    n: usize,
    lane_branch: &str,
    first_file: &str,
    first_content: &str,
) -> (Helper, ScopeServer) {
    let h = Helper::with_remote(R);
    let server = h.serve_remote(R);
    setup_git_remote(&h);
    for i in 1..=n {
        h.write(
            &format!("comp{i}/index.js"),
            &format!("module.exports = () => \"comp{i}\";"),
        );
        h.bit(&format!("add comp{i}"));
    }
    h.bit("tag -m tag-message");
    h.bit("export");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "."]);
    git(&h, &["commit", "-q", "-m", "initial commit"]);
    let branch = git(&h, &["branch", "--show-current"]);
    git(&h, &["push", "-q", "-u", "origin", &branch]);
    git(&h, &["checkout", "-q", "-b", lane_branch]);
    commit_file(&h, first_file, first_content, "feat: initial pr commit");
    h.bit("ci pr --keep-lane --message initial");
    (h, server)
}

fn concurrent_existing_lane() -> Race {
    let (h, server) = existing_lane_setup(
        3,
        "feature/concurrent-existing-lane",
        "comp3/index.js",
        "module.exports = () => \"comp3 - initial pr commit\";",
    );
    let b = clone_workspace(&h, "runner-b");
    fs::write(
        h.path("comp1/index.js"),
        "module.exports = () => \"comp1 - existing-lane commit A\";",
    )
    .unwrap();
    git_commit_in(&h.ws, "feat: existing-lane commit A");
    fs::write(
        b.join("comp2/index.js"),
        "module.exports = () => \"comp2 - existing-lane commit B\";",
    )
    .unwrap();
    git_commit_in(&b, "feat: existing-lane commit B");
    let ws = h.ws.clone();
    let (ra, rb) = race(&h, &ws, "existing-A", &b, "existing-B");
    Race {
        h,
        a: ra,
        b: rb,
        _server: server,
    }
}

/// bit ci pr with concurrent runners adding snaps to an already-existing remote lane › both runners should complete
/// `bit ci pr` successfully.
#[test]
fn existing_lane_both_runners_succeed() {
    let r = concurrent_existing_lane();
    assert!(r.a.ok, "runner A output:\n{}", r.a.out);
    assert!(r.b.ok, "runner B output:\n{}", r.b.out);
}

/// … already-existing remote lane › both runners should report reusing the existing remote lane.
#[test]
fn existing_lane_both_runners_reuse_the_lane() {
    let r = concurrent_existing_lane();
    let marker = format!("lane {R}/feature-concurrent-existing-lane exists on");
    let reused = |o: &str| {
        lower(o)
            .lines()
            .any(|l| l.contains(&marker) && l.contains("reusing it"))
    };
    assert!(reused(&r.a.out), "{}", r.a.out);
    assert!(reused(&r.b.out), "{}", r.b.out);
}

/// … already-existing remote lane › should leave exactly one final-named lane on the remote.
#[test]
fn existing_lane_leaves_one_remote_lane() {
    let r = concurrent_existing_lane();
    let n = remote_lane_names(&r.h)
        .iter()
        .filter(|l| *l == "feature-concurrent-existing-lane")
        .count();
    assert_eq!(n, 1, "{}", remote_lanes(&r.h));
}

/// … already-existing remote lane › after the race … › should land BOTH runners' new snaps on the lane (no head
/// regression).
#[test]
fn existing_lane_lands_both_snaps() {
    let r = concurrent_existing_lane();
    let w = imported_lane(&r.h, "feature-concurrent-existing-lane", "fresh");
    let has = |id: &str, m: &str| {
        log_at(&w, &w.ws, id)
            .iter()
            .any(|e| e["message"].as_str().is_some_and(|s| s.contains(m)))
    };
    assert!(
        has(&format!("{R}/comp1"), "existing-A"),
        "{:?}",
        log_at(&w, &w.ws, &format!("{R}/comp1"))
    );
    assert!(
        has(&format!("{R}/comp2"), "existing-B"),
        "{:?}",
        log_at(&w, &w.ws, &format!("{R}/comp2"))
    );
}

/// … already-existing remote lane › after the race … › should have a clean workspace status.
#[test]
fn existing_lane_import_has_a_clean_status() {
    let r = concurrent_existing_lane();
    let w = imported_lane(&r.h, "feature-concurrent-existing-lane", "fresh");
    assert_status_clean(&w);
}

/// … already-existing remote lane › after the race … › should load the lane object with all three components present.
#[test]
fn existing_lane_object_has_all_three_components() {
    let r = concurrent_existing_lane();
    let w = imported_lane(&r.h, "feature-concurrent-existing-lane", "fresh");
    let names = lane_component_names(&w, &format!("{R}/feature-concurrent-existing-lane"));
    for c in ["comp1", "comp2", "comp3"] {
        assert!(names.contains(&c.to_string()), "{names:?}");
    }
}

/// … already-existing remote lane › after the race … › should have a well-formed VersionHistory for each lane
/// component.
#[test]
fn existing_lane_version_histories_are_well_formed() {
    let r = concurrent_existing_lane();
    let w = imported_lane(&r.h, "feature-concurrent-existing-lane", "fresh");
    let h1 = version_history(&w, &format!("{R}/comp1"));
    let h2 = version_history(&w, &format!("{R}/comp2"));
    assert!(h1.len() >= 2, "{h1:?}");
    assert!(h2.len() >= 2, "{h2:?}");
    assert_history_well_formed(&h1, "comp1");
    assert_history_well_formed(&h2, "comp2");
}

fn concurrent_same_component() -> Race {
    let (h, server) = existing_lane_setup(
        2,
        "feature/concurrent-same-component",
        "comp2/index.js",
        "module.exports = () => \"comp2 - initial pr commit\";",
    );
    let b = clone_workspace(&h, "runner-b");
    fs::write(
        h.path("comp1/index.js"),
        "module.exports = () => \"comp1 - same-component commit A\";",
    )
    .unwrap();
    git_commit_in(&h.ws, "feat: same-component commit A");
    fs::write(
        b.join("comp1/index.js"),
        "module.exports = () => \"comp1 - same-component commit B\";",
    )
    .unwrap();
    git_commit_in(&b, "feat: same-component commit B");
    let ws = h.ws.clone();
    let (ra, rb) = race(&h, &ws, "same-A", &b, "same-B");
    Race {
        h,
        a: ra,
        b: rb,
        _server: server,
    }
}

/// bit ci pr with concurrent runners snapping the SAME component on an existing remote lane › both runners should
/// complete `bit ci pr` successfully.
#[test]
fn same_component_both_runners_succeed() {
    let r = concurrent_same_component();
    assert!(r.a.ok, "runner A output:\n{}", r.a.out);
    assert!(r.b.ok, "runner B output:\n{}", r.b.out);
}

/// … SAME component … › the loser should rebase its snap onto the winner's head. (The runs can also not overlap: the
/// second fetches the lane after the first exported, and snaps on top of it with nothing to adopt. Either way the
/// later snap's parent is the earlier one's.)
#[test]
fn same_component_loser_rebases() {
    let r = concurrent_same_component();
    let m = "adopting the remote lane and rebasing local snaps";
    if lower(&r.a.out).contains(m) || lower(&r.b.out).contains(m) {
        return;
    }
    let w = imported_lane(&r.h, "feature-concurrent-same-component", "fresh");
    let log = log_at(&w, &w.ws, &format!("{R}/comp1"));
    let entry = |m: &str| {
        log.iter()
            .find(|e| e["message"].as_str().is_some_and(|s| s.contains(m)))
            .cloned()
    };
    let (a, b) = (entry("same-A"), entry("same-B"));
    let (Some(a), Some(b)) = (a, b) else {
        panic!(
            "both snaps in the lane's history: {log:?}\nrunner A:\n{}\nrunner B:\n{}",
            r.a.out, r.b.out
        )
    };
    let on_top = |x: &Value, y: &Value| {
        x["parents"]
            .as_array()
            .is_some_and(|p| p.iter().any(|h| h == &y["hash"]))
    };
    assert!(
        on_top(&a, &b) || on_top(&b, &a),
        "the later snap builds on the earlier one: {log:?}"
    );
}

/// … SAME component … › after the race … › should preserve BOTH conflicting snaps of comp1 (winner in history, loser
/// as head).
#[test]
fn same_component_preserves_both_snaps() {
    let r = concurrent_same_component();
    let w = imported_lane(&r.h, "feature-concurrent-same-component", "fresh");
    let log = log_at(&w, &w.ws, &format!("{R}/comp1"));
    let has = |m: &str| {
        log.iter()
            .any(|e| e["message"].as_str().is_some_and(|s| s.contains(m)))
    };
    assert!(has("same-A"), "{log:?}");
    assert!(has("same-B"), "{log:?}");
}

/// … SAME component … › after the race … › should have a well-formed VersionHistory chain for comp1.
#[test]
fn same_component_version_history_is_well_formed() {
    let r = concurrent_same_component();
    let w = imported_lane(&r.h, "feature-concurrent-same-component", "fresh");
    let h1 = version_history(&w, &format!("{R}/comp1"));
    assert!(h1.len() >= 3, "{h1:?}");
    assert_history_well_formed(&h1, "comp1");
}
