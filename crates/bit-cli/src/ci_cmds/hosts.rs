//! The git hosts a CI job reports to and asks about, other than GitHub (report.rs's): GitLab, Azure DevOps (Azure
//! Repos) and Bitbucket Cloud, each behind [`PrHost`] like GitHub. What each gives `bitx ci run`:
//!
//! | host       | the one comment (found by marker) | the status (`PRODUCT`)         | token                                  |
//! |------------|-----------------------------------|--------------------------------|----------------------------------------|
//! | GitLab     | the merge request's note          | a commit status on the head    | BITX_GITLAB_TOKEN / GITLAB_TOKEN (api) |
//! | Azure      | a pull request thread (closed)    | a pull request status          | SYSTEM_ACCESSTOKEN                     |
//! | Bitbucket  | the pull request's comment        | a commit build status          | BITX_BITBUCKET_TOKEN                   |
//!
//! plus the pull request a merge commit came from (a push to the default branch), a pull request's title and
//! description where the pipeline's variables don't carry them, and the default branch where they don't name it.
//!
//! Each API's base URL is the CI job's own (a self-managed GitLab's CI_API_V4_URL, an Azure DevOps Server's
//! SYSTEM_COLLECTIONURI), overridable with BITX_GITLAB_API_URL, BITX_AZURE_API_URL, BITX_BITBUCKET_API_URL (tests,
//! proxies). Bitbucket is Cloud's API only: Bitbucket Pipelines doesn't run on Data Center. GitLab's CI_JOB_TOKEN
//! can read (a commit's merge requests) but can't write notes or statuses: posting needs a project access token.

use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

/// The comment's hidden marker where HTML comments aren't kept (Azure DevOps, Bitbucket): a markdown link
/// reference definition, which renders as nothing.
pub(super) const MD_MARKER: &str = "[//]: # (bitx-ci)";
/// The status's name / context (what branch protection and policies require), as GitHub's check run's.
const STATUS_NAME: &str = super::PRODUCT;
/// Bitbucket's build status key and Azure's status genre.
const STATUS_KEY: &str = "bitx-ci";

/// A status to post: the run's state as GitHub's check conclusion (None: still running).
pub(super) struct StatusPost<'a> {
    pub sha: &'a str,
    pub number: Option<u64>,
    pub conclusion: Option<&'a str>,
    pub title: &'a str,
    pub summary: &'a str,
    pub url: Option<&'a str>,
    /// the lines to annotate (GitHub's check run's `output.annotations`, sent once each); other hosts have none
    pub annotations: &'a [Value],
}

/// A git host's pull request API, as `ci run` uses it.
pub(super) trait PrHost {
    /// what the host calls a pull request and how it numbers one: `pull request #7`, `merge request !7`
    fn pull_label(&self, number: u64) -> String;
    /// `pull request`, `merge request`
    fn pull_noun(&self) -> &'static str {
        "pull request"
    }
    /// the status, as the run's output names it: `check run "bitx"`, `commit status "bitx"`
    fn status_label(&self) -> String;
    /// the comment as this host renders it (its marker, the HTML it keeps)
    fn adapt(&self, md: &str) -> String {
        md.to_string()
    }
    /// the marked comment edited, else created: its id, and which
    fn upsert_comment(
        &self,
        number: u64,
        body: &str,
        known: Option<&str>,
    ) -> Result<(String, &'static str)>;
    /// the status created or updated: its id, which, and the state as the host words it
    fn upsert_status(
        &self,
        s: &StatusPost,
        known: Option<&str>,
    ) -> Result<(String, &'static str, String)>;
    /// why nothing can be posted, when the host can be read but not written
    fn cannot_post(&self) -> Option<String> {
        None
    }
    /// the open pull request from branch `head` into `base`: its number (the release PR `ci run` maintains)
    fn find_pull(&self, head: &str, base: &str) -> Result<Option<u64>>;
    /// a pull request from `head` into `base` opened: its number and web page
    fn create_pull(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(u64, Option<String>)>;
    /// a pull request's title and description replaced: its web page
    fn edit_pull(&self, number: u64, title: &str, body: &str) -> Result<Option<String>>;
    /// a pull request closed without merging (Azure: abandoned, Bitbucket: declined)
    fn close_pull(&self, number: u64) -> Result<()>;
}

/// The host of this CI job when it's GitLab, an Azure Repos repository's Azure Pipelines, or Bitbucket; None for
/// GitHub (and an Azure Pipelines build of a GitHub repository) or no CI. Err: the host, and why it can't be used.
pub(super) fn from_env() -> Option<std::result::Result<Box<dyn Host>, String>> {
    let v = var;
    if v("GITHUB_REPOSITORY").is_some() {
        return None;
    }
    if v("GITLAB_CI").is_some() {
        return Some(GitLab::from_env().map(|h| Box::new(h) as Box<dyn Host>));
    }
    if v("TF_BUILD").is_some() {
        return match v("BUILD_REPOSITORY_PROVIDER").as_deref() {
            Some("GitHub") => None,
            Some("TfsGit") | None => Some(Azure::from_env().map(|h| Box::new(h) as Box<dyn Host>)),
            Some(other) => Some(Err(format!("Azure Pipelines reports to Azure Repos and GitHub repositories, not BUILD_REPOSITORY_PROVIDER {other}"))),
        };
    }
    if v("BITBUCKET_BUILD_NUMBER").is_some() {
        return Some(Bitbucket::from_env().map(|h| Box::new(h) as Box<dyn Host>));
    }
    None
}

/// A host `ci run` also reads: a merge's pull request, a pull request's details, the default branch.
pub(super) trait Host: PrHost {
    /// `GitLab`, `Azure DevOps`, `Bitbucket`
    fn name(&self) -> &'static str;
    /// the pull request that merged `sha` (else the first containing it), GitHub-shaped: `number`, `head.ref`,
    /// `base.ref`, `merged_at` (null when it isn't merged)
    fn merged_pull(&self, sha: &str) -> Option<Value>;
    /// a pull request's title, description and web page
    fn pull_details(&self, number: u64) -> Option<(String, String, Option<String>)>;
    /// the repository's default branch
    fn default_branch(&self) -> Option<String>;
}

fn var(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `a/b c` → `a%2Fb%20c`: a path segment.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// At most `max` characters (a status description's limit).
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    }
}

/// A JSON REST API with fixed auth headers; non-2xx answers are errors with the API's message and a permissions hint.
struct Http {
    agent: bit_core::platform::HttpAgent,
    name: &'static str,
    headers: Vec<(&'static str, String)>,
    /// said after a 401/403/404: what the token needs
    hint: &'static str,
}

impl Http {
    fn new(name: &'static str, headers: Vec<(&'static str, String)>, hint: &'static str) -> Self {
        let agent = bit_core::platform::http_agent("ci-host", |c| {
            c.timeout_global(Some(Duration::from_secs(30)))
                .http_status_as_error(false)
        });
        Http {
            agent,
            name,
            headers,
            hint,
        }
    }

    /// The answer's status and JSON (Null when it has none).
    fn call(&self, method: &str, url: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let mut headers = self.headers.clone();
        headers.push(("User-Agent", "bitx-ci".into()));
        headers.push(("Accept", "application/json".into()));
        let resp = match method {
            "GET" => headers
                .iter()
                .fold(self.agent.get(url), |r, (k, v)| r.header(*k, v.as_str()))
                .call(),
            m => {
                let req = match m {
                    "PUT" => self.agent.put(url),
                    "PATCH" => self.agent.patch(url),
                    _ => self.agent.post(url),
                };
                headers
                    .iter()
                    .fold(req, |r, (k, v)| r.header(*k, v.as_str()))
                    .header("Content-Type", "application/json")
                    .send(body.map(Value::to_string).unwrap_or_default())
            }
        };
        let mut resp = resp.map_err(|e| anyhow!("{} {method} {}: {e}", self.name, path_of(url)))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        Ok((
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        ))
    }

    fn send(&self, method: &str, url: &str, body: Option<&Value>) -> Result<Value> {
        let (status, v) = self.call(method, url, body)?;
        self.check(method, url, status, v)
    }

    /// A 2xx answer's JSON, else the error.
    fn check(&self, method: &str, url: &str, status: u16, v: Value) -> Result<Value> {
        if !(200..300).contains(&status) {
            let msg = [&v["message"], &v["error"]["message"], &v["error"], &v]
                .iter()
                .find_map(|m| m.as_str().map(String::from))
                .unwrap_or_else(|| v.to_string());
            let hint = if matches!(status, 401 | 403 | 404) {
                self.hint
            } else {
                ""
            };
            return Err(anyhow!(
                "{} {method} {} returned HTTP {status}: {msg}{hint}",
                self.name,
                path_of(url)
            ));
        }
        Ok(v)
    }

    fn get(&self, url: &str) -> Option<Value> {
        self.send("GET", url, None).ok()
    }
}

/// A URL's path and query (what error messages show: never the host's credentials).
fn path_of(url: &str) -> &str {
    url.split_once("://")
        .and_then(|(_, r)| r.find('/').map(|i| &r[i..]))
        .unwrap_or(url)
}

/// The marker's line replaced with the markdown one, for hosts that don't keep HTML comments.
fn with_md_marker(md: &str) -> String {
    md.replacen(super::report::MARKER, MD_MARKER, 1)
}

fn has_marker(body: &str) -> bool {
    body.contains(super::report::MARKER) || body.contains(MD_MARKER)
}

// ------------------------------------------------------------------------------------------------------------------
// GitLab

/// GitLab's REST API v4 for the CI job's project: CI_API_V4_URL (BITX_GITLAB_API_URL), CI_PROJECT_ID (else the
/// path). Writes need BITX_GITLAB_TOKEN or GITLAB_TOKEN (a project or personal access token with the `api` scope);
/// CI_JOB_TOKEN reads a commit's merge requests only.
pub(super) struct GitLab {
    http: Http,
    api: String,
    project: String,
    can_post: bool,
}

impl GitLab {
    fn from_env() -> std::result::Result<Self, String> {
        let api = var("BITX_GITLAB_API_URL")
            .or_else(|| var("CI_API_V4_URL"))
            .or_else(|| var("CI_SERVER_URL").map(|u| format!("{}/api/v4", u.trim_end_matches('/'))))
            .ok_or("not a GitLab CI job (no CI_API_V4_URL)")?;
        let project = var("CI_PROJECT_ID")
            .or_else(|| var("CI_PROJECT_PATH").map(|p| encode(&p)))
            .ok_or("not a GitLab CI job (no CI_PROJECT_ID)")?;
        let (header, can_post) = match (var("BITX_GITLAB_TOKEN").or_else(|| var("GITLAB_TOKEN")), var("CI_JOB_TOKEN")) {
            (Some(t), _) => (("PRIVATE-TOKEN", t), true),
            (None, Some(t)) => (("JOB-TOKEN", t), false),
            (None, None) => return Err("no BITX_GITLAB_TOKEN (a project access token with the api scope, as a masked CI/CD variable)".into()),
        };
        let http = Http::new(
            "GitLab API",
            vec![header],
            " (the token needs the api scope and the Reporter role or above on the project)",
        );
        Ok(GitLab {
            http,
            api: api.trim_end_matches('/').to_string(),
            project,
            can_post,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/projects/{}{path}", self.api, self.project)
    }

    fn find_note(&self, iid: u64) -> Result<Option<String>> {
        for page in 1..=20 {
            let v = self.http.send(
                "GET",
                &self.url(&format!(
                    "/merge_requests/{iid}/notes?per_page=100&page={page}"
                )),
                None,
            )?;
            let list = v.as_array().cloned().unwrap_or_default();
            if let Some(n) = list.iter().find(|n| {
                n["system"].as_bool() != Some(true) && n["body"].as_str().is_some_and(has_marker)
            }) {
                return Ok(n["id"].as_u64().map(|i| i.to_string()));
            }
            if list.len() < 100 {
                break;
            }
        }
        Ok(None)
    }
}

impl PrHost for GitLab {
    fn pull_label(&self, number: u64) -> String {
        format!("merge request !{number}")
    }

    fn pull_noun(&self) -> &'static str {
        "merge request"
    }

    fn status_label(&self) -> String {
        format!("commit status \"{STATUS_NAME}\"")
    }

    fn cannot_post(&self) -> Option<String> {
        (!self.can_post).then(|| "no BITX_GITLAB_TOKEN: CI_JOB_TOKEN can't write merge request notes or commit statuses (add a project access token with the api scope as the masked CI/CD variable BITX_GITLAB_TOKEN)".into())
    }

    fn upsert_comment(
        &self,
        iid: u64,
        body: &str,
        known: Option<&str>,
    ) -> Result<(String, &'static str)> {
        let existing = match known {
            Some(id) => Some(id.to_string()),
            None => self.find_note(iid)?,
        };
        let payload = json!({ "body": body });
        match existing {
            Some(id) => {
                self.http.send(
                    "PUT",
                    &self.url(&format!("/merge_requests/{iid}/notes/{id}")),
                    Some(&payload),
                )?;
                Ok((id, "updated"))
            }
            None => {
                let v = self.http.send(
                    "POST",
                    &self.url(&format!("/merge_requests/{iid}/notes")),
                    Some(&payload),
                )?;
                Ok((
                    v["id"]
                        .as_u64()
                        .ok_or_else(|| anyhow!("GitLab created a note without an id"))?
                        .to_string(),
                    "created",
                ))
            }
        }
    }

    /// A commit status named `PRODUCT` on the head commit, in this pipeline (CI_PIPELINE_ID) so it doesn't start an
    /// external one. GitLab refuses a status that's already in that state ("Cannot transition"): left unchanged.
    fn upsert_status(
        &self,
        s: &StatusPost,
        known: Option<&str>,
    ) -> Result<(String, &'static str, String)> {
        let state = match s.conclusion {
            None => "running",
            Some("success" | "neutral") => "success",
            Some("cancelled") => "canceled",
            Some(_) => "failed",
        };
        let mut body =
            json!({ "state": state, "name": STATUS_NAME, "description": clip(s.title, 255) });
        if let Some(u) = s.url.map(String::from).or_else(|| var("CI_PIPELINE_URL")) {
            body["target_url"] = u.into();
        }
        if let Some(p) = var("CI_PIPELINE_ID").and_then(|p| p.parse::<u64>().ok()) {
            body["pipeline_id"] = p.into();
        }
        let (status, v) = self.http.call(
            "POST",
            &self.url(&format!("/statuses/{}", s.sha)),
            Some(&body),
        )?;
        let verb = if known.is_some() {
            "updated"
        } else {
            "created"
        };
        if status == 400 && v.to_string().contains("Cannot transition") {
            return Ok((
                known.unwrap_or_default().to_string(),
                "unchanged",
                state.into(),
            ));
        }
        let v = self.http.check(
            "POST",
            &self.url(&format!("/statuses/{}", s.sha)),
            status,
            v,
        )?;
        Ok((
            v["id"].as_u64().map(|i| i.to_string()).unwrap_or_default(),
            verb,
            state.into(),
        ))
    }

    fn find_pull(&self, head: &str, base: &str) -> Result<Option<u64>> {
        let v = self.http.send(
            "GET",
            &self.url(&format!(
                "/merge_requests?state=opened&source_branch={}&target_branch={}",
                encode(head),
                encode(base)
            )),
            None,
        )?;
        Ok(v.as_array()
            .and_then(|l| l.first())
            .and_then(|m| m["iid"].as_u64()))
    }

    fn create_pull(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(u64, Option<String>)> {
        let payload = json!({ "source_branch": head, "target_branch": base, "title": title, "description": body, "remove_source_branch": true });
        let v = self
            .http
            .send("POST", &self.url("/merge_requests"), Some(&payload))?;
        Ok((
            v["iid"]
                .as_u64()
                .ok_or_else(|| anyhow!("GitLab created a merge request without an iid"))?,
            v["web_url"].as_str().map(String::from),
        ))
    }

    fn edit_pull(&self, iid: u64, title: &str, body: &str) -> Result<Option<String>> {
        let v = self.http.send(
            "PUT",
            &self.url(&format!("/merge_requests/{iid}")),
            Some(&json!({ "title": title, "description": body })),
        )?;
        Ok(v["web_url"].as_str().map(String::from))
    }

    fn close_pull(&self, iid: u64) -> Result<()> {
        self.http.send(
            "PUT",
            &self.url(&format!("/merge_requests/{iid}")),
            Some(&json!({ "state_event": "close" })),
        )?;
        Ok(())
    }
}

impl Host for GitLab {
    fn name(&self) -> &'static str {
        "GitLab"
    }

    fn merged_pull(&self, sha: &str) -> Option<Value> {
        let list = self
            .http
            .get(&self.url(&format!("/repository/commits/{sha}/merge_requests")))?;
        let list = list.as_array()?;
        let mr = list
            .iter()
            .find(|m| m["state"] == "merged")
            .or_else(|| list.first())?;
        Some(
            json!({ "number": mr["iid"], "head": { "ref": mr["source_branch"] }, "base": { "ref": mr["target_branch"] }, "merged_at": mr["merged_at"], "html_url": mr["web_url"], "title": mr["title"], "merge_commit_sha": mr["merge_commit_sha"] }),
        )
    }

    fn pull_details(&self, iid: u64) -> Option<(String, String, Option<String>)> {
        let mr = self
            .http
            .get(&self.url(&format!("/merge_requests/{iid}")))?;
        Some((
            mr["title"].as_str()?.to_string(),
            mr["description"].as_str().unwrap_or_default().to_string(),
            mr["web_url"].as_str().map(String::from),
        ))
    }

    fn default_branch(&self) -> Option<String> {
        self.http.get(&self.url(""))?["default_branch"]
            .as_str()
            .map(String::from)
    }
}

// ------------------------------------------------------------------------------------------------------------------
// Azure DevOps

/// Azure DevOps' REST API (api-version 7.0: Azure DevOps Services, and Azure DevOps Server 2022 and later) for the
/// job's Azure Repos repository: SYSTEM_COLLECTIONURI (BITX_AZURE_API_URL), SYSTEM_TEAMPROJECT, BUILD_REPOSITORY_ID,
/// with the job's SYSTEM_ACCESSTOKEN.
pub(super) struct Azure {
    http: Http,
    base: String,
}

const AZURE_API_VERSION: &str = "7.0";

impl Azure {
    fn from_env() -> std::result::Result<Self, String> {
        let collection = var("BITX_AZURE_API_URL")
            .or_else(|| var("SYSTEM_COLLECTIONURI"))
            .ok_or("not an Azure Pipelines job (no SYSTEM_COLLECTIONURI)")?;
        let project = var("SYSTEM_TEAMPROJECTID")
            .or_else(|| var("SYSTEM_TEAMPROJECT"))
            .ok_or("not an Azure Pipelines job (no SYSTEM_TEAMPROJECT)")?;
        let repo = var("BUILD_REPOSITORY_ID")
            .or_else(|| var("BUILD_REPOSITORY_NAME"))
            .ok_or("not an Azure Pipelines job (no BUILD_REPOSITORY_ID)")?;
        let token = var("SYSTEM_ACCESSTOKEN").ok_or("no SYSTEM_ACCESSTOKEN (map it into the step: `env: SYSTEM_ACCESSTOKEN: $(System.AccessToken)`)")?;
        let http = Http::new("Azure DevOps API", vec![("Authorization", format!("Bearer {token}"))], " (the project's Build Service needs \"Contribute to pull requests\" on the repository)");
        Ok(Azure {
            http,
            base: format!(
                "{}/{}/_apis/git/repositories/{}",
                collection.trim_end_matches('/'),
                encode(&project),
                encode(&repo)
            ),
        })
    }

    fn url(&self, path: &str) -> String {
        let sep = if path.contains('?') { '&' } else { '?' };
        format!("{}{path}{sep}api-version={AZURE_API_VERSION}", self.base)
    }

    /// The thread whose first comment has the marker: `thread/comment`.
    fn find_thread(&self, id: u64) -> Result<Option<String>> {
        let v = self.http.send(
            "GET",
            &self.url(&format!("/pullRequests/{id}/threads")),
            None,
        )?;
        let found = v["value"].as_array().into_iter().flatten().find_map(|t| {
            let c = t["comments"].as_array()?.first()?;
            c["content"].as_str().filter(|b| has_marker(b))?;
            Some(format!("{}/{}", t["id"].as_u64()?, c["id"].as_u64()?))
        });
        Ok(found)
    }
}

/// A source or target ref's branch: `refs/heads/fix/cart` → `fix/cart`.
fn ref_branch(v: &Value) -> Value {
    v.as_str()
        .map(|r| r.strip_prefix("refs/heads/").unwrap_or(r).into())
        .unwrap_or(Value::Null)
}

impl PrHost for Azure {
    fn pull_label(&self, number: u64) -> String {
        format!("pull request !{number}")
    }

    fn status_label(&self) -> String {
        format!("pull request status \"{STATUS_NAME}\"")
    }

    fn adapt(&self, md: &str) -> String {
        with_md_marker(md)
    }

    /// The comment is a thread of its own, closed: an open one would hold a pull request whose policy requires
    /// comments resolved.
    fn upsert_comment(
        &self,
        id: u64,
        body: &str,
        known: Option<&str>,
    ) -> Result<(String, &'static str)> {
        let existing = match known {
            Some(k) => Some(k.to_string()),
            None => self.find_thread(id)?,
        };
        match existing.as_deref().and_then(|k| k.split_once('/')) {
            Some((thread, comment)) => {
                self.http.send(
                    "PATCH",
                    &self.url(&format!(
                        "/pullRequests/{id}/threads/{thread}/comments/{comment}"
                    )),
                    Some(&json!({ "content": body })),
                )?;
                Ok((format!("{thread}/{comment}"), "updated"))
            }
            None => {
                let payload = json!({ "comments": [{ "parentCommentId": 0, "content": body, "commentType": 1 }], "status": "closed" });
                let v = self.http.send(
                    "POST",
                    &self.url(&format!("/pullRequests/{id}/threads")),
                    Some(&payload),
                )?;
                let thread = v["id"]
                    .as_u64()
                    .ok_or_else(|| anyhow!("Azure DevOps created a thread without an id"))?;
                let comment = v["comments"][0]["id"].as_u64().unwrap_or(1);
                Ok((format!("{thread}/{comment}"), "created"))
            }
        }
    }

    /// A pull request status of context `bitx-ci/Bit` (each post is the context's latest: what a status policy reads).
    fn upsert_status(
        &self,
        s: &StatusPost,
        known: Option<&str>,
    ) -> Result<(String, &'static str, String)> {
        let number = s
            .number
            .ok_or_else(|| anyhow!("no pull request to set a status on"))?;
        let state = match s.conclusion {
            None => "pending",
            Some("success") => "succeeded",
            Some("neutral") => "notApplicable",
            Some("cancelled") => "error",
            Some(_) => "failed",
        };
        let mut body = json!({ "state": state, "description": clip(s.title, 255), "context": { "name": STATUS_NAME, "genre": STATUS_KEY } });
        if let Some(u) = s.url {
            body["targetUrl"] = u.into();
        }
        let v = self.http.send(
            "POST",
            &self.url(&format!("/pullRequests/{number}/statuses")),
            Some(&body),
        )?;
        Ok((
            v["id"].as_u64().map(|i| i.to_string()).unwrap_or_default(),
            if known.is_some() {
                "updated"
            } else {
                "created"
            },
            state.into(),
        ))
    }

    fn find_pull(&self, head: &str, base: &str) -> Result<Option<u64>> {
        let q = format!("/pullrequests?searchCriteria.sourceRefName=refs/heads/{}&searchCriteria.targetRefName=refs/heads/{}&searchCriteria.status=active", encode(head), encode(base));
        let v = self.http.send("GET", &self.url(&q), None)?;
        Ok(v["value"]
            .as_array()
            .and_then(|l| l.first())
            .and_then(|p| p["pullRequestId"].as_u64()))
    }

    fn create_pull(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(u64, Option<String>)> {
        let payload = json!({ "sourceRefName": format!("refs/heads/{head}"), "targetRefName": format!("refs/heads/{base}"), "title": clip(title, 400), "description": clip(body, AZURE_DESCRIPTION_MAX) });
        let v = self
            .http
            .send("POST", &self.url("/pullrequests"), Some(&payload))?;
        let id = v["pullRequestId"]
            .as_u64()
            .ok_or_else(|| anyhow!("Azure DevOps created a pull request without an id"))?;
        Ok((id, azure_pull_url(&v, id)))
    }

    fn edit_pull(&self, id: u64, title: &str, body: &str) -> Result<Option<String>> {
        let v = self.http.send("PATCH", &self.url(&format!("/pullrequests/{id}")), Some(&json!({ "title": clip(title, 400), "description": clip(body, AZURE_DESCRIPTION_MAX) })))?;
        Ok(azure_pull_url(&v, id))
    }

    fn close_pull(&self, id: u64) -> Result<()> {
        self.http.send(
            "PATCH",
            &self.url(&format!("/pullrequests/{id}")),
            Some(&json!({ "status": "abandoned" })),
        )?;
        Ok(())
    }
}

/// Azure DevOps keeps a pull request's description to 4000 characters.
const AZURE_DESCRIPTION_MAX: usize = 4000;

/// A pull request's web page: its repository's, then `/pullrequest/<id>`.
fn azure_pull_url(pr: &Value, id: u64) -> Option<String> {
    pr["repository"]["webUrl"]
        .as_str()
        .map(|u| format!("{}/pullrequest/{id}", u.trim_end_matches('/')))
}

impl Host for Azure {
    fn name(&self) -> &'static str {
        "Azure DevOps"
    }

    /// The pull request whose merge commit `sha` is, else one that merged it (`pullrequestquery`).
    fn merged_pull(&self, sha: &str) -> Option<Value> {
        let query = |kind: &str| {
            let v = self
                .http
                .send(
                    "POST",
                    &self.url("/pullrequestquery"),
                    Some(&json!({ "queries": [{ "type": kind, "items": [sha] }] })),
                )
                .ok()?;
            let results = &v["results"][0];
            let list = results[sha]
                .as_array()
                .or_else(|| results.as_object()?.values().next()?.as_array())?;
            list.first().cloned()
        };
        let pr = query("lastMergeCommit").or_else(|| query("commit"))?;
        let merged = pr["status"] == "completed";
        Some(
            json!({ "number": pr["pullRequestId"], "head": { "ref": ref_branch(&pr["sourceRefName"]) }, "base": { "ref": ref_branch(&pr["targetRefName"]) }, "merged_at": if merged { pr["closedDate"].clone() } else { Value::Null }, "title": pr["title"] }),
        )
    }

    fn pull_details(&self, id: u64) -> Option<(String, String, Option<String>)> {
        let pr = self.http.get(&self.url(&format!("/pullrequests/{id}")))?;
        Some((
            pr["title"].as_str()?.to_string(),
            pr["description"].as_str().unwrap_or_default().to_string(),
            None,
        ))
    }

    fn default_branch(&self) -> Option<String> {
        ref_branch(&self.http.get(&self.url(""))?["defaultBranch"])
            .as_str()
            .map(String::from)
    }
}

// ------------------------------------------------------------------------------------------------------------------
// Bitbucket

/// Bitbucket Cloud's REST API 2.0 (BITX_BITBUCKET_API_URL) for BITBUCKET_REPO_FULL_NAME, with a repository access
/// token (BITX_BITBUCKET_TOKEN: pull request write, repository read).
pub(super) struct Bitbucket {
    http: Http,
    base: String,
}

impl Bitbucket {
    fn from_env() -> std::result::Result<Self, String> {
        let repo = var("BITBUCKET_REPO_FULL_NAME")
            .filter(|r| r.contains('/'))
            .ok_or("not a Bitbucket Pipelines job (no BITBUCKET_REPO_FULL_NAME)")?;
        let token = var("BITX_BITBUCKET_TOKEN").ok_or("no BITX_BITBUCKET_TOKEN (a repository access token with pull request write, as a secured repository variable)")?;
        let api =
            var("BITX_BITBUCKET_API_URL").unwrap_or_else(|| "https://api.bitbucket.org/2.0".into());
        let http = Http::new("Bitbucket API", vec![("Authorization", format!("Bearer {token}"))], " (the repository access token needs the Pull requests: write and Repositories: read scopes)");
        let (ws, slug) = repo.split_once('/').unwrap_or_default();
        Ok(Bitbucket {
            http,
            base: format!(
                "{}/repositories/{}/{}",
                api.trim_end_matches('/'),
                encode(ws),
                encode(slug)
            ),
        })
    }

    fn find_comment(&self, id: u64) -> Result<Option<String>> {
        let mut url = format!("{}/pullrequests/{id}/comments?pagelen=100", self.base);
        for _ in 0..20 {
            let v = self.http.send("GET", &url, None)?;
            if let Some(c) = v["values"].as_array().into_iter().flatten().find(|c| {
                c["deleted"].as_bool() != Some(true)
                    && c["content"]["raw"].as_str().is_some_and(has_marker)
            }) {
                return Ok(c["id"].as_u64().map(|i| i.to_string()));
            }
            match v["next"].as_str() {
                Some(next) => url = next.to_string(),
                None => break,
            }
        }
        Ok(None)
    }
}

impl PrHost for Bitbucket {
    fn pull_label(&self, number: u64) -> String {
        format!("pull request #{number}")
    }

    fn status_label(&self) -> String {
        format!("build status \"{STATUS_NAME}\"")
    }

    /// Bitbucket's markdown keeps no HTML: the markdown marker, the folded error logs as plain sections.
    fn adapt(&self, md: &str) -> String {
        with_md_marker(md)
            .replace("<details><summary>", "**")
            .replace("</summary>", "**")
            .replace("</details>\n\n", "")
            .replace("</details>", "")
            .replace("<sub>", "_")
            .replace("</sub>", "_")
    }

    fn upsert_comment(
        &self,
        id: u64,
        body: &str,
        known: Option<&str>,
    ) -> Result<(String, &'static str)> {
        let existing = match known {
            Some(k) => Some(k.to_string()),
            None => self.find_comment(id)?,
        };
        let payload = json!({ "content": { "raw": body } });
        match existing {
            Some(c) => {
                self.http.send(
                    "PUT",
                    &format!("{}/pullrequests/{id}/comments/{c}", self.base),
                    Some(&payload),
                )?;
                Ok((c, "updated"))
            }
            None => {
                let v = self.http.send(
                    "POST",
                    &format!("{}/pullrequests/{id}/comments", self.base),
                    Some(&payload),
                )?;
                Ok((
                    v["id"]
                        .as_u64()
                        .ok_or_else(|| anyhow!("Bitbucket created a comment without an id"))?
                        .to_string(),
                    "created",
                ))
            }
        }
    }

    /// The commit's build status of key `bitx-ci` (posting the key again overwrites it). Its URL is required: the
    /// Ripple CI job's, else the pipeline's.
    fn upsert_status(
        &self,
        s: &StatusPost,
        known: Option<&str>,
    ) -> Result<(String, &'static str, String)> {
        let state = match s.conclusion {
            None => "INPROGRESS",
            Some("success" | "neutral") => "SUCCESSFUL",
            Some("cancelled") => "STOPPED",
            Some(_) => "FAILED",
        };
        let pipeline = || {
            var("BITBUCKET_GIT_HTTP_ORIGIN")
                .zip(var("BITBUCKET_BUILD_NUMBER"))
                .map(|(o, n)| {
                    format!(
                        "{}/pipelines/results/{n}",
                        o.trim_end_matches('/').replacen("http://", "https://", 1)
                    )
                })
        };
        let url = s
            .url
            .map(String::from)
            .or_else(pipeline)
            .unwrap_or_else(|| "https://bit.cloud".into());
        let body = json!({ "key": STATUS_KEY, "state": state, "name": STATUS_NAME, "url": url, "description": clip(s.title, 255) });
        self.http.send(
            "POST",
            &format!("{}/commit/{}/statuses/build", self.base, s.sha),
            Some(&body),
        )?;
        Ok((
            STATUS_KEY.into(),
            if known.is_some() {
                "updated"
            } else {
                "created"
            },
            state.into(),
        ))
    }

    fn find_pull(&self, head: &str, base: &str) -> Result<Option<u64>> {
        let q = format!("source.branch.name=\"{head}\" AND destination.branch.name=\"{base}\" AND state=\"OPEN\"");
        let v = self.http.send(
            "GET",
            &format!("{}/pullrequests?q={}", self.base, encode(&q)),
            None,
        )?;
        Ok(v["values"]
            .as_array()
            .and_then(|l| l.first())
            .and_then(|p| p["id"].as_u64()))
    }

    fn create_pull(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(u64, Option<String>)> {
        let payload = json!({ "title": title, "description": body, "source": { "branch": { "name": head } }, "destination": { "branch": { "name": base } }, "close_source_branch": true });
        let v = self.http.send(
            "POST",
            &format!("{}/pullrequests", self.base),
            Some(&payload),
        )?;
        Ok((
            v["id"]
                .as_u64()
                .ok_or_else(|| anyhow!("Bitbucket created a pull request without an id"))?,
            v["links"]["html"]["href"].as_str().map(String::from),
        ))
    }

    fn edit_pull(&self, id: u64, title: &str, body: &str) -> Result<Option<String>> {
        let v = self.http.send(
            "PUT",
            &format!("{}/pullrequests/{id}", self.base),
            Some(&json!({ "title": title, "description": body })),
        )?;
        Ok(v["links"]["html"]["href"].as_str().map(String::from))
    }

    fn close_pull(&self, id: u64) -> Result<()> {
        self.http.send(
            "POST",
            &format!("{}/pullrequests/{id}/decline", self.base),
            None,
        )?;
        Ok(())
    }
}

impl Host for Bitbucket {
    fn name(&self) -> &'static str {
        "Bitbucket"
    }

    /// The commit's pull requests (Bitbucket answers 202 while it indexes them, and needs its "Pull Request Commit
    /// Links" app installed - opening a commit's pull request in the UI installs it): none then.
    fn merged_pull(&self, sha: &str) -> Option<Value> {
        let (status, v) = self
            .http
            .call(
                "GET",
                &format!("{}/commit/{sha}/pullrequests", self.base),
                None,
            )
            .ok()?;
        if status != 200 {
            return None;
        }
        let list = v["values"].as_array()?;
        let pr = list
            .iter()
            .find(|p| p["state"] == "MERGED")
            .or_else(|| list.first())?;
        let merged = pr["state"] == "MERGED";
        Some(
            json!({ "number": pr["id"], "head": { "ref": pr["source"]["branch"]["name"] }, "base": { "ref": pr["destination"]["branch"]["name"] }, "merged_at": if merged { pr["updated_on"].clone() } else { Value::Null }, "title": pr["title"] }),
        )
    }

    fn pull_details(&self, id: u64) -> Option<(String, String, Option<String>)> {
        let pr = self.http.get(&format!("{}/pullrequests/{id}", self.base))?;
        Some((
            pr["title"].as_str()?.to_string(),
            pr["description"].as_str().unwrap_or_default().to_string(),
            pr["links"]["html"]["href"].as_str().map(String::from),
        ))
    }

    fn default_branch(&self) -> Option<String> {
        self.http.get(&self.base)?["mainbranch"]["name"]
            .as_str()
            .map(String::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitbucket_comments_keep_no_html() {
        let md = format!("{}\n### Bit · ✅\n\n<details><summary>❌ a - error log</summary>\n\n```\nx\n```\n\n</details>\n\n<sub>bitx ci run</sub>\n", super::super::report::MARKER);
        let bb = Bitbucket {
            http: Http::new("t", vec![], ""),
            base: String::new(),
        }
        .adapt(&md);
        assert!(bb.starts_with(MD_MARKER) && !bb.contains('<'), "{bb}");
        assert!(
            bb.contains("**❌ a - error log**") && bb.contains("_bitx ci run_"),
            "{bb}"
        );
        assert!(has_marker(&bb) && has_marker(&md));
    }

    #[test]
    fn helpers() {
        assert_eq!(encode("acme/web shop"), "acme%2Fweb%20shop");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(
            path_of("https://user:pw@gitlab.com/api/v4/projects/1?x=1"),
            "/api/v4/projects/1?x=1"
        );
        assert_eq!(ref_branch(&json!("refs/heads/fix/cart")), json!("fix/cart"));
    }
}
