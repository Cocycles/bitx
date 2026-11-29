//! Read-only component info commands: `bitx cat` (a component's files and config at a version) and `bitx search`
//! (workspace components matching keywords).

use anyhow::{bail, Result};
use bit_core::workspace::Workspace;
use serde_json::{json, Value};

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// legacy's `bit cat`: the files with `--- <path> ---` headers (one file raw with `--file`), the config
/// (`--config`), or both (`--all`).
pub fn cat(id: &str, file: Option<&str>, config: bool, all: bool, json_out: bool) -> Result<()> {
    if file.is_some() && config && !all {
        bail!("--file cannot be used with --config. use --all to show both files and config");
    }
    let c = bit_core::cat::cat(&workspace()?, id)?;
    let (show_files, show_config) = (!config || all, config || all);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    if json_out {
        let mut out = json!({ "id": c.id.to_string(), "version": c.version });
        if show_files {
            let files: Vec<Value> = match file {
                Some(f) => {
                    let (p, b) = c.file(f)?;
                    vec![json!({ "path": p, "content": text(b) })]
                }
                None => c.files.iter().map(|(p, b)| json!({ "path": p, "content": text(b) })).collect(),
            };
            out["files"] = Value::Array(files);
        }
        if show_config {
            out["config"] = Value::Object(c.config.clone());
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let mut sections: Vec<String> = Vec::new();
    if show_files {
        sections.push(match file {
            Some(f) => text(&c.file(f)?.1),
            None => c.files.iter().map(|(p, b)| format!("--- {p} ---\n{}", text(b))).collect::<Vec<_>>().join("\n\n"),
        });
    }
    if show_config {
        let mut lines: Vec<String> = Vec::new();
        if let Some(env) = c.config.get("env").and_then(Value::as_str) {
            lines.push(format!("env: {env}"));
        }
        for section in ["dependencies", "devDependencies", "peerDependencies"] {
            if let Some(deps) = c.config.get(section).and_then(Value::as_object) {
                lines.push(format!("{section}:"));
                lines.extend(deps.iter().map(|(name, v)| format!("  {name}: {}", v.as_str().unwrap_or_default())));
            }
        }
        sections.push(lines.join("\n"));
    }
    let out = sections.join("\n\n");
    if out.ends_with('\n') {
        print!("{out}");
    } else {
        println!("{out}");
    }
    Ok(())
}

/// legacy's `bit search <query...> --local-only`: the workspace components whose id contains a query
/// (case-insensitive), unioned over the queries. bit.cloud's search isn't in bitx, so the workspace is all it
/// searches - without --local-only it says so instead of reporting an empty remote.
pub fn search(queries: &[String], local_only: bool, remote_only: bool, json_out: bool) -> Result<()> {
    if queries.is_empty() {
        bail!("search requires at least one query");
    }
    if local_only && remote_only {
        bail!("--local-only and --remote-only cannot be used together");
    }
    if !local_only {
        bail!("bitx searches the workspace only (bit.cloud's search isn't in bitx yet): run with --local-only");
    }
    let ws = workspace().map_err(|_| anyhow::anyhow!("--local-only requires a workspace. Run without --local-only to search remote only."))?;
    let ids: Vec<String> = ws.bitmap()?.entries.iter().map(|e| e.id().to_string()).collect();
    let mut unique: Vec<&String> = Vec::new();
    for q in queries {
        if !unique.contains(&q) {
            unique.push(q);
        }
    }
    let mut local: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
    let mut per_query = Vec::new();
    for q in unique {
        let lower = q.to_lowercase();
        let matches: Vec<&String> = ids.iter().filter(|id| id.to_lowercase().contains(&lower)).collect();
        per_query.push(json!({ "query": q, "remoteCount": 0, "localCount": matches.len() }));
        local.extend(matches);
    }
    if json_out {
        let out = json!({ "remote": [], "local": local, "perQuery": per_query, "hasWorkspace": true });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    println!("{}", st.bold(&format!("Local ({})", local.len())));
    if local.is_empty() {
        println!("{}", st.dim("no matches in workspace"));
    }
    for id in local {
        println!("{id}");
    }
    Ok(())
}
