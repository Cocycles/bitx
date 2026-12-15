//! The pull request's report of a `ci run` (and `ci pr --wait`): one comment and one check run named [`PRODUCT`] on
//! the pull request's head commit, posted with GitHub's REST API (GITHUB_TOKEN; GITHUB_API_URL for an enterprise
//! host). GitLab, Azure DevOps and Bitbucket jobs get the same comment and a commit or pull request status through
//! their own APIs (`hosts.rs`), all behind [`hosts::PrHost`].
//!
//! The report leads with what the change does: its API changes and who they reach (`impact_markdown`, the same
//! report as `bitx impact --markdown`), then how it built, then where to review it on Bit Cloud. The check run
//! carries the same markdown, concludes by `--fail-on` (a breaking change fails it by default, one to review is
//! neutral) and annotates the lines a reviewer should look at (`annotate.rs`); `$GITHUB_STEP_SUMMARY` gets the
//! report too. Every run of a pull request updates them, a run that had nothing new to export or that failed too.
//!
//! After the export, the Ripple CI job that builds it is found (the export's own job, else the lane's latest).
//! Without `--wait` the pull request gets the lane, the change request, the changed components and the job's link,
//! the build marked running. With `--wait` the job is waited for (`--wait-timeout`), its per-component result read
//! (`ripple::Client::build_report`) and the comment and check updated in place; a failed build fails the run, after
//! posting. `--simulate` also starts a Ripple simulation of the lane's dependents (a heavy, billed job: opt in).
//!
//! A failed build's errors - each failed component's, per failed task, bounded - go to the job log, the CI's
//! annotations and the comment (`ripple_errors.rs`). A release run (the default branch's) has no pull request: after
//! its export and commit-back it looks at its export's Ripple CI job ([`check_release`]), a failure a warning
//! without `--wait` and the run's failure with it.
//!
//! The comment is found again by its hidden marker, so every run of the pull request edits the same one. Nothing is
//! posted on `--dry-run`, without the host's token or outside CI; the run's summary and `$GITHUB_STEP_SUMMARY` show
//! the report either way. A failure to post is a warning, never the run's failure. Nothing posted carries the
//! environment's secrets ([`redact`]); an error of the setup is one sentence, its raw text left to the job log.

use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use bit_core::ripple::{self, JobBuildReport, RippleJob};
use serde_json::{json, Value};

use super::annotate;
use super::hosts::{PrHost, StatusPost};
use super::ripple_errors::{self, Kind};
use super::*;
use crate::impact_markdown::{self as imd, Level};

/// The comment's hidden marker: the run finds its own comment by it.
pub(super) const MARKER: &str = "<!-- bitx-ci -->";
/// The check run's name (what branch protection requires).
const CHECK_NAME: &str = PRODUCT;
/// Error lines shown per failure (the whole log is a link away), and the most a comment or a check run's summary
/// carries (GitHub's limits are 65536 and 65535 characters).
const MAX_ERROR_LINES: usize = 10;
/// The lines of a failed run's error a report shows (its failed tests and their assertions, a build's errors).
const MAX_FAILURE_LINES: usize = 40;
const MAX_BODY: usize = 60_000;

pub struct ReportOptions {
    pub wait: bool,
    pub timeout: Duration,
    pub interval: Duration,
    pub simulate: bool,
    pub dry_run: bool,
    /// `ci run --no-export`: posted, though nothing was exported (no Ripple CI build to look for)
    pub no_export: bool,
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
    /// the build failed only because its lane was archived while it ran: the pull request was merged (or closed)
    /// and the merge's build replaces it - not the change's failure
    Superseded,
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
            BuildState::Unknown => "not checked",
            BuildState::Superseded => "superseded",
        }
    }

    pub(super) fn icon(self) -> &'static str {
        match self {
            BuildState::Running => "⏳",
            BuildState::Success => "✅",
            BuildState::Failed => "❌",
            BuildState::Stopped | BuildState::Superseded => "⏹️",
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
            BuildState::NoJob | BuildState::Unknown | BuildState::Superseded => Some("neutral"),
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
    pub(super) fn none(state: BuildState, note: impl Into<String>) -> Self {
        Job {
            state,
            job: None,
            url: None,
            report: None,
            failed_tasks: Vec::new(),
            note: Some(note.into()),
        }
    }

    fn found(client: &ripple::Client, job: RippleJob) -> Self {
        Job {
            state: BuildState::of(&job),
            url: Some(client.job_url(&job)),
            job: Some(job),
            report: None,
            failed_tasks: Vec::new(),
            note: None,
        }
    }

    /// Its failed components' errors within `caps` (none for a superseded build: nothing in the change failed).
    pub(super) fn errors(&self, caps: &ripple_errors::Caps) -> ripple_errors::Errors {
        let failed = self
            .report
            .as_ref()
            .filter(|_| self.state != BuildState::Superseded)
            .map(|r| r.failed.as_slice())
            .unwrap_or_default();
        ripple_errors::collect(failed, &self.failed_tasks, self.url.as_deref(), caps)
    }

    pub(super) fn slug(&self) -> String {
        self.job
            .as_ref()
            .map(|j| {
                j.slug
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| j.id().to_string())
            })
            .unwrap_or_default()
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
                let verb = if j.is_finished() {
                    "took"
                } else {
                    "running for"
                };
                parts.push(format!(
                    "{verb} {}",
                    ripple::format_duration(j.started_at(), j.finished_at())
                ));
            }
        }
        parts.join(" · ")
    }

    /// A component's result in this job: ✅ built, ❌ failed (its tasks), ⏳ building, or nothing when the job
    /// doesn't build it.
    fn component_result(&self, id: &str) -> Option<String> {
        let id = ripple::strip_component_version(id);
        let node = self
            .report
            .as_ref()?
            .nodes
            .iter()
            .find(|n| n.component_ids.iter().any(|c| c == id))?;
        let phase = Some(node.phase.as_str());
        Some(if ripple::is_success_phase(phase) {
            "✅ built".into()
        } else if ripple::is_failed_phase(phase) && self.state == BuildState::Superseded {
            "⏹️ superseded".into()
        } else if ripple::is_failed_phase(phase) {
            match self
                .failed_tasks
                .iter()
                .find(|(c, _)| ripple::strip_component_version(c) == id)
                .map(|(_, t)| t)
                .filter(|t| !t.is_empty())
            {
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
                "errors": ripple_errors::to_json(&j.errors(&ripple_errors::JOB_LOG)),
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

    /// The components the build covered: distinct across its tasks (a task runs per env, each on that env's
    /// components) and what it built or failed.
    fn components(&self) -> usize {
        let r = &self.report;
        let ids: std::collections::BTreeSet<String> = r
            .tasks
            .iter()
            .flat_map(|t| t.components.iter().map(|(id, _)| id.to_string()))
            .chain(
                r.built
                    .iter()
                    .chain(&r.failed)
                    .map(|(id, _)| id.to_string()),
            )
            .collect();
        ids.len()
    }

    /// A task's row label: legacy's `[Aspect: Task]`, and the env when it ran for one (a task runs once per env).
    pub fn task_label(t: &bit_core::local_build::TaskRun) -> String {
        match t.env.as_deref() {
            Some(env) => format!("{} ({env})", t.label()),
            None => t.label(),
        }
    }

    /// `success · 2/2 built · tests skipped · took 12.3s`
    pub fn line(&self) -> String {
        let mut parts = vec![
            if self.ok() { "success" } else { "failed" }.to_string(),
            format!("{}/{} built", self.report.built.len(), self.components()),
        ];
        if !self.report.warnings.is_empty() {
            parts.push(format!(
                "{} with test failures allowed by --loose",
                self.report.warnings.len()
            ));
        }
        if !self.tests {
            parts.push("tests skipped".into());
        }
        parts.push(format!(
            "took {}",
            crate::progress_view::duration(Duration::from_millis(self.report.ms as u64))
        ));
        parts.join(" · ")
    }

    /// A task's result: `✅ 2/2 · 1.2s`, `❌ 1 failed · 3.4s`, `➖ not run: why`.
    pub fn task_result(&self, t: &bit_core::local_build::TaskRun) -> String {
        let time = crate::progress_view::duration(Duration::from_millis(t.ms()));
        let failed = t.failed().count();
        match &t.skipped {
            Some(why) => format!("➖ not run: {why}"),
            None if failed == 0 => {
                format!("✅ {}/{} · {time}", t.components.len(), t.components.len())
            }
            None if self.loose && t.is_loose_task() => {
                format!("⚠️ {failed} failed, allowed by --loose · {time}")
            }
            None => format!("❌ {failed} failed · {time}"),
        }
    }

    /// A component's result: ✅ built, ❌ failed (its failed tasks), ⚠️ built with tests failing (`--loose`), or
    /// nothing when the build didn't include it.
    fn component_result(&self, id: &str) -> Option<String> {
        let mine = |t: &&bit_core::local_build::TaskRun| {
            t.components
                .iter()
                .any(|(c, e)| c.to_string() == id && !e.is_empty())
        };
        let failed: Vec<String> = self
            .report
            .tasks
            .iter()
            .filter(mine)
            .map(|t| t.name.clone())
            .collect();
        if self.report.built.iter().any(|(c, _)| c.to_string() == id) {
            return Some(if failed.is_empty() {
                "✅ built".into()
            } else {
                format!("⚠️ built, {} failed (--loose)", failed.join(", "))
            });
        }
        self.report
            .tasks
            .iter()
            .any(|t| t.components.iter().any(|(c, _)| c.to_string() == id))
            .then(|| {
                if failed.is_empty() {
                    "❌ failed".into()
                } else {
                    format!("❌ failed: {}", failed.join(", "))
                }
            })
    }

    /// The comment's section: where the build ran, and its tasks with their results and timings, folded.
    fn markdown(&self, command: &str) -> String {
        let mut md = format!(
            "**Build** ran in this CI job (`bitx ci {command} --build`), not on Ripple CI: {}\n\n",
            self.line()
        );
        let mut table = String::from("| Task | Result |\n|---|---|\n");
        for t in &self.report.tasks {
            let env = t
                .env
                .as_deref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default();
            table.push_str(&format!(
                "| `{}`{env} | {} |\n",
                t.id(),
                self.task_result(t)
            ));
        }
        md.push_str(&format!(
            "<details><summary>{}</summary>\n\n{table}\n</details>\n\n",
            if self.report.tasks.len() == 1 {
                "1 task".to_string()
            } else {
                format!("{} tasks", self.report.tasks.len())
            }
        ));
        md
    }

    /// Each unit's failed tasks: an excerpt of the errors, folded, and where the whole log is.
    pub fn failure_details(&self, full_log: Option<&str>) -> String {
        let mut md = String::new();
        for t in &self.report.tasks {
            for (id, errors) in t.failed() {
                let lines: Vec<String> = errors
                    .iter()
                    .flat_map(|e| e.lines().map(String::from))
                    .collect();
                let (mark, allowed) = if self.loose && t.is_loose_task() {
                    ("⚠️", " (allowed by --loose)")
                } else {
                    ("❌", "")
                };
                md.push_str(&excerpt(
                    &format!(
                        "{mark} {} · {}{allowed}",
                        imd::code(&id.to_string()),
                        imd::code(&t.id())
                    ),
                    &lines,
                    full_log.map(|u| ("the job log", u)),
                ));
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
pub(super) fn report(
    st: &Style,
    r: Result<()>,
    sum: &mut Summary,
    opts: &ReportOptions,
) -> Result<()> {
    // a release run (the default branch's): its export's Ripple CI build is looked at, or waited for
    let Some(target) = sum.pull.clone() else {
        return check_release(st, r, sum, opts);
    };
    if opts.dry_run {
        if r.is_ok() {
            note(st, "dry-run: nothing posted to the pull request");
        }
        return r;
    }
    let gh = pr_host();
    if let Err(e) = &r {
        // the run failed: no build to wait for, the pull request gets the failure
        match &gh {
            Ok(gh) => {
                let mut b = Build {
                    build: Job::none(BuildState::NoJob, "the run failed"),
                    simulation: None,
                    comment: None,
                    check: None,
                };
                post(
                    st,
                    gh.as_ref(),
                    sum,
                    &target,
                    &mut b,
                    &mut Posted::default(),
                    Some(&format!("{e:#}")),
                );
            }
            // said: the pull request gets nothing, and the job's log is where the failure shows
            Err(why) => note(
                st,
                &format!(
                    "the run failed and the pull request's comment and check aren't posted: {why}"
                ),
            ),
        }
        return r;
    }
    if opts.no_export {
        let what = if sum.local_build.is_some() {
            "this job's build"
        } else {
            "nothing was exported (--no-export)"
        };
        let mut b = Build {
            build: Job::none(BuildState::NoJob, what),
            simulation: None,
            comment: None,
            check: None,
        };
        match &gh {
            Ok(gh) => post(
                st,
                gh.as_ref(),
                sum,
                &target,
                &mut b,
                &mut Posted::default(),
                None,
            ),
            Err(why) => note(
                st,
                &format!("the pull request's comment and check aren't posted: {why}"),
            ),
        }
        sum.build = Some(b);
        return Ok(());
    }
    if !opts.wait && gh.is_err() {
        if let Err(why) = &gh {
            note(
                st,
                &format!("the pull request's comment and check aren't posted: {why}"),
            );
        }
        return Ok(());
    }
    // built in this job (`--build`): the report is that build; Ripple CI is waited for only with `--wait`
    if sum.local_build.is_some() && !opts.wait {
        let mut b = Build {
            build: Job::none(
                BuildState::NoJob,
                "not waited for: the build ran in this CI job",
            ),
            simulation: None,
            comment: None,
            check: None,
        };
        if let Ok(gh) = &gh {
            post(
                st,
                gh.as_ref(),
                sum,
                &target,
                &mut b,
                &mut Posted::default(),
                None,
            );
        }
        sum.build = Some(b);
        return Ok(());
    }
    sum.phase("ripple ci");
    section(st, "🌊 Ripple CI");
    let started = Instant::now();
    // (its reads aren't asked again past --wait-timeout)
    let client = ripple::Client::new()
        .map(|c| c.with_deadline(started + opts.timeout))
        .map_err(|e| format!("{e:#}"));
    // `--wait` gates the run on Ripple CI: without a bit.cloud login it can't, and the run fails (after the report)
    // when the export went to bit.cloud
    let no_login = client.as_ref().is_ok_and(|c| !c.logged_in());
    let client = client.and_then(|c| {
        if c.logged_in() {
            Ok(c)
        } else {
            Err("not logged in to bit.cloud".into())
        }
    });
    let owner = owner_of(sum.lane.as_deref().unwrap_or_default());
    let build = match &client {
        Ok(c) => find_build(st, c, sum, opts, started, &owner),
        Err(why) => {
            println!(" {} can't read Ripple CI: {why}", st.yellow("⚠"));
            Job::none(BuildState::Unknown, why.clone())
        }
    };
    let mut b = Build {
        build,
        simulation: None,
        comment: None,
        check: None,
    };
    if let (Ok(c), true) = (&client, opts.simulate) {
        b.simulation = Some(start_simulation(st, c, sum));
    }
    let mut posted = Posted::default();
    let waiting = opts.wait && b.state() == BuildState::Running;
    match &gh {
        Ok(gh) => post(st, gh.as_ref(), sum, &target, &mut b, &mut posted, None),
        Err(why) => {
            note(
                st,
                &format!("the pull request's comment and check aren't posted: {why}"),
            );
            b.comment = Some(format!("skipped: {why}"));
            b.check = b.comment.clone();
        }
    }
    if let (Ok(c), true) = (&client, waiting) {
        b.build = wait(st, c, b.build, opts, started, "build", &owner);
        if let Some(lane) = &sum.lane {
            supersede(&mut b.build, lane);
        }
        if let Some(s) = b.simulation.take() {
            b.simulation = Some(wait(st, c, s, opts, started, "simulation", &owner));
        }
        if let Ok(gh) = &gh {
            post(st, gh.as_ref(), sum, &target, &mut b, &mut posted, None);
        }
    }
    print_build(st, &b, true);
    let state = b.state();
    let denied = is_denied(&b.build);
    if denied && !opts.wait {
        unreadable_warning(&b.build);
    }
    sum.build = Some(b);
    match state {
        _ if fails_without_login(opts.wait, no_login, sum) => Err(anyhow!("{}", NO_LOGIN_FOR_WAIT)),
        BuildState::Failed => Err(anyhow!("the Ripple CI build failed: {}", failed_list(sum))),
        BuildState::Unknown if denied && opts.wait => Err(anyhow!("{}", denied_for_wait(&owner))),
        BuildState::TimedOut => Err(anyhow!(
            "the Ripple CI build didn't finish within --wait-timeout {}",
            crate::progress_view::duration(opts.timeout)
        )),
        BuildState::Stopped if opts.wait => Err(anyhow!("the Ripple CI build was stopped")),
        _ => Ok(()),
    }
}

/// Whether the run fails for want of a bit.cloud login: `--wait` asked for the Ripple CI build of an export that went
/// to bit.cloud. An export to a scope directory or a self-hosted scope server has no Ripple CI build to wait for.
fn fails_without_login(wait: bool, no_login: bool, sum: &Summary) -> bool {
    wait && no_login && sum.exported.iter().any(|(_, at)| at == "bit.cloud")
}

/// Why `--wait` fails without a bit.cloud login.
pub(super) const NO_LOGIN_FOR_WAIT: &str = "--wait needs a bit.cloud login to read the Ripple CI build, and there's none: set the BIT_CLOUD_TOKEN environment variable (a bit.cloud access token; BIT_CONFIG_USER_TOKEN works too) in the CI job, or run `bitx login`. Without --wait the run doesn't fail for want of a login";

/// The failed components of the build and the simulation, for the run's error.
fn failed_list(sum: &Summary) -> String {
    sum.build.as_ref().map(failed_list_of).unwrap_or_default()
}

fn failed_list_of(b: &Build) -> String {
    let ids: Vec<String> = [Some(&b.build), b.simulation.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|j| j.report.as_ref())
        .flat_map(|r| r.failed_components())
        .collect();
    if ids.is_empty() {
        "see the job's page".into()
    } else {
        ids.join(", ")
    }
}

/// The Ripple CI job of the run's export: the export's own (by slug), else the lane's latest. When waiting for an
/// export that just happened, a job not there yet is looked for again until the timeout.
fn find_build(
    st: &Style,
    client: &ripple::Client,
    sum: &Summary,
    opts: &ReportOptions,
    started: Instant,
    owner: &str,
) -> Job {
    let Some(lane) = sum.lane.clone() else {
        return Job::none(BuildState::NoJob, "no lane");
    };
    let exported = !sum.exported.is_empty();
    // nothing in the export for Ripple CI to build: no job to wait for (nor an older one of the lane to report)
    if let Some(why) = nothing_to_build(sum) {
        println!(" {} {why}", st.green("✓"));
        return Job::none(BuildState::NoJob, why);
    }
    loop {
        let found = if sum.ripple_jobs.is_empty() {
            client.find_latest_job_for_lane(&lane, None)
        } else {
            client.find_job_for_export(&sum.ripple_jobs)
        };
        match found {
            Ok(Some(job)) => {
                // a lane's job list has no CI graph: a finished one is read in full for its results
                let job = if job.is_finished() && job.ci_graph.is_none() {
                    client.get_job(job.id()).ok().flatten().unwrap_or(job)
                } else {
                    job
                };
                let mut j = Job::found(client, job);
                println!(
                    " {} Ripple CI job {}  {}",
                    st.cyan("◆"),
                    j.slug(),
                    st.dim(j.url.as_deref().unwrap_or(""))
                );
                if j.state != BuildState::Running {
                    read_results(client, &mut j);
                    supersede(&mut j, &lane);
                }
                return j;
            }
            Ok(None)
                if opts.wait && exported && started.elapsed() + opts.interval < opts.timeout =>
            {
                note(st, "waiting for Ripple CI to start the export's job");
                std::thread::sleep(opts.interval);
            }
            Ok(None) => {
                let why = if exported {
                    "Ripple CI started no job for the export"
                } else {
                    "nothing exported, and the lane has no Ripple CI job"
                };
                note(st, why);
                return Job::none(
                    if opts.wait && exported {
                        BuildState::TimedOut
                    } else {
                        BuildState::NoJob
                    },
                    why,
                );
            }
            Err(e) => {
                // nothing exported: no new build to report either way (and maybe no lane to link to), whatever
                // kept bitx from reading Ripple CI
                if !exported {
                    note(st, "nothing exported: no new Ripple CI build");
                    return Job::none(BuildState::NoJob, "nothing exported");
                }
                println!(" {} couldn't find the Ripple CI job: {e:#}", st.yellow("⚠"));
                let why = ripple_unreadable_reason(&format!("{e:#}"), owner);
                return Job {
                    url: Some(lane_ripple_url(client, &lane)),
                    ..Job::none(BuildState::Unknown, why)
                };
            }
        }
    }
}

/// Why Ripple CI has nothing to build in the run's export (None: it has): every version exported deletes its
/// component - Ripple CI starts no job for a removed version - or bit.cloud answered the export, listing no job
/// (it started none: a deprecation, ...). Waiting for a job then would wait for nothing until `--wait-timeout`.
/// A job bit.cloud says it started is always looked for, whatever the export holds.
fn nothing_to_build(sum: &Summary) -> Option<&'static str> {
    if sum.exported.is_empty() || !sum.ripple_jobs.is_empty() {
        return None;
    }
    if !sum.components.is_empty()
        && sum
            .components
            .iter()
            .chain(&sum.dependents)
            .all(|r| r.removed)
    {
        return Some("nothing for Ripple CI to build: the export only deletes components");
    }
    if sum.ripple_answered && sum.ripple_jobs.is_empty() {
        return Some(
            "nothing for Ripple CI to build: bit.cloud started no Ripple CI job for the export",
        );
    }
    None
}

/// Why a superseded build ended as it did, for the pull request and the job's log.
const SUPERSEDED: &str = "the pull request was merged (or closed) and its lane archived while Ripple CI built it: the lane's build was superseded";

/// A failed build whose every failed container failed only because the lane isn't on its scope any more (`lane "…"
/// was not found`), and the scope confirms it's gone: the lane was archived while Ripple CI built it - the pull
/// request merged, the merge run archiving it - so the build is superseded, not failed, and nothing in the change is
/// to blame. A lane still there, or a scope that can't say, keeps the failure: a passing "not found" hides nothing.
fn supersede(j: &mut Job, lane: &str) {
    if j.state != BuildState::Failed {
        return;
    }
    let name = lane.split_once('/').map_or(lane, |(_, n)| n);
    let gone = format!("lane \"{name}\" was not found");
    let Some(r) = &j.report else { return };
    if !r.failed.is_empty()
        && r.failed.iter().all(|f| {
            f.log
                .as_ref()
                .is_some_and(|l| l.iter().any(|m| m.contains(&gone)))
        })
        && LaneId::parse(lane).is_some_and(|l| matches!(super::remote_has_lane(&l), Ok(false)))
    {
        j.state = BuildState::Superseded;
        j.note = Some(SUPERSEDED.into());
    }
}

/// Why Ripple CI couldn't be read, for the pull request: bit.cloud refusing the token is said plainly, naming the
/// owner whose jobs it can't read, with the fix ([`DENIED`]); anything else is the error's first line.
fn ripple_unreadable_reason(e: &str, owner: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("access denied") || l.contains("unauthorized") || l.contains("forbidden") {
        format!("the token can't read Ripple CI for {owner}{DENIED}")
    } else {
        e.to_string()
    }
}

/// How a refused Ripple CI read ends its reason: the fix.
const DENIED: &str = ": set BIT_CLOUD_TOKEN to a token with Ripple access";

/// Whether bit.cloud refused the token reading the job.
fn is_denied(j: &Job) -> bool {
    j.state == BuildState::Unknown && j.note.as_deref().is_some_and(|n| n.contains(DENIED))
}

/// The bit.cloud owner of a lane or scope (`acme.shop/fix` -> `acme`).
fn owner_of(lane_or_scope: &str) -> String {
    lane_or_scope
        .split('/')
        .next()
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string()
}

/// Why `--wait` fails when bit.cloud refuses the token reading Ripple CI.
fn denied_for_wait(owner: &str) -> String {
    format!("--wait needs to read the Ripple CI build, and bit.cloud refused: the token can't read Ripple CI for {owner}{DENIED}. Without --wait the run warns instead")
}

/// A warning annotation (and its line in the log): the job couldn't be read.
fn unreadable_warning(j: &Job) {
    let mut message = j
        .note
        .clone()
        .unwrap_or_else(|| "Ripple CI couldn't be read".into());
    if let Some(u) = &j.url {
        message.push_str(&format!("\n{u}"));
    }
    bit_core::ci_format::annotate(&bit_core::ci_format::Annotation {
        level: bit_core::ci_format::Level::Warning,
        file: None,
        line: None,
        col: None,
        code: None,
        title: "Ripple CI not checked".into(),
        message: redact(&message),
    });
}

/// How long a release run without `--wait` looks at its Ripple CI job (its read, and a failed one's logs).
const RELEASE_PEEK: Duration = Duration::from_secs(20);

/// A release run (the default branch's `ci merge`, `ci run` on a push to it, the release pull request's merge),
/// after its export and commit-back: the Ripple CI job its export started. Without `--wait`, one bounded look - a
/// failed build, or one that can't be read, is a warning (annotation and summary, with the job's link and errors),
/// never the run's failure. With `--wait` the job is waited for, and a failed build fails the run - after the
/// commit-back, so the repository is never behind the scope. Nothing exported, or bit.cloud naming no job: nothing
/// to check - except a rerun with `--wait` whose commit an earlier attempt released (its soft tags found already
/// released, [`super::SETTLED`]): Ripple CI is asked again. A job proven to be that release's (it built every
/// released version) is judged as the export's would be; anything else - another release's job, an older one, a read
/// bit.cloud refuses - is a warning, never the run's failure nor a wait.
pub(super) fn check_release(
    st: &Style,
    r: Result<()>,
    sum: &mut Summary,
    opts: &ReportOptions,
) -> Result<()> {
    if r.is_err() || opts.dry_run || sum.pull.is_some() || sum.lane.as_deref() != Some("main") {
        return r;
    }
    let settled: Vec<String> = super::SETTLED.lock().map(|s| s.clone()).unwrap_or_default();
    let rerun_scope = (sum.exported.is_empty() && opts.wait && is_rerun() && !settled.is_empty())
        .then(|| {
            ws().ok()
                .and_then(|w| w.default_scope().ok().flatten())
                .map(|s| s.to_string())
        })
        .flatten();
    if sum.exported.is_empty() && rerun_scope.is_none() {
        return r;
    }
    if rerun_scope.is_none() {
        if let Some(why) = nothing_to_build(sum) {
            note(st, why);
            return r;
        }
        // (an export bit.cloud didn't answer - another remote - names no job: no Ripple CI build to look for)
        if sum.ripple_jobs.is_empty() {
            return r;
        }
    }
    sum.phase("ripple ci");
    section(st, "🌊 Ripple CI");
    let started = Instant::now();
    let budget = if opts.wait {
        opts.timeout
    } else {
        RELEASE_PEEK
    };
    let owner = owner_of(
        rerun_scope
            .as_deref()
            .or(sum.exported.first().map(|(s, _)| s.as_str()))
            .unwrap_or_default(),
    );
    let client = ripple::Client::new()
        .map(|c| c.with_deadline(started + budget))
        .map_err(|e| format!("{e:#}"));
    let no_login = client.as_ref().is_ok_and(|c| !c.logged_in());
    let mut proven = rerun_scope.is_none();
    let mut job = match &client {
        Ok(c) if c.logged_in() => match &rerun_scope {
            Some(scope) => {
                let (j, p) = find_rerun_job(st, c, scope, &owner, &settled);
                proven = p;
                j
            }
            None => find_release_job(st, c, sum, opts, started, &owner),
        },
        Ok(_) => Job::none(BuildState::Unknown, "not logged in to bit.cloud"),
        Err(why) => Job::none(BuildState::Unknown, why.clone()),
    };
    // a rerun's job not proven to be this release's: said, as a warning - never a wait, nor the run's failure
    if !proven {
        rerun_unproven_warning(st, &job, rerun_scope.as_deref().unwrap_or_default());
        return r;
    }
    if let (Ok(c), true) = (&client, opts.wait && job.state == BuildState::Running) {
        job = wait(st, c, job, opts, started, "build", &owner);
    }
    let b = Build {
        build: job,
        simulation: None,
        comment: None,
        check: None,
    };
    print_build(st, &b, opts.wait);
    let state = b.build.state;
    let denied = is_denied(&b.build);
    let url = b.build.url.clone().unwrap_or_default();
    if !opts.wait {
        match state {
            BuildState::Failed => {
                let message = format!("the release's export built with errors on Ripple CI (the run passes without --wait): {}\n{url}", failed_list_of(&b));
                bit_core::ci_format::annotate(&bit_core::ci_format::Annotation {
                    level: bit_core::ci_format::Level::Warning,
                    file: None,
                    line: None,
                    col: None,
                    code: None,
                    title: "Ripple CI failed for the release".into(),
                    message,
                });
            }
            BuildState::Unknown => {
                println!(
                    " {} Ripple CI not checked: {}",
                    st.yellow("⚠"),
                    b.build.note.as_deref().unwrap_or_default()
                );
                unreadable_warning(&b.build);
            }
            BuildState::Running => note(
                st,
                &format!("Ripple CI is still building the release (--wait waits for it): {url}"),
            ),
            _ => {}
        }
    }
    let no_job = b
        .build
        .job
        .is_none()
        .then(|| b.build.note.clone().unwrap_or_default());
    sum.build = Some(b);
    if !opts.wait {
        return Ok(());
    }
    match state {
        BuildState::Failed => Err(anyhow!(
            "the Ripple CI build of the release failed: {}",
            failed_list(sum)
        )),
        BuildState::TimedOut if no_job.is_some() => Err(anyhow!("{}", no_job.unwrap_or_default())),
        BuildState::TimedOut => Err(anyhow!(
            "the Ripple CI build of the release didn't finish within --wait-timeout {}",
            crate::progress_view::duration(opts.timeout)
        )),
        BuildState::Stopped => Err(anyhow!("the Ripple CI build of the release was stopped")),
        BuildState::Unknown if denied => Err(anyhow!("{}", denied_for_wait(&owner))),
        _ if fails_without_login(true, no_login, sum) => Err(anyhow!("{NO_LOGIN_FOR_WAIT}")),
        _ => Ok(()),
    }
}

/// How long a release's `--wait` looks for the job bit.cloud named before giving up on it (whatever --wait-timeout):
/// Ripple CI shows a job it started within seconds.
const RELEASE_JOB_APPEARS: Duration = Duration::from_secs(300);

/// The Ripple CI job a release's export started (by the slug bit.cloud answered with): with `--wait`, one not there
/// yet is looked for again, until the timeout or `RELEASE_JOB_APPEARS`. (An export bit.cloud named no job for never
/// gets here: nothing is waited for.)
fn find_release_job(
    st: &Style,
    client: &ripple::Client,
    sum: &Summary,
    opts: &ReportOptions,
    started: Instant,
    owner: &str,
) -> Job {
    loop {
        match client.find_job_for_export(&sum.ripple_jobs) {
            Ok(Some(job)) => {
                let job = if job.is_finished() && job.ci_graph.is_none() {
                    client.get_job(job.id()).ok().flatten().unwrap_or(job)
                } else {
                    job
                };
                let mut j = Job::found(client, job);
                println!(
                    " {} Ripple CI job {}  {}",
                    st.cyan("◆"),
                    j.slug(),
                    st.dim(j.url.as_deref().unwrap_or(""))
                );
                if j.state != BuildState::Running {
                    read_results(client, &mut j);
                }
                return j;
            }
            Ok(None)
                if opts.wait
                    && started.elapsed() + opts.interval
                        < opts.timeout.min(RELEASE_JOB_APPEARS) =>
            {
                note(st, "waiting for Ripple CI to show the export's job");
                std::thread::sleep(opts.interval);
            }
            Ok(None) => {
                return Job::none(
                    if opts.wait {
                        BuildState::TimedOut
                    } else {
                        BuildState::NoJob
                    },
                    format!(
                        "Ripple CI doesn't show the job bit.cloud named for the export ({})",
                        sum.ripple_jobs.join(", ")
                    ),
                )
            }
            Err(e) => {
                println!(" {} couldn't read the Ripple CI job: {e:#}", st.yellow("⚠"));
                return Job::none(
                    BuildState::Unknown,
                    ripple_unreadable_reason(&format!("{e:#}"), owner),
                );
            }
        }
    }
}

/// Whether this run is a rerun of an earlier one (GitHub Actions' `GITHUB_RUN_ATTEMPT` above 1).
fn is_rerun() -> bool {
    std::env::var("GITHUB_RUN_ATTEMPT")
        .ok()
        .and_then(|a| a.trim().parse::<u32>().ok())
        .is_some_and(|n| n > 1)
}

/// A rerun's release build: among the scope's latest Ripple CI jobs on main (no simulation, no lane's), the one that
/// built every version `settled` names - proven to be this commit's release (`true`). Else the latest, unproven
/// (`false`); a read that fails is unproven too.
fn find_rerun_job(
    st: &Style,
    client: &ripple::Client,
    scope: &str,
    owner: &str,
    settled: &[String],
) -> (Job, bool) {
    note(
        st,
        "a rerun with nothing new to export: looking for the release's Ripple CI build",
    );
    let filters = ripple::JobFilters {
        scopes: Some(vec![scope.to_string()]),
        ..Default::default()
    };
    let jobs = match client.list_jobs(&filters, 20, None) {
        Ok(jobs) => jobs,
        Err(e) => {
            return (
                Job::none(
                    BuildState::Unknown,
                    ripple_unreadable_reason(&format!("{e:#}"), owner),
                ),
                false,
            )
        }
    };
    let on_main = |j: &ripple::RippleJob| {
        !j.simulation.unwrap_or(false)
            && j.lane_id
                .as_deref()
                .is_none_or(|l| l.is_empty() || l == "main" || l.ends_with("/main"))
    };
    let mut latest: Option<ripple::RippleJob> = None;
    for job in jobs.into_iter().filter(on_main).take(5) {
        let job = client.get_job(job.id()).ok().flatten().unwrap_or(job);
        if builds_release(&job, settled) {
            let mut j = Job::found(client, job);
            println!(
                " {} Ripple CI job {}  {}",
                st.cyan("◆"),
                j.slug(),
                st.dim(j.url.as_deref().unwrap_or(""))
            );
            if j.state != BuildState::Running {
                read_results(client, &mut j);
            }
            return (j, true);
        }
        latest.get_or_insert(job);
    }
    match latest {
        Some(job) => (Job::found(client, job), false),
        None => (
            Job::none(
                BuildState::NoJob,
                format!("Ripple CI shows no release build of {scope}"),
            ),
            false,
        ),
    }
}

/// Whether a job built every one of the release's versions (`id@version`): its CI graph lists them all.
fn builds_release(job: &ripple::RippleJob, settled: &[String]) -> bool {
    let built: Vec<String> = ripple::ci_graph_nodes(job)
        .into_iter()
        .flat_map(|n| n.versioned_ids)
        .collect();
    !settled.is_empty() && settled.iter().all(|v| built.contains(v))
}

/// A rerun's Ripple CI job that can't be proven to be this release's: a warning annotation when it failed, can't be
/// read or isn't done (it may be another release's or an older one), a note otherwise. Never the run's failure.
fn rerun_unproven_warning(st: &Style, j: &Job, scope: &str) {
    let what = match j.state {
        BuildState::Failed => "failed",
        BuildState::Running => "is still running",
        BuildState::TimedOut | BuildState::Stopped => "didn't finish",
        BuildState::Unknown => "couldn't be read",
        _ => {
            note(
                st,
                &format!(
                    "no Ripple CI build of {scope} is proven to be this release's: not checked"
                ),
            );
            return;
        }
    };
    let mut message = format!("this rerun released nothing new, and the latest Ripple CI release build of {scope} {what}; it can't be matched to this commit's release, so the run doesn't fail for it");
    if let Some(n) = &j.note {
        message.push_str(&format!(": {n}"));
    }
    if let Some(u) = &j.url {
        message.push_str(&format!("\n{u}"));
    }
    println!(
        " {} {}",
        st.yellow("⚠"),
        message.lines().next().unwrap_or_default()
    );
    bit_core::ci_format::annotate(&bit_core::ci_format::Annotation {
        level: bit_core::ci_format::Level::Warning,
        file: None,
        line: None,
        col: None,
        code: None,
        title: "Ripple CI not checked for the rerun".into(),
        message: redact(&message),
    });
}

/// The lane's Ripple CI page on bit.cloud (its builds), for a status bitx couldn't read itself.
fn lane_ripple_url(client: &ripple::Client, lane: &str) -> String {
    match lane.split_once('/') {
        Some((scope, name)) => format!(
            "https://{}/{}/~lane/{name}/~ripple-ci",
            client.cloud_domain(),
            scope.replace('.', "/")
        ),
        None => format!("https://{}/ripple-ci", client.cloud_domain()),
    }
}

/// `--simulate`: a Ripple simulation of the lane's dependents in its own scope (`bitx ripple simulate`), when the run
/// exported something - a rerun with nothing new doesn't start (and bill) another one.
fn start_simulation(st: &Style, client: &ripple::Client, sum: &Summary) -> Job {
    let Some(lane) = sum.lane.clone() else {
        return Job::none(BuildState::NoJob, "no lane");
    };
    if sum.exported.is_empty() {
        note(st, "--simulate: nothing exported, no simulation started");
        return Job::none(BuildState::NoJob, "nothing exported");
    }
    let scope = lane.split('/').next().unwrap_or_default().to_string();
    let network = ripple::SimulateNetwork {
        scope_ids: Some(vec![scope]),
        ..Default::default()
    };
    match client.simulate_lane(&lane, &network) {
        Ok(Some(job)) => {
            let j = Job::found(client, job);
            println!(
                " {} Ripple CI simulation {} of the dependents in {}  {}",
                st.cyan("◆"),
                j.slug(),
                network.describe(),
                st.dim(j.url.as_deref().unwrap_or(""))
            );
            j
        }
        Ok(None) => Job::none(BuildState::NoJob, "Ripple CI started no simulation"),
        Err(e) => {
            println!(
                " {} couldn't start the Ripple CI simulation: {e:#}",
                st.yellow("⚠")
            );
            Job::none(BuildState::Unknown, format!("{e:#}"))
        }
    }
}

/// Wait for a running job until the run's `--wait-timeout`, a line per phase change (and every minute); then its
/// results.
#[allow(clippy::too_many_arguments)]
fn wait(
    st: &Style,
    client: &ripple::Client,
    mut j: Job,
    opts: &ReportOptions,
    started: Instant,
    what: &str,
    owner: &str,
) -> Job {
    let Some(id) = j
        .job
        .as_ref()
        .map(|x| x.id().to_string())
        .filter(|_| j.state == BuildState::Running)
    else {
        return j;
    };
    let left = opts.timeout.saturating_sub(started.elapsed());
    let mut last: Option<(String, Instant)> = None;
    let r = client.wait_for_job(&id, opts.interval, left, |job| {
        let phase = job.phase().unwrap_or("PENDING").to_string();
        let due = last
            .as_ref()
            .is_none_or(|(p, t)| *p != phase || t.elapsed() >= Duration::from_secs(60));
        if due {
            let nodes = ripple::ci_graph_nodes(job);
            let built: usize = nodes
                .iter()
                .filter(|n| ripple::is_success_phase(Some(&n.phase)))
                .map(|n| n.component_ids.len())
                .sum();
            let total: usize = nodes.iter().map(|n| n.component_ids.len()).sum();
            let progress = if total > 0 {
                format!(" · {built}/{total} built")
            } else {
                String::new()
            };
            println!(
                "   {} {what} {}{progress}  {}",
                st.dim("⏳"),
                phase.to_lowercase(),
                st.dim(&crate::progress_view::duration(started.elapsed()))
            );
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
            j.note = Some(format!(
                "not finished after {}",
                crate::progress_view::duration(opts.timeout)
            ));
            if let Ok(Some(job)) = client.get_job(&id) {
                j.job = Some(job);
                read_results(client, &mut j);
            }
        }
        Err(e) => {
            println!(
                " {} lost track of the Ripple CI {what}: {e:#}",
                st.yellow("⚠")
            );
            j.state = BuildState::Unknown;
            j.note = Some(ripple_unreadable_reason(&format!("{e:#}"), owner));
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
            let tasks = client
                .component_build_summary(job, &id)
                .ok()
                .flatten()
                .and_then(|s| s.tasks)
                .unwrap_or_default();
            let failed = tasks
                .into_iter()
                .filter(|t| {
                    ripple::is_failed_phase(t.status.as_ref().and_then(|s| s.status.as_deref()))
                })
                .filter_map(|t| t.name)
                .collect();
            (id, failed)
        })
        .collect();
    j.report = Some(report);
}

/// The build's line and its failures' errors in the job log, and the CI's annotations of them: errors when the
/// build gates the run (`gate`), else warnings.
fn print_build(st: &Style, b: &Build, gate: bool) {
    let state = b.state();
    let line = format!("Ripple CI {}", b.line());
    match state {
        BuildState::Success => println!(" {} {}", st.green("✓"), st.bold(&line)),
        BuildState::Failed | BuildState::TimedOut => {
            println!(" {} {}", st.red("✖"), st.bold(&line))
        }
        _ => println!(" {} {line}", st.dim("·")),
    }
    let jobs: Vec<(&str, &Job)> = [
        ("build", Some(&b.build)),
        ("simulation", b.simulation.as_ref()),
    ]
    .into_iter()
    .filter_map(|(w, j)| Some((w, j?)))
    .collect();
    let failed: Vec<(&str, &Job, ripple_errors::Errors)> = jobs
        .iter()
        .map(|(w, j)| (*w, *j, j.errors(&ripple_errors::JOB_LOG)))
        .filter(|(_, _, e)| !e.is_empty())
        .collect();
    if failed.is_empty() {
        return;
    }
    // (the errors are what the reader came for: outside the collapsed Ripple CI group)
    bit_core::ci_format::end_group();
    // (the build log's lines can't run CI commands: see `guarded`)
    let token = (bit_core::ci_format::format() == Some(bit_core::ci_format::Format::GitHub))
        .then(ripple_errors::stop_token);
    let mut lines = Vec::new();
    for (what, _, e) in &failed {
        if *what == "simulation" {
            lines.push(format!(
                " {} the Ripple CI simulation's dependents that break:",
                st.red("✖")
            ));
        }
        for (kind, l) in ripple_errors::log_lines(e) {
            lines.push(match kind {
                Kind::Component => format!("   {}", st.red(&l)),
                Kind::Task => format!("   {}", st.bold(&l)),
                Kind::Error => format!("   {l}"),
                Kind::Note => format!("   {}", st.dim(&l)),
            });
        }
    }
    for l in ripple_errors::guarded(lines, token.as_deref()) {
        println!("{l}");
    }
    // the CI's annotations: the errors with a file and line on it (in this workspace), then one per failed component
    let level = if gate {
        bit_core::ci_format::Level::Error
    } else {
        bit_core::ci_format::Level::Warning
    };
    let located = ws()
        .map(|w| {
            annotate::ripple_annotations(&w, &failed.iter().map(|(_, j, _)| *j).collect::<Vec<_>>())
        })
        .unwrap_or_default();
    for a in located.into_iter().chain(
        failed
            .iter()
            .flat_map(|(_, _, e)| ripple_errors::annotations(e)),
    ) {
        bit_core::ci_format::annotate(&bit_core::ci_format::Annotation { level, ..a });
    }
}

// ------------------------------------------------------------------------------------------------------------------
// the policy

/// `--fail-on`: the API change that fails the "bitx" check run. The run itself never fails on an API change - its
/// lane is exported either way, and the check run is what branch protection reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FailOn {
    #[default]
    Breaking,
    Review,
    Never,
}

impl FailOn {
    fn fails(self, l: Level) -> bool {
        match self {
            FailOn::Breaking => l >= Level::Breaking,
            FailOn::Review => l >= Level::Review,
            FailOn::Never => false,
        }
    }
}

/// `breaking`, `review` or `never`.
pub fn parse_fail_on(s: &str) -> std::result::Result<FailOn, String> {
    match s.trim() {
        "breaking" => Ok(FailOn::Breaking),
        "review" => Ok(FailOn::Review),
        "never" => Ok(FailOn::Never),
        other => Err(format!(
            "\"{other}\" isn't a --fail-on: breaking, review or never"
        )),
    }
}

/// The worst API change the run measured. A deletion the merge records is one to review (its consumers lose it), at
/// most: the check is neutral, as before deletions were reported - only `--fail-on review` fails on it.
fn api_level(sum: &Summary) -> Level {
    let level = sum.impact.as_ref().map(imd::level).unwrap_or(Level::None);
    if sum
        .merge_preview
        .as_ref()
        .is_some_and(|p| !p.deleted.is_empty())
        && level < Level::Review
    {
        return Level::Review;
    }
    level
}

/// The Bump column's previews: what the merge tags of each component with API changes - only those the merge
/// releases, by the branch's commit keyword when it has one (the merge applies it to every component), else by the
/// API change - and its deletions, as patches recording them. Without a merge preview (not a pull request's run):
/// each component's API change.
fn bump_previews(
    sum: &Summary,
    w: &Workspace,
    i: &bit_core::impact::Impact,
) -> std::collections::BTreeMap<String, bit_core::snap::TagPreview> {
    let Some(p) = &sum.merge_preview else {
        return imd::tag_previews(w, i);
    };
    let mut asks = std::collections::BTreeMap::new();
    for (id, c) in i
        .api_changes
        .iter()
        .filter(|(id, c)| !c.is_empty() && p.changed.contains(*id))
    {
        let ask = match &p.keyword {
            Some(kw) => bit_core::snap::PreviewAsk::Release(kw.bump.to_string()),
            None => bit_core::snap::PreviewAsk::Api(bit_core::api::bump(c).to_string()),
        };
        asks.insert(id.clone(), ask);
    }
    // a keyword bumps the changed components without an API change too; a recovered one is released again
    for id in &p.changed {
        if asks.contains_key(id) {
            continue;
        }
        if let Some(kw) = &p.keyword {
            asks.insert(
                id.clone(),
                bit_core::snap::PreviewAsk::Release(kw.bump.to_string()),
            );
        } else if p.recovered.contains(id) {
            // (a recovery re-adds its API: a feature)
            asks.insert(id.clone(), bit_core::snap::PreviewAsk::Api("minor".into()));
        }
    }
    for id in &p.deleted {
        asks.insert(id.clone(), bit_core::snap::PreviewAsk::Deleted);
    }
    bit_core::snap::tag_preview(w, &asks)
}

/// The deletions merging records, for the heading: `🗑️ 1 deleted`.
fn deleted_headline(sum: &Summary) -> Option<String> {
    let n = sum
        .merge_preview
        .as_ref()
        .map(|p| p.deleted.len())
        .filter(|n| *n > 0)?;
    Some(format!("🗑️ {n} deleted"))
}

/// The check run's conclusion (None: in progress): a failed run or build, then the API policy, then a build still
/// running, then neutral when changes need a review, else the build's.
fn conclusion(sum: &Summary, b: &Build, run_error: Option<&str>) -> Option<&'static str> {
    if run_error.is_some() {
        return Some("failure");
    }
    let build = overall(sum, b).conclusion();
    if matches!(build, Some("failure" | "timed_out" | "cancelled")) {
        return build;
    }
    let level = api_level(sum);
    if sum.fail_on.fails(level) {
        return Some("failure");
    }
    // the API wasn't checked: no verdict isn't a pass - a policy on API changes can't be said to hold
    if sum.fail_on != FailOn::Never
        && sum
            .impact
            .as_ref()
            .is_some_and(|i| imd::api_error(i).is_some())
    {
        return Some("failure");
    }
    let build = build?;
    if level == Level::Review {
        return Some("neutral");
    }
    Some(build)
}

// ------------------------------------------------------------------------------------------------------------------
// the markdown

/// The build's part of the heading: `⏳ running on Ripple CI`, `✅ built in CI`, ...
fn build_headline(sum: &Summary, b: &Build) -> String {
    let local_only = sum.local_build.is_some() && b.build.job.is_none();
    match (overall(sum, b), sum.status) {
        (BuildState::Success, _) if local_only => "✅ built in CI".into(),
        (BuildState::Failed, _) if local_only => "❌ build failed in CI".into(),
        (BuildState::NoJob | BuildState::Unknown, "no-changes") => {
            "➖ no new build: nothing new exported".into()
        }
        (BuildState::NoJob, _) if sum.exported.is_empty() => "➖ no Ripple CI job".into(),
        (BuildState::NoJob, _) if nothing_to_build(sum).is_some() => {
            "➖ nothing for Ripple CI to build".into()
        }
        (BuildState::Superseded, _) => {
            "⏹️ Ripple CI build superseded: the pull request was merged".into()
        }
        (BuildState::NoJob, _) => "➖ exported, no Ripple CI job".into(),
        (BuildState::Running, _) => "⏳ running on Ripple CI".into(),
        (BuildState::Success, _) => "✅ Ripple CI passed".into(),
        (BuildState::Failed, _) => "❌ Ripple CI failed".into(),
        (BuildState::Unknown, _) => "➖ Ripple CI not checked".into(),
        (s, _) => format!("{} Ripple CI {}", s.icon(), s.label()),
    }
}

/// The comment's heading after `Bit · `: what the change does to the API, and its build - a failure first.
fn heading(sum: &Summary, b: &Build, run_error: Option<&str>) -> String {
    // (its bump what merging tags, as the Bump column says)
    let api = sum
        .impact
        .as_ref()
        .map(|i| imd::headline_with(i, ws().ok().map(|w| bump_previews(sum, &w, i)).as_ref()));
    // (a pull request that only deletes: its deletion, not "no public API changes")
    let only_deletes = sum
        .impact
        .as_ref()
        .is_some_and(|i| i.api_changes.is_empty())
        && deleted_headline(sum).is_some();
    let api = match (api, deleted_headline(sum)) {
        (_, Some(d)) if only_deletes => Some(d),
        (Some(a), Some(d)) => Some(format!("{a} · {d}")),
        (a, d) => a.or(d),
    };
    // (no API change, but a keyword bumps what merging tags: said, not only "no public API changes")
    let keyword = sum
        .merge_preview
        .as_ref()
        .filter(|p| {
            !p.changed.is_empty()
                && sum
                    .impact
                    .as_ref()
                    .is_some_and(|i| imd::level(i) == Level::None)
        })
        .and_then(|p| p.keyword.as_ref())
        .map(|k| format!("{} bump by keyword", k.bump));
    let remote_deleted = sum
        .merge_preview
        .as_ref()
        .map(|p| p.remote_deleted.len())
        .filter(|n| *n > 0)
        .map(|n| format!("⚠️ {n} deleted on bit.cloud"));
    let recovered = sum
        .merge_preview
        .as_ref()
        .map(|p| p.recovered.len())
        .filter(|n| *n > 0)
        .map(|n| format!("♻️ {n} recovered"));
    let api = [api, keyword, remote_deleted, recovered]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let api = (!api.is_empty()).then(|| api.join(" · "));
    if run_error.is_some() {
        return [Some(format!("❌ `bitx ci {}` failed", sum.command)), api]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
    }
    let build = Some(build_headline(sum, b));
    let failed = matches!(
        overall(sum, b),
        BuildState::Failed | BuildState::TimedOut | BuildState::Stopped
    );
    let parts = if failed { [build, api] } else { [api, build] };
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// The check run's title: the heading as plain text.
fn check_title(sum: &Summary, b: &Build, run_error: Option<&str>) -> String {
    let t = imd::plain(&heading(sum, b, run_error));
    if t.chars().count() > 200 {
        format!("{}…", t.chars().take(199).collect::<String>())
    } else {
        t
    }
}

/// The comment's body (and the check run's summary and the job summary, without the marker): the verdict, the lane
/// and change request, what failed when the run did, the impact, the build, and where the run's log is.
pub(super) fn markdown(sum: &Summary, b: &Build, run_error: Option<&str>) -> String {
    let links = RunLinks::from_env();
    let mut md = format!(
        "{MARKER}\n### {PRODUCT} · {}\n\n",
        heading(sum, b, run_error)
    );
    if let Some(e) = run_error {
        md.push_str(&failure(sum, e, &links));
    }
    md.push_str(&lane_line(sum, run_error));
    md.push_str(&impact_section(sum));
    md.push_str(&merge_notes(sum));
    md.push_str(&build_section(sum, b, &links));
    md.push_str(&review_line(sum));
    md.push_str(&footer(sum, &links));
    redact(&md)
}

/// How a CI export's queued error (bit_core's ExportQueued, said for CI) starts.
const QUEUED: &str = "bit.cloud is busy with another export of ";

/// What this run did to the branch's lane: created, updated on top, reset to a force-pushed branch, ... - a reader
/// of the pull request sees why the lane's history changed.
fn lane_line(sum: &Summary, run_error: Option<&str>) -> String {
    let (Some(lane), Some(s)) = (&sum.lane, &sum.lane_sync) else {
        return String::new();
    };
    // the run failed before its export landed: a lane this run created isn't on bit.cloud; one it was updating or
    // resetting is there as the last run left it
    if let (Some(e), true) = (run_error, sum.exported.is_empty()) {
        let why = if e.starts_with(QUEUED) {
            "this run's export is queued on bit.cloud behind another export of the scope"
        } else {
            "the run failed before its export"
        };
        return match s.mode {
            "created" | "recreated" => {
                format!("**Lane** {} not on bit.cloud: {why}.\n\n", imd::code(lane))
            }
            _ => {
                let was = s
                    .previous
                    .as_deref()
                    .map(|p| format!(" (it still mirrors `{}`)", &p[..7.min(p.len())]))
                    .unwrap_or_default();
                format!(
                    "**Lane** {} not updated on bit.cloud{was}: {why}.\n\n",
                    imd::code(lane)
                )
            }
        };
    }
    let name = match &sum.lane_url {
        Some(u) => format!("[{}]({u})", imd::code(lane)),
        None => imd::code(lane),
    };
    // its change request, when it has one (change requests are opt-in: `--change-request`)
    let cr = match sum
        .change_request
        .as_ref()
        .and_then(|c| Some((c.number?, c.url.clone()?)))
    {
        Some((n, u)) => format!(" · change request [#{n}]({u})"),
        None => String::new(),
    };
    format!("**Lane** {name} {}{cr}.\n\n", s.text)
}

/// Where to review the change on Bit Cloud, when its lane is there: the lane's changes (its change request's page
/// when it has one), the visual compare of its units, and the lane's page with its impact panel.
fn review_line(sum: &Summary) -> String {
    let Some(lane) = &sum.lane_url else {
        return String::new();
    };
    let api = sum
        .change_request
        .as_ref()
        .and_then(|c| c.url.clone())
        .unwrap_or_else(|| format!("{lane}/~changes"));
    format!("**Review on Bit Cloud:** [API]({api}) · [Visual compare]({lane}/~compare) · [Impact]({lane})\n\n")
}

/// What failed, for a reader of the pull request: the build's failures are its own section; an error of the setup
/// (credentials, permissions, the registry, the network) is one sentence, its raw text left to the job log; any
/// other error its first line.
fn failure(sum: &Summary, e: &str, links: &RunLinks) -> String {
    let see = match &links.job_log {
        Some(u) => format!(" [See the job log]({u})."),
        None => " See the job log.".into(),
    };
    if sum.local_build.as_ref().is_some_and(|l| !l.ok()) {
        return format!("The build in this job failed: its failed tasks are below.{see}\n\n");
    }
    // (a build's or the tests' failure is the code's, whatever words its errors have)
    // (and a failed verification's: its issues may name a registry, a network or a 403 - the workspace's, not the run's)
    let code_failure = e.starts_with("tests failed")
        || e.starts_with(VERIFY_FAILED)
        || e.contains("errors were found while running the build pipeline");
    match setup_error(e).filter(|_| !code_failure) {
        Some(sentence) => format!("{sentence}{see}\n\n"),
        None => {
            let during = sum
                .current
                .as_ref()
                .map(|(p, _)| format!(" during {p}"))
                .unwrap_or_default();
            format!(
                "The run failed{during}: {}{see}\n\n{}",
                imd::text(&super::short_reason(e)),
                error_details(e)
            )
        }
    }
}

/// An error's lines after its first, as a code block (at most MAX_FAILURE_LINES): what failed - the failed task, its
/// component and errors at their files, the failed tests and their assertions.
fn error_details(e: &str) -> String {
    let lines: Vec<&str> = e
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .skip(1)
        .collect();
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |i| i + 1);
    let lines = &lines[..end];
    let start = lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(lines.len());
    let lines = &lines[start..];
    if lines.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = lines
        .iter()
        .take(MAX_FAILURE_LINES)
        .map(|l| redact_log(l))
        .collect();
    let mut md = imd::fenced("", &shown.join("\n"));
    if lines.len() > MAX_FAILURE_LINES {
        md.push_str(&format!(
            "… {} more lines in the job log\n",
            lines.len() - MAX_FAILURE_LINES
        ));
    }
    md.push('\n');
    md
}

/// An error of the run's setup rather than of the code, as one sentence: credentials, permissions, the package
/// registry, the network.
fn setup_error(e: &str) -> Option<&'static str> {
    let l = e.to_lowercase();
    let words: std::collections::HashSet<&str> =
        l.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    let any = |phrases: &[&str]| phrases.iter().any(|p| l.contains(p));
    if words.contains("401")
        || any(&[
            "unauthorized",
            "not logged in",
            "invalid token",
            "token expired",
            "expired token",
            "authentication failed",
            "bad credentials",
            "unauthenticated",
        ])
    {
        Some("Bit couldn't authenticate with bit.cloud: check the `BIT_CONFIG_USER_TOKEN` secret.")
    } else if words.contains("403")
        || any(&[
            "forbidden",
            "permission denied",
            "not allowed to",
            "access denied",
            "insufficient permission",
            "no permission",
        ])
    {
        Some("The CI job's token doesn't have permission for this: check its access to the scope, the registry or the repository.")
    } else if any(&[
        "npm err",
        "e404",
        "etarget",
        "no matching version",
        "registry",
    ]) {
        Some("Installing the workspace's dependencies failed: a package registry couldn't provide a package.")
    } else if any(&[
        "enotfound",
        "econnrefused",
        "econnreset",
        "etimedout",
        "eai_again",
        "network",
        "dns",
        "connection refused",
        "could not resolve",
        "certificate",
        "tls handshake",
    ]) {
        Some("A network request failed: bit.cloud or a package registry couldn't be reached.")
    } else {
        None
    }
}

/// The impact's sections (or why it's missing): the same report as `bitx impact --markdown`.
fn impact_section(sum: &Summary) -> String {
    let Some(i) = &sum.impact else {
        return sum
            .impact_note
            .as_ref()
            .map(|n| format!("> ⚠️ Impact unavailable: {}\n\n", imd::text(n)))
            .unwrap_or_default();
    };
    let w = ws().ok();
    let links = w.as_ref().map(imd::cloud_links);
    // the Bump column: what merging tags (the same release types, versions and 0.x reading as `ci merge`, the
    // commit's keyword, only what the merge releases)
    let next = w.as_ref().map(|w| bump_previews(sum, w, i));
    // (a pull request whose merge tags no component - a move, a re-add of what's released - says so in its build
    // section: not also that a component changed)
    let tags_nothing = sum
        .merge_preview
        .as_ref()
        .is_some_and(|p| p.changed.is_empty() && p.deleted.is_empty());
    let o = imd::Options {
        component_url: links.as_ref().map(|f| f as &dyn Fn(&str) -> Option<String>),
        dependents: sum.impact_dependents,
        next: next.as_ref(),
        changed_line: !tags_nothing,
        deleted: sum.merge_preview.as_ref().map(|p| &p.deleted),
        ..Default::default()
    };
    let mut md = imd::body(i, &o);
    // the deletions merging records: a patch each, its scope marking it deleted
    let deleted: Vec<String> = next
        .iter()
        .flatten()
        .filter(|(_, p)| p.deleted)
        .map(|(id, p)| {
            let versions = match (&p.from, &p.to) {
                (Some(f), Some(t)) => format!(" {f} → {t}"),
                _ => String::new(),
            };
            format!("{}{versions}", imd::code(id))
        })
        .collect();
    if !deleted.is_empty() {
        let how = if sum.merge_preview.as_ref().is_some_and(|p| p.release_pr) {
            "the next release pull request records the deletion as a patch; its scope then marks it deleted"
        } else {
            "merging records the deletion as a patch; its scope marks it deleted"
        };
        // (its whole public API is removed: what `bitx impact` calls breaking, said here too - the release is a patch)
        let api = if deleted.len() == 1 {
            "its public API is removed, breaking anything still using it"
        } else {
            "their public APIs are removed, breaking anything still using them"
        };
        md.push_str(&format!(
            "**🗑️ Deleted** ({api}; {how}): {}\n\n",
            deleted.join(", ")
        ));
    }
    // the changes are since the pull request's base; the merge bumps each component from its last version (said
    // under the API changes' Bump column: without one, the keyword's line says what it bumps)
    let bumps = !i.api_changes.is_empty()
        && next
            .as_ref()
            .is_some_and(|n| n.values().any(|p| !p.deleted));
    if let (Some(base), true) = (i.base.as_deref(), bumps) {
        let what = match sum.merge_preview.as_ref() {
            Some(p) if p.release_pr => {
                "what the next release pull request tags, from each component's last version"
                    .to_string()
            }
            Some(MergePreview {
                keyword: Some(kw), ..
            }) => format!("what merging tags - {}", kw.note()),
            _ => "what merging tags, from each component's last version".to_string(),
        };
        md.push_str(&format!(
            "<sub>API changes since {}; Bump: {what}.</sub>\n\n",
            imd::code(base)
        ));
    }
    if let Some(n) = &sum.impact_note {
        md.push_str(&format!(
            "<sub>⚠️ API changes compared with the components' last versions: {}.</sub>\n\n",
            imd::text(n)
        ));
    }
    md
}

/// What merging does beyond the API changes' Bump column: a keyword's bump of the changed components without an
/// API change, components deleted on the remote that merging won't release (and how to bring them back), and
/// recovered ones it releases again.
fn merge_notes(sum: &Summary) -> String {
    let Some(p) = &sum.merge_preview else {
        return String::new();
    };
    let w = ws().ok();
    let empty = bit_core::impact::Impact::default();
    let next = w
        .as_ref()
        .map(|w| bump_previews(sum, w, sum.impact.as_ref().unwrap_or(&empty)))
        .unwrap_or_default();
    let with_api = |id: &str| {
        sum.impact
            .as_ref()
            .is_some_and(|i| i.api_changes.get(id).is_some_and(|c| !c.is_empty()))
    };
    let versions = |id: &str| match next
        .get(id)
        .and_then(|n| Some((n.from.as_ref()?, n.to.as_ref()?, &n.release)))
    {
        Some((f, t, r)) => format!("{} **{r}** · {f} → {t}", imd::code(id)),
        None => imd::code(id),
    };
    let mut md = String::new();
    if let (Some(kw), false) = (&p.keyword, p.release_pr) {
        let listed: Vec<String> = p
            .changed
            .iter()
            .filter(|id| !with_api(id) && !p.recovered.contains(*id))
            .map(|id| versions(id))
            .collect();
        if !listed.is_empty() {
            md.push_str(&format!(
                "**Bump** ({}): {}\n\n",
                kw.note(),
                listed.join(", ")
            ));
        }
    }
    let recovered: Vec<String> = p
        .recovered
        .iter()
        .filter(|id| !with_api(id))
        .map(|id| versions(id))
        .collect();
    if !p.recovered.is_empty() {
        let who = if p.release_pr {
            "the next release pull request releases it again"
        } else {
            "merging releases it again"
        };
        let listed = if recovered.is_empty() {
            p.recovered
                .iter()
                .map(|id| imd::code(id))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            recovered.join(", ")
        };
        md.push_str(&format!("**♻️ Recovered** (deleted on bit.cloud; {who}, bumped from its last version): {listed}\n\n"));
    }
    if !p.remote_deleted.is_empty() {
        let ids: Vec<String> = p.remote_deleted.iter().map(|id| imd::code(id)).collect();
        let first = p
            .remote_deleted
            .iter()
            .next()
            .map(String::as_str)
            .unwrap_or_default();
        md.push_str(&format!(
            "> ⚠️ Deleted on bit.cloud: {} - its last version records the deletion, so merging releases nothing of it. To release it again, run `bitx recover {first}` on this branch and commit the result.\n\n",
            ids.join(", ")
        ));
    }
    md
}

/// A run that snapped nothing, said as the lane's state is: the branch changes no component (no lane), or the lane
/// has its changes already.
fn nothing_to_snap(sum: &Summary) -> &'static str {
    // (merging releases something the lane doesn't snap - a recovery: not "changes no component")
    if sum
        .merge_preview
        .as_ref()
        .is_some_and(|p| !p.changed.is_empty() || !p.deleted.is_empty())
        && matches!(
            sum.lane_sync.as_ref().map(|l| l.mode),
            Some("none" | "emptied")
        )
    {
        return "Nothing to snap on a lane: merging releases what's said above.\n\n";
    }
    match sum.lane_sync.as_ref().map(|l| l.mode) {
        Some("none" | "emptied") => "Nothing to snap: this pull request changes no component.\n\n",
        _ => "Nothing new to snap: the lane already has this pull request's changes.\n\n",
    }
}

/// What was snapped and how it built: in this job (`--build`), on Ripple CI, or both.
fn build_section(sum: &Summary, b: &Build, links: &RunLinks) -> String {
    let local = sum.local_build.as_ref();
    // built in this job, Ripple CI not waited for
    let local_only = local.is_some() && b.build.job.is_none();
    let ripple = b.build.job.is_some() || b.build.report.is_some();
    if sum.components.is_empty() && local.is_none() && !ripple && b.simulation.is_none() {
        return if sum.status == "no-changes" {
            nothing_to_snap(sum).into()
        } else {
            String::new()
        };
    }
    let mut md = "#### Build\n\n".to_string();
    if let Some(l) = local {
        md.push_str(&l.markdown(sum.command));
    }
    if !sum.components.is_empty() {
        let built = b.build.report.is_some() || b.build.state == BuildState::Running;
        let mut head = vec!["Component", "Version"];
        if local.is_some() {
            head.push("Built in CI");
        }
        if built {
            head.push("Ripple CI");
        }
        md.push_str(&format!(
            "| {} |\n|{}\n",
            head.join(" | "),
            "---|".repeat(head.len())
        ));
        for r in &sum.components {
            let mut cells = vec![
                imd::code(&r.id),
                if r.removed {
                    format!("{} 🗑️ deleted", imd::code(&r.version))
                } else {
                    imd::code(&r.version)
                },
            ];
            // (a deletion has nothing to build)
            if let Some(l) = local {
                cells.push(if r.removed {
                    "➖".into()
                } else {
                    l.component_result(&r.id)
                        .unwrap_or_else(|| "➖ not built".into())
                });
            }
            if built && r.removed {
                cells.push("➖".into());
            } else if built {
                cells.push(b.build.component_result(&r.id).unwrap_or_else(|| {
                    if b.build.state == BuildState::Running {
                        "⏳ building".into()
                    } else {
                        "➖ not in the job".into()
                    }
                }));
            }
            md.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
        md.push('\n');
    } else if sum.status == "no-changes" {
        md.push_str(nothing_to_snap(sum));
    }
    if !sum.dependents.is_empty() {
        let deps: Vec<String> = sum
            .dependents
            .iter()
            .map(|r| imd::code(&r.label()))
            .collect();
        md.push_str(&format!(
            "**Dependents** snapped with them: {}\n\n",
            deps.join(", ")
        ));
    }
    if let Some(l) = local {
        md.push_str(&l.failure_details(links.job_log.as_deref()));
    }
    if local_only {
        md.push_str("**Ripple CI** not waited for (`--wait` waits for it too)\n\n");
    }
    for (label, j) in [
        ("Ripple CI", Some(&b.build).filter(|_| !local_only)),
        ("Simulation", b.simulation.as_ref()),
    ] {
        let Some(j) = j else { continue };
        let mut line = match (&j.url, j.job.is_some()) {
            (Some(u), true) => format!("**{label}** [{}]({u}) · {}", j.slug(), j.state.label()),
            (Some(u), false) => format!(
                "**{label}** {} · [builds on bit.cloud]({u})",
                j.state.label()
            ),
            _ => format!("**{label}** {}", j.state.label()),
        };
        let counts = j.counts();
        if !counts.is_empty() {
            line.push_str(&format!(" · {counts}"));
        }
        if let Some(n) = &j.note {
            line.push_str(&format!(" ({})", imd::text(&super::short_reason(n))));
        }
        md.push_str(&line);
        md.push_str("\n\n");
        if label == "Simulation" {
            if let Some(r) = &j.report {
                let failed = r.failed_components();
                if !failed.is_empty() {
                    md.push_str(&format!(
                        "Dependents that break: {}\n\n",
                        failed
                            .iter()
                            .map(|c| imd::code(c))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
        md.push_str(&job_failures(j));
    }
    md
}

/// The last line: the command and event, the commit, when, how long, and the job's log.
fn footer(sum: &Summary, links: &RunLinks) -> String {
    let mut foot = vec![
        format!("{PRODUCT} {}", env!("CARGO_PKG_VERSION")),
        format!("ci {}", sum.command),
    ];
    if let Some(e) = &sum.event {
        foot.push(e.clone());
    }
    if let Some(l) = &sum.lane {
        foot.push(format!("lane {}", imd::code(l)));
    }
    // (the review line links the change request when the lane is on Bit Cloud)
    if let Some(c) = sum
        .change_request
        .as_ref()
        .filter(|_| sum.lane_url.is_none())
    {
        foot.push(match (&c.url, c.number) {
            (Some(u), Some(n)) => format!("[change request #{n}]({u})"),
            _ => format!("change request {}", c.line()),
        });
    }
    if let Some(sha) = sum.pull.as_ref().and_then(|p| p.head_sha.as_deref()) {
        let short = &sha[..7.min(sha.len())];
        foot.push(match &links.commit {
            Some(base) => format!("[{short}]({base}{sha})"),
            None => short.to_string(),
        });
    }
    foot.push(utc_now());
    foot.push(format!(
        "took {}",
        crate::progress_view::duration(sum.started.elapsed())
    ));
    if let Some(u) = &links.job_log {
        foot.push(format!("[job log]({u})"));
    }
    format!("<sub>{}</sub>\n", foot.join(" · "))
}

/// Now, as `2026-12-01 10:22 UTC`.
fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    utc(secs)
}

fn utc(secs: u64) -> String {
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

/// The failed containers' error logs of the build and the simulation, folded (the step summary's).
pub(super) fn failure_details(b: &Build) -> String {
    [Some(&b.build), b.simulation.as_ref()]
        .into_iter()
        .flatten()
        .map(job_failures)
        .collect()
}

fn job_failures(j: &Job) -> String {
    ripple_errors::markdown(&j.errors(&ripple_errors::COMMENT))
}

/// A failure folded: its first `MAX_ERROR_LINES` lines, and where the whole log is.
fn excerpt(summary: &str, lines: &[String], full: Option<(&str, &str)>) -> String {
    let shown: Vec<String> = lines
        .iter()
        .take(MAX_ERROR_LINES)
        .map(|l| redact_log(l))
        .collect();
    let mut body = if shown.is_empty() {
        "No error output.\n".to_string()
    } else {
        imd::fenced("", &shown.join("\n"))
    };
    if lines.len() > MAX_ERROR_LINES {
        body.push_str(&format!("… {} more lines\n", lines.len() - MAX_ERROR_LINES));
    }
    if let Some((what, url)) = full {
        body.push_str(&format!("\nThe full log: [{what}]({url})\n"));
    }
    format!("<details><summary>{summary}</summary>\n\n{body}\n</details>\n\n")
}

/// The comment or check summary cut to GitHub's limit: at a paragraph, its open code block and folds closed, and
/// where the whole report is.
fn truncate(md: String, full: Option<&str>) -> String {
    if md.len() <= MAX_BODY {
        return md;
    }
    let mut cut = MAX_BODY - 400;
    while !md.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut s = md[..cut].to_string();
    if let Some(i) = s.rfind("\n\n") {
        s.truncate(i);
    }
    if s.matches("\n```").count() % 2 == 1 {
        s.push_str("\n```");
    }
    let open = s
        .matches("<details>")
        .count()
        .saturating_sub(s.matches("</details>").count());
    for _ in 0..open {
        s.push_str("\n\n</details>");
    }
    let where_ = match full {
        Some(u) => format!("the whole report is in [the job summary]({u})"),
        None => "the whole report is in the job summary".into(),
    };
    s.push_str(&format!("\n\n… cut short: {where_}\n"));
    s
}

/// `text` without the environment's secrets: the values of variables named like a token, secret, password or key,
/// and the credentials of a URL (`https://user:secret@host`).
pub(super) fn redact(text: &str) -> String {
    let mut out = text.to_string();
    for (k, v) in std::env::vars() {
        let k = k.to_uppercase();
        let secret = [
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "PRIVATE_KEY",
            "API_KEY",
            "ACCESS_KEY",
        ]
        .iter()
        .any(|w| k.contains(w))
            || (k.contains("AUTH") && !k.contains("AUTHOR"));
        let v = v.trim();
        if secret && v.len() >= 6 && out.contains(v) {
            out = out.replace(v, "***");
        }
    }
    // `scheme://user:secret@host`
    let mut s = String::new();
    let mut rest = out.as_str();
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        s.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == ')' || c == '"' || c == '\'')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) if tail[..at].contains(':') => {
                s.push_str("***@");
                rest = &tail[at + 1..];
            }
            _ => rest = tail,
        }
    }
    s.push_str(rest);
    s
}

/// A build log's text without secrets: [`redact`], then token shapes, `_authToken=` values and `Authorization`
/// credentials (the diagnostics log's own masking - for log lines only: it also drops a URL's query and fragment,
/// which the report's own links need).
pub(super) fn redact_log(text: &str) -> String {
    let masked = text
        .split_inclusive('\n')
        .map(|l| match l.strip_suffix('\n') {
            Some(body) => format!("{}\n", bit_core::diag::redact::text(body)),
            None => bit_core::diag::redact::text(l),
        })
        .collect::<String>();
    redact(&masked)
}

/// Where a reader goes from the report: the CI job's log (and summary), and a commit's page.
#[derive(Default)]
pub(super) struct RunLinks {
    pub job_log: Option<String>,
    /// a commit's page, the sha appended
    pub commit: Option<String>,
}

impl RunLinks {
    fn from_env() -> Self {
        // the unit tests check the report's text, not the CI job they run in (GitHub Actions sets these variables)
        if cfg!(test) {
            return RunLinks::default();
        }
        let v = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|x| x.trim().trim_end_matches('/').to_string())
                .filter(|x| !x.is_empty())
        };
        if let Some(repo) = v("GITHUB_REPOSITORY") {
            let server = v("GITHUB_SERVER_URL").unwrap_or_else(|| "https://github.com".into());
            return RunLinks {
                job_log: v("GITHUB_RUN_ID").map(|id| format!("{server}/{repo}/actions/runs/{id}")),
                commit: Some(format!("{server}/{repo}/commit/")),
            };
        }
        if v("GITLAB_CI").is_some() {
            return RunLinks {
                job_log: v("CI_JOB_URL"),
                commit: v("CI_PROJECT_URL").map(|p| format!("{p}/-/commit/")),
            };
        }
        if v("TF_BUILD").is_some() {
            let job_log = match (
                v("SYSTEM_COLLECTIONURI"),
                v("SYSTEM_TEAMPROJECT"),
                v("BUILD_BUILDID"),
            ) {
                (Some(c), Some(p), Some(id)) => Some(format!(
                    "{c}/{}/_build/results?buildId={id}",
                    p.replace(' ', "%20")
                )),
                _ => None,
            };
            return RunLinks {
                job_log,
                commit: v("BUILD_REPOSITORY_URI")
                    .filter(|u| u.starts_with("http"))
                    .map(|u| format!("{u}/commit/")),
            };
        }
        if let Some(n) = v("BITBUCKET_BUILD_NUMBER") {
            let origin = v("BITBUCKET_GIT_HTTP_ORIGIN");
            return RunLinks {
                job_log: origin
                    .as_ref()
                    .map(|o| format!("{o}/pipelines/results/{n}")),
                commit: origin.map(|o| format!("{o}/commits/")),
            };
        }
        RunLinks::default()
    }
}

// ------------------------------------------------------------------------------------------------------------------
// GitHub

/// The comment and check run this run posted, updated in place on the next post, and the annotations the check
/// run has (GitHub appends a check run's annotations on each update: each is sent once).
#[derive(Default)]
struct Posted {
    comment: Option<String>,
    check: Option<String>,
    annotated: std::collections::HashSet<String>,
}

/// The pull request host of this CI job (GitHub's, else GitLab's, Azure DevOps' or Bitbucket's); Err: why nothing
/// can be posted.
pub(super) fn pr_host() -> std::result::Result<Box<dyn PrHost>, String> {
    let host: Box<dyn PrHost> = match super::hosts::from_env() {
        Some(h) => h?,
        None => Box::new(GitHub::from_env()?),
    };
    match host.cannot_post() {
        Some(why) => Err(why),
        None => Ok(host),
    }
}

/// The most annotations a check run gets: GitHub takes 50 per request, so this is at most four requests.
const MAX_ANNOTATIONS: usize = 200;

/// The check run's annotations: the API changes that can break (their level by `--fail-on`), then the build's
/// failures with a file and line.
fn annotations(sum: &Summary, b: &Build) -> Vec<annotate::Site> {
    let mut out: Vec<annotate::Site> = sum
        .api_sites
        .iter()
        .map(|s| {
            let level = if sum.fail_on.fails(if s.verdict == bit_core::api::BREAKING {
                Level::Breaking
            } else {
                Level::Review
            }) {
                "failure"
            } else {
                "warning"
            };
            annotate::Site {
                path: s.path.clone(),
                line: s.line,
                level,
                title: s.title.clone(),
                message: s.message.clone(),
            }
        })
        .collect();
    if let Ok(w) = ws() {
        let jobs: Vec<&Job> = [Some(&b.build), b.simulation.as_ref()]
            .into_iter()
            .flatten()
            .collect();
        out.extend(annotate::build_sites(&w, sum.local_build.as_ref(), &jobs));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|s| seen.insert(s.key()));
    out.truncate(MAX_ANNOTATIONS);
    out
}

/// What couldn't be posted to the pull request this run (after the retries): the job summary says it.
static POST_FAILURES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The posts that failed this run, for the job summary.
pub(super) fn post_failures() -> Vec<String> {
    POST_FAILURES.lock().map(|f| f.clone()).unwrap_or_default()
}

/// Whether a git host API error may pass on its own: no answer at all (DNS, connection, timeout), a server error,
/// or a rate limit. A refusal (401, 403, 404, 422) won't.
fn transient(e: &str) -> bool {
    let l = e.to_ascii_lowercase();
    match l.find("returned http ") {
        Some(i) => {
            let status: u16 = l[i + "returned http ".len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            status >= 500 || status == 429 || l.contains("rate limit")
        }
        None => !l.contains("without an id") && !l.contains("without a number"),
    }
}

/// How many times a post is tried, and the first wait between tries (doubled after each).
const POST_TRIES: u32 = 4;

fn retry_wait() -> Duration {
    let ms = std::env::var("BITX_CI_RETRY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    Duration::from_millis(ms)
}

/// `f` until it succeeds, a transient failure tried again (at most POST_TRIES times, waiting 1s, 2s, 4s): a lookup
/// that failed once, a GitHub 502, a rate limit.
fn with_retries<T>(st: &Style, what: &str, mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut wait = retry_wait();
    let mut tried = 1;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if tried < POST_TRIES && transient(&format!("{e:#}")) => {
                println!(" {} couldn't post the {what} (try {tried}/{POST_TRIES}), trying again in {}: {}", st.dim("·"), crate::progress_view::duration(wait), super::short_reason(&format!("{e:#}")));
                std::thread::sleep(wait);
                wait *= 2;
                tried += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// A post that failed for good: a warning, an annotation on the job, and a line in its summary.
fn post_failed(st: &Style, what: &str, e: &anyhow::Error) {
    let msg = format!("couldn't post the {what}: {e:#}");
    println!(" {} {msg}", st.yellow("⚠"));
    bit_core::ci_format::annotate(&bit_core::ci_format::Annotation {
        level: bit_core::ci_format::Level::Warning,
        file: None,
        line: None,
        col: None,
        code: None,
        title: format!("The {what} wasn't posted"),
        message: redact(&msg),
    });
    if let Ok(mut f) = POST_FAILURES.lock() {
        f.push(redact(&msg));
    }
}

/// Post (or update) the comment and the check run; failures are warnings.
fn post(
    st: &Style,
    gh: &dyn PrHost,
    sum: &Summary,
    target: &PullTarget,
    b: &mut Build,
    posted: &mut Posted,
    run_error: Option<&str>,
) {
    let links = RunLinks::from_env();
    let body = truncate(markdown(sum, b, run_error), links.job_log.as_deref());
    match target.number {
        Some(n) => match with_retries(st, &format!("{}'s comment", gh.pull_noun()), || {
            gh.upsert_comment(n, &gh.adapt(&body), posted.comment.as_deref())
        }) {
            Ok((id, verb)) => {
                posted.comment = Some(id);
                println!(" {} {}'s comment {verb}", st.green("✓"), gh.pull_label(n));
                b.comment = Some(verb.into());
            }
            Err(e) => {
                post_failed(st, &format!("{}'s comment", gh.pull_noun()), &e);
                b.comment = Some(format!("failed: {e:#}"));
            }
        },
        None => b.comment = Some("skipped: no pull request number".into()),
    }
    let Some(sha) = &target.head_sha else {
        b.check = Some("skipped: no head commit".into());
        return;
    };
    let title = check_title(sum, b, run_error);
    let summary = body.replacen(MARKER, "", 1).trim_start().to_string();
    let details_url = b.build.url.clone().or(links.job_log.clone());
    let sites: Vec<annotate::Site> = annotations(sum, b)
        .into_iter()
        .filter(|s| posted.check.is_none() || !posted.annotated.contains(&s.key()))
        .collect();
    let notes: Vec<Value> = sites.iter().map(annotate::Site::to_json).collect();
    let status = StatusPost {
        sha,
        number: target.number,
        conclusion: conclusion(sum, b, run_error),
        title: &title,
        summary: &summary,
        url: details_url.as_deref(),
        annotations: &notes,
    };
    match with_retries(st, &gh.status_label(), || {
        gh.upsert_status(&status, posted.check.as_deref())
    }) {
        Ok((id, verb, what)) => {
            if posted.check.as_deref() != Some(id.as_str()) {
                posted.annotated.clear();
            }
            posted.check = Some(id);
            posted
                .annotated
                .extend(sites.iter().map(annotate::Site::key));
            let noted = if notes.is_empty() {
                String::new()
            } else {
                format!(
                    ", {} annotation{}",
                    notes.len(),
                    if notes.len() == 1 { "" } else { "s" }
                )
            };
            println!(
                " {} {} {verb} ({what}{noted})",
                st.green("✓"),
                gh.status_label()
            );
            b.check = Some(format!("{verb}: {what}"));
        }
        Err(e) => {
            post_failed(st, &gh.status_label(), &e);
            b.check = Some(format!("failed: {e:#}"));
        }
    }
}

/// GitHub's REST API for the repository of the CI job: GITHUB_TOKEN, GITHUB_REPOSITORY, GITHUB_API_URL.
struct GitHub {
    agent: bit_core::platform::HttpAgent,
    api: String,
    repo: String,
    token: String,
}

impl GitHub {
    /// Err: why nothing can be posted.
    fn from_env() -> std::result::Result<Self, String> {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let repo = var("GITHUB_REPOSITORY")
            .filter(|r| r.contains('/'))
            .ok_or("not a GitHub Actions job (no GITHUB_REPOSITORY)")?;
        let token = var("GITHUB_TOKEN").ok_or(
            "no GITHUB_TOKEN (add `GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}` to the step's env)",
        )?;
        let api = var("GITHUB_API_URL")
            .unwrap_or_else(|| "https://api.github.com".into())
            .trim_end_matches('/')
            .to_string();
        let agent = bit_core::platform::http_agent("ci-report", |c| {
            c.timeout_global(Some(Duration::from_secs(30)))
                .http_status_as_error(false)
        });
        Ok(GitHub {
            agent,
            api,
            repo,
            token,
        })
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}/repos/{}{path}", self.api, self.repo);
        let auth = format!("Bearer {}", self.token);
        let headers = [
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("Authorization", auth.as_str()),
            ("User-Agent", "bitx-ci"),
        ];
        let resp = match (method, body) {
            ("GET", _) => headers
                .iter()
                .fold(self.agent.get(&url), |r, (k, v)| r.header(*k, *v))
                .call(),
            ("PATCH", Some(b)) => headers
                .iter()
                .fold(self.agent.patch(&url), |r, (k, v)| r.header(*k, *v))
                .header("Content-Type", "application/json")
                .send(b.to_string()),
            (_, b) => headers
                .iter()
                .fold(self.agent.post(&url), |r, (k, v)| r.header(*k, *v))
                .header("Content-Type", "application/json")
                .send(b.map(Value::to_string).unwrap_or_default()),
        };
        let mut resp = resp.map_err(|e| anyhow!("GitHub API {method} {path}: {e}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if !(200..300).contains(&status) {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["message"].as_str().map(String::from))
                .unwrap_or(text);
            let hint = if status == 403 || status == 404 {
                " (the job's token needs `pull-requests: write` and `checks: write`; a fork's pull request gets a read-only token)"
            } else {
                ""
            };
            return Err(anyhow!(
                "GitHub API {method} {path} returned HTTP {status}: {msg}{hint}"
            ));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// The comment with the marker on the pull request (paged through its comments).
    fn find_comment(&self, number: u64) -> Result<Option<u64>> {
        for page in 1..=20 {
            let v = self.send(
                "GET",
                &format!("/issues/{number}/comments?per_page=100&page={page}"),
                None,
            )?;
            let list = v.as_array().cloned().unwrap_or_default();
            if let Some(c) = list
                .iter()
                .find(|c| c["body"].as_str().is_some_and(|b| b.contains(MARKER)))
            {
                return Ok(c["id"].as_u64());
            }
            if list.len() < 100 {
                break;
            }
        }
        Ok(None)
    }

    /// The marked comment edited, else created: its id, and which.
    fn upsert_comment(
        &self,
        number: u64,
        body: &str,
        known: Option<u64>,
    ) -> Result<(u64, &'static str)> {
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
                let v = self.send(
                    "POST",
                    &format!("/issues/{number}/comments"),
                    Some(&payload),
                )?;
                Ok((
                    v["id"]
                        .as_u64()
                        .ok_or_else(|| anyhow!("GitHub created a comment without an id"))?,
                    "created",
                ))
            }
        }
    }

    /// The run's check run created on the commit, or updated: in progress, or completed with `conclusion`. Its
    /// annotations go 50 per request (GitHub's limit): the first with the run, the rest in updates after it.
    #[allow(clippy::too_many_arguments)]
    fn upsert_check(
        &self,
        sha: &str,
        known: Option<u64>,
        conclusion: Option<&str>,
        title: &str,
        summary: &str,
        details_url: Option<&str>,
        annotations: &[Value],
    ) -> Result<(u64, &'static str)> {
        let mut batches = annotations.chunks(50);
        let mut output = json!({ "title": title, "summary": summary });
        if let Some(first) = batches.next() {
            output["annotations"] = Value::Array(first.to_vec());
        }
        let mut body = json!({ "name": CHECK_NAME, "output": output });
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
        let (id, verb) = match known {
            Some(id) => {
                self.send("PATCH", &format!("/check-runs/{id}"), Some(&body))?;
                (id, "updated")
            }
            None => {
                body["head_sha"] = sha.into();
                let v = self.send("POST", "/check-runs", Some(&body))?;
                (
                    v["id"]
                        .as_u64()
                        .ok_or_else(|| anyhow!("GitHub created a check run without an id"))?,
                    "created",
                )
            }
        };
        for batch in batches {
            let more =
                json!({ "output": { "title": title, "summary": summary, "annotations": batch } });
            self.send("PATCH", &format!("/check-runs/{id}"), Some(&more))?;
        }
        Ok((id, verb))
    }
}

impl PrHost for GitHub {
    fn pull_label(&self, number: u64) -> String {
        format!("pull request #{number}")
    }

    fn status_label(&self) -> String {
        format!("check run \"{CHECK_NAME}\"")
    }

    fn upsert_comment(
        &self,
        number: u64,
        body: &str,
        known: Option<&str>,
    ) -> Result<(String, &'static str)> {
        let (id, verb) =
            GitHub::upsert_comment(self, number, body, known.and_then(|k| k.parse().ok()))?;
        Ok((id.to_string(), verb))
    }

    fn upsert_status(
        &self,
        s: &StatusPost,
        known: Option<&str>,
    ) -> Result<(String, &'static str, String)> {
        let (id, verb) = self.upsert_check(
            s.sha,
            known.and_then(|k| k.parse().ok()),
            s.conclusion,
            s.title,
            s.summary,
            s.url,
            s.annotations,
        )?;
        Ok((
            id.to_string(),
            verb,
            s.conclusion.unwrap_or("in progress").to_string(),
        ))
    }

    fn find_pull(&self, head: &str, base: &str) -> Result<Option<u64>> {
        let owner = self.repo.split('/').next().unwrap_or_default();
        let v = self.send(
            "GET",
            &format!("/pulls?state=open&head={owner}:{head}&base={base}"),
            None,
        )?;
        Ok(v.as_array()
            .and_then(|l| l.first())
            .and_then(|p| p["number"].as_u64()))
    }

    fn create_pull(
        &self,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<(u64, Option<String>)> {
        let v = self.send(
            "POST",
            "/pulls",
            Some(&json!({ "head": head, "base": base, "title": title, "body": body })),
        )?;
        Ok((
            v["number"]
                .as_u64()
                .ok_or_else(|| anyhow!("GitHub created a pull request without a number"))?,
            v["html_url"].as_str().map(String::from),
        ))
    }

    fn edit_pull(&self, number: u64, title: &str, body: &str) -> Result<Option<String>> {
        let v = self.send(
            "PATCH",
            &format!("/pulls/{number}"),
            Some(&json!({ "title": title, "body": body })),
        )?;
        Ok(v["html_url"].as_str().map(String::from))
    }

    fn close_pull(&self, number: u64) -> Result<()> {
        self.send(
            "PATCH",
            &format!("/pulls/{number}"),
            Some(&json!({ "state": "closed" })),
        )?;
        Ok(())
    }
}

/// `30m`, `90s`, `1h`, `500ms`, or seconds.
pub fn parse_duration(s: &str) -> std::result::Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n
        .parse()
        .map_err(|_| format!("\"{s}\" isn't a duration (e.g. 30m, 90s, 1h)"))?;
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
    use bit_core::api::ApiChange;

    fn summary() -> Summary {
        let mut s = Summary::new("run");
        s.lane = Some("acme.shop/fix-cart".into());
        s.lane_url = Some("https://bit.cloud/acme/shop/~lane/fix-cart".into());
        s.event = Some("pull_request.synchronize".into());
        s.pull = Some(PullTarget {
            number: Some(7),
            head_sha: Some("0123456789abcdef0123456789abcdef01234567".into()),
        });
        s.components.push(Released {
            id: "acme.shop/cart".into(),
            version: "a1b2c3d".into(),
            hash: "a1b2c3d4".into(),
            removed: false,
        });
        s.change_request = Some(CrOutcome {
            number: Some(3),
            url: Some("https://bit.cloud/acme/shop/~change-requests/3".into()),
            ..CrOutcome::new("updated")
        });
        s
    }

    /// Nothing for Ripple CI to build: an export of deletions only, or one bit.cloud answered listing no job - but a
    /// job bit.cloud listed is always looked for, deletions or not.
    #[test]
    fn nothing_to_build_never_skips_a_job_bit_cloud_listed() {
        let mut s = summary();
        assert_eq!(nothing_to_build(&s), None, "nothing exported");
        s.exported.push(("acme.shop".into(), "bit.cloud".into()));
        assert_eq!(
            nothing_to_build(&s),
            None,
            "a change, no answer known: looked for"
        );
        // bit.cloud answered the export: with no job (no `metadata.jobs`, or an empty one) and with one
        s.ripple_answered = true;
        assert!(
            nothing_to_build(&s).is_some_and(|w| w.contains("bit.cloud started no Ripple CI job"))
        );
        s.ripple_jobs = vec!["job-1".into()];
        assert_eq!(nothing_to_build(&s), None, "a listed job is looked for");
        // deletions only: skipped, unless bit.cloud listed a job
        s.components[0].removed = true;
        assert_eq!(
            nothing_to_build(&s),
            None,
            "a listed job is looked for, deletions or not"
        );
        s.ripple_jobs.clear();
        s.ripple_answered = false;
        assert!(nothing_to_build(&s).is_some_and(|w| w.contains("only deletes components")));
        // a dependent snapped with the deletion is built
        s.dependents.push(Released {
            id: "acme.shop/total".into(),
            version: "b2c3d4e".into(),
            hash: "b2c3d4e5".into(),
            removed: false,
        });
        assert_eq!(nothing_to_build(&s), None);
    }

    fn job(phase: &str, graph_phase: &str) -> RippleJob {
        let graph = json!({ "nodes": [{ "id": "c1", "attr": { "ids": ["acme.shop/cart@a1b2c3d"], "status": { "name": "c1", "phase": graph_phase } } }] });
        RippleJob {
            id: Some("j1".into()),
            slug: Some("job-1".into()),
            lane_id: Some("acme.shop/fix-cart".into()),
            status: Some(ripple::JobStatus {
                phase: Some(phase.into()),
                ..Default::default()
            }),
            ci_graph: Some(graph.to_string()),
            ..Default::default()
        }
    }

    fn with_job(j: RippleJob, failed_log: Option<Vec<String>>) -> Build {
        let state = BuildState::of(&j);
        let nodes = ripple::ci_graph_nodes(&j);
        let failed = nodes
            .iter()
            .filter(|n| ripple::is_failed_phase(Some(&n.phase)))
            .map(|n| ripple::FailedContainer {
                container_name: n.container_name.clone(),
                component_ids: n.component_ids.clone(),
                log: failed_log.clone(),
            })
            .collect();
        let report = JobBuildReport {
            succeeded: nodes
                .iter()
                .filter(|n| ripple::is_success_phase(Some(&n.phase)))
                .count(),
            total: nodes.len(),
            blocked: vec![],
            failed,
            nodes,
        };
        let failed_tasks = if state == BuildState::Failed {
            vec![("acme.shop/cart".to_string(), vec!["TypeScript".to_string()])]
        } else {
            vec![]
        };
        Build {
            build: Job {
                state,
                url: Some(ripple::job_url("bit.cloud", &j)),
                job: Some(j),
                report: Some(report),
                failed_tasks,
                note: None,
            },
            simulation: None,
            comment: None,
            check: None,
        }
    }

    fn change(name: &str, verdict: &str, reason: &str) -> ApiChange {
        ApiChange {
            name: name.into(),
            kind: "function".into(),
            change: "changed".into(),
            before: Some(format!("export function {name}(a: number): string")),
            after: Some(format!(
                "export function {name}(a: number, b: string): string"
            )),
            verdict: verdict.into(),
            reason: Some(reason.into()),
            probe: false,
        }
    }

    /// The summary with `changes` as the pull request's API changes, measured from its base.
    fn with_api(changes: Vec<ApiChange>) -> Summary {
        let mut s = summary();
        let api_changes: std::collections::BTreeMap<String, Vec<ApiChange>> =
            [("acme.shop/cart".to_string(), changes)]
                .into_iter()
                .filter(|(_, c)| !c.is_empty())
                .collect();
        s.impact = Some(bit_core::impact::Impact {
            seeds: vec!["acme.shop/cart".into()],
            lane_scope: "acme.shop".into(),
            base: Some("main @ 0123456".into()),
            api_changes,
            ..Default::default()
        });
        s.impact_dependents = true;
        s
    }

    #[test]
    fn running_comment_links_the_lane_change_request_and_job() {
        let md = markdown(&summary(), &with_job(job("RUNNING", "RUNNING"), None), None);
        assert!(md.starts_with(MARKER), "{md}");
        assert!(
            md.contains(&format!("### {PRODUCT} · ⏳ running on Ripple CI")),
            "{md}"
        );
        assert!(md.contains("**Review on Bit Cloud:** [API](https://bit.cloud/acme/shop/~change-requests/3) · [Visual compare](https://bit.cloud/acme/shop/~lane/fix-cart/~compare) · [Impact](https://bit.cloud/acme/shop/~lane/fix-cart)"), "{md}");
        assert!(
            md.contains("| `acme.shop/cart` | `a1b2c3d` | ⏳ building |"),
            "{md}"
        );
        assert!(md.contains("**Ripple CI** [job-1](https://bit.cloud/acme/shop/~lane/fix-cart/~ripple-ci/job/job-1) · running"), "{md}");
        assert!(md.contains(&format!("<sub>{PRODUCT} {} · ci run · pull_request.synchronize · lane `acme.shop/fix-cart` · 0123456 · ", env!("CARGO_PKG_VERSION"))), "{md}");
        // without a Bit Cloud lane: no review links
        let mut s = summary();
        s.lane_url = None;
        assert!(
            !markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None)
                .contains("Review on Bit Cloud")
        );
    }

    #[test]
    fn a_deleted_unit_shows_as_deleted() {
        let mut s = summary();
        s.components.push(Released {
            id: "acme.shop/sauce".into(),
            version: "e5f6a7b".into(),
            hash: "e5f6a7b8".into(),
            removed: true,
        });
        let md = markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None);
        assert!(
            md.contains("| `acme.shop/sauce` | `e5f6a7b` 🗑️ deleted | ➖ |"),
            "{md}"
        );
        assert!(
            md.contains("| `acme.shop/cart` | `a1b2c3d` | ⏳ building |"),
            "{md}"
        );
    }

    #[test]
    fn the_comment_says_what_happened_to_the_lane() {
        assert!(
            !markdown(&summary(), &with_job(job("RUNNING", "RUNNING"), None), None)
                .contains("**Lane**")
        );
        let mut s = summary();
        s.lane_sync = Some(LaneSync { mode: "reset-rewritten", text: "reset to match the force-pushed branch: `1111111` isn't in its history any more (mirrors `2222222`)".into(), mirrors: Some("2222222".into()), previous: Some("1111111".into()) });
        let md = markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None);
        // the lane links its page on Bit Cloud, and its change request when it has one
        assert!(md.contains("**Lane** [`acme.shop/fix-cart`](https://bit.cloud/acme/shop/~lane/fix-cart) reset to match the force-pushed branch: `1111111` isn't in its history any more (mirrors `2222222`) · change request [#3](https://bit.cloud/acme/shop/~change-requests/3).\n"), "{md}");
        // no change request (they're opt-in) and no Bit Cloud lane: the name alone
        s.change_request = None;
        s.lane_url = None;
        let md = markdown(&s, &with_job(job("RUNNING", "RUNNING"), None), None);
        assert!(md.contains("**Lane** `acme.shop/fix-cart` reset to match the force-pushed branch: `1111111` isn't in its history any more (mirrors `2222222`).\n"), "{md}");
    }

    /// A run that failed before its export: a lane it created isn't on bit.cloud; one it was updating or resetting is
    /// there as the last run left it - neither "created" nor "updated".
    #[test]
    fn a_failed_runs_lane_line_says_what_bit_cloud_has() {
        let b = Build {
            build: Job::none(BuildState::NoJob, "the run failed"),
            simulation: None,
            comment: None,
            check: None,
        };
        let queued = "bit.cloud is busy with another export of acme.shop (export 1-1): this export is queued behind it.";
        let mut s = summary();
        s.lane_sync = Some(LaneSync {
            mode: "created",
            text: "created for the branch (mirrors `2222222`)".into(),
            mirrors: Some("2222222".into()),
            previous: None,
        });
        let md = markdown(&s, &b, Some(queued));
        assert!(md.contains("**Lane** `acme.shop/fix-cart` not on bit.cloud: this run's export is queued on bit.cloud behind another export of the scope.\n") && !md.contains("created for the branch"), "{md}");
        for mode in ["fast-forward", "reset-rewritten", "reset-base-moved"] {
            s.lane_sync = Some(LaneSync {
                mode,
                text: "updated: this commit's snaps on top (mirrors `2222222`, was `1111111`)"
                    .into(),
                mirrors: Some("2222222".into()),
                previous: Some("1111111111".into()),
            });
            let md = markdown(&s, &b, Some(queued));
            assert!(md.contains("**Lane** `acme.shop/fix-cart` not updated on bit.cloud (it still mirrors `1111111`): this run's export is queued"), "{mode}: {md}");
            let md = markdown(&s, &b, Some("snap failed: something"));
            assert!(md.contains("not updated on bit.cloud (it still mirrors `1111111`): the run failed before its export."), "{mode}: {md}");
        }
        // exported, then failed (a build): the lane line is what the run did
        s.exported.push(("acme.shop".into(), "bit.cloud".into()));
        let md = markdown(&s, &b, Some("the Ripple CI build failed"));
        assert!(md.contains("updated: this commit's snaps on top"), "{md}");
    }

    #[test]
    fn a_run_that_snapped_nothing_says_it_as_the_lane_is() {
        let none = || Build {
            build: Job::none(BuildState::NoJob, "nothing exported"),
            simulation: None,
            comment: None,
            check: None,
        };
        let mut s = summary();
        s.components.clear();
        s.status = "no-changes";
        // the branch changes no component: no lane, and nothing said of one having the changes
        s.lane_sync = Some(LaneSync {
            mode: "none",
            text: "not created: the branch changes no component".into(),
            mirrors: Some("2222222".into()),
            previous: None,
        });
        let md = markdown(&s, &none(), None);
        assert!(
            md.contains("Nothing to snap: this pull request changes no component."),
            "{md}"
        );
        assert!(
            !md.contains("already has") && !md.contains("no lane"),
            "{md}"
        );
        // the lane has the branch's commit already
        s.lane_sync = Some(LaneSync {
            mode: "already-mirrors",
            text: "already mirrors `2222222`: nothing new to snap".into(),
            mirrors: Some("2222222".into()),
            previous: Some("2222222".into()),
        });
        let md = markdown(&s, &none(), None);
        assert!(
            md.contains("Nothing new to snap: the lane already has this pull request's changes."),
            "{md}"
        );
    }

    #[test]
    fn the_impact_leads_the_report_and_the_heading() {
        let s = with_api(vec![change(
            "formatPrice",
            bit_core::api::BREAKING,
            "required parameter `b` added",
        )]);
        let b = with_job(job("SUCCESS", "SUCCESS"), None);
        let md = markdown(&s, &b, None);
        // (the headline's bump is the Bump column's: a never-tagged unit's first version is 0.x, a breaking change a minor)
        assert!(
            md.contains(&format!(
                "### {PRODUCT} · 🔴 1 API change · 1 breaking (minor, 0.x) · ✅ Ripple CI passed"
            )) && md.contains("| minor · 0.1.0 (0.x: a breaking change bumps the minor) |"),
            "{md}"
        );
        assert!(
            md.contains("#### API changes · since `main @ 0123456`")
                && md.contains("| Component | Change | Verdict | Bump |"),
            "{md}"
        );
        assert!(
            md.find("#### API changes").unwrap() < md.find("#### Build").unwrap(),
            "{md}"
        );
        assert!(md.contains("```diff\n- export function formatPrice(a: number): string\n+ export function formatPrice(a: number, b: string): string\n```"), "{md}");
        assert_eq!(
            check_title(&s, &b, None),
            "🔴 1 API change · 1 breaking (minor, 0.x) · ✅ Ripple CI passed"
        );
        // a failed build comes first
        let md = markdown(&s, &with_job(job("FAILURE", "FAILURE"), None), None);
        assert!(
            md.contains(&format!(
                "### {PRODUCT} · ❌ Ripple CI failed · 🔴 1 API change"
            )),
            "{md}"
        );
        // no API change at all
        let md = markdown(&with_api(vec![]), &b, None);
        assert!(
            md.contains("✅ No public API changes · ✅ Ripple CI passed")
                && md.contains(
                    "1 component changed since `main @ 0123456`, with no public API change."
                ),
            "{md}"
        );
        // impact that couldn't be measured is said, not the run's failure
        let mut s = summary();
        s.impact_note =
            Some("`main` isn't in this checkout (check out with `fetch-depth: 0`)".into());
        assert!(markdown(&s, &b, None).contains("> ⚠️ Impact unavailable: `main` isn't in this checkout (check out with `fetch-depth: 0`)"));
    }

    /// What merging does, said wherever the API table doesn't: a keyword's bump with no API change, nothing changed
    /// when the merge tags nothing, a deletion as the release pull request records it, a component deleted on the
    /// remote (and how to recover it), a recovered one released again.
    #[test]
    fn the_comment_says_what_merging_does_without_an_api_change() {
        let none = || Build {
            build: Job::none(BuildState::NoJob, "nothing exported"),
            simulation: None,
            comment: None,
            check: None,
        };
        let preview = |changed: &[&str]| MergePreview {
            changed: changed.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        // a keyword, no API change: its bump is in the heading and listed
        let mut s = with_api(vec![]);
        s.merge_preview = Some(MergePreview {
            keyword: Some(Keyword {
                bump: "minor",
                in_title: true,
                sha: String::new(),
            }),
            ..preview(&["acme.shop/cart"])
        });
        let md = markdown(&s, &none(), None);
        assert!(
            md.contains("✅ No public API changes · minor bump by keyword"),
            "{md}"
        );
        assert!(md.contains("**Bump** (the pull request's title asks for a minor bump: the components it changes bumped minor") && md.contains("`acme.shop/cart`"), "{md}");
        assert!(!md.contains(" unit"), "{md}");
        // the merge tags nothing (a move, a re-add): no "1 component changed" next to "Nothing to snap"
        let mut s = with_api(vec![]);
        s.components.clear();
        s.status = "no-changes";
        s.lane_sync = Some(LaneSync {
            mode: "none",
            text: "not created: the branch changes no component".into(),
            mirrors: None,
            previous: None,
        });
        s.merge_preview = Some(preview(&[]));
        let md = markdown(&s, &none(), None);
        assert!(
            md.contains("Nothing to snap: this pull request changes no component.")
                && !md.contains("changed since"),
            "{md}"
        );
        // deleted on the remote, re-added here: said, with how to recover it
        s.merge_preview = Some(MergePreview {
            remote_deleted: ["acme.shop/billing".to_string()].into_iter().collect(),
            release_pr: true,
            ..preview(&[])
        });
        let md = markdown(&s, &none(), None);
        assert!(
            md.contains("⚠️ 1 deleted on bit.cloud")
                && md.contains("> ⚠️ Deleted on bit.cloud: `acme.shop/billing`")
                && md.contains("`bitx recover acme.shop/billing`"),
            "{md}"
        );
        // recovered: released again
        s.merge_preview = Some(MergePreview {
            recovered: ["acme.shop/billing".to_string()].into_iter().collect(),
            release_pr: true,
            ..preview(&["acme.shop/billing"])
        });
        let md = markdown(&s, &none(), None);
        assert!(md.contains("**♻️ Recovered** (deleted on bit.cloud; the next release pull request releases it again, bumped from its last version): `acme.shop/billing`"), "{md}");
        assert!(
            md.contains("♻️ 1 recovered")
                && md.contains("Nothing to snap on a lane: merging releases what's said above.")
                && !md.contains("Nothing to snap: this pull request"),
            "{md}"
        );
    }

    #[test]
    fn the_check_concludes_by_the_api_policy_and_the_build() {
        let ok = with_job(job("SUCCESS", "SUCCESS"), None);
        let running = with_job(job("RUNNING", "RUNNING"), None);
        let breaking = with_api(vec![change(
            "f",
            bit_core::api::BREAKING,
            "required parameter `b` added",
        )]);
        let review = with_api(vec![change("f", bit_core::api::REVIEW, "type changed")]);
        let feature = with_api(vec![change(
            "f",
            bit_core::api::FEATURE,
            "optional parameter `b` added",
        )]);
        assert_eq!(conclusion(&breaking, &ok, None), Some("failure"));
        assert_eq!(
            conclusion(&breaking, &running, None),
            Some("failure"),
            "known before the build is"
        );
        assert_eq!(conclusion(&review, &ok, None), Some("neutral"));
        assert_eq!(conclusion(&review, &running, None), None);
        assert_eq!(conclusion(&feature, &ok, None), Some("success"));
        assert_eq!(
            conclusion(&feature, &with_job(job("FAILURE", "FAILURE"), None), None),
            Some("failure")
        );
        assert_eq!(conclusion(&feature, &ok, Some("boom")), Some("failure"));
        let mut s = breaking;
        s.fail_on = FailOn::Never;
        assert_eq!(conclusion(&s, &ok, None), Some("success"));
        let mut s = review;
        s.fail_on = FailOn::Review;
        assert_eq!(conclusion(&s, &ok, None), Some("failure"));
        assert_eq!(parse_fail_on("review"), Ok(FailOn::Review));
        assert!(parse_fail_on("sometimes").is_err());
    }

    #[test]
    fn finished_comments_show_each_units_result_and_fold_an_excerpt() {
        let md = markdown(&summary(), &with_job(job("SUCCESS", "SUCCESS"), None), None);
        assert!(
            md.contains("✅ Ripple CI passed")
                && md.contains("| ✅ built |")
                && md.contains("1/1 built"),
            "{md}"
        );
        assert!(!md.contains("<details>"), "{md}");
        let log: Vec<String> = (1..=25)
            .map(|i| format!("error TS2322: line {i}"))
            .collect();
        let md = markdown(
            &summary(),
            &with_job(job("FAILURE", "FAILURE"), Some(log)),
            None,
        );
        assert!(
            md.contains("❌ Ripple CI failed") && md.contains("| ❌ failed: TypeScript |"),
            "{md}"
        );
        assert!(
            md.contains("<details><summary>❌ `acme.shop/cart` · TypeScript</summary>")
                && md.contains("error TS2322: line 20\n```"),
            "{md}"
        );
        assert!(
            !md.contains("line 21")
                && md.contains("… 5 more lines")
                && md.contains("The full log: [the Ripple CI job](https://bit.cloud/"),
            "{md}"
        );
    }

    #[test]
    fn a_build_in_the_job_is_the_report_without_a_ripple_wait() {
        use bit_core::local_build::{BuildReport, TaskRun};
        let id = bit_core::models::ComponentId::new("acme.shop", "cart");
        let task = |aspect: &str, name: &str, errors: Vec<String>| TaskRun {
            aspect: aspect.into(),
            name: name.into(),
            description: String::new(),
            env: None,
            start: 0,
            end: 1200,
            components: vec![(id.clone(), errors)],
            skipped: None,
            native: false,
        };
        let mut s = summary();
        let report = BuildReport {
            built: vec![(id.clone(), "@acme/shop.cart@0.0.0-a1b2c3d4".into())],
            tasks: vec![
                task("teambit.compilation/compiler", "TSCompiler", vec![]),
                task("teambit.pkg/pkg", "PackComponents", vec![]),
            ],
            ms: 2400,
            ..Default::default()
        };
        s.local_build = Some(LocalBuild {
            report,
            loose: false,
            tests: true,
        });
        let b = Build {
            build: Job::none(BuildState::NoJob, "not waited for"),
            simulation: None,
            comment: None,
            check: None,
        };
        let md = markdown(&s, &b, None);
        assert!(
            md.contains(&format!("### {PRODUCT} · ✅ built in CI")),
            "{md}"
        );
        assert!(md.contains("**Build** ran in this CI job (`bitx ci run --build`), not on Ripple CI: success · 1/1 built · took 2.4s"), "{md}");
        assert!(
            md.contains("<details><summary>2 tasks</summary>")
                && md.contains("| `teambit.pkg/pkg:PackComponents` | ✅ 1/1 · 1.2s |"),
            "{md}"
        );
        assert!(
            md.contains("| `acme.shop/cart` | `a1b2c3d` | ✅ built |")
                && md.contains("**Ripple CI** not waited for"),
            "{md}"
        );
        assert_eq!(overall(&s, &b), BuildState::Success);
        // a failed task: an excerpt folded, the run failed
        let report = BuildReport {
            failed: vec![(id.clone(), "tests".into())],
            tasks: vec![task(
                "teambit.defender/tester",
                "JestTest",
                vec!["cart.spec.ts ✕ totals".into()],
            )],
            ..Default::default()
        };
        s.local_build = Some(LocalBuild {
            report,
            loose: false,
            tests: true,
        });
        let md = markdown(
            &s,
            &b,
            Some("The following errors were found while running the build pipeline"),
        );
        assert!(
            md.contains("The build in this job failed: its failed tasks are below."),
            "{md}"
        );
        assert!(md.contains("| ❌ failed: JestTest |") && md.contains("<details><summary>❌ `acme.shop/cart` · `teambit.defender/tester:JestTest`</summary>"), "{md}");
    }

    /// `--wait` without a login fails only for an export to bit.cloud: a scope directory or a self-hosted scope
    /// server has no Ripple CI build to wait for
    #[test]
    fn wait_without_a_login_fails_only_for_an_export_to_bit_cloud() {
        let mut s = summary();
        s.exported.clear();
        s.exported
            .push(("acme.shop".into(), "file:///scopes/acme.shop".into()));
        s.exported.push((
            "acme.tools".into(),
            "https://scopes.acme.example/acme.tools".into(),
        ));
        assert!(!fails_without_login(true, true, &s));
        s.exported.push(("acme.ui".into(), "bit.cloud".into()));
        assert!(fails_without_login(true, true, &s));
        assert!(!fails_without_login(false, true, &s) && !fails_without_login(true, false, &s));
        s.exported.clear();
        assert!(
            !fails_without_login(true, true, &s),
            "nothing exported: nothing to wait for"
        );
        assert!(
            NO_LOGIN_FOR_WAIT.contains("BIT_CLOUD_TOKEN")
                && NO_LOGIN_FOR_WAIT.contains("bitx login"),
            "{NO_LOGIN_FOR_WAIT}"
        );
    }

    /// a task runs per env, each on its env's components: the count is the distinct components across them (never
    /// one env's), and each row names its env
    #[test]
    fn a_build_over_several_envs_counts_each_component_once_and_labels_the_rows() {
        use bit_core::local_build::{BuildReport, TaskRun};
        let id = |n: &str| bit_core::models::ComponentId::new("acme.shop", n);
        let task = |name: &str, env: &str, ids: &[&str]| TaskRun {
            aspect: "teambit.compilation/compiler".into(),
            name: name.into(),
            description: String::new(),
            env: Some(env.into()),
            start: 0,
            end: 1000,
            components: ids.iter().map(|n| (id(n), vec![])).collect(),
            skipped: None,
            native: false,
        };
        let built: Vec<_> = ["cart", "tag", "card", "price", "util"]
            .iter()
            .map(|n| (id(n), format!("@acme/shop.{n}@1.0.0")))
            .collect();
        let report = BuildReport {
            built,
            tasks: vec![
                task("TSCompiler", "acme.envs/react", &["cart", "tag", "card"]),
                task("TSCompiler", "acme.envs/node", &["price", "util"]),
                task(
                    "PackComponents",
                    "acme.envs/react",
                    &["cart", "tag", "card"],
                ),
            ],
            ms: 1000,
            ..Default::default()
        };
        let l = LocalBuild {
            report,
            loose: false,
            tests: true,
        };
        assert!(l.line().contains("5/5 built"), "{}", l.line());
        let labels: Vec<String> = l.report.tasks.iter().map(LocalBuild::task_label).collect();
        assert_eq!(
            labels,
            [
                "[Compiler: TSCompiler] (acme.envs/react)",
                "[Compiler: TSCompiler] (acme.envs/node)",
                "[Compiler: PackComponents] (acme.envs/react)"
            ]
        );
        // a failed component counts too
        let mut l = l;
        l.report.built.pop();
        l.report.failed.push((id("util"), "TSCompiler".into()));
        assert!(l.line().contains("4/5 built"), "{}", l.line());
    }

    #[test]
    fn setup_errors_are_one_sentence_and_secrets_never_show() {
        let s = summary();
        let b = Build {
            build: Job::none(BuildState::NoJob, "the run failed"),
            simulation: None,
            comment: None,
            check: None,
        };
        let md = markdown(
            &s,
            &b,
            Some("export failed: HTTP 401 Unauthorized\nresponse: {\"headers\": \"x-token: abc\"}"),
        );
        assert!(
            md.contains(&format!("### {PRODUCT} · ❌ `bitx ci run` failed")),
            "{md}"
        );
        assert!(md.contains("Bit couldn't authenticate with bit.cloud: check the `BIT_CONFIG_USER_TOKEN` secret. See the job log."), "{md}");
        assert!(
            !md.contains("headers"),
            "the raw error stays in the job log: {md}"
        );
        assert_eq!(
            setup_error("getaddrinfo ENOTFOUND api.v2.bit.cloud"),
            Some("A network request failed: bit.cloud or a package registry couldn't be reached.")
        );
        assert_eq!(
            setup_error("component acme.shop/cart has issues: missing packages"),
            None
        );
        // another error: its first line
        let md = markdown(&s, &b, Some("acme.shop/cart: a <T> issue\nmore"));
        assert!(
            md.contains("The run failed: acme.shop/cart: a &lt;T&gt; issue See the job log."),
            "{md}"
        );
        assert_eq!(
            redact("cloning https://x-access-token:s3cret@github.com/acme/drone"),
            "cloning https://***@github.com/acme/drone"
        );
        // token shapes in a build log: never on the pull request
        let log = "//registry.npmjs.org/:_authToken=npm_abcdefghijklmnopqrstuvwxyz0123456789\nAuthorization: Bearer abcdef0123456789xyz\npushing with ghp_abcdefghijklmnopqrstuvwxyz0123456789 now\n";
        let r = redact_log(log);
        assert!(
            !r.contains("npm_abcdef")
                && !r.contains("abcdef0123456789xyz")
                && !r.contains("ghp_abcdef"),
            "{r}"
        );
        assert!(
            r.contains("_authToken=***") && r.contains("pushing with *** now") && r.ends_with('\n'),
            "{r}"
        );
    }

    #[test]
    fn a_long_report_is_cut_with_its_folds_closed() {
        let body = format!(
            "{MARKER}\n### x\n\n<details><summary>log</summary>\n\n```\n{}",
            "a line of the log\n\n".repeat(5000)
        );
        let cut = truncate(body, Some("https://github.com/acme/shop/actions/runs/1"));
        assert!(cut.len() <= MAX_BODY, "{}", cut.len());
        assert!(cut.ends_with("… cut short: the whole report is in [the job summary](https://github.com/acme/shop/actions/runs/1)\n"), "{}", &cut[cut.len() - 200..]);
        assert_eq!(cut.matches("\n```").count() % 2, 0);
        assert!(cut.contains("</details>"));
    }

    #[test]
    fn times_are_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_796_123_456), "2026-12-01 11:10 UTC");
    }

    #[test]
    fn states_conclude_the_check() {
        assert_eq!(BuildState::Running.conclusion(), None);
        assert_eq!(BuildState::Success.conclusion(), Some("success"));
        assert_eq!(BuildState::Failed.conclusion(), Some("failure"));
        assert_eq!(BuildState::TimedOut.conclusion(), Some("timed_out"));
        assert_eq!(BuildState::NoJob.conclusion(), Some("neutral"));
    }

    /// Not a check: writes a pull request's report for a real checkout, to read what ships (`--ignored`). The
    /// impact is measured as `ci run` measures it; only the build is made up (a Ripple CI job still running).
    /// BITX_SAMPLE_WS: the workspace at the pull request's head; BITX_SAMPLE_BASE: its base branch;
    /// BITX_SAMPLE_LANE: its lane; BITX_SAMPLE_REPOS: consumer repositories (comma separated); BITX_SAMPLE_PR: its
    /// number; BITX_SAMPLE_OUT: the files' prefix (`-comment.md`, `-check-summary.md`, `-check-run.json`).
    #[test]
    #[ignore]
    fn sample_report() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(dir), Some(out)) = (var("BITX_SAMPLE_WS"), var("BITX_SAMPLE_OUT")) else {
            return;
        };
        std::env::set_current_dir(&dir).unwrap();
        let w = ws().unwrap();
        let sha = git(&["rev-parse", "HEAD"]).unwrap();
        let number = var("BITX_SAMPLE_PR").and_then(|n| n.parse().ok());
        let lane = var("BITX_SAMPLE_LANE").unwrap();
        let mut s = Summary::new("run");
        s.event = Some("pull_request.synchronize".into());
        s.git = Some(bit_core::git_context::GitContext {
            provider: "github",
            host: None,
            repo: var("GITHUB_REPOSITORY").unwrap_or_default(),
            branch: git(&["branch", "--show-current"]).unwrap_or_default(),
            sha: sha.clone(),
            event: GitEvent::Pr,
            pr_number: number,
            base_branch: var("BITX_SAMPLE_BASE"),
            ci_run_url: None,
        });
        s.impact_repos = var("BITX_SAMPLE_REPOS")
            .map(|r| r.split(',').map(String::from).collect())
            .unwrap_or_default();
        s.record_api(&w, false);
        let (scope, name) = lane.split_once('/').unwrap();
        let (org, scope_name) = scope.split_once('.').unwrap_or((scope, scope));
        s.lane_url = Some(format!("https://bit.cloud/{org}/{scope_name}/~lane/{name}"));
        s.lane = Some(lane.clone());
        s.pull = Some(PullTarget {
            number,
            head_sha: Some(sha.clone()),
        });
        let seeds = s
            .impact
            .as_ref()
            .map(|i| i.seeds.clone())
            .unwrap_or_default();
        for id in &seeds {
            let hash = bit_core::hash::sha1_hex(format!("{id}{sha}").as_bytes());
            s.components.push(Released {
                id: id.clone(),
                version: hash[..7].to_string(),
                hash,
                removed: false,
            });
        }
        let nodes: Vec<Value> = seeds.iter().enumerate().map(|(i, id)| json!({ "id": format!("c{i}"), "attr": { "ids": [id], "status": { "name": format!("c{i}"), "phase": "RUNNING" } } })).collect();
        let job = RippleJob {
            id: Some("j1".into()),
            slug: Some("sample-job".into()),
            lane_id: Some(lane),
            status: Some(ripple::JobStatus {
                phase: Some("RUNNING".into()),
                ..Default::default()
            }),
            ci_graph: Some(json!({ "nodes": nodes }).to_string()),
            ..Default::default()
        };
        let b = with_job(job, None);
        let links = RunLinks::from_env();
        let body = truncate(markdown(&s, &b, None), links.job_log.as_deref());
        let summary = body.replacen(MARKER, "", 1).trim_start().to_string();
        let notes: Vec<Value> = annotations(&s, &b)
            .iter()
            .map(annotate::Site::to_json)
            .collect();
        let check = json!({ "name": CHECK_NAME, "head_sha": sha, "status": if conclusion(&s, &b, None).is_some() { "completed" } else { "in_progress" }, "conclusion": conclusion(&s, &b, None), "details_url": b.build.url, "output": { "title": check_title(&s, &b, None), "summary": format!("({} characters: {out}-check-summary.md)", summary.chars().count()), "annotations": notes } });
        std::fs::write(format!("{out}-comment.md"), &body).unwrap();
        std::fs::write(format!("{out}-check-summary.md"), &summary).unwrap();
        std::fs::write(
            format!("{out}-check-run.json"),
            serde_json::to_string_pretty(&check).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn transient_api_errors_are_tried_again() {
        assert!(transient("GitHub API POST /issues/13/comments: io: failed to lookup address information: Try again"));
        assert!(transient(
            "GitHub API POST /check-runs returned HTTP 502: Bad Gateway"
        ));
        assert!(transient("GitLab POST /notes returned HTTP 429: too many"));
        assert!(transient(
            "GitHub API PATCH /x returned HTTP 403: You have exceeded a secondary rate limit"
        ));
        assert!(!transient(
            "GitHub API POST /check-runs returned HTTP 403: Resource not accessible by integration"
        ));
        assert!(!transient(
            "GitHub API POST /issues/1/comments returned HTTP 404: Not Found"
        ));
        assert!(!transient("GitHub created a comment without an id"));
        std::env::set_var("BITX_CI_RETRY_MS", "1");
        let st = Style::detect();
        let mut calls = 0;
        let r: Result<u32> = with_retries(&st, "comment", || {
            calls += 1;
            if calls < 3 {
                Err(anyhow!("GitHub API POST /x: io: timed out"))
            } else {
                Ok(7)
            }
        });
        assert_eq!((r.unwrap(), calls), (7, 3));
        let mut calls = 0;
        let r: Result<u32> = with_retries(&st, "comment", || {
            calls += 1;
            Err(anyhow!("GitHub API POST /x returned HTTP 503: down"))
        });
        assert!(r.is_err() && calls == POST_TRIES);
        let mut calls = 0;
        let r: Result<u32> = with_retries(&st, "comment", || {
            calls += 1;
            Err(anyhow!("GitHub API POST /x returned HTTP 404: Not Found"))
        });
        assert!(r.is_err() && calls == 1);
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
