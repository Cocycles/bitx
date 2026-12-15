//! Ripple CI on bit.cloud (legacy `teambit.cloud/ripple`, `bit ripple`): list jobs, find the job of a lane or of
//! the workspace's last export, read a job's per-component build results and its failed containers' logs, retry,
//! stop and simulate. Every request is legacy's own GraphQL, POSTed to `<symphony>/graphql` (legacy's
//! `cloud.getCloudApi()`, the `symphony_url` / `cloud_domain` config, `BIT_CONFIG_SYMPHONY_URL` in the
//! environment); build logs stream from `<symphony>/ripple-ci/api/job/log/<job>/<container>` (SSE).
//!
//! The API returns structs (jobs, CI graph nodes, failed containers with their error lines) so callers other
//! than `bitx ripple` - `bitx ci pr --wait` - can find a job, wait for it and summarize what broke.

use crate::program::BIT;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Map, Value};

const LIST_JOBS: &str = r#"
    query listJobs($filters: FilterOptions, $limit: Int, $offset: Int) {
      listJobs(filters: $filters, limit: $limit, offset: $offset) {
        id
        name
        laneId
        simulation
        user { username displayName }
        status { startedAt finishedAt phase }
      }
    }
  "#;

const GET_JOB: &str = r#"
    query getJob($jobId: ID!) {
      getJob(jobId: $jobId) {
        id
        slug
        name
        laneId
        hash
        simulation
        user { username displayName }
        status { startedAt finishedAt phase }
        ciGraph
        ciComponentGraph
      }
    }
  "#;

const GET_JOB_BY_SLUG: &str = r#"
    query getJobBySlug($slug: ID!) {
      getJob(slug: $slug) {
        id
        slug
        name
        laneId
        hash
        simulation
        user { username displayName }
        status { startedAt finishedAt phase }
        ciGraph
        ciComponentGraph
      }
    }
  "#;

/// GET_JOB_BY_SLUG without the two CI graph blobs, which the simulate flow never reads (a simulation's
/// dependents fan-out makes them unbounded, and the lookup can run three times)
const GET_JOB_BY_SLUG_MINIMAL: &str = r#"
    query getJobBySlug($slug: ID!) {
      getJob(slug: $slug) {
        id
        slug
        name
        laneId
        simulation
        status { startedAt finishedAt phase }
      }
    }
  "#;

const GET_COMPONENT_BUILD_SUMMARY: &str = r#"
    query getComponentBuildSummary($jobId: ID!, $componentId: String!) {
      getComponentBuildSummary(jobId: $jobId, componentId: $componentId) {
        id
        name
        tasks {
          name
          description
          startTime
          status { status warnings }
        }
      }
    }
  "#;

const RETRY_JOB: &str = r#"
    mutation retryJob($jobId: ID!) {
      retryJob(jobId: $jobId) {
        id
        slug
        name
        laneId
        status { startedAt finishedAt phase }
      }
    }
  "#;

const STOP_JOB: &str = r#"
    mutation stopJob($jobId: ID!) {
      stopJob(jobId: $jobId) {
        id
        slug
        name
        laneId
        status { startedAt finishedAt phase }
      }
    }
  "#;

const SIMULATE_LANE: &str = r#"
    mutation simulateLane($laneId: String, $options: SimulateLaneOptions) {
      simulateLane(laneId: $laneId, options: $options) {
        id
        slug
        name
        laneId
        simulation
        status { startedAt finishedAt phase }
      }
    }
  "#;

/// How many times a Ripple CI read is tried when it fails in transit (`Client::gql`).
const READ_TRIES: u32 = 5;

/// How long a read's retries may take in all, from its first try: past it, the last failure stands.
const READ_RETRY_BUDGET: Duration = Duration::from_secs(20);

/// How long one Ripple CI read may take, answer included (the client's own timeout, two minutes, is for mutations):
/// a hung server costs this much, not more.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// One read's timeout: `READ_TIMEOUT`, or the time left to the caller's deadline when that's sooner (a second at
/// least: a read past it still gets its answer or fails quickly).
fn read_timeout(deadline: Option<Instant>) -> Duration {
    let left = deadline.map_or(READ_TIMEOUT, |d| {
        d.saturating_duration_since(Instant::now())
    });
    left.min(READ_TIMEOUT).max(Duration::from_secs(1))
}

/// The first wait before a failed read is tried again (doubled after each): 1s, else `BITX_RIPPLE_RETRY_MS` (tests).
fn read_retry_wait() -> Duration {
    Duration::from_millis(
        std::env::var("BITX_RIPPLE_RETRY_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1000),
    )
}

/// A request to bit.cloud's API that got no answer (`graphql`): its message, and whether asking again may get one.
#[derive(Debug)]
struct RequestFailed {
    msg: String,
    retry: bool,
}
impl std::fmt::Display for RequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for RequestFailed {}

/// Whether a request that got no answer may get one asked again: a connection broken on the way (reset, closed
/// early, a garbled response). Not a timeout - the client's is two minutes, asked again it would only multiply - nor
/// a connection refused outright (no DNS, no route, refused, not permitted: as for a scope lookup, a second later it's
/// refused the same way, and an offline command must fail at once).
fn retryable_transport(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::*;
    match e {
        ureq::Error::Timeout(_) | ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            false
        }
        ureq::Error::Io(io) => !matches!(
            io.kind(),
            TimedOut
                | ConnectionRefused
                | HostUnreachable
                | NetworkUnreachable
                | AddrNotAvailable
                | NetworkDown
                | PermissionDenied
        ),
        _ => true,
    }
}

/// Whether a failed Ripple CI read (`graphql`'s error) may answer when asked again: a connection broken on the way
/// (`retryable_transport`), a 5xx or 408/429, an answer that isn't JSON. Not an answer from the API (its errors, a
/// 4xx: access denied, not found), which says the same when asked again.
fn transient_read_error(e: &anyhow::Error) -> bool {
    if let Some(f) = e.downcast_ref::<RequestFailed>() {
        return f.retry;
    }
    let l = format!("{e:#}").to_ascii_lowercase();
    if l.contains("returned invalid json") {
        return true;
    }
    match l.find("returned http ") {
        Some(i) => {
            let status: u16 = l[i + "returned http ".len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            status >= 500 || status == 408 || status == 429
        }
        None => false,
    }
}

/// How many times a simulation's persisted job is looked up, and the first backoff (doubled each time)
const JOB_LOOKUP_ATTEMPTS: u32 = 3;
const JOB_LOOKUP_DELAY_MS: u64 = 200;
/// A build log stream ends after this long without data (SSE connections may stay open), or at the hard cap
const LOG_IDLE: Duration = Duration::from_secs(3);
const LOG_HARD_CAP: Duration = Duration::from_secs(30);
/// The least a log is given past the caller's deadline (a job read at its very end still gets its errors).
const LOG_MIN: Duration = Duration::from_secs(5);

/// The phases `retry` accepts, and `stop`'s
pub const RETRYABLE: PhaseCheck = PhaseCheck {
    allowed: &["FAILURE", "FAILED"],
    verb: "retry",
};
pub const STOPPABLE: PhaseCheck = PhaseCheck {
    allowed: &["RUNNING", "IN_PROGRESS", "PROCESSING"],
    verb: "stop",
};

/// The phases a job may be in for an action, and the action's verb (for the refusal)
#[derive(Debug, Clone, Copy)]
pub struct PhaseCheck {
    pub allowed: &'static [&'static str],
    pub verb: &'static str,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JobUser {
    pub username: Option<String>,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JobStatus {
    #[serde(rename = "startedAt")]
    pub started_at: Option<String>,
    #[serde(rename = "finishedAt")]
    pub finished_at: Option<String>,
    pub phase: Option<String>,
}

/// A Ripple CI job as bit.cloud returned it. It serializes back to exactly the server's JSON (`raw`), as
/// legacy's `--json` prints it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RippleJob {
    pub id: Option<String>,
    /// the url-safe id bit.cloud's job page resolves (the page doesn't resolve `id`)
    pub slug: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "laneId")]
    pub lane_id: Option<String>,
    pub simulation: Option<bool>,
    pub user: Option<JobUser>,
    pub status: Option<JobStatus>,
    pub hash: Option<String>,
    /// the job's internal build graph (a JSON string): per container, the components it built and its phase
    #[serde(rename = "ciGraph")]
    pub ci_graph: Option<String>,
    #[serde(skip)]
    pub raw: Value,
}

impl RippleJob {
    fn from_value(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let mut job: RippleJob = serde_json::from_value(v.clone()).unwrap_or_default();
        job.raw = v.clone();
        Some(job)
    }

    pub fn id(&self) -> &str {
        self.id.as_deref().unwrap_or_default()
    }

    pub fn phase(&self) -> Option<&str> {
        self.status.as_ref()?.phase.as_deref()
    }

    pub fn started_at(&self) -> Option<&str> {
        self.status.as_ref()?.started_at.as_deref()
    }

    pub fn finished_at(&self) -> Option<&str> {
        self.status.as_ref()?.finished_at.as_deref()
    }

    /// Done building: succeeded, failed or stopped (what `wait_for_job` waits for)
    pub fn is_finished(&self) -> bool {
        let p = self.phase().map(str::to_uppercase);
        is_failed_phase(p.as_deref())
            || is_success_phase(p.as_deref())
            || matches!(p.as_deref(), Some("STOPPED"))
    }
}

impl Serialize for RippleJob {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.raw.serialize(s)
    }
}

/// One container of a job's CI graph: the components it built and how it went
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CiGraphNode {
    pub component_ids: Vec<String>,
    /// the component ids with the versions built in the job
    pub versioned_ids: Vec<String>,
    pub container_name: String,
    pub phase: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BuildTaskStatus {
    pub status: Option<String>,
    pub warnings: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BuildTask {
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "startTime")]
    pub start_time: Option<String>,
    pub status: Option<BuildTaskStatus>,
}

/// A component's build tasks in a job (`getComponentBuildSummary`); serializes to the server's JSON
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ComponentBuildSummary {
    pub id: Option<String>,
    pub name: Option<String>,
    pub tasks: Option<Vec<BuildTask>>,
    #[serde(skip)]
    pub raw: Value,
}

impl Serialize for ComponentBuildSummary {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.raw.serialize(s)
    }
}

/// Where a simulation searches for the lane components' dependents. Empty lists are left out of the request.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulateNetwork {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_scope_ids: Option<Vec<String>>,
}

impl SimulateNetwork {
    /// The network as the mutation sends it: only the non-empty filters
    fn request_value(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in [
            ("scopeIds", &self.scope_ids),
            ("ownerIds", &self.owner_ids),
            ("excludeScopeIds", &self.exclude_scope_ids),
        ] {
            if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
                m.insert(k.into(), json!(v));
            }
        }
        Value::Object(m)
    }

    /// "scopes a, b; owners c; excluding scopes d"
    pub fn describe(&self) -> String {
        let part = |label: &str, v: &Option<Vec<String>>| {
            v.as_ref()
                .filter(|v| !v.is_empty())
                .map(|v| format!("{label} {}", v.join(", ")))
        };
        [
            part("scopes", &self.scope_ids),
            part("owners", &self.owner_ids),
            part("excluding scopes", &self.exclude_scope_ids),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("; ")
    }
}

/// The server-side filters of `listJobs` (`FilterOptions`)
#[derive(Debug, Clone, Default, Serialize)]
pub struct JobFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owners: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// `<scope>/last-export.json`, written by export: the Ripple jobs (slugs) bit.cloud started for this
/// workspace's last export. Serializes to the file's JSON.
#[derive(Debug, Clone)]
pub struct LastExport {
    pub timestamp: String,
    pub ripple_jobs: Vec<String>,
    /// `scope/name`, `None` for main
    pub lane: Option<String>,
    pub raw: Value,
}

impl LastExport {
    /// The file when it's valid (legacy's isValidLastExport; a `"lane": null`, as bitx writes on main, is main)
    pub fn read(scope_path: &Path) -> Option<Self> {
        let raw: Value =
            serde_json::from_slice(&std::fs::read(scope_path.join("last-export.json")).ok()?)
                .ok()?;
        let timestamp = raw["timestamp"].as_str()?.to_string();
        let non_empty_strings = |v: &Value| -> Option<Vec<String>> {
            v.as_array()?
                .iter()
                .map(|s| s.as_str().filter(|s| !s.is_empty()).map(String::from))
                .collect()
        };
        let ripple_jobs = non_empty_strings(&raw["rippleJobs"])?;
        non_empty_strings(&raw["exportedComponents"])?;
        let lane = match &raw["lane"] {
            Value::Null => None,
            l => {
                let (scope, name) = (
                    l["scope"].as_str().filter(|s| !s.is_empty())?,
                    l["name"].as_str().filter(|s| !s.is_empty())?,
                );
                Some(format!("{scope}/{name}"))
            }
        };
        Some(Self {
            timestamp,
            ripple_jobs,
            lane,
            raw,
        })
    }
}

impl Serialize for LastExport {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.raw.serialize(s)
    }
}

/// What ripple reads from the workspace it runs in (none of it when it runs outside one)
#[derive(Debug, Clone, Default)]
pub struct WorkspaceContext {
    /// the checked-out lane, `scope/name` (`None` on main)
    pub current_lane: Option<String>,
    /// the checked-out lane's `.bitmap` says it was never exported
    pub lane_never_exported: bool,
    pub default_scope: Option<String>,
    pub scope_path: Option<PathBuf>,
}

impl WorkspaceContext {
    pub fn detect(cwd: &Path) -> Self {
        let Ok(ws) = crate::workspace::Workspace::find(cwd) else {
            return Self::default();
        };
        let bitmap = ws.bitmap().ok();
        let lane = bitmap.as_ref().and_then(|b| b.lane.clone());
        Self {
            current_lane: bitmap
                .as_ref()
                .and_then(|b| b.lane_id())
                .filter(|l| l.rsplit('/').next() != Some("main")),
            lane_never_exported: lane.is_some_and(|l| l["exported"] == false),
            default_scope: ws.default_scope().ok().flatten(),
            scope_path: Some(ws.scope_path),
        }
    }

    /// The owner of the workspace's defaultScope (`org` of `org.scope`)
    pub fn default_owner(&self) -> Option<String> {
        let ds = self.default_scope.as_deref()?;
        ds.contains('.')
            .then(|| ds.split('.').next().unwrap_or_default().to_string())
    }

    pub fn last_export(&self) -> Option<LastExport> {
        LastExport::read(self.scope_path.as_deref()?)
    }
}

/// How a job was found
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum JobSource {
    #[serde(rename = "arg")]
    Arg,
    #[serde(rename = "lane")]
    Lane,
    #[serde(rename = "last-export")]
    LastExport,
}

/// A job resolved from an argument, a lane or the last export (legacy resolveJobId)
#[derive(Debug, Clone)]
pub struct ResolvedJob {
    pub id: String,
    pub source: JobSource,
    pub last_export: Option<LastExport>,
    /// the full job, when resolving fetched it (from the last export)
    pub job: Option<RippleJob>,
}

/// Either a job, or the message telling the user why there's none
pub type Resolution = std::result::Result<ResolvedJob, String>;

/// The job `ripple errors` reports on, and how it was found
#[derive(Debug, Clone, Default)]
pub struct JobLookup {
    pub job: Option<RippleJob>,
    pub source: Option<JobSource>,
    pub last_export: Option<LastExport>,
    pub error: Option<String>,
}

/// A failed container of a job and its build log (`None`: not available)
#[derive(Debug, Clone)]
pub struct FailedContainer {
    pub container_name: String,
    pub component_ids: Vec<String>,
    pub log: Option<Vec<String>>,
}

impl FailedContainer {
    /// The log lines to show: the error section (`full`: all of it), without colors, stack frames and blank
    /// lines (frames stay with `full`). Empty when the log has none.
    pub fn error_lines(&self, full: bool) -> Vec<String> {
        let Some(log) = &self.log else { return vec![] };
        let lines = if full {
            log.clone()
        } else {
            extract_errors_from_log(log)
        };
        lines
            .iter()
            .map(|m| strip_ansi(m))
            .filter(|clean| full || !is_stack_frame(clean))
            .filter(|clean| !clean.is_empty())
            .collect()
    }

    /// The error section's lines per failed task: [`error_lines`](Self::error_lines) split at the build pipeline's
    /// `Failed task N: "<task>"` headers (see [`split_by_task`]). Empty without a log.
    pub fn task_errors(&self) -> Vec<TaskErrors> {
        split_by_task(&self.error_lines(false))
    }

    /// Why the container failed when its build log has no error in it (`None`: the log has one, or there's
    /// no log): the build succeeded and was signed but the container still failed, or the log just stops mid-step
    /// (the container was stopped - out of memory, a timeout). The last step logged goes with it.
    pub fn uncaptured_failure(&self) -> Option<UncapturedFailure> {
        let log = self.log.as_ref()?;
        let clean: Vec<String> = log
            .iter()
            .map(|m| strip_ansi(m))
            .filter(|l| !l.trim().is_empty())
            .collect();
        if clean.iter().any(|l| has_error_marker(l)) {
            return None;
        }
        let signed_succeeded = clean
            .iter()
            .any(|l| l.contains("signed with build-status \"succeed\""));
        let last_step = clean
            .iter()
            .rev()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_string();
        Some(UncapturedFailure {
            signed_succeeded,
            last_step,
        })
    }
}

/// A failed container whose log has no error (see [`FailedContainer::uncaptured_failure`])
#[derive(Debug, Clone, PartialEq)]
pub struct UncapturedFailure {
    pub signed_succeeded: bool,
    pub last_step: String,
}

impl UncapturedFailure {
    /// The failure said plainly, instead of a log tail that reads like a passing build.
    pub fn reason(&self) -> &'static str {
        if self.signed_succeeded {
            "The build succeeded and was signed, but Ripple CI marked the container failed afterwards; the cause isn't in the build log."
        } else {
            "No error in the build log: it stops mid-step, so the container was likely stopped (out of memory, a timeout); the cause wasn't captured."
        }
    }
}

/// One failed task's lines of a build log's error section (`task`: None when the log names no task).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskErrors {
    pub task: Option<String>,
    pub lines: Vec<String>,
}

/// Error lines grouped by the build pipeline's `Failed task N: "<task>"` headers (legacy's build error, as
/// `local_build` writes it too). When there are tasks, whatever comes before the first one goes - the preamble
/// (`The following errors were found ...`), and the progress an earlier error-looking line pulled into the error
/// section - and so does the closing `Found N errors in M components`: noise never pushes the tasks' errors past a
/// report's caps. Lines without any header are one group without a task.
pub fn split_by_task(lines: &[String]) -> Vec<TaskErrors> {
    let mut out: Vec<TaskErrors> = Vec::new();
    for l in lines {
        match failed_task_header(l) {
            Some(task) => out.push(TaskErrors {
                task: Some(task),
                lines: Vec::new(),
            }),
            None => match out.last_mut() {
                Some(g) => g.lines.push(l.clone()),
                None => out.push(TaskErrors {
                    task: None,
                    lines: vec![l.clone()],
                }),
            },
        }
    }
    if out.iter().any(|g| g.task.is_some()) {
        if out.first().is_some_and(|g| g.task.is_none()) {
            out.remove(0);
        }
        for g in out.iter_mut().filter(|g| g.task.is_some()) {
            g.lines.retain(|l| !is_found_errors_line(l));
        }
    }
    out
}

/// `Failed task 1: "compiler:TypescriptCompile" of env "..."` -> `compiler:TypescriptCompile`
fn failed_task_header(line: &str) -> Option<String> {
    let (n, rest) = line.trim().strip_prefix("Failed task ")?.split_once(':')?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let name = rest.trim().strip_prefix('"')?.split('"').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// `Found 2 errors in 1 components`
fn is_found_errors_line(line: &str) -> bool {
    let w: Vec<&str> = line.split_whitespace().collect();
    w.len() == 6
        && w[0] == "Found"
        && w[1].parse::<u64>().is_ok()
        && w[2].starts_with("error")
        && w[3] == "in"
        && w[4].parse::<u64>().is_ok()
        && w[5].starts_with("component")
}

/// A job's build outcome per component: the failed containers with their logs, the components not built yet
/// (blocked), and how many succeeded
#[derive(Debug, Clone)]
pub struct JobBuildReport {
    pub nodes: Vec<CiGraphNode>,
    pub failed: Vec<FailedContainer>,
    pub blocked: Vec<String>,
    pub succeeded: usize,
    pub total: usize,
}

impl JobBuildReport {
    pub fn failed_components(&self) -> Vec<String> {
        self.failed
            .iter()
            .flat_map(|f| f.component_ids.clone())
            .collect()
    }
}

/// The client: bit.cloud's API URL, the user's token, an HTTP agent
pub struct Client {
    agent: crate::platform::HttpAgent,
    api: String,
    token: Option<String>,
    cloud_domain: String,
    /// when the caller stops waiting (`ci --wait-timeout`): a read isn't asked again past it
    deadline: Option<Instant>,
}

impl Client {
    /// From Bit's global config. `BITX_BIT_CLOUD=off` allows only a local API (loopback), for tests.
    pub fn new() -> Result<Self> {
        let cfg = crate::remote::GlobalConfig::load();
        let api = cfg.symphony_url().trim_end_matches('/').to_string();
        if crate::remote::bit_cloud_off() && !is_loopback(&api) {
            bail!("bit.cloud is off (BITX_BIT_CLOUD=off): not sending Ripple CI requests to {api}");
        }
        let agent = crate::platform::http_agent("ripple", |c| {
            c.timeout_global(Some(Duration::from_secs(120)))
                .http_status_as_error(false)
        });
        Ok(Self {
            agent,
            api,
            token: cfg.token(),
            cloud_domain: cfg.cloud_domain(),
            deadline: None,
        })
    }

    /// Reads aren't asked again past `at` (a caller waiting until then, as `ci --wait-timeout`).
    pub fn with_deadline(mut self, at: Instant) -> Self {
        self.deadline = Some(at);
        self
    }

    fn ensure_authenticated(&self) -> Result<&str> {
        self.token
            .as_deref()
            .ok_or_else(|| anyhow!("You are not logged in. Please run \"{BIT} login\" first."))
    }

    /// A Ripple CI GraphQL request: its `data` (null when absent), or the API's errors. A read (a `query`, not a
    /// `mutation`) whose connection broke on the way, or that got a 5xx or a garbled answer, is asked again, waiting
    /// 1s, 2s, 4s, 8s (`READ_TRIES` in all): a CI job waiting for a build mustn't lose track of it over one dropped
    /// connection. Bounded: no retry past `READ_RETRY_BUDGET` from the first try, nor past the caller's deadline. An
    /// answer (an error, a denial), a timeout and a refused connection aren't asked again.
    fn gql(&self, query: &str, variables: Value) -> Result<Value> {
        if !query.trim_start().starts_with("query") {
            // (a mutation keeps the client's timeout, cut at the caller's deadline)
            let timeout = self.deadline.map(|d| {
                d.saturating_duration_since(Instant::now())
                    .max(Duration::from_secs(1))
            });
            return self.graphql_within("Ripple CI", query, variables, timeout);
        }
        let started = Instant::now();
        let mut wait = read_retry_wait();
        let mut tried = 1;
        loop {
            let in_time = |wait: Duration| {
                started.elapsed() + wait <= READ_RETRY_BUDGET
                    && self.deadline.is_none_or(|d| Instant::now() + wait < d)
            };
            match self.graphql_within(
                "Ripple CI",
                query,
                variables.clone(),
                Some(read_timeout(self.deadline)),
            ) {
                Err(e) if tried < READ_TRIES && transient_read_error(&e) && in_time(wait) => {
                    crate::progress::log(&format!("ripple: a read failed (try {tried}/{READ_TRIES}), asking again in {}ms: {e:#}", wait.as_millis()));
                    std::thread::sleep(wait);
                    wait *= 2;
                    tried += 1;
                }
                r => return r,
            }
        }
    }

    /// Whether there's a token to send (`bitx login`, BIT_CLOUD_TOKEN, BIT_CONFIG_USER_TOKEN).
    pub fn logged_in(&self) -> bool {
        self.token.is_some()
    }

    /// bit.cloud's web domain (pages link there).
    pub fn cloud_domain(&self) -> &str {
        &self.cloud_domain
    }

    /// A GraphQL request to bit.cloud's API: its `data` (null when absent), or the API's errors - worded as `label`'s
    /// (Ripple CI, change requests).
    pub(crate) fn graphql(&self, label: &str, query: &str, variables: Value) -> Result<Value> {
        self.graphql_within(label, query, variables, None)
    }

    /// `graphql`, the whole request (connecting, sending, the answer) cut off after `timeout` when given, instead of
    /// the client's own timeout.
    fn graphql_within(
        &self,
        label: &str,
        query: &str,
        variables: Value,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let token = self.ensure_authenticated()?;
        let body = json!({ "query": query, "variables": variables });
        let url = format!("{}/graphql", self.api);
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json");
        if let Some(t) = timeout {
            req = req.config().timeout_global(Some(t)).build();
        }
        let mut resp = crate::device::authorize(req, "POST", &url, &token)
            .send(serde_json::to_string(&body)?)
            .map_err(|e| {
                anyhow::Error::new(RequestFailed {
                    retry: retryable_transport(&e),
                    msg: format!("{label} API request failed: {e}"),
                })
            })?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .read_to_string()
            .unwrap_or_default();
        if !(200..300).contains(&status) {
            bail!("{label} API returned HTTP {status}: {text}");
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("{label} API returned invalid JSON: {e}"))?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            let messages: Vec<&str> = errs
                .iter()
                .map(|e| e["message"].as_str().unwrap_or_default())
                .collect();
            bail!("{label} API error: {}", messages.join(", "));
        }
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    }

    pub fn list_jobs(
        &self,
        filters: &JobFilters,
        limit: usize,
        offset: Option<usize>,
    ) -> Result<Vec<RippleJob>> {
        let data = self.gql(
            LIST_JOBS,
            json!({ "filters": filters, "limit": limit, "offset": offset }),
        )?;
        Ok(data["listJobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(RippleJob::from_value)
            .collect())
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<RippleJob>> {
        Ok(RippleJob::from_value(
            &self.gql(GET_JOB, json!({ "jobId": job_id }))?["getJob"],
        ))
    }

    /// The job of a slug (export reports slugs - `metadata.jobs` - not the ids `get_job` takes)
    pub fn get_job_by_slug(&self, slug: &str) -> Result<Option<RippleJob>> {
        Ok(RippleJob::from_value(
            &self.gql(GET_JOB_BY_SLUG, json!({ "slug": slug }))?["getJob"],
        ))
    }

    /// The job a user named: a job id, a job slug (`<owner>-<scope>-<name>-<hash>`, what bit.cloud's pages and export
    /// show), or a bit.cloud Ripple CI URL (`…/ripple-ci/job/<slug>`). An id goes to getJob(jobId), a URL's slug to
    /// getJob(slug); anything else is asked as an id first, then - not a valid id there, or no such job - as a slug.
    pub fn job_by_ref(&self, arg: &str) -> Result<Option<RippleJob>> {
        match parse_job_ref(arg) {
            JobRef::Id(id) => self.get_job(&id),
            JobRef::Slug(slug) => match self.get_job_by_slug(&slug)? {
                Some(j) => Ok(Some(j)),
                None => self.get_job(&slug).or(Ok(None)),
            },
            JobRef::Either(x) => match self.get_job(&x) {
                Ok(Some(j)) => Ok(Some(j)),
                Ok(None) => self.get_job_by_slug(&x),
                Err(e) if invalid_id_error(&e) => self.get_job_by_slug(&x),
                Err(e) => Err(e),
            },
        }
    }

    /// The latest job of a lane (`scope/name`), optionally in a phase
    pub fn find_latest_job_for_lane(
        &self,
        lane_id: &str,
        phase: Option<&str>,
    ) -> Result<Option<RippleJob>> {
        let filters = JobFilters {
            lanes: Some(vec![lane_id.to_string()]),
            status: phase.map(String::from),
            ..Default::default()
        };
        Ok(self.list_jobs(&filters, 1, None)?.into_iter().next())
    }

    /// The latest job an export started (its `ripple_jobs` slugs, the last one is the latest)
    pub fn find_job_for_export(&self, ripple_jobs: &[String]) -> Result<Option<RippleJob>> {
        match ripple_jobs.last() {
            Some(slug) => self.get_job_by_slug(slug),
            None => Ok(None),
        }
    }

    /// A component's build tasks in `job`. An id without a version (as `ripple log` lists them) gets the version
    /// built in the job, from its CI graph.
    pub fn component_build_summary(
        &self,
        job: &RippleJob,
        component_id: &str,
    ) -> Result<Option<ComponentBuildSummary>> {
        let versioned = versioned_component_id(job, component_id);
        let data = self.gql(
            GET_COMPONENT_BUILD_SUMMARY,
            json!({ "jobId": job.id, "componentId": versioned }),
        )?;
        let raw = &data["getComponentBuildSummary"];
        if !raw.is_object() {
            return Ok(None);
        }
        let mut summary: ComponentBuildSummary =
            serde_json::from_value(raw.clone()).unwrap_or_default();
        summary.raw = raw.clone();
        Ok(Some(summary))
    }

    /// A container's build log (its SSE stream's `message`s), ending after a quiet `LOG_IDLE` or at
    /// `LOG_HARD_CAP` - sooner at the caller's deadline, though never under `LOG_MIN`. Any failure is an empty log,
    /// as legacy has it.
    pub fn container_log(&self, job_id: &str, container: &str) -> Vec<String> {
        let Ok(token) = self.ensure_authenticated() else {
            return vec![];
        };
        let cap = self.deadline.map_or(LOG_HARD_CAP, |d| {
            d.saturating_duration_since(Instant::now())
                .clamp(LOG_MIN, LOG_HARD_CAP)
        });
        let url = format!("{}/ripple-ci/api/job/log/{job_id}/{container}", self.api);
        let agent: crate::platform::HttpAgent = crate::platform::http_agent("ripple", |c| {
            c.timeout_global(Some(cap)).http_status_as_error(false)
        });
        let Ok(resp) = crate::device::authorize(
            agent.get(&url).header("Accept", "text/event-stream"),
            "GET",
            &url,
            &token,
        )
        .call() else {
            return vec![];
        };
        if !resp.status().is_success() {
            return vec![];
        }
        // the stream is read on its own thread, so a quiet connection ends the log without waiting for the cap
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let reader = BufReader::new(resp.into_body().into_reader());
        std::thread::spawn(move || {
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + cap;
        let mut messages = Vec::new();
        loop {
            let wait = LOG_IDLE.min(deadline.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(wait) {
                Ok(line) => {
                    if let Some(m) = line
                        .strip_prefix("data: ")
                        .and_then(|d| serde_json::from_str::<Value>(d).ok())
                        .and_then(|v| sse_message(&v["message"]))
                    {
                        messages.push(m);
                    }
                }
                Err(_) => break,
            }
        }
        messages
    }

    /// The build logs of `containers`, fetched in parallel, in their order
    pub fn container_logs(
        &self,
        job_id: &str,
        containers: &[String],
    ) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = std::thread::scope(|s| {
            let handles: Vec<_> = containers
                .iter()
                .map(|c| (c.clone(), s.spawn(move || self.container_log(job_id, c))))
                .collect();
            handles
                .into_iter()
                .map(|(c, h)| (c, h.join().unwrap_or_default()))
                .collect()
        });
        // one entry per container, like legacy's Map
        let mut seen = std::collections::HashSet::new();
        out.retain(|(c, _)| seen.insert(c.clone()));
        out
    }

    pub fn retry_job(&self, job_id: &str) -> Result<Option<RippleJob>> {
        Ok(RippleJob::from_value(
            &self.gql(RETRY_JOB, json!({ "jobId": job_id }))?["retryJob"],
        ))
    }

    pub fn stop_job(&self, job_id: &str) -> Result<Option<RippleJob>> {
        Ok(RippleJob::from_value(
            &self.gql(STOP_JOB, json!({ "jobId": job_id }))?["stopJob"],
        ))
    }

    /// Start a simulation of a lane: Ripple CI builds the dependents of the lane components (searched in
    /// `network`) against the lane heads, publishing nothing. `options.network` is always sent (the resolver
    /// reads it unconditionally). The mutation answers before the job is persisted (only the slug is set), so
    /// the persisted job is looked up; when it never shows up, the started job is returned as is.
    pub fn simulate_lane(
        &self,
        lane_id: &str,
        network: &SimulateNetwork,
    ) -> Result<Option<RippleJob>> {
        let data = self.gql(
            SIMULATE_LANE,
            json!({ "laneId": lane_id, "options": { "network": network.request_value() } }),
        )?;
        let Some(job) = RippleJob::from_value(&data["simulateLane"]) else {
            return Ok(None);
        };
        if job.id.is_none() {
            if let Some(slug) = job.slug.as_deref() {
                return Ok(Some(self.persisted_job_by_slug(slug).unwrap_or(job)));
            }
        }
        Ok(Some(job))
    }

    /// Look the persisted job up a few times, doubling the delay in between; failed lookups count as "not yet"
    fn persisted_job_by_slug(&self, slug: &str) -> Option<RippleJob> {
        for attempt in 1..=JOB_LOOKUP_ATTEMPTS {
            if let Ok(data) = self.gql(GET_JOB_BY_SLUG_MINIMAL, json!({ "slug": slug })) {
                if let Some(job) = RippleJob::from_value(&data["getJob"]).filter(|j| j.id.is_some())
                {
                    return Some(job);
                }
            }
            if attempt < JOB_LOOKUP_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(
                    JOB_LOOKUP_DELAY_MS * 2u64.pow(attempt - 1),
                ));
            }
        }
        None
    }

    /// Poll `job_id` every `interval` until it finishes (`RippleJob::is_finished`), calling `on_poll` with
    /// each state; fails after `timeout`.
    pub fn wait_for_job(
        &self,
        job_id: &str,
        interval: Duration,
        timeout: Duration,
        mut on_poll: impl FnMut(&RippleJob),
    ) -> Result<RippleJob> {
        let deadline = Instant::now() + timeout;
        loop {
            let job = self
                .get_job(job_id)?
                .ok_or_else(|| anyhow!("Job \"{job_id}\" not found."))?;
            on_poll(&job);
            if job.is_finished() {
                return Ok(job);
            }
            if Instant::now() + interval > deadline {
                bail!(
                    "Ripple CI job \"{job_id}\" didn't finish within {}s (it's {})",
                    timeout.as_secs(),
                    job.phase().unwrap_or("unknown")
                );
            }
            std::thread::sleep(interval);
        }
    }

    /// The job to act on: `job_id`, else the workspace's last export when it was to the target lane (or both
    /// are main) - it's this user's - else the latest job of the lane (`lane`, else the current one). With
    /// `check`, a job found that way must be in one of its phases.
    pub fn resolve_job_id(
        &self,
        ctx: &WorkspaceContext,
        job_id: Option<&str>,
        lane: Option<&str>,
        check: Option<PhaseCheck>,
    ) -> Result<Resolution> {
        if let Some(arg) = job_id {
            // (a job id as given; a slug or a URL by its job's id - retry and stop take only ids)
            if let JobRef::Id(id) = parse_job_ref(arg) {
                return Ok(Ok(ResolvedJob {
                    id,
                    source: JobSource::Arg,
                    last_export: None,
                    job: None,
                }));
            }
            return Ok(Ok(match self.job_by_ref(arg)? {
                Some(job) if job.id.as_deref().is_some_and(|i| !i.is_empty()) => ResolvedJob {
                    id: job.id().to_string(),
                    source: JobSource::Arg,
                    last_export: None,
                    job: Some(job),
                },
                _ => ResolvedJob {
                    id: job_ref_text(arg),
                    source: JobSource::Arg,
                    last_export: None,
                    job: None,
                },
            }));
        }
        let lane_id = lane.map(String::from).or_else(|| ctx.current_lane.clone());
        let last_export = ctx.last_export();
        if let Some(last) = last_export.filter(|l| !l.ripple_jobs.is_empty() && l.lane == lane_id) {
            let slug = last.ripple_jobs.last().cloned().unwrap_or_default();
            let Some(job) = self.get_job_by_slug(&slug)? else {
                return Ok(Err(format!(
                    "Could not find Ripple CI job for your last export \"{slug}\"."
                )));
            };
            if let Some(e) = phase_error(&job, check, "Last export job") {
                return Ok(Err(e));
            }
            return Ok(Ok(ResolvedJob {
                id: job.id().to_string(),
                source: JobSource::LastExport,
                last_export: Some(last),
                job: Some(job),
            }));
        }
        if let Some(lane_id) = lane_id {
            let Some(found) = self.find_latest_job_for_lane(&lane_id, None)? else {
                return Ok(Err(format!(
                    "No Ripple CI job found for lane \"{lane_id}\"."
                )));
            };
            if let Some(e) =
                phase_error(&found, check, &format!("Latest job for lane \"{lane_id}\""))
            {
                return Ok(Err(e));
            }
            return Ok(Ok(ResolvedJob {
                id: found.id().to_string(),
                source: JobSource::Lane,
                last_export: None,
                job: None,
            }));
        }
        Ok(Err("Could not find a Ripple CI job. Provide a job ID, use --lane, or run from a workspace with a recent export.".into()))
    }

    /// The full job `ripple log` shows (`resolve_job_id`, then the job fetched when resolving didn't)
    pub fn resolve_full_job(
        &self,
        ctx: &WorkspaceContext,
        job_id: Option<&str>,
        lane: Option<&str>,
    ) -> Result<JobLookup> {
        match self.resolve_job_id(ctx, job_id, lane, None)? {
            Err(error) => Ok(JobLookup {
                error: Some(error),
                ..Default::default()
            }),
            Ok(r) => {
                let job = match r.job {
                    Some(j) => Some(j),
                    None => self.get_job(&r.id)?,
                };
                Ok(JobLookup {
                    job,
                    source: Some(r.source),
                    last_export: r.last_export,
                    error: None,
                })
            }
        }
    }

    /// The full job `ripple errors` reports on (legacy's own lookup there: the lane's latest job is re-fetched
    /// in full; a missing lane job has no message, the caller words it)
    pub fn errors_job(
        &self,
        ctx: &WorkspaceContext,
        job_id: Option<&str>,
        lane: Option<&str>,
    ) -> Result<JobLookup> {
        if let Some(arg) = job_id {
            return Ok(JobLookup {
                job: self.job_by_ref(arg)?,
                source: Some(JobSource::Arg),
                ..Default::default()
            });
        }
        let lane_id = lane.map(String::from).or_else(|| ctx.current_lane.clone());
        if let Some(last) = ctx
            .last_export()
            .filter(|l| !l.ripple_jobs.is_empty() && l.lane == lane_id)
        {
            let slug = last.ripple_jobs.last().cloned().unwrap_or_default();
            let job = self.get_job_by_slug(&slug)?;
            let error = job
                .is_none()
                .then(|| format!("Could not find Ripple CI job for your last export \"{slug}\"."));
            return Ok(JobLookup {
                job,
                source: Some(JobSource::LastExport),
                last_export: Some(last),
                error,
            });
        }
        if let Some(lane_id) = lane_id {
            let job = match self.find_latest_job_for_lane(&lane_id, None)? {
                Some(found) => self.get_job(found.id())?,
                None => None,
            };
            return Ok(JobLookup {
                job,
                source: Some(JobSource::Lane),
                ..Default::default()
            });
        }
        Ok(JobLookup::default())
    }

    /// `job`'s outcome per component, with the failed containers' logs
    pub fn build_report(&self, job: &RippleJob) -> JobBuildReport {
        let nodes = ci_graph_nodes(job);
        let failed_nodes: Vec<&CiGraphNode> = nodes
            .iter()
            .filter(|n| is_failed_phase(Some(&n.phase)))
            .collect();
        let names: Vec<String> = failed_nodes
            .iter()
            .map(|n| n.container_name.clone())
            .collect();
        let logs = if names.is_empty() {
            vec![]
        } else {
            self.container_logs(job.id(), &names)
        };
        let failed = failed_nodes
            .iter()
            .map(|n| FailedContainer {
                container_name: n.container_name.clone(),
                component_ids: n.component_ids.clone(),
                log: logs
                    .iter()
                    .find(|(c, _)| *c == n.container_name)
                    .map(|(_, l)| l.clone())
                    .filter(|l| !l.is_empty()),
            })
            .collect();
        let blocked = nodes
            .iter()
            .filter(|n| !is_failed_phase(Some(&n.phase)) && !is_success_phase(Some(&n.phase)))
            .flat_map(|n| n.component_ids.clone())
            .collect();
        let succeeded = nodes
            .iter()
            .filter(|n| is_success_phase(Some(&n.phase)))
            .map(|n| n.component_ids.len())
            .sum();
        let total = nodes.iter().map(|n| n.component_ids.len()).sum();
        JobBuildReport {
            nodes,
            failed,
            blocked,
            succeeded,
            total,
        }
    }

    /// The job's page on bit.cloud: by slug (the page doesn't resolve ids), under the lane when it has one
    pub fn job_url(&self, job: &RippleJob) -> String {
        job_url(&self.cloud_domain, job)
    }
}

/// How a job was named on the command line ([`Client::job_by_ref`]).
#[derive(Debug, PartialEq, Eq)]
enum JobRef {
    /// a UUID: a job id
    Id(String),
    /// from a Ripple CI URL: its slug (or an id, for a job without one)
    Slug(String),
    /// a slug, or an id that isn't a UUID
    Either(String),
}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// A Ripple CI URL's job segment (`…/ripple-ci/job/<segment>`, its query and fragment off), else `arg` as given.
fn job_ref_text(arg: &str) -> String {
    let arg = arg.trim();
    if arg.starts_with("http://") || arg.starts_with("https://") {
        let path = arg
            .split(['?', '#'])
            .next()
            .unwrap_or(arg)
            .trim_end_matches('/');
        if let Some((_, rest)) = path.rsplit_once("/job/") {
            if let Some(seg) = rest.split('/').next().filter(|s| !s.is_empty()) {
                return seg.to_string();
            }
        }
    }
    arg.to_string()
}

fn parse_job_ref(arg: &str) -> JobRef {
    let text = job_ref_text(arg);
    if is_uuid(&text) {
        JobRef::Id(text)
    } else if text != arg.trim() {
        JobRef::Slug(text)
    } else {
        JobRef::Either(text)
    }
}

/// The API's answer to getJob(jobId) with something that isn't a job id ("JobId is not valid") - only that one: an
/// invalid token or any other error is the answer itself.
fn invalid_id_error(e: &anyhow::Error) -> bool {
    format!("{e:#}")
        .to_lowercase()
        .contains("jobid is not valid")
}

/// The URL `Client::job_url` gives, for a cloud domain
pub fn job_url(cloud_domain: &str, job: &RippleJob) -> String {
    let segment = job
        .slug
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(job.id());
    if let Some((scope, lane)) = job.lane_id.as_deref().and_then(|l| l.split_once('/')) {
        if !scope.is_empty() && !lane.is_empty() {
            return format!(
                "https://{cloud_domain}/{}/~lane/{lane}/~ripple-ci/job/{segment}",
                scope.replace('.', "/")
            );
        }
    }
    format!("https://{cloud_domain}/ripple-ci/job/{segment}")
}

pub fn is_loopback(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?'])
        .next()
        .unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if host.starts_with('[') {
        host.split(']').next().map(|h| &h[1..]).unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or_default()
    };
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// An SSE event's `message` as a log line (a non-string message, as JS would print it)
fn sse_message(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// The refusal when `job` isn't in one of `check`'s phases
fn phase_error(job: &RippleJob, check: Option<PhaseCheck>, label: &str) -> Option<String> {
    let check = check?;
    let phase = job.phase().map(str::to_uppercase).unwrap_or_default();
    if check.allowed.contains(&phase.as_str()) {
        return None;
    }
    Some(format!(
        "{label} is {} ({}), cannot {}. Provide a specific job ID.",
        job.phase().filter(|p| !p.is_empty()).unwrap_or("unknown"),
        job.id(),
        check.verb
    ))
}

pub fn is_failed_phase(phase: Option<&str>) -> bool {
    matches!(
        phase.map(str::to_uppercase).as_deref(),
        Some("FAILURE" | "FAILED")
    )
}

pub fn is_success_phase(phase: Option<&str>) -> bool {
    phase.is_some_and(|p| p.eq_ignore_ascii_case("SUCCESS"))
}

/// `scope/name@version` → `scope/name`
pub fn strip_component_version(id: &str) -> &str {
    match id.find('@') {
        Some(i) if i > 0 => &id[..i],
        _ => id,
    }
}

/// The id with the version built in `job` when it has none (from the job's CI graph), else as given
fn versioned_component_id(job: &RippleJob, component_id: &str) -> String {
    if strip_component_version(component_id) != component_id {
        return component_id.to_string();
    }
    ci_graph_nodes(job)
        .into_iter()
        .flat_map(|n| n.versioned_ids)
        .find(|id| strip_component_version(id) == component_id)
        .unwrap_or_else(|| component_id.to_string())
}

/// The containers of a job's CI graph (`ciGraph`, the job's own build results): empty when it has none or
/// it doesn't parse
pub fn ci_graph_nodes(job: &RippleJob) -> Vec<CiGraphNode> {
    let Some(graph) = job
        .ci_graph
        .as_deref()
        .and_then(|g| serde_json::from_str::<Value>(g).ok())
    else {
        return vec![];
    };
    let Some(nodes) = graph["nodes"].as_array() else {
        return vec![];
    };
    let mut out = Vec::new();
    for node in nodes {
        let attr = match &node["attr"] {
            Value::String(s) => match serde_json::from_str::<Value>(s) {
                Ok(v) => v,
                Err(_) => return vec![],
            },
            v => v.clone(),
        };
        let versioned_ids: Vec<String> = attr["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_str().map(String::from))
            .collect();
        let non_empty = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(String::from);
        out.push(CiGraphNode {
            component_ids: versioned_ids
                .iter()
                .map(|i| strip_component_version(i).to_string())
                .collect(),
            container_name: non_empty(&attr["status"]["name"])
                .or_else(|| non_empty(&node["id"]))
                .unwrap_or_default(),
            phase: non_empty(&attr["status"]["phase"]).unwrap_or_else(|| "UNKNOWN".into()),
            versioned_ids,
        });
    }
    out
}

/// The error section of a build log: from the earliest line with an error marker to the end, without the build
/// pipeline's success and progress lines in it (`✔ … Succeeded`, `- (3/12) [Tester: …]`, `⚠ … skipped`), else the
/// last 30 lines. The named-Error marker is case-sensitive and needs a word start, so a serialized `isUserError:
/// true` at the end of a log doesn't cut off the real error above it.
pub fn extract_errors_from_log(messages: &[String]) -> Vec<String> {
    if let Some(start) = messages
        .iter()
        .position(|m| has_error_marker(&strip_ansi(m)))
    {
        return messages[start..]
            .iter()
            .filter(|m| !is_progress_line(&strip_ansi(m)))
            .cloned()
            .collect();
    }
    messages[messages.len().saturating_sub(30)..].to_vec()
}

/// A build pipeline line that reports success or progress, not an error: `✔ …`, `- (3/12) [Task]`, `⚠ … skipped`,
/// `… Succeeded`. A line with an error marker is never one.
fn is_progress_line(line: &str) -> bool {
    let t = line.trim();
    if has_error_marker(t) {
        return false;
    }
    let step = |s: &str| {
        let s = s.trim_start();
        let Some(rest) = s.strip_prefix('(') else {
            return false;
        };
        let Some((n, rest)) = rest.split_once(')') else {
            return false;
        };
        n.split_once('/').is_some_and(|(a, b)| {
            !a.is_empty() && !b.is_empty() && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit())
        }) && rest.trim_start().starts_with('[')
    };
    let lower = t.to_ascii_lowercase();
    t.starts_with('✔')
        || t.starts_with('✓')
        || t.strip_prefix('-').is_some_and(step)
        || step(t)
        || (t.starts_with('⚠') && lower.contains("skipped"))
        || lower.ends_with("succeeded")
        || lower.ends_with("succeeded.")
}

fn has_error_marker(line: &str) -> bool {
    let lower = line.to_lowercase();
    const PHRASES: [&str; 5] = [
        "errors were found",
        "failed task",
        "threw an error",
        "responded with the following error",
        "unable to find object",
    ];
    PHRASES.iter().any(|p| lower.contains(p))
        || word_starts_with(&lower, "error:", false)
        || word_starts_with(&lower, "fail", true)
        || has_named_error(line)
        || has_tsc_error(&lower)
}

/// TypeScript's `error TS2322:` (tsc prints no `error:`)
fn has_tsc_error(lower: &str) -> bool {
    let b = lower.as_bytes();
    lower.match_indices("error ts").any(|(i, m)| {
        let digits = b[i + m.len()..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        (i == 0 || !is_word_byte(b[i - 1]))
            && digits > 0
            && b.get(i + m.len() + digits) == Some(&b':')
    })
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `\b<needle>` (and `\b` after it when `end_boundary`) in an ASCII-lowercased line
fn word_starts_with(line: &str, needle: &str, end_boundary: bool) -> bool {
    let b = line.as_bytes();
    line.match_indices(needle).any(|(i, _)| {
        let start_ok = i == 0 || !is_word_byte(b[i - 1]);
        let end = i + needle.len();
        start_ok && (!end_boundary || end >= b.len() || !is_word_byte(b[end]))
    })
}

/// `(^|\s)[A-Z]\w*Error:` - a JS error name (`TypeError:`) at the start of a word
fn has_named_error(line: &str) -> bool {
    let b = line.as_bytes();
    (0..b.len()).any(|t| {
        if !b[t].is_ascii_uppercase() || (t > 0 && !(b[t - 1] as char).is_whitespace()) {
            return false;
        }
        let mut e = t;
        while e < b.len() && is_word_byte(b[e]) {
            e += 1;
        }
        e - t > 5 && b.get(e) == Some(&b':') && line[..e].ends_with("Error")
    })
}

fn is_stack_frame(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.len() < line.len()
        && trimmed.starts_with("at")
        && trimmed[2..].starts_with(char::is_whitespace)
}

/// The text without ANSI escape sequences (CSI and OSC)
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' && c != '\u{9b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some(']') => {
                // OSC: up to BEL or ESC \
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {
                if c == '\u{1b}' {
                    chars.next_if(|c| *c == '[' || *c == '(' || *c == ')');
                }
                while let Some(c) = chars.next() {
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// `simulate`'s flags
#[derive(Debug, Clone, Default)]
pub struct SimulateFlags {
    pub lane: Option<String>,
    pub scopes: Option<String>,
    pub owners: Option<String>,
    pub exclude_scopes: Option<String>,
}

/// What a simulation runs: the lane, the network, and whether the network defaulted to the lane's scope
#[derive(Debug, Clone, PartialEq)]
pub struct SimulationPlan {
    pub lane_id: String,
    pub network: SimulateNetwork,
    /// no --scopes / --owners: the search is the lane's own scope (Ripple CI needs a positive search base)
    pub defaulted_to_lane_scope: bool,
}

/// The lane to simulate (`--lane`, validated, else the current lane, which must have been exported) and
/// where to search for its dependents
pub fn plan_simulation(ctx: &WorkspaceContext, flags: &SimulateFlags) -> Result<SimulationPlan> {
    let (lane_id, is_current) = match flags.lane.as_deref() {
        None => match &ctx.current_lane {
            Some(l) => (l.clone(), true),
            None => bail!(
                "a simulation requires a lane. switch to a lane or pass --lane <scope/lane-name>"
            ),
        },
        Some(lane) => {
            let (scope, name) = parse_lane_id(lane).map_err(|e| {
                anyhow!("invalid --lane \"{lane}\", expected \"scope/lane-name\". {e}")
            })?;
            if name == "main" || lane == "main" {
                bail!("{}", default_lane_error(lane));
            }
            let id = format!("{scope}/{name}");
            let current = ctx.current_lane.as_deref() == Some(id.as_str());
            (id, current)
        }
    };
    if is_current && ctx.lane_never_exported {
        bail!("lane \"{lane_id}\" was never exported. a simulation runs against the lane on bit.cloud, run \"{BIT} export\" first");
    }
    let mut network = SimulateNetwork {
        scope_ids: split_list(flags.scopes.as_deref()),
        owner_ids: split_list(flags.owners.as_deref()),
        exclude_scope_ids: split_list(flags.exclude_scopes.as_deref()),
    };
    let defaulted = network.scope_ids.is_none() && network.owner_ids.is_none();
    if defaulted {
        network.scope_ids = Some(vec![lane_id
            .split('/')
            .next()
            .unwrap_or_default()
            .to_string()]);
    }
    Ok(SimulationPlan {
        lane_id,
        network,
        defaulted_to_lane_scope: defaulted,
    })
}

fn default_lane_error(lane: &str) -> String {
    format!("\"{lane}\" is the default lane. a simulation needs a lane whose changes are tested against their dependents on main")
}

/// Legacy's LaneId.parse: exactly one `/`
fn parse_lane_id(id: &str) -> std::result::Result<(&str, &str), String> {
    if id == "main" {
        return Ok(("", "main"));
    }
    let Some((scope, name)) = id.split_once('/') else {
        return Err(format!(
            "invalid lane-id, \"{id}\" is missing a delimiter \"(/)\""
        ));
    };
    if name.contains('/') {
        return Err(format!(
            "invalid lane-id \"{id}\". a lane id can have only one \"/\""
        ));
    }
    Ok((scope, name))
}

/// A comma-separated flag's items, trimmed, empty ones dropped (`None` when none are left)
fn split_list(value: Option<&str>) -> Option<Vec<String>> {
    let items: Vec<String> = value?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    (!items.is_empty()).then_some(items)
}

/// Milliseconds since the epoch of an ISO-8601 timestamp (`2026-11-07T10:00:00.000Z`, an offset, or none -
/// taken as UTC)
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    // JS `Date.toString()` (`Fri Nov 06 2026 00:02:00 GMT+0200 (Israel Standard Time)`), as some servers return it:
    // rewritten to ISO (`2026-11-06T00:02:00+0200`), which JS's Date parses as well
    if let Some(iso) = js_date_string_to_iso(s) {
        return parse_iso_ms(&iso);
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if s.as_bytes().get(4) != Some(&b'-')
        || s.as_bytes().get(7) != Some(&b'-')
        || !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
    {
        return None;
    }
    let (mut h, mut mi, mut sec, mut ms, mut offset_min) = (0, 0, 0, 0i64, 0i64);
    if s.len() > 10 {
        if !matches!(s.as_bytes()[10], b'T' | b' ') {
            return None;
        }
        h = num(11..13)?;
        mi = num(14..16)?;
        let mut rest = &s[16..];
        if let Some(r) = rest.strip_prefix(':') {
            sec = r.get(0..2)?.parse().ok()?;
            rest = &r[2..];
        }
        if let Some(r) = rest.strip_prefix('.') {
            let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
            ms = format!("{digits:0<3}")[..3].parse().ok()?;
            rest = &r[digits.len()..];
        }
        match rest {
            "" | "Z" | "z" => {}
            tz => {
                let sign = match tz.as_bytes()[0] {
                    b'+' => 1,
                    b'-' => -1,
                    _ => return None,
                };
                let tz = tz[1..].replace(':', "");
                offset_min = sign
                    * (tz.get(0..2)?.parse::<i64>().ok()? * 60
                        + tz.get(2..4).unwrap_or("0").parse::<i64>().ok()?);
            }
        }
    }
    // days from the civil date (Howard Hinnant's algorithm)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400 + h * 3600 + mi * 60 + sec) - offset_min * 60) * 1000 + ms)
}

fn js_date_string_to_iso(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    let (mon, day, year, time, gmt) = (
        parts.get(1)?,
        parts.get(2)?,
        parts.get(3)?,
        parts.get(4)?,
        parts.get(5)?,
    );
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS.iter().position(|x| x == mon)? + 1;
    let offset = gmt.strip_prefix("GMT")?;
    if year.len() != 4 || time.len() != 8 || day.parse::<u32>().is_err() {
        return None;
    }
    Some(format!(
        "{year}-{m:02}-{:0>2}T{time}{}",
        day,
        if offset.is_empty() { "Z" } else { offset }
    ))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// JS `new Date(s).toLocaleString()` in en-US, in the local time zone: `11/7/2026, 3:04:05 PM`
/// (`Invalid Date` when it doesn't parse)
pub fn format_local(s: &str) -> String {
    let Some(ms) = parse_iso_ms(s) else {
        return "Invalid Date".into();
    };
    let (y, mo, d, h, mi, sec) = local_parts(ms.div_euclid(1000));
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{mo}/{d}/{y}, {h12}:{mi:02}:{sec:02} {ampm}")
}

/// `YYYY-MM-DD HH:mm:ss` in the local time zone, from ms since epoch (legacy log's moment format)
pub fn format_local_datetime(ms: i64) -> String {
    let (y, mo, d, h, mi, sec) = local_parts(ms.div_euclid(1000));
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{sec:02}")
}

#[cfg(unix)]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    (
        tm.tm_year as i64 + 1900,
        tm.tm_mon as i64 + 1,
        tm.tm_mday as i64,
        tm.tm_hour as i64,
        tm.tm_min as i64,
        tm.tm_sec as i64,
    )
}

#[cfg(windows)]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_s(&mut tm, &t) } != 0 {
        return utc_parts(secs);
    }
    (
        tm.tm_year as i64 + 1900,
        tm.tm_mon as i64 + 1,
        tm.tm_mday as i64,
        tm.tm_hour as i64,
        tm.tm_min as i64,
        tm.tm_sec as i64,
    )
}

#[cfg(not(any(unix, windows)))]
fn local_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    utc_parts(secs)
}

#[cfg(not(unix))]
fn utc_parts(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let t = secs.rem_euclid(86_400);
    (
        yoe + era * 400 + i64::from(month <= 2),
        month,
        day,
        t / 3600,
        t % 3600 / 60,
        t % 60,
    )
}

/// A job's run time: `42s`, `3m 5s`, `2h 10m` (until now while it runs; `-` without a start)
pub fn format_duration(started_at: Option<&str>, finished_at: Option<&str>) -> String {
    let Some(start) = started_at.and_then(parse_iso_ms) else {
        return "-".into();
    };
    let end = finished_at.and_then(parse_iso_ms).unwrap_or_else(now_ms);
    let ms = end - start;
    if ms < 0 {
        return "-".into();
    }
    let seconds = ms / 1000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m {}s", seconds % 60);
    }
    format!("{}h {}m", minutes / 60, minutes % 60)
}

/// How long ago: `just now`, `2 minutes ago`, `3 days ago`
pub fn format_age(timestamp: &str) -> String {
    let Some(at) = parse_iso_ms(timestamp) else {
        return "just now".into();
    };
    let ms = now_ms() - at;
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    let seconds = ms / 1000;
    if ms < 0 || seconds < 60 {
        return "just now".into();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return plural(minutes, "minute");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return plural(hours, "hour");
    }
    plural(hours / 24, "day")
}

#[cfg(test)]
mod tests {
    //! legacy's ripple.spec.ts, against a local mock of the Ripple CI API
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const LANE_ID: &str = "org.scope/my-lane";

    fn job_json() -> Value {
        json!({ "id": "job-1", "slug": "job-1-slug", "laneId": LANE_ID, "simulation": true, "status": { "phase": "PENDING" } })
    }

    /// A mock API on 127.0.0.1: answers each request with the next queued response (then `fallback`), and
    /// records (path, authorization, body)
    struct Mock {
        url: String,
        requests: Arc<Mutex<Vec<(String, String, Value)>>>,
    }

    fn mock(queued: Vec<Value>, fallback: Value) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(queued)));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (buf.len(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        break (p + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let auth = head
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .starts_with("authorization:")
                            .then(|| l[14..].trim().to_string())
                    })
                    .unwrap_or_default();
                let body: Value = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
                recorded.lock().unwrap().push((path, auth, body));
                let resp = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| fallback.clone())
                    .to_string();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Mock { url, requests }
    }

    fn client(m: &Mock, token: Option<&str>) -> Client {
        Client {
            agent: crate::platform::http_agent("ripple", |c| c.http_status_as_error(false)),
            api: m.url.clone(),
            token: token.map(String::from),
            cloud_domain: "bit.test".into(),
            deadline: None,
        }
    }

    fn reqs(m: &Mock) -> Vec<(String, String, Value)> {
        m.requests.lock().unwrap().clone()
    }

    #[test]
    fn simulate_sends_the_mutation_with_the_lane_and_the_auth_header() {
        let m = mock(vec![], json!({ "data": { "simulateLane": job_json() } }));
        let job = client(&m, Some("test-token"))
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap()
            .unwrap();
        assert_eq!(job.raw, job_json());
        let r = reqs(&m);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "/graphql");
        assert_eq!(r[0].1, "Bearer test-token");
        let q = r[0].2["query"].as_str().unwrap();
        assert!(q.trim_start().starts_with("mutation simulateLane("));
        assert!(q.contains("simulateLane(laneId: $laneId, options: $options)"));
        assert_eq!(r[0].2["variables"]["laneId"], LANE_ID);
    }

    #[test]
    fn simulate_always_sends_options_network_empty_without_filters() {
        let m = mock(vec![], json!({ "data": { "simulateLane": job_json() } }));
        let c = client(&m, Some("t"));
        c.simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap();
        c.simulate_lane(
            LANE_ID,
            &SimulateNetwork {
                scope_ids: None,
                owner_ids: Some(vec![]),
                exclude_scope_ids: None,
            },
        )
        .unwrap();
        let r = reqs(&m);
        assert_eq!(r[0].2["variables"]["options"], json!({ "network": {} }));
        assert_eq!(r[1].2["variables"]["options"], json!({ "network": {} }));
    }

    #[test]
    fn simulate_passes_the_network_filter() {
        let m = mock(vec![], json!({ "data": { "simulateLane": job_json() } }));
        let net = SimulateNetwork {
            scope_ids: Some(vec!["org.a".into()]),
            owner_ids: None,
            exclude_scope_ids: Some(vec!["org.b".into()]),
        };
        client(&m, Some("t")).simulate_lane(LANE_ID, &net).unwrap();
        assert_eq!(
            reqs(&m)[0].2["variables"]["options"],
            json!({ "network": { "scopeIds": ["org.a"], "excludeScopeIds": ["org.b"] } })
        );
    }

    #[test]
    fn simulate_fetches_the_persisted_job_by_slug_when_the_mutation_has_no_id() {
        let started = json!({ "data": { "simulateLane": { "id": null, "slug": "job-1-slug", "status": null } } });
        let m = mock(
            vec![started, json!({ "data": { "getJob": job_json() } })],
            json!({}),
        );
        let job = client(&m, Some("t"))
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap()
            .unwrap();
        assert_eq!(job.raw, job_json());
        let r = reqs(&m);
        assert_eq!(r.len(), 2);
        assert!(r[1].2["query"]
            .as_str()
            .unwrap()
            .contains("getJob(slug: $slug)"));
        assert_eq!(r[1].2["variables"], json!({ "slug": "job-1-slug" }));
    }

    #[test]
    fn simulate_keeps_looking_the_job_up_while_it_is_not_persisted() {
        let started = json!({ "data": { "simulateLane": { "id": null, "slug": "job-1-slug", "status": null } } });
        let m = mock(
            vec![
                started,
                json!({ "data": { "getJob": null } }),
                json!({ "data": { "getJob": job_json() } }),
            ],
            json!({}),
        );
        let job = client(&m, Some("t"))
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap()
            .unwrap();
        assert_eq!(job.raw, job_json());
        assert_eq!(reqs(&m).len(), 3);
    }

    #[test]
    fn simulate_returns_the_started_job_when_it_never_gets_persisted() {
        let started = json!({ "id": null, "slug": "job-1-slug", "status": null });
        let m = mock(
            vec![json!({ "data": { "simulateLane": started } })],
            json!({ "data": { "getJob": null } }),
        );
        let job = client(&m, Some("t"))
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap()
            .unwrap();
        assert_eq!(job.raw, started);
        assert_eq!(reqs(&m).len(), 4, "the mutation + the lookup attempts");
    }

    #[test]
    fn simulate_fails_when_not_logged_in_without_calling_the_api() {
        let m = mock(vec![], json!({}));
        let e = client(&m, None)
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap_err();
        assert!(e.to_string().contains("not logged in"), "{e}");
        assert!(reqs(&m).is_empty());
    }

    #[test]
    fn graphql_errors_surface() {
        let m = mock(
            vec![],
            json!({ "errors": [{ "message": "lane not found" }] }),
        );
        let e = client(&m, Some("t"))
            .simulate_lane(LANE_ID, &SimulateNetwork::default())
            .unwrap_err();
        assert!(e.to_string().contains("lane not found"), "{e}");
    }

    #[test]
    fn only_the_apis_invalid_job_id_answer_falls_back_to_a_slug() {
        assert!(invalid_id_error(&anyhow!(
            "Ripple CI API error: JobId is not valid"
        )));
        assert!(!invalid_id_error(&anyhow!(
            "Ripple CI API error: Invalid token"
        )));
        assert!(!invalid_id_error(&anyhow!(
            "Ripple CI API error: access denied"
        )));
    }

    #[test]
    fn a_job_is_named_by_id_slug_or_url() {
        let uuid = "27c99f01-1b2c-4d3e-8f90-0123456789ab";
        assert_eq!(parse_job_ref(uuid), JobRef::Id(uuid.into()));
        assert_eq!(
            parse_job_ref("cocycles-main-release-ZYGy-M7aL"),
            JobRef::Either("cocycles-main-release-ZYGy-M7aL".into())
        );
        assert_eq!(parse_job_ref("https://bit.cloud/cocycles/slice/~lane/main/~ripple-ci/job/cocycles-main-release-ZYGy-M7aL?tab=log"), JobRef::Slug("cocycles-main-release-ZYGy-M7aL".into()));
        assert_eq!(
            parse_job_ref("https://bit.cloud/ripple-ci/job/x-slug/"),
            JobRef::Slug("x-slug".into())
        );
        assert_eq!(
            parse_job_ref(&format!("https://bit.cloud/ripple-ci/job/{uuid}")),
            JobRef::Id(uuid.into())
        );
    }

    /// a slug the API rejects as a job id ("JobId is not valid") is looked up as a slug; a URL by its slug alone
    #[test]
    fn a_slug_or_url_resolves_through_get_job_by_slug() {
        let slug = "cocycles-main-release-ZYGy-M7aL";
        let job = json!({ "id": "27c99f01-1b2c-4d3e-8f90-0123456789ab", "slug": slug, "status": { "phase": "FAILURE" } });
        let m = mock(
            vec![
                json!({ "errors": [{ "message": "JobId is not valid" }] }),
                json!({ "data": { "getJob": job } }),
            ],
            Value::Null,
        );
        let r = client(&m, Some("t"))
            .resolve_job_id(&ctx(None, false), Some(slug), None, Some(RETRYABLE))
            .unwrap()
            .unwrap();
        assert_eq!(r.id, "27c99f01-1b2c-4d3e-8f90-0123456789ab");
        let reqs = m.requests.lock().unwrap().clone();
        assert_eq!(reqs[1].2["variables"], json!({ "slug": slug }), "{reqs:?}");
        let m = mock(vec![json!({ "data": { "getJob": job } })], Value::Null);
        let found = client(&m, Some("t"))
            .job_by_ref(&format!(
                "https://bit.cloud/cocycles/slice/~lane/main/~ripple-ci/job/{slug}"
            ))
            .unwrap()
            .unwrap();
        assert_eq!(found.id(), "27c99f01-1b2c-4d3e-8f90-0123456789ab");
        let reqs = m.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].2["variables"], json!({ "slug": slug }));
    }

    fn ctx(current: Option<&str>, never_exported: bool) -> WorkspaceContext {
        WorkspaceContext {
            current_lane: current.map(String::from),
            lane_never_exported: never_exported,
            ..Default::default()
        }
    }

    fn flags(
        lane: Option<&str>,
        scopes: Option<&str>,
        owners: Option<&str>,
        exclude: Option<&str>,
    ) -> SimulateFlags {
        SimulateFlags {
            lane: lane.map(String::from),
            scopes: scopes.map(String::from),
            owners: owners.map(String::from),
            exclude_scopes: exclude.map(String::from),
        }
    }

    #[test]
    fn plan_fails_off_a_lane_without_lane_flag() {
        let e = plan_simulation(&ctx(None, false), &SimulateFlags::default()).unwrap_err();
        assert!(e.to_string().contains("requires a lane"));
    }

    #[test]
    fn plan_refuses_a_never_exported_current_lane() {
        let e = plan_simulation(&ctx(Some(LANE_ID), true), &SimulateFlags::default()).unwrap_err();
        assert!(e.to_string().contains("never exported"));
    }

    #[test]
    fn plan_simulates_the_current_lane_in_its_scope_by_default() {
        let p = plan_simulation(&ctx(Some(LANE_ID), false), &SimulateFlags::default()).unwrap();
        assert_eq!(p.lane_id, LANE_ID);
        assert_eq!(
            p.network,
            SimulateNetwork {
                scope_ids: Some(vec!["org.scope".into()]),
                ..Default::default()
            }
        );
        assert!(p.defaulted_to_lane_scope);
    }

    #[test]
    fn plan_does_not_default_the_scope_with_owners() {
        let p = plan_simulation(
            &ctx(Some(LANE_ID), false),
            &flags(None, None, Some("org"), None),
        )
        .unwrap();
        assert_eq!(
            p.network,
            SimulateNetwork {
                owner_ids: Some(vec!["org".into()]),
                ..Default::default()
            }
        );
    }

    #[test]
    fn plan_prefers_lane_flag_without_the_exported_check() {
        let p = plan_simulation(
            &ctx(Some(LANE_ID), true),
            &flags(Some("org.scope/other-lane"), None, None, None),
        )
        .unwrap();
        assert_eq!(p.lane_id, "org.scope/other-lane");
    }

    #[test]
    fn plan_checks_exported_when_lane_flag_names_the_current_lane() {
        let e = plan_simulation(
            &ctx(Some(LANE_ID), true),
            &flags(Some(LANE_ID), None, None, None),
        )
        .unwrap_err();
        assert!(e.to_string().contains("never exported"));
    }

    #[test]
    fn plan_rejects_the_default_lane_and_malformed_ids() {
        let c = ctx(Some(LANE_ID), false);
        assert!(plan_simulation(&c, &flags(Some("main"), None, None, None))
            .unwrap_err()
            .to_string()
            .contains("default lane"));
        assert!(
            plan_simulation(&c, &flags(Some("org.scope/main"), None, None, None))
                .unwrap_err()
                .to_string()
                .contains("default lane")
        );
        assert!(
            plan_simulation(&c, &flags(Some("no-delimiter"), None, None, None))
                .unwrap_err()
                .to_string()
                .contains("invalid --lane")
        );
    }

    #[test]
    fn plan_splits_comma_lists_and_drops_empty_entries() {
        let p = plan_simulation(
            &ctx(Some(LANE_ID), false),
            &flags(None, Some("org.a, org.b,"), Some(""), Some("org.c")),
        )
        .unwrap();
        assert_eq!(
            p.network,
            SimulateNetwork {
                scope_ids: Some(vec!["org.a".into(), "org.b".into()]),
                owner_ids: None,
                exclude_scope_ids: Some(vec!["org.c".into()])
            }
        );
    }

    #[test]
    fn plan_keeps_the_lane_scope_with_only_exclusions() {
        let p = plan_simulation(
            &ctx(Some(LANE_ID), false),
            &flags(None, None, None, Some("org.c")),
        )
        .unwrap();
        assert_eq!(
            p.network,
            SimulateNetwork {
                scope_ids: Some(vec!["org.scope".into()]),
                owner_ids: None,
                exclude_scope_ids: Some(vec!["org.c".into()])
            }
        );
        assert_eq!(
            p.network.describe(),
            "scopes org.scope; excluding scopes org.c"
        );
    }

    fn summary_job() -> RippleJob {
        let ci_graph = json!({ "nodes": [{ "id": "node-1", "attr": json!({ "ids": ["org.scope/comp@abc123"], "status": { "phase": "FAILURE" } }).to_string() }] }).to_string();
        RippleJob::from_value(&json!({ "id": "job-1", "ciGraph": ci_graph })).unwrap()
    }

    fn requested_component(id: &str) -> String {
        let m = mock(
            vec![],
            json!({ "data": { "getComponentBuildSummary": { "id": "x" } } }),
        );
        client(&m, Some("t"))
            .component_build_summary(&summary_job(), id)
            .unwrap();
        reqs(&m)[0].2["variables"]["componentId"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn build_summary_takes_the_version_from_the_job() {
        assert_eq!(
            requested_component("org.scope/comp"),
            "org.scope/comp@abc123"
        );
    }

    #[test]
    fn build_summary_keeps_a_given_version() {
        assert_eq!(
            requested_component("org.scope/comp@def456"),
            "org.scope/comp@def456"
        );
    }

    #[test]
    fn ci_graph_nodes_parse_string_and_object_attrs() {
        let nodes = ci_graph_nodes(&summary_job());
        assert_eq!(
            nodes,
            vec![CiGraphNode {
                component_ids: vec!["org.scope/comp".into()],
                versioned_ids: vec!["org.scope/comp@abc123".into()],
                container_name: "node-1".into(),
                phase: "FAILURE".into()
            }]
        );
        let obj = json!({ "nodes": [{ "id": "n", "attr": { "ids": [], "status": { "name": "c1", "phase": "SUCCESS" } } }] }).to_string();
        let job = RippleJob::from_value(&json!({ "id": "j", "ciGraph": obj })).unwrap();
        assert_eq!(ci_graph_nodes(&job)[0].container_name, "c1");
        assert!(
            ci_graph_nodes(&RippleJob::from_value(&json!({ "ciGraph": "not json" })).unwrap())
                .is_empty()
        );
    }

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_log_without_an_error_is_reported_as_uncaptured() {
        let fc = |log: &[&str]| FailedContainer {
            container_name: "c".into(),
            component_ids: vec!["s/a".into()],
            log: Some(log.iter().map(|l| l.to_string()).collect()),
        };
        let signed = fc(&[
            "  running tasks",
            "the following 1 component(s) were signed with build-status \"succeed\"",
            "s/a@1",
            "",
        ]);
        assert_eq!(
            signed.uncaptured_failure(),
            Some(UncapturedFailure {
                signed_succeeded: true,
                last_step: "s/a@1".into()
            })
        );
        let cut = fc(&[
            "\u{1b}[32m✔\u{1b}[0m (5/11) [Ui: BundleUI] done",
            "  - (6/11) [Application: build_application]",
        ]);
        assert_eq!(
            cut.uncaptured_failure(),
            Some(UncapturedFailure {
                signed_succeeded: false,
                last_step: "- (6/11) [Application: build_application]".into()
            })
        );
        let failed = fc(&[
            "The following errors were found while running the build pipeline",
            "Failed task 1",
        ]);
        assert_eq!(failed.uncaptured_failure(), None);
        assert_eq!(
            FailedContainer {
                log: None,
                ..failed
            }
            .uncaptured_failure(),
            None
        );
    }

    #[test]
    fn error_extraction_starts_at_the_earliest_marker() {
        let log = lines(&[
            "installing",
            "\x1b[31mTypeError: x is undefined\x1b[39m",
            "    at foo (a.js:1)",
            "done",
            "  isUserError: true",
        ]);
        assert_eq!(extract_errors_from_log(&log), log[1..].to_vec());
        // `isUserError:` alone is no marker: the last 30 lines
        let tail = lines(&["a", "  isUserError: true"]);
        assert_eq!(extract_errors_from_log(&tail), tail);
        assert!(has_error_marker("1 failed task"));
        assert!(has_error_marker("Error: boom"));
        assert!(has_error_marker("tests FAIL here"));
        assert!(has_error_marker(
            "index.ts(3,7): error TS2322: Type 'string' is not assignable"
        ));
        assert!(!has_error_marker("no error TS here") && !has_error_marker("terror TS2322: x"));
        assert!(!has_error_marker("failures are listed below"));
        assert!(!has_error_marker("myerror: nope"));
        assert!(!has_error_marker("Errors: none"));
        let long: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
        assert_eq!(extract_errors_from_log(&long).len(), 30);
    }

    #[test]
    fn error_extraction_drops_success_and_progress_lines() {
        let log = lines(&[
            "installing",
            "a.ts(1,1): error TS5097: An import path can only end with a '.ts' extension",
            "\x1b[32m✔\x1b[39m compile typescript components. Succeeded",
            "  - (3/12) [Tester: test] running",
            "(4/12) [Linter: lint]",
            "⚠ (5/12) [Preview: preview] skipped",
            "The following errors were found while running the build pipeline",
            "Failed task 1: \"compiler:TypescriptCompile\" of env \"acme.envs/node\"",
            "component: s/a",
            "    a.ts(1,1): error TS5097: An import path can only end with a '.ts' extension",
        ]);
        let out = extract_errors_from_log(&log);
        assert_eq!(
            out,
            vec![
                log[1].clone(),
                log[6].clone(),
                log[7].clone(),
                log[8].clone(),
                log[9].clone()
            ]
        );
        assert!(!is_progress_line("- (2/3) [Compile] failed: Error: boom"));
        assert!(!is_progress_line("- an item"));
    }

    #[test]
    fn errors_are_split_by_failed_task() {
        let log = lines(&[
            "installing",
            "The following errors were found while running the build pipeline",
            "Failed task 1: \"compiler:TypescriptCompile\" of env \"acme.envs/react\"",
            "component: s/a",
            "a.tsx(3,7): error TS2322: Type 'string' is not assignable to type 'number'.",
            "",
            "Failed task 2: \"teambit.defender/tester:JestTest\"",
            "  ● a › renders",
            "    at Object.<anonymous> (a.spec.tsx:4:3)",
            "Found 2 errors in 1 components",
        ]);
        let f = FailedContainer {
            container_name: "c".into(),
            component_ids: vec!["s/a".into()],
            log: Some(log),
        };
        let groups = f.task_errors();
        assert_eq!(groups.len(), 2, "{groups:?}");
        assert_eq!(
            groups[0],
            TaskErrors {
                task: Some("compiler:TypescriptCompile".into()),
                lines: lines(&[
                    "component: s/a",
                    "a.tsx(3,7): error TS2322: Type 'string' is not assignable to type 'number'."
                ])
            }
        );
        assert_eq!(
            groups[1],
            TaskErrors {
                task: Some("teambit.defender/tester:JestTest".into()),
                lines: lines(&["  ● a › renders"])
            }
        );
        // no task headers: one group, nothing dropped
        assert_eq!(
            split_by_task(&lines(&["Error: boom", "Found 1 errors in 1 components"])),
            vec![TaskErrors {
                task: None,
                lines: lines(&["Error: boom", "Found 1 errors in 1 components"])
            }]
        );
        assert!(split_by_task(&[]).is_empty());
        // an inline tsc line starts the error section early: its progress lines don't push the task's error out
        let mut log = lines(&[
            "installing",
            "index.ts(1,1): error TS2304: Cannot find name 'x'.",
        ]);
        log.extend((0..30).map(|i| format!("  - ({i}/30) [Pkg: pack] done")));
        log.extend(lines(&[
            "Failed task 1: \"compiler:TypescriptCompile\"",
            "a.tsx(3,7): error TS2322: the real one",
        ]));
        let f = FailedContainer {
            container_name: "c".into(),
            component_ids: vec!["s/a".into()],
            log: Some(log),
        };
        assert_eq!(
            f.task_errors(),
            vec![TaskErrors {
                task: Some("compiler:TypescriptCompile".into()),
                lines: lines(&["a.tsx(3,7): error TS2322: the real one"])
            }]
        );
        assert_eq!(failed_task_header("Failed task x: \"y\""), None);
        assert_eq!(
            failed_task_header("  Failed task 12: \"a:b\""),
            Some("a:b".into())
        );
    }

    #[test]
    fn failed_container_lines_drop_stack_frames_and_colors() {
        let f = FailedContainer {
            container_name: "c".into(),
            component_ids: vec![],
            log: Some(lines(&[
                "ok",
                "\x1b[31mError: bad\x1b[0m",
                "    at x (y.js:1:1)",
                "",
                "after",
            ])),
        };
        assert_eq!(f.error_lines(false), lines(&["Error: bad", "after"]));
        assert_eq!(
            f.error_lines(true),
            lines(&["ok", "Error: bad", "    at x (y.js:1:1)", "after"])
        );
    }

    #[test]
    fn job_urls_prefer_the_slug_and_the_lane_page() {
        let job = RippleJob::from_value(
            &json!({ "id": "uuid", "slug": "s1", "laneId": "acme.design/my-lane" }),
        )
        .unwrap();
        assert_eq!(
            job_url("bit.cloud", &job),
            "https://bit.cloud/acme/design/~lane/my-lane/~ripple-ci/job/s1"
        );
        let main = RippleJob::from_value(&json!({ "id": "uuid" })).unwrap();
        assert_eq!(
            job_url("bit.cloud", &main),
            "https://bit.cloud/ripple-ci/job/uuid"
        );
    }

    #[test]
    fn phase_checks_refuse_with_legacy_wording() {
        let running =
            RippleJob::from_value(&json!({ "id": "j1", "status": { "phase": "running" } }))
                .unwrap();
        assert!(phase_error(&running, Some(STOPPABLE), "x").is_none());
        assert_eq!(
            phase_error(&running, Some(RETRYABLE), "Latest job for lane \"a/b\"").unwrap(),
            "Latest job for lane \"a/b\" is running (j1), cannot retry. Provide a specific job ID."
        );
        let none = RippleJob::from_value(&json!({ "id": "j2" })).unwrap();
        assert!(phase_error(&none, Some(STOPPABLE), "x")
            .unwrap()
            .contains("is unknown (j2), cannot stop"));
    }

    #[test]
    fn times_and_durations() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(
            parse_iso_ms("2026-11-07T10:00:00+02:00"),
            parse_iso_ms("2026-11-07T08:00:00Z")
        );
        assert_eq!(
            format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:00:42Z")),
            "42s"
        );
        assert_eq!(
            format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T00:03:05Z")),
            "3m 5s"
        );
        assert_eq!(
            format_duration(Some("2026-01-01T00:00:00Z"), Some("2026-01-01T02:10:00Z")),
            "2h 10m"
        );
        assert_eq!(format_duration(None, None), "-");
        assert_eq!(format_local("garbage"), "Invalid Date");
        assert_eq!(
            parse_iso_ms("Fri Nov 06 2026 00:02:00 GMT+0200 (Israel Standard Time)"),
            parse_iso_ms("2026-11-05T22:02:00Z")
        );
        assert_eq!(
            format_age("2000-01-01T00:00:00Z").split(' ').nth(1),
            Some("days")
        );
    }

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("http://127.0.0.1:4000"));
        assert!(is_loopback("http://localhost/x"));
        assert!(is_loopback("http://[::1]:80"));
        assert!(!is_loopback("https://api.v2.bit.cloud"));
        assert!(!is_loopback("https://127.0.0.1.evil.com"));
    }

    /// A server on 127.0.0.1 answering each request with the next raw reply (None: the connection dropped without
    /// one, as a reset), then `{}`; counts the requests.
    fn raw_server(replies: Vec<Option<&'static str>>) -> (String, Arc<Mutex<usize>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let count = Arc::new(Mutex::new(0usize));
        let seen = count.clone();
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // the whole request, head and body, before replying or dropping: a request still being sent when
                // the connection drops races the drop (a reset instead of the reply), which makes the count flaky
                let (head_end, len) = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (buf.len(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        break (p + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                *seen.lock().unwrap() += 1;
                match queue.lock().unwrap().pop_front() {
                    Some(None) => drop(stream),
                    Some(Some(raw)) => {
                        let _ = stream.write_all(raw.as_bytes());
                    }
                    None => {
                        let body = r#"{"data":{"getJob":{"id":"job-1","slug":"job-1-slug","status":{"phase":"SUCCESS"}}}}"#;
                        let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                    }
                }
            }
        });
        (url, count)
    }

    fn raw_client(url: &str) -> Client {
        Client {
            agent: crate::platform::http_agent("ripple", |c| c.http_status_as_error(false)),
            api: url.into(),
            token: Some("t".into()),
            cloud_domain: "bit.test".into(),
            deadline: None,
        }
    }

    /// A read that fails in transit - a dropped connection, a 502, a garbled answer - is asked again until it answers;
    /// an answer (access denied) and a mutation aren't.
    #[test]
    fn a_read_failing_in_transit_is_asked_again() {
        std::env::set_var("BITX_RIPPLE_RETRY_MS", "1");
        let bad_gateway =
            "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 3\r\nconnection: close\r\n\r\nbad";
        let garbled = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 5\r\nconnection: close\r\n\r\n<html";
        let (url, count) = raw_server(vec![None, Some(bad_gateway), Some(garbled)]);
        let job = raw_client(&url).get_job("job-1").unwrap().unwrap();
        assert_eq!(job.phase(), Some("SUCCESS"));
        assert_eq!(*count.lock().unwrap(), 4);
        // failing for longer than the tries: the last failure
        let (url, count) = raw_server(vec![None; READ_TRIES as usize + 2]);
        let e = raw_client(&url).get_job("job-1").unwrap_err();
        assert!(
            format!("{e:#}").contains("Ripple CI API request failed"),
            "{e:#}"
        );
        assert_eq!(*count.lock().unwrap(), READ_TRIES as usize);
        // an answer isn't asked again
        let denied = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 40\r\nconnection: close\r\n\r\n{\"errors\":[{\"message\":\"access denied\"}]}";
        let (url, count) = raw_server(vec![Some(denied)]);
        assert!(raw_client(&url).get_job("job-1").is_err());
        assert_eq!(*count.lock().unwrap(), 1);
        // nor a mutation (it may have been done)
        let (url, count) = raw_server(vec![None]);
        assert!(raw_client(&url).stop_job("job-1").is_err());
        assert_eq!(*count.lock().unwrap(), 1);
    }

    #[test]
    fn transient_read_errors() {
        let t = |m: &str| transient_read_error(&anyhow!("{m}"));
        assert!(t("Ripple CI API returned HTTP 503: unavailable"));
        assert!(t("Ripple CI API returned HTTP 429: slow down"));
        assert!(t(
            "Ripple CI API returned invalid JSON: expected value at line 1 column 1"
        ));
        assert!(!t("Ripple CI API returned HTTP 401: unauthorized"));
        assert!(!t("Ripple CI API error: access denied"));
        use std::io::{Error as IoError, ErrorKind};
        assert!(retryable_transport(&ureq::Error::Io(IoError::new(
            ErrorKind::ConnectionReset,
            "reset"
        ))));
        assert!(retryable_transport(&ureq::Error::Io(IoError::new(
            ErrorKind::UnexpectedEof,
            "closed"
        ))));
        assert!(!retryable_transport(&ureq::Error::Timeout(
            ureq::Timeout::Global
        )));
        assert!(!retryable_transport(&ureq::Error::Timeout(
            ureq::Timeout::Connect
        )));
        assert!(!retryable_transport(&ureq::Error::HostNotFound));
        assert!(!retryable_transport(&ureq::Error::Io(IoError::new(
            ErrorKind::ConnectionRefused,
            "refused"
        ))));
    }

    /// A refused connection isn't asked again (an offline command fails at once), and no read is asked again past
    /// the caller's deadline.
    #[test]
    fn a_refused_read_or_one_past_the_deadline_is_not_asked_again() {
        std::env::set_var("BITX_RIPPLE_RETRY_MS", "1");
        // (port 1: never an ephemeral port another test's server could bind meanwhile, and nothing listens there -
        // a port freed by dropping a listener could be taken by a parallel test's server)
        let url = "http://127.0.0.1:1";
        let t = Instant::now();
        assert!(raw_client(url).get_job("job-1").is_err());
        // (Windows takes ~2s to give up on one refused connection: it sends the SYN again twice)
        let limit = if cfg!(windows) { 3500 } else { 500 };
        assert!(
            t.elapsed() < Duration::from_millis(limit),
            "retried: {:?}",
            t.elapsed()
        );
        let (url, count) = raw_server(vec![None; 10]);
        let c = raw_client(&url).with_deadline(Instant::now());
        assert!(c.get_job("job-1").is_err());
        assert_eq!(*count.lock().unwrap(), 1);
    }

    /// A server that takes the connection and never answers: the read is cut off at the caller's deadline (else at
    /// READ_TIMEOUT), in flight, and not asked again.
    #[test]
    fn a_hung_read_ends_by_the_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let count = Arc::new(Mutex::new(0usize));
        let seen = count.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                *seen.lock().unwrap() += 1;
                // (kept open, never answered)
                held.push(stream);
            }
        });
        let t = Instant::now();
        let e = raw_client(&url)
            .with_deadline(Instant::now() + Duration::from_millis(1500))
            .get_job("job-1")
            .unwrap_err();
        let took = t.elapsed();
        assert!(
            took >= Duration::from_millis(900) && took < Duration::from_secs(5),
            "{took:?}: {e:#}"
        );
        assert!(
            format!("{e:#}").contains("Ripple CI API request failed")
                && format!("{e:#}").to_lowercase().contains("timeout"),
            "{e:#}"
        );
        assert_eq!(
            *count.lock().unwrap(),
            1,
            "a timed-out read was asked again"
        );
    }

    #[test]
    fn a_reads_timeout_is_capped_and_cut_at_the_deadline() {
        assert_eq!(read_timeout(None), READ_TIMEOUT);
        assert_eq!(
            read_timeout(Some(Instant::now() + Duration::from_secs(600))),
            READ_TIMEOUT
        );
        let soon = read_timeout(Some(Instant::now() + Duration::from_secs(5)));
        assert!(
            soon <= Duration::from_secs(5) && soon > Duration::from_secs(4),
            "{soon:?}"
        );
        assert_eq!(read_timeout(Some(Instant::now())), Duration::from_secs(1));
    }
}
