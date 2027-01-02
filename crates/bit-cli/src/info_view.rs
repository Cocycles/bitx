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

/// legacy's `bit search <query...>`: each query run against the workspace (component ids containing it,
/// case-insensitive) and bit.cloud (its component search, filtered by owners: `--owners`, else the owner of the
/// workspace's defaultScope unless `--skip-auto-owner`), the results unioned and deduplicated.
pub fn search(queries: &[String], local_only: bool, remote_only: bool, owners: Option<&str>, skip_auto_owner: bool, json_out: bool) -> Result<()> {
    // through the remote-scopes capability (docs/harmony-2.md): the same local and bit.cloud searches
    let input = bitx_capabilities::cloud::SearchInput { queries: queries.to_vec(), local_only, remote_only, owners: owners.map(String::from), skip_auto_owner };
    let found = crate::cap_cmd::app()?.get::<bitx_capabilities::cloud::RemoteScopes>()?.search(input, &harmony::Progress::silent())?;
    let (owners_used, remote_available, remote_ids, local) = (found.owners_used, found.remote_available, found.remote, found.local);
    let has_workspace = found.has_workspace;
    let mut per_query = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for q in found.per_query {
        let mut entry = json!({ "query": q.query, "remoteCount": q.remote_count, "localCount": q.local_count });
        if let Some(msg) = q.error {
            entry["error"] = json!(msg);
            failed.push((q.query, msg));
        }
        per_query.push(entry);
    }
    if json_out {
        let mut out = json!({ "remote": remote_ids, "local": local, "perQuery": per_query, "hasWorkspace": has_workspace });
        if let Some(o) = &owners_used {
            out["ownersUsed"] = json!(o);
        }
        if !local_only {
            out["remoteAvailable"] = json!(remote_available);
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    let mut sections: Vec<String> = Vec::new();
    if let (Some(o), false, true) = (&owners_used, local_only, remote_available) {
        sections.push(st.dim(&format!("remote search filtered by owners: {}", o.join(", "))));
    }
    if !remote_only && has_workspace {
        let body = if local.is_empty() { st.dim("no matches in workspace") } else { local.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n") };
        sections.push(format!("{}\n{body}", st.bold(&format!("Local ({})", local.len()))));
    }
    if !local_only {
        if !remote_available {
            sections.push(st.dim("remote search unavailable (bit.cloud is off: BITX_BIT_CLOUD=off)"));
        } else {
            let body = if remote_ids.is_empty() { st.dim("no matches on bit cloud") } else { remote_ids.iter().cloned().collect::<Vec<_>>().join("\n") };
            sections.push(format!("{}\n{body}", st.bold(&format!("Remote ({})", remote_ids.len()))));
        }
    }
    if !failed.is_empty() {
        let items: Vec<String> = failed.iter().map(|(q, e)| format!("  - \"{q}\": {e}")).collect();
        sections.push(format!("{}\n{}", st.yellow("Failed queries:"), items.join("\n")));
    }
    println!("{}", sections.join("\n\n"));
    Ok(())
}
