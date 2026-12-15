//! A CI's first run on a new repository: the bit.cloud token's names (BIT_CLOUD_TOKEN first, the legacy
//! BIT_CONFIG_USER_TOKEN still read, an empty one unset), a run without any token failing before any work with the
//! steps to add it, an export bit.cloud refuses for the token naming the token's source and the fix, `bitx ci init`'s
//! first next step (the `gh secret set` command) and an older block keeping its secret's name.
//!
//! Nothing reaches bit.cloud: every run sets BITX_BIT_CLOUD=off and a private HOME; bit.cloud is a mock on 127.0.0.1
//! (BIT_CONFIG_SYMPHONY_URL).

use crate::common;

use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

const SCOPE: &str = "acme.shop";
const WORKFLOW: &str = ".github/workflows/bit.yml";

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A workspace on bit.cloud's scope acme.shop (no remote of its own: an export goes to bit.cloud), its two components
/// new, committed in git with a bare origin, on the branch `feature/cart`.
fn repo() -> Helper {
    let h = Helper::new_with_scope(SCOPE);
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            &format!("module.exports = () => '{c}';"),
        );
        h.bit(&format!("add {c}"));
    }
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    let origin = h.root.join("origin.git");
    git(
        &h.root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(&h.ws, &["init", "-q", "-b", "main"]);
    git(&h.ws, &["add", "-A"]);
    git(&h.ws, &["commit", "-q", "-m", "initial"]);
    git(
        &h.ws,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&h.ws, &["push", "-q", "-u", "origin", "main"]);
    git(&h.ws, &["checkout", "-q", "-b", "feature/cart"]);
    h
}

/// `bitx <args>` as a CI job: no token or CI identity of the machine's, `env` on top.
fn ci(h: &Helper, args: &[&str], env: &[(&str, &str)]) -> Run {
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
        .env("BITX_BIT_CLOUD", "off")
        .env("BITX_RUNTIME", "lazy");
    for k in [
        "BIT_CLOUD_TOKEN",
        "BIT_CONFIG_USER_TOKEN",
        "BIT_CLOUD_ID_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "BIT_CONFIG_SYMPHONY_URL",
        "BIT_CONFIG_CLOUD_DOMAIN",
        "BITX_CI_AUTH_URL",
        "BITX_DEBUG",
        "GITLAB_CI",
        "TF_BUILD",
        "BITBUCKET_BUILD_NUMBER",
        "CIRCLE_BRANCH",
    ] {
        c.env_remove(k);
    }
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GITHUB_")) {
        c.env_remove(k);
    }
    c.envs(env.iter().copied());
    let out = c.output().unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
        ok: out.status.success(),
    }
}

/// GitHub Actions' variables for a push to `branch` of acme/shop.
fn github_push(h: &Helper, branch: &str) -> Vec<(String, String)> {
    let file = h
        .root
        .join(format!("event-{}.json", branch.replace('/', "-")));
    fs::write(&file, json!({ "ref": format!("refs/heads/{branch}"), "repository": { "default_branch": "main", "full_name": "acme/shop" } }).to_string()).unwrap();
    vec![
        ("GITHUB_ACTIONS".into(), "true".into()),
        ("GITHUB_EVENT_NAME".into(), "push".into()),
        (
            "GITHUB_EVENT_PATH".into(),
            file.to_string_lossy().to_string(),
        ),
        ("GITHUB_REPOSITORY".into(), "acme/shop".into()),
        ("GITHUB_REF".into(), format!("refs/heads/{branch}")),
        ("GITHUB_REF_NAME".into(), branch.into()),
    ]
}

fn refs(v: &[(String, String)]) -> Vec<(&str, &str)> {
    v.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

/// One request the bit.cloud mock got.
#[derive(Clone, Debug)]
struct Req {
    path: String,
    auth: String,
}

/// bit.cloud on 127.0.0.1: the scope lookup, an empty scope, and the exporter answering `put` with `export_end` (its
/// NDJSON final line).
struct Cloud {
    url: String,
    reqs: Arc<Mutex<Vec<Req>>>,
}

/// The export's Ripple CI job on the mock: its phase (a failed one fails comp1's container, its Sign task), its
/// container's build log (None: the log can't be fetched), or bit.cloud refusing the token's reads.
#[derive(Clone)]
struct RippleJob {
    phase: &'static str,
    log: Option<Vec<String>>,
    denied: bool,
}

impl Default for RippleJob {
    fn default() -> Self {
        RippleJob {
            phase: "SUCCESS",
            log: Some(Vec::new()),
            denied: false,
        }
    }
}

impl Cloud {
    fn start(export_end: Value) -> Self {
        Self::start_seq(vec![export_end])
    }

    /// The exporter answering each `put` with the next of `export_ends` (the last one again after them).
    fn start_seq(export_ends: Vec<Value>) -> Self {
        Self::start_with(export_ends, RippleJob::default())
    }

    fn start_with(export_ends: Vec<Value>, ripple: RippleJob) -> Self {
        let answers = Arc::new(Mutex::new(std::collections::VecDeque::from(export_ends)));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let (rec, base) = (reqs.clone(), url.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let (mut len, mut auth) = (0usize, String::new());
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let lower = h.to_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization:") {
                        auth = h[14..].trim().to_string();
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let path = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                rec.lock().unwrap().push(Req {
                    path: path.clone(),
                    auth,
                });
                let text = String::from_utf8_lossy(&body).to_string();
                let mut out = stream;
                if path.starts_with("/ripple-ci/api/job/log/") {
                    match &ripple.log {
                        Some(lines) => {
                            let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n");
                            for l in lines {
                                let _ = write!(out, "data: {}\n\n", json!({ "message": l }));
                            }
                        }
                        None => {
                            let _ = write!(out, "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                        }
                    }
                    continue;
                }
                let resp = if path.starts_with("/exporter/api/put") {
                    let mut a = answers.lock().unwrap();
                    let end = if a.len() > 1 {
                        a.pop_front().unwrap()
                    } else {
                        a.front().cloned().unwrap()
                    };
                    format!("{end}\n")
                } else if path == "/graphql" && text.contains("getScope") {
                    json!({ "data": { "getScope": { "isLegacy": false, "apis": { "url": base } } } }).to_string()
                } else if path == "/graphql"
                    && ripple.denied
                    && (text.contains("getJob") || text.contains("listJobs"))
                {
                    json!({ "errors": [{ "message": "access denied" }] }).to_string()
                } else if path == "/graphql" && text.contains("getComponentBuildSummary") {
                    json!({ "data": { "getComponentBuildSummary": { "id": format!("{SCOPE}/comp1"), "name": "comp1", "tasks": [{ "name": "Sign", "status": { "status": "FAILURE" } }] } } }).to_string()
                } else if path == "/graphql" && text.contains("getJob") {
                    // Ripple CI: the export's job, finished
                    let graph = if ripple.phase == "FAILURE" {
                        json!({ "nodes": [{ "id": "comp1-container", "attr": { "ids": [format!("{SCOPE}/comp1@0.0.1")], "status": { "name": "comp1-container", "phase": "FAILURE" } } }] })
                    } else {
                        json!({ "nodes": [] })
                    };
                    let job = json!({ "id": "job-1", "slug": "job-1-slug", "laneId": "acme.shop/feature-cart", "status": { "startedAt": "2026-11-07T10:00:00.000Z", "finishedAt": "2026-11-07T10:01:00.000Z", "phase": ripple.phase }, "ciGraph": graph.to_string() });
                    json!({ "data": { "getJob": job } }).to_string()
                } else if path == "/graphql" {
                    json!({ "data": null }).to_string()
                } else {
                    String::new()
                };
                let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Cloud { url, reqs }
    }

    fn reqs(&self) -> Vec<Req> {
        self.reqs.lock().unwrap().clone()
    }
}

/// bit.cloud's exporter refusing an upload without a token it accepts (its own words, typo and all).
fn refused() -> Value {
    json!({ "end": true, "message": "please make sure that your logged in to bit.cloud", "data": { "isError": true, "successIds": [], "failedScopes": [SCOPE], "errors": [] } })
}

// ---------------------------------------------------------------- the token's names

#[test]
fn bit_cloud_token_is_read_first_and_an_empty_variable_counts_as_unset() {
    let h = Helper::new();
    let get = |env: &[(&str, &str)]| {
        ci(&h, &["config", "get", "user.token"], env)
            .out
            .trim()
            .to_string()
    };
    assert_eq!(get(&[("BIT_CLOUD_TOKEN", "new-name")]), "new-name");
    assert_eq!(
        get(&[("BIT_CONFIG_USER_TOKEN", "legacy-name")]),
        "legacy-name"
    );
    assert_eq!(
        get(&[
            ("BIT_CLOUD_TOKEN", "new-name"),
            ("BIT_CONFIG_USER_TOKEN", "legacy-name")
        ]),
        "new-name"
    );
    // a secret that isn't set: the workflow passes an empty value
    assert_eq!(
        get(&[
            ("BIT_CLOUD_TOKEN", ""),
            ("BIT_CONFIG_USER_TOKEN", "legacy-name")
        ]),
        "legacy-name"
    );
    assert_eq!(
        get(&[
            ("BIT_CLOUD_TOKEN", "new-name"),
            ("BIT_CONFIG_USER_TOKEN", "")
        ]),
        "new-name"
    );
}

// ---------------------------------------------------------------- no token: fail fast

#[test]
fn a_ci_run_without_a_token_fails_before_any_work_with_the_steps_to_add_it() {
    let h = repo();
    let mut env = github_push(&h, "feature/cart");
    // the workflow's secret isn't set: both names empty
    env.push(("BIT_CLOUD_TOKEN".into(), String::new()));
    env.push(("BIT_CONFIG_USER_TOKEN".into(), String::new()));
    let r = ci(&h, &["ci", "run"], &refs(&env));
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("no bit.cloud token: add the repository secret BIT_CLOUD_TOKEN (a bit.cloud access token with write access to acme.shop)"), "{}", r.out);
    assert!(
        r.out.contains("gh secret set BIT_CLOUD_TOKEN -R acme/shop")
            && r.out
                .contains("https://github.com/acme/shop/settings/secrets/actions"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("Access tokens") && r.out.contains("/acme/~settings/access-tokens"),
        "{}",
        r.out
    );
    // before the install, the status and the snap
    assert!(
        !r.out.contains("Installing dependencies")
            && !r.out.contains("Workspace Status")
            && !r.out.contains("snapped 2 components"),
        "{}",
        r.out
    );
    assert!(
        h.bitmap()["comp1"]["version"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{}",
        h.bitmap()
    );
    // a dry run exports nothing: no token needed
    let r = ci(
        &h,
        &["ci", "run", "--dry-run", "--skip-install", "--no-verify"],
        &refs(&env),
    );
    assert!(!r.out.contains("no bit.cloud token"), "{}", r.out);
}

#[test]
fn ci_merge_without_a_token_fails_before_tagging() {
    let h = repo();
    git(&h.ws, &["checkout", "-q", "main"]);
    let r = ci(&h, &["ci", "merge"], &[]);
    assert!(
        !r.ok
            && r.out.contains("no bit.cloud token: set BIT_CLOUD_TOKEN")
            && r.out.contains("bitx login"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("tagged 2"), "{}", r.out);
    assert!(
        h.bitmap()["comp1"]["version"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{}",
        h.bitmap()
    );
}

#[test]
fn a_workflow_passing_another_secret_is_told_to_set_that_one() {
    let h = repo();
    // an older workflow: the legacy variable, from a secret of its own name
    h.write(WORKFLOW, "jobs:\n  bit:\n    steps:\n      - run: bitx ci run\n        env:\n          BIT_CONFIG_USER_TOKEN: ${{ secrets.BIT_CONFIG_USER_TOKEN }}\n");
    let mut env = github_push(&h, "feature/cart");
    env.push(("BIT_CONFIG_USER_TOKEN".into(), String::new()));
    let r = ci(&h, &["ci", "pr"], &refs(&env));
    assert!(
        !r.ok
            && r.out
                .contains("gh secret set BIT_CONFIG_USER_TOKEN -R acme/shop"),
        "{}",
        r.out
    );
}

#[test]
fn a_token_from_bit_cloud_token_gets_past_the_check() {
    let h = repo();
    let cloud = Cloud::start(refused());
    let mut env = github_push(&h, "feature/cart");
    env.push(("BIT_CLOUD_TOKEN".into(), "tok-secret-1234".into()));
    env.push(("BIT_CONFIG_SYMPHONY_URL".into(), cloud.url.clone()));
    let r = ci(
        &h,
        &["ci", "run", "--skip-install", "--no-verify"],
        &refs(&env),
    );
    assert!(!r.out.contains("no bit.cloud token"), "{}", r.out);
    // the export reached bit.cloud with that token, and bit.cloud's refusal says which token it was
    let put = cloud
        .reqs()
        .into_iter()
        .find(|q| q.path.starts_with("/exporter/api/put"))
        .unwrap_or_else(|| panic!("no export:\n{}", r.out));
    assert_eq!(put.auth, "Bearer tok-secret-1234");
    assert!(
        !r.ok
            && r.out
                .contains("token used: the BIT_CLOUD_TOKEN environment variable"),
        "{}",
        r.out
    );
    // (only in GitHub's mask command, which hides it from the log)
    assert!(
        !r.out
            .lines()
            .filter(|l| !l.starts_with("::add-mask::"))
            .any(|l| l.contains("tok-secret-1234")),
        "the token was printed:\n{}",
        r.out
    );
}

// ---------------------------------------------------------------- an export refused for the token

#[test]
fn an_export_refused_for_the_token_names_the_token_and_the_fix() {
    let h = Helper::new_with_scope(SCOPE);
    h.populate_in(SCOPE, 1);
    h.bit("tag -m first");
    let cloud = Cloud::start(refused());
    let r = ci(
        &h,
        &["export"],
        &[
            ("BIT_CONFIG_SYMPHONY_URL", &cloud.url),
            ("BIT_CONFIG_USER_TOKEN", "tok-legacy-5678"),
        ],
    );
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains(
            "bit.cloud refused the export: \"please make sure that your logged in to bit.cloud\""
        ),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("token used: the BIT_CONFIG_USER_TOKEN environment variable"),
        "{}",
        r.out
    );
    assert!(
        r.out
            .contains("invalid or expired, or it has no write access to acme.shop"),
        "{}",
        r.out
    );
    assert!(
        !r.out.contains("tok-legacy-5678"),
        "the token was printed:\n{}",
        r.out
    );
    // no token at all: it's missing
    let r = ci(&h, &["export"], &[("BIT_CONFIG_SYMPHONY_URL", &cloud.url)]);
    assert!(
        !r.ok && r.out.contains("token used: none") && r.out.contains("the token is missing"),
        "{}",
        r.out
    );
}

// ---------------------------------------------------------------- ci init

#[test]
fn ci_init_next_steps_start_with_the_gh_secret_command() {
    let h = Helper::new_with_scope(SCOPE);
    git(&h.ws, &["init", "-q", "-b", "main"]);
    git(&h.ws, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    git(
        &h.ws,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/shop.git",
        ],
    );
    let out = h.bit("ci init --github");
    assert!(
        out.contains("1. gh secret set BIT_CLOUD_TOKEN -R acme/shop"),
        "{out}"
    );
    assert!(
        out.contains("a bit.cloud access token with write access to acme.shop")
            && out.contains("/acme/~settings/access-tokens"),
        "{out}"
    );
    let text = h.read(WORKFLOW);
    assert!(
        text.contains("BIT_CLOUD_TOKEN: ${{ secrets.BIT_CLOUD_TOKEN }}")
            && !text.contains("BIT_CONFIG_USER_TOKEN:"),
        "{text}"
    );
    // Bit's runtime cached, keyed on bitx's version
    assert!(
        text.contains("path: ~/.bitx/runtime")
            && text
                .contains("key: bitx-runtime-${{ runner.os }}-${{ steps.bitx.outputs.version }}"),
        "{text}"
    );
}

/// The block `bitx ci init` wrote before the bit.cloud token's new name (template v1), as it wrote it.
fn v1_block() -> String {
    let body = include_str!("fixtures/ci-init-v1-bit.yml").replace("\r\n", "\n");
    let hash = sha1_smol::Sha1::from(body.as_bytes()).digest().to_string();
    format!(
        "# >>> bitx ci (managed, template v1) sha1:{}\n{body}# <<< bitx ci\n",
        &hash[..12]
    )
}

#[test]
fn an_older_block_is_outdated_not_hand_edited_and_keeps_its_secret_on_upgrade() {
    let h = Helper::new_with_scope(SCOPE);
    git(&h.ws, &["init", "-q", "-b", "main"]);
    git(&h.ws, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    git(
        &h.ws,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/shop.git",
        ],
    );
    h.write(WORKFLOW, &v1_block());
    // reported, not a failure: the old block keeps working
    let out = h.bit("ci init --check");
    assert!(
        out.contains("outdated")
            && out.contains("template v1")
            && out.contains("keeps working")
            && !out.contains("edited by hand"),
        "{out}"
    );
    let out = h.bit("ci init");
    assert!(
        out.contains("upgraded the bitx ci block") && out.contains("template v1 →"),
        "{out}"
    );
    let text = h.read(WORKFLOW);
    // the existing secret keeps working: same variable, same secret
    assert!(
        text.contains("BIT_CONFIG_USER_TOKEN: ${{ secrets.BIT_CONFIG_USER_TOKEN }}")
            && !text.contains("secrets.BIT_CLOUD_TOKEN"),
        "{text}"
    );
    assert!(text.contains("path: ~/.bitx/runtime"), "{text}");
    // the block had its secret: a reminder that it must be set instead of its steps, and the commit
    assert!(!out.contains("gh secret set"), "{out}");
    assert!(out.contains("1. Commit and push it") && out.contains("the block bitx wrote before already uses the secret BIT_CONFIG_USER_TOKEN: make sure it's set in the repository"), "{out}");
    // and it's current now
    let out = h.bit("ci init --check");
    assert!(!out.contains("outdated"), "{out}");
    // a rerun (or --force over an untouched block) asks for no secret either
    for line in ["ci init", "ci init --force"] {
        let out = h.bit(line);
        assert!(
            out.contains("is up to date")
                && !out.contains("gh secret set")
                && !out.contains("Commit and push"),
            "{line}: {out}"
        );
    }
}

// ---------------------------------------------------------------- the developer's pull of CI's versions

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

#[test]
fn after_a_pull_of_ci_versions_status_lists_them_to_import_and_install_fetches_them() {
    let h = Helper::with_remote("remote-scope");
    h.populate_in("remote-scope", 2);
    // the developer's local scope while the components were new; CI then tagged and exported them, and a git pull
    // brought its .bitmap: versions this scope doesn't have
    let before = h.root.join("scope-before");
    copy_dir(&h.ws.join(".bit"), &before);
    h.bit("tag -m ci");
    h.bit("export");
    fs::remove_dir_all(h.ws.join(".bit")).unwrap();
    copy_dir(&before, &h.ws.join(".bit"));
    let r = h.run("status");
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains("NEW VERSIONS TO IMPORT")
            && r.out.contains("bitx import")
            && r.out.contains("0.0.1 isn't in the local scope yet"),
        "{}",
        r.out
    );
    assert!(
        !r.out.contains("invalid") && !r.out.contains("fix the issues above"),
        "{}",
        r.out
    );
    // legacy's install imports first
    let out = h.bit("install");
    assert!(
        out.contains("fetching 2 component versions .bitmap names"),
        "{out}"
    );
    let out = h.bit("status");
    assert!(
        !out.contains("TO IMPORT") && !out.contains("invalid"),
        "{out}"
    );
}

// ---------------------------------------------------------------- the Ripple CI wait, from bit.cloud's answer

/// GitHub Actions' variables for pull request #7 of acme/shop, from `feature/cart` (its head) to main.
fn github_pull_request(h: &Helper) -> Vec<(String, String)> {
    let head = git(&h.ws, &["rev-parse", "HEAD"]);
    let file = h.root.join("event-pull-request.json");
    let event = json!({ "action": "opened", "repository": { "default_branch": "main", "full_name": "acme/shop" }, "pull_request": { "number": 7, "title": "Cart", "body": "", "html_url": "https://github.com/acme/shop/pull/7", "merged": false, "head": { "ref": "feature/cart", "sha": head }, "base": { "ref": "main" } } });
    fs::write(&file, event.to_string()).unwrap();
    vec![
        ("GITHUB_ACTIONS".into(), "true".into()),
        ("GITHUB_EVENT_NAME".into(), "pull_request".into()),
        (
            "GITHUB_EVENT_PATH".into(),
            file.to_string_lossy().to_string(),
        ),
        ("GITHUB_REPOSITORY".into(), "acme/shop".into()),
    ]
}

/// A pull request's `--wait` follows bit.cloud's answer to the export: listing no Ripple CI job (an empty
/// `metadata.jobs`, or none at all), there's nothing to wait for - said, and the run passes at once without asking
/// Ripple CI; listing one, that job is looked up and reported.
#[test]
fn a_pull_requests_wait_follows_bit_clouds_answer_to_the_export() {
    let stored = |jobs: Option<Value>| {
        let mut data =
            json!({ "successIds": [format!("{SCOPE}/comp1"), format!("{SCOPE}/comp2")] });
        if let Some(j) = jobs {
            data["metadata"] = json!({ "jobs": j });
        }
        json!({ "end": true, "data": data })
    };
    for (end, listed) in [
        (stored(Some(json!([]))), false),
        (stored(None), false),
        (stored(Some(json!(["job-1-slug"]))), true),
    ] {
        let h = repo();
        let cloud = Cloud::start(end.clone());
        let mut env = github_pull_request(&h);
        env.push(("BIT_CLOUD_TOKEN".into(), "tok-secret-1234".into()));
        env.push(("BIT_CONFIG_SYMPHONY_URL".into(), cloud.url.clone()));
        let r = ci(
            &h,
            &[
                "ci",
                "run",
                "--skip-install",
                "--no-verify",
                "--wait",
                "--wait-timeout",
                "20s",
                "--wait-interval",
                "50ms",
            ],
            &refs(&env),
        );
        assert!(r.ok, "{end}:\n{}", r.out);
        assert!(
            cloud
                .reqs()
                .iter()
                .any(|q| q.path.starts_with("/exporter/api/put")),
            "no export:\n{}",
            r.out
        );
        assert!(
            !r.out.contains("waiting for Ripple CI"),
            "{end}:\n{}",
            r.out
        );
        if listed {
            assert!(
                r.out.contains("Ripple CI job job-1-slug") && r.out.contains("Ripple CI success"),
                "{end}:\n{}",
                r.out
            );
        } else {
            assert!(r.out.contains("nothing for Ripple CI to build: bit.cloud started no Ripple CI job for the export"), "{end}:\n{}", r.out);
            assert!(!r.out.contains("◆ Ripple CI job"), "{end}:\n{}", r.out);
        }
    }
}

// ---------------------------------------------------------------- a release's Ripple CI build

/// bit.cloud storing the export and naming the Ripple CI job it started.
fn stored_with_job() -> Value {
    json!({ "end": true, "data": { "successIds": [format!("{SCOPE}/comp1"), format!("{SCOPE}/comp2")], "metadata": { "jobs": ["job-1-slug"] } } })
}

/// A build log whose Sign task failed comp1 (a registry refusing its package).
fn sign_failure_log() -> Vec<String> {
    [
        "signing 2 components",
        "The following errors were found while running the build pipeline",
        "Failed task 1: \"teambit.pkg/pkg:PublishComponents\"",
        "component: acme.shop/comp1",
        "Error: npm ERR! 403 Forbidden - PUT https://registry.npmjs.org/@acme%2fshop.comp1",
        "Found 1 errors in 1 components",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The repository's main with comp1 and comp2 new, released by `args` (`ci run` on the push, or `ci merge`) against
/// a bit.cloud whose Ripple CI job is `ripple`.
fn release(ripple: RippleJob, args: &[&str]) -> (Helper, Run, String) {
    let (h, r, md, _) = release_with(stored_with_job(), ripple, args);
    (h, r, md)
}

fn release_with(
    export_end: Value,
    ripple: RippleJob,
    args: &[&str],
) -> (Helper, Run, String, Cloud) {
    let h = repo();
    git(&h.ws, &["checkout", "-q", "main"]);
    let cloud = Cloud::start_with(vec![export_end], ripple);
    let summary = h.root.join("summary.md");
    let mut env = github_push(&h, "main");
    env.push(("BIT_CLOUD_TOKEN".into(), "tok-secret-1234".into()));
    env.push(("BIT_CONFIG_SYMPHONY_URL".into(), cloud.url.clone()));
    env.push((
        "GITHUB_STEP_SUMMARY".into(),
        summary.to_string_lossy().to_string(),
    ));
    let r = ci(&h, args, &refs(&env));
    assert!(
        cloud
            .reqs()
            .iter()
            .any(|q| q.path.starts_with("/exporter/api/put")),
        "no export:\n{}",
        r.out
    );
    // the commit-back landed whatever Ripple CI said: the repository is never behind the scope
    let origin = h.root.join("origin.git");
    let last = git(
        &h.root,
        &[
            "--git-dir",
            origin.to_str().unwrap(),
            "log",
            "-1",
            "--format=%s",
            "main",
        ],
    );
    assert!(
        last.contains("[skip ci]"),
        "no commit-back on origin ({last}):\n{}",
        r.out
    );
    let md = fs::read_to_string(&summary).unwrap_or_default();
    (h, r, md, cloud)
}

const WAIT: [&str; 5] = ["--wait", "--wait-timeout", "20s", "--wait-interval", "50ms"];

/// A release run looks at the Ripple CI job its export started: without --wait, a failed build is a warning - its
/// errors in the log, warning annotations, the summary - and the run passes; with --wait the run fails, after the
/// commit-back. `ci run` on the push to main and `ci merge` alike.
#[test]
fn a_releases_failed_ripple_build_warns_and_with_wait_fails_after_the_commit_back() {
    let failed = RippleJob {
        phase: "FAILURE",
        log: Some(sign_failure_log()),
        denied: false,
    };
    for args in [
        vec!["ci", "run", "--skip-install", "--no-verify"],
        vec!["ci", "merge"],
    ] {
        let (_h, r, md) = release(failed.clone(), &args);
        assert!(
            r.ok,
            "without --wait a failed Ripple CI build doesn't fail the release ({args:?}):\n{}",
            r.out
        );
        assert!(
            r.out.contains("◆ Ripple CI job job-1-slug") && r.out.contains("Ripple CI failed"),
            "{}",
            r.out
        );
        assert!(
            r.out.contains("✖ acme.shop/comp1 · Sign")
                && r.out.contains("teambit.pkg/pkg:PublishComponents")
                && r.out.contains("Error: npm ERR! 403 Forbidden"),
            "{}",
            r.out
        );
        assert!(
            r.out.contains("full log: https://bit.cloud/") && r.out.contains("/job/job-1-slug"),
            "{}",
            r.out
        );
        assert!(r.out.contains("::warning title=Ripple CI failed for the release::the release's export built with errors on Ripple CI (the run passes without --wait): acme.shop/comp1"), "{}", r.out);
        assert!(
            r.out
                .contains("::warning title=Ripple CI · acme.shop/comp1 · Sign::"),
            "{}",
            r.out
        );
        assert!(!r.out.contains("::error title=Ripple CI"), "{}", r.out);
        assert!(
            md.contains("| Ripple build | [failed") && md.contains("Error: npm ERR! 403 Forbidden"),
            "{md}"
        );

        let args: Vec<&str> = args.iter().copied().chain(WAIT).collect();
        let (_h, r, _) = release(failed.clone(), &args);
        assert!(!r.ok, "{args:?}:\n{}", r.out);
        assert!(
            r.out
                .contains("the Ripple CI build of the release failed: acme.shop/comp1"),
            "{}",
            r.out
        );
        assert!(
            r.out
                .contains("::error title=Ripple CI · acme.shop/comp1 · Sign::")
                && r.out.contains("Error: npm ERR! 403 Forbidden"),
            "{}",
            r.out
        );
        assert!(
            !r.out.contains("Rolling Back"),
            "nothing to roll back after the export:\n{}",
            r.out
        );
    }
    // a passing build: said, no warning
    let (_h, r, _) = release(
        RippleJob::default(),
        &["ci", "run", "--skip-install", "--no-verify"],
    );
    assert!(
        r.ok && r.out.contains("Ripple CI success") && !r.out.contains("::warning title=Ripple CI"),
        "{}",
        r.out
    );
}

/// bit.cloud's answer to a release's export naming no Ripple CI job: nothing to wait for - the run doesn't ask Ripple
/// CI, and --wait doesn't hold the release job.
#[test]
fn a_release_whose_export_started_no_ripple_job_doesnt_wait() {
    let args: Vec<&str> = [
        "ci",
        "run",
        "--skip-install",
        "--no-verify",
        "--wait",
        "--wait-timeout",
        "30m",
        "--wait-interval",
        "50ms",
    ]
    .into();
    let (_h, r, _, cloud) = release_with(
        stored(),
        RippleJob {
            phase: "FAILURE",
            ..RippleJob::default()
        },
        &args,
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        r.out.contains(
            "nothing for Ripple CI to build: bit.cloud started no Ripple CI job for the export"
        ),
        "{}",
        r.out
    );
    assert!(
        !cloud
            .reqs()
            .iter()
            .any(|q| q.path.starts_with("/ripple-ci"))
            && !r.out.contains("◆ Ripple CI job"),
        "{}",
        r.out
    );
    // (no wall clock: nothing waited for - no wait note, no timeout)
    assert!(
        !r.out.contains("waiting for Ripple CI") && !r.out.contains("didn't finish"),
        "{}",
        r.out
    );
}

/// bit.cloud refusing the token's Ripple CI reads: without --wait a warning naming the owner, the run passes; with
/// --wait the run fails saying so.
#[test]
fn a_release_whose_ripple_job_the_token_cant_read_warns_and_with_wait_fails() {
    let denied = RippleJob {
        denied: true,
        ..RippleJob::default()
    };
    let (_h, r, _) = release(
        denied.clone(),
        &["ci", "run", "--skip-install", "--no-verify"],
    );
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("::warning title=Ripple CI not checked::the token can't read Ripple CI for acme: set BIT_CLOUD_TOKEN to a token with Ripple access"), "{}", r.out);
    let args: Vec<&str> = ["ci", "run", "--skip-install", "--no-verify"]
        .into_iter()
        .chain(WAIT)
        .collect();
    let (h, r, _, cloud) = release_with(stored_with_job(), denied, &args);
    assert!(!r.ok, "{}", r.out);
    let refused = "--wait needs to read the Ripple CI build, and bit.cloud refused: the token can't read Ripple CI for acme: set BIT_CLOUD_TOKEN to a token with Ripple access";
    assert!(r.out.contains(refused), "{}", r.out);
    // rerunning the job on the released commit: nothing new to export, and nothing this commit released found
    // (no soft tag settled) - no Ripple CI job to prove its own: the rerun passes without asking
    let mut env = github_push(&h, "main");
    env.push(("BIT_CLOUD_TOKEN".into(), "tok-secret-1234".into()));
    env.push(("BIT_CONFIG_SYMPHONY_URL".into(), cloud.url.clone()));
    env.push(("GITHUB_RUN_ATTEMPT".into(), "2".into()));
    let exports = cloud
        .reqs()
        .iter()
        .filter(|q| q.path.starts_with("/exporter/api/put"))
        .count();
    let r = ci(&h, &args, &refs(&env));
    assert_eq!(
        cloud
            .reqs()
            .iter()
            .filter(|q| q.path.starts_with("/exporter/api/put"))
            .count(),
        exports,
        "the rerun exported:\n{}",
        r.out
    );
    assert!(r.ok, "{}", r.out);
    assert!(
        !r.out.contains(refused) && !r.out.contains("Ripple CI not checked"),
        "{}",
        r.out
    );
}

// ---------------------------------------------------------------- an export bit.cloud queues behind another

/// bit.cloud's exporter answering that the scope is busy with export `current` (legacy's ServerIsBusy, after its
/// minute of waiting for the scope).
fn busy(current: &str) -> Value {
    let msg = format!("fatal: the server is busy by other exports. total exports (including yours) in the queue: 2,\nthe current export-id in queue is \"{current}\".\nin a few minutes, bit.cloud will try to complete the export for you.\nif the remote scopes are not updated, please contact support.\n");
    json!({ "end": true, "message": "", "data": { "isError": true, "successIds": [], "failedScopes": [SCOPE], "errors": [{ "message": msg }] } })
}

fn stored() -> Value {
    json!({ "end": true, "data": { "successIds": [format!("{SCOPE}/comp1"), format!("{SCOPE}/comp2")], "metadata": { "jobs": [] } } })
}

/// An export id begun `ago` ago (bit.cloud's ids start with their start time, in ms).
fn export_id(ago: std::time::Duration) -> String {
    let ms = (std::time::SystemTime::now() - ago)
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    format!("{ms}-4242")
}

fn pr_env(h: &Helper, cloud: &Cloud, summary: &Path, wait_secs: &str) -> Vec<(String, String)> {
    let mut env = github_pull_request(h);
    env.push(("BIT_CLOUD_TOKEN".into(), "tok-secret-1234".into()));
    env.push(("BIT_CONFIG_SYMPHONY_URL".into(), cloud.url.clone()));
    env.push((
        "GITHUB_STEP_SUMMARY".into(),
        summary.to_string_lossy().to_string(),
    ));
    env.push(("BITX_CI_EXPORT_BUSY_WAIT".into(), wait_secs.into()));
    env.push(("BITX_EXPORT_BUSY_RETRY_MS".into(), "200".into()));
    env
}

fn puts(cloud: &Cloud) -> usize {
    cloud
        .reqs()
        .iter()
        .filter(|q| q.path.starts_with("/exporter/api/put"))
        .count()
}

/// A CI export queued behind another export of the scope is sent again until bit.cloud takes it: the run passes.
#[test]
fn a_ci_export_queued_for_a_moment_is_sent_again_and_passes() {
    let h = repo();
    let cloud = Cloud::start_seq(vec![
        busy(&export_id(std::time::Duration::from_secs(30))),
        stored(),
    ]);
    let summary = h.root.join("summary.md");
    let r = ci(
        &h,
        &["ci", "run", "--skip-install", "--no-verify"],
        &refs(&pr_env(&h, &cloud, &summary, "60")),
    );
    assert!(r.ok, "{}", r.out);
    assert_eq!(puts(&cloud), 2, "{}", r.out);
    assert!(!r.out.contains("Rolling Back"), "{}", r.out);
    assert!(r.out.contains("exported 2 components"), "{}", r.out);
}

/// Queued for longer than the run waits: the run fails saying bit.cloud is busy with which export, since when, and
/// what to do in CI (re-run the job once bit.cloud shows the lane; a stuck queue: ask support to release that
/// export) - the workspace put back as after any failure, and the report doesn't call the lane created.
#[test]
fn a_ci_export_still_queued_fails_with_ci_advice() {
    for (ago, stuck) in [
        (std::time::Duration::from_secs(40), false),
        (std::time::Duration::from_secs(73 * 60), true),
    ] {
        let h = repo();
        let id = export_id(ago);
        let cloud = Cloud::start(busy(&id));
        let summary = h.root.join("summary.md");
        let r = ci(
            &h,
            &["ci", "run", "--skip-install", "--no-verify"],
            &refs(&pr_env(&h, &cloud, &summary, "1")),
        );
        assert!(!r.ok, "{}", r.out);
        // sent again while the wait lasted
        assert!(puts(&cloud) >= 2, "{}", r.out);
        assert!(
            r.out.contains(&format!(
                "bit.cloud is busy with another export of {SCOPE} (export {id}, started "
            )),
            "{}",
            r.out
        );
        assert!(
            r.out.contains("bitx waited ") && r.out.contains("sending the export "),
            "{}",
            r.out
        );
        if stuck {
            assert!(
                r.out.contains("started 73m ago")
                    && r.out.contains("looks stuck")
                    && r.out
                        .contains(&format!("Ask bit.cloud support to release export {id}.")),
                "{}",
                r.out
            );
        } else {
            assert!(
                r.out.contains("usually within minutes") && !r.out.contains("looks stuck"),
                "{}",
                r.out
            );
        }
        assert!(r.out.contains(&format!("Re-run this job once bit.cloud shows lane {SCOPE}/feature-cart: a run before that makes new versions that conflict with the queued ones")), "{}", r.out);
        // no terminal advice in CI; the pull request's workspace put back (its lane comes from bit.cloud)
        assert!(
            !r.out.contains("lane fetch") && !r.out.contains("Don't export again"),
            "{}",
            r.out
        );
        assert!(
            r.out.contains("Rolling Back")
                && r.out
                    .contains("(bit.cloud completes the queued export of the lane)"),
            "{}",
            r.out
        );
        let md = fs::read_to_string(&summary).unwrap_or_default();
        // (the report's lane line; the run summary's table below it says what the run did locally)
        assert!(md.contains("**Lane** `acme.shop/feature-cart` not on bit.cloud: this run's export is queued on bit.cloud behind another export of the scope") && !md.contains("**Lane** `acme.shop/feature-cart` created"), "{md}\n{}", r.out);
        assert!(md.contains(&format!("The run failed: bit.cloud is busy with another export of {SCOPE} (export {id}, started ")), "{md}");
    }
}

/// A terminal's `bitx export` queued: said at once (no waiting), with the terminal's advice - and when the export
/// holding the scope has held it for long, that bit.cloud's queue looks stuck and which export to ask support about.
#[test]
fn a_terminal_export_queued_is_said_at_once_with_the_queue_age() {
    let h = Helper::new_with_scope(SCOPE);
    h.populate_in(SCOPE, 1);
    h.bit("tag -m first");
    let id = export_id(std::time::Duration::from_secs(2 * 3600));
    let cloud = Cloud::start(busy(&id));
    let r = ci(
        &h,
        &["export"],
        &[
            ("BIT_CONFIG_SYMPHONY_URL", &cloud.url),
            ("BIT_CONFIG_USER_TOKEN", "tok"),
        ],
    );
    assert!(!r.ok, "{}", r.out);
    assert_eq!(puts(&cloud), 1, "{}", r.out);
    assert!(
        r.out.contains(&format!(
            "bit.cloud queued this export: {SCOPE} is busy with export {id}, started 2h 00m ago"
        )),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("looks stuck")
            && r.out
                .contains(&format!("Ask bit.cloud support to release export {id}")),
        "{}",
        r.out
    );
    // a recent one: wait, don't export again
    let id = export_id(std::time::Duration::from_secs(20));
    let cloud = Cloud::start(busy(&id));
    let r = ci(
        &h,
        &["export"],
        &[
            ("BIT_CONFIG_SYMPHONY_URL", &cloud.url),
            ("BIT_CONFIG_USER_TOKEN", "tok"),
        ],
    );
    assert!(
        !r.ok && r.out.contains("Don't export again") && !r.out.contains("looks stuck"),
        "{}",
        r.out
    );
}
