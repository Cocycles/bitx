//! `bitx debug-load <id> [--json]` (legacy debug-load.cmd.ts): the four sections - load stages, extension sources,
//! environment, load issues - or the same data as JSON.

use anyhow::Result;
use bit_core::workspace::Workspace;
use serde_json::{json, Value};

use crate::pretty::Style;

pub fn debug_load(id: &str, json_out: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let d = bit_core::debug_load::debug_load(&ws, id)?;
    let issues: Vec<Value> = d.issues.iter().map(|(t, data)| json!({ "type": t, "description": crate::workspace_cmds::issue_text(t).0, "data": data })).collect();
    if json_out {
        let mut out = json!({
            "id": d.id,
            "trace": d.trace,
            "extensionSources": d.extension_sources.iter().map(|s| json!({ "extensionId": s.extension_id, "winner": s.winner, "alsoIn": s.also_in })).collect::<Vec<_>>(),
            "issues": issues,
        });
        if let Some(e) = &d.env_id {
            out["envId"] = json!(e);
        }
        if let Some(o) = d.env_origin {
            out["envOrigin"] = json!(o);
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = Style::detect();
    let item = |s: &str| format!("   {} {s}", st.dim("›"));
    let title = |s: &str| st.bold(s);
    let mut sections: Vec<String> = Vec::new();

    let mut stages = vec![title("load stages (timings and cache hits)")];
    fn walk(st: &Style, span: &Value, depth: usize, out: &mut Vec<String>) {
        let duration = span["durationMs"]
            .as_f64()
            .map(|ms| st.cyan(&format!("{ms}ms")))
            .unwrap_or_else(|| st.dim("n/a"));
        let attrs = span
            .get("attributes")
            .filter(|a| a.as_object().is_some_and(|o| !o.is_empty()))
            .map(|a| st.dim(&format!(" {a}")))
            .unwrap_or_default();
        out.push(format!(
            "   {}{} {duration}{attrs}",
            "  ".repeat(depth),
            span["name"].as_str().unwrap_or_default()
        ));
        for c in span["children"].as_array().into_iter().flatten() {
            walk(st, c, depth + 1, out);
        }
    }
    walk(&st, &d.trace, 0, &mut stages);
    sections.push(stages.join("\n"));

    if !d.extension_sources.is_empty() {
        let mut lines = vec![title(&format!(
            "extension sources ({})",
            d.extension_sources.len()
        ))];
        for s in &d.extension_sources {
            let also = if s.also_in.is_empty() {
                String::new()
            } else {
                st.dim(&format!(" (also in: {})", s.also_in.join(", ")))
            };
            lines.push(item(&format!(
                "{} {} {}{also}",
                s.extension_id,
                st.dim("from"),
                st.green(s.winner.unwrap_or("undefined"))
            )));
        }
        sections.push(lines.join("\n"));
    }

    let env_line = match &d.env_id {
        Some(e) => item(&format!(
            "{} {} {}",
            st.cyan(e),
            st.dim("determined by"),
            st.green(
                d.env_origin
                    .unwrap_or("computed during load (not set in config)")
            )
        )),
        None => item(&st.dim("no env configured")),
    };
    sections.push(format!("{}\n{env_line}", title("environment")));

    if issues.is_empty() {
        sections.push(format!(
            "{}\n{}",
            title("load issues"),
            item(&st.dim("none"))
        ));
    } else {
        let mut lines = vec![title(&format!("load issues ({})", issues.len()))];
        for i in &issues {
            lines.push(item(&format!(
                "{}: {} {}",
                st.yellow(i["type"].as_str().unwrap_or_default()),
                i["description"].as_str().unwrap_or_default(),
                st.dim(&i["data"].to_string())
            )));
        }
        sections.push(lines.join("\n"));
    }
    println!("{}", sections.join("\n\n"));
    Ok(())
}
