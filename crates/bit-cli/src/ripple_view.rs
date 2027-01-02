//! `bitx ripple list | log | errors | retry | stop | simulate`: Ripple CI jobs on bit.cloud, in legacy
//! `bit ripple`'s output and JSON shapes (`bitx_cap_ripple::ripple` does the work).
//!
//! Like legacy, a job that can't be found or acted on is a red message on a successful exit; a transport or
//! API failure, or bad flags, is an error.

use anyhow::Result;
use bit_core::program::BIT;
use bitx_cap_ripple::ripple::{self, CiGraphNode, ComponentBuildSummary, JobSource, LastExport, RippleJob, SimulateFlags};
use serde_json::{json, Map, Value};

use crate::pretty::Style;

fn gray(st: &Style, s: &str) -> String {
    st.paint("90", s)
}

fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// A JSON object of the entries that have a value (JS's JSON.stringify drops undefined ones)
fn object(entries: Vec<(&str, Option<Value>)>) -> Value {
    Value::Object(entries.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect::<Map<_, _>>())
}

fn source_json(s: Option<JobSource>) -> Option<Value> {
    s.map(|s| serde_json::to_value(s).unwrap_or_default())
}

fn last_export_json(l: &Option<LastExport>) -> Option<Value> {
    l.as_ref().map(|l| l.raw.clone())
}

/// A phase in its color (legacy colorPhase)
fn color_phase(st: &Style, phase: Option<&str>) -> String {
    let Some(p) = phase.filter(|p| !p.is_empty()) else { return st.yellow("unknown") };
    match p.to_uppercase().as_str() {
        "SUCCESS" => st.green(p),
        "FAILED" | "FAILURE" => st.red(p),
        "RUNNING" | "IN_PROGRESS" => st.blue(p),
        "STOPPED" | "PAUSED" => gray(st, p),
        _ => st.yellow(p),
    }
}

/// legacy's cli-table with no borders: a cyan header row, cells padded by one space and joined by one
fn table(st: &Style, head: &[&str], rows: &[Vec<String>]) -> String {
    let width = |s: &str| bitx_ansi::strip_ansi(s).chars().count();
    let mut widths: Vec<usize> = head.iter().map(|h| width(h)).collect();
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            widths[i] = widths[i].max(width(c));
        }
    }
    let line = |cells: Vec<String>| cells.iter().enumerate().map(|(i, c)| format!(" {c}{} ", " ".repeat(widths[i] - width(c)))).collect::<Vec<_>>().join(" ");
    let mut out = vec![line(head.iter().map(|h| st.cyan(h)).collect())];
    out.extend(rows.iter().map(|r| line(r.clone())));
    out.join("\n")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    format!("{}…", s.chars().take(max - 1).collect::<String>())
}

/// "✓ Your last export (2 minutes ago) to main succeeded." and the like, above a job resolved from it
fn last_export_header(st: &Style, last: &LastExport, job: &RippleJob) -> String {
    let age = bitx_time::format_age(&last.timestamp);
    let target = last.lane.as_ref().map_or("main".to_string(), |l| format!("lane \"{l}\""));
    let phase = job.phase().map(str::to_uppercase);
    if ripple::is_success_phase(phase.as_deref()) {
        return st.green(&format!("✓ Your last export ({age}) to {target} succeeded."));
    }
    if ripple::is_failed_phase(phase.as_deref()) {
        return st.red(&format!("✗ Your last export ({age}) to {target} failed."));
    }
    gray(st, &format!("Your last export ({age}) to {target} — status: {}.", color_phase(st, phase.as_deref())))
}

/// `bitx ripple` without a subcommand
pub fn no_subcommand() -> Result<()> {
    println!("[ripple] please specify a subcommand. See --help for available commands.");
    bit_core::diag::exit(1);
}

pub struct ListFlags {
    pub all: bool,
    pub owner: Option<String>,
    pub scope: Option<String>,
    pub lane: Option<String>,
    pub user: Option<String>,
    pub status: Option<String>,
    pub limit: Option<String>,
    pub json: bool,
}

/// The Ripple capability (docs/harmony-2.md): every subcommand goes through it (the same bit-core calls). Retry, stop
/// and simulate write to bit.cloud only, not the workspace: no workspace lock.
fn ripple() -> Result<std::sync::Arc<bitx_capabilities::cloud::Ripple>> {
    Ok(crate::cap_cmd::app()?.get::<bitx_capabilities::cloud::Ripple>()?)
}

pub fn list(f: ListFlags) -> Result<()> {
    let input = bitx_capabilities::cloud::JobListInput { all: f.all, owner: f.owner.clone(), scope: f.scope.clone(), lane: f.lane.clone(), user: f.user.clone(), status: f.status.clone(), limit: f.limit.clone() };
    let bitx_capabilities::cloud::JobList { jobs, owner } = ripple()?.list(input, &harmony::Progress::silent())?;
    if f.json {
        return print_json(&json!({ "jobs": jobs }));
    }
    let st = Style::detect();
    if jobs.is_empty() {
        let hint = if let Some(l) = &f.lane {
            format!(" for lane \"{l}\"")
        } else if let Some(s) = &f.scope {
            format!(" for scope \"{s}\"")
        } else if let Some(o) = &owner {
            format!(" for owner \"{o}\"")
        } else {
            String::new()
        };
        let tip = if owner.is_some() { " Use --all to see jobs from all owners." } else { "" };
        println!("{}", st.yellow(&format!("No Ripple CI jobs found{hint}.{tip}")));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = jobs
        .iter()
        .map(|j| {
            let name = truncate(&list_name(j.name.as_deref()), 40);
            vec![
                j.id().to_string(),
                if j.simulation == Some(true) { format!("{name}{}", st.dim(" (simulation)")) } else { name },
                j.lane_id.as_deref().and_then(|l| l.split('/').next()).filter(|s| !s.is_empty()).unwrap_or("-").to_string(),
                color_phase(&st, j.phase()),
                j.user.as_ref().and_then(|u| u.username.clone()).filter(|u| !u.is_empty()).unwrap_or_else(|| "-".into()),
                j.started_at().map_or("-".into(), bitx_time::format_local),
                bitx_time::format_duration(j.started_at(), j.finished_at()),
            ]
        })
        .collect();
    if let Some(o) = &owner {
        println!("{}", gray(&st, &format!("showing jobs for owner \"{o}\" (use --all for all jobs)")));
    }
    println!("{}", table(&st, &["Job ID", "Name", "Scope", "Status", "User", "Started", "Duration"], &rows));
    Ok(())
}

pub fn log(job_id: Option<&str>, lane: Option<&str>, component: Option<&str>, json_out: bool) -> Result<()> {
    let input = bitx_capabilities::cloud::JobStatusInput { job: job_id.map(String::from), lane: lane.map(String::from), component: component.map(String::from) };
    let found = ripple()?.status(input, &harmony::Progress::silent())?;
    if json_out {
        let build = found.component_build.as_ref().map(serde_json::to_value).transpose()?;
        return print_json(&object(vec![
            ("job", Some(serde_json::to_value(&found.job)?)),
            ("componentBuild", build),
            ("source", source_json(found.source)),
            ("lastExport", last_export_json(&found.last_export)),
        ]));
    }
    let st = Style::detect();
    let Some(job) = &found.job else {
        let msg = match job_id {
            Some(id) => format!("Job \"{id}\" not found."),
            None => found.error.clone().unwrap_or_else(|| "Could not find a Ripple CI job.".into()),
        };
        println!("{}", st.red(&msg));
        return Ok(());
    };
    let mut lines = Vec::new();
    if let (Some(JobSource::LastExport), Some(last)) = (found.source, &found.last_export) {
        lines.push(last_export_header(&st, last, job));
        lines.push(String::new());
    }
    lines.push(st.bold("Job Details"));
    lines.push(format!("  {}       {}", st.cyan("ID:"), job.id()));
    if let Some(n) = job.name.as_deref().filter(|n| !n.is_empty()) {
        lines.push(format!("  {}     {n}", st.cyan("Name:")));
    }
    lines.push(format!("  {}   {}", st.cyan("Status:"), color_phase(&st, job.phase())));
    if let Some(l) = job.lane_id.as_deref().filter(|l| !l.is_empty()) {
        lines.push(format!("  {}     {l}", st.cyan("Lane:")));
    }
    if let Some(u) = job.user.as_ref().filter(|u| u.display_name.as_deref().is_some_and(|d| !d.is_empty())) {
        lines.push(format!("  {}     {} ({})", st.cyan("User:"), u.display_name.as_deref().unwrap_or_default(), u.username.as_deref().unwrap_or("undefined")));
    }
    if let Some(s) = job.started_at().filter(|s| !s.is_empty()) {
        lines.push(format!("  {}  {}", st.cyan("Started:"), bitx_time::format_local(s)));
    }
    if let Some(s) = job.finished_at().filter(|s| !s.is_empty()) {
        lines.push(format!("  {} {}", st.cyan("Finished:"), bitx_time::format_local(s)));
    }
    lines.push(format!("  {}      {}", st.cyan("URL:"), found.url.as_deref().unwrap_or_default()));
    match component {
        Some(c) => component_detail(&st, found.component_build.clone().flatten(), &mut lines, job, c)?,
        None => component_list(&st, &mut lines, &ripple::ci_graph_nodes(job)),
    }
    println!("{}", lines.join("\n"));
    Ok(())
}

/// `summary`: the component's build summary in the job, as the Ripple capability fetched it
fn component_detail(st: &Style, summary: Option<ComponentBuildSummary>, lines: &mut Vec<String>, job: &RippleJob, component: &str) -> Result<()> {
    lines.push(String::new());
    let Some(summary) = summary else {
        lines.push(st.yellow(&format!("No build summary found for component \"{component}\" in this job.")));
        // (its container's state, and where its log is: a component that failed before its tasks ran has none)
        let bare = component.split('@').next().unwrap_or(component);
        if let Some(node) = ripple::ci_graph_nodes(job).into_iter().find(|n| n.component_ids.iter().any(|c| c == bare || c == component)) {
            lines.push(format!("  {}  {}", st.cyan("Container:"), node.container_name));
            lines.push(format!("  {}     {}", st.cyan("Status:"), color_phase(st, Some(&node.phase))));
            if ripple::is_failed_phase(Some(&node.phase)) {
                lines.push(gray(st, &format!("  {} ripple errors {} shows its build log", bit_core::program::BIT, job.id())));
            }
        }
        return Ok(());
    };
    lines.push(st.bold(&format!("Build Tasks for {}", summary.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(component))));
    let tasks = summary.tasks.unwrap_or_default();
    if tasks.is_empty() {
        lines.push(gray(st, "  No build tasks found."));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = tasks
        .iter()
        .map(|t| {
            let status = t.status.clone().unwrap_or_default();
            vec![
                t.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "-".into()),
                color_phase(st, status.status.as_deref()),
                t.start_time.as_deref().filter(|s| !s.is_empty()).map_or("-".into(), bitx_time::format_local),
                match status.warnings.filter(|w| *w > 0) {
                    Some(w) => st.yellow(&w.to_string()),
                    None => "0".into(),
                },
            ]
        })
        .collect();
    lines.push(table(st, &["Task", "Status", "Started", "Warnings"], &rows));
    Ok(())
}

/// The job's components with how their container did (the first 30)
fn component_list(st: &Style, lines: &mut Vec<String>, nodes: &[CiGraphNode]) {
    if nodes.is_empty() {
        return;
    }
    let total: usize = nodes.iter().map(|n| n.component_ids.len()).sum();
    lines.push(String::new());
    lines.push(st.bold(&format!("Components ({total})")));
    lines.push(gray(st, "  Use --component <id> to see build tasks for a specific component"));
    let mut shown = 0;
    for node in nodes {
        if shown >= 30 {
            lines.push(gray(st, &format!("  ... and {} more", total - shown)));
            break;
        }
        let icon = if ripple::is_failed_phase(Some(&node.phase)) {
            st.red("✗")
        } else if ripple::is_success_phase(Some(&node.phase)) {
            st.green("✓")
        } else {
            st.yellow("○")
        };
        for id in &node.component_ids {
            if shown >= 30 {
                break;
            }
            lines.push(format!("  {icon} {id}"));
            shown += 1;
        }
    }
}

pub fn errors(job_id: Option<&str>, lane: Option<&str>, full_log: bool, json_out: bool) -> Result<()> {
    let input = bitx_capabilities::cloud::JobErrorsInput { job: job_id.map(String::from), lane: lane.map(String::from), full_log };
    let found = ripple()?.errors(input, &harmony::Progress::silent())?;
    let st = Style::detect();
    // (a found job always comes with its build report)
    let Some((job, report)) = found.job.as_ref().zip(found.report.as_ref()) else {
        if json_out {
            return print_json(&object(vec![
                ("error", Some(json!(found.error.clone().unwrap_or_else(|| "No job found".into())))),
                ("job", Some(Value::Null)),
                ("ciNodes", Some(json!([]))),
                ("containerLogs", Some(json!({}))),
                ("source", source_json(found.source)),
                ("lastExport", last_export_json(&found.last_export)),
            ]));
        }
        let msg = if let Some(id) = job_id {
            format!("Job \"{id}\" not found.")
        } else if let Some(l) = lane.map(String::from).or_else(|| found.current_lane.clone()) {
            format!("No Ripple CI job found for lane \"{l}\".")
        } else {
            found.error.clone().unwrap_or_else(|| "Could not find a Ripple CI job. Provide a job ID, use --lane, or run from a workspace with a recent export.".into())
        };
        println!("{}", st.red(&msg));
        return Ok(());
    };
    if json_out {
        return print_json(&object(vec![
            ("job", Some(serde_json::to_value(job)?)),
            ("ciNodes", Some(serde_json::to_value(&found.ci_nodes)?)),
            ("containerLogs", Some(Value::Object(found.container_logs.clone()))),
            ("source", source_json(found.source)),
            ("lastExport", last_export_json(&found.last_export)),
        ]));
    }
    let mut lines = Vec::new();
    if let (Some(JobSource::LastExport), Some(last)) = (found.source, &found.last_export) {
        lines.push(last_export_header(&st, last, job));
        lines.push(String::new());
    }
    let title = job.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(job.id());
    lines.push(st.bold(&format!("Ripple CI Errors — {title}")));
    lines.push(format!("  {} {}", st.cyan("Job ID:"), job.id()));
    lines.push(format!("  {} {}", st.cyan("Status:"), color_phase(&st, job.phase())));
    if let Some(l) = job.lane_id.as_deref().filter(|l| !l.is_empty()) {
        lines.push(format!("  {}   {l}", st.cyan("Lane:")));
    }
    lines.push(format!("  {}    {}", st.cyan("URL:"), found.url.as_deref().unwrap_or_default()));
    lines.push(String::new());
    if report.nodes.is_empty() {
        lines.push(st.yellow("Could not determine which components are in this job."));
        println!("{}", lines.join("\n"));
        return Ok(());
    }
    let failed = report.failed_components();
    if failed.is_empty() {
        if ripple::is_failed_phase(job.phase()) {
            lines.push(st.yellow(&format!("{} component(s) in this job — no individual component failures found.", report.total)));
            lines.push(st.yellow("The failure may be in a pipeline-level step. Check the Ripple CI URL above."));
        } else if !report.blocked.is_empty() {
            lines.push(format!("{} {}", st.yellow("⚠"), st.yellow(&format!("No failures so far. {} of {} component(s) not built yet.", report.blocked.len(), report.total))));
        } else {
            lines.push(st.green(&format!("All {} component(s) built successfully.", report.total)));
        }
        println!("{}", lines.join("\n"));
        return Ok(());
    }
    lines.push(st.paint("1;31", &format!("{} component(s) with build failures:", failed.len())));
    for f in &report.failed {
        lines.push(String::new());
        lines.push(st.bold(&format!("  {}", f.component_ids.join(", "))));
        if f.log.is_none() {
            lines.push(gray(&st, "    Build log not available."));
            continue;
        }
        // no error in the log: say so plainly instead of a log tail that reads like a passing build
        if let (false, Some(u)) = (full_log, f.uncaptured_failure()) {
            lines.push(st.yellow(&format!("    {}", u.reason())));
            if !u.last_step.is_empty() {
                lines.push(gray(&st, &format!("    last logged: {}", u.last_step)));
            }
            lines.push(gray(&st, bit_core::cmds!("    (--full-log for the whole log; re-run with `{BIT} ripple retry` if it was transient)")));
            continue;
        }
        // (legacy's "No error details found" can't happen: a log's error section is never empty)
        lines.extend(f.error_lines(full_log).iter().map(|l| format!("    {l}")));
    }
    if !report.blocked.is_empty() {
        lines.push(String::new());
        lines.push(st.yellow(&format!("{} component(s) not built (blocked by failure):", report.blocked.len())));
        lines.extend(report.blocked.iter().map(|id| format!("  {} {id}", st.yellow("○"))));
    }
    if report.succeeded > 0 {
        lines.push(String::new());
        lines.push(st.green(&format!("{} component(s) built successfully.", report.succeeded)));
    }
    println!("{}", lines.join("\n"));
    Ok(())
}

pub fn retry(job_id: Option<&str>, lane: Option<&str>, json_out: bool) -> Result<()> {
    let input = bitx_capabilities::cloud::JobActionInput { job: job_id.map(String::from), lane: lane.map(String::from) };
    let r = ripple()?.retry(input, &harmony::Progress::silent())?;
    let st = Style::detect();
    let resolved = match (r.job_id, r.error) {
        (Some(id), None) => id,
        (_, e) if json_out => return print_json(&json!({ "error": e.unwrap_or_default() })),
        (_, e) => {
            println!("{}", st.red(&e.unwrap_or_default()));
            return Ok(());
        }
    };
    let result = r.job;
    if json_out {
        return print_json(&json!({ "job": result }));
    }
    let Some(job) = result else {
        println!("{}", st.red(&format!("Failed to retry job \"{resolved}\". Make sure the job exists and has failed.")));
        return Ok(());
    };
    let mut lines = vec![st.green(&format!("Successfully retried job \"{resolved}\"."))];
    if let Some(id) = job.id.as_deref().filter(|i| !i.is_empty()) {
        lines.push(format!("  {} {id}", st.cyan("New Job ID:")));
    }
    if let Some(p) = job.phase().filter(|p| !p.is_empty()) {
        lines.push(format!("  {}     {p}", st.cyan("Status:")));
    }
    lines.push(format!("  {}        {}", st.cyan("URL:"), r.url.unwrap_or_default()));
    println!("{}", lines.join("\n"));
    Ok(())
}

pub fn stop(job_id: Option<&str>, lane: Option<&str>, json_out: bool) -> Result<()> {
    let input = bitx_capabilities::cloud::JobActionInput { job: job_id.map(String::from), lane: lane.map(String::from) };
    let r = ripple()?.stop(input, &harmony::Progress::silent())?;
    let st = Style::detect();
    let resolved = match (r.job_id, r.error) {
        (Some(id), None) => id,
        (_, e) if json_out => return print_json(&json!({ "error": e.unwrap_or_default() })),
        (_, e) => {
            println!("{}", st.red(&e.unwrap_or_default()));
            return Ok(());
        }
    };
    let result = r.job;
    if json_out {
        return print_json(&json!({ "job": result }));
    }
    match result {
        Some(_) => println!("{}", st.green(&format!("Successfully stopped job \"{resolved}\"."))),
        None => println!("{}", st.red(&format!("Failed to stop job \"{resolved}\". Make sure the job exists and is currently running."))),
    }
    Ok(())
}

pub fn simulate(flags: SimulateFlags, json_out: bool) -> Result<()> {
    let SimulateFlags { lane, scopes, owners, exclude_scopes } = flags;
    let input = bitx_capabilities::cloud::SimulateInput { lane, scopes, owners, exclude_scopes, ..Default::default() };
    let plan = ripple()?.simulate(input, &harmony::Progress::silent())?;
    let (job, url) = (&plan.job, &plan.url);
    if json_out {
        return print_json(&json!({ "laneId": plan.lane_id, "job": job, "network": plan.network, "url": url }));
    }
    let st = Style::detect();
    let item = |s: String| format!("   {} {s}", st.dim("›"));
    let note = if plan.defaulted_to_lane_scope { " (default: the lane scope. use --scopes/--owners to widen)" } else { "" };
    let mut lines = vec![format!("{} {}", st.green("✔"), st.green(&format!("started a Ripple CI simulation for lane \"{}\".", plan.lane_id)))];
    lines.push(item(format!("job id:  {}", job.id.as_deref().filter(|i| !i.is_empty()).unwrap_or("(not assigned yet)"))));
    if let Some(p) = job.phase().filter(|p| !p.is_empty()) {
        lines.push(item(format!("status:  {}", color_phase(&st, Some(p)))));
    }
    lines.push(item(format!("network: {}{note}", plan.network.describe())));
    lines.push(item(format!("url:     {url}")));
    let hint = match job.id.as_deref().filter(|i| !i.is_empty()) {
        Some(id) => format!("follow the job with \"{BIT} ripple log {id}\". once it finishes, run \"{BIT} ripple errors {id}\" to see what broke."),
        None => format!("run \"{BIT} ripple list --lane {}\" to get the job id, then \"{BIT} ripple log <job-id>\" to follow it.", plan.lane_id),
    };
    println!("{}\n\n{}", lines.join("\n"), st.dim(&hint));
    Ok(())
}

/// A job's name for `ripple list`'s table: its first line (a commit's subject, not its body - a line break would break
/// the table), else `-`.
fn list_name(name: Option<&str>) -> String {
    name.and_then(|n| n.lines().map(str::trim).find(|l| !l.is_empty())).unwrap_or("-").to_string()
}

#[cfg(test)]
mod list_tests {
    #[test]
    fn a_multi_line_job_name_is_listed_by_its_first_line() {
        assert_eq!(super::list_name(Some("release: salad 0.0.1\n\nMerge pull request #52\nfrom bitx/release")), "release: salad 0.0.1");
        assert_eq!(super::list_name(Some("\n  build x  \n")), "build x");
        assert_eq!(super::list_name(Some("")), "-");
        assert_eq!(super::list_name(None), "-");
    }
}
