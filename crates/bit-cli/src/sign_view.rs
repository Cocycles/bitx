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
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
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
    let t = TaskRun { aspect: aspect.into(), name: name.into(), description: String::new(), env: None, start: 0, end: 0, components: Vec::new(), skipped: None, native: true };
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
        (col.chars().all(|c| c.is_ascii_digit()) && ln.chars().all(|c| c.is_ascii_digit())).then(|| format!("✖ {file}({ln},{col}): error {code}: {msg}"))
    })();
    parsed.unwrap_or_else(|| line.to_string())
}

/// a task's errors as lines (its error text split, the `compile: ` prefix bitx adds dropped)
fn error_lines(errors: &[String]) -> Vec<String> {
    errors.iter().flat_map(|e| e.lines().map(|l| l.strip_prefix("compile: ").unwrap_or(l).to_string()).collect::<Vec<_>>()).collect()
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
        println!(" {} {:<9} {:<58} {}", st.dim("◇"), name, detail, st.dim(&duration(*ms)));
    }
    for env in &envs {
        let comps: Vec<&ComponentId> = r.envs.iter().filter(|(_, e)| e == env).map(|(id, _)| id).collect();
        println!();
        println!(" {} · {} component{}", st.cyan(env), comps.len(), if comps.len() == 1 { "" } else { "s" });
        // the tasks that ran but aren't legacy's yet (listed as not native), and the ones that didn't run at all
        let mut not_native: Vec<(String, String)> = Vec::new();
        for (id, tasks) in &r.unsupported {
            if comps.contains(&id) {
                for t in tasks {
                    let step = skipped_step(t);
                    let why = t.split_once(" (").map(|(_, w)| w.trim_end_matches(')').to_string()).unwrap_or_default();
                    if !not_native.iter().any(|(s, _)| *s == step) {
                        not_native.push((step, why));
                    }
                }
            }
        }
        for t in &r.tasks {
            let mine: Vec<&(ComponentId, Vec<String>)> = t.components.iter().filter(|(id, _)| comps.contains(&id)).collect();
            if mine.is_empty() {
                continue;
            }
            let failed: Vec<&&(ComponentId, Vec<String>)> = mine.iter().filter(|(_, e)| !e.is_empty()).collect();
            let ms = t.end.saturating_sub(t.start) as u128;
            let step = step_name(t);
            if let Some((_, why)) = not_native.iter().find(|(s, _)| *s == step) {
                // ran, but its output isn't legacy's yet: the build doesn't count it
                let detail = format!("ran · {}", if why.is_empty() { "not legacy's output yet".to_string() } else { why.clone() });
                println!("   {} {:<9} {:<56} {}", st.yellow("◐"), step, st.dim(&detail), st.dim(&duration(ms)));
            } else if failed.is_empty() {
                let detail = format!("{} component{}", mine.len(), if mine.len() == 1 { "" } else { "s" });
                println!("   {} {:<9} {:<56} {}", st.green("✓"), step, detail, st.dim(&duration(ms)));
            } else {
                let n: usize = failed.iter().map(|(_, e)| error_lines(e).len()).sum();
                println!("   {} {:<9} {:<56} {}", st.red("✗"), step_name(t), format!("{n} error{}", if n == 1 { "" } else { "s" }), st.dim(&duration(ms)));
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
        let ran: Vec<String> = r.tasks.iter().filter(|t| t.components.iter().any(|(id, _)| comps.contains(&id))).map(step_name).collect();
        for (step, _) in not_native.iter().filter(|(s, _)| !ran.contains(s)) {
            println!("   {} {:<9} {}", st.dim("○"), step, st.dim("skipped · not native yet (--partial)"));
        }
    }
    println!();
    let ok = r.build_status == bit_core::sign::SUCCEED;
    let verdict = if ok { st.green(&st.bold("✓ succeed")) } else { st.red(&st.bold("✗ failed")) };
    println!(" {verdict} · {} signed · {}", r.signed.len(), duration(total_ms));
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
        let label = format!("({}/{total}) [{}: {}]", i + 1, aspect_label(&t.aspect), t.name);
        println!("- {label} {}", t.description);
        let ms = t.end.saturating_sub(t.start);
        if t.components.iter().all(|(_, e)| e.is_empty()) {
            println!("✔ {label} Completed successfully in {}", legacy_duration(ms));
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
        println!("✖ Total {total} tasks. {} succeeded. {} failed.", total - failed_tasks.len(), failed_tasks.len());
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
