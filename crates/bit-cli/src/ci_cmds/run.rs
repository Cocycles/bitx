//! `bitx ci run`: one CI entry point. It reads the CI event (bit_core::ci_event: GitHub Actions' event name and
//! payload, GitLab CI's, Azure Pipelines' or Bitbucket Pipelines' variables), plans the action and runs it with `ci pr` / `ci merge`'s own steps, rollback and summary:
//!
//! Before its first status, the run installs the workspace's dependencies (`--skip-install` when the pipeline does).
//!
//! - a push to a branch, or a pull request opened / reopened / synchronized: `ci verify`, then the branch's lane
//!   snapped and exported with `--keep-lane` semantics (one lane per branch, its history kept), mirroring the
//!   branch: the commit each update mirrored is marked on the lane (bit_core::lane_mirror), so a force-push or a
//!   rebase - or a base the branch merged after it released - resets the lane to the branch as it is, under the
//!   same lane object (a reopened pull request's lane comes back as its change request's); for a pull request,
//!   then its bit.cloud change request opened, or updated from the pull request's title and description, and the
//!   Ripple CI build reported on the pull request (`report.rs`: running, or with `--wait` its result) - with
//!   `--build`, the build this job ran before the export;
//! - a push to the default branch: `ci merge`, then the merged pull request's change request closed as merged (bit.cloud
//!   has no "mark merged" from outside: see bit_core::change_request) before its lane is archived;
//! - a pull request closed without merging: its change request closed, its lane archived;
//! - a deleted branch: its lane deleted;
//! - anything else: nothing, said so, exit 0. No CI event at all is an error naming the explicit commands.
//!
//! GitLab, Azure and Bitbucket run no pipeline for a closed pull request or a deleted branch: the run says so.
//!
//! Every step looks before it writes (the lane's change request by lane, an unchanged one left alone, the lane's
//! snaps compared against the remote lane), so a rerun of the same event creates nothing twice and tags nothing twice.

use anyhow::{anyhow, bail, Result};
use bit_core::change_request::{ChangeRequest, ChangeRequests, GitSource};
use bit_core::ci_event::{self, Action, Detected, PullRequest};
use bit_core::heads::LaneId;
use bit_core::program::BIT;

use super::*;

pub struct RunOptions {
    pub lane: Option<String>,
    pub dry_run: bool,
    /// `--no-export`: a dry run (dry_run is set too) whose pull request still gets its comment and check
    pub no_export: bool,
    pub json: bool,
    pub no_verify: bool,
    /// the workspace's dependencies aren't installed first (`--skip-install`: the pipeline installs them)
    pub skip_install: bool,
    /// open, update and close the pull request's bit.cloud change request (`--change-request`; off by default)
    pub change_request: bool,
    /// a pull request's run: wait for the Ripple CI build and report its result (else report it running)
    pub wait: bool,
    pub wait_timeout: std::time::Duration,
    pub wait_interval: std::time::Duration,
    /// also a Ripple simulation of the lane's dependents (a heavy, billed job)
    pub simulate: bool,
    /// the build pipeline in this job before the export (`--build`): the pull request's report is that build
    pub build: CiBuild,
    /// `--fail-on`: the API change that fails the pull request's check run
    pub fail_on: FailOn,
    /// `--impact-repo`: repositories that use the workspace's packages, in the pull request's impact
    pub impact_repos: Vec<String>,
    /// `--release-mode`: how a merge to the default branch releases (None: the workspace's setting, else its mode's)
    pub release_mode: Option<super::ReleaseMode>,
}

/// The note that ends the change request of a merged pull request's lane (and marks it handled, for reruns).
const MERGED_NOTE: &str = "released by `bitx ci merge`";

pub fn run(opts: RunOptions) -> Result<()> {
    let redirect = if opts.json {
        StdoutToStderr::start()
    } else {
        None
    };
    let st = Style::detect();
    // a fresh CI runner has no node_modules: status and the build need the workspace's dependencies, so the run
    // installs them before its first status (an up-to-date install takes under a second)
    IMPORT_FIRST.store(true, std::sync::atomic::Ordering::Relaxed);
    INSTALL_FIRST.store(!opts.skip_install, std::sync::atomic::Ordering::Relaxed);
    DRY_RUN.store(opts.dry_run, std::sync::atomic::Ordering::Relaxed);
    // a dry run writes nothing in the workspace or its scope - status's sync of bit.lock included (read-only mode,
    // for the whole run)
    let _read_only = opts.dry_run.then(bit_core::read_only::enable);
    let mut sum = Summary::new("run");
    sum.fail_on = opts.fail_on;
    sum.impact_repos = opts.impact_repos.clone();
    let mut guard = None;
    let env = |k: &str| std::env::var(k).ok();
    let r = match ci_event::detect(&env) {
        Some(mut det) => {
            complete_pull(&mut det);
            run_event(&st, &opts, &det, &mut sum, &mut guard)
        }
        None => Err(anyhow!(
            "{BIT} ci run found no CI event: it reads GitHub Actions' GITHUB_EVENT_NAME and GITHUB_EVENT_PATH, GitLab CI's CI_PIPELINE_SOURCE, Azure Pipelines' BUILD_REASON or Bitbucket Pipelines' BITBUCKET_* variables (other CI providers aren't supported yet).\nrun the step itself instead: {BIT} ci verify (every commit), {BIT} ci pr (a pull request's lane), {BIT} ci merge (after merging to the default branch)"
        )),
    };
    let report_opts = ReportOptions {
        wait: opts.wait,
        timeout: opts.wait_timeout,
        interval: opts.wait_interval,
        simulate: opts.simulate,
        dry_run: opts.dry_run && !opts.no_export,
        no_export: opts.no_export,
    };
    // a failed Ripple CI build fails the run after the export: nothing to roll back
    let ran = r.is_ok();
    let r = report::report(&st, r, &mut sum, &report_opts);
    finish_run(
        &st,
        r,
        &mut sum,
        guard.as_ref().filter(|_| !ran),
        redirect,
        opts.json,
    )
}

/// A pull request whose pipeline variables carry no title (Azure, Bitbucket): its title, description and page from
/// the host's API, when it answers.
fn complete_pull(det: &mut Detected) {
    let ci_event::Event::PullRequest { pull, .. } = &mut det.event else {
        return;
    };
    let Some(n) = pull.number.filter(|_| pull.title.is_empty()) else {
        return;
    };
    let Some(Ok(host)) = super::hosts::from_env() else {
        return;
    };
    if let Some((title, body, url)) = host.pull_details(n) {
        pull.title = title;
        pull.body = body;
        pull.url = url.or(pull.url.take());
    }
}

/// The repository's default branch: the event's, else the git host's API (Azure, Bitbucket), else git's.
fn event_default_branch(st: &Style, det: &Detected) -> String {
    if let Some(b) = &det.default_branch {
        return b.clone();
    }
    if det.provider != "github" {
        if let Some(b) = super::hosts::from_env()
            .and_then(|h| h.ok())
            .and_then(|h| h.default_branch())
        {
            return b;
        }
    }
    default_branch(st)
}

/// The action as the run's summary names it: a pull request's lane is "lane + change request" only when change
/// requests are on (`--change-request`).
fn action_name(a: &Action, change_requests: bool) -> &'static str {
    match a {
        Action::UpdateLane {
            change_request: Some(_),
            ..
        } if change_requests => "lane + change request",
        Action::UpdateLane { .. } => "lane",
        Action::EditChangeRequest { .. } => "change request",
        Action::Merge => "merge",
        Action::CloseLane { .. } => "close",
        Action::DeleteLane { .. } => "delete lane",
        Action::Nothing { .. } => "nothing",
    }
}

fn run_event(
    st: &Style,
    opts: &RunOptions,
    det: &Detected,
    sum: &mut Summary,
    guard: &mut Option<Rollback>,
) -> Result<()> {
    let default = event_default_branch(st, det);
    let action = ci_event::plan(&det.event, &default);
    sum.event = Some(det.name.clone());
    sum.action = Some(action_name(&action, opts.change_request));
    println!(
        " {} {}  {}",
        st.bold(bit_core::cmds!("{BIT} ci run")),
        st.dim("·"),
        st.dim(&format!(
            "{} event {} → {}",
            det.provider,
            det.name,
            action_name(&action, opts.change_request)
        ))
    );
    let undelivered = ci_event::undelivered(det.provider);
    if !undelivered.is_empty() {
        note(st, &format!("{} runs no pipeline for {}: archive such a lane with `{BIT} lane remove --remote <lane>`", det.provider, undelivered.join(" or ")));
    }
    // a pull request's run reports to it from here on, so a failure below (no token, a bad --lane) is on its
    // comment and check run too
    if let Action::UpdateLane {
        change_request: Some(p),
        ..
    } = &action
    {
        sum.pull = Some(report::PullTarget {
            number: p.number,
            head_sha: p.head_sha.clone(),
        });
    }
    // a step that exports to bit.cloud needs a token: none fails now, before the install, verify and snap
    if !opts.dry_run {
        match &action {
            Action::UpdateLane { branch, .. } => {
                super::token::require(&ws()?, &[&lane_of(opts, branch)?.scope])?
            }
            Action::Merge => super::token::require(&ws()?, &[])?,
            _ => {}
        }
    }
    match action {
        // the release pull request's own branch: verified, no lane (its merge releases)
        Action::UpdateLane { branch, .. }
            if super::release::branch(&ws()?, &default).is_ok_and(|b| b == branch)
                && super::release::mode(&ws()?, opts.release_mode)
                    .is_ok_and(|m| m == super::ReleaseMode::Pr) =>
        {
            sum.status = "no-action";
            sum.set_git(None);
            if !opts.no_verify {
                sum.phase("verify");
                verify()?;
            }
            println!(" {} {branch} is the release pull request's branch: verified, no lane (merging it tags and exports)", st.dim("·"));
            Ok(())
        }
        // the pull request gets its report whether or not change requests are on: every run of it updates the one
        // comment and check run, a run with nothing new to export too
        Action::UpdateLane {
            branch,
            change_request,
        } => update_lane(
            st,
            opts,
            det,
            &branch,
            change_request.as_ref(),
            &default,
            sum,
            guard,
        ),
        Action::EditChangeRequest { .. } if !opts.change_request => {
            sum.status = "no-action";
            sum.set_git(None);
            println!(
                " {} nothing to do: change requests are off (--change-request turns them on)",
                st.dim("·")
            );
            Ok(())
        }
        Action::EditChangeRequest { branch, pull } => {
            let lane = lane_of(opts, &branch)?;
            sum.lane = Some(lane.to_string());
            sum.set_git(None);
            sync_change_request(st, sum, &lane, &pull, det, "edited", opts.dry_run)
        }
        Action::Merge => match super::release::mode(&ws()?, opts.release_mode)? {
            super::ReleaseMode::Pr => super::release::merged(st, opts, sum, guard, &default),
            super::ReleaseMode::OnMerge => merge_default_branch(st, opts, sum, guard),
        },
        Action::CloseLane { branch, .. } => close_lane(st, opts, &branch, sum),
        // (the release pull request's branch, deleted after its merge: it never had a lane)
        Action::DeleteLane { branch }
            if super::release::branch(&ws()?, &default).is_ok_and(|b| b == branch)
                && super::release::mode(&ws()?, opts.release_mode)
                    .is_ok_and(|m| m == super::ReleaseMode::Pr) =>
        {
            sum.status = "no-action";
            sum.set_git(None);
            println!(
                " {} {branch} is the release pull request's branch: it has no lane",
                st.dim("·")
            );
            Ok(())
        }
        Action::DeleteLane { branch } => delete_lane(st, opts, &branch, sum),
        Action::Nothing { reason } => {
            sum.status = "no-action";
            sum.set_git(None);
            println!(" {} nothing to do: {reason}", st.dim("·"));
            // (an event the workflow bitx writes doesn't send - a manual dispatch, a schedule: the steps to run
            // instead; a pull request's or a branch's event it sends has none to point to)
            if !(det.name.starts_with("pull_request")
                || det.name.starts_with("push")
                || det.name.starts_with("delete"))
            {
                note(st, bit_core::cmds!("the explicit steps: {BIT} ci verify (every commit) · {BIT} ci pr (a pull request's lane) · {BIT} ci merge (after a merge)"));
            }
            Ok(())
        }
    }
}

/// Whether `--build` (or force_local_build) stands in for verify's build and tests: in manifest mode, with its tests
/// (`--skip-tests` would test nothing), when the pipeline runs on what's snapped.
fn pipeline_verifies(opts: &RunOptions) -> bool {
    let b = opts.build.resolve(&[]);
    b.build && !b.skip_tests && ws().is_ok_and(|w| w.is_manifest_mode())
}

/// `--lane`, else the branch's lane (`<defaultScope>/<branch>`).
fn lane_of(opts: &RunOptions, branch: &str) -> Result<LaneId> {
    let s = match &opts.lane {
        Some(l) => l.clone(),
        None => lane_for_branch(&ws()?, branch)?,
    };
    LaneId::parse(&s)
        .filter(|l| !l.scope.is_empty())
        .ok_or_else(|| anyhow!("\"{s}\" isn't a lane id (scope/name)"))
}

/// verify, then `ci pr --keep-lane` onto the branch's lane, which mirrors the branch: created, snapped on top, or
/// reset to the branch as it is (`pr_mirroring_lane`); a pull request's change request after it (with
/// `--change-request`). A pull request's run reports to it either way.
#[allow(clippy::too_many_arguments)]
fn update_lane(
    st: &Style,
    opts: &RunOptions,
    det: &Detected,
    branch: &str,
    pull: Option<&PullRequest>,
    default: &str,
    sum: &mut Summary,
    guard: &mut Option<Rollback>,
) -> Result<()> {
    if let Some(p) = pull {
        sum.pull = Some(report::PullTarget {
            number: p.number,
            head_sha: p.head_sha.clone(),
        });
    }
    let lane = lane_of(opts, branch)?;
    let pr_action = match &det.event {
        ci_event::Event::PullRequest { action, .. } => action.as_str(),
        _ => "push",
    };
    // before anything reads the checkout: a pull request's merge checkout is swapped for its head
    let target = mirror_target(st, branch, pull, default);
    if opts.no_verify {
        note(st, "skipping ci verify (--no-verify)");
    } else if pipeline_verifies(opts) {
        // --build in manifest mode: the build pipeline builds and tests what the lane gets before its export -
        // verify's own build would be the same work twice (when nothing is snapped, verify runs after all: below)
        sum.phase("verify");
        verify_status(st, false)?;
        note(st, "--build: the build pipeline runs on the lane's versions before the export (verify checks the status only)");
    } else {
        sum.phase("verify");
        verify()?;
    }
    // a pull request's checkout is GitHub's merge commit: the snap message is the branch head's commit, else the title
    let message = pull.and_then(|p| {
        p.head_sha
            .as_deref()
            .and_then(commit_message)
            .or_else(|| Some(p.title.clone()).filter(|t| !t.is_empty()))
    });
    // (a pull request's run only: a push's run touches no change request, not even to read one)
    let recreate_hash =
        if opts.change_request && !opts.dry_run && pull.is_some() && target.is_some() {
            archived_lane_hash(st, &lane, pr_action)
        } else {
            None
        };
    let pr_opts = PrOptions {
        message,
        lane: Some(lane.to_string()),
        build: opts.build,
        strict: false,
        dry_run: opts.dry_run,
        keep_lane: true,
        skip_cleanup: false,
        skip_tasks: None,
        json: false,
        change_request: false,
        mirror: target,
        recreate_hash,
        release_mode: opts.release_mode,
        pull_title: pull
            .map(|p| p.title.clone())
            .filter(|t| !t.trim().is_empty()),
        ..PrOptions::default()
    };
    run_pr(st, &pr_opts, sum, guard)?;
    // (nothing snapped - a rerun, a push with nothing new - so no build pipeline ran: verify as without --build)
    if !opts.no_verify && pipeline_verifies(opts) && sum.local_build.is_none() {
        sum.phase("verify");
        verify()?;
    }
    if let Some(p) = pull.filter(|_| opts.change_request) {
        sum.phase("change request");
        let action = if pr_action == "push" {
            "opened"
        } else {
            pr_action
        };
        sync_change_request(st, sum, &lane, p, det, action, opts.dry_run)?;
    }
    Ok(())
}

/// The git state this run's lane mirrors: the branch's head commit, where it forks from its base branch (the pull
/// request's base, else the default branch) and the branch. A pull request's CI checkout is often its merge with
/// the base (GitHub's `refs/pull/N/merge`, GitLab's merged results, Azure's pull request builds): the pull
/// request's head is checked out instead, so the lane mirrors the branch - what the pull request's diff shows,
/// against where it forked - rather than the base's newer changes merged into it, and the push event's run and the
/// pull request event's run of one push mirror the same commit. None outside a git checkout.
fn mirror_target(
    st: &Style,
    branch: &str,
    pull: Option<&PullRequest>,
    default: &str,
) -> Option<bit_core::lane_mirror::Mirrored> {
    let short = |c: &str| c[..7.min(c.len())].to_string();
    let base_ref = pull
        .and_then(|p| p.base_ref.clone())
        .unwrap_or_else(|| default.to_string());
    let mut commit = git(&["rev-parse", "HEAD"]).ok().filter(|c| !c.is_empty())?;
    if let Some(head) = pull
        .and_then(|p| p.head_sha.clone())
        .filter(|h| *h != commit)
    {
        let parents = git(&["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap_or_default();
        let merge_of_head = parents.split_whitespace().skip(1).count() > 1
            && parents.split_whitespace().skip(1).any(|p| p == head);
        let clean =
            git(&["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|s| s.is_empty());
        if merge_of_head && clean && git(&["checkout", "-q", "--detach", &head]).is_ok() {
            note(st, &format!("checked out the pull request's head {} (the CI checkout is its merge with {base_ref}): the lane mirrors the branch", short(&head)));
            commit = head;
        } else {
            note(st, &format!("the checkout ({}) isn't the pull request's head ({}): the lane mirrors the checkout", short(&commit), short(&head)));
        }
    }
    let base = [format!("origin/{base_ref}"), base_ref.clone()]
        .iter()
        .find_map(|b| git(&["merge-base", &commit, b]).ok())
        .filter(|c| !c.is_empty());
    Some(bit_core::lane_mirror::Mirrored {
        commit,
        base,
        branch: branch.to_string(),
    })
}

/// With change requests on, a lane the remote doesn't have: the hash of the lane its change request is bound to
/// (bit.cloud binds one to its lane's hash when it's created), when that change request is this branch's - open
/// (its lane was archived under it, e.g. a reset whose export failed) or closed and the pull request just reopened,
/// not one closed as merged (a merged branch's name used again). The lane is re-created under that hash: bit.cloud
/// takes the same lane back (its index un-archives the lane of that hash) and the change request shows it again.
fn archived_lane_hash(st: &Style, lane: &LaneId, pr_action: &str) -> Option<String> {
    if remote_has_lane(lane).unwrap_or(true) {
        return None;
    }
    let api = ChangeRequests::new().ok().filter(|a| a.logged_in())?;
    let cr = match api.find_by_lane(&lane.to_string()) {
        Ok(cr) => cr?,
        Err(e) => {
            note(
                st,
                &format!(
                    "couldn't look up the change request of {lane} ({}): the lane is created anew",
                    super::short_reason(&format!("{e:#}"))
                ),
            );
            return None;
        }
    };
    let ours = cr.is_open()
        || (cr.status == "CLOSED"
            && pr_action == "reopened"
            && !cr.description.contains(MERGED_NOTE));
    let hash = cr.lane_hash.clone().filter(|_| ours)?;
    note(st, &format!("lane {lane} isn't on the remote: re-creating it as the lane change request #{} is on ({})", cr.number, &hash[..7]));
    Some(hash)
}

/// `ci pr --change-request`: the pull request from the CI event when there is one, else the HEAD commit (subject as
/// the title, body as the description).
pub(super) fn change_request_for_pr(st: &Style, sum: &mut Summary, dry_run: bool) -> Result<()> {
    let lane = sum
        .lane
        .as_deref()
        .and_then(LaneId::parse)
        .ok_or_else(|| anyhow!("no lane to open a change request for"))?;
    let env = |k: &str| std::env::var(k).ok();
    let det = ci_event::detect(&env);
    let (pull, action) = match det.as_ref().map(|d| &d.event) {
        Some(ci_event::Event::PullRequest { pull, action, .. }) => (pull.clone(), action.clone()),
        _ => {
            let message = commit_message("HEAD").unwrap_or_default();
            let (title, body) = message.split_once("\n\n").unwrap_or((&message, ""));
            let branch = git(&["branch", "--show-current"]).unwrap_or_default();
            (
                PullRequest {
                    title: title.trim().to_string(),
                    body: body.trim().to_string(),
                    head_ref: branch,
                    ..Default::default()
                },
                "opened".to_string(),
            )
        }
    };
    let det = det.unwrap_or(Detected {
        provider: "git",
        repo_provider: "git",
        name: "local".into(),
        event: ci_event::Event::Other {
            name: "local".into(),
        },
        repo: None,
        default_branch: None,
    });
    sync_change_request(st, sum, &lane, &pull, &det, &action, dry_run)
}

/// The change request's description: the pull request's, and where it comes from (stable across pushes, so an
/// unchanged pull request leaves the change request alone).
fn describe(pull: &PullRequest, det: &Detected) -> String {
    let mut d = pull.body.trim().to_string();
    let Some(n) = pull.number else { return d };
    let link = match &pull.url {
        Some(u) => format!("[#{n}]({u})"),
        None => format!("#{n}"),
    };
    let base = pull
        .base_ref
        .as_deref()
        .map(|b| format!(" → `{b}`"))
        .unwrap_or_default();
    let link = if det.repo_provider == "gitlab" {
        link.replacen('#', "!", 1)
    } else {
        link
    };
    let what = match det.repo_provider {
        "github" => "GitHub pull request",
        "gitlab" => "GitLab merge request",
        "azure-devops" => "Azure DevOps pull request",
        "bitbucket" => "Bitbucket pull request",
        other => other,
    };
    if !d.is_empty() {
        d.push_str("\n\n---\n");
    }
    d.push_str(&format!(
        "{what} {link} (`{}`{base}), kept in sync by `bitx ci run`.",
        pull.head_ref
    ));
    d
}

fn git_source(pull: &PullRequest, det: &Detected) -> GitSource {
    GitSource {
        provider: det.repo_provider.to_string(),
        repo: det.repo.clone(),
        pr_number: pull.number,
        pr_url: pull.url.clone(),
        branch: pull.head_ref.clone(),
        base_branch: pull.base_ref.clone(),
    }
}

/// bit.cloud's change request API, when there's a token; None (said so) without one.
fn api(st: &Style, sum: &mut Summary) -> Result<Option<ChangeRequests>> {
    let api = ChangeRequests::new()?;
    if !api.logged_in() {
        println!(" {} not logged in to bit.cloud ({BIT} login, or BIT_CLOUD_TOKEN in CI): the change request is skipped", st.yellow("⚠"));
        sum.change_request = Some(CrOutcome {
            note: Some("not logged in".into()),
            ..CrOutcome::new("skipped")
        });
        return Ok(None);
    }
    Ok(Some(api))
}

fn outcome(result: &str, cr: &ChangeRequest, api: &ChangeRequests) -> CrOutcome {
    CrOutcome {
        result: result.into(),
        number: Some(cr.number),
        url: Some(cr.url(api.cloud_domain())),
        note: None,
    }
}

/// The lane's change request in step with the pull request: created when the lane has none (or only finished ones),
/// its title and description updated when they differ, reopened when the pull request was. A change request closed
/// on bit.cloud stays closed on a push. The lane must be on the remote: bit.cloud opens change requests of lanes.
fn sync_change_request(
    st: &Style,
    sum: &mut Summary,
    lane: &LaneId,
    pull: &PullRequest,
    det: &Detected,
    pr_action: &str,
    dry_run: bool,
) -> Result<()> {
    section(st, "📝 Change Request");
    let title = if pull.title.trim().is_empty() {
        lane.name.clone()
    } else {
        pull.title.trim().to_string()
    };
    let description = describe(pull, det);
    if dry_run {
        note(
            st,
            &format!("dry-run: the change request of {lane} (\"{title}\") isn't opened or updated"),
        );
        sum.change_request = Some(CrOutcome {
            note: Some("dry-run".into()),
            ..CrOutcome::new("skipped")
        });
        return Ok(());
    }
    if pr_action != "edited" && !remote_has_lane(lane)? {
        note(
            st,
            &format!("lane {lane} isn't on the remote (nothing was snapped): no change request"),
        );
        sum.change_request = Some(CrOutcome {
            note: Some("the lane isn't on the remote".into()),
            ..CrOutcome::new("skipped")
        });
        return Ok(());
    }
    let Some(api) = api(st, sum)? else {
        return Ok(());
    };
    let existing = api.find_by_lane(&lane.to_string())?;
    let (result, cr) = match existing {
        Some(cr) if cr.is_open() && cr.name == title && cr.description == description => {
            ("unchanged", cr)
        }
        Some(cr) if cr.is_open() => ("updated", api.edit(&cr, &title, &description)?),
        Some(cr) if cr.status == "CLOSED" && pr_action == "reopened" => {
            let cr = api.reopen(&cr)?;
            if cr.name != title || cr.description != description {
                api.edit(&cr, &title, &description)?;
            }
            ("reopened", cr)
        }
        Some(cr) if cr.status == "CLOSED" => {
            println!(
                " {} change request #{} of {lane} was closed on bit.cloud: left closed",
                st.yellow("⚠"),
                cr.number
            );
            sum.change_request = Some(CrOutcome {
                note: Some("closed on bit.cloud".into()),
                ..outcome("left-closed", &cr, &api)
            });
            return Ok(());
        }
        _ if pr_action == "edited" => {
            note(
                st,
                &format!("lane {lane} has no open change request: nothing to edit"),
            );
            sum.change_request = Some(CrOutcome::new("none"));
            return Ok(());
        }
        // none yet, or only merged / released / archived ones: a new one
        _ => (
            "created",
            api.create(
                &lane.to_string(),
                &title,
                &description,
                Some(&git_source(pull, det)),
            )?,
        ),
    };
    let o = outcome(result, &cr, &api);
    println!(
        " {} change request #{} {result}  {}",
        st.green("✓"),
        cr.number,
        st.dim(o.url.as_deref().unwrap_or(""))
    );
    sum.change_request = Some(o);
    Ok(())
}

/// `ci merge`, with the merged lane's change request closed as merged before the lane is archived.
fn merge_default_branch(
    st: &Style,
    opts: &RunOptions,
    sum: &mut Summary,
    guard: &mut Option<Rollback>,
) -> Result<()> {
    if opts.dry_run {
        sum.status = "dry-run";
        sum.lane = Some("main".into());
        sum.set_git(None);
        println!(" {} dry-run: would run ci merge (tag, export, commit .bitmap), close the merged lane's change request and archive the lane", st.yellow("◌"));
        return Ok(());
    }
    let merge_opts = MergeOptions {
        message: None,
        build: opts.build,
        strict: false,
        release: None,
        pre_id: None,
        auto_release: None,
        increment_by: 1,
        versions: None,
        verbose: false,
        auto_merge_resolve: None,
        force_theirs: false,
        lane_name: opts.lane.clone(),
        skip_push: false,
        no_bitmap_commit: false,
        json: false,
        change_request: opts.change_request,
        // (`ci run` checks the release's Ripple CI build in its report, after the merge)
        wait: false,
        wait_timeout: opts.wait_timeout,
        wait_interval: opts.wait_interval,
    };
    run_merge(st, &merge_opts, sum, guard)
}

/// The merged lane's open change request: the merge noted in its description, then closed - bit.cloud can't mark
/// it merged from outside (its `merge` mutation merges and releases on bit.cloud itself, a second release). A
/// change request already closed, merged or released is left alone: marked exactly once across reruns.
pub(super) fn close_merged_change_request(
    st: &Style,
    sum: &mut Summary,
    lane: &LaneId,
) -> Result<()> {
    section(st, "📝 Change Request");
    let Some(api) = api(st, sum)? else {
        return Ok(());
    };
    let Some(cr) = api.find_by_lane(&lane.to_string())? else {
        note(st, &format!("lane {lane} has no change request"));
        sum.change_request = Some(CrOutcome::new("none"));
        return Ok(());
    };
    if !cr.is_open() {
        note(
            st,
            &format!(
                "change request #{} is already {}: nothing to mark",
                cr.number,
                cr.status.to_lowercase()
            ),
        );
        sum.change_request = Some(outcome(
            &format!("already-{}", cr.status.to_lowercase()),
            &cr,
            &api,
        ));
        return Ok(());
    }
    if !cr.description.contains(MERGED_NOTE) {
        let pr = sum
            .git
            .as_ref()
            .and_then(|g| {
                g.pr_number
                    .map(|n| format!(" (pull request #{n}, {})", &g.sha[..7.min(g.sha.len())]))
            })
            .unwrap_or_default();
        let released: Vec<String> = sum
            .components
            .iter()
            .chain(sum.dependents.iter())
            .map(Released::label)
            .collect();
        let what = if released.is_empty() {
            String::new()
        } else {
            format!(": {}", released.join(", "))
        };
        let description = format!(
            "{}\n\n---\nMerged in git{pr} and {MERGED_NOTE}{what}.",
            cr.description.trim_end()
        )
        .trim_start()
        .to_string();
        api.edit(&cr, &cr.name, &description)?;
    }
    let closed = api.close(&cr)?;
    println!(
        " {} change request #{} closed as merged  {}",
        st.green("✓"),
        closed.number,
        st.dim(&closed.url(api.cloud_domain()))
    );
    sum.change_request = Some(CrOutcome {
        note: Some("bit.cloud has no external \"mark merged\": closed with a merge note".into()),
        ..outcome("closed-as-merged", &closed, &api)
    });
    Ok(())
}

/// A pull request closed without merging: its change request closed, its lane archived.
fn close_lane(st: &Style, opts: &RunOptions, branch: &str, sum: &mut Summary) -> Result<()> {
    let lane = lane_of(opts, branch)?;
    sum.lane = Some(lane.to_string());
    sum.set_git(None);
    if opts.dry_run {
        sum.status = "dry-run";
        println!(
            " {} dry-run: would close the change request of {lane} and archive the lane",
            st.yellow("◌")
        );
        return Ok(());
    }
    // (change requests off: no section for them)
    if opts.change_request {
        sum.phase("change request");
        section(st, "📝 Change Request");
        if let Some(api) = api(st, sum)? {
            match api.find_by_lane(&lane.to_string())? {
                Some(cr) if cr.is_open() => {
                    let closed = api.close(&cr)?;
                    println!(
                        " {} change request #{} closed",
                        st.green("✓"),
                        closed.number
                    );
                    sum.change_request = Some(outcome("closed", &closed, &api));
                }
                Some(cr) => {
                    note(
                        st,
                        &format!(
                            "change request #{} is already {}",
                            cr.number,
                            cr.status.to_lowercase()
                        ),
                    );
                    sum.change_request = Some(outcome(
                        &format!("already-{}", cr.status.to_lowercase()),
                        &cr,
                        &api,
                    ));
                }
                None => {
                    note(st, &format!("lane {lane} has no change request"));
                    sum.change_request = Some(CrOutcome::new("none"));
                }
            }
        }
    }
    sum.phase("lane cleanup");
    remove_remote_lane(st, &lane)
}

/// A deleted branch: its lane deleted on the remote.
fn delete_lane(st: &Style, opts: &RunOptions, branch: &str, sum: &mut Summary) -> Result<()> {
    let lane = lane_of(opts, branch)?;
    sum.lane = Some(lane.to_string());
    sum.set_git(None);
    if opts.dry_run {
        sum.status = "dry-run";
        println!(" {} dry-run: would delete lane {lane}", st.yellow("◌"));
        return Ok(());
    }
    sum.phase("lane cleanup");
    remove_remote_lane(st, &lane)
}

fn remove_remote_lane(st: &Style, lane: &LaneId) -> Result<()> {
    section(st, "🧹 Lane Cleanup");
    if !remote_has_lane(lane)? {
        println!(" {} {}", st.dim("·"), super::no_remote_lane(lane));
        return Ok(());
    }
    if !archive_lane(st, lane)? && remote_has_lane(lane)? {
        bail!("unable to delete remote lane {lane}: the remote still lists it");
    }
    println!(" {} lane '{lane}' archived", st.green("✓"));
    Ok(())
}
