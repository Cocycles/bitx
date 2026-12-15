//! `bitx sign`'s output: the next-gen view (default) - the steps before the build, then each env's components and
//! their tasks, one line each, errors where they happened, one verdict - or legacy's lines (`--legacy-output`: the
//! task progress, error block and TypeScript errors Ripple's build summary parses), and the JSON report
//! (`--save-report-file`).

use std::collections::BTreeMap;

use bit_core::local_build::TaskRun;
use bit_core::models::ComponentId;
use bit_core::sign::SignReport;
use serde_json::{json, Value};

use crate::pretty::Style;

/// legacy's duration (prettyTime): μs under a millisecond, ms under a second, else whole seconds
fn legacy_duration(ms: u64) -> String {
    if ms == 0 {
        "100μs".to_string()
    } else if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{}s", (ms + 500) / 1000)
    }
}

fn duration(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

/// legacy's task label: the aspect's last segment, capitalized (`teambit.compilation/compiler` → `Compiler`)
fn aspect_label(aspect: &str) -> String {
    let last = aspect.rsplit('/').next().unwrap_or(aspect);
    let mut c = last.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// the next-gen view's step name for a task
fn step_name(t: &TaskRun) -> String {
    match (t.aspect.as_str(), t.name.as_str()) {
        ("teambit.compilation/compiler", _) => "compile".into(),
        ("teambit.semantics/schema", _) => "schema".into(),
        ("teambit.pkg/pkg", _) => "pack".into(),
        ("teambit.defender/tester", _) => "test".into(),
        ("teambit.defender/linter", _) => "lint".into(),
        ("teambit.preview/preview", _) => "preview".into(),
        (_, name) => name.to_string(),
    }
}

/// a skipped task (`aspect:name …`) as the view names it
fn skipped_step(task: &str) -> String {
    // not a task (`aspect:Name`) but the env's whole pipeline: "the env's build pipeline (a core env: ...)"
    if task.split(" (").next().unwrap_or(task).contains(' ') {
        return "pipeline".into();
    }
    let (aspect, rest) = task.split_once(':').unwrap_or((task, ""));
    let name = rest.split_whitespace().next().unwrap_or(rest);
    let t = TaskRun {
        aspect: aspect.into(),
        name: name.into(),
        description: String::new(),
        env: None,
        start: 0,
        end: 0,
        components: Vec::new(),
        skipped: None,
        native: true,
    };
    step_name(&t)
}

/// legacy's TypeScript error line (tsc's `file(line,col): error TSn: message`) for bitx's `file:line:col TSn: message`
fn tsc_line(line: &str) -> String {
    let parsed = (|| {
        let (loc, rest) = line.trim().split_once(' ')?;
        let (code, msg) = rest.split_once(": ")?;
        if !code.starts_with("TS") || !code[2..].chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let mut parts = loc.rsplitn(3, ':');
        let (col, ln, file) = (parts.next()?, parts.next()?, parts.next()?);
        (col.chars().all(|c| c.is_ascii_digit()) && ln.chars().all(|c| c.is_ascii_digit()))
            .then(|| format!("✖ {file}({ln},{col}): error {code}: {msg}"))
    })();
    parsed.unwrap_or_else(|| line.to_string())
}

/// a task's errors as lines (its error text split, the `compile: ` prefix bitx adds dropped)
fn error_lines(errors: &[String]) -> Vec<String> {
    errors
        .iter()
        .flat_map(|e| {
            e.lines()
                .map(|l| l.strip_prefix("compile: ").unwrap_or(l).to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The next-gen view.
pub fn print_nextgen(r: &SignReport, st: &Style, total_ms: u128, pushed: bool) {
    let envs: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        for (_, e) in &r.envs {
            if !v.contains(e) {
                v.push(e.clone());
            }
        }
        v
    };
    println!(
        " {} · {} component{} · {} env{}{}",
        st.bold(bit_core::cmds!("{BIT} sign")),
        r.signed.len(),
        if r.signed.len() == 1 { "" } else { "s" },
        envs.len(),
        if envs.len() == 1 { "" } else { "s" },
        st.dim(&format!("   bitx {}", env!("CARGO_PKG_VERSION")))
    );
    for (name, ms, detail) in &r.phases {
        println!(
            " {} {:<9} {:<58} {}",
            st.dim("◇"),
            name,
            detail,
            st.dim(&duration(*ms))
        );
    }
    for env in &envs {
        let comps: Vec<&ComponentId> = r
            .envs
            .iter()
            .filter(|(_, e)| e == env)
            .map(|(id, _)| id)
            .collect();
        println!();
        println!(
            " {} · {} component{}",
            st.cyan(env),
            comps.len(),
            if comps.len() == 1 { "" } else { "s" }
        );
        // the tasks that ran but aren't legacy's yet (listed as not native), and the ones that didn't run at all
        let mut not_native: Vec<(String, String)> = Vec::new();
        for (id, tasks) in &r.unsupported {
            if comps.contains(&id) {
                for t in tasks {
                    let step = skipped_step(t);
                    let why = t
                        .split_once(" (")
                        .map(|(_, w)| w.trim_end_matches(')').to_string())
                        .unwrap_or_default();
                    if !not_native.iter().any(|(s, _)| *s == step) {
                        not_native.push((step, why));
                    }
                }
            }
        }
        for t in &r.tasks {
            let mine: Vec<&(ComponentId, Vec<String>)> = t
                .components
                .iter()
                .filter(|(id, _)| comps.contains(&id))
                .collect();
            if mine.is_empty() {
                continue;
            }
            let failed: Vec<&&(ComponentId, Vec<String>)> =
                mine.iter().filter(|(_, e)| !e.is_empty()).collect();
            let ms = t.end.saturating_sub(t.start) as u128;
            let step = step_name(t);
            if let Some((_, why)) = not_native.iter().find(|(s, _)| *s == step) {
                // ran, but its output isn't legacy's yet: the build doesn't count it
                let detail = format!(
                    "ran · {}",
                    if why.is_empty() {
                        "not legacy's output yet".to_string()
                    } else {
                        why.clone()
                    }
                );
                println!(
                    "   {} {:<9} {:<56} {}",
                    st.yellow("◐"),
                    step,
                    st.dim(&detail),
                    st.dim(&duration(ms))
                );
            } else if failed.is_empty() {
                let detail = format!(
                    "{} component{}",
                    mine.len(),
                    if mine.len() == 1 { "" } else { "s" }
                );
                println!(
                    "   {} {:<9} {:<56} {}",
                    st.green("✓"),
                    step,
                    detail,
                    st.dim(&duration(ms))
                );
            } else {
                let n: usize = failed.iter().map(|(_, e)| error_lines(e).len()).sum();
                println!(
                    "   {} {:<9} {:<56} {}",
                    st.red("✗"),
                    step_name(t),
                    format!("{n} error{}", if n == 1 { "" } else { "s" }),
                    st.dim(&duration(ms))
                );
                for (id, errors) in failed {
                    if comps.len() > 1 {
                        println!("     {}", st.dim(&id.to_string()));
                    }
                    for line in error_lines(errors).iter().take(8) {
                        println!("     {line}");
                    }
                }
            }
        }
        // the tasks it didn't run at all (`--partial`)
        let ran: Vec<String> = r
            .tasks
            .iter()
            .filter(|t| t.components.iter().any(|(id, _)| comps.contains(&id)))
            .map(step_name)
            .collect();
        for (step, _) in not_native.iter().filter(|(s, _)| !ran.contains(s)) {
            println!(
                "   {} {:<9} {}",
                st.dim("○"),
                step,
                st.dim("skipped · not native yet (--partial)")
            );
        }
    }
    println!();
    let ok = r.build_status == bit_core::sign::SUCCEED;
    let verdict = if ok {
        st.green(&st.bold("✓ succeed"))
    } else {
        st.red(&st.bold("✗ failed"))
    };
    println!(
        " {verdict} · {} signed · {}",
        r.signed.len(),
        duration(total_ms)
    );
    if pushed {
        let mut scopes: Vec<String> = r.signed.iter().map(|(id, _)| id.scope.clone()).collect();
        scopes.sort();
        scopes.dedup();
        println!("   pushed the build data to {}", scopes.join(", "));
    }
    if let Some(ws) = &r.workspace {
        println!("   the build's workspace: {}", ws.display());
    }
}

/// legacy's lines: Ripple's build summary parses them (task progress, the error block, tsc-style errors, the verdict).
pub fn print_legacy(r: &SignReport) {
    print!("{}", legacy_lines(r));
}

/// legacy's lines as one text (printed, and the shared log of `--report-dir`).
pub fn legacy_lines(r: &SignReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    macro_rules! println {
        ($($t:tt)*) => {{ let _ = writeln!(out, $($t)*); }};
    }
    println!("signing using bitx {} version", env!("CARGO_PKG_VERSION"));
    if !r.unsupported.is_empty() {
        println!("--partial: these tasks were skipped (bitx doesn't run them natively yet):");
        for (id, tasks) in &r.unsupported {
            println!("  {id}: {}", tasks.join(", "));
        }
    }
    let mut by_env: BTreeMap<String, Vec<&ComponentId>> = BTreeMap::new();
    for (id, env) in &r.envs {
        by_env.entry(env.clone()).or_default().push(id);
    }
    let total = r.tasks.len();
    for (env, comps) in &by_env {
        println!("  building {} components of env {env}. original seeders of this env: {}, graph of this env: {}, graph total (include other envs): {}", comps.len(), comps.len(), comps.len(), r.envs.len());
    }
    let mut failed_tasks: Vec<&TaskRun> = Vec::new();
    for (i, t) in r.tasks.iter().enumerate() {
        let label = format!(
            "({}/{total}) [{}: {}]",
            i + 1,
            aspect_label(&t.aspect),
            t.name
        );
        println!("- {label} {}", t.description);
        let ms = t.end.saturating_sub(t.start);
        if t.components.iter().all(|(_, e)| e.is_empty()) {
            println!(
                "✔ {label} Completed successfully in {}",
                legacy_duration(ms)
            );
        } else {
            for (_, errors) in &t.components {
                for line in error_lines(errors) {
                    println!("{}", tsc_line(&line));
                }
            }
            println!("✖ {label} Failed in {}", legacy_duration(ms));
            failed_tasks.push(t);
        }
    }
    let envs = by_env.len();
    let secs = legacy_duration(r.build_ms as u64);
    if failed_tasks.is_empty() {
        println!("✔ Running build pipeline using {envs} environment(s), total {total} tasks. Succeeded in {secs}");
    } else {
        println!(
            "✖ Total {total} tasks. {} succeeded. {} failed.",
            total - failed_tasks.len(),
            failed_tasks.len()
        );
        println!("The following errors were found while running the build pipeline");
        let mut count = 0;
        let mut comps_failed: Vec<&ComponentId> = Vec::new();
        for (i, t) in failed_tasks.iter().enumerate() {
            let env = by_env.keys().next().cloned().unwrap_or_default();
            println!("Failed task {}: \"{}\" of env \"{env}\"", i + 1, t.id());
            for (id, errors) in t.components.iter().filter(|(_, e)| !e.is_empty()) {
                println!("component: {id}");
                for line in error_lines(errors) {
                    println!("{}", tsc_line(&line).trim_start_matches("✖ "));
                    count += 1;
                }
                if !comps_failed.contains(&id) {
                    comps_failed.push(id);
                }
            }
        }
        println!("Found {count} errors in {} components", comps_failed.len());
    }
    out
}

/// The JSON report (`--save-report-file`): every step and task, per env and component, with errors and timings.
pub fn report_json(r: &SignReport, total_ms: u128, exit_code: i32) -> Value {
    let task = |t: &TaskRun| {
        json!({
            "id": t.id(),
            "step": step_name(t),
            "description": t.description,
            "startTime": t.start,
            "endTime": t.end,
            "components": t.components.iter().map(|(id, errors)| json!({ "id": id.to_string(), "status": if errors.is_empty() { "succeed" } else { "failed" }, "errors": error_lines(errors) })).collect::<Vec<_>>(),
        })
    };
    json!({
        "buildStatus": r.build_status,
        "exitCode": exit_code,
        "durationMs": total_ms,
        "signed": r.signed.iter().map(|(id, h)| json!({ "id": format!("{id}@{h}"), "env": r.envs.iter().find(|(i, _)| i == id).map(|(_, e)| e.clone()) })).collect::<Vec<_>>(),
        "skipped": r.skipped.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
        "phases": r.phases.iter().map(|(n, ms, d)| json!({ "name": n, "durationMs": ms, "detail": d })).collect::<Vec<_>>(),
        "buildMs": r.build_ms,
        "tasks": r.tasks.iter().map(task).collect::<Vec<_>>(),
        "notNative": r.unsupported.iter().map(|(id, t)| json!({ "id": id.to_string(), "tasks": t })).collect::<Vec<_>>(),
        "error": r.error,
    })
}

/// The format of `--report-dir` (docs/sign-report.md).
pub const REPORT_SCHEMA: &str = "bitx-sign-report/1";

/// A component's report file name: its id with `/` as `__` (`acme.ui/forms/button` → `acme.ui__forms__button`).
pub fn report_file_stem(id: &str) -> String {
    id.split('@').next().unwrap_or(id).replace('/', "__")
}

fn iso_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms % 1000
    )
}

/// The artifacts a signed Version records (its builder data): name, the task that made them, each file's path and
/// object hash.
fn recorded_artifacts(r: &SignReport, id: &ComponentId) -> Value {
    let Some(v) = r
        .objects
        .iter()
        .find(|(i, _)| i == id)
        .and_then(|(_, o)| o.json_value().ok())
    else {
        return json!([]);
    };
    let builder = v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| bit_core::models::ext_id(e).as_deref() == Some("teambit.pipelines/builder"))
        .map(|e| e["data"].clone())
        .unwrap_or(Value::Null);
    Value::Array(
        builder["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                json!({
                    "name": a["name"],
                    "generatedBy": a["generatedBy"],
                    "task": a["task"],
                    "files": a["files"].as_array().into_iter().flatten().map(|f| json!({ "path": f["relativePath"], "hash": f["file"] })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// `--report-dir`: `summary.json` (the run: result, exit code, every component's status and timing), and per
/// component `components/<id>.json` (status, its tasks with their errors, the artifacts its Version records, its log)
/// and `components/<id>.log` (its own build output: each task's result and the lines the pipeline attributes to it).
/// The whole run's output (legacy's lines) is `sign.log`, shared. A component that failed never keeps the others'
/// reports from being written; a run that failed before building writes each asked component as failed with the
/// error.
pub fn write_report_dir(
    dir: &std::path::Path,
    asked: &[String],
    outcome: Result<Option<&SignReport>, String>,
    total_ms: u128,
    exit_code: i32,
    lane: Option<&str>,
) -> anyhow::Result<()> {
    let comps_dir = dir.join("components");
    std::fs::create_dir_all(&comps_dir)?;
    let now = bit_core::lane::now_ms().parse::<u64>().unwrap_or_default();
    let mut summary_comps: Vec<Value> = Vec::new();
    let write_comp = |stem: &str, report: &Value, log: &str| -> anyhow::Result<()> {
        std::fs::write(
            comps_dir.join(format!("{stem}.json")),
            serde_json::to_string_pretty(report)? + "\n",
        )?;
        std::fs::write(comps_dir.join(format!("{stem}.log")), log)?;
        Ok(())
    };
    let (result, build_status, error, build_ms, phases) = match &outcome {
        Err(e) => {
            for id in asked {
                let stem = report_file_stem(id);
                let (cid, ver) = ComponentId::parse(id);
                let report = json!({
                    "schema": REPORT_SCHEMA, "id": cid.to_string(), "version": ver, "status": "failed", "buildStatus": null,
                    "durationMs": 0, "tasks": [], "artifacts": [], "error": e,
                    "log": { "path": format!("components/{stem}.log"), "attribution": "per-component" },
                });
                write_comp(
                    &stem,
                    &report,
                    &format!("{id}: the sign failed before the build\n{e}\n"),
                )?;
                summary_comps.push(json!({ "id": cid.to_string(), "version": ver, "status": "failed", "durationMs": 0, "report": format!("components/{stem}.json") }));
            }
            ("error", Value::Null, Some(e.clone()), 0u128, Vec::new())
        }
        Ok(None) => ("nothing-to-sign", Value::Null, None, 0, Vec::new()),
        Ok(Some(r)) => {
            for id in &r.skipped {
                let stem = report_file_stem(&id.to_string());
                let report = json!({
                    "schema": REPORT_SCHEMA, "id": id.to_string(), "version": null, "status": "skipped", "buildStatus": null,
                    "reason": "already signed successfully or marked as skipped", "durationMs": 0, "tasks": [], "artifacts": [],
                    "log": { "path": format!("components/{stem}.log"), "attribution": "per-component" },
                });
                write_comp(
                    &stem,
                    &report,
                    &format!("{id}: skipped (already signed successfully or marked as skipped)\n"),
                )?;
                summary_comps.push(json!({ "id": id.to_string(), "version": null, "status": "skipped", "durationMs": 0, "report": format!("components/{stem}.json") }));
            }
            for (id, hash) in &r.signed {
                let stem = report_file_stem(&id.to_string());
                let env = r.envs.iter().find(|(i, _)| i == id).map(|(_, e)| e.clone());
                let not_native: Vec<String> = r
                    .unsupported
                    .iter()
                    .filter(|(i, _)| i == id)
                    .flat_map(|(_, t)| t.clone())
                    .collect();
                let mut log = format!(
                    "{id}@{hash}{}\n",
                    env.as_ref()
                        .map(|e| format!(" (env {e})"))
                        .unwrap_or_default()
                );
                let mut tasks: Vec<Value> = Vec::new();
                let mut own_failed = false;
                let mut duration: u64 = 0;
                for t in r.tasks.iter() {
                    let Some((_, errors)) = t.components.iter().find(|(i, _)| i == id) else {
                        continue;
                    };
                    let lines = error_lines(errors);
                    let status = if t.skipped.is_some() {
                        "skipped"
                    } else if lines.is_empty() {
                        "succeeded"
                    } else {
                        own_failed = true;
                        "failed"
                    };
                    duration += t.ms();
                    let shared = t.components.len() > 1;
                    let _ = std::fmt::Write::write_fmt(
                        &mut log,
                        format_args!(
                            "{} {} {status} in {}{}\n",
                            t.label(),
                            t.description,
                            legacy_duration(t.ms()),
                            t.skipped
                                .as_ref()
                                .map(|w| format!(" ({w})"))
                                .unwrap_or_default()
                        ),
                    );
                    for l in &lines {
                        log.push_str("  ");
                        log.push_str(&tsc_line(l));
                        log.push('\n');
                    }
                    tasks.push(json!({
                        "id": t.id(), "name": t.name, "aspect": t.aspect, "status": status,
                        "startTime": t.start, "endTime": t.end, "durationMs": t.ms(),
                        "errors": lines, "warnings": [],
                        // a task that ran for several components in one process: the lines here are the ones the
                        // pipeline attributes to this component; its whole output is the run's shared log
                        "sharedRun": shared,
                        "skippedReason": t.skipped,
                    }));
                }
                for t in &not_native {
                    log.push_str(&format!("not run natively (--partial): {t}\n"));
                }
                let status = if own_failed || !not_native.is_empty() {
                    "failed"
                } else {
                    "succeeded"
                };
                log.push_str(&format!(
                    "{status} (the run's build status: {})\n",
                    r.build_status
                ));
                let report = json!({
                    "schema": REPORT_SCHEMA, "id": id.to_string(), "version": hash, "env": env, "status": status,
                    // what the Version records: legacy decides it for the whole run (one failure fails every Version)
                    "buildStatus": r.build_status,
                    "durationMs": duration, "tasks": tasks, "notNative": not_native,
                    "artifacts": recorded_artifacts(r, id),
                    "log": { "path": format!("components/{stem}.log"), "attribution": "per-component", "shared": "sign.log" },
                });
                write_comp(&stem, &report, &log)?;
                summary_comps.push(json!({ "id": id.to_string(), "version": hash, "env": env, "status": status, "durationMs": duration, "report": format!("components/{stem}.json") }));
            }
            std::fs::write(dir.join("sign.log"), legacy_lines(r))?;
            let result = if r.signed.is_empty() {
                "nothing-to-sign"
            } else if r.build_status == bit_core::sign::SUCCEED {
                "succeeded"
            } else {
                "failed"
            };
            (
                result,
                json!(r.build_status),
                r.error.clone(),
                r.build_ms,
                r.phases
                    .iter()
                    .map(|(n, ms, d)| json!({ "name": n, "durationMs": ms, "detail": d }))
                    .collect(),
            )
        }
    };
    let summary = json!({
        "schema": REPORT_SCHEMA,
        "bitxVersion": env!("CARGO_PKG_VERSION"),
        "result": result,
        "buildStatus": build_status,
        "exitCode": exit_code,
        "startedAt": iso_ms(now.saturating_sub(total_ms as u64)),
        "finishedAt": iso_ms(now),
        "durationMs": total_ms,
        "buildMs": build_ms,
        "lane": lane,
        "phases": phases,
        "components": summary_comps,
        "error": error,
        "sharedLog": if matches!(outcome, Ok(Some(_))) { json!("sign.log") } else { Value::Null },
    });
    std::fs::write(
        dir.join("summary.json"),
        serde_json::to_string_pretty(&summary)? + "\n",
    )?;
    Ok(())
}
