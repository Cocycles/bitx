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
                None => c
                    .files
                    .iter()
                    .map(|(p, b)| json!({ "path": p, "content": text(b) }))
                    .collect(),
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
            None => c
                .files
                .iter()
                .map(|(p, b)| format!("--- {p} ---\n{}", text(b)))
                .collect::<Vec<_>>()
                .join("\n\n"),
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
                lines.extend(
                    deps.iter()
                        .map(|(name, v)| format!("  {name}: {}", v.as_str().unwrap_or_default())),
                );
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
pub fn search(
    queries: &[String],
    local_only: bool,
    remote_only: bool,
    owners: Option<&str>,
    skip_auto_owner: bool,
    json_out: bool,
) -> Result<()> {
    if queries.is_empty() {
        bail!("search requires at least one query");
    }
    if local_only && remote_only {
        bail!("--local-only and --remote-only cannot be used together");
    }
    let ws = workspace().ok();
    if local_only && ws.is_none() {
        bail!("--local-only requires a workspace. Run without --local-only to search remote only.");
    }
    let mut unique: Vec<&String> = Vec::new();
    for q in queries {
        if !unique.contains(&q) {
            unique.push(q);
        }
    }
    let owners_used: Option<Vec<String>> = match owners.map(|o| {
        o.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    }) {
        Some(list) if !list.is_empty() => Some(list),
        _ if skip_auto_owner => None,
        _ => ws
            .as_ref()
            .and_then(|w| w.default_scope().ok().flatten())
            .map(|s| vec![bit_core::search::scope_owner(&s)]),
    };
    let ids: Vec<String> = match (&ws, remote_only) {
        (Some(w), false) => w
            .bitmap()?
            .entries
            .iter()
            .map(|e| e.id().to_string())
            .collect(),
        _ => Vec::new(),
    };
    let remote_available = !local_only && bit_core::search::bit_cloud_allowed();
    let owner_list = owners_used.clone().unwrap_or_default();
    // the queries' remote searches at once, as legacy runs them in parallel
    let remote: Vec<Option<Result<Vec<String>>>> = std::thread::scope(|sc| {
        let handles: Vec<_> = unique
            .iter()
            .map(|q| {
                remote_available.then(|| sc.spawn(|| bit_core::search::remote(q, &owner_list)))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("search failed")))
                })
            })
            .collect()
    });
    let mut local: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
    let mut remote_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut per_query = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for (q, r) in unique.iter().zip(remote) {
        let lower = q.to_lowercase();
        let matches: Vec<&String> = ids
            .iter()
            .filter(|id| id.to_lowercase().contains(&lower))
            .collect();
        let mut entry = json!({ "query": q, "remoteCount": 0, "localCount": matches.len() });
        match r {
            Some(Ok(found)) => {
                entry["remoteCount"] = json!(found.len());
                remote_ids.extend(found);
            }
            Some(Err(e)) => {
                let msg = format!("{e:#}");
                entry["error"] = json!(msg);
                failed.push((q.to_string(), msg));
            }
            None => {}
        }
        per_query.push(entry);
        local.extend(matches);
    }
    if json_out {
        let mut out = json!({ "remote": remote_ids, "local": local, "perQuery": per_query, "hasWorkspace": ws.is_some() });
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
        sections.push(st.dim(&format!(
            "remote search filtered by owners: {}",
            o.join(", ")
        )));
    }
    if !remote_only && ws.is_some() {
        let body = if local.is_empty() {
            st.dim("no matches in workspace")
        } else {
            local
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        sections.push(format!(
            "{}\n{body}",
            st.bold(&format!("Local ({})", local.len()))
        ));
    }
    if !local_only {
        if !remote_available {
            sections
                .push(st.dim("remote search unavailable (bit.cloud is off: BITX_BIT_CLOUD=off)"));
        } else {
            let body = if remote_ids.is_empty() {
                st.dim("no matches on bit cloud")
            } else {
                remote_ids.iter().cloned().collect::<Vec<_>>().join("\n")
            };
            sections.push(format!(
                "{}\n{body}",
                st.bold(&format!("Remote ({})", remote_ids.len()))
            ));
        }
    }
    if !failed.is_empty() {
        let items: Vec<String> = failed
            .iter()
            .map(|(q, e)| format!("  - \"{q}\": {e}"))
            .collect();
        sections.push(format!(
            "{}\n{}",
            st.yellow("Failed queries:"),
            items.join("\n")
        ));
    }
    println!("{}", sections.join("\n\n"));
    Ok(())
}
