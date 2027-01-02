//! The capabilities: `cocycles.cloud/ripple` and `cocycles.cloud/change-requests`, over this crate's [`crate::ripple`]
//! and [`crate::change_request`].
//!
//! Both depend on the bit.cloud account capability (`cocycles.cloud/account`), which lives above this crate (in
//! `bitx-capabilities`, with the remote scopes it needs): they take it as a type parameter `A`, and
//! `bitx_capabilities::cloud::{Ripple, ChangeRequestsCap}` name them with it. The app's dependency graph (and
//! `harmony.capabilities`) is what it was.
//!
//! Every exposed method reports bit-core's errors through [`classify`]: not logged in is `permission_denied`, no
//! answer from bit.cloud `unavailable`, with the original message. The CLI calls the typed methods and gets the
//! original errors untouched. No method returns a token.

use crate::change_request::{ChangeRequest, ChangeRequests};
use crate::ripple::{CiGraphNode, Client, ComponentBuildSummary, JobBuildReport, JobFilters, JobSource, LastExport, RippleJob, WorkspaceContext};
use bitx_cap_kernel::{classify, Host};
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::marker::PhantomData;
use std::sync::Arc;

// ---------------------------------------------------------------------------------------------------------------
// ripple

/// Ripple CI: bit.cloud's builds of exported components: reading jobs, and retrying, stopping and simulating them.
/// `A`: the account capability it depends on (see the module docs).
pub struct Ripple<A> {
    host: Arc<Host>,
    _account: PhantomData<fn() -> A>,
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

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobActionInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to act on, `scope/name`
    pub lane: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobAction {
    /// the job's ID acted on; absent when none was found
    pub job_id: Option<String>,
    /// bit.cloud's answer (retry: the new job); absent when it refused, or no job was found
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    /// the answered job's page on bit.cloud
    pub url: Option<String>,
    /// why no job was found (or why it can't be acted on): nothing was sent
    pub error: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SimulateInput {
    /// the lane, `scope/name` (default: the current lane, which must have been exported)
    pub lane: Option<String>,
    /// comma-separated scopes to search for the lane's dependents (default: the lane's scope)
    pub scopes: Option<String>,
    /// comma-separated owners to search for the lane's dependents
    pub owners: Option<String>,
    /// comma-separated scopes to leave out
    pub exclude_scopes: Option<String>,
    /// bit.cloud isn't asked again past this instant (the caller's `--wait-timeout`; in-process callers only)
    #[serde(skip)]
    pub deadline: Option<std::time::Instant>,
    /// the caller has just exported the lane: it isn't checked for never having been (in-process callers only)
    #[serde(skip)]
    pub exported: bool,
}

/// Ripple answered a simulation request without a job (bit-core's answer `None`), its message as before: a caller
/// that reports this apart from a failure can tell it by downcast.
#[derive(Debug)]
pub struct NoSimulationStarted(pub String);

impl std::fmt::Display for NoSimulationStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to start a simulation for lane \"{}\"", self.0)
    }
}

impl std::error::Error for NoSimulationStarted {}

#[derive(Serialize, JsonSchema)]
pub struct Simulation {
    /// the simulated lane, `scope/name`
    pub lane_id: String,
    /// the started job, as bit.cloud returned it
    #[schemars(with = "Value")]
    pub job: RippleJob,
    /// where Ripple searches for the lane's dependents
    #[schemars(with = "Value")]
    pub network: crate::ripple::SimulateNetwork,
    /// the job's page on bit.cloud
    pub url: String,
    /// no scopes or owners given: the search is the lane's own scope
    pub defaulted_to_lane_scope: bool,
}

impl<A> Ripple<A> {
    /// Asks Ripple to run a failed job again.
    pub fn retry(&self, input: JobActionInput, _: &Progress) -> anyhow::Result<JobAction> {
        self.act(input, crate::ripple::RETRYABLE, |c, id| c.retry_job(id))
    }

    /// Stops a running job.
    pub fn stop(&self, input: JobActionInput, _: &Progress) -> anyhow::Result<JobAction> {
        self.act(input, crate::ripple::STOPPABLE, |c, id| c.stop_job(id))
    }

    fn act(&self, input: JobActionInput, check: crate::ripple::PhaseCheck, send: impl Fn(&Client, &str) -> anyhow::Result<Option<RippleJob>>) -> anyhow::Result<JobAction> {
        let client = Client::new()?;
        let resolved = match client.resolve_job_id(&self.context(), input.job.as_deref(), input.lane.as_deref(), Some(check))? {
            Ok(r) => r,
            Err(e) => return Ok(JobAction { job_id: None, job: None, url: None, error: Some(e) }),
        };
        let job = send(&client, &resolved.id)?;
        Ok(JobAction { url: job.as_ref().map(|j| client.job_url(j)), job, job_id: Some(resolved.id), error: None })
    }

    /// Starts a simulation of a lane: Ripple builds the lane components' dependents against the lane, publishing
    /// nothing.
    pub fn simulate(&self, input: SimulateInput, _: &Progress) -> anyhow::Result<Simulation> {
        let SimulateInput { lane, scopes, owners, exclude_scopes, deadline, exported } = input;
        let mut ctx = self.context();
        if exported {
            ctx.lane_never_exported = false;
        }
        let plan = crate::ripple::plan_simulation(&ctx, &crate::ripple::SimulateFlags { lane, scopes, owners, exclude_scopes })?;
        let client = Client::new()?;
        let client = match deadline {
            Some(at) => client.with_deadline(at),
            None => client,
        };
        let Some(job) = client.simulate_lane(&plan.lane_id, &plan.network)? else {
            return Err(NoSimulationStarted(plan.lane_id).into());
        };
        Ok(Simulation { url: client.job_url(&job), job, lane_id: plan.lane_id, network: plan.network, defaulted_to_lane_scope: plan.defaulted_to_lane_scope })
    }

    fn retry_api(&self, input: JobActionInput, p: &Progress) -> Result<JobAction> {
        self.retry(input, p).map_err(classify)
    }
    fn stop_api(&self, input: JobActionInput, p: &Progress) -> Result<JobAction> {
        self.stop(input, p).map_err(classify)
    }
    fn simulate_api(&self, input: SimulateInput, p: &Progress) -> Result<Simulation> {
        self.simulate(input, p).map_err(classify)
    }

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
                let lines = if input.full_log { log } else { crate::ripple::extract_errors_from_log(&log) };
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

impl<A: Capability> Capability for Ripple<A> {
    const ID: &'static str = "cocycles.cloud/ripple";
    type Deps = (Host, A);
    type Config = serde_json::Value;
    fn new((host, _account): (Arc<Host>, Arc<A>), _: serde_json::Value) -> Result<Self> {
        Ok(Ripple { host, _account: PhantomData })
    }
    fn api(api: &mut Api<Self>) {
        api.read("ripple.list", Self::list_api);
        api.read("ripple.status", Self::status_api);
        api.read("ripple.errors", Self::errors_api);
        api.sensitive_write("ripple.retry", Self::retry_api);
        api.sensitive_write("ripple.stop", Self::stop_api);
        api.sensitive_write("ripple.simulate", Self::simulate_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// change requests

/// Change requests: a lane proposed for merging on bit.cloud. Reading a lane's, and creating, editing, closing and
/// reopening them (`ci`'s flows keep them in step with pull requests through these). `A`: the account capability it
/// depends on (see the module docs).
pub struct ChangeRequestsCap<A> {
    _account: Arc<A>,
    /// bit.cloud's change request API, made on first use and kept: a flow's calls share one client (one config
    /// read, one token lookup, one connection pool), as when the flow held the client itself
    client: std::sync::Mutex<Option<Arc<ChangeRequests>>>,
}

/// A change request, by its lane and per-scope number.
#[derive(Deserialize, JsonSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct CrRef {
    /// its lane, `scope/name` (the change request's scope is the lane's)
    pub lane: String,
    /// its per-scope number
    pub number: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrCreateInput {
    /// the lane, `scope/name`: it must be on bit.cloud
    pub lane: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// the git pull request it mirrors (sent only with BITX_CR_GIT_SOURCE=1)
    #[serde(default)]
    pub git: Option<CrGitSource>,
}

#[derive(Deserialize, JsonSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct CrGitSource {
    /// github, gitlab, azure-devops, bitbucket…
    pub provider: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_url: Option<String>,
    pub branch: String,
    #[serde(default)]
    pub base_branch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrEditInput {
    /// its lane, `scope/name`
    pub lane: String,
    /// its per-scope number
    pub number: u64,
    pub title: String,
    pub description: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CrChanged {
    /// the change request as bit.cloud returned it after the change
    #[schemars(with = "Value")]
    pub change_request: ChangeRequest,
    /// its page on bit.cloud
    pub url: String,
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

impl<A> ChangeRequestsCap<A> {
    /// bit.cloud's change request API (bit-core's error when it can't be made: bit.cloud off).
    fn client(&self) -> anyhow::Result<Arc<ChangeRequests>> {
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref() {
            return Ok(c.clone());
        }
        let c = Arc::new(ChangeRequests::new()?);
        *slot = Some(c.clone());
        Ok(c)
    }

    /// There's a token to send.
    pub fn logged_in(&self) -> anyhow::Result<bool> {
        Ok(self.client()?.logged_in())
    }

    /// The bit.cloud domain change request pages are on.
    pub fn cloud_domain(&self) -> anyhow::Result<String> {
        Ok(self.client()?.cloud_domain().to_string())
    }

    pub fn status(&self, input: CrStatusInput, _: &Progress) -> anyhow::Result<CrStatus> {
        let crs = self.client()?;
        let change_request = crs.find_by_lane(&input.lane)?;
        Ok(CrStatus { url: change_request.as_ref().map(|c| c.url(crs.cloud_domain())), change_request })
    }

    /// Opens a change request of a lane on bit.cloud.
    pub fn create(&self, input: CrCreateInput, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let git = input.git.map(|g| crate::change_request::GitSource { provider: g.provider, repo: g.repo, pr_number: g.pr_number, pr_url: g.pr_url, branch: g.branch, base_branch: g.base_branch });
        let cr = crs.create(&input.lane, &input.title, &input.description, git.as_ref())?;
        Ok(changed(&crs, cr))
    }

    /// Changes a change request's title and description.
    pub fn edit(&self, input: CrEditInput, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.edit(&by_ref(&CrRef { lane: input.lane, number: input.number }), &input.title, &input.description)?;
        Ok(changed(&crs, cr))
    }

    /// Closes a change request.
    pub fn close(&self, input: CrRef, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.close(&by_ref(&input))?;
        Ok(changed(&crs, cr))
    }

    /// Opens a closed change request again.
    pub fn reopen(&self, input: CrRef, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.reopen(&by_ref(&input))?;
        Ok(changed(&crs, cr))
    }

    fn status_api(&self, input: CrStatusInput, p: &Progress) -> Result<CrStatus> {
        self.status(input, p).map_err(classify)
    }
    fn create_api(&self, input: CrCreateInput, p: &Progress) -> Result<CrChanged> {
        self.create(input, p).map_err(classify)
    }
    fn edit_api(&self, input: CrEditInput, p: &Progress) -> Result<CrChanged> {
        self.edit(input, p).map_err(classify)
    }
    fn close_api(&self, input: CrRef, p: &Progress) -> Result<CrChanged> {
        self.close(input, p).map_err(classify)
    }
    fn reopen_api(&self, input: CrRef, p: &Progress) -> Result<CrChanged> {
        self.reopen(input, p).map_err(classify)
    }
}

/// bit-core's change request for a reference: its mutations take only the scope (the lane's) and the number.
fn by_ref(r: &CrRef) -> ChangeRequest {
    ChangeRequest { number: r.number, slug: String::new(), name: String::new(), description: String::new(), status: String::new(), lane: r.lane.clone(), lane_hash: None }
}

fn changed(crs: &ChangeRequests, cr: ChangeRequest) -> CrChanged {
    CrChanged { url: cr.url(crs.cloud_domain()), change_request: cr }
}

impl<A: Capability> Capability for ChangeRequestsCap<A> {
    const ID: &'static str = "cocycles.cloud/change-requests";
    type Deps = (A,);
    type Config = serde_json::Value;
    fn new((account,): (Arc<A>,), _: serde_json::Value) -> Result<Self> {
        Ok(ChangeRequestsCap { _account: account, client: Default::default() })
    }
    fn api(api: &mut Api<Self>) {
        api.read("cr.status", Self::status_api);
        api.sensitive_write("cr.create", Self::create_api);
        api.sensitive_write("cr.edit", Self::edit_api);
        api.sensitive_write("cr.close", Self::close_api);
        api.sensitive_write("cr.reopen", Self::reopen_api);
    }
}
