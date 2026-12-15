//! `bitx ci init`: the CI file that runs `bitx ci run` - GitHub Actions' `.github/workflows/bit.yml`, GitLab's
//! `.gitlab-ci.yml`, Azure's `azure-pipelines.yml` or Bitbucket's `bitbucket-pipelines.yml`, by flag or detected from
//! the CI files and the origin remote - at the git repository's root, the default branch and the workspace's
//! directory filled in. bitx writes only its managed block (`# >>> bitx ci` … `# <<< bitx ci`): into an existing
//! pipeline at text level, the rest byte-identical; upgraded on a rerun when untouched, kept when edited by hand.
//! Existing Bit CI (legacy bit-tasks workflows) is migrated, kept, or an error. Nothing here talks to a network: init
//! only writes files (the test repositories' origins are local bare repositories; a host URL is only a remote's name).

use crate::common;

use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use yaml_rust2::{Yaml, YamlLoader};

const WORKFLOW: &str = ".github/workflows/bit.yml";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A git repository at `dir` whose origin's default branch is `branch`.
fn repo_at(h: &Helper, dir: &Path, branch: &str) {
    let origin = h.root.join("origin.git");
    git(
        &h.root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            branch,
            origin.to_str().unwrap(),
        ],
    );
    git(dir, &["init", "-q", "-b", branch]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    git(dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(dir, &["push", "-q", "-u", "origin", branch]);
    git(dir, &["remote", "set-head", "origin", branch]);
}

fn yaml(text: &str) -> Yaml {
    YamlLoader::load_from_str(text)
        .unwrap_or_else(|e| panic!("not YAML: {e}\n{text}"))
        .into_iter()
        .next()
        .unwrap()
}

fn strs(y: &Yaml) -> Vec<String> {
    y.as_vec()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect()
}

/// The step of a job that `uses` an action (by prefix).
fn step<'a>(job: &'a Yaml, uses: &str) -> &'a Yaml {
    job["steps"]
        .as_vec()
        .unwrap()
        .iter()
        .find(|s| s["uses"].as_str().is_some_and(|u| u.starts_with(uses)))
        .unwrap_or_else(|| panic!("no {uses} step"))
}

/// What the GitHub template renders to for a default branch and a workspace prefix (the expected block).
fn expected_workflow(branch: &str, dir: &str, prefix: &str) -> String {
    include_str!("../../bit-cli/src/ci_cmds/templates/bit.yml")
        .replace("{{default-branch}}", branch)
        .replace("{{working-directory}}", dir)
        .replace("{{workspace-prefix}}", prefix)
        .replace("{{token-env}}", "BIT_CLOUD_TOKEN")
        .replace("{{token-secret}}", "BIT_CLOUD_TOKEN")
        .replace("{{release-flags}}", "")
}

const START: &str = "# >>> bitx ci (managed, template v7) sha1:";
const END: &str = "# <<< bitx ci";

/// A file that is one managed block: its content (asserting the markers).
fn block_body(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines.first().is_some_and(|l| l.starts_with(START)) && lines.last() == Some(&END),
        "not one managed block:\n{text}"
    );
    lines[1..lines.len() - 1]
        .iter()
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The text without its managed blocks (markers included): what bitx must leave byte-identical.
fn outside_blocks(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("# >>> bitx ci") {
            inside = true;
        } else if t.starts_with(END) {
            inside = false;
        } else if !inside {
            out.push_str(line);
        }
    }
    out
}

/// How many times `title` heads a section of `out` (CI's plain output closes a group with `==> <title> · <time>`: not a
/// heading).
fn headings(out: &str, title: &str) -> usize {
    out.lines()
        .filter(|l| l.contains(title) && !l.contains(&format!("{title} · ")))
        .count()
}

fn blocks_in(text: &str) -> usize {
    text.lines()
        .filter(|l| l.trim_start().starts_with(START))
        .count()
}

#[test]
fn writes_the_github_workflow_for_ci_run() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "trunk");
    let out = h.bit("ci init --github");
    let text = fs::read_to_string(h.ws.join(WORKFLOW)).unwrap();
    assert_eq!(block_body(&text), expected_workflow("trunk", ".", ""));
    assert!(
        text.contains("a push to trunk (a merge)")
            && !text.contains("{{d")
            && !text.contains("{{w"),
        "{text}"
    );
    let y = yaml(&text);
    // triggers
    let on = &y["on"];
    assert!(!on["push"].is_badvalue(), "{text}");
    // pushes only to the default branch (merges); a pull request's branch runs through its pull_request events
    assert_eq!(strs(&on["push"]["branches"]), ["trunk"], "{text}");
    assert_eq!(
        strs(&on["pull_request"]["types"]),
        ["opened", "synchronize", "reopened", "closed"]
    );
    // a deleted branch's lane archived (a conflicted pull request gets no `closed` run); a merged pull request's
    // `closed` event starts no job
    assert!(
        on.as_hash()
            .unwrap()
            .contains_key(&Yaml::String("delete".into())),
        "{text}"
    );
    assert_eq!(
        y["jobs"]["bit"]["if"].as_str(),
        Some("github.event.action != 'closed' || !github.event.pull_request.merged"),
        "{text}"
    );
    // the actions on their Node 24 majors
    assert!(
        text.contains("actions/checkout@v7")
            && text.contains("actions/setup-node@v7")
            && text.contains("actions/cache@v6")
            && !text.contains("@v4"),
        "{text}"
    );
    // permissions: the .bitmap commit, the comment, the check
    assert_eq!(y["permissions"]["contents"].as_str(), Some("write"));
    assert_eq!(y["permissions"]["pull-requests"].as_str(), Some("write"));
    assert_eq!(y["permissions"]["checks"].as_str(), Some("write"));
    assert!(y["concurrency"]["group"].as_str().unwrap().contains("github.event_name == 'delete' && github.event.ref || github.head_ref || github.ref_name"), "{text}");
    assert_eq!(
        y["concurrency"]["cancel-in-progress"].as_bool(),
        Some(false)
    );
    let job = &y["jobs"]["bit"];
    assert_eq!(
        job["defaults"]["run"]["working-directory"].as_str(),
        Some(".")
    );
    assert_eq!(
        step(job, "actions/checkout")["with"]["fetch-depth"].as_i64(),
        Some(0)
    );
    step(job, "actions/setup-node");
    let cache = step(job, "actions/cache");
    assert_eq!(cache["with"]["path"].as_str(), Some("~/.bitx/store"));
    assert!(
        cache["with"]["key"]
            .as_str()
            .unwrap()
            .contains("hashFiles('bit.lock')"),
        "{text}"
    );
    let steps = job["steps"].as_vec().unwrap();
    // a deleted branch's run, a pull request closed unmerged: only the lane archived - neither cache restored (~20 s
    // of every such run)
    let caches: Vec<&Yaml> = steps
        .iter()
        .filter(|s| {
            s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/cache"))
        })
        .collect();
    assert_eq!(caches.len(), 2, "{text}");
    for c in caches {
        assert_eq!(
            c["if"].as_str(),
            Some("github.event_name != 'delete' && github.event.action != 'closed'"),
            "{text}"
        );
    }
    assert!(
        steps
            .iter()
            .any(|s| s["run"].as_str() == Some("npm i -g @cocycles/bitx")),
        "{text}"
    );
    assert!(
        text.contains("npm i -g @cocycles/bitx") && !text.contains("isn't published"),
        "{text}"
    );
    let run = steps
        .iter()
        .find(|s| s["run"].as_str() == Some("bitx ci run --wait"))
        .expect("the bitx ci run step");
    assert_eq!(
        run["env"]["BIT_CLOUD_TOKEN"].as_str(),
        Some("${{ secrets.BIT_CLOUD_TOKEN }}")
    );
    assert_eq!(
        run["env"]["GITHUB_TOKEN"].as_str(),
        Some("${{ secrets.GITHUB_TOKEN }}")
    );
    // the manual steps
    assert!(out.contains("default branch trunk"), "{out}");
    assert!(
        out.contains("BIT_CLOUD_TOKEN")
            && out.contains("\"bitx\"")
            && out.contains("owner or admin of my-scope"),
        "{out}"
    );
}

#[test]
fn refuses_to_overwrite_without_force_and_shows_the_diff_on_dry_run() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write(WORKFLOW, "name: mine\non: push\n");
    let out = h.fails("ci init");
    assert!(
        out.contains("already exists") && out.contains("--force") && out.contains("--dry-run"),
        "{out}"
    );
    assert_eq!(h.read(WORKFLOW), "name: mine\non: push\n");
    let out = h.bit("ci init --dry-run");
    assert!(
        out.contains("-name: mine") && out.contains("+name: Bit"),
        "{out}"
    );
    assert_eq!(h.read(WORKFLOW), "name: mine\non: push\n");
    let out = h.bit("ci init --force");
    assert!(out.contains("overwrote"), "{out}");
    assert_eq!(
        block_body(&h.read(WORKFLOW)),
        expected_workflow("main", ".", "")
    );
    // again: nothing to do
    let out = h.bit("ci init");
    assert!(out.contains("is up to date"), "{out}");
}

#[test]
fn dry_run_of_a_new_file_writes_nothing() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    let out = h.bit("ci init --github --dry-run");
    assert!(
        out.contains("would be written") && out.contains("bitx ci run --wait"),
        "{out}"
    );
    assert!(!h.ws.join(WORKFLOW).exists());
}

#[test]
fn gitlab_writes_a_pipeline_running_ci_run() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    let out = h.bit("ci init --gitlab");
    let text = fs::read_to_string(h.ws.join(".gitlab-ci.yml")).unwrap();
    assert!(!h.ws.join(WORKFLOW).exists());
    let y = yaml(&text);
    // triggers: merge request pipelines, branch pipelines (not both for one push)
    let rules: Vec<String> = y["workflow"]["rules"]
        .as_vec()
        .unwrap()
        .iter()
        .filter_map(|r| r["if"].as_str().map(String::from))
        .collect();
    assert!(
        rules.contains(&"$CI_PIPELINE_SOURCE == \"merge_request_event\"".to_string())
            && rules.contains(&"$CI_COMMIT_BRANCH".to_string()),
        "{text}"
    );
    let job = &y["bit"];
    assert_eq!(job["variables"]["GIT_DEPTH"].as_str(), Some("0"));
    assert_eq!(job["variables"]["WORKSPACE_DIR"].as_str(), Some("."));
    assert!(
        job["stage"].is_badvalue(),
        "no stages named: GitLab's default test stage: {text}"
    );
    assert_eq!(blocks_in(&text), 1);
    assert_eq!(job["image"].as_str(), Some("node:22"));
    assert_eq!(strs(&job["cache"][0]["key"]["files"]), ["bit.lock"]);
    // Bit's runtime cached too (linked from ~/.bitx/runtime)
    assert_eq!(strs(&job["cache"][1]["paths"]), [".bitx-runtime/"]);
    assert!(
        strs(&job["before_script"])
            .iter()
            .any(|l| l.contains("ln -sfn \"$CI_PROJECT_DIR/.bitx-runtime\" ~/.bitx/runtime")),
        "{text}"
    );
    assert!(
        strs(&job["before_script"])
            .iter()
            .any(|l| l == "npm i -g @cocycles/bitx"),
        "{text}"
    );
    assert!(
        text.contains("npm i -g @cocycles/bitx") && !text.contains("isn't published"),
        "{text}"
    );
    let script = strs(&job["script"]);
    assert_eq!(
        script.last().map(String::as_str),
        Some("bitx ci run --wait"),
        "{text}"
    );
    assert!(
        script.iter().any(|l| l.contains("BIT_CI_PUSH_TOKEN")),
        "{text}"
    );
    assert!(
        text.contains("BITX_GITLAB_TOKEN") && text.contains("BIT_CLOUD_TOKEN"),
        "{text}"
    );
    assert!(
        out.contains("BIT_CI_PUSH_TOKEN")
            && out.contains("BIT_CLOUD_TOKEN")
            && out.contains("BITX_GITLAB_TOKEN")
            && out.contains("Pipelines must succeed"),
        "{out}"
    );
}

#[test]
fn azure_writes_a_pipeline_running_ci_run() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    let out = h.bit("ci init --azure");
    let text = fs::read_to_string(h.ws.join("azure-pipelines.yml")).unwrap();
    let y = yaml(&text);
    assert_eq!(strs(&y["trigger"]["branches"]["include"]), ["*"]);
    assert_eq!(strs(&y["pr"]["branches"]["include"]), ["*"]);
    let job = &y["jobs"][0];
    assert_eq!(job["job"].as_str(), Some("bit"));
    assert_eq!(job["pool"]["vmImage"].as_str(), Some("ubuntu-latest"));
    let steps = job["steps"].as_vec().unwrap();
    let checkout = steps
        .iter()
        .find(|s| s["checkout"].as_str() == Some("self"))
        .expect("checkout");
    assert_eq!(checkout["fetchDepth"].as_i64(), Some(0));
    assert_eq!(checkout["persistCredentials"].as_bool(), Some(true));
    assert!(
        steps
            .iter()
            .any(|s| s["task"].as_str() == Some("NodeTool@0")),
        "{text}"
    );
    let cache = steps
        .iter()
        .find(|s| s["task"].as_str() == Some("Cache@2"))
        .expect("cache");
    assert!(
        cache["inputs"]["key"]
            .as_str()
            .unwrap()
            .ends_with("| bit.lock"),
        "{text}"
    );
    assert!(
        steps.iter().any(|s| s["script"]
            .as_str()
            .is_some_and(|x| x.starts_with("npm i -g @cocycles/bitx\n"))),
        "{text}"
    );
    let runtime = steps
        .iter()
        .filter(|s| s["task"].as_str() == Some("Cache@2"))
        .nth(1)
        .expect("the runtime's cache");
    assert!(
        runtime["inputs"]["key"]
            .as_str()
            .unwrap()
            .contains("$(BITX_VERSION)")
            && runtime["inputs"]["path"].as_str() == Some("$(Pipeline.Workspace)/.bitx-runtime"),
        "{text}"
    );
    let run = steps
        .iter()
        .find(|s| {
            s["script"]
                .as_str()
                .is_some_and(|x| x.contains("bitx ci run --wait"))
        })
        .expect("the bitx ci run step");
    assert_eq!(
        run["env"]["SYSTEM_ACCESSTOKEN"].as_str(),
        Some("$(System.AccessToken)")
    );
    assert_eq!(
        run["env"]["BIT_CLOUD_TOKEN"].as_str(),
        Some("$(BIT_CLOUD_TOKEN)")
    );
    assert_eq!(run["env"]["WORKSPACE_DIR"].as_str(), Some("."));
    assert!(
        out.contains("Contribute to pull requests")
            && out.contains("Allow scripts to access the OAuth token")
            && out.contains("Build validation")
            && out.contains("bitx-ci/bitx"),
        "{out}"
    );
}

#[test]
fn bitbucket_writes_a_pipeline_running_ci_run() {
    let h = Helper::new();
    repo_at(&h, &h.root, "main");
    let out = h.bit("ci init --bitbucket");
    let text = fs::read_to_string(h.root.join("bitbucket-pipelines.yml")).unwrap();
    let y = yaml(&text);
    let cache = &y["definitions"]["caches"]["bitx-store"];
    assert_eq!(strs(&cache["key"]["files"]), ["ws/bit.lock"]);
    assert_eq!(cache["path"].as_str(), Some("~/.bitx/store"));
    assert_eq!(
        y["definitions"]["caches"]["bitx-runtime"].as_str(),
        Some("~/.bitx/runtime")
    );
    // the anchored step runs for every branch and every pull request
    for trigger in ["branches", "pull-requests"] {
        let step = &y["pipelines"][trigger]["**"][0]["step"];
        assert_eq!(
            strs(&step["caches"]),
            ["bitx-store", "bitx-runtime"],
            "{trigger}: {text}"
        );
        assert_eq!(step["clone"]["depth"].as_str(), Some("full"));
        assert_eq!(step["image"].as_str(), Some("node:22"));
        let script = strs(&step["script"]);
        assert_eq!(
            script[1..],
            ["npm i -g @cocycles/bitx", "cd ws", "bitx ci run --wait"],
            "{trigger}: {text}"
        );
        assert!(
            script[0].contains("BITBUCKET_BRANCH") && script[0].contains("exit 0"),
            "a tag's pipeline: {text}"
        );
    }
    assert!(
        out.contains("BITX_BITBUCKET_TOKEN")
            && out.contains("repository access token")
            && out.contains("Enable Pipelines"),
        "{out}"
    );
}

#[test]
fn detects_the_provider_and_fails_when_unsure_without_a_terminal() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    // a local origin: nothing to tell the provider by, and no terminal to ask on
    let out = h.fails("ci init");
    assert!(
        out.contains("can't tell the CI provider")
            && out.contains("--github, --gitlab, --azure, --bitbucket"),
        "{out}"
    );
    assert!(!h.ws.join(WORKFLOW).exists());
    // the origin's host
    for (url, label, file) in [
        (
            "git@gitlab.com:acme/web/shop.git",
            "GitLab CI (origin gitlab.com/acme/web/shop)",
            ".gitlab-ci.yml",
        ),
        (
            "https://dev.azure.com/acme/Shop/_git/shop",
            "Azure Pipelines (origin dev.azure.com/acme/Shop/_git/shop)",
            "azure-pipelines.yml",
        ),
        (
            "git@bitbucket.org:acme/shop.git",
            "Bitbucket Pipelines (origin bitbucket.org/acme/shop)",
            "bitbucket-pipelines.yml",
        ),
        (
            "https://github.com/acme/shop.git",
            "GitHub Actions (origin github.com/acme/shop)",
            WORKFLOW,
        ),
    ] {
        git(&h.ws, &["remote", "set-url", "origin", url]);
        let out = h.bit("ci init --dry-run");
        assert!(
            out.contains(&format!("detected {label}"))
                && out.contains(&format!("{file} would be written")),
            "{url}: {out}"
        );
    }
    // an existing CI file wins over the origin: that setup gets bitx's block, not a second provider's file
    h.write(".gitlab-ci.yml", "build:\n  script: [make]\n");
    let out = h.bit("ci init");
    assert!(
        out.contains("detected GitLab CI (.gitlab-ci.yml exists)")
            && out.contains("added bitx's block to .gitlab-ci.yml"),
        "{out}"
    );
    assert!(
        h.read(".gitlab-ci.yml")
            .starts_with("build:\n  script: [make]\n# >>> bitx ci"),
        "{}",
        h.read(".gitlab-ci.yml")
    );
    assert!(!h.ws.join(WORKFLOW).exists());
    // several providers' files: bitx's block settles it
    h.write("azure-pipelines.yml", "steps:\n  - script: make\n");
    let out = h.bit("ci init --dry-run");
    assert!(
        out.contains("detected GitLab CI (bitx's block in .gitlab-ci.yml)")
            && out.contains(".gitlab-ci.yml is up to date"),
        "{out}"
    );
    // without it: unsure again; a flag settles it
    h.write(".gitlab-ci.yml", "build:\n  script: [make]\n");
    let out = h.fails("ci init");
    assert!(
        out.contains("several providers") && out.contains("--azure"),
        "{out}"
    );
    let out = h.bit("ci init --azure");
    assert!(
        out.contains("added bitx's block to azure-pipelines.yml") && !out.contains("detected"),
        "{out}"
    );
    let out = h.fails("ci init --azure --gitlab");
    assert!(out.contains("cannot be used with"), "{out}");
}

#[test]
fn a_nested_workspace_runs_in_its_directory() {
    // the git repository is the case directory: the workspace is its `ws/`
    let h = Helper::new();
    repo_at(&h, &h.root, "main");
    let out = h.bit("ci init --github");
    assert!(out.contains("workspace ws"), "{out}");
    assert!(
        !h.ws.join(WORKFLOW).exists(),
        "written at the repository root, not the workspace"
    );
    let text = fs::read_to_string(h.root.join(WORKFLOW)).unwrap();
    assert_eq!(block_body(&text), expected_workflow("main", "ws", "ws/"));
    let y = yaml(&text);
    assert_eq!(
        y["jobs"]["bit"]["defaults"]["run"]["working-directory"].as_str(),
        Some("ws")
    );
    assert!(
        step(&y["jobs"]["bit"], "actions/cache")["with"]["key"]
            .as_str()
            .unwrap()
            .contains("hashFiles('ws/bit.lock')"),
        "{text}"
    );
    // one provider at a time: another provider's block would be a second exporter
    fs::remove_file(h.root.join(WORKFLOW)).unwrap();
    h.bit("ci init --gitlab");
    let y = yaml(&fs::read_to_string(h.root.join(".gitlab-ci.yml")).unwrap());
    assert_eq!(y["bit"]["variables"]["WORKSPACE_DIR"].as_str(), Some("ws"));
    assert_eq!(strs(&y["bit"]["cache"][0]["key"]["files"]), ["ws/bit.lock"]);
    fs::remove_file(h.root.join(".gitlab-ci.yml")).unwrap();
    h.bit("ci init --azure");
    let y = yaml(&fs::read_to_string(h.root.join("azure-pipelines.yml")).unwrap());
    let run = y["jobs"][0]["steps"]
        .as_vec()
        .unwrap()
        .iter()
        .find(|s| s["displayName"].as_str() == Some("bitx ci run"))
        .unwrap()
        .clone();
    assert_eq!(run["env"]["WORKSPACE_DIR"].as_str(), Some("ws"));
}

#[test]
fn outside_a_git_repository_it_says_so() {
    let h = Helper::new();
    let out = h.fails("ci init");
    assert!(
        out.contains("isn't in a git repository") && out.contains("git init"),
        "{out}"
    );
}

/// A legacy Bit workflow (bit-tasks), a mixed workflow with a Bit job beside a lint job.
const LEGACY_PR: &str = "name: Bit PR\non:\n  pull_request:\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: bit-tasks/init@v2\n      - uses: bit-tasks/pull-request@v2\n";
const MIXED: &str = "# CI: lint, and Bit's export\nname: CI\non: push\njobs:\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm run lint\n\n  export:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npx @teambit/bvm install\n      - run: bit ci merge --build\n";

fn legacy_repo() -> Helper {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write(".github/workflows/bit-pr.yml", LEGACY_PR);
    h.write(".github/workflows/ci.yml", MIXED);
    h
}

#[test]
fn legacy_bit_ci_fails_without_a_choice_on_no_terminal() {
    let h = legacy_repo();
    let out = h.fails("ci init");
    assert!(out.contains("existing Bit CI found"), "{out}");
    for line in [
        ".github/workflows/bit-pr.yml:9",
        ".github/workflows/bit-pr.yml:10",
        ".github/workflows/ci.yml:13",
        ".github/workflows/ci.yml:14",
    ] {
        assert!(out.contains(line), "{line}: {out}");
    }
    assert!(
        out.contains("--migrate")
            && out.contains("--keep-existing")
            && out.contains("duplicate exports")
            && out.contains("--dry-run --migrate"),
        "{out}"
    );
    // what --migrate would do, named
    assert!(
        out.contains("disable .github/workflows/bit-pr.yml")
            && out.contains("comment out `export` in .github/workflows/ci.yml"),
        "{out}"
    );
    assert!(!h.ws.join(WORKFLOW).exists());
    assert_eq!(h.read(".github/workflows/ci.yml"), MIXED);
    // a dry run shows it, writes nothing
    let out = h.bit("ci init --dry-run --migrate");
    assert!(
        out.contains("bit-pr.yml would be renamed to .github/workflows/bit-pr.yml.disabled")
            && out.contains("+  #     - run: bit ci merge --build")
            && out.contains("bit.yml would be written"),
        "{out}"
    );
    assert!(!h.ws.join(WORKFLOW).exists() && h.ws.join(".github/workflows/bit-pr.yml").exists());
    // --check: missing and duplicated
    let out = h.fails("ci init --check");
    assert!(
        out.contains("missing: .github/workflows/bit.yml has no bitx ci block")
            && out.contains("duplicated: another Bit CI exports too")
            && out.contains("2 problems"),
        "{out}"
    );
}

#[test]
fn keep_existing_adds_bitx_beside_the_legacy_workflow_with_a_warning() {
    let h = legacy_repo();
    let out = h.bit("ci init --keep-existing");
    assert!(
        out.contains("kept (--keep-existing): both pipelines will export the same components")
            && out.contains("wrote .github/workflows/bit.yml"),
        "{out}"
    );
    assert_eq!(h.read(".github/workflows/bit-pr.yml"), LEGACY_PR);
    assert_eq!(h.read(".github/workflows/ci.yml"), MIXED);
    yaml(&h.read(WORKFLOW));
    // still a duplicate for --check
    let out = h.fails("ci init --check");
    assert!(
        out.contains("duplicated") && !out.contains("missing"),
        "{out}"
    );
}

#[test]
fn migrate_disables_the_legacy_workflow_and_comments_out_the_bit_job() {
    let h = legacy_repo();
    let out = h.bit("ci init --migrate");
    assert!(out.contains("detected GitHub Actions"), "{out}");
    assert!(out.contains("disabled .github/workflows/bit-pr.yml (renamed to .github/workflows/bit-pr.yml.disabled)") && out.contains("migrated .github/workflows/ci.yml") && out.contains("wrote .github/workflows/bit.yml"), "{out}");
    assert!(!h.ws.join(".github/workflows/bit-pr.yml").exists());
    assert_eq!(h.read(".github/workflows/bit-pr.yml.disabled"), LEGACY_PR);
    let ci = h.read(".github/workflows/ci.yml");
    // the lint job byte-identical, the Bit job commented out
    let (lint, export) = MIXED.split_at(MIXED.find("  export:").unwrap());
    assert!(ci.starts_with(lint), "{ci}");
    let commented: String = export
        .lines()
        .map(|l| format!("  # {}\n", &l[2..]))
        .collect();
    assert_eq!(&ci[lint.len()..], format!("  # bitx ci init --migrate: replaced by bitx's managed `bitx ci run` block\n{commented}"), "{ci}");
    let y = yaml(&ci);
    assert!(
        y["jobs"]["export"].is_badvalue() && !y["jobs"]["lint"].is_badvalue(),
        "{ci}"
    );
    assert_eq!(
        block_body(&h.read(WORKFLOW)),
        expected_workflow("main", ".", "")
    );
    // nothing left to migrate: a rerun is up to date, --check passes
    let out = h.bit("ci init");
    assert!(
        out.contains("is up to date") && !out.contains("existing Bit CI"),
        "{out}"
    );
    let out = h.bit("ci init --check");
    assert!(out.contains("the Bit CI is up to date"), "{out}");
}

#[test]
fn a_legacy_bit_yml_is_replaced_by_bitx_on_migrate() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write(WORKFLOW, LEGACY_PR);
    let out = h.bit("ci init --migrate");
    assert!(out.contains("migrating: replace .github/workflows/bit.yml (every job in it is Bit's) with bitx's workflow") && out.contains("replaced the legacy Bit workflow .github/workflows/bit.yml with bitx's"), "{out}");
    assert_eq!(
        block_body(&h.read(WORKFLOW)),
        expected_workflow("main", ".", "")
    );
}

const GITLAB_EXISTING: &str = "# our pipeline\nstages:\n  - build\n  - test\n  - deploy\n\nvariables:\n  NODE_ENV: production  # keep\n\nbuild:\n  stage: build\n  script:\n    - make   # compile\n\ntest:\n  stage: test\n  script: [make test]\n";

#[test]
fn gitlab_gets_its_job_inserted_into_an_existing_pipeline() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write(".gitlab-ci.yml", GITLAB_EXISTING);
    let out = h.bit("ci init --gitlab");
    assert!(
        out.contains("added bitx's block to .gitlab-ci.yml") && out.contains("+bit:"),
        "{out}"
    );
    let text = h.read(".gitlab-ci.yml");
    assert!(
        text.starts_with(GITLAB_EXISTING),
        "appended after the other jobs, which stay byte-identical:\n{text}"
    );
    assert_eq!(outside_blocks(&text), GITLAB_EXISTING);
    let y = yaml(&text);
    assert_eq!(
        y["bit"]["stage"].as_str(),
        Some("deploy"),
        "the pipeline's last stage: {text}"
    );
    assert_eq!(
        strs(&y["bit"]["script"]).last().map(String::as_str),
        Some("bitx ci run --wait")
    );
    assert_eq!(strs(&y["build"]["script"]), ["make"]);
    assert_eq!(y["variables"]["NODE_ENV"].as_str(), Some("production"));
    // no workflow: rules of its own: none added outside the block
    assert!(y["workflow"].is_badvalue());
    let out = h.bit("ci init");
    assert!(out.contains("is up to date"), "{out}");
}

#[test]
fn azure_gets_a_job_a_stage_or_steps_by_the_pipelines_form() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    let forms = [
        ("jobs", "trigger: [main]\n\njobs:\n  - job: build   # ours\n    steps:\n      - script: make\n"),
        ("stages", "stages:\n- stage: build\n  jobs:\n  - job: build\n    steps:\n    - script: make\n"),
        ("steps", "pool:\n  vmImage: ubuntu-latest\nsteps:\n- checkout: self\n- script: |\n    make\n    make test\n  displayName: Build\n"),
    ];
    for (form, original) in forms {
        h.write("azure-pipelines.yml", original);
        let out = h.bit("ci init --azure");
        assert!(
            out.contains("added bitx's block to azure-pipelines.yml"),
            "{form}: {out}"
        );
        let text = h.read("azure-pipelines.yml");
        assert_eq!(outside_blocks(&text), original, "{form}: {text}");
        assert!(text.starts_with(original), "{form}: {text}");
        let y = yaml(&text);
        let steps = match form {
            "jobs" => {
                let jobs = y["jobs"].as_vec().unwrap();
                assert_eq!(
                    jobs.iter()
                        .map(|j| j["job"].as_str().unwrap())
                        .collect::<Vec<_>>(),
                    ["build", "bit"],
                    "{text}"
                );
                jobs[1]["steps"].clone()
            }
            "stages" => {
                let stages = y["stages"].as_vec().unwrap();
                assert_eq!(stages[1]["stage"].as_str(), Some("bit"), "{text}");
                assert_eq!(stages[1]["jobs"][0]["job"].as_str(), Some("bit"), "{text}");
                stages[1]["jobs"][0]["steps"].clone()
            }
            _ => {
                assert!(
                    out.contains("bitx's steps were added after the pipeline's own `steps:`"),
                    "{out}"
                );
                let steps = y["steps"].as_vec().unwrap();
                assert_eq!(
                    steps
                        .iter()
                        .filter(|s| !s["checkout"].is_badvalue())
                        .count(),
                    1,
                    "the pipeline's checkout only: {text}"
                );
                assert!(
                    steps.iter().any(|s| s["script"]
                        .as_str()
                        .is_some_and(|x| x.contains("git fetch --unshallow"))),
                    "{text}"
                );
                y["steps"].clone()
            }
        };
        assert!(
            steps.as_vec().unwrap().iter().any(|s| s["script"]
                .as_str()
                .is_some_and(|x| x.contains("bitx ci run --wait"))),
            "{form}: {text}"
        );
        let out = h.bit("ci init --azure");
        assert!(out.contains("is up to date"), "{form}: {out}");
    }
}

const BITBUCKET_EXISTING: &str = "image: python:3.12\n\ndefinitions:\n  caches:\n    pip: ~/.cache/pip\n  services:\n    db:\n      image: postgres\n\npipelines:\n  default:\n    - step:\n        script: [pytest]\n  branches:\n    main:\n      - step:\n          name: deploy\n          script:\n            - ./deploy.sh\n  pull-requests:\n    'feature/*':\n      - step:\n          script: [pytest]\n  tags:\n    'v*':\n      - step:\n          script: [./release.sh]\n";

#[test]
fn bitbucket_gets_its_cache_step_and_pipeline_entries_inserted() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write("bitbucket-pipelines.yml", BITBUCKET_EXISTING);
    h.bit("ci init --bitbucket");
    let text = h.read("bitbucket-pipelines.yml");
    assert_eq!(outside_blocks(&text), BITBUCKET_EXISTING, "{text}");
    let y = yaml(&text);
    assert_eq!(y["image"].as_str(), Some("python:3.12"));
    assert_eq!(
        y["definitions"]["caches"]["pip"].as_str(),
        Some("~/.cache/pip")
    );
    assert_eq!(
        y["definitions"]["caches"]["bitx-store"]["path"].as_str(),
        Some("~/.bitx/store")
    );
    assert_eq!(
        y["definitions"]["services"]["db"]["image"].as_str(),
        Some("postgres")
    );
    let is_bitx = |s: &Yaml| s["step"]["name"].as_str() == Some("bitx ci run");
    // default: (a '**' would take its pushes away) and every branch and pull request pattern get the step
    let default = y["pipelines"]["default"].as_vec().unwrap();
    assert!(default.len() == 2 && is_bitx(&default[1]), "{text}");
    assert!(y["pipelines"]["branches"]["**"].is_badvalue(), "{text}");
    let main = y["pipelines"]["branches"]["main"].as_vec().unwrap();
    assert!(
        main.len() == 2 && main[0]["step"]["name"].as_str() == Some("deploy") && is_bitx(&main[1]),
        "{text}"
    );
    let feature = y["pipelines"]["pull-requests"]["feature/*"]
        .as_vec()
        .unwrap();
    assert!(feature.len() == 2 && is_bitx(&feature[1]), "{text}");
    assert!(
        is_bitx(&y["pipelines"]["pull-requests"]["**"][0]),
        "every other pull request: {text}"
    );
    assert_eq!(
        y["pipelines"]["tags"]["v*"].as_vec().unwrap().len(),
        1,
        "tags untouched: {text}"
    );
    assert_eq!(blocks_in(&text), 6, "{text}");
    let out = h.bit("ci init");
    assert!(
        out.contains("detected Bitbucket Pipelines (bitx's block in bitbucket-pipelines.yml)")
            && out.contains("is up to date"),
        "{out}"
    );
}

#[test]
fn reruns_upgrade_an_untouched_block_and_keep_a_hand_edited_one() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.write(".gitlab-ci.yml", "build:\n  script: [make]\n");
    h.bit("ci init --gitlab");
    let current = h.read(".gitlab-ci.yml");
    // unchanged: up to date, nothing written
    let out = h.bit("ci init");
    assert!(out.contains(".gitlab-ci.yml is up to date"), "{out}");
    assert_eq!(headings(&out, "Next steps"), 1, "one heading: {out}");
    assert_eq!(h.read(".gitlab-ci.yml"), current);
    // an older template (its content untouched since), and a job the user added after it
    let old = current.replace("(managed, template v7)", "(managed, template v0)")
        + "late:\n  script: [make late]\n";
    h.write(".gitlab-ci.yml", &old);
    // (reported, not a failure: an older block keeps working)
    let out = h.bit("ci init --check");
    assert!(
        out.contains("outdated: .gitlab-ci.yml's block is template v0, bitx writes v7")
            && out.contains("keeps working"),
        "{out}"
    );
    assert!(
        !out.contains("is up to date") && out.contains("the Bit CI works (an older template"),
        "outdated isn't up to date: {out}"
    );
    // the v5, v4, v3 (release pull request) and v2 templates' blocks: outdated too, still working, not hand-edited
    for v in ["v5", "v4", "v3", "v2"] {
        h.write(
            ".gitlab-ci.yml",
            &current.replace(
                "(managed, template v7)",
                &format!("(managed, template {v})"),
            ),
        );
        let out = h.bit("ci init --check");
        assert!(
            out.contains(&format!("block is template {v}, bitx writes v7"))
                && out.contains("keeps working")
                && !out.contains("edited by hand"),
            "{out}"
        );
    }
    h.write(".gitlab-ci.yml", &old);
    let out = h.bit("ci init");
    assert!(
        out.contains("upgraded the bitx ci block in .gitlab-ci.yml (template v0 → v7)")
            && out.contains("-# >>> bitx ci (managed, template v0)")
            && out.contains("+# >>> bitx ci (managed, template v7)"),
        "{out}"
    );
    // the commit to make, under one heading
    assert_eq!(headings(&out, "Next steps"), 1, "one heading: {out}");
    assert!(out.contains("1. Commit and push it"), "{out}");
    let upgraded = h.read(".gitlab-ci.yml");
    assert_eq!(
        upgraded,
        current.clone() + "late:\n  script: [make late]\n",
        "upgraded where it is, the rest untouched"
    );
    h.bit("ci init --check");
    // edited by hand: kept, the diff shown, replaced only with --force
    let edited = upgraded.replace(
        "    - bitx ci run --wait\n",
        "    - bitx ci run --wait --verbose\n",
    );
    h.write(".gitlab-ci.yml", &edited);
    let out = h.bit("ci init --check");
    // an edit alone is informational - and not called up to date: what it runs isn't compared with the template
    assert!(
        out.contains("edited by hand")
            && out.contains(
                "the Bit CI is set up: its hand-edited block isn't compared with the template"
            ),
        "{out}"
    );
    assert!(!out.contains("up to date"), "{out}");
    let out = h.fails("ci init");
    assert!(
        out.contains("was edited by hand")
            && out.contains("-    - bitx ci run --wait --verbose")
            && out.contains("+    - bitx ci run --wait")
            && out.contains("--force"),
        "{out}"
    );
    assert_eq!(h.read(".gitlab-ci.yml"), edited);
    let out = h.bit("ci init --dry-run");
    assert!(out.contains("`--force` would replace it"), "{out}");
    assert_eq!(h.read(".gitlab-ci.yml"), edited);
    let out = h.bit("ci init --force");
    assert!(
        out.contains("replaced the hand-edited bitx ci block in .gitlab-ci.yml"),
        "{out}"
    );
    assert_eq!(h.read(".gitlab-ci.yml"), upgraded);
    yaml(&upgraded);
}

#[test]
fn check_exit_codes() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    // no provider to tell and nothing written: missing
    let out = h.fails("ci init --check");
    assert!(
        out.contains("missing: no CI file has a bitx ci block")
            && out.contains("--check: 1 problem"),
        "{out}"
    );
    let out = h.fails("ci init --check --github");
    assert!(
        out.contains("missing: .github/workflows/bit.yml has no bitx ci block"),
        "{out}"
    );
    assert!(!h.ws.join(WORKFLOW).exists(), "--check writes nothing");
    h.bit("ci init --github");
    let out = h.bit("ci init --check");
    assert!(
        out.contains("detected GitHub Actions (bitx's block in .github/workflows/bit.yml)")
            && out.contains("the Bit CI is up to date"),
        "{out}"
    );
    // the rendered file no longer matches (the default branch moved): outdated
    git(&h.ws, &["remote", "set-head", "origin", "-d"]);
    git(&h.ws, &["checkout", "-q", "-b", "trunk"]);
    git(&h.ws, &["push", "-q", "origin", "trunk"]);
    git(&h.ws, &["remote", "set-head", "origin", "trunk"]);
    let out = h.fails("ci init --check");
    assert!(
        out.contains(
            "outdated: .github/workflows/bit.yml differs from what bitx ci init writes now"
        ),
        "{out}"
    );
    // another provider's block: duplicated
    h.bit("ci init");
    h.write("bitbucket-pipelines.yml", &format!("{}\n", "pipelines:\n  default:\n    - step:\n        script:\n          - npx @teambit/bvm install\n          - bit ci merge"));
    let out = h.fails("ci init --check");
    assert!(
        out.contains("duplicated") && out.contains("bitbucket-pipelines.yml:5"),
        "{out}"
    );
    assert!(h
        .fails("ci init --check --force")
        .contains("cannot be used with"));
}

#[test]
fn migrate_replaces_a_legacy_gitlab_job_inside_the_pipeline() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    let original = "stages: [test, release]\n\ntest:\n  stage: test\n  script: [make test]\n\nbit-export:\n  stage: release\n  image: node:22\n  script:\n    - npx @teambit/bvm install\n    - bit ci merge --build\n";
    h.write(".gitlab-ci.yml", original);
    let out = h.fails("ci init");
    assert!(
        out.contains(".gitlab-ci.yml:11")
            && out.contains(".gitlab-ci.yml:12")
            && out.contains("--migrate"),
        "{out}"
    );
    let out = h.bit("ci init --migrate");
    assert!(
        out.contains("detected GitLab CI (Bit CI in .gitlab-ci.yml)")
            && out.contains("added bitx's block to .gitlab-ci.yml"),
        "{out}"
    );
    let text = h.read(".gitlab-ci.yml");
    assert!(text.starts_with("stages: [test, release]\n\ntest:\n  stage: test\n  script: [make test]\n\n# bitx ci init --migrate: replaced by bitx's managed `bitx ci run` block\n# bit-export:\n#   stage: release\n"), "{text}");
    let y = yaml(&text);
    assert!(
        y["bit-export"].is_badvalue() && y["bit"]["stage"].as_str() == Some("release"),
        "{text}"
    );
    let out = h.bit("ci init --check");
    assert!(out.contains("up to date"), "{out}");
}

/// Every workspace's CI file releases on merge by default, manifest mode too: the release pull request is opted into
/// with `ci init --release-mode pr` (manifest mode only), which a re-run and `--check` keep, and `--release-mode
/// on-merge` takes out.
#[test]
fn the_release_pull_request_is_opt_in() {
    let h = Helper::new();
    repo_at(&h, &h.ws, "main");
    h.bit("ci init --github");
    assert!(
        !fs::read_to_string(h.ws.join(WORKFLOW))
            .unwrap()
            .contains("ci run --wait --release-mode"),
        ".bitmap: on merge"
    );
    let out = h.fails("ci init --github --force --release-mode pr");
    assert!(out.contains("needs a manifest-mode workspace"), "{out}");
    let m = Helper::new();
    m.remove(".bitmap");
    repo_at(&m, &m.ws, "main");
    let out = m.bit("ci init --github");
    let text = fs::read_to_string(m.ws.join(WORKFLOW)).unwrap();
    assert!(
        text.contains("run: bitx ci run --wait\n")
            && !text.contains("ci run --wait --release-mode"),
        "manifest mode: on merge by default\n{text}"
    );
    assert!(
        out.contains("ci init --release-mode pr"),
        "the next steps say how to opt in:\n{out}"
    );
    let out = m.bit("ci init --github --release-mode pr");
    assert!(
        fs::read_to_string(m.ws.join(WORKFLOW))
            .unwrap()
            .contains("bitx ci run --wait --release-mode pr"),
        "{out}"
    );
    assert!(
        out.contains("release pull request") && out.contains("posts its \"bitx\" status"),
        "{out}"
    );
    // kept: a re-run and --check don't switch it back
    let out = m.bit("ci init --github");
    assert!(
        out.contains("up to date")
            && fs::read_to_string(m.ws.join(WORKFLOW))
                .unwrap()
                .contains("ci run --wait --release-mode pr"),
        "{out}"
    );
    let out = m.bit("ci init --check");
    assert!(out.contains("up to date"), "{out}");
    m.bit("ci init --github --release-mode on-merge");
    assert!(!fs::read_to_string(m.ws.join(WORKFLOW))
        .unwrap()
        .contains("ci run --wait --release-mode"));
}
