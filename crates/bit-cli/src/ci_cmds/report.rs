//! The pull request's report of a `ci run` (and `ci pr --wait`): one "Bit" comment and one "Bit" check run on the
//! pull request's head commit, posted with GitHub's REST API (GITHUB_TOKEN; GITHUB_API_URL for an enterprise host).
//! GitLab, Azure DevOps and Bitbucket jobs get the same comment and a "Bit" commit or pull request status through
//! their own APIs (`hosts.rs`), all behind [`hosts::PrHost`].
//!
//! After the export, the Ripple CI job that builds it is found (the export's own job, else the lane's latest).
//! Without `--wait` the pull request gets the lane, the change request, the changed components and the job's link,
//! the build marked running. With `--wait` the job is waited for (`--wait-timeout`), its per-component result read
//! (`ripple::Client::build_report`) and the comment and check updated in place; a failed build fails the run, after
//! posting. `--simulate` also starts a Ripple simulation of the lane's dependents (a heavy, billed job: opt in).
//!
//! The comment is found again by its hidden marker, so every run of the pull request edits the same one. Nothing is
//! posted on `--dry-run`, without the host's token or outside CI; the run's summary and `$GITHUB_STEP_SUMMARY` show
//! the build either way. A failure to post is a warning, never the run's failure.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use bit_core::ripple::{self, JobBuildReport, RippleJob};
use serde_json::{json, Value};

use super::hosts::{PrHost, StatusPost};
use super::*;

/// The comment's hidden marker: the run finds its own comment by it.
pub(super) const MARKER: &str = "<!-- bitx-ci -->";
/// The check run's name (what branch protection requires).
const CHECK_NAME: &str = "Bit";
/// Error lines shown per failed container, and the most a comment carries (GitHub's limit is 65536 characters).
const MAX_ERROR_LINES: usize = 40;
const MAX_BODY: usize = 60_000;

pub struct ReportOptions {
    pub wait: bool,
    pub timeout: Duration,
    pub interval: Duration,
    pub simulate: bool,
    pub dry_run: bool,
}

/// The pull request the report goes to: its number (the comment) and head commit (the check run).
#[derive(Clone, Debug, Default)]
pub(super) struct PullTarget {
    pub number: Option<u64>,
    pub head_sha: Option<String>,
}

/// Where the Ripple CI build of the run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BuildState {
    Running,
    Success,
    Failed,
    Stopped,
    TimedOut,
    /// no job builds the run's export (nothing exported, or Ripple CI didn't start one)
    NoJob,
    /// Ripple CI couldn't be asked (not logged in, unreachable)
    Unknown,
}

impl BuildState {
    fn of(job: &RippleJob) -> Self {
        let p = job.phase().map(str::to_uppercase);
        if ripple::is_success_phase(p.as_deref()) {
            BuildState::Success
        } else if ripple::is_failed_phase(p.as_deref()) {
            BuildState::Failed
        } else if p.as_deref() == Some("STOPPED") {
            BuildState::Stopped
        } else {
            BuildState::Running
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BuildState::Running => "running",
            BuildState::Success => "success",
            BuildState::Failed => "failed",
            BuildState::Stopped => "stopped",
            BuildState::TimedOut => "timed out",
            BuildState::NoJob => "no Ripple CI job",
            BuildState::Unknown => "unknown",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            BuildState::Running => "⏳",
            BuildState::Success => "✅",
            BuildState::Failed => "❌",
            BuildState::Stopped => "⏹️",
            BuildState::TimedOut => "⌛",
            BuildState::NoJob | BuildState::Unknown => "➖",
        }
    }

    /// The check run's conclusion once it's completed (None: still in progress).
    fn conclusion(self) -> Option<&'static str> {
        match self {
            BuildState::Running => None,
            BuildState::Success => Some("success"),
            BuildState::Failed => Some("failure"),
            BuildState::Stopped => Some("cancelled"),
            BuildState::TimedOut => Some("timed_out"),
            BuildState::NoJob | BuildState::Unknown => Some("neutral"),
        }
    }
}

/// A Ripple CI job of the run (the build, or the simulation) and what it made.
#[derive(Clone, Debug)]
pub(super) struct Job {
    pub state: BuildState,
    pub job: Option<RippleJob>,
    pub url: Option<String>,
    pub report: Option<JobBuildReport>,
    /// each failed component's failed build tasks
    pub failed_tasks: Vec<(String, Vec<String>)>,
    /// why the state is what it is, when it isn't the job's own phase
    pub note: Option<String>,
}

impl Job {
    fn none(state: BuildState, note: impl Into<String>) -> Self {
        Job { state, job: None, url: None, report: None, failed_tasks: Vec::new(), note: Some(note.into()) }
    }

    fn found(client: &ripple::Client, job: RippleJob) -> Self {
        Job { state: BuildState::of(&job), url: Some(client.job_url(&job)), job: Some(job), report: None, failed_tasks: Vec::new(), note: None }
    }

    fn slug(&self) -> String {
        self.job.as_ref().map(|j| j.slug.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| j.id().to_string())).unwrap_or_default()
    }

    /// `8/9 built · 1 failed · took 4m 12s`
    fn counts(&self) -> String {
        let mut parts = Vec::new();
        if let Some(r) = &self.report {
            if r.total > 0 {
                parts.push(format!("{}/{} built", r.succeeded, r.total));
            }
            let failed = r.failed_components().len();
            if failed > 0 {
                parts.push(format!("{failed} failed"));
            }
        }
        if let Some(j) = &self.job {
            if j.started_at().is_some() {
                let verb = if j.is_finished() { "took" } else { "running for" };
                parts.push(format!("{verb} {}", ripple::format_duration(j.started_at(), j.finished_at())));
            }
        }
        parts.join(" · ")
    }

    /// A component's result in this job: ✅ built, ❌ failed (its tasks), ⏳ building, or nothing when the job
    /// doesn't build it.
    fn component_result(&self, id: &str) -> Option<String> {
        let id = ripple::strip_component_version(id);
        let node = self.report.as_ref()?.nodes.iter().find(|n| n.component_ids.iter().any(|c| c == id))?;
        let phase = Some(node.phase.as_str());
        Some(if ripple::is_success_phase(phase) {
            "✅ built".into()
        } else if ripple::is_failed_phase(phase) {
            match self.failed_tasks.iter().find(|(c, _)| ripple::strip_component_version(c) == id).map(|(_, t)| t).filter(|t| !t.is_empty()) {
                Some(tasks) => format!("❌ failed: {}", tasks.join(", ")),
                None => "❌ failed".into(),
            }
        } else if self.state == BuildState::Running {
            "⏳ building".into()
        } else {
            format!("➖ {}", node.phase.to_lowercase())
        })
    }
}

/// The run's Ripple CI outcome: the build, the simulation when asked for, and what was posted.
#[derive(Clone, Debug)]
pub(super) struct Build {
    pub build: Job,
    pub simulation: Option<Job>,
    /// what happened to the comment and the check run (created, updated, skipped: why)
    pub comment: Option<String>,
    pub check: Option<String>,
}

impl Build {
    /// The overall state: a failed simulation fails the run like a failed build.
    pub fn state(&self) -> BuildState {
        let sim = self.simulation.as_ref().map(|s| s.state);
        match (self.build.state, sim) {
            (BuildState::Failed, _) | (_, Some(BuildState::Failed)) => BuildState::Failed,
            (BuildState::TimedOut, _) | (_, Some(BuildState::TimedOut)) => BuildState::TimedOut,
            (BuildState::Running, _) | (_, Some(BuildState::Running)) => BuildState::Running,
            (s, _) => s,
        }
    }

    /// The summary's one line: `success · 2/2 built · took 1m 2s`.
    pub fn line(&self) -> String {
        let counts = self.build.counts();
        let mut s = self.build.state.label().to_string();
        if !counts.is_empty() {
            s.push_str(&format!(" · {counts}"));
        }
        if let Some(n) = &self.build.note {
            s.push_str(&format!(" ({n})"));
        }
        s
    }

    pub fn to_json(&self) -> Value {
        let job = |j: &Job| {
            json!({
                "result": j.state.label(),
                "jobUrl": j.url,
                "jobId": j.job.as_ref().map(|x| x.id().to_string()),
                "failed": j.report.as_ref().map(|r| r.failed_components()).unwrap_or_default(),
                "note": j.note,
            })
        };
        json!({ "build": job(&self.build), "simulation": self.simulation.as_ref().map(job), "comment": self.comment, "checkRun": self.check })
    }
}

/// The build pipeline a `--build` run ran in the CI job, as the summary and the pull request report it.
pub(super) struct LocalBuild {
    pub report: bit_core::local_build::BuildReport,
    pub loose: bool,
    /// whether the tester task was asked for (`--skip-tests`: not)
    pub tests: bool,
}

impl LocalBuild {
    pub fn ok(&self) -> bool {
        self.report.failed.is_empty()
    }

    fn components(&self) -> usize {
        self.report.tasks.iter().map(|t| t.components.len()).max().unwrap_or(0)
    }

    /// `success · 2/2 built · tests skipped · took 12.3s`
    pub fn line(&self) -> String {
        let mut parts = vec![if self.ok() { "success" } else { "failed" }.to_string(), format!("{}/{} built", self.report.built.len(), self.components())];
        if !self.report.warnings.is_empty() {
            parts.push(format!("{} with test failures allowed by --loose", self.report.warnings.len()));
        }
        if !self.tests {
            parts.push("tests skipped".into());
        }
        parts.push(format!("took {}", crate::progress_view::duration(Duration::from_millis(self.report.ms as u64))));
        parts.join(" · ")
    }

    /// A task's result: `✅ 2/2 · 1.2s`, `❌ 1 failed · 3.4s`, `➖ not run: why`.
    pub fn task_result(&self, t: &bit_core::local_build::TaskRun) -> String {
        let time = crate::progress_view::duration(Duration::from_millis(t.ms()));
        let failed = t.failed().count();
        match &t.skipped {
            Some(why) => format!("➖ not run: {why}"),
            None if failed == 0 => format!("✅ {}/{} · {time}", t.components.len(), t.components.len()),
            None if self.loose && t.is_loose_task() => format!("⚠️ {failed} failed, allowed by --loose · {time}"),
            None => format!("❌ {failed} failed · {time}"),
        }
    }

    /// A component's result: ✅ built, ❌ failed (its failed tasks), ⚠️ built with tests failing (`--loose`), or
    /// nothing when the build didn't include it.
    fn component_result(&self, id: &str) -> Option<String> {
        let mine = |t: &&bit_core::local_build::TaskRun| t.components.iter().any(|(c, e)| c.to_string() == id && !e.is_empty());
        let failed: Vec<String> = self.report.tasks.iter().filter(mine).map(|t| t.name.clone()).collect();
        if self.report.built.iter().any(|(c, _)| c.to_string() == id) {
            return Some(if failed.is_empty() { "✅ built".into() } else { format!("⚠️ built, {} failed (--loose)", failed.join(", ")) });
        }
        self.report.tasks.iter().any(|t| t.components.iter().any(|(c, _)| c.to_string() == id)).then(|| if failed.is_empty() { "❌ failed".into() } else { format!("❌ failed: {}", failed.join(", ")) })
    }

    /// The comment's section: where the build ran, its tasks with their results and timings.
    fn markdown(&self, command: &str) -> String {
        let mut md = format!("**Build** ran in this CI job (`bitx ci {command} --build`), not on Ripple CI: {}\n\n", self.line());
        md.push_str("| Task | Result |\n|---|---|\n");
        for t in &self.report.tasks {
            let env = t.env.as_deref().map(|e| format!(" ({e})")).unwrap_or_default();
            md.push_str(&format!("| `{}`{env} | {} |\n", t.id(), self.task_result(t)));
        }
        md.push('\n');
        md
    }

    /// Each component's failed tasks with their error logs, folded.
    pub fn failure_details(&self) -> String {
        let mut md = String::new();
        for t in &self.report.tasks {
            for (id, errors) in t.failed() {
                let lines: Vec<String> = errors.iter().flat_map(|e| e.lines().map(String::from)).collect();
                let allowed = if self.loose && t.is_loose_task() { " (allowed by --loose)" } else { "" };
                md.push_str(&details(&format!("❌ {id} · {}{allowed} - error log", t.id()), &lines));
            }
        }
        md
    }

    pub fn to_json(&self) -> Value {
        let tasks: Vec<Value> = self
            .report
            .tasks
            .iter()
            .map(|t| {
                let failed: Vec<Value> = t.failed().map(|(id, e)| json!({ "id": id.to_string(), "errors": e })).collect();
                json!({ "task": t.id(), "env": t.env, "ms": t.ms(), "components": t.components.len(), "failed": failed, "skipped": t.skipped })
            })
            .collect();
        json!({
            "result": if self.ok() { "success" } else { "failed" },
            "built": self.report.built.iter().map(|(id, pkg)| json!({ "id": id.to_string(), "package": pkg })).collect::<Vec<_>>(),
            "failed": self.report.failed.iter().map(|(id, why)| json!({ "id": id.to_string(), "error": why })).collect::<Vec<_>>(),
            "loose": self.loose,
            "tests": self.tests,
            "tasks": tasks,
            "ms": self.report.ms as u64,
        })
    }
}

/// The run's state as the pull request shows it: the Ripple CI build's, else - built in the job and not waited for -
/// the job's own build; a failed build in the job fails it either way.
fn overall(sum: &Summary, b: &Build) -> BuildState {
    match &sum.local_build {
        Some(l) if !l.ok() => BuildState::Failed,
        Some(_) if b.build.job.is_none() => BuildState::Success,
        _ => b.state(),
    }
}

/// After the run: the pull request's report, when the run is a pull request's (`sum.pull`). The run's result, or
/// the build's failure when the run itself succeeded.
pub(super) fn report(st: &Style, r: Result<()>, sum: &mut Summary, opts: &ReportOptions) -> Result<()> {
    let Some(target) = sum.pull.clone() else { return r };
    if opts.dry_run {
        if r.is_ok() {
            note(st, "dry-run: nothing posted to the pull request");
        }
        return r;
    }
    let gh = pr_host();
    if let Err(e) = &r {
        // the run failed: no build to wait for, the pull request gets the failure
        if let Ok(gh) = &gh {
            let mut b = Build { build: Job::none(BuildState::NoJob, "the run failed"), simulation: None, comment: None, check: None };
            post(st, gh.as_ref(), sum, &target, &mut b, &mut Posted::default(), Some(&format!("{e:#}")));
        }
        return r;
    }
    if !opts.wait && gh.is_err() {
        if let Err(why) = &gh {
            note(st, &format!("the pull request's comment and check aren't posted: {why}"));
        }
        return Ok(());
    }
    // built in this job (`--build`): the report is that build; Ripple CI is waited for only with `--wait`
    if sum.local_build.is_some() && !opts.wait {
        let mut b = Build { build: Job::none(BuildState::NoJob, "not waited for: the build ran in this CI job"), simulation: None, comment: None, check: None };
        if let Ok(gh) = &gh {
            post(st, gh.as_ref(), sum, &target, &mut b, &mut Posted::default(), None);
        }
        sum.build = Some(b);
        return Ok(());
    }
    sum.phase("ripple ci");
    section(st, "🌊 Ripple CI");
    let started = Instant::now();
    let client = ripple::Client::new().map_err(|e| format!("{e:#}")).and_then(|c| if c.logged_in() { Ok(c) } else { Err("not logged in to bit.cloud".into()) });
    let build = match &client {
        Ok(c) => find_build(st, c, sum, opts, started),
        Err(why) => {
            println!(" {} can't read Ripple CI: {why}", st.yellow("⚠"));
            Job::none(BuildState::Unknown, why.clone())
        }
    };
    let mut b = Build { build, simulation: None, comment: None, check: None };
    if let (Ok(c), true) = (&client, opts.simulate) {
        b.simulation = Some(start_simulation(st, c, sum));
    }
    let mut posted = Posted::default();
    let waiting = opts.wait && b.state() == BuildState::Running;
    match &gh {
        Ok(gh) => post(st, gh.as_ref(), sum, &target, &mut b, &mut posted, None),
        Err(why) => {
            note(st, &format!("the pull request's comment and check aren't posted: {why}"));
            b.comment = Some(format!("skipped: {why}"));
            b.check = b.comment.clone();
        }
    }
    if let (Ok(c), true) = (&client, waiting) {
        b.build = wait(st, c, b.build, opts, started, "build");
        if let Some(s) = b.simulation.take() {
            b.simulation = Some(wait(st, c, s, opts, started, "simulation"));
        }
        if let Ok(gh) = &gh {
            post(st, gh.as_ref(), sum, &target, &mut b, &mut posted, None);
        }
    }
    print_build(st, &b);
    let state = b.state();
    sum.build = Some(b);
    match state {
        BuildState::Failed => Err(anyhow!("the Ripple CI build failed: {}", failed_list(sum))),
        BuildState::TimedOut => Err(anyhow!("the Ripple CI build didn't finish within --wait-timeout {}", crate::progress_view::duration(opts.timeout))),
        BuildState::Stopped if opts.wait => Err(anyhow!("the Ripple CI build was stopped")),
        _ => Ok(()),
    }
}

/// The failed components of the build and the simulation, for the run's error.
fn failed_list(sum: &Summary) -> String {
    let Some(b) = &sum.build else { return String::new() };
    let ids: Vec<String> = [Some(&b.build), b.simulation.as_ref()].into_iter().flatten().filter_map(|j| j.report.as_ref()).flat_map(|r| r.failed_components()).collect();
    if ids.is_empty() {
        "see the job's page".into()
    } else {
        ids.join(", ")
    }
}

/// The Ripple CI job of the run's export: the export's own (by slug), else the lane's latest. When waiting for an
/// export that just happened, a job not there yet is looked for again until the timeout.
fn find_build(st: &Style, client: &ripple::Client, sum: &Summary, opts: &ReportOptions, started: Instant) -> Job {
    let Some(lane) = sum.lane.clone() else { return Job::none(BuildState::NoJob, "no lane") };
    let exported = !sum.exported.is_empty();
    loop {
        let found = if sum.ripple_jobs.is_empty() { client.find_latest_job_for_lane(&lane, None) } else { client.find_job_for_export(&sum.ripple_jobs) };
        match found {
            Ok(Some(job)) => {
                // a lane's job list has no CI graph: a finished one is read in full for its results
                let job = if job.is_finished() && job.ci_graph.is_none() { client.get_job(job.id()).ok().flatten().unwrap_or(job) } else { job };
                let mut j = Job::found(client, job);
                println!(" {} Ripple CI job {}  {}", st.cyan("◆"), j.slug(), st.dim(j.url.as_deref().unwrap_or("")));
                if j.state != BuildState::Running {
                    read_results(client, &mut j);
                }
                return j;
            }
            Ok(None) if opts.wait && exported && started.elapsed() + opts.interval < opts.timeout => {
                note(st, "waiting for Ripple CI to start the export's job");
                std::thread::sleep(opts.interval);
            }
            Ok(None) => {
                let why = if exported { "Ripple CI started no job for the export" } else { "nothing exported, and the lane has no Ripple CI job" };
                note(st, why);
                return Job::none(if opts.wait && exported { BuildState::TimedOut } else { BuildState::NoJob }, why);
            }
            Err(e) => {
                println!(" {} couldn't find the Ripple CI job: {e:#}", st.yellow("⚠"));
                return Job::none(BuildState::Unknown, format!("{e:#}"));
            }
        }
    }
}

/// `--simulate`: a Ripple simulation of the lane's dependents in its own scope (`bitx ripple simulate`), when the run
/// exported something - a rerun with nothing new doesn't start (and bill) another one.
fn start_simulation(st: &Style, client: &ripple::Client, sum: &Summary) -> Job {
    let Some(lane) = sum.lane.clone() else { return Job::none(BuildState::NoJob, "no lane") };
    if sum.exported.is_empty() {
        note(st, "--simulate: nothing exported, no simulation started");
        return Job::none(BuildState::NoJob, "nothing exported");
    }
    let scope = lane.split('/').next().unwrap_or_default().to_string();
    let network = ripple::SimulateNetwork { scope_ids: Some(vec![scope]), ..Default::default() };
    match client.simulate_lane(&lane, &network) {
        Ok(Some(job)) => {
            let j = Job::found(client, job);
            println!(" {} Ripple CI simulation {} of the dependents in {}  {}", st.cyan("◆"), j.slug(), network.describe(), st.dim(j.url.as_deref().unwrap_or("")));
            j
        }
        Ok(None) => Job::none(BuildState::NoJob, "Ripple CI started no simulation"),
        Err(e) => {
            println!(" {} couldn't start the Ripple CI simulation: {e:#}", st.yellow("⚠"));
            Job::none(BuildState::Unknown, format!("{e:#}"))
        }
    }
}

/// Wait for a running job until the run's `--wait-timeout`, a line per phase change (and every minute); then its
/// results.
fn wait(st: &Style, client: &ripple::Client, mut j: Job, opts: &ReportOptions, started: Instant, what: &str) -> Job {
    let Some(id) = j.job.as_ref().map(|x| x.id().to_string()).filter(|_| j.state == BuildState::Running) else { return j };
    let left = opts.timeout.saturating_sub(started.elapsed());
    let mut last: Option<(String, Instant)> = None;
    let r = client.wait_for_job(&id, opts.interval, left, |job| {
        let phase = job.phase().unwrap_or("PENDING").to_string();
        let due = last.as_ref().is_none_or(|(p, t)| *p != phase || t.elapsed() >= Duration::from_secs(60));
        if due {
            let nodes = ripple::ci_graph_nodes(job);
            let built: usize = nodes.iter().filter(|n| ripple::is_success_phase(Some(&n.phase))).map(|n| n.component_ids.len()).sum();
            let total: usize = nodes.iter().map(|n| n.component_ids.len()).sum();
            let progress = if total > 0 { format!(" · {built}/{total} built") } else { String::new() };
            println!("   {} {what} {}{progress}  {}", st.dim("⏳"), phase.to_lowercase(), st.dim(&crate::progress_view::duration(started.elapsed())));
            last = Some((phase, Instant::now()));
        }
    });
    match r {
        Ok(job) => {
            j.state = BuildState::of(&job);
            j.job = Some(job);
            read_results(client, &mut j);
        }
        Err(e) if format!("{e:#}").contains("didn't finish within") => {
            j.state = BuildState::TimedOut;
            j.note = Some(format!("not finished after {}", crate::progress_view::duration(opts.timeout)));
            if let Ok(Some(job)) = client.get_job(&id) {
                j.job = Some(job);
                read_results(client, &mut j);
            }
        }
        Err(e) => {
            println!(" {} lost track of the Ripple CI {what}: {e:#}", st.yellow("⚠"));
            j.state = BuildState::Unknown;
            j.note = Some(format!("{e:#}"));
        }
    }
    j
}

/// A job's per-component results, and each failed component's failed tasks.
fn read_results(client: &ripple::Client, j: &mut Job) {
    let Some(job) = &j.job else { return };
    let report = client.build_report(job);
    j.failed_tasks = report
        .failed_components()
        .into_iter()
        .map(|id| {
            let tasks = client.component_build_summary(job, &id).ok().flatten().and_then(|s| s.tasks).unwrap_or_default();
            let failed = tasks.into_iter().filter(|t| ripple::is_failed_phase(t.status.as_ref().and_then(|s| s.status.as_deref()))).filter_map(|t| t.name).collect();
            (id, failed)
        })
        .collect();
    j.report = Some(report);
}

fn print_build(st: &Style, b: &Build) {
    let state = b.state();
    let line = format!("Ripple CI {}", b.line());
    match state {
        BuildState::Success => println!(" {} {}", st.green("✓"), st.bold(&line)),
        BuildState::Failed | BuildState::TimedOut => println!(" {} {}", st.red("✖"), st.bold(&line)),
        _ => println!(" {} {line}", st.dim("·")),
    }
    for f in b.build.report.iter().flat_map(|r| &r.failed) {
        println!("   {} {}", st.red("✖"), f.component_ids.join(", "));
        for l in f.error_lines(false).iter().take(12) {
            println!("     {}", st.dim(l));
        }
    }
}

// ------------------------------------------------------------------------------------------------------------------
// the markdown

/// The comment's body (and the check run's summary, without the marker): the lane and change request, the changed
/// components with their build results, the dependents, the Ripple CI job and timings, the errors folded away.
pub(super) fn markdown(sum: &Summary, b: &Build, run_error: Option<&str>) -> String {
    let state = if run_error.is_some() { BuildState::Failed } else { overall(sum, b) };
    let local = sum.local_build.as_ref();
    // built in this job, Ripple CI not waited for
    let local_only = local.is_some() && b.build.job.is_none();
    let headline = match (run_error, state, sum.status) {
        (Some(_), _, _) => format!("❌ `bitx ci {}` failed", sum.command),
        (None, BuildState::Success, _) if local_only => "✅ built in CI".into(),
        (None, BuildState::NoJob, "no-changes") => "➖ no changes to build".into(),
        (None, BuildState::NoJob, _) => "➖ exported, no Ripple CI job".into(),
        (None, BuildState::Running, _) => "⏳ running on Ripple CI".into(),
        (None, BuildState::Success, _) => "✅ Ripple CI passed".into(),
        (None, BuildState::Failed, _) => "❌ Ripple CI failed".into(),
        (None, s, _) => format!("{} Ripple CI {}", s.icon(), s.label()),
    };
    let mut md = format!("{MARKER}\n### Bit · {headline}\n\n");
    let mut links = Vec::new();
    if let Some(l) = &sum.lane {
        links.push(match &sum.lane_url {
            Some(u) => format!("**Lane** [`{l}`]({u})"),
            None => format!("**Lane** `{l}`"),
        });
    }
    if let Some(c) = &sum.change_request {
        links.push(match (&c.url, c.number) {
            (Some(u), Some(n)) => format!("**Change request** [#{n}]({u})"),
            _ => format!("**Change request** {}", c.line()),
        });
    }
    if !links.is_empty() {
        md.push_str(&links.join(" · "));
        md.push_str("\n\n");
    }
    if let Some(e) = run_error {
        md.push_str(&details("Error", &e.lines().map(String::from).collect::<Vec<_>>()));
    }
    if let Some(l) = local {
        md.push_str(&l.markdown(sum.command));
    }
    if !sum.components.is_empty() {
        let built = b.build.report.is_some() || b.build.state == BuildState::Running;
        let mut head = vec!["Component", "Version"];
        // what each change means for consumers, when any component's API changed
        let api = !sum.api.is_empty();
        // (what it's compared with: the pull request's base, else the components' last versions)
        let api_head = match &sum.api_base {
            Some(b) => format!("API (vs {b})"),
            None => "API".to_string(),
        };
        if api {
            head.push(&api_head);
        }
        if local.is_some() {
            head.push("Built in CI");
        }
        if built {
            head.push("Ripple CI");
        }
        md.push_str(&format!("| {} |\n|{}\n", head.join(" | "), "---|".repeat(head.len())));
        for r in &sum.components {
            let mut cells = vec![format!("`{}`", r.id), format!("`{}`", r.version)];
            if api {
                cells.push(match sum.api.get(&r.id) {
                    Some((bump, line)) => format!("{} {}", super::api_icon(bump), line.replace('|', "\\|")),
                    None => "➖ no API change".into(),
                });
            }
            if let Some(l) = local {
                cells.push(l.component_result(&r.id).unwrap_or_else(|| "➖ not built".into()));
            }
            if built {
                cells.push(b.build.component_result(&r.id).unwrap_or_else(|| if b.build.state == BuildState::Running { "⏳ building".into() } else { "➖ not in the job".into() }));
            }
            md.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
        md.push('\n');
    }
    if !sum.dependents.is_empty() {
        let deps: Vec<String> = sum.dependents.iter().map(|r| format!("`{}`", r.label())).collect();
        md.push_str(&format!("**Dependents** snapped with them: {}\n\n", deps.join(", ")));
    }
    if let Some(l) = local {
        md.push_str(&l.failure_details());
    }
    if local_only {
        md.push_str("**Ripple CI** not waited for (`--wait` waits for it too)\n\n");
    }
    for (label, j) in [("Ripple CI", Some(&b.build).filter(|_| !local_only)), ("Simulation", b.simulation.as_ref())] {
        let Some(j) = j else { continue };
        let mut line = match (&j.url, j.job.is_some()) {
            (Some(u), true) => format!("**{label}** [{}]({u}) · {}", j.slug(), j.state.label()),
            _ => format!("**{label}** {}", j.state.label()),
        };
        let counts = j.counts();
        if !counts.is_empty() {
            line.push_str(&format!(" · {counts}"));
        }
        if let Some(n) = &j.note {
            line.push_str(&format!(" ({n})"));
        }
        md.push_str(&line);
        md.push_str("\n\n");
        if label == "Simulation" {
            if let Some(r) = &j.report {
                let failed = r.failed_components();
                if !failed.is_empty() {
                    md.push_str(&format!("Dependents that break: {}\n\n", failed.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ")));
                }
            }
        }
        md.push_str(&job_failures(j));
    }
    let mut foot = vec![format!("bitx ci {}", sum.command)];
    if let Some(e) = &sum.event {
        foot.push(e.clone());
    }
    if let Some(sha) = sum.pull.as_ref().and_then(|p| p.head_sha.as_deref()) {
        foot.push(sha[..7.min(sha.len())].to_string());
    }
    foot.push(format!("total {}", crate::progress_view::duration(sum.started.elapsed())));
    md.push_str(&format!("<sub>{}</sub>\n", foot.join(" · ")));
    truncate(md)
}

/// The failed containers' error logs of the build and the simulation, folded (the step summary's).
pub(super) fn failure_details(b: &Build) -> String {
    [Some(&b.build), b.simulation.as_ref()].into_iter().flatten().map(job_failures).collect()
}

fn job_failures(j: &Job) -> String {
    let mut md = String::new();
    for f in j.report.iter().flat_map(|r| &r.failed) {
        let lines = f.error_lines(false);
        let title = format!("❌ {} - {}", f.component_ids.join(", "), if lines.is_empty() { "no error log" } else { "error log" });
        md.push_str(&details(&title, &lines));
    }
    md
}

/// A collapsed block of log lines (the first `MAX_ERROR_LINES`).
fn details(summary: &str, lines: &[String]) -> String {
    if lines.is_empty() {
        return format!("<details><summary>{summary}</summary>\n\n</details>\n\n");
    }
    let mut shown: Vec<String> = lines.iter().take(MAX_ERROR_LINES).map(|l| l.replace("```", "'''")).collect();
    if lines.len() > MAX_ERROR_LINES {
        shown.push(format!("… {} more lines (see the job's page)", lines.len() - MAX_ERROR_LINES));
    }
    format!("<details><summary>{summary}</summary>\n\n```\n{}\n```\n\n</details>\n\n", shown.join("\n"))
}

fn truncate(mut md: String) -> String {
    if md.len() > MAX_BODY {
        let mut cut = MAX_BODY;
        while !md.is_char_boundary(cut) {
            cut -= 1;
        }
        md.truncate(cut);
        md.push_str("\n\n… (truncated: see the Ripple CI job's page)\n");
    }
    md
}

// ------------------------------------------------------------------------------------------------------------------
// GitHub

/// The comment and check run this run posted, updated in place on the next post.
#[derive(Default)]
struct Posted {
    comment: Option<String>,
    check: Option<String>,
}

/// The pull request host of this CI job (GitHub's, else GitLab's, Azure DevOps' or Bitbucket's); Err: why nothing
/// can be posted.
fn pr_host() -> std::result::Result<Box<dyn PrHost>, String> {
    let host: Box<dyn PrHost> = match super::hosts::from_env() {
        Some(h) => h?,
        None => Box::new(GitHub::from_env()?),
    };
    match host.cannot_post() {
        Some(why) => Err(why),
        None => Ok(host),
    }
}

/// Post (or update) the comment and the check run; failures are warnings.
fn post(st: &Style, gh: &dyn PrHost, sum: &Summary, target: &PullTarget, b: &mut Build, posted: &mut Posted, run_error: Option<&str>) {
    let body = markdown(sum, b, run_error);
    match target.number {
        Some(n) => match gh.upsert_comment(n, &gh.adapt(&body), posted.comment.as_deref()) {
            Ok((id, verb)) => {
                posted.comment = Some(id);
                println!(" {} {}'s comment {verb}", st.green("✓"), gh.pull_label(n));
                b.comment = Some(verb.into());
            }
            Err(e) => {
                println!(" {} couldn't post the {}'s comment: {e:#}", st.yellow("⚠"), gh.pull_noun());
                b.comment = Some(format!("failed: {e:#}"));
            }
        },
        None => b.comment = Some("skipped: no pull request number".into()),
    }
    let Some(sha) = &target.head_sha else {
        b.check = Some("skipped: no head commit".into());
        return;
    };
    let state = if run_error.is_some() { BuildState::Failed } else { overall(sum, b) };
    let title = match (run_error, state) {
        (Some(_), _) => format!("bitx ci {} failed", sum.command),
        (None, s) if sum.local_build.is_some() && b.build.job.is_none() => format!("Built in CI: {}", s.label()),
        (None, BuildState::Running) => "Building on Ripple CI".into(),
        (None, s) => format!("Ripple CI: {}", s.label()),
    };
    let summary = body.replacen(MARKER, "", 1).trim_start().to_string();
    let details_url = b.build.url.clone();
    let status = StatusPost { sha, number: target.number, conclusion: state.conclusion(), title: &title, summary: &summary, url: details_url.as_deref() };
    match gh.upsert_status(&status, posted.check.as_deref()) {
        Ok((id, verb, what)) => {
            posted.check = Some(id);
            println!(" {} {} {verb} ({what})", st.green("✓"), gh.status_label());
            b.check = Some(format!("{verb}: {what}"));
        }
        Err(e) => {
            println!(" {} couldn't post the {}: {e:#}", st.yellow("⚠"), gh.status_label());
            b.check = Some(format!("failed: {e:#}"));
        }
    }
}

/// GitHub's REST API for the repository of the CI job: GITHUB_TOKEN, GITHUB_REPOSITORY, GITHUB_API_URL.
struct GitHub {
    agent: ureq::Agent,
    api: String,
    repo: String,
    token: String,
}

impl GitHub {
    /// Err: why nothing can be posted.
    fn from_env() -> std::result::Result<Self, String> {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let repo = var("GITHUB_REPOSITORY").filter(|r| r.contains('/')).ok_or("not a GitHub Actions job (no GITHUB_REPOSITORY)")?;
        let token = var("GITHUB_TOKEN").ok_or("no GITHUB_TOKEN (add `GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}` to the step's env)")?;
        let api = var("GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".into()).trim_end_matches('/').to_string();
        let agent = bit_core::platform::http_config().timeout_global(Some(Duration::from_secs(30))).http_status_as_error(false).build().into();
        Ok(GitHub { agent, api, repo, token })
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}/repos/{}{path}", self.api, self.repo);
        let auth = format!("Bearer {}", self.token);
        let headers = [("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28"), ("Authorization", auth.as_str()), ("User-Agent", "bitx-ci")];
        let resp = match (method, body) {
            ("GET", _) => headers.iter().fold(self.agent.get(&url), |r, (k, v)| r.header(*k, *v)).call(),
            ("PATCH", Some(b)) => headers.iter().fold(self.agent.patch(&url), |r, (k, v)| r.header(*k, *v)).header("Content-Type", "application/json").send(b.to_string()),
            (_, b) => headers.iter().fold(self.agent.post(&url), |r, (k, v)| r.header(*k, *v)).header("Content-Type", "application/json").send(b.map(Value::to_string).unwrap_or_default()),
        };
        let mut resp = resp.map_err(|e| anyhow!("GitHub API {method} {path}: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if !(200..300).contains(&status) {
            let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or(text);
            let hint = if status == 403 || status == 404 { " (the job's token needs `pull-requests: write` and `checks: write`; a fork's pull request gets a read-only token)" } else { "" };
            return Err(anyhow!("GitHub API {method} {path} returned HTTP {status}: {msg}{hint}"));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// The comment with the marker on the pull request (paged through its comments).
    fn find_comment(&self, number: u64) -> Result<Option<u64>> {
        for page in 1..=20 {
            let v = self.send("GET", &format!("/issues/{number}/comments?per_page=100&page={page}"), None)?;
            let list = v.as_array().cloned().unwrap_or_default();
            if let Some(c) = list.iter().find(|c| c["body"].as_str().is_some_and(|b| b.contains(MARKER))) {
                return Ok(c["id"].as_u64());
            }
            if list.len() < 100 {
                break;
            }
        }
        Ok(None)
    }

    /// The marked comment edited, else created: its id, and which.
    fn upsert_comment(&self, number: u64, body: &str, known: Option<u64>) -> Result<(u64, &'static str)> {
        let existing = match known {
            Some(id) => Some(id),
            None => self.find_comment(number)?,
        };
        let payload = json!({ "body": body });
        match existing {
            Some(id) => {
                self.send("PATCH", &format!("/issues/comments/{id}"), Some(&payload))?;
                Ok((id, "updated"))
            }
            None => {
                let v = self.send("POST", &format!("/issues/{number}/comments"), Some(&payload))?;
                Ok((v["id"].as_u64().ok_or_else(|| anyhow!("GitHub created a comment without an id"))?, "created"))
            }
        }
    }

    /// The run's check run created on the commit, or updated: in progress, or completed with `conclusion`.
    fn upsert_check(&self, sha: &str, known: Option<u64>, conclusion: Option<&str>, title: &str, summary: &str, details_url: Option<&str>) -> Result<(u64, &'static str)> {
        let mut body = json!({ "name": CHECK_NAME, "output": { "title": title, "summary": summary } });
        match conclusion {
            Some(c) => {
                body["status"] = "completed".into();
                body["conclusion"] = c.into();
            }
            None => body["status"] = "in_progress".into(),
        }
        if let Some(u) = details_url {
            body["details_url"] = u.into();
        }
        match known {
            Some(id) => {
                self.send("PATCH", &format!("/check-runs/{id}"), Some(&body))?;
                Ok((id, "updated"))
            }
            None => {
                body["head_sha"] = sha.into();
                let v = self.send("POST", "/check-runs", Some(&body))?;
                Ok((v["id"].as_u64().ok_or_else(|| anyhow!("GitHub created a check run without an id"))?, "created"))
            }
        }
    }
}

impl PrHost for GitHub {
    fn pull_label(&self, number: u64) -> String {
        format!("pull request #{number}")
    }

    fn status_label(&self) -> String {
        format!("check run \"{CHECK_NAME}\"")
    }

    fn upsert_comment(&self, number: u64, body: &str, known: Option<&str>) -> Result<(String, &'static str)> {
        let (id, verb) = GitHub::upsert_comment(self, number, body, known.and_then(|k| k.parse().ok()))?;
        Ok((id.to_string(), verb))
    }

    fn upsert_status(&self, s: &StatusPost, known: Option<&str>) -> Result<(String, &'static str, String)> {
        let (id, verb) = self.upsert_check(s.sha, known.and_then(|k| k.parse().ok()), s.conclusion, s.title, s.summary, s.url)?;
        Ok((id.to_string(), verb, s.conclusion.unwrap_or("in progress").to_string()))
    }
}

/// `30m`, `90s`, `1h`, `500ms`, or seconds.
pub fn parse_duration(s: &str) -> std::result::Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().map_err(|_| format!("\"{s}\" isn't a duration (e.g. 30m, 90s, 1h)"))?;
    match unit.trim() {
        "" | "s" => Ok(Duration::from_secs(n)),
        "ms" => Ok(Duration::from_millis(n)),
        "m" => Ok(Duration::from_secs(n * 60)),
        "h" => Ok(Duration::from_secs(n * 3600)),
        u => Err(format!("\"{u}\" isn't a duration unit (ms, s, m, h)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> Summary {
        let mut s = Summary::new("run");
        s.lane = Some("acme.shop/fix-cart".into());
        s.lane_url = Some("https://bit.cloud/acme/shop/~lane/fix-cart".into());
        s.event = Some("pull_request.synchronize".into());
        s.pull = Some(PullTarget { number: Some(7), head_sha: Some("0123456789abcdef0123456789abcdef01234567".into()) });
        s.components.push(Released { id: "acme.shop/cart".into(), version: "a1b2c3d".into(), hash: "a1b2c3d4".into() });
        s.change_request = Some(CrOutcome { number: Some(3), url: Some("https://bit.cloud/acme/shop/~change-requests/3".into()), ..CrOutcome::new("updated") });
        s
    }

    fn job(phase: &str, graph_phase: &str) -> RippleJob {
        let graph = json!({ "nodes": [{ "id": "c1", "attr": { "ids": ["acme.shop/cart@a1b2c3d"], "status": { "name": "c1", "phase": graph_phase } } }] });
        RippleJob { id: Some("j1".into()), slug: Some("job-1".into()), lane_id: Some("acme.shop/fix-cart".into()), status: Some(ripple::JobStatus { phase: Some(phase.into()), ..Default::default() }), ci_graph: Some(graph.to_string()), ..Default::default() }
    }

    fn with_job(j: RippleJob, failed_log: Option<Vec<String>>) -> Build {
        let state = BuildState::of(&j);
        let nodes = ripple::ci_graph_nodes(&j);
        let failed = nodes.iter().filter(|n| ripple::is_failed_phase(Some(&n.phase))).map(|n| ripple::FailedContainer { container_name: n.container_name.clone(), component_ids: n.component_ids.clone(), log: failed_log.clone() }).collect();
        let report = JobBuildReport { succeeded: nodes.iter().filter(|n| ripple::is_success_phase(Some(&n.phase))).count(), total: nodes.len(), blocked: vec![], failed, nodes };
        let failed_tasks = if state == BuildState::Failed { vec![("acme.shop/cart".to_string(), vec!["TypeScript".to_string()])] } else { vec![] };
        Build { build: Job { state, url: Some(ripple::job_url("bit.cloud", &j)), job: Some(j), report: Some(report), failed_tasks, note: None }, simulation: None, comment: None, check: None }
    }

    #[test]
    fn running_comment_links_the_lane_change_request_and_job() {
        let md = markdown(&summary(), &with_job(job("RUNNING", "RUNNING"), None), None);
        assert!(md.starts_with(MARKER), "{md}");
        assert!(md.contains("### Bit · ⏳ running on Ripple CI"), "{md}");
        assert!(md.contains("**Lane** [`acme.shop/fix-cart`](https://bit.cloud/acme/shop/~lane/fix-cart) · **Change request** [#3]"), "{md}");
        assert!(md.contains("| `acme.shop/cart` | `a1b2c3d` | ⏳ building |"), "{md}");
        assert!(md.contains("**Ripple CI** [job-1](https://bit.cloud/acme/shop/~lane/fix-cart/~ripple-ci/job/job-1) · running"), "{md}");
    }

    #[test]
    fn the_components_table_says_what_each_api_change_means() {
        let mut s = summary();
        s.components.push(Released { id: "acme.shop/price".into(), version: "b2c3d4e".into(), hash: "b2c3d4e5".into() });
        s.api.insert("acme.shop/cart".into(), ("major", "breaking: `Cart.total` property removed".into()));
        let md = markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None);
        assert!(md.contains("| Component | Version | API | Ripple CI |"), "{md}");
        assert!(md.contains("| `acme.shop/cart` | `a1b2c3d` | ⚠️ breaking: `Cart.total` property removed | ⏳ building |"), "{md}");
        assert!(md.contains("| `acme.shop/price` | `b2c3d4e` | ➖ no API change |"), "{md}");
        // compared with the pull request's base: the column says so
        s.api_base = Some("main @ 0123456".into());
        assert!(markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None).contains("| Component | Version | API (vs main @ 0123456) | Ripple CI |"));
        // no API column when no component's API changed
        assert!(!markdown(&summary(), &with_job(job("RUNNING", "RUNNING"), None), None).contains("| API |"));
    }

    #[test]
    fn finished_comments_show_each_components_result_and_fold_the_errors() {
        let md = markdown(&summary(), &with_job(job("SUCCESS", "SUCCESS"), None), None);
        assert!(md.contains("✅ Ripple CI passed") && md.contains("| ✅ built |") && md.contains("1/1 built"), "{md}");
        assert!(!md.contains("<details>"), "{md}");
        let md = markdown(&summary(), &with_job(job("FAILURE", "FAILURE"), Some(vec!["error TS2322: Type 'string' is not assignable".into()])), None);
        assert!(md.contains("❌ Ripple CI failed") && md.contains("| ❌ failed: TypeScript |"), "{md}");
        assert!(md.contains("<details><summary>❌ acme.shop/cart - error log</summary>") && md.contains("error TS2322"), "{md}");
    }

    #[test]
    fn a_build_in_the_job_is_the_report_without_a_ripple_wait() {
        use bit_core::local_build::{BuildReport, TaskRun};
        let id = bit_core::models::ComponentId::new("acme.shop", "cart");
        let task = |aspect: &str, name: &str, errors: Vec<String>| TaskRun { aspect: aspect.into(), name: name.into(), description: String::new(), env: None, start: 0, end: 1200, components: vec![(id.clone(), errors)], skipped: None, native: false };
        let mut s = summary();
        let report = BuildReport { built: vec![(id.clone(), "@acme/shop.cart@0.0.0-a1b2c3d4".into())], tasks: vec![task("teambit.compilation/compiler", "TSCompiler", vec![]), task("teambit.pkg/pkg", "PackComponents", vec![])], ms: 2400, ..Default::default() };
        s.local_build = Some(LocalBuild { report, loose: false, tests: true });
        let b = Build { build: Job::none(BuildState::NoJob, "not waited for"), simulation: None, comment: None, check: None };
        let md = markdown(&s, &b, None);
        assert!(md.contains("### Bit · ✅ built in CI"), "{md}");
        assert!(md.contains("**Build** ran in this CI job (`bitx ci run --build`), not on Ripple CI: success · 1/1 built · took 2.4s"), "{md}");
        assert!(md.contains("| `teambit.pkg/pkg:PackComponents` | ✅ 1/1 · 1.2s |"), "{md}");
        assert!(md.contains("| `acme.shop/cart` | `a1b2c3d` | ✅ built |") && md.contains("**Ripple CI** not waited for"), "{md}");
        assert_eq!(overall(&s, &b), BuildState::Success);
        // a failed task: its log folded, the run failed
        let report = BuildReport { failed: vec![(id.clone(), "tests".into())], tasks: vec![task("teambit.defender/tester", "JestTest", vec!["cart.spec.ts ✕ totals".into()])], ..Default::default() };
        s.local_build = Some(LocalBuild { report, loose: false, tests: true });
        let md = markdown(&s, &b, Some("The following errors were found while running the build pipeline"));
        assert!(md.contains("| ❌ failed: JestTest |") && md.contains("<details><summary>❌ acme.shop/cart · teambit.defender/tester:JestTest - error log</summary>"), "{md}");
    }

    #[test]
    fn states_conclude_the_check() {
        assert_eq!(BuildState::Running.conclusion(), None);
        assert_eq!(BuildState::Success.conclusion(), Some("success"));
        assert_eq!(BuildState::Failed.conclusion(), Some("failure"));
        assert_eq!(BuildState::TimedOut.conclusion(), Some("timed_out"));
        assert_eq!(BuildState::NoJob.conclusion(), Some("neutral"));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30m"), Ok(Duration::from_secs(1800)));
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("250ms"), Ok(Duration::from_millis(250)));
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("3d").is_err());
    }
}
