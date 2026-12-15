//! The git context of a CI export (`bitx ci pr`, `bitx ci merge`): the repository, branch and commit the exported
//! snaps or tags came from, which bit.cloud's exporter receives in the `push-options` header
//! (`{"origin":"export","git":{…}}`, built by `remote::push_options_header`) to link the export to its pull request.
//!
//! Read from GitHub Actions' environment and event payload, else from the git checkout. Every required field
//! (provider, repo, branch, sha) must be known, or there's no context at all: a partial one would link the export
//! to the wrong place.
//!
//! GitLab CI, Azure Pipelines and Bitbucket Pipelines jobs get their context from their own variables (provider
//! `gitlab`, `azure-devops`, `bitbucket`), but only behind [`PROVIDERS_SWITCH`]: bit.cloud's exporter accepts
//! provider `github` only so far. An Azure Pipelines build of a GitHub repository is provider `github`.

use serde::Serialize;
use serde_json::Value;

/// Which CI command exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Pr,
    Merge,
}

/// The `git` object of the push-options header (bit.cloud builds the pull request's URL itself: no `prUrl`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitContext {
    pub provider: &'static str,
    /// an enterprise host only (none for github.com)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// `owner/name`
    pub repo: String,
    pub branch: String,
    /// the full commit sha
    pub sha: String,
    pub event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci_run_url: Option<String>,
}

/// Where the context is read from, injected so tests mock the environment, git and GitHub's API.
pub struct Sources<'a> {
    /// an environment variable
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `git <args>`'s trimmed stdout
    pub git: &'a dyn Fn(&[&str]) -> Option<String>,
    /// the merged pull request of a commit (`repo`, `sha`), as GitHub's `/repos/{repo}/commits/{sha}/pulls` lists it
    pub merged_pull: &'a dyn Fn(&str, &str) -> Option<Value>,
}

/// Git hosts that aren't GitHub: an origin there gets no context (bit.cloud's integration is GitHub's).
const OTHER_PROVIDERS: &[&str] = &[
    "gitlab.com",
    "bitbucket.org",
    "dev.azure.com",
    "ssh.dev.azure.com",
    "vs-ssh.visualstudio.com",
    "codeberg.org",
];

/// `all`, or a comma-separated list of providers (gitlab, azure-devops, bitbucket): their CI jobs send a git context.
/// Off by default until bit.cloud's exporter accepts providers other than github.
pub const PROVIDERS_SWITCH: &str = "BITX_GIT_CONTEXT_PROVIDERS";

/// The context of this checkout's export, or None when a required field can't be determined.
pub fn gather(event: Event, src: &Sources) -> Option<GitContext> {
    let env = |k: &str| {
        (src.env)(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if env("GITHUB_REPOSITORY").is_none() {
        if let Some(ci) = other_ci(&env) {
            return gather_ci(ci, event, &env, src);
        }
    }
    let payload: Value = env("GITHUB_EVENT_PATH")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let event_pull = Some(&payload["pull_request"]).filter(|p| p.is_object());

    let (host, repo) = match env("GITHUB_REPOSITORY").filter(|r| valid_repo(r)) {
        Some(r) => (
            env("GITHUB_SERVER_URL")
                .and_then(|u| url_host(&u))
                .unwrap_or_else(|| "github.com".into()),
            r,
        ),
        None => parse_remote_url(&(src.git)(&["remote", "get-url", "origin"])?)?,
    };
    if OTHER_PROVIDERS.contains(&host.as_str()) || host.ends_with(".visualstudio.com") {
        return None;
    }

    let sha = match (event, event_pull) {
        // a pull request's GITHUB_SHA (and checkout) is GitHub's merge commit, not the branch's head
        (Event::Pr, Some(p)) => p["head"]["sha"].as_str().map(String::from),
        (Event::Pr, None)
            if env("GITHUB_EVENT_NAME").is_some_and(|e| e.starts_with("pull_request")) =>
        {
            None
        }
        _ => env("GITHUB_SHA").or_else(|| (src.git)(&["rev-parse", "HEAD"])),
    }
    .map(|s| s.to_ascii_lowercase())
    .filter(|s| full_sha(s))?;

    let pull = match (event, event_pull) {
        (Event::Pr, p) => p.cloned(),
        (Event::Merge, Some(p)) if p["merged"].as_bool() == Some(true) => Some(p.clone()),
        (Event::Merge, _) => (src.merged_pull)(&repo, &sha),
    };
    let pull_str = |path: &[&str]| {
        pull.as_ref()
            .and_then(|p| path.iter().fold(p, |v, k| &v[*k]).as_str())
            .map(String::from)
            .filter(|s| !s.is_empty())
    };

    let branch = match event {
        Event::Pr => env("GITHUB_HEAD_REF").or_else(|| pull_str(&["head", "ref"])),
        Event::Merge => pull_str(&["head", "ref"]),
    }
    .or_else(|| pushed_branch(&env, &payload))
    .or_else(|| {
        (src.git)(&["branch", "--show-current"])
            .filter(|b| !b.is_empty() && !b.starts_with("pull/"))
    })?;

    let ci_run_url = match (
        env("GITHUB_SERVER_URL"),
        env("GITHUB_REPOSITORY"),
        env("GITHUB_RUN_ID"),
    ) {
        (Some(server), Some(r), Some(run)) => Some(format!(
            "{}/{r}/actions/runs/{run}",
            server.trim_end_matches('/')
        )),
        _ => None,
    };
    Some(GitContext {
        provider: "github",
        host: Some(host).filter(|h| h != "github.com"),
        repo,
        branch,
        sha,
        event,
        pr_number: pull.as_ref().and_then(|p| p["number"].as_u64()),
        base_branch: pull_str(&["base", "ref"]),
        ci_run_url,
    })
}

/// What a non-GitHub CI job's variables say: the repository, the pushed branch and commit, the pull request.
struct CiVars {
    provider: &'static str,
    host: Option<String>,
    repo: Option<String>,
    branch: Option<String>,
    sha: Option<String>,
    /// a pull request pipeline's (number, source branch, source head commit, target branch)
    pull: Option<(u64, Option<String>, Option<String>, Option<String>)>,
    ci_run_url: Option<String>,
}

/// The CI provider of a job that isn't GitHub Actions: GitLab CI, Azure Pipelines or Bitbucket Pipelines.
fn other_ci(env: &dyn Fn(&str) -> Option<String>) -> Option<&'static str> {
    [
        ("GITLAB_CI", "gitlab"),
        ("TF_BUILD", "azure-devops"),
        ("BITBUCKET_BUILD_NUMBER", "bitbucket"),
    ]
    .into_iter()
    .find(|(k, _)| env(k).is_some())
    .map(|(_, p)| p)
}

/// The switch lets `provider` send its context (github always does).
fn provider_enabled(env: &dyn Fn(&str) -> Option<String>, provider: &str) -> bool {
    provider == "github"
        || env(PROVIDERS_SWITCH).is_some_and(|v| {
            v.split(',')
                .map(str::trim)
                .any(|p| p == "all" || p == provider)
        })
}

/// A GitLab, Azure Pipelines or Bitbucket job's context from its variables; a merge's pull request from the
/// provider's API (`src.merged_pull`, GitHub-shaped: `number`, `head.ref`, `base.ref`).
fn gather_ci(
    ci: &str,
    event: Event,
    env: &dyn Fn(&str) -> Option<String>,
    src: &Sources,
) -> Option<GitContext> {
    let v = match ci {
        "gitlab" => gitlab_vars(env),
        "azure-devops" => azure_vars(env),
        _ => bitbucket_vars(env),
    };
    if !provider_enabled(env, v.provider) {
        return None;
    }
    let repo = v.repo.filter(|r| !r.is_empty())?;
    let (pr_number, pr_branch, pr_sha, pr_base) = match v.pull {
        Some((n, b, s, base)) => (Some(n), b, s, base),
        None => (None, None, None, None),
    };
    let sha = match event {
        Event::Pr => pr_sha.or(v.sha),
        Event::Merge => v.sha,
    }
    .or_else(|| (src.git)(&["rev-parse", "HEAD"]))
    .map(|s| s.to_ascii_lowercase())
    .filter(|s| full_sha(s))?;
    let merged = match event {
        Event::Merge => (src.merged_pull)(&repo, &sha),
        Event::Pr => None,
    };
    let merged_str = |path: &[&str]| {
        merged
            .as_ref()
            .and_then(|p| path.iter().fold(p, |v, k| &v[*k]).as_str())
            .map(String::from)
            .filter(|s| !s.is_empty())
    };
    let (branch, number, base) = match event {
        Event::Pr => (pr_branch.or(v.branch), pr_number, pr_base),
        Event::Merge => (
            merged_str(&["head", "ref"]).or(v.branch),
            merged.as_ref().and_then(|p| p["number"].as_u64()),
            merged_str(&["base", "ref"]),
        ),
    };
    let branch =
        branch.or_else(|| (src.git)(&["branch", "--show-current"]).filter(|b| !b.is_empty()))?;
    Some(GitContext {
        provider: v.provider,
        host: v.host,
        repo,
        branch,
        sha,
        event,
        pr_number: number,
        base_branch: base,
        ci_run_url: v.ci_run_url,
    })
}

/// GitLab CI: CI_SERVER_HOST (a self-managed instance's; none for gitlab.com), CI_PROJECT_PATH, CI_COMMIT_*, and
/// a merge request pipeline's CI_MERGE_REQUEST_*.
fn gitlab_vars(env: &dyn Fn(&str) -> Option<String>) -> CiVars {
    let pull = env("CI_MERGE_REQUEST_IID")
        .and_then(|n| n.parse().ok())
        .map(|n| {
            (
                n,
                env("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME"),
                env("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA").or_else(|| env("CI_COMMIT_SHA")),
                env("CI_MERGE_REQUEST_TARGET_BRANCH_NAME"),
            )
        });
    let host = env("CI_SERVER_HOST")
        .or_else(|| env("CI_SERVER_URL").and_then(|u| url_host(&u)))
        .map(|h| h.to_ascii_lowercase())
        .filter(|h| h != "gitlab.com");
    CiVars {
        provider: "gitlab",
        host,
        repo: env("CI_PROJECT_PATH"),
        branch: env("CI_COMMIT_BRANCH"),
        sha: env("CI_COMMIT_SHA"),
        pull,
        ci_run_url: env("CI_PIPELINE_URL"),
    }
}

/// Azure Pipelines: an Azure Repos repository as `organization/project/repository` (the collection's host when it
/// isn't dev.azure.com), or a GitHub repository's `owner/name` (provider github). A pull request's
/// BUILD_SOURCEVERSION is the merge commit: its head is SYSTEM_PULLREQUEST_SOURCECOMMITID.
fn azure_vars(env: &dyn Fn(&str) -> Option<String>) -> CiVars {
    let github = env("BUILD_REPOSITORY_PROVIDER").as_deref() == Some("GitHub");
    let azure = crate::ci_event::azure_repo(env);
    let strip = |b: String| b.strip_prefix("refs/heads/").map(String::from).unwrap_or(b);
    let pull = if env("BUILD_REASON").as_deref() == Some("PullRequest") {
        let id = if github {
            env("SYSTEM_PULLREQUEST_PULLREQUESTNUMBER")
        } else {
            None
        }
        .or_else(|| env("SYSTEM_PULLREQUEST_PULLREQUESTID"));
        id.and_then(|n| n.parse().ok()).map(|n| {
            (
                n,
                env("SYSTEM_PULLREQUEST_SOURCEBRANCH").map(strip),
                env("SYSTEM_PULLREQUEST_SOURCECOMMITID"),
                env("SYSTEM_PULLREQUEST_TARGETBRANCH").map(strip),
            )
        })
    } else {
        None
    };
    let branch =
        env("BUILD_SOURCEBRANCH").and_then(|r| r.strip_prefix("refs/heads/").map(String::from));
    let ci_run_url = match (&azure, env("BUILD_BUILDID")) {
        (Some(a), Some(id)) => Some(format!(
            "{}/{}/_build/results?buildId={id}",
            a.collection_uri,
            a.project.replace(' ', "%20")
        )),
        _ => None,
    };
    let (provider, host, repo) = if github {
        (
            "github",
            None,
            env("BUILD_REPOSITORY_NAME").filter(|r| valid_repo(r)),
        )
    } else {
        (
            "azure-devops",
            azure
                .as_ref()
                .and_then(|a| url_host(&a.collection_uri))
                .filter(|h| h != "dev.azure.com"),
            azure.as_ref().map(|a| a.full()),
        )
    };
    CiVars {
        provider,
        host,
        repo,
        branch,
        sha: env("BUILD_SOURCEVERSION"),
        pull,
        ci_run_url,
    }
}

/// Bitbucket Pipelines (bitbucket.org only: Pipelines is Bitbucket Cloud's): BITBUCKET_REPO_FULL_NAME, the branch
/// and commit, a pull request pipeline's BITBUCKET_PR_*.
fn bitbucket_vars(env: &dyn Fn(&str) -> Option<String>) -> CiVars {
    let pull = env("BITBUCKET_PR_ID")
        .and_then(|n| n.parse().ok())
        .map(|n| {
            (
                n,
                env("BITBUCKET_BRANCH"),
                env("BITBUCKET_COMMIT"),
                env("BITBUCKET_PR_DESTINATION_BRANCH"),
            )
        });
    let origin = env("BITBUCKET_GIT_HTTP_ORIGIN")
        .map(|o| o.trim_end_matches('/').replacen("http://", "https://", 1));
    let ci_run_url = origin
        .zip(env("BITBUCKET_BUILD_NUMBER"))
        .map(|(o, n)| format!("{o}/pipelines/results/{n}"));
    CiVars {
        provider: "bitbucket",
        host: None,
        repo: env("BITBUCKET_REPO_FULL_NAME"),
        branch: env("BITBUCKET_BRANCH"),
        sha: env("BITBUCKET_COMMIT"),
        pull,
        ci_run_url,
    }
}

/// A push event's branch: GitHub Actions checks a push out detached, so git names no branch. GITHUB_REF (else the
/// payload's `ref`) must be a branch's `refs/heads/…` - a tag push has no branch - and GITHUB_REF_NAME names it.
fn pushed_branch(env: &dyn Fn(&str) -> Option<String>, payload: &Value) -> Option<String> {
    if env("GITHUB_EVENT_NAME").as_deref() != Some("push") {
        return None;
    }
    let r = env("GITHUB_REF").or_else(|| payload["ref"].as_str().map(String::from))?;
    let from_ref = r.strip_prefix("refs/heads/").filter(|b| !b.is_empty())?;
    Some(env("GITHUB_REF_NAME").unwrap_or_else(|| from_ref.to_string()))
}

/// `owner/name`: two non-empty segments.
fn valid_repo(r: &str) -> bool {
    let mut parts = r.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty())
}

/// A full commit sha: 40 hex characters (64 in a SHA-256 repository).
fn full_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `https://ghe.acme.com:8443/x` → `ghe.acme.com` (lower case; no credentials or port).
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host = authority
        .rsplit('@')
        .next()?
        .split(':')
        .next()?
        .to_ascii_lowercase();
    Some(host).filter(|h| !h.is_empty())
}

/// A git remote URL → (host, `owner/name`): `https://[user@]host[:port]/owner/name[.git]`,
/// `ssh://git@host[:port]/owner/name.git` and scp-like `git@host:owner/name.git`. None for a local path or a
/// `file://` remote.
pub fn parse_remote_url(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(
            scheme,
            "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git"
        ) {
            return None;
        }
        let (_, path) = rest.split_once('/')?;
        (url_host(url)?, path)
    } else {
        let (user_host, path) = url.split_once(':')?;
        let host = user_host.rsplit('@').next()?.to_ascii_lowercase();
        if host.is_empty() || host.contains(['/', '\\']) {
            return None;
        }
        (host, path)
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    valid_repo(path).then(|| (host, path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const MERGE_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";

    /// A mocked environment: env vars, git's answers (by joined args), GitHub's merged pull requests (by sha).
    struct Mock {
        env: HashMap<&'static str, String>,
        git: HashMap<&'static str, &'static str>,
        pulls: HashMap<&'static str, Value>,
    }

    impl Mock {
        fn new() -> Self {
            Mock {
                env: HashMap::new(),
                git: HashMap::new(),
                pulls: HashMap::new(),
            }
        }
        fn actions(mut self, event_name: &str, payload: Option<Value>) -> Self {
            self.env.insert("GITHUB_REPOSITORY", "acme/shop".into());
            self.env
                .insert("GITHUB_SERVER_URL", "https://github.com".into());
            self.env.insert("GITHUB_RUN_ID", "987".into());
            self.env.insert("GITHUB_EVENT_NAME", event_name.into());
            if let Some(p) = payload {
                // unique per payload: tests run in parallel, and the clock's resolution (microseconds on macOS) can't tell them apart
                let file = std::env::temp_dir().join(format!(
                    "bitx-git-context-{}.json",
                    uuid::Uuid::new_v4().simple()
                ));
                std::fs::write(&file, p.to_string()).unwrap();
                self.env
                    .insert("GITHUB_EVENT_PATH", file.to_string_lossy().to_string());
            }
            self
        }
        fn gather(&self, event: Event) -> Option<GitContext> {
            let env = |k: &str| self.env.get(k).cloned();
            let git = |args: &[&str]| self.git.get(args.join(" ").as_str()).map(|s| s.to_string());
            let merged_pull = |repo: &str, sha: &str| {
                assert_eq!(repo, "acme/shop");
                self.pulls.get(sha).cloned()
            };
            gather(
                event,
                &Sources {
                    env: &env,
                    git: &git,
                    merged_pull: &merged_pull,
                },
            )
        }
    }

    fn pr_payload() -> Value {
        serde_json::json!({ "pull_request": { "number": 123, "head": { "ref": "fix-cart", "sha": HEAD }, "base": { "ref": "main" } } })
    }

    fn header(ctx: Option<&GitContext>) -> String {
        crate::remote::push_options_header(ctx)
    }

    #[test]
    fn pull_request_event_uses_the_payloads_head_not_the_merge_commit() {
        let mut m = Mock::new().actions("pull_request", Some(pr_payload()));
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        m.env.insert("GITHUB_HEAD_REF", "fix-cart".into());
        let ctx = m.gather(Event::Pr);
        assert_eq!(
            header(ctx.as_ref()),
            format!(
                r#"{{"origin":"export","git":{{"provider":"github","repo":"acme/shop","branch":"fix-cart","sha":"{HEAD}","event":"pr","prNumber":123,"baseBranch":"main","ciRunUrl":"https://github.com/acme/shop/actions/runs/987"}}}}"#
            )
        );
    }

    #[test]
    fn pull_request_event_without_a_head_sha_has_no_context() {
        let mut m = Mock::new().actions(
            "pull_request",
            Some(serde_json::json!({ "pull_request": { "number": 1, "head": { "ref": "x" } } })),
        );
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        assert_eq!(m.gather(Event::Pr), None);
        assert_eq!(header(None), r#"{"origin":"export"}"#);
        // no payload at all on a pull_request event: GITHUB_SHA is still the merge commit
        let mut m = Mock::new().actions("pull_request", None);
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        m.env.insert("GITHUB_HEAD_REF", "x".into());
        assert_eq!(m.gather(Event::Pr), None);
    }

    #[test]
    fn merge_finds_the_pull_request_of_the_commit() {
        let mut m = Mock::new().actions(
            "push",
            Some(serde_json::json!({ "ref": "refs/heads/main" })),
        );
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        m.git.insert("branch --show-current", "main");
        m.pulls.insert(MERGE_SHA, serde_json::json!({ "number": 42, "merged_at": "2026-11-01T00:00:00Z", "head": { "ref": "fix-cart" }, "base": { "ref": "main" } }));
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!(
            (
                ctx.branch.as_str(),
                ctx.sha.as_str(),
                ctx.event,
                ctx.pr_number,
                ctx.base_branch.as_deref()
            ),
            ("fix-cart", MERGE_SHA, Event::Merge, Some(42), Some("main"))
        );
        assert!(header(Some(&ctx)).contains(r#""event":"merge","prNumber":42,"baseBranch":"main""#));
    }

    #[test]
    fn merge_on_a_closed_pull_request_event_reads_the_payload() {
        let mut payload = pr_payload();
        payload["pull_request"]["merged"] = true.into();
        let mut m = Mock::new().actions("pull_request", Some(payload));
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!(
            (ctx.branch.as_str(), ctx.sha.as_str(), ctx.pr_number),
            ("fix-cart", MERGE_SHA, Some(123))
        );
    }

    #[test]
    fn merge_without_a_pull_request_falls_back_to_the_git_branch() {
        let mut m = Mock::new().actions("push", None);
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        m.git.insert("branch --show-current", "main");
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!(
            (
                ctx.branch.as_str(),
                ctx.pr_number,
                ctx.base_branch.as_deref()
            ),
            ("main", None, None)
        );
    }

    #[test]
    fn push_event_reads_the_branch_from_the_ref_not_the_detached_checkout() {
        let mut m = Mock::new().actions(
            "push",
            Some(serde_json::json!({ "ref": "refs/heads/fix/cart" })),
        );
        m.env.insert("GITHUB_SHA", HEAD.into());
        m.env.insert("GITHUB_REF", "refs/heads/fix/cart".into());
        m.env.insert("GITHUB_REF_NAME", "fix/cart".into());
        m.git.insert("branch --show-current", "");
        let ctx = m.gather(Event::Pr).unwrap();
        assert_eq!(
            (ctx.branch.as_str(), ctx.sha.as_str(), ctx.pr_number),
            ("fix/cart", HEAD, None)
        );
        // no GITHUB_REF_NAME: the branch from GITHUB_REF
        m.env.remove("GITHUB_REF_NAME");
        assert_eq!(m.gather(Event::Pr).unwrap().branch, "fix/cart");
        // no GITHUB_REF either: the payload's ref
        m.env.remove("GITHUB_REF");
        assert_eq!(m.gather(Event::Pr).unwrap().branch, "fix/cart");
    }

    #[test]
    fn push_to_the_default_branch_without_a_pull_request_is_that_branch() {
        let mut m = Mock::new().actions("push", None);
        m.env.insert("GITHUB_SHA", MERGE_SHA.into());
        m.env.insert("GITHUB_REF", "refs/heads/main".into());
        m.env.insert("GITHUB_REF_NAME", "main".into());
        m.git.insert("branch --show-current", "");
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!((ctx.branch.as_str(), ctx.sha.as_str()), ("main", MERGE_SHA));
    }

    #[test]
    fn tag_push_and_other_events_dont_read_the_ref() {
        // a tag push: GITHUB_REF_NAME is the tag, not a branch
        let mut m = Mock::new().actions("push", None);
        m.env.insert("GITHUB_SHA", HEAD.into());
        m.env.insert("GITHUB_REF", "refs/tags/v1.0.0".into());
        m.env.insert("GITHUB_REF_NAME", "v1.0.0".into());
        m.git.insert("branch --show-current", "");
        assert_eq!(m.gather(Event::Pr), None);
        // a workflow_dispatch's ref is the branch it ran on, but it isn't a push: git's answer stands
        let mut m = Mock::new().actions("workflow_dispatch", None);
        m.env.insert("GITHUB_SHA", HEAD.into());
        m.env.insert("GITHUB_REF", "refs/heads/main".into());
        m.env.insert("GITHUB_REF_NAME", "main".into());
        m.git.insert("branch --show-current", "local");
        assert_eq!(m.gather(Event::Pr).unwrap().branch, "local");
    }

    #[test]
    fn missing_required_fields_mean_no_context() {
        // no repository anywhere
        let mut m = Mock::new();
        m.git.insert("rev-parse HEAD", HEAD);
        m.git.insert("branch --show-current", "fix-cart");
        assert_eq!(m.gather(Event::Pr), None);
        // no branch: a detached HEAD outside Actions
        let mut m = Mock::new();
        m.git
            .insert("remote get-url origin", "https://github.com/acme/shop.git");
        m.git.insert("rev-parse HEAD", HEAD);
        m.git.insert("branch --show-current", "");
        assert_eq!(m.gather(Event::Pr), None);
        // a short sha
        let mut m = Mock::new().actions("push", None);
        m.env.insert("GITHUB_SHA", "0123456".into());
        m.env.insert("GITHUB_HEAD_REF", "fix-cart".into());
        assert_eq!(m.gather(Event::Pr), None);
        // a non-GitHub origin
        let mut m = Mock::new();
        m.git
            .insert("remote get-url origin", "git@gitlab.com:acme/shop.git");
        m.git.insert("rev-parse HEAD", HEAD);
        m.git.insert("branch --show-current", "fix-cart");
        assert_eq!(m.gather(Event::Pr), None);
    }

    #[test]
    fn enterprise_host_is_sent() {
        let mut m = Mock::new().actions("pull_request", Some(pr_payload()));
        m.env
            .insert("GITHUB_SERVER_URL", "https://ghe.acme.com".into());
        let ctx = m.gather(Event::Pr).unwrap();
        assert_eq!(ctx.host.as_deref(), Some("ghe.acme.com"));
        assert_eq!(
            ctx.ci_run_url.as_deref(),
            Some("https://ghe.acme.com/acme/shop/actions/runs/987")
        );
        assert!(header(Some(&ctx)).starts_with(r#"{"origin":"export","git":{"provider":"github","host":"ghe.acme.com","repo":"acme/shop","#));
    }

    #[test]
    fn outside_actions_reads_the_git_checkout() {
        let mut m = Mock::new();
        m.git.insert(
            "remote get-url origin",
            "ssh://git@ghe.acme.com:2222/acme/shop.git",
        );
        m.git
            .insert("rev-parse HEAD", "0123456789ABCDEF0123456789ABCDEF01234567");
        m.git.insert("branch --show-current", "fix-cart");
        let ctx = m.gather(Event::Pr).unwrap();
        assert_eq!(
            ctx,
            GitContext {
                provider: "github",
                host: Some("ghe.acme.com".into()),
                repo: "acme/shop".into(),
                branch: "fix-cart".into(),
                sha: HEAD.into(),
                event: Event::Pr,
                pr_number: None,
                base_branch: None,
                ci_run_url: None
            }
        );
    }

    #[test]
    fn remote_urls() {
        let gh = |r: &str| Some(("github.com".to_string(), r.to_string()));
        assert_eq!(
            parse_remote_url("https://github.com/acme/shop.git"),
            gh("acme/shop")
        );
        assert_eq!(
            parse_remote_url("https://x-access-token:secret@github.com/acme/shop"),
            gh("acme/shop")
        );
        assert_eq!(
            parse_remote_url("git@github.com:acme/shop.git"),
            gh("acme/shop")
        );
        assert_eq!(
            parse_remote_url("ssh://git@GitHub.com/acme/shop.git/"),
            gh("acme/shop")
        );
        assert_eq!(
            parse_remote_url("git@ghe.acme.com:acme/shop.git"),
            Some(("ghe.acme.com".into(), "acme/shop".into()))
        );
        assert_eq!(parse_remote_url("/tmp/origin.git"), None);
        assert_eq!(parse_remote_url("file:///tmp/acme/shop.git"), None);
        assert_eq!(parse_remote_url("https://github.com/acme"), None);
    }

    const SHA_B: &str = "1111111111111111111111111111111111111111";

    fn ci_mock(vars: &[(&'static str, &str)]) -> Mock {
        let mut m = Mock::new();
        for (k, v) in vars {
            m.env.insert(k, v.to_string());
        }
        m
    }

    #[test]
    fn other_providers_need_the_switch() {
        let vars = [
            ("GITLAB_CI", "true"),
            ("CI_PROJECT_PATH", "acme/shop"),
            ("CI_COMMIT_BRANCH", "fix-cart"),
            ("CI_COMMIT_SHA", HEAD),
            ("CI_SERVER_HOST", "gitlab.com"),
        ];
        let mut m = ci_mock(&vars);
        // without the switch: no context, not even a guessed one from the origin (a self-managed GitLab's host would
        // look like GitHub Enterprise)
        m.git.insert(
            "remote get-url origin",
            "https://gitlab.acme.com/acme/shop.git",
        );
        assert_eq!(m.gather(Event::Pr), None);
        m.env.insert(PROVIDERS_SWITCH, "bitbucket".into());
        assert_eq!(m.gather(Event::Pr), None);
        m.env.insert(PROVIDERS_SWITCH, "bitbucket, gitlab".into());
        assert_eq!(m.gather(Event::Pr).map(|c| c.provider), Some("gitlab"));
        m.env.insert(PROVIDERS_SWITCH, "all".into());
        assert_eq!(m.gather(Event::Pr).map(|c| c.provider), Some("gitlab"));
    }

    #[test]
    fn gitlab_context() {
        let vars = [
            (PROVIDERS_SWITCH, "all"),
            ("GITLAB_CI", "true"),
            ("CI_PROJECT_PATH", "acme/web/shop"),
            ("CI_SERVER_HOST", "gitlab.acme.com"),
            (
                "CI_PIPELINE_URL",
                "https://gitlab.acme.com/acme/web/shop/-/pipelines/9",
            ),
            ("CI_COMMIT_SHA", HEAD),
            ("CI_MERGE_REQUEST_IID", "7"),
            ("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME", "fix-cart"),
            ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "main"),
        ];
        let ctx = ci_mock(&vars).gather(Event::Pr).unwrap();
        assert_eq!(
            header(Some(&ctx)),
            format!(
                r#"{{"origin":"export","git":{{"provider":"gitlab","host":"gitlab.acme.com","repo":"acme/web/shop","branch":"fix-cart","sha":"{HEAD}","event":"pr","prNumber":7,"baseBranch":"main","ciRunUrl":"https://gitlab.acme.com/acme/web/shop/-/pipelines/9"}}}}"#
            )
        );
        // the push to the default branch: the merged merge request from the API
        let mut m = ci_mock(&[
            (PROVIDERS_SWITCH, "all"),
            ("GITLAB_CI", "true"),
            ("CI_PROJECT_PATH", "acme/shop"),
            ("CI_SERVER_HOST", "gitlab.com"),
            ("CI_COMMIT_BRANCH", "main"),
            ("CI_COMMIT_SHA", MERGE_SHA),
        ]);
        m.pulls.insert(MERGE_SHA, serde_json::json!({ "number": 7, "head": { "ref": "fix-cart" }, "base": { "ref": "main" } }));
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!(
            (
                ctx.host,
                ctx.branch.as_str(),
                ctx.sha.as_str(),
                ctx.pr_number,
                ctx.base_branch.as_deref()
            ),
            (None, "fix-cart", MERGE_SHA, Some(7), Some("main"))
        );
        // no merged merge request: the pushed branch
        m.pulls.clear();
        let ctx = m.gather(Event::Merge).unwrap();
        assert_eq!((ctx.branch.as_str(), ctx.pr_number), ("main", None));
    }

    #[test]
    fn azure_context() {
        let base = [
            (PROVIDERS_SWITCH, "all"),
            ("TF_BUILD", "True"),
            ("SYSTEM_COLLECTIONURI", "https://dev.azure.com/acme/"),
            ("SYSTEM_TEAMPROJECT", "Shop"),
            ("BUILD_REPOSITORY_NAME", "web"),
            ("BUILD_REPOSITORY_PROVIDER", "TfsGit"),
            ("BUILD_BUILDID", "55"),
        ];
        let pr = [
            ("BUILD_REASON", "PullRequest"),
            ("BUILD_SOURCEVERSION", MERGE_SHA),
            ("SYSTEM_PULLREQUEST_PULLREQUESTID", "17"),
            ("SYSTEM_PULLREQUEST_SOURCEBRANCH", "refs/heads/fix/cart"),
            ("SYSTEM_PULLREQUEST_TARGETBRANCH", "refs/heads/main"),
            ("SYSTEM_PULLREQUEST_SOURCECOMMITID", HEAD),
        ];
        let ctx = ci_mock(&[&base[..], &pr].concat())
            .gather(Event::Pr)
            .unwrap();
        assert_eq!(
            ctx,
            GitContext {
                provider: "azure-devops",
                host: None,
                repo: "acme/Shop/web".into(),
                branch: "fix/cart".into(),
                sha: HEAD.into(),
                event: Event::Pr,
                pr_number: Some(17),
                base_branch: Some("main".into()),
                ci_run_url: Some(
                    "https://dev.azure.com/acme/Shop/_build/results?buildId=55".into()
                )
            }
        );
        let push = [
            ("BUILD_REASON", "IndividualCI"),
            ("BUILD_SOURCEBRANCH", "refs/heads/fix/cart"),
            ("BUILD_SOURCEVERSION", SHA_B),
            ("SYSTEM_COLLECTIONURI", "https://acme.visualstudio.com/"),
        ];
        let ctx = ci_mock(&[&base[..], &push].concat())
            .gather(Event::Pr)
            .unwrap();
        assert_eq!(
            (
                ctx.host.as_deref(),
                ctx.branch.as_str(),
                ctx.sha.as_str(),
                ctx.pr_number
            ),
            (Some("acme.visualstudio.com"), "fix/cart", SHA_B, None)
        );
        // a GitHub repository on Azure Pipelines: provider github, no switch needed
        let gh = [
            ("TF_BUILD", "True"),
            ("BUILD_REPOSITORY_PROVIDER", "GitHub"),
            ("BUILD_REPOSITORY_NAME", "acme/shop"),
            ("BUILD_REASON", "PullRequest"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTID", "999"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTNUMBER", "7"),
            ("SYSTEM_PULLREQUEST_SOURCEBRANCH", "fix-cart"),
            ("SYSTEM_PULLREQUEST_SOURCECOMMITID", HEAD),
        ];
        let ctx = ci_mock(&gh).gather(Event::Pr).unwrap();
        assert_eq!(
            (
                ctx.provider,
                ctx.repo.as_str(),
                ctx.pr_number,
                ctx.branch.as_str()
            ),
            ("github", "acme/shop", Some(7), "fix-cart")
        );
    }

    #[test]
    fn bitbucket_context() {
        let vars = [
            (PROVIDERS_SWITCH, "all"),
            ("BITBUCKET_BUILD_NUMBER", "42"),
            ("BITBUCKET_REPO_FULL_NAME", "acme/shop"),
            ("BITBUCKET_BRANCH", "fix-cart"),
            ("BITBUCKET_COMMIT", HEAD),
            ("BITBUCKET_PR_ID", "7"),
            ("BITBUCKET_PR_DESTINATION_BRANCH", "main"),
            (
                "BITBUCKET_GIT_HTTP_ORIGIN",
                "http://bitbucket.org/acme/shop",
            ),
        ];
        let ctx = ci_mock(&vars).gather(Event::Pr).unwrap();
        assert_eq!(
            header(Some(&ctx)),
            format!(
                r#"{{"origin":"export","git":{{"provider":"bitbucket","repo":"acme/shop","branch":"fix-cart","sha":"{HEAD}","event":"pr","prNumber":7,"baseBranch":"main","ciRunUrl":"https://bitbucket.org/acme/shop/pipelines/results/42"}}}}"#
            )
        );
        // a short commit: no context
        let mut m = ci_mock(&vars);
        m.env.insert("BITBUCKET_COMMIT", "abc".into());
        assert_eq!(m.gather(Event::Pr), None);
    }

    #[test]
    fn header_is_ascii() {
        let ctx = GitContext {
            provider: "github",
            host: None,
            repo: "acme/shop".into(),
            branch: "fix-ü-😀\"".into(),
            sha: HEAD.into(),
            event: Event::Pr,
            pr_number: None,
            base_branch: None,
            ci_run_url: None,
        };
        let h = header(Some(&ctx));
        assert!(h.is_ascii(), "{h}");
        assert!(h.contains(r#""branch":"fix-\u00fc-\ud83d\ude00\"""#), "{h}");
        let back: Value = serde_json::from_str(&h).unwrap();
        assert_eq!(back["git"]["branch"], "fix-ü-😀\"");
    }
}
