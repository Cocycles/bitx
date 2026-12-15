//! The CI event a `bitx ci run` job runs for, and what bitx does about it - the git-branch ↔ Bit-lane lifecycle:
//!
//! | git event                                   | action                                                         |
//! |---------------------------------------------|----------------------------------------------------------------|
//! | push to a branch other than the default     | the branch's lane snapped and exported (one lane per branch)   |
//! | pull request opened / reopened / synchronize | the same lane update, then the lane's change request opened    |
//! |   (a force-push or rebase of the branch)    |   the lane reset to the branch (bit_core::lane_mirror)         |
//! | pull request edited                         | the change request's title and description updated             |
//! | pull request closed, merged                 | nothing: the push to the default branch releases it            |
//! | push to the default branch                  | `ci merge`, then the pull request's change request marked done |
//! | pull request closed, not merged             | the change request closed, the lane archived                   |
//! | branch deleted                              | the lane deleted                                               |
//!
//! Detection reads the CI provider's environment. Each provider is one `detect_*` function returning the
//! provider-neutral [`Event`], and [`plan`] stays the same for all of them:
//!
//! - GitHub Actions: GITHUB_EVENT_NAME and the GITHUB_EVENT_PATH payload - every event above;
//! - GitLab CI (GITLAB_CI): CI_PIPELINE_SOURCE `push` and `merge_request_event`;
//! - Azure Pipelines (TF_BUILD): BUILD_REASON `IndividualCI` / `BatchedCI` and `PullRequest`;
//! - Bitbucket Pipelines (BITBUCKET_BUILD_NUMBER): a branch, tag or pull request (BITBUCKET_PR_ID) pipeline.
//!
//! GitLab, Azure and Bitbucket run no pipeline for a pull request closed without merging or a deleted branch
//! ([`undelivered`]): those lanes stay until removed by hand. A merge is the push to the default branch on every
//! provider, so it is handled the same. Their pipelines don't say whether a pull request was just opened or pushed
//! to (the action is `synchronize`, which opens the change request when there is none), and Azure's and Bitbucket's
//! don't carry its title and description (`bitx ci run` reads them from the provider's API when it can).

use serde::Serialize;
use serde_json::Value;

/// A pull request, as the event names it (the change request's source).
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: Option<u64>,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    /// the pull request's branch
    pub head_ref: String,
    pub head_sha: Option<String>,
    pub base_ref: Option<String>,
}

/// What happened in git, provider-neutral.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Event {
    /// commits pushed to a branch (`deleted`: the push deleted it)
    Push {
        branch: String,
        sha: Option<String>,
        deleted: bool,
    },
    /// a tag pushed: nothing for a lane
    TagPush { tag: String },
    /// a pull request's `action` (opened, synchronize, closed, ...); `merged` on a closed one
    PullRequest {
        action: String,
        merged: bool,
        pull: PullRequest,
    },
    /// a branch or tag deleted (`ref_type`: branch or tag)
    Delete { ref_type: String, name: String },
    /// any other event, by the provider's name for it
    Other { name: String },
}

/// The event of this CI job: which provider, the event, the repository and its default branch.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detected {
    /// the CI provider: github, gitlab, azure-devops or bitbucket
    pub provider: &'static str,
    /// where the repository is hosted: the provider, except an Azure Pipelines build of a GitHub repository (github)
    pub repo_provider: &'static str,
    /// the provider's own event name (`pull_request.synchronize`, `push`, `delete`, ...)
    pub name: String,
    pub event: Event,
    /// `owner/name` (GitLab: the project's full path; Azure Repos: `organization/project/repository`)
    pub repo: Option<String>,
    pub default_branch: Option<String>,
}

/// The pull request events a provider never runs a pipeline for (none on GitHub): `bitx ci run` can't act on them.
pub fn undelivered(provider: &str) -> &'static [&'static str] {
    match provider {
        "gitlab" => &["a merge request closed without merging", "a deleted branch"],
        "azure-devops" | "bitbucket" => {
            &["a pull request closed without merging", "a deleted branch"]
        }
        _ => &[],
    }
}

/// The CI job's event, or None when no supported CI provider's environment is there.
pub fn detect(env: &dyn Fn(&str) -> Option<String>) -> Option<Detected> {
    let env = |k: &str| {
        env(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    detect_github(&env)
        .or_else(|| detect_gitlab(&env))
        .or_else(|| detect_azure(&env))
        .or_else(|| detect_bitbucket(&env))
}

/// GitHub Actions: GITHUB_EVENT_NAME, with the webhook payload GITHUB_EVENT_PATH points at.
fn detect_github(env: &dyn Fn(&str) -> Option<String>) -> Option<Detected> {
    let name = env("GITHUB_EVENT_NAME")?;
    let payload: Value = env("GITHUB_EVENT_PATH")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let s = |v: &Value| v.as_str().map(String::from).filter(|s| !s.is_empty());
    let default_branch = s(&payload["repository"]["default_branch"]);
    let repo = env("GITHUB_REPOSITORY").or_else(|| s(&payload["repository"]["full_name"]));
    let (label, event) = match name.as_str() {
        "push" => {
            let r = s(&payload["ref"])
                .or_else(|| env("GITHUB_REF"))
                .unwrap_or_default();
            let event = match (r.strip_prefix("refs/heads/"), r.strip_prefix("refs/tags/")) {
                (Some(b), _) => Event::Push {
                    branch: b.to_string(),
                    sha: s(&payload["after"]).or_else(|| env("GITHUB_SHA")),
                    deleted: payload["deleted"].as_bool() == Some(true),
                },
                (_, Some(t)) => Event::TagPush { tag: t.to_string() },
                _ => Event::Other { name: name.clone() },
            };
            (name.clone(), event)
        }
        "pull_request" | "pull_request_target" => {
            let p = &payload["pull_request"];
            let action = s(&payload["action"]).unwrap_or_default();
            let pull = PullRequest {
                number: p["number"].as_u64().or_else(|| payload["number"].as_u64()),
                title: s(&p["title"]).unwrap_or_default(),
                body: s(&p["body"]).unwrap_or_default(),
                url: s(&p["html_url"]),
                head_ref: s(&p["head"]["ref"])
                    .or_else(|| env("GITHUB_HEAD_REF"))
                    .unwrap_or_default(),
                head_sha: s(&p["head"]["sha"]),
                base_ref: s(&p["base"]["ref"]).or_else(|| env("GITHUB_BASE_REF")),
            };
            let label = if action.is_empty() {
                name.clone()
            } else {
                format!("{name}.{action}")
            };
            (
                label,
                Event::PullRequest {
                    action,
                    merged: p["merged"].as_bool() == Some(true),
                    pull,
                },
            )
        }
        "delete" => (
            name.clone(),
            Event::Delete {
                ref_type: s(&payload["ref_type"]).unwrap_or_default(),
                name: s(&payload["ref"]).unwrap_or_default(),
            },
        ),
        _ => (name.clone(), Event::Other { name: name.clone() }),
    };
    Some(Detected {
        provider: "github",
        repo_provider: "github",
        name: label,
        event,
        repo,
        default_branch,
    })
}

/// GitLab CI: CI_PIPELINE_SOURCE, the merge request's CI_MERGE_REQUEST_* variables. A merged results pipeline's
/// CI_COMMIT_SHA is the merge commit: the source branch's head is CI_MERGE_REQUEST_SOURCE_BRANCH_SHA then.
fn detect_gitlab(env: &dyn Fn(&str) -> Option<String>) -> Option<Detected> {
    env("GITLAB_CI")?;
    let source = env("CI_PIPELINE_SOURCE").unwrap_or_default();
    let event = match source.as_str() {
        "merge_request_event" => {
            let number = env("CI_MERGE_REQUEST_IID").and_then(|n| n.parse().ok());
            let project_url = env("CI_MERGE_REQUEST_PROJECT_URL").or_else(|| env("CI_PROJECT_URL"));
            let pull = PullRequest {
                number,
                title: env("CI_MERGE_REQUEST_TITLE").unwrap_or_default(),
                body: env("CI_MERGE_REQUEST_DESCRIPTION").unwrap_or_default(),
                url: project_url
                    .zip(number)
                    .map(|(u, n)| format!("{}/-/merge_requests/{n}", u.trim_end_matches('/'))),
                head_ref: env("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME").unwrap_or_default(),
                head_sha: env("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA")
                    .or_else(|| env("CI_COMMIT_SHA")),
                base_ref: env("CI_MERGE_REQUEST_TARGET_BRANCH_NAME"),
            };
            Event::PullRequest {
                action: "synchronize".into(),
                merged: false,
                pull,
            }
        }
        "push" => match (env("CI_COMMIT_TAG"), env("CI_COMMIT_BRANCH")) {
            (Some(tag), _) => Event::TagPush { tag },
            (None, Some(branch)) => Event::Push {
                branch,
                sha: env("CI_COMMIT_SHA"),
                deleted: false,
            },
            (None, None) => Event::Other {
                name: source.clone(),
            },
        },
        _ => Event::Other {
            name: if source.is_empty() {
                "unknown".into()
            } else {
                source.clone()
            },
        },
    };
    Some(Detected {
        provider: "gitlab",
        repo_provider: "gitlab",
        name: if source.is_empty() {
            "unknown".into()
        } else {
            source
        },
        event,
        repo: env("CI_PROJECT_PATH"),
        default_branch: env("CI_DEFAULT_BRANCH"),
    })
}

/// Azure Pipelines: BUILD_REASON, the branch of BUILD_SOURCEBRANCH (BUILD_SOURCEBRANCHNAME is only its last
/// segment), and a pull request's SYSTEM_PULLREQUEST_* variables (its BUILD_SOURCEVERSION is the merge commit). A
/// GitHub repository's pull request number is SYSTEM_PULLREQUEST_PULLREQUESTNUMBER (its id is Azure's own).
fn detect_azure(env: &dyn Fn(&str) -> Option<String>) -> Option<Detected> {
    env("TF_BUILD")?;
    let reason = env("BUILD_REASON").unwrap_or_else(|| "unknown".into());
    let github = env("BUILD_REPOSITORY_PROVIDER").as_deref() == Some("GitHub");
    let azure_repo = azure_repo(env);
    let repo = if github {
        env("BUILD_REPOSITORY_NAME")
    } else {
        azure_repo.as_ref().map(|r| r.full())
    };
    let branch = |v: String| v.strip_prefix("refs/heads/").map(String::from).unwrap_or(v);
    let event = match reason.as_str() {
        "PullRequest" => {
            let id = if github {
                env("SYSTEM_PULLREQUEST_PULLREQUESTNUMBER")
            } else {
                None
            }
            .or_else(|| env("SYSTEM_PULLREQUEST_PULLREQUESTID"));
            let number: Option<u64> = id.and_then(|n| n.parse().ok());
            let url = match (github, &repo, &azure_repo, number) {
                (true, Some(r), _, Some(n)) => Some(format!("https://github.com/{r}/pull/{n}")),
                (false, _, Some(a), Some(n)) => Some(format!("{}/pullrequest/{n}", a.web_url())),
                _ => None,
            };
            let pull = PullRequest {
                number,
                url,
                head_ref: env("SYSTEM_PULLREQUEST_SOURCEBRANCH")
                    .map(branch)
                    .unwrap_or_default(),
                head_sha: env("SYSTEM_PULLREQUEST_SOURCECOMMITID"),
                base_ref: env("SYSTEM_PULLREQUEST_TARGETBRANCH").map(branch),
                ..Default::default()
            };
            Event::PullRequest {
                action: "synchronize".into(),
                merged: false,
                pull,
            }
        }
        "IndividualCI" | "BatchedCI" => {
            let r = env("BUILD_SOURCEBRANCH").unwrap_or_default();
            match (r.strip_prefix("refs/heads/"), r.strip_prefix("refs/tags/")) {
                (Some(b), _) => Event::Push {
                    branch: b.to_string(),
                    sha: env("BUILD_SOURCEVERSION"),
                    deleted: false,
                },
                (_, Some(t)) => Event::TagPush { tag: t.to_string() },
                _ => Event::Other {
                    name: reason.clone(),
                },
            }
        }
        _ => Event::Other {
            name: reason.clone(),
        },
    };
    Some(Detected {
        provider: "azure-devops",
        repo_provider: if github { "github" } else { "azure-devops" },
        name: reason,
        event,
        repo,
        default_branch: None,
    })
}

/// An Azure Repos repository: its organization (or collection), project and name, from SYSTEM_COLLECTIONURI,
/// SYSTEM_TEAMPROJECT and BUILD_REPOSITORY_NAME.
#[derive(Debug, Clone, PartialEq)]
pub struct AzureRepo {
    /// `https://dev.azure.com/acme`, `https://acme.visualstudio.com` or a server's collection (no trailing `/`)
    pub collection_uri: String,
    pub organization: String,
    pub project: String,
    pub name: String,
}

impl AzureRepo {
    /// `organization/project/repository`
    pub fn full(&self) -> String {
        format!("{}/{}/{}", self.organization, self.project, self.name)
    }

    /// The repository's web page: `<collection>/<project>/_git/<name>` (spaces escaped).
    pub fn web_url(&self) -> String {
        format!(
            "{}/{}/_git/{}",
            self.collection_uri,
            self.project.replace(' ', "%20"),
            self.name.replace(' ', "%20")
        )
    }
}

/// The Azure Repos repository of an Azure Pipelines job, when its variables are there.
pub fn azure_repo(env: &dyn Fn(&str) -> Option<String>) -> Option<AzureRepo> {
    let collection_uri = env("SYSTEM_COLLECTIONURI")
        .or_else(|| env("SYSTEM_TEAMFOUNDATIONCOLLECTIONURI"))?
        .trim_end_matches('/')
        .to_string();
    let rest = collection_uri.split_once("://")?.1;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    // dev.azure.com/<org>, <org>.visualstudio.com, a server's https://host/tfs/<collection>
    let organization = match path.rsplit('/').find(|s| !s.is_empty()) {
        Some(seg) => seg.to_string(),
        None => host.split('.').next()?.to_string(),
    };
    Some(AzureRepo {
        organization,
        project: env("SYSTEM_TEAMPROJECT")?,
        name: env("BUILD_REPOSITORY_NAME")?,
        collection_uri,
    })
}

/// Bitbucket Pipelines: a pull request pipeline (BITBUCKET_PR_ID; its branch is the source), a tag's, or a branch's.
/// Bitbucket names no default branch: the caller finds it.
fn detect_bitbucket(env: &dyn Fn(&str) -> Option<String>) -> Option<Detected> {
    env("BITBUCKET_BUILD_NUMBER")?;
    let sha = env("BITBUCKET_COMMIT");
    let (name, event) = match (
        env("BITBUCKET_PR_ID"),
        env("BITBUCKET_TAG"),
        env("BITBUCKET_BRANCH"),
    ) {
        (Some(id), _, branch) => {
            let number: Option<u64> = id.parse().ok();
            let origin = env("BITBUCKET_GIT_HTTP_ORIGIN")
                .map(|o| o.trim_end_matches('/').replacen("http://", "https://", 1));
            let pull = PullRequest {
                number,
                url: origin
                    .zip(number)
                    .map(|(o, n)| format!("{o}/pull-requests/{n}")),
                head_ref: branch.unwrap_or_default(),
                head_sha: sha,
                base_ref: env("BITBUCKET_PR_DESTINATION_BRANCH"),
                ..Default::default()
            };
            (
                "pull-request",
                Event::PullRequest {
                    action: "synchronize".into(),
                    merged: false,
                    pull,
                },
            )
        }
        (None, Some(tag), _) => ("tag", Event::TagPush { tag }),
        (None, None, Some(branch)) => (
            "branch",
            Event::Push {
                branch,
                sha,
                deleted: false,
            },
        ),
        (None, None, None) => (
            "custom",
            Event::Other {
                name: "custom".into(),
            },
        ),
    };
    Some(Detected {
        provider: "bitbucket",
        repo_provider: "bitbucket",
        name: name.into(),
        event,
        repo: env("BITBUCKET_REPO_FULL_NAME"),
        default_branch: None,
    })
}

/// What `bitx ci run` does for an event.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Action {
    /// verify, then snap and export the branch's lane (keep-lane); `change_request`: then open or update the lane's
    /// change request from the pull request
    UpdateLane {
        branch: String,
        change_request: Option<PullRequest>,
    },
    /// only the change request's title and description, from the pull request (when one exists)
    EditChangeRequest { branch: String, pull: PullRequest },
    /// `ci merge`, then the merged pull request's change request marked done
    Merge,
    /// the change request closed, the lane archived
    CloseLane { branch: String, pull: PullRequest },
    /// the branch's lane deleted on the remote
    DeleteLane { branch: String },
    /// nothing to do, and why
    Nothing { reason: String },
}

/// The action for an event; `default_branch` is the repository's (the payload's, else the caller's guess).
pub fn plan(event: &Event, default_branch: &str) -> Action {
    let nothing = |reason: String| Action::Nothing { reason };
    match event {
        Event::Push { deleted: true, branch, .. } => nothing(format!("the push deleted branch {branch}: the delete event removes its lane")),
        Event::Push { branch, .. } if branch == default_branch => Action::Merge,
        Event::Push { branch, .. } => Action::UpdateLane { branch: branch.clone(), change_request: None },
        Event::TagPush { tag } => nothing(format!("a pushed tag ({tag}) has no lane")),
        Event::PullRequest { pull, .. } if pull.head_ref.is_empty() => nothing("the pull request event names no branch".into()),
        Event::PullRequest { action, merged, pull } => match action.as_str() {
            "opened" | "reopened" | "synchronize" | "ready_for_review" => Action::UpdateLane { branch: pull.head_ref.clone(), change_request: Some(pull.clone()) },
            "edited" => Action::EditChangeRequest { branch: pull.head_ref.clone(), pull: pull.clone() },
            "closed" if *merged => nothing(format!(
                "pull request{} was merged: the push to {} releases it and marks its change request (bitx ci run on the push event)",
                pull.number.map(|n| format!(" #{n}")).unwrap_or_default(),
                pull.base_ref.as_deref().unwrap_or(default_branch)
            )),
            "closed" => Action::CloseLane { branch: pull.head_ref.clone(), pull: pull.clone() },
            other => nothing(format!("pull request action \"{other}\" changes nothing in Bit")),
        },
        Event::Delete { ref_type, name } if ref_type == "branch" && name != default_branch => Action::DeleteLane { branch: name.clone() },
        Event::Delete { ref_type, name } => nothing(format!("deleting {ref_type} {name} touches no lane")),
        Event::Other { name } => nothing(format!("the \"{name}\" event has no Bit action")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn detect_with(name: &str, payload: Value) -> Detected {
        // (a file of its own per call: tests run in parallel, and the clock's resolution - microseconds on macOS -
        // gave two calls the same name, one removing the file while the other read it)
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = std::env::temp_dir().join(format!(
            "bitx-ci-event-{}-{n}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&file, payload.to_string()).unwrap();
        let env: HashMap<&str, String> = [
            ("GITHUB_EVENT_NAME", name.to_string()),
            ("GITHUB_EVENT_PATH", file.to_string_lossy().to_string()),
            ("GITHUB_REPOSITORY", "acme/shop".into()),
        ]
        .into();
        let d = detect(&|k| env.get(k).cloned()).unwrap();
        let _ = std::fs::remove_file(file);
        d
    }

    fn pr(action: &str, merged: bool) -> Value {
        serde_json::json!({ "action": action, "repository": { "default_branch": "main" }, "pull_request": { "number": 7, "title": "Cart fix", "body": "why", "html_url": "https://github.com/acme/shop/pull/7", "merged": merged, "head": { "ref": "fix/cart", "sha": "abc" }, "base": { "ref": "main" } } })
    }

    #[test]
    fn no_ci_environment_is_no_event() {
        assert_eq!(detect(&|_| None), None);
    }

    #[test]
    fn push_to_a_branch_updates_its_lane_and_to_the_default_branch_merges() {
        let d = detect_with(
            "push",
            serde_json::json!({ "ref": "refs/heads/feature/x", "after": "123", "repository": { "default_branch": "trunk" } }),
        );
        assert_eq!(d.default_branch.as_deref(), Some("trunk"));
        assert_eq!(
            plan(&d.event, "trunk"),
            Action::UpdateLane {
                branch: "feature/x".into(),
                change_request: None
            }
        );
        let d = detect_with("push", serde_json::json!({ "ref": "refs/heads/trunk" }));
        assert_eq!(plan(&d.event, "trunk"), Action::Merge);
        let d = detect_with("push", serde_json::json!({ "ref": "refs/tags/v1" }));
        assert!(matches!(plan(&d.event, "main"), Action::Nothing { .. }));
        let d = detect_with(
            "push",
            serde_json::json!({ "ref": "refs/heads/gone", "deleted": true }),
        );
        assert!(matches!(plan(&d.event, "main"), Action::Nothing { .. }));
    }

    #[test]
    fn pull_request_actions() {
        for a in ["opened", "reopened", "synchronize"] {
            let d = detect_with("pull_request", pr(a, false));
            assert_eq!(d.name, format!("pull_request.{a}"));
            let Action::UpdateLane {
                branch,
                change_request: Some(p),
            } = plan(&d.event, "main")
            else {
                panic!("{a}")
            };
            assert_eq!(
                (
                    branch.as_str(),
                    p.number,
                    p.title.as_str(),
                    p.url.as_deref()
                ),
                (
                    "fix/cart",
                    Some(7),
                    "Cart fix",
                    Some("https://github.com/acme/shop/pull/7")
                )
            );
        }
        assert!(matches!(
            plan(
                &detect_with("pull_request", pr("closed", true)).event,
                "main"
            ),
            Action::Nothing { .. }
        ));
        assert!(matches!(
            plan(
                &detect_with("pull_request", pr("closed", false)).event,
                "main"
            ),
            Action::CloseLane { .. }
        ));
        assert!(matches!(
            plan(
                &detect_with("pull_request", pr("edited", false)).event,
                "main"
            ),
            Action::EditChangeRequest { .. }
        ));
        assert!(matches!(
            plan(
                &detect_with("pull_request", pr("labeled", false)).event,
                "main"
            ),
            Action::Nothing { .. }
        ));
    }

    #[test]
    fn delete_events() {
        assert_eq!(
            plan(
                &detect_with(
                    "delete",
                    serde_json::json!({ "ref": "fix/cart", "ref_type": "branch" })
                )
                .event,
                "main"
            ),
            Action::DeleteLane {
                branch: "fix/cart".into()
            }
        );
        assert!(matches!(
            plan(
                &detect_with(
                    "delete",
                    serde_json::json!({ "ref": "v1", "ref_type": "tag" })
                )
                .event,
                "main"
            ),
            Action::Nothing { .. }
        ));
        assert!(matches!(
            plan(&detect_with("workflow_dispatch", Value::Null).event, "main"),
            Action::Nothing { .. }
        ));
    }

    fn detect_env(vars: &[(&str, &str)]) -> Detected {
        let env: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        detect(&|k| env.get(k).cloned()).unwrap()
    }

    const GITLAB: &[(&str, &str)] = &[
        ("GITLAB_CI", "true"),
        ("CI_PROJECT_PATH", "acme/web/shop"),
        ("CI_DEFAULT_BRANCH", "trunk"),
        ("CI_COMMIT_SHA", "abc"),
    ];

    #[test]
    fn gitlab_pushes_and_merge_requests() {
        let d = detect_env(
            &[
                GITLAB,
                &[
                    ("CI_PIPELINE_SOURCE", "push"),
                    ("CI_COMMIT_BRANCH", "fix/cart"),
                ],
            ]
            .concat(),
        );
        assert_eq!(
            (
                d.provider,
                d.repo.as_deref(),
                d.default_branch.as_deref(),
                d.name.as_str()
            ),
            ("gitlab", Some("acme/web/shop"), Some("trunk"), "push")
        );
        assert_eq!(
            d.event,
            Event::Push {
                branch: "fix/cart".into(),
                sha: Some("abc".into()),
                deleted: false
            }
        );
        assert_eq!(
            plan(&d.event, "trunk"),
            Action::UpdateLane {
                branch: "fix/cart".into(),
                change_request: None
            }
        );
        let d = detect_env(
            &[
                GITLAB,
                &[
                    ("CI_PIPELINE_SOURCE", "push"),
                    ("CI_COMMIT_BRANCH", "trunk"),
                ],
            ]
            .concat(),
        );
        assert_eq!(plan(&d.event, "trunk"), Action::Merge);
        let d = detect_env(
            &[
                GITLAB,
                &[("CI_PIPELINE_SOURCE", "push"), ("CI_COMMIT_TAG", "v1")],
            ]
            .concat(),
        );
        assert_eq!(d.event, Event::TagPush { tag: "v1".into() });
        let mr = [
            ("CI_PIPELINE_SOURCE", "merge_request_event"),
            ("CI_MERGE_REQUEST_IID", "7"),
            ("CI_MERGE_REQUEST_TITLE", "Cart fix"),
            ("CI_MERGE_REQUEST_DESCRIPTION", "why"),
            ("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME", "fix/cart"),
            ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "trunk"),
            (
                "CI_MERGE_REQUEST_PROJECT_URL",
                "https://gitlab.acme.com/acme/web/shop",
            ),
        ];
        let d = detect_env(&[GITLAB, &mr].concat());
        let Action::UpdateLane {
            branch,
            change_request: Some(p),
        } = plan(&d.event, "trunk")
        else {
            panic!("{d:?}")
        };
        assert_eq!(branch, "fix/cart");
        assert_eq!(
            p,
            PullRequest {
                number: Some(7),
                title: "Cart fix".into(),
                body: "why".into(),
                url: Some("https://gitlab.acme.com/acme/web/shop/-/merge_requests/7".into()),
                head_ref: "fix/cart".into(),
                head_sha: Some("abc".into()),
                base_ref: Some("trunk".into())
            }
        );
        // a merged results pipeline: the source branch's head, not the merge commit
        let d = detect_env(
            &[
                GITLAB,
                &mr,
                &[("CI_MERGE_REQUEST_SOURCE_BRANCH_SHA", "def")],
            ]
            .concat(),
        );
        assert!(
            matches!(&d.event, Event::PullRequest { pull, .. } if pull.head_sha.as_deref() == Some("def"))
        );
        let d = detect_env(
            &[
                GITLAB,
                &[
                    ("CI_PIPELINE_SOURCE", "schedule"),
                    ("CI_COMMIT_BRANCH", "trunk"),
                ],
            ]
            .concat(),
        );
        assert!(matches!(plan(&d.event, "trunk"), Action::Nothing { .. }));
        assert_eq!(
            undelivered("gitlab"),
            ["a merge request closed without merging", "a deleted branch"]
        );
        assert!(undelivered("github").is_empty());
    }

    const AZURE: &[(&str, &str)] = &[
        ("TF_BUILD", "True"),
        ("SYSTEM_COLLECTIONURI", "https://dev.azure.com/acme/"),
        ("SYSTEM_TEAMPROJECT", "Shop"),
        ("BUILD_REPOSITORY_NAME", "web"),
        ("BUILD_REPOSITORY_PROVIDER", "TfsGit"),
        ("BUILD_SOURCEVERSION", "merge1"),
    ];

    #[test]
    fn azure_ci_builds_and_pull_requests() {
        let d = detect_env(
            &[
                AZURE,
                &[
                    ("BUILD_REASON", "IndividualCI"),
                    ("BUILD_SOURCEBRANCH", "refs/heads/fix/cart"),
                    ("BUILD_SOURCEBRANCHNAME", "cart"),
                ],
            ]
            .concat(),
        );
        assert_eq!(
            (
                d.provider,
                d.repo_provider,
                d.repo.as_deref(),
                d.default_branch.as_deref()
            ),
            ("azure-devops", "azure-devops", Some("acme/Shop/web"), None)
        );
        assert_eq!(
            d.event,
            Event::Push {
                branch: "fix/cart".into(),
                sha: Some("merge1".into()),
                deleted: false
            }
        );
        let d = detect_env(
            &[
                AZURE,
                &[
                    ("BUILD_REASON", "BatchedCI"),
                    ("BUILD_SOURCEBRANCH", "refs/tags/v1"),
                ],
            ]
            .concat(),
        );
        assert_eq!(d.event, Event::TagPush { tag: "v1".into() });
        let pr = [
            ("BUILD_REASON", "PullRequest"),
            ("BUILD_SOURCEBRANCH", "refs/pull/17/merge"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTID", "17"),
            ("SYSTEM_PULLREQUEST_SOURCEBRANCH", "refs/heads/fix/cart"),
            ("SYSTEM_PULLREQUEST_TARGETBRANCH", "refs/heads/main"),
            ("SYSTEM_PULLREQUEST_SOURCECOMMITID", "head1"),
        ];
        let d = detect_env(&[AZURE, &pr].concat());
        let Event::PullRequest { pull, action, .. } = &d.event else {
            panic!("{d:?}")
        };
        assert_eq!(action, "synchronize");
        assert_eq!(
            (
                pull.number,
                pull.head_ref.as_str(),
                pull.base_ref.as_deref(),
                pull.head_sha.as_deref()
            ),
            (Some(17), "fix/cart", Some("main"), Some("head1"))
        );
        assert_eq!(
            pull.url.as_deref(),
            Some("https://dev.azure.com/acme/Shop/_git/web/pullrequest/17")
        );
        // a GitHub repository built on Azure Pipelines: GitHub's number and repository
        let gh = [
            ("TF_BUILD", "True"),
            ("BUILD_REPOSITORY_PROVIDER", "GitHub"),
            ("BUILD_REPOSITORY_NAME", "acme/shop"),
            ("BUILD_REASON", "PullRequest"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTID", "123456"),
            ("SYSTEM_PULLREQUEST_PULLREQUESTNUMBER", "7"),
            ("SYSTEM_PULLREQUEST_SOURCEBRANCH", "fix/cart"),
            ("SYSTEM_PULLREQUEST_TARGETBRANCH", "main"),
        ];
        let d = detect_env(&gh);
        assert_eq!(
            (d.repo_provider, d.repo.as_deref()),
            ("github", Some("acme/shop"))
        );
        assert!(
            matches!(&d.event, Event::PullRequest { pull, .. } if pull.number == Some(7) && pull.head_ref == "fix/cart" && pull.url.as_deref() == Some("https://github.com/acme/shop/pull/7"))
        );
        let d = detect_env(&[AZURE, &[("BUILD_REASON", "Manual")]].concat());
        assert_eq!(
            d.event,
            Event::Other {
                name: "Manual".into()
            }
        );
        // the organization of each collection URI form
        let org = |uri: &str| {
            azure_repo(&|k| {
                [
                    ("SYSTEM_COLLECTIONURI", uri),
                    ("SYSTEM_TEAMPROJECT", "P"),
                    ("BUILD_REPOSITORY_NAME", "r"),
                ]
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
            })
            .unwrap()
            .organization
        };
        assert_eq!(org("https://acme.visualstudio.com/"), "acme");
        assert_eq!(
            org("https://tfs.acme.com/tfs/DefaultCollection/"),
            "DefaultCollection"
        );
    }

    #[test]
    fn bitbucket_branches_tags_and_pull_requests() {
        let base = [
            ("BITBUCKET_BUILD_NUMBER", "42"),
            ("BITBUCKET_REPO_FULL_NAME", "acme/shop"),
            ("BITBUCKET_COMMIT", "abc"),
            (
                "BITBUCKET_GIT_HTTP_ORIGIN",
                "http://bitbucket.org/acme/shop",
            ),
        ];
        let d = detect_env(&[&base[..], &[("BITBUCKET_BRANCH", "fix/cart")]].concat());
        assert_eq!(
            (
                d.provider,
                d.name.as_str(),
                d.repo.as_deref(),
                d.default_branch.as_deref()
            ),
            ("bitbucket", "branch", Some("acme/shop"), None)
        );
        assert_eq!(
            d.event,
            Event::Push {
                branch: "fix/cart".into(),
                sha: Some("abc".into()),
                deleted: false
            }
        );
        let d = detect_env(&[&base[..], &[("BITBUCKET_TAG", "v1")]].concat());
        assert_eq!(d.event, Event::TagPush { tag: "v1".into() });
        let d = detect_env(
            &[
                &base[..],
                &[
                    ("BITBUCKET_BRANCH", "fix/cart"),
                    ("BITBUCKET_PR_ID", "7"),
                    ("BITBUCKET_PR_DESTINATION_BRANCH", "main"),
                ],
            ]
            .concat(),
        );
        assert_eq!(d.name, "pull-request");
        let Action::UpdateLane {
            change_request: Some(p),
            ..
        } = plan(&d.event, "main")
        else {
            panic!("{d:?}")
        };
        assert_eq!(
            (
                p.number,
                p.head_ref.as_str(),
                p.base_ref.as_deref(),
                p.head_sha.as_deref()
            ),
            (Some(7), "fix/cart", Some("main"), Some("abc"))
        );
        assert_eq!(
            p.url.as_deref(),
            Some("https://bitbucket.org/acme/shop/pull-requests/7")
        );
    }
}
