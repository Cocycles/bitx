//! `bitx ci` (legacy's e2e/harmony/ci-commands.e2e.ts flows): a git repository with a bare `origin`, a scope
//! directory as the remote. `ci pr` exports the branch's lane (replacing it on the next commit), `ci merge` tags and
//! exports after the merge, commits and pushes `.bitmap`, and archives the lane; `ci verify` fails on blockers.

use crate::common;

use common::*;
use std::fs;
use std::process::Command;

const R: &str = "ci-scope";

fn git(h: &Helper, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("CIRCLE_BRANCH")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Two components tagged and exported on main, committed and pushed to a bare origin.
fn repo() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("compile");
    h.bit("tag -m initial");
    h.bit("export");
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["remote", "set-head", "origin", "main"]);
    h
}

fn remote_lanes(h: &Helper) -> Vec<String> {
    // a scope nothing was exported to yet has no index.json
    let Ok(text) = fs::read_to_string(h.root.join(R).join("index.json")) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_str(&text).unwrap();
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["id"]["name"].as_str().map(String::from))
        .collect()
}

fn first_comp_file(h: &Helper) -> String {
    let bm = h.bitmap();
    let (_, e) = bm
        .as_object()
        .unwrap()
        .iter()
        .find(|(k, _)| !k.starts_with('_'))
        .unwrap();
    format!(
        "{}/{}",
        e["rootDir"].as_str().unwrap(),
        e["mainFile"].as_str().unwrap()
    )
}

fn change(h: &Helper, text: &str) {
    let f = first_comp_file(h);
    let mut s = h.read(&f);
    s.push_str(&format!("\n// {text}\n"));
    h.write(&f, &s);
}

#[test]
fn ci_pr_exports_the_branch_lane_and_restores_main() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "feature/New-Thing"]);
    change(&h, "first");
    git(&h, &["commit", "-q", "-am", "feat: a change"]);
    let out = h.bit("ci pr");
    assert!(out.contains("lane ci-scope/feature-new-thing"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["feature-new-thing"], "{out}");
    // back on main, nothing left of the temporary lane
    assert!(
        h.bitmap()["_bit_lane"].is_null()
            || h.bitmap()["_bit_lane"]["name"]
                .as_str()
                .is_none_or(|n| n.is_empty()),
        "{}",
        h.bitmap()
    );
    let local = h.bit("lane list");
    assert!(!local.contains("feature-new-thing-"), "{local}");

    // the next commit replaces the lane: still one lane, now with the new snap
    change(&h, "second");
    git(&h, &["commit", "-q", "-am", "fix: another change"]);
    h.bit("ci pr");
    assert_eq!(remote_lanes(&h), vec!["feature-new-thing"]);
}

#[test]
fn ci_pr_dry_run_exports_nothing_and_uses_the_message_option() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "dry"]);
    change(&h, "dry");
    git(&h, &["commit", "-q", "-am", "wip"]);
    let out = h.bit("ci pr --dry-run --skip-cleanup -m custom-message");
    assert!(out.contains("dry-run"), "{out}");
    assert!(remote_lanes(&h).is_empty(), "{out}");
    let changed = first_comp_file(&h).split('/').next().unwrap().to_string();
    let log = h.bit(&format!("log {R}/{changed}"));
    assert!(log.contains("custom-message"), "{log}");
}

#[test]
fn ci_pr_with_nothing_to_snap_removes_the_temporary_lane() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "nothing"]);
    let out = h.bit("ci pr");
    assert!(out.contains("no changes"), "{out}");
    assert!(remote_lanes(&h).is_empty());
    let local = h.bit("lane list");
    assert!(!local.contains("nothing-"), "{local}");
}

#[test]
fn ci_pr_keep_lane_reuses_the_remote_lane() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "keep"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    h.bit("ci pr --keep-lane");
    assert_eq!(remote_lanes(&h), vec!["keep"]);
    change(&h, "two");
    git(&h, &["commit", "-q", "-am", "two"]);
    let out = h.bit("ci pr --keep-lane");
    assert!(out.contains("reusing it"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["keep"]);
}

#[test]
fn ci_merge_tags_exports_commits_the_bitmap_and_archives_the_lane() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "feature/x"]);
    change(&h, "merged");
    git(&h, &["commit", "-q", "-am", "feat: x"]);
    h.bit("ci pr");
    assert_eq!(remote_lanes(&h), vec!["feature-x"]);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feature/x",
            "-m",
            "Merge branch 'feature/x'",
        ],
    );
    let out = h.bit("ci merge");
    assert!(out.contains("tagged 1 component"), "{out}");
    assert!(out.contains("archived"), "{out}");
    assert!(remote_lanes(&h).is_empty(), "{out}");
    // .bitmap committed by Bit CI and pushed
    let origin_log = git(&h, &["log", "origin/main", "-1", "--format=%an|%s"]);
    assert_eq!(
        origin_log,
        "Bit CI|chore: update .bitmap and lockfiles as needed [skip ci]"
    );
    assert!(git(&h, &["status", "--porcelain"]).is_empty());
    let changed = first_comp_file(&h)
        .split('/')
        .take(2)
        .collect::<Vec<_>>()
        .join("/");
    assert!(
        h.bitmap().to_string().contains("0.0.2"),
        "{} ({changed})",
        h.bitmap()
    );
}

#[test]
fn ci_merge_bumps_from_the_commit_message() {
    let h = repo();
    change(&h, "minor");
    git(&h, &["commit", "-q", "-am", "add things BIT-BUMP-MINOR"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let out = h.bit("ci merge --skip-push");
    assert!(out.contains("BIT-BUMP-MINOR"), "{out}");
    assert!(h.bitmap().to_string().contains("0.1.0"), "{}", h.bitmap());
    // --skip-push: committed locally only
    assert_ne!(
        git(&h, &["rev-parse", "HEAD"]),
        git(&h, &["rev-parse", "origin/main"])
    );
}

#[test]
fn ci_verify_passes_a_clean_workspace_and_fails_on_a_blocker() {
    let h = repo();
    h.bit("install");
    h.bit("ci verify");
    let f = first_comp_file(&h);
    let mut s = h.read(&f);
    s.push_str("\nrequire('definitely-not-installed-pkg-xyz');\n");
    h.write(&f, &s);
    let out = h.fails("ci verify");
    assert!(
        out.contains("Workspace status verification failed"),
        "{out}"
    );
}

#[test]
fn status_strict_and_fail_on_error_exit_codes() {
    let h = repo();
    h.bit("status --fail-on-error");
    h.bit("status --strict");
    let f = first_comp_file(&h);
    let mut s = h.read(&f);
    s.push_str("\nrequire('definitely-not-installed-pkg-xyz');\n");
    h.write(&f, &s);
    h.bit("status");
    h.fails("status --fail-on-error");
    h.fails("status --strict");
}

/// `bitx <args>` in the workspace as a GitHub Actions job: every inherited GITHUB_* replaced by `env`.
fn ci_in_actions(h: &Helper, args: &[&str], env: &[(&str, String)]) -> String {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BITX_DEBUG", "1")
        .env_remove("CIRCLE_BRANCH");
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    c.envs(env.iter().map(|(k, v)| (*k, v.as_str())));
    let out = c.output().unwrap();
    let text = strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(
        out.status.success(),
        "bitx {} failed:\n{text}",
        args.join(" ")
    );
    text
}

/// The `export push-options: …` line's header.
fn push_options(out: &str) -> Value {
    let line = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("export push-options: "))
        .unwrap_or_else(|| panic!("no push-options line:\n{out}"));
    assert!(line.is_ascii(), "{line}");
    serde_json::from_str(line).unwrap()
}

/// GitHub's API on 127.0.0.1: `/repos/acme/shop/commits/<sha>/pulls` answers `pulls`; every request path recorded.
fn mock_github(pulls: Value) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = paths.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
            }
            let path = first
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            let body = if path.starts_with("/repos/acme/shop/commits/") && path.ends_with("/pulls")
            {
                pulls.to_string()
            } else {
                "[]".into()
            };
            recorded.lock().unwrap().push(path);
            let mut out = stream;
            let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, paths)
}

#[test]
fn ci_pr_sends_the_pull_requests_git_context() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "fix-cart"]);
    change(&h, "pr");
    git(&h, &["commit", "-q", "-am", "fix: the cart"]);
    let head = git(&h, &["rev-parse", "HEAD"]);
    let event = h.root.join("event.json");
    fs::write(&event, json!({ "pull_request": { "number": 123, "head": { "ref": "fix-cart", "sha": head }, "base": { "ref": "main" } } }).to_string()).unwrap();
    let out = ci_in_actions(
        &h,
        &["ci", "pr"],
        &[
            ("GITHUB_ACTIONS", "true".into()),
            ("GITHUB_EVENT_NAME", "pull_request".into()),
            ("GITHUB_EVENT_PATH", event.to_string_lossy().to_string()),
            ("GITHUB_REPOSITORY", "acme/shop".into()),
            ("GITHUB_SERVER_URL", "https://github.com".into()),
            ("GITHUB_RUN_ID", "987".into()),
            // GitHub's merge commit of the pull request: not the sha sent
            (
                "GITHUB_SHA",
                "fedcba9876543210fedcba9876543210fedcba98".into(),
            ),
            ("GITHUB_HEAD_REF", "fix-cart".into()),
        ],
    );
    assert_eq!(
        push_options(&out),
        json!({ "origin": "export", "git": { "provider": "github", "repo": "acme/shop", "branch": "fix-cart", "sha": head, "event": "pr", "prNumber": 123, "baseBranch": "main", "ciRunUrl": "https://github.com/acme/shop/actions/runs/987" } }),
        "{out}"
    );
    assert_eq!(remote_lanes(&h), vec!["fix-cart"], "{out}");
}

#[test]
fn ci_pr_outside_actions_without_a_github_origin_sends_no_git_context() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "local-work"]);
    change(&h, "local");
    git(&h, &["commit", "-q", "-am", "local"]);
    // the origin is a local bare repository: no owner/name to send
    let out = ci_in_actions(&h, &["ci", "pr"], &[]);
    assert_eq!(push_options(&out), json!({ "origin": "export" }), "{out}");
}

#[test]
fn ci_merge_sends_the_merged_pull_requests_git_context() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "fix-cart"]);
    change(&h, "merged");
    git(&h, &["commit", "-q", "-am", "fix: the cart"]);
    git(&h, &["checkout", "-q", "main"]);
    git(
        &h,
        &[
            "merge",
            "-q",
            "--no-ff",
            "fix-cart",
            "-m",
            "Merge pull request #42 from acme/fix-cart",
        ],
    );
    git(&h, &["push", "-q", "origin", "main"]);
    let sha = git(&h, &["rev-parse", "HEAD"]);
    let (api, paths) = mock_github(
        json!([{ "number": 42, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix-cart" }, "base": { "ref": "main" } }]),
    );
    let out = ci_in_actions(
        &h,
        &["ci", "merge", "--skip-push", "--verbose"],
        &[
            ("GITHUB_ACTIONS", "true".into()),
            ("GITHUB_EVENT_NAME", "push".into()),
            ("GITHUB_REPOSITORY", "acme/shop".into()),
            ("GITHUB_SERVER_URL", "https://ghe.acme.com".into()),
            ("GITHUB_API_URL", api),
            ("GITHUB_TOKEN", "not-a-real-token".into()),
            ("GITHUB_RUN_ID", "988".into()),
            ("GITHUB_SHA", sha.clone()),
        ],
    );
    assert_eq!(
        push_options(&out),
        json!({ "origin": "export", "git": { "provider": "github", "host": "ghe.acme.com", "repo": "acme/shop", "branch": "fix-cart", "sha": sha, "event": "merge", "prNumber": 42, "baseBranch": "main", "ciRunUrl": "https://ghe.acme.com/acme/shop/actions/runs/988" } }),
        "{out}"
    );
    assert!(
        paths
            .lock()
            .unwrap()
            .contains(&format!("/repos/acme/shop/commits/{sha}/pulls")),
        "{:?}",
        paths.lock().unwrap()
    );
    assert!(out.contains("tagged 1 component"), "{out}");
}

// ---------------------------------------------------------------- a failed run is rolled back

/// The remote's export lock path taken by a directory: the export fails (after the snap), for any user.
fn break_export(h: &Helper) {
    let lock = h.root.join(R).join(".bitx-export.lock");
    let _ = fs::remove_file(&lock);
    fs::create_dir_all(&lock).unwrap();
}

fn fix_export(h: &Helper) {
    fs::remove_dir_all(h.root.join(R).join(".bitx-export.lock")).unwrap();
}

/// What a rollback must leave as it was: `.bitmap`'s bytes, the status (staged snaps included), the local lanes
/// and the component packages in node_modules.
fn workspace_state(h: &Helper) -> (String, String, String, Vec<String>) {
    let mut packages = Vec::new();
    for c in ["comp1", "comp2"] {
        packages.push(
            fs::read_to_string(h.ws.join(format!("node_modules/@{R}/{c}/package.json")))
                .unwrap_or_default(),
        );
    }
    (
        h.read(".bitmap"),
        h.bit("status --json"),
        h.bit("lane list --json"),
        packages,
    )
}

/// Two new components (never exported), committed on a branch with a fresh scope directory as the remote.
fn repo_with_new_components() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&origin)
        .output()
        .unwrap();
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-q", "-m", "initial"]);
    git(&h, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&h, &["push", "-q", "-u", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "feature/new"]);
    change(&h, "new");
    git(&h, &["commit", "-q", "-am", "feat: new components"]);
    h
}

#[test]
fn ci_pr_failing_after_the_snap_restores_the_workspace_and_a_rerun_exports() {
    let h = repo_with_new_components();
    let before = workspace_state(&h);
    break_export(&h);
    let out = h.fails("ci pr");
    assert!(
        out.contains("Rolling Back") && out.contains("workspace restored"),
        "{out}"
    );
    assert!(out.contains("status      failed"), "{out}");
    assert_eq!(workspace_state(&h), before, "{out}");
    assert!(remote_lanes(&h).is_empty(), "{out}");

    // the rerun is a first run: it snaps and exports
    fix_export(&h);
    let out = h.bit("ci pr");
    assert!(out.contains("snapped 2 components"), "{out}");
    assert!(!out.contains("no changes to snap"), "{out}");
    assert_eq!(remote_lanes(&h), vec!["feature-new"], "{out}");
}

#[test]
fn ci_pr_keep_lane_failing_after_the_snap_restores_the_workspace() {
    let h = repo();
    git(&h, &["checkout", "-q", "-b", "keep-fail"]);
    change(&h, "one");
    git(&h, &["commit", "-q", "-am", "one"]);
    h.bit("ci pr --keep-lane");
    change(&h, "two");
    git(&h, &["commit", "-q", "-am", "two"]);
    let before = workspace_state(&h);
    let file = first_comp_file(&h);
    let source = h.read(&file);
    break_export(&h);
    let out = h.fails("ci pr --keep-lane");
    assert!(out.contains("workspace restored"), "{out}");
    assert_eq!(workspace_state(&h), before, "{out}");
    assert_eq!(h.read(&file), source);
    fix_export(&h);
    let out = h.bit("ci pr --keep-lane");
    assert!(
        out.contains("status      success") && !out.contains("exported    nothing"),
        "{out}"
    );
    assert_eq!(remote_lanes(&h), vec!["keep-fail"]);
}

#[test]
fn ci_merge_failing_export_resets_the_tags_and_a_rerun_tags_the_same_versions() {
    let h = repo();
    change(&h, "merged");
    git(&h, &["commit", "-q", "-am", "fix: merged"]);
    git(&h, &["push", "-q", "origin", "main"]);
    let before = workspace_state(&h);
    let head = git(&h, &["rev-parse", "HEAD"]);
    break_export(&h);
    let out = h.fails("ci merge --skip-push");
    assert!(
        out.contains("tagged 1 component") && out.contains("workspace restored"),
        "{out}"
    );
    assert_eq!(workspace_state(&h), before, "{out}");
    // nothing committed: the .bitmap commit comes after the export
    assert_eq!(git(&h, &["rev-parse", "HEAD"]), head);
    fix_export(&h);
    let out = h.bit("ci merge --skip-push");
    assert!(out.contains("exported"), "{out}");
    assert!(
        h.bitmap().to_string().contains("0.0.2") && !h.bitmap().to_string().contains("0.0.3"),
        "{}",
        h.bitmap()
    );
}

// ---------------------------------------------------------------- CI output

#[test]
fn ci_pr_in_ci_mode_leaves_out_terminal_hints_and_ends_with_a_summary() {
    let h = repo_with_new_components();
    let out = h.bit("ci pr");
    assert!(
        !out.contains("checking the remote in the background"),
        "{out}"
    );
    assert!(!out.contains("files kept, unavailable here"), "{out}");
    assert!(!out.contains("cleanup after PR snap failed"), "{out}");
    let summary = &out[out
        .find("bitx ci pr summary")
        .unwrap_or_else(|| panic!("no summary:\n{out}"))..];
    assert!(summary.contains("status      success"), "{summary}");
    assert!(
        summary.contains("lane        ci-scope/feature-new"),
        "{summary}"
    );
    assert!(summary.contains(&format!("{R}/comp1@")), "{summary}");
    assert!(
        summary.contains(&format!("exported    {R} → file://")),
        "{summary}"
    );
    assert!(summary.contains("feature/new · "), "{summary}");
    assert!(
        summary.contains("timings") && summary.contains("snap ") && summary.contains("total "),
        "{summary}"
    );

    // nothing to snap: the run went back itself, and doesn't warn that the cleanup failed
    let out = h.bit("ci pr");
    assert!(out.contains("no changes"), "{out}");
    assert!(!out.contains("cleanup after PR snap failed"), "{out}");
    assert!(out.contains("status      no-changes"), "{out}");
}

/// `bitx ci pr --json` as a CI job: stdout is the result alone.
fn ci_pr_json(h: &Helper, step_summary: Option<&std::path::Path>) -> (bool, Value, String) {
    let mut c = Command::new(bin());
    c.current_dir(&h.ws)
        .args(["ci", "pr", "--json"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env_remove("GITHUB_HEAD_REF")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("CIRCLE_BRANCH");
    match step_summary {
        Some(p) => c.env("GITHUB_STEP_SUMMARY", p),
        None => c.env_remove("GITHUB_STEP_SUMMARY"),
    };
    let out = c.output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (
        out.status.success(),
        v,
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn ci_pr_json_and_the_github_step_summary() {
    let h = repo_with_new_components();
    // a failure: status and error in the JSON, a non-zero exit
    break_export(&h);
    let (ok, v, _) = ci_pr_json(&h, None);
    assert!(!ok);
    assert_eq!(v["status"], "failed");
    assert!(
        v["error"].as_str().unwrap().contains("for the export"),
        "{v}"
    );
    assert!(v["rolledBack"].as_str().unwrap().starts_with("yes"), "{v}");
    assert!(v["exported"].as_array().unwrap().is_empty(), "{v}");
    fix_export(&h);

    let step = h.root.join("step-summary.md");
    fs::write(&step, "earlier step\n").unwrap();
    let (ok, v, stderr) = ci_pr_json(&h, Some(&step));
    assert!(ok, "{stderr}");
    assert_eq!(v["command"], "ci pr");
    assert_eq!(v["status"], "success");
    assert!(v["error"].is_null());
    assert_eq!(v["lane"], "ci-scope/feature-new");
    assert_eq!(v["components"].as_array().map(|c| c.len()), Some(2), "{v}");
    assert_eq!(v["exported"][0]["scope"], R);
    assert!(
        v["exported"][0]["remote"]
            .as_str()
            .unwrap()
            .starts_with("file://"),
        "{v}"
    );
    assert_eq!(v["git"]["branch"], "feature/new");
    assert_eq!(v["git"]["sha"].as_str().map(str::len), Some(40), "{v}");
    assert!(
        v["timingsMs"]["total"].is_u64() && v["timingsMs"]["snap"].is_u64(),
        "{v}"
    );
    // the run's output went to stderr
    assert!(
        stderr.contains("PR command executed successfully"),
        "{stderr}"
    );
    // the step summary is appended to
    let md = fs::read_to_string(&step).unwrap();
    assert!(md.starts_with("earlier step\n"), "{md}");
    assert!(
        md.contains("### bitx ci pr · ✅ success")
            && md.contains("| Lane | `ci-scope/feature-new` |"),
        "{md}"
    );
}
