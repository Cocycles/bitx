//! `cocycles.cloud`: everything through bit.cloud: the account, remote scopes (and the workspace's scope names),
//! Ripple CI and change requests. Transport and credentials come from `cocycles.scope/remote`.
//!
//! These capabilities work outside a workspace (a user's account and bit.cloud's jobs aren't a workspace's), so
//! none depends on `units/workspace`: the methods that need one find it from the host's directory, as the CLI did.
//!
//! Every exposed method reports bit-core's errors through [`classify`]: not logged in is `permission_denied`, no
//! answer from bit.cloud `unavailable`, with the original message. The CLI calls the typed methods and gets bit-core's
//! errors untouched. No method returns a token.

use crate::scope::{classify, Host, Remote};
use bit_core::change_request::{ChangeRequest, ChangeRequests};
use bit_core::ripple::{CiGraphNode, Client, ComponentBuildSummary, JobBuildReport, JobFilters, JobSource, LastExport, RippleJob, WorkspaceContext};
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// The workspace around `cwd` (bit-core's error when there's none).
fn workspace_at(cwd: &Path) -> anyhow::Result<bit_core::workspace::Workspace> {
    bit_core::workspace::Workspace::find(cwd)
}

// ---------------------------------------------------------------------------------------------------------------
// account

/// The bit.cloud account bitx acts as.
pub struct Account {
    remote: Arc<Remote>,
}

#[derive(Serialize, JsonSchema)]
pub struct WhoAmI {
    /// bit.cloud's username (else the one saved at login); absent when not logged in
    pub username: Option<String>,
    /// there's a token to send (`bitx login`, BIT_CLOUD_TOKEN, BIT_CONFIG_USER_TOKEN)
    pub logged_in: bool,
}

impl Account {
    /// The logged-in user. Asks bit.cloud, falling back to the username saved at login.
    pub fn whoami(&self, _: (), _: &Progress) -> anyhow::Result<WhoAmI> {
        let username = bit_core::account::whoami()?;
        Ok(WhoAmI { logged_in: username.is_some() || self.remote.logged_in(), username })
    }

    fn whoami_api(&self, input: (), p: &Progress) -> Result<WhoAmI> {
        self.whoami(input, p).map_err(classify)
    }
}

impl Capability for Account {
    const ID: &'static str = "cocycles.cloud/account";
    const ALIASES: &'static [&'static str] = &["teambit.cloud/cloud"];
    type Deps = (Remote,);
    type Config = serde_json::Value;
    fn new((remote,): (Arc<Remote>,), _: serde_json::Value) -> Result<Self> {
        Ok(Account { remote })
    }
    fn api(api: &mut Api<Self>) {
        api.read("account.whoami", Self::whoami_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// remote scopes: the workspace's scope names (default scope, renames, forks) and searching bit.cloud's scopes

/// Scopes as the workspace names them, and finding components across the workspace and bit.cloud's scopes.
pub struct RemoteScopes {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeSetInput {
    /// the scope, e.g. `acme.web`
    pub scope: String,
    /// set it for the components matching this pattern only; absent: the workspace's default scope
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ScopeSet {
    /// the components whose scope was set (with a pattern)
    pub components: Option<Vec<String>>,
    /// the workspace's default scope before (without a pattern)
    pub previous_default_scope: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeRenameInput {
    pub from: String,
    pub to: String,
    /// replace the old package names in every workspace component's code
    #[serde(default)]
    pub refactor: bool,
    /// keep file names and identifiers as they are
    #[serde(default)]
    pub preserve: bool,
    /// exported components: deprecate the originals (pointing at the new ones) instead of deleting them
    #[serde(default)]
    pub deprecate: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnerRenameInput {
    pub from: String,
    pub to: String,
    /// replace the old package names in every workspace component's code
    #[serde(default)]
    pub refactor: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Renamed {
    pub source: String,
    pub target: String,
    /// it was exported: a new component was created, the original deleted or deprecated
    pub exported: bool,
    /// the components whose code was refactored to the new name
    pub refactored: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeForkInput {
    /// the scope whose components are forked
    pub original: String,
    /// the scope the forks go to (default: the workspace's default scope)
    #[serde(default)]
    pub new_scope: Option<String>,
    /// only the components matching this pattern
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Forked {
    pub source: String,
    pub target: String,
    pub target_scope: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// substrings of component ids; each one searched locally and on bit.cloud
    pub queries: Vec<String>,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub remote_only: bool,
    /// comma-separated owners to search on bit.cloud (default: the default scope's owner)
    #[serde(default)]
    pub owners: Option<String>,
    /// don't default the owners to the default scope's
    #[serde(default)]
    pub skip_auto_owner: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct SearchResult {
    /// matches on bit.cloud, sorted
    pub remote: Vec<String>,
    /// matches in the workspace, sorted
    pub local: Vec<String>,
    pub per_query: Vec<QueryResult>,
    pub has_workspace: bool,
    /// the owners bit.cloud's search was filtered by
    pub owners_used: Option<Vec<String>>,
    /// bit.cloud could be searched (not with local_only, nor with BITX_BIT_CLOUD=off)
    pub remote_available: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct QueryResult {
    pub query: String,
    pub remote_count: usize,
    pub local_count: usize,
    /// bit.cloud's search failed for this query
    pub error: Option<String>,
}

impl RemoteScopes {
    pub fn set(&self, input: ScopeSetInput, p: &Progress) -> anyhow::Result<ScopeSet> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("setting the scope")?;
        Ok(match input.pattern {
            Some(pattern) => {
                let ids = bit_core::scope_set::set_components_scope(&ws, &input.scope, &pattern)?;
                ScopeSet { components: Some(ids.iter().map(|id| id.to_string()).collect()), previous_default_scope: None }
            }
            None => ScopeSet { components: None, previous_default_scope: Some(bit_core::scope_set::set_default_scope(&ws, &input.scope)?) },
        })
    }

    /// Renames every workspace component of a scope (and the default scope, when it's that scope). Installing and
    /// compiling afterwards are the caller's.
    pub fn rename(&self, input: ScopeRenameInput, p: &Progress) -> anyhow::Result<Vec<Renamed>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("renaming the scope")?;
        let opts = bit_core::rename::RenameOptions { scope: None, refactor: input.refactor, preserve: input.preserve, deprecate: input.deprecate, path: None, dry_run: false };
        Ok(renamed(bit_core::rename::rename_scope(&ws, &input.from, &input.to, &opts)?))
    }

    /// Renames the owner of every workspace component's scope (`old.x` → `new.x`).
    pub fn rename_owner(&self, input: OwnerRenameInput, p: &Progress) -> anyhow::Result<Vec<Renamed>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("renaming the owner")?;
        Ok(renamed(bit_core::rename::rename_owner(&ws, &input.from, &input.to, input.refactor)?))
    }

    /// Forks a scope's components into the workspace (from its remote when they aren't local). Linking and installing
    /// afterwards are the caller's.
    pub fn fork(&self, input: ScopeForkInput, p: &Progress) -> anyhow::Result<Vec<Forked>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("forking the scope")?;
        let reports = bit_core::fork::fork_scope(&ws, &bit_core::remote::Remote::new(), &input.original, input.new_scope.as_deref(), input.pattern.as_deref())?;
        Ok(reports.into_iter().map(|r| Forked { source: r.source, target: r.target.to_string(), target_scope: r.target.scope.clone() }).collect())
    }

    /// Components whose ids contain the queries: the workspace's and bit.cloud's (each query's remote search at once).
    pub fn search(&self, input: SearchInput, _: &Progress) -> anyhow::Result<SearchResult> {
        let SearchInput { queries, local_only, remote_only, owners, skip_auto_owner } = input;
        if queries.is_empty() {
            anyhow::bail!("search requires at least one query");
        }
        if local_only && remote_only {
            anyhow::bail!("--local-only and --remote-only cannot be used together");
        }
        let ws = workspace_at(&self.host.cwd).ok();
        if local_only && ws.is_none() {
            anyhow::bail!("--local-only requires a workspace. Run without --local-only to search remote only.");
        }
        let mut unique: Vec<&String> = Vec::new();
        for q in &queries {
            if !unique.contains(&q) {
                unique.push(q);
            }
        }
        let owners_used: Option<Vec<String>> = match owners.map(|o| o.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>()) {
            Some(list) if !list.is_empty() => Some(list),
            _ if skip_auto_owner => None,
            _ => ws.as_ref().and_then(|w| w.default_scope().ok().flatten()).map(|s| vec![bit_core::search::scope_owner(&s)]),
        };
        let ids: Vec<String> = match (&ws, remote_only) {
            (Some(w), false) => w.bitmap()?.entries.iter().map(|e| e.id().to_string()).collect(),
            _ => Vec::new(),
        };
        let remote_available = !local_only && bit_core::search::bit_cloud_allowed();
        let owner_list = owners_used.clone().unwrap_or_default();
        // the queries' remote searches at once, as legacy runs them in parallel
        let remote: Vec<Option<anyhow::Result<Vec<String>>>> = std::thread::scope(|sc| {
            let handles: Vec<_> = unique.iter().map(|q| remote_available.then(|| sc.spawn(|| bit_core::search::remote(q, &owner_list)))).collect();
            handles.into_iter().map(|h| h.map(|h| h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("search failed"))))).collect()
        });
        let mut local: BTreeSet<&String> = BTreeSet::new();
        let mut remote_ids: BTreeSet<String> = BTreeSet::new();
        let mut per_query = Vec::new();
        for (q, r) in unique.iter().zip(remote) {
            let lower = q.to_lowercase();
            let matches: Vec<&String> = ids.iter().filter(|id| id.to_lowercase().contains(&lower)).collect();
            let mut entry = QueryResult { query: q.to_string(), remote_count: 0, local_count: matches.len(), error: None };
            match r {
                Some(Ok(found)) => {
                    entry.remote_count = found.len();
                    remote_ids.extend(found);
                }
                Some(Err(e)) => entry.error = Some(format!("{e:#}")),
                None => {}
            }
            per_query.push(entry);
            local.extend(matches);
        }
        Ok(SearchResult {
            remote: remote_ids.into_iter().collect(),
            local: local.into_iter().cloned().collect(),
            per_query,
            has_workspace: ws.is_some(),
            owners_used,
            remote_available,
        })
    }

    fn set_api(&self, input: ScopeSetInput, p: &Progress) -> Result<ScopeSet> {
        self.set(input, p).map_err(classify)
    }
    fn rename_api(&self, input: ScopeRenameInput, p: &Progress) -> Result<Vec<Renamed>> {
        self.rename(input, p).map_err(classify)
    }
    fn rename_owner_api(&self, input: OwnerRenameInput, p: &Progress) -> Result<Vec<Renamed>> {
        self.rename_owner(input, p).map_err(classify)
    }
    fn fork_api(&self, input: ScopeForkInput, p: &Progress) -> Result<Vec<Forked>> {
        self.fork(input, p).map_err(classify)
    }
    fn search_api(&self, input: SearchInput, p: &Progress) -> Result<SearchResult> {
        self.search(input, p).map_err(classify)
    }
}

fn renamed(reports: Vec<bit_core::rename::RenameReport>) -> Vec<Renamed> {
    reports
        .into_iter()
        .map(|r| Renamed { source: r.source.to_string(), target: r.target.to_string(), exported: r.exported, refactored: r.refactored.iter().map(|i| i.to_string()).collect() })
        .collect()
}

impl Capability for RemoteScopes {
    const ID: &'static str = "cocycles.cloud/remote-scopes";
    type Deps = (Host, Remote);
    type Config = serde_json::Value;
    fn new((host, _remote): (Arc<Host>, Arc<Remote>), _: serde_json::Value) -> Result<Self> {
        Ok(RemoteScopes { host })
    }
    fn api(api: &mut Api<Self>) {
        api.write("scope.set", Self::set_api);
        api.write("scope.rename", Self::rename_api);
        api.write("scope.rename-owner", Self::rename_owner_api);
        api.write("scope.fork", Self::fork_api);
        api.read("units.search", Self::search_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// ripple

/// Ripple CI: bit.cloud's builds of exported components. Reads only here; retry, stop and simulate aren't wrapped yet.
pub struct Ripple {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobListInput {
    /// every owner's jobs (default: the workspace's owner, unless lane or scope is given)
    pub all: bool,
    pub owner: Option<String>,
    pub scope: Option<String>,
    /// `scope/name`
    pub lane: Option<String>,
    /// jobs whose user's name contains this
    pub user: Option<String>,
    /// a phase: SUCCESS, FAILURE, RUNNING…
    pub status: Option<String>,
    /// how many (default 20); a string, as the CLI flag takes it
    pub limit: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobList {
    /// the jobs as bit.cloud returned them, newest first
    #[schemars(with = "Vec<Value>")]
    pub jobs: Vec<RippleJob>,
    /// the owner the list was filtered by
    pub owner: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobStatusInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to show, `scope/name`
    pub lane: Option<String>,
    /// also this component's build tasks in the job
    pub component: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobDetails {
    /// the job as bit.cloud returned it; absent when none was found
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    /// the job's page on bit.cloud
    pub url: Option<String>,
    /// the component's build tasks (when asked for and the job was found; absent from bit.cloud's answer: null)
    #[schemars(with = "Option<Value>")]
    pub component_build: Option<Option<ComponentBuildSummary>>,
    /// how the job was found
    #[schemars(with = "Option<String>")]
    pub source: Option<JobSource>,
    /// the workspace's last export, when the job was found from it
    #[schemars(with = "Option<Value>")]
    pub last_export: Option<LastExport>,
    /// why no job was found
    pub error: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobErrorsInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to report on, `scope/name`
    pub lane: Option<String>,
    /// the failed containers' whole logs, not only their error sections
    pub full_log: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct JobErrors {
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    pub url: Option<String>,
    /// the job's containers: the components each built and its phase
    #[schemars(with = "Vec<Value>")]
    pub ci_nodes: Vec<CiGraphNode>,
    /// per failed container, its log's error lines (or the whole log)
    pub container_logs: Map<String, Value>,
    #[schemars(with = "Option<String>")]
    pub source: Option<JobSource>,
    #[schemars(with = "Option<Value>")]
    pub last_export: Option<LastExport>,
    pub error: Option<String>,
    /// the workspace's checked-out lane, `scope/name`
    pub current_lane: Option<String>,
    /// the build report the CLI prints from
    #[serde(skip)]
    #[schemars(skip)]
    pub report: Option<JobBuildReport>,
}

impl Ripple {
    fn context(&self) -> WorkspaceContext {
        WorkspaceContext::detect(&self.host.cwd)
    }

    pub fn list(&self, input: JobListInput, _: &Progress) -> anyhow::Result<JobList> {
        let client = Client::new()?;
        let ctx = self.context();
        let limit = match &input.limit {
            None => 20,
            Some(l) => match leading_int(l) {
                Some(n) if n >= 1 => n as usize,
                _ => anyhow::bail!("Invalid --limit value \"{l}\". Expected a positive integer."),
            },
        };
        let owner = if !input.all && input.lane.is_none() && input.scope.is_none() { input.owner.clone().or_else(|| ctx.default_owner()) } else { input.owner.clone() };
        let filters = JobFilters { lanes: input.lane.clone().map(|l| vec![l]), owners: owner.clone().map(|o| vec![o]), scopes: input.scope.clone().map(|s| vec![s]), status: input.status.as_ref().map(|s| s.to_uppercase()) };
        // the user filter isn't server-side: overfetch, then filter
        let fetch = if input.user.is_some() { (limit * 5).max(100) } else { limit };
        let mut jobs = client.list_jobs(&filters, fetch, None)?;
        if let Some(user) = &input.user {
            let user = user.to_lowercase();
            jobs.retain(|j| j.user.as_ref().and_then(|u| u.username.as_ref()).is_some_and(|u| u.to_lowercase().contains(&user)));
        }
        jobs.truncate(limit);
        Ok(JobList { jobs, owner })
    }

    /// A job's details (legacy `ripple log`).
    pub fn status(&self, input: JobStatusInput, _: &Progress) -> anyhow::Result<JobDetails> {
        let client = Client::new()?;
        let ctx = self.context();
        let found = client.resolve_full_job(&ctx, input.job.as_deref(), input.lane.as_deref())?;
        let component_build = match (&input.component, &found.job) {
            (Some(c), Some(job)) => Some(client.component_build_summary(job, c)?),
            _ => None,
        };
        Ok(JobDetails {
            url: found.job.as_ref().map(|j| client.job_url(j)),
            job: found.job,
            component_build,
            source: found.source,
            last_export: found.last_export,
            error: found.error,
        })
    }

    /// A job's build failures, with the failed containers' logs.
    pub fn errors(&self, input: JobErrorsInput, _: &Progress) -> anyhow::Result<JobErrors> {
        let client = Client::new()?;
        let ctx = self.context();
        let found = client.errors_job(&ctx, input.job.as_deref(), input.lane.as_deref())?;
        let report = found.job.as_ref().map(|j| client.build_report(j));
        let container_logs: Map<String, Value> = report
            .iter()
            .flat_map(|r| &r.failed)
            .map(|f| {
                let log = f.log.clone().unwrap_or_default();
                let lines = if input.full_log { log } else { bit_core::ripple::extract_errors_from_log(&log) };
                (f.container_name.clone(), json!(lines))
            })
            .collect();
        Ok(JobErrors {
            url: found.job.as_ref().map(|j| client.job_url(j)),
            job: found.job,
            ci_nodes: report.as_ref().map(|r| r.nodes.clone()).unwrap_or_default(),
            container_logs,
            source: found.source,
            last_export: found.last_export,
            error: found.error,
            current_lane: ctx.current_lane,
            report,
        })
    }

    fn list_api(&self, input: JobListInput, p: &Progress) -> Result<JobList> {
        self.list(input, p).map_err(classify)
    }
    fn status_api(&self, input: JobStatusInput, p: &Progress) -> Result<JobDetails> {
        self.status(input, p).map_err(classify)
    }
    fn errors_api(&self, input: JobErrorsInput, p: &Progress) -> Result<JobErrors> {
        self.errors(input, p).map_err(classify)
    }
}

/// JS parseInt: the leading integer of a string
fn leading_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let end = t.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))).map_or(t.len(), |(i, _)| i);
    t[..end].parse().ok()
}

impl Capability for Ripple {
    const ID: &'static str = "cocycles.cloud/ripple";
    type Deps = (Host, Account);
    type Config = serde_json::Value;
    fn new((host, _account): (Arc<Host>, Arc<Account>), _: serde_json::Value) -> Result<Self> {
        Ok(Ripple { host })
    }
    fn api(api: &mut Api<Self>) {
        api.read("ripple.list", Self::list_api);
        api.read("ripple.status", Self::status_api);
        api.read("ripple.errors", Self::errors_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// change requests

/// Change requests: a lane proposed for merging on bit.cloud. Reads only here; creating one stays in `ci`'s flows.
pub struct ChangeRequestsCap {
    _account: Arc<Account>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrStatusInput {
    /// the lane, `scope/name`
    pub lane: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CrStatus {
    /// the lane's open change request, else its latest; absent when it never had one
    #[schemars(with = "Option<Value>")]
    pub change_request: Option<ChangeRequest>,
    /// its page on bit.cloud
    pub url: Option<String>,
}

impl ChangeRequestsCap {
    pub fn status(&self, input: CrStatusInput, _: &Progress) -> anyhow::Result<CrStatus> {
        let crs = ChangeRequests::new()?;
        let change_request = crs.find_by_lane(&input.lane)?;
        Ok(CrStatus { url: change_request.as_ref().map(|c| c.url(crs.cloud_domain())), change_request })
    }

    fn status_api(&self, input: CrStatusInput, p: &Progress) -> Result<CrStatus> {
        self.status(input, p).map_err(classify)
    }
}

impl Capability for ChangeRequestsCap {
    const ID: &'static str = "cocycles.cloud/change-requests";
    type Deps = (Account,);
    type Config = serde_json::Value;
    fn new((account,): (Arc<Account>,), _: serde_json::Value) -> Result<Self> {
        Ok(ChangeRequestsCap { _account: account })
    }
    fn api(api: &mut Api<Self>) {
        api.read("cr.status", Self::status_api);
    }
}
