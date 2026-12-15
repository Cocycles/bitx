//! Commands Bit Cloud's workspaces and agents run and parse: `mini-status` (legacy's statusMini), `get-deps` (the
//! cloud workspace image's `teambit.dot-cli/apply` aspect), `log-file` and `insights` (legacy's), and `import
//! --json` - their JSON as the callers read it, field for field.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use bit_core::models::ComponentId;
use bit_core::workspace::Workspace;

use crate::pretty::Style;

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// legacy's JSON output: pretty, as `JSON.stringify(data, null, 2)`.
fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// The workspace components a pattern matches (all of them without one), as legacy's `idsByPattern`.
fn matching(ws: &Workspace, pattern: Option<&str>) -> Result<Vec<ComponentId>> {
    let bitmap = ws.bitmap()?;
    match pattern {
        Some(p) => bit_core::deprecation::matching_any(ws, &bitmap.entries, p),
        None => Ok(bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane())
            .map(|e| e.id())
            .collect()),
    }
}

// ---- mini-status ----

/// legacy MiniStatusCmd.json: `{ modified, newComps, compWithIssues }` - the components whose files changed and
/// the new ones (files alone, as `status --quick`), ids without versions; `compWithIssues` (every matching
/// component with issues, legacy's issues objects) filled only with `show_issues`.
pub fn mini_status_json(ws: &Workspace, pattern: Option<&str>, show_issues: bool) -> Result<Value> {
    let (modified, new) = bit_core::status::quick_status(ws)?;
    let only: Option<BTreeSet<ComponentId>> = pattern
        .map(|p| matching(ws, Some(p)).map(|v| v.into_iter().collect()))
        .transpose()?;
    let keep = |id: &ComponentId| only.as_ref().is_none_or(|o| o.contains(id));
    let ids = |l: &[ComponentId]| {
        l.iter()
            .filter(|i| keep(i))
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
    };
    let (modified, new) = (ids(&modified), ids(&new));
    // legacy: `compWithIssues` is always there, empty without `show_issues`
    let mut out = json!({ "modified": modified, "newComps": new, "compWithIssues": [] });
    if show_issues {
        // (status in a child process: its own output stays off this command's stdout)
        let status = crate::ide::run_json(&["status", "--json"])?;
        let wanted: BTreeSet<&str> = modified
            .iter()
            .chain(new.iter())
            .map(String::as_str)
            .collect();
        let issues: Vec<Value> = status["componentsWithIssues"]
            .as_array()
            .into_iter()
            .flatten()
            // legacy loads every component the pattern matches (all of them without one), not only new/modified
            .filter(|c| {
                c["id"].as_str().is_some_and(|id| {
                    let id = id.split('@').next().unwrap_or(id);
                    only.as_ref().is_none_or(|o| o.iter().any(|i| i.to_string() == id))
                })
            })
            .map(|c| json!({ "id": c["id"].as_str().map(|i| i.split('@').next().unwrap_or(i)), "issues": c["issues"] }))
            .collect();
        out["compWithIssues"] = Value::Array(issues);
        // the modified components' public API changes (status's `modifiedDetails[].api`): the IDE marks breaking ones
        // as they're saved, without a full status
        let api_changes: Vec<Value> = status["modifiedDetails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| {
                d["id"].as_str().is_some_and(|id| wanted.contains(id)) && d.get("api").is_some()
            })
            .map(|d| json!({ "id": d["id"], "api": d["api"] }))
            .collect();
        out["apiChanges"] = Value::Array(api_changes);
    }
    Ok(out)
}

/// `bitx mini-status [pattern]` (legacy's, `ms`): new and modified components from their files only.
pub fn mini_status(pattern: Option<&str>, show_issues: bool, json_out: bool) -> Result<()> {
    let ws = workspace()?;
    let v = mini_status_json(&ws, pattern, show_issues)?;
    if json_out {
        return print_json(&v);
    }
    // legacy's report
    let st = Style::detect();
    let section = |title: &str, key: &str| {
        let ids: Vec<&str> = v[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        format!(
            "{}:\n{}",
            st.bold(title),
            if ids.is_empty() {
                "<none>".to_string()
            } else {
                ids.join("\n")
            }
        )
    };
    let mut out = format!(
        "{}\n\n{}",
        section("modified components (files only)", "modified"),
        section("new components", "newComps")
    );
    if show_issues {
        let with: Vec<&Value> = v["compWithIssues"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        if with.is_empty() {
            out.push_str("<none>");
        } else {
            out.push_str(&format!("\n\n{}\n", st.bold("component with issues")));
            for c in with {
                let issues: Vec<String> = c["issues"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| {
                        format!(
                            "  {}",
                            i["description"]
                                .as_str()
                                .or(i["type"].as_str())
                                .unwrap_or_default()
                        )
                    })
                    .collect();
                out.push_str(&format!(
                    "{}\n{}\n",
                    c["id"].as_str().unwrap_or_default(),
                    issues.join("\n")
                ));
            }
        }
    }
    println!("{out}");
    Ok(())
}

// ---- get-deps ----

/// A dependency as legacy's `dep.id`: a component's id with its version, a package's name.
fn dep_id(d: &Value) -> Option<String> {
    let id = d["id"].as_str().or(d["packageName"].as_str())?;
    if d["__type"] != "component" {
        return Some(id.to_string());
    }
    let version = d["version"]
        .as_str()
        .or(d["componentId"]["version"].as_str())
        .unwrap_or_default();
    // (a scoped id's '@' is its version's: component ids have no leading '@')
    // (a new component has no version: legacy's id is the bare one, not bitx's "latest" placeholder)
    Some(
        if id.contains('@') || version.is_empty() || version == "latest" {
            id.to_string()
        } else {
            format!("{id}@{version}")
        },
    )
}

/// The cloud image's `get-deps <pattern> --json` (GetDepsCmd.json): `{ pattern, dependencies: { "<id@version>":
/// ["<dep id>"] } }` - each matching component's direct dependencies (all lifecycles), components with their version,
/// packages by name; `components_only` drops the packages; `flat`: one deduplicated list.
pub fn get_deps_json(
    ws: &Workspace,
    pattern: &str,
    flat: bool,
    components_only: bool,
) -> Result<Value> {
    let ids: BTreeSet<ComponentId> = matching(ws, Some(pattern))?.into_iter().collect();
    let bitmap = ws.bitmap()?;
    let entries: Vec<&bit_core::workspace::BitMapEntry> = bitmap
        .entries
        .iter()
        .filter(|e| ids.contains(&e.id()))
        .collect();
    let built = crate::ide::built(ws, &bitmap, &entries)?;
    let mut deps = serde_json::Map::new();
    for (e, (_, b)) in entries.iter().zip(built) {
        let list: Vec<Value> = b.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|x| {
                bit_core::models::ext_id(x).as_deref()
                    == Some(bit_core::fs_version::DEP_RESOLVER_ASPECT)
            })
            .and_then(|x| x["data"]["dependencies"].as_array())
            .into_iter()
            .flatten()
            .filter(|d| !components_only || d["__type"] == "component")
            .filter_map(dep_id)
            .map(Value::String)
            .collect();
        deps.insert(e.id_with_version(), Value::Array(list));
    }
    if flat {
        let mut seen = BTreeSet::new();
        let all: Vec<Value> = deps
            .values()
            .flat_map(|v| v.as_array().cloned().unwrap_or_default())
            .filter(|d| seen.insert(d.to_string()))
            .collect();
        return Ok(Value::Array(all));
    }
    Ok(json!({ "pattern": pattern, "dependencies": deps }))
}

pub fn get_deps(pattern: &str, json_out: bool, flat: bool, components_only: bool) -> Result<()> {
    let ws = workspace()?;
    let v = get_deps_json(&ws, pattern, flat, components_only)?;
    if json_out {
        return print_json(&v);
    }
    // (the aspect's own report is "not implemented. please use --json"; this lists them)
    if let Some(all) = v.as_array() {
        for d in all {
            println!("{}", d.as_str().unwrap_or_default());
        }
        return Ok(());
    }
    let st = Style::detect();
    for (id, list) in v["dependencies"].as_object().into_iter().flatten() {
        println!("{}", st.bold(id));
        for d in list.as_array().into_iter().flatten() {
            println!("  {}", d.as_str().unwrap_or_default());
        }
    }
    Ok(())
}

// ---- log-file ----

/// legacy getFileLog: the versions of the file's component that changed it, oldest first - hash, tag, username,
/// email, date, message, the file's hash and its diff from the previous entry (`fileDiff`; none for the first).
pub fn log_file_json(file: &str) -> Result<Value> {
    let ws = workspace()?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let logs = crate::ide::file_history(file)?;
    let mut out = Vec::new();
    let mut previous: Option<(String, String)> = None;
    for l in logs {
        let mut v = json!({
            "hash": l.json["hash"],
            "username": l.json["username"],
            "email": l.json["email"],
            "date": l.json["date"],
            "message": l.json["message"],
            "fileHash": l.file_hash,
        });
        if let Some(t) = l.json.get("tag") {
            v["tag"] = t.clone();
        }
        if let Some((prev_hash, prev_file)) = &previous {
            let (old, new) = (
                crate::ide::source(&repo, prev_file),
                crate::ide::source(&repo, &l.file_hash),
            );
            let d = bit_core::diff::file_diff(
                file,
                bit_core::diff::FileStatus::Modified,
                old.as_bytes(),
                new.as_bytes(),
            );
            v["fileDiff"] =
                json!(d.unified(prev_hash, l.json["hash"].as_str().unwrap_or_default()));
        }
        previous = Some((
            l.json["hash"].as_str().unwrap_or_default().to_string(),
            l.file_hash.clone(),
        ));
        out.push(v);
    }
    Ok(Value::Array(out))
}

/// `bitx log-file <filepath>` (legacy LogFileCmd): each version that changed the file - legacy's blocks, or its
/// one-line table (`--one-line`); `--json` gives the entries.
pub fn log_file(file: &str, one_line: bool, json_out: bool) -> Result<()> {
    let v = log_file_json(file)?;
    if json_out {
        return print_json(&v);
    }
    let entries: Vec<&Value> = v.as_array().into_iter().flatten().collect();
    let text = |e: &Value, k: &str| e[k].as_str().unwrap_or_default().to_string();
    if one_line {
        let rows: Vec<Vec<String>> = entries
            .iter()
            .map(|e| {
                vec![
                    text(e, "hash"),
                    text(e, "tag"),
                    text(e, "username"),
                    text(e, "date"),
                    text(e, "message")
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    text(e, "fileHash"),
                ]
            })
            .collect();
        let widths: Vec<usize> = (0..6)
            .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
            .collect();
        for r in rows {
            let cells: Vec<String> = r
                .iter()
                .zip(&widths)
                .map(|(c, w)| format!("{c:<w$}"))
                .collect();
            println!("{}", cells.join(" ").trim_end());
        }
        return Ok(());
    }
    let st = Style::detect();
    let blocks: Vec<String> = entries
        .iter()
        .map(|e| {
            let title = match e.get("tag").and_then(Value::as_str) {
                Some(t) => format!("tag {t} ({})\n", text(e, "hash")),
                None => format!("snap {}\n", text(e, "hash")),
            };
            let author = match (text(e, "username"), text(e, "email")) {
                (u, m) if !u.is_empty() && !m.is_empty() => format!("author: {u} <{m}>\n"),
                (u, _) if !u.is_empty() => format!("author: {u}\n"),
                _ => String::new(),
            };
            let date = if text(e, "date").is_empty() {
                String::new()
            } else {
                format!("date: {}\n", text(e, "date"))
            };
            let message = if text(e, "message").is_empty() {
                "\n".to_string()
            } else {
                format!("message: {}\n\n", text(e, "message"))
            };
            let diff = e["fileDiff"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| st.green("<FILE-ADDED>"));
            let body: Vec<String> = diff
                .trim_end()
                .split('\n')
                .map(|l| format!("      {l}"))
                .collect();
            format!(
                "{}{author}{date}{message}{}",
                st.yellow(&title),
                body.join("\n")
            )
        })
        .collect();
    if blocks.is_empty() {
        println!(
            "{}",
            st.yellow("no versions changed this file (a new component has no history)")
        );
        return Ok(());
    }
    println!("{}", blocks.join("\n"));
    Ok(())
}

// ---- insights ----

const CIRCULAR: &str = "circular";
const DUPLICATES: &str = "duplicate dependencies";

/// legacy's insights, in its order
pub const INSIGHTS: [&str; 2] = [CIRCULAR, DUPLICATES];

/// A cycle's members in dependency order (each one depends on the next), the first repeated at the end - how
/// legacy prints a cycle.
fn cycle_path(members: &[String], edges: &BTreeMap<String, Vec<(String, String)>>) -> Vec<String> {
    let set: BTreeSet<&str> = members.iter().map(String::as_str).collect();
    let mut path: Vec<String> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut cur = members.first().map(String::as_str);
    while let Some(c) = cur {
        if !seen.insert(c) {
            break;
        }
        path.push(c.to_string());
        cur = edges
            .get(c)
            .into_iter()
            .flatten()
            .map(|(t, _)| t.as_str())
            .filter(|t| set.contains(t) && !seen.contains(t))
            .min();
    }
    // (an SCC no single walk covers: the rest after it)
    path.extend(
        members
            .iter()
            .filter(|m| !seen.contains(m.as_str()))
            .cloned(),
    );
    if let Some(first) = path.first().cloned() {
        path.push(first);
    }
    path
}

/// legacy InsightsMain.runInsights (`renderData: false`): per insight `{ metaData: { name, description }, data,
/// message }` - `circular`: the cycles of the component graph that have a workspace component (`include_deps`: all);
/// `duplicate dependencies`: workspace components the graph has at more than one version, with what uses the
/// older ones. Unknown names are skipped, as in legacy.
pub fn insights_json(ws: &Workspace, names: &[String], include_deps: bool) -> Result<Vec<Value>> {
    let g = bit_core::comp_graph::DepsGraph::build_workspace(ws, &bit_core::remote::Remote::new())?;
    let bitmap = ws.bitmap()?;
    let local: BTreeSet<String> = bitmap.entries.iter().map(|e| e.id_with_version()).collect();
    let wanted: Vec<&str> = if names.is_empty() {
        INSIGHTS.to_vec()
    } else {
        names
            .iter()
            .map(String::as_str)
            .filter(|n| INSIGHTS.contains(n))
            .collect()
    };
    let mut out = Vec::new();
    for name in wanted {
        let (data, message, description) = if name == CIRCULAR {
            let nodes: Vec<String> = g.nodes.iter().cloned().collect();
            let edges: Vec<(String, String, String)> = g
                .edges
                .iter()
                .flat_map(|(s, ts)| {
                    ts.iter()
                        .map(move |(t, k)| (s.clone(), t.clone(), k.clone()))
                })
                .collect();
            let cycles: Vec<Vec<String>> = bit_core::graph_image::cycles(&nodes, &edges)
                .into_iter()
                .filter(|c| include_deps || c.iter().any(|n| local.contains(n)))
                .map(|c| cycle_path(&c, &g.edges))
                .collect();
            let message = format!(
                "Found {} {}.",
                cycles.len(),
                if cycles.len() == 1 { "cycle" } else { "cycles" }
            );
            (
                json!(cycles),
                message,
                "Get all circular dependencies in component graph",
            )
        } else {
            // each workspace component's other versions in the graph, and their immediate dependents
            let mut users: HashMap<&str, Vec<&str>> = HashMap::new();
            for (s, ts) in &g.edges {
                for (t, _) in ts {
                    users.entry(t.as_str()).or_default().push(s.as_str());
                }
            }
            let mut found = Vec::new();
            for e in &bitmap.entries {
                let (id, latest) = (e.id().to_string(), e.id_with_version());
                let prior: Vec<&String> = g
                    .nodes
                    .iter()
                    .filter(|n| {
                        *n != &latest && n.split_once('@').map(|(b, _)| b) == Some(id.as_str())
                    })
                    .collect();
                if prior.is_empty() {
                    continue;
                }
                let mut by_version: Vec<Value> = prior
                    .iter()
                    .map(|p| {
                        let mut dependents: Vec<&str> = users.get(p.as_str()).cloned().unwrap_or_default();
                        dependents.sort();
                        dependents.dedup();
                        json!({
                            "compId": p,
                            "version": p.split_once('@').map(|(_, v)| v).unwrap_or_default(),
                            "dependents": dependents.iter().map(|d| json!({ "id": d, "usedVersion": p })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                // newest first (legacy's semver rcompare; snaps keep their order)
                by_version.sort_by(|a, b| {
                    let v = |x: &Value| {
                        bit_core::semver::Semver::parse(x["version"].as_str().unwrap_or_default())
                    };
                    match (v(a), v(b)) {
                        (Some(x), Some(y)) => {
                            y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal)
                        }
                        _ => std::cmp::Ordering::Equal,
                    }
                });
                let total: usize = by_version
                    .iter()
                    .map(|v| v["dependents"].as_array().map_or(0, Vec::len))
                    .sum();
                found.push(json!({ "dependencyId": id, "latestVersion": latest, "totalOutdatedDependents": total.to_string(), "dependentsByVersion": by_version }));
            }
            let message = format!(
                "Found {} {}.",
                found.len(),
                if found.len() == 1 {
                    "duplicate dependency"
                } else {
                    "duplicate dependencies"
                }
            );
            (
                Value::Array(found),
                message,
                "Get all duplicate dependencies in component graph",
            )
        };
        out.push(json!({ "metaData": { "name": name, "description": description }, "data": data, "message": message }));
    }
    Ok(out)
}

/// `bitx deps circular` (legacy DependenciesCircularCmd): the cycles of the component graph, each as the path it
/// runs (the first component repeated at the end); `--json` the cycles as legacy returns them
pub fn deps_circular(json_out: bool, include_deps: bool) -> Result<()> {
    let ws = workspace()?;
    let results = insights_json(&ws, &[CIRCULAR.to_string()], include_deps)?;
    let cycles = results
        .into_iter()
        .next()
        .map(|r| r["data"].clone())
        .unwrap_or_else(|| json!([]));
    if json_out {
        return print_json(&cycles);
    }
    let cycles: Vec<Vec<String>> = cycles
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            c.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .collect();
    println!("{}", render_cycles(&cycles, &Style::detect()));
    Ok(())
}

/// legacy's renderCycles (@teambit/component-issues): each cycle (its first component repeated at the end) under a
/// header, the scope and version they share taken out of the names, drawn as a loop - on one line when it fits in 90
/// columns, else down the page; a component depending on itself as `name  ⟲`.
fn render_cycles(cycles: &[Vec<String>], st: &Style) -> String {
    const MAX_HORIZONTAL_WIDTH: usize = 90;
    const ARROW: &str = "  ───>  ";
    const ARROW_LEN: usize = 8;
    // (a cycle is at least a component and its repeat: anything shorter isn't one)
    let cycles: Vec<&Vec<String>> = cycles.iter().filter(|c| c.len() >= 2).collect();
    if cycles.is_empty() {
        return "No circular dependencies found".into();
    }
    let total = cycles.len();
    let blocks: Vec<String> = cycles
        .into_iter()
        .enumerate()
        .map(|(idx, cycle)| {
            let unique = &cycle[..cycle.len().saturating_sub(1)];
            let count = unique.len();
            // `scope/ns/name@version` → its scope (up to the last '/'), name and version
            let parsed: Vec<(Option<&str>, &str, Option<&str>)> = unique
                .iter()
                .map(|id| {
                    let (rest, version) = match id.rfind('@') {
                        Some(at) if at > 0 => (&id[..at], Some(&id[at + 1..])),
                        _ => (id.as_str(), None),
                    };
                    match rest.rfind('/') {
                        Some(slash) if slash > 0 => {
                            (Some(&rest[..slash]), &rest[slash + 1..], version)
                        }
                        _ => (None, rest, version),
                    }
                })
                .collect();
            let shared = |v: Vec<Option<&str>>| -> Option<String> {
                let first = v.first().copied().flatten();
                v.iter()
                    .all(|x| *x == v[0])
                    .then(|| first.map(String::from))
                    .flatten()
            };
            let scope = shared(parsed.iter().map(|p| p.0).collect());
            let version = shared(parsed.iter().map(|p| p.2).collect());
            let names: Vec<String> = parsed
                .iter()
                .map(|(s, n, v)| {
                    let mut d = match (&scope, s) {
                        (Some(_), _) | (None, None) => n.to_string(),
                        (None, Some(s)) => format!("{s}/{n}"),
                    };
                    if let (None, Some(v)) = (&version, v) {
                        d.push_str(&format!("@{v}"));
                    }
                    d
                })
                .collect();
            let mut header = if total > 1 {
                format!("Cycle {} of {total}", idx + 1)
            } else {
                "Cycle".to_string()
            };
            header.push_str(&if count == 1 {
                " - self-dependency".to_string()
            } else {
                format!(" - {count} components")
            });
            if let Some(s) = &scope {
                header.push_str(&format!("   (scope: {s})"));
            }
            if let Some(v) = &version {
                header.push_str(&format!("  @{v}"));
            }
            let len = |s: &str| s.chars().count();
            let body = if count == 1 {
                format!("  {}  ⟲", st.cyan(&names[0]))
            } else if names.iter().map(|n| len(n)).sum::<usize>()
                + (names.len() - 1) * ARROW_LEN
                + 6
                <= MAX_HORIZONTAL_WIDTH
            {
                let chain: Vec<String> = names.iter().map(|n| st.cyan(n)).collect();
                let plain =
                    names.iter().map(|n| len(n)).sum::<usize>() + (names.len() - 1) * ARROW_LEN;
                let width = plain + 6;
                [
                    st.red(&format!("┌{}┐", "─".repeat(width - 2))),
                    format!("{}{}", " ".repeat(width - 1), st.red("│")),
                    format!("{}{}{}", st.red("▼"), " ".repeat(width - 2), st.red("│")),
                    format!("{}{}", chain.join(&st.dim(ARROW)), st.red("  ───┘")),
                ]
                .join("\n")
            } else {
                let mut lines = Vec::new();
                for (i, n) in names.iter().enumerate() {
                    lines.push(st.cyan(n));
                    if i < names.len() - 1 {
                        lines.push(st.dim("  │"));
                        lines.push(st.dim("  ▼"));
                    }
                }
                lines.push(format!(
                    "{}{}{}",
                    st.red("  ╰───▶ "),
                    st.cyan(&names[0]),
                    st.dim("  (back to start)")
                ));
                lines.join("\n")
            };
            format!("{}\n\n{body}", st.bold(&header))
        })
        .collect();
    format!("\n{}\n", blocks.join("\n\n"))
}

/// `bitx insights [names...]` (legacy InsightsCmd): `--list` the insights' names, else run them (all by default).
pub fn insights(names: &[String], list: bool, json_out: bool, include_deps: bool) -> Result<()> {
    if list {
        // (legacy prints the list as JSON with or without --json)
        return print_json(&json!(INSIGHTS));
    }
    let ws = workspace()?;
    let results = insights_json(&ws, names, include_deps)?;
    if json_out {
        return print_json(&Value::Array(results));
    }
    let st = Style::detect();
    for r in &results {
        println!(
            "\n{}",
            st.cyan(&st.bold(r["message"].as_str().unwrap_or_default()))
        );
        if r["metaData"]["name"] == CIRCULAR {
            let cycles: Vec<&Value> = r["data"].as_array().into_iter().flatten().collect();
            if cycles.is_empty() {
                println!("  No circular dependencies found");
            }
            for c in cycles {
                let ids: Vec<&str> = c
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                println!("  {}", ids.join(" → "));
            }
        } else {
            for d in r["data"].as_array().into_iter().flatten() {
                println!(
                    "\n  Found {} outdated dependents for {}",
                    d["totalOutdatedDependents"].as_str().unwrap_or("0"),
                    d["dependencyId"].as_str().unwrap_or_default()
                );
                println!(
                    "  The latest version is \"{}\"",
                    d["latestVersion"].as_str().unwrap_or_default()
                );
                println!("  Outdated dependents:");
                for v in d["dependentsByVersion"].as_array().into_iter().flatten() {
                    println!(
                        "  - {} has {} dependents",
                        v["compId"].as_str().unwrap_or_default(),
                        v["dependents"].as_array().map_or(0, Vec::len)
                    );
                }
            }
        }
    }
    Ok(())
}

// ---- import --json ----

/// `import --json` (legacy ImportCmd.json): the import runs with its output on stderr, then stdout gets `{
/// importDetails, missingIds }` - per component asked for (or imported along) its id without a version and its status
/// ("added" new to the workspace, "updated" to another version, "up to date"), and the ids asked for the workspace
/// still lacks.
pub fn import_json(ids: &[String], objects: bool, run: impl FnOnce() -> Result<()>) -> Result<()> {
    let ws = workspace()?;
    let versions = |ws: &Workspace| -> Result<BTreeMap<String, String>> {
        Ok(ws
            .bitmap()?
            .entries
            .iter()
            .map(|e| (e.id().to_string(), e.version().to_string()))
            .collect())
    };
    let before = versions(&ws)?;
    {
        let _quiet = crate::ide::StdoutToStderr::start();
        run()?;
    }
    let after = versions(&ws)?;
    let repo =
        bit_core::repo::Repository::open(&ws.scope_path).context("opening the local scope")?;
    let bitmap = ws.bitmap()?;
    let detail = |id: &str, status: &str| json!({ "id": id, "versions": [], "latestVersion": null, "status": status, "filesStatus": null, "missingDeps": [], "deprecated": false, "removed": false });
    let mut details = Vec::new();
    let mut listed = BTreeSet::new();
    let mut missing = Vec::new();
    // what was asked for, in order: found in the workspace (or, with --objects, in the local scope), or missing
    let asked: Vec<&String> = ids
        .iter()
        .filter(|i| !i.contains(['*', '?', '{', ',', '!', '$']))
        .collect();
    for raw in asked {
        let bare = raw.split('@').next().unwrap_or(raw);
        match bit_core::show::find_entry(&ws, &bitmap.entries, bare) {
            Some(e) => {
                let id = e.id().to_string();
                let status = match (before.get(&id), after.get(&id)) {
                    (None, _) => "added",
                    (Some(b), Some(a)) if b != a => "updated",
                    _ => "up to date",
                };
                if listed.insert(id.clone()) {
                    details.push(detail(&id, status));
                }
            }
            None if objects
                && bit_core::models::ModelComponent::load(&repo, &ComponentId::parse(bare).0)
                    .ok()
                    .flatten()
                    .is_some() =>
            {
                if listed.insert(bare.to_string()) {
                    details.push(detail(bare, "up to date"));
                }
            }
            None => missing.push(raw.clone()),
        }
    }
    // patterns, dependencies, dependents: whatever else the import added or moved
    for (id, v) in &after {
        if listed.contains(id) {
            continue;
        }
        match before.get(id) {
            None => details.push(detail(id, "added")),
            Some(b) if b != v => details.push(detail(id, "updated")),
            _ => continue,
        }
        listed.insert(id.clone());
    }
    print_json(&json!({ "importDetails": details, "missingIds": missing }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `deps circular`'s text is legacy renderCycles' (its output for these cycles, chalk aside): a shared scope and
    /// version out of the names, a loop on one line, a self-dependency, a chain too long for one line
    #[test]
    fn cycles_render_as_legacy_renders_them() {
        let plain = Style {
            color: false,
            width: 120,
        };
        assert_eq!(render_cycles(&vec![vec!["my-scope/comp1@0.0.1".to_string(), "my-scope/comp2@0.0.1".to_string(), "my-scope/comp1@0.0.1".to_string()]], &plain), "\nCycle - 2 components   (scope: my-scope)  @0.0.1\n\n┌──────────────────────┐\n                       │\n▼                      │\ncomp1  ───>  comp2  ───┘\n");
        assert_eq!(render_cycles(&vec![vec!["acme.ui/button".to_string(), "acme.ui/button".to_string()], vec!["acme.ui/button@1.0.0".to_string(), "acme.base/card@2.0.0".to_string(), "acme.ui/button@1.0.0".to_string()]], &plain), "\nCycle 1 of 2 - self-dependency   (scope: acme.ui)\n\n  button  ⟲\n\nCycle 2 of 2 - 2 components\n\n┌────────────────────────────────────────────────────┐\n                                                     │\n▼                                                    │\nacme.ui/button@1.0.0  ───>  acme.base/card@2.0.0  ───┘\n");
        assert_eq!(render_cycles(&vec![vec!["org.design/very-long-component-name-number-one".to_string(), "org.design/very-long-component-name-number-two".to_string(), "org.design/very-long-component-name-number-three".to_string(), "org.design/very-long-component-name-number-one".to_string()]], &plain), "\nCycle - 3 components   (scope: org.design)\n\nvery-long-component-name-number-one\n  │\n  ▼\nvery-long-component-name-number-two\n  │\n  ▼\nvery-long-component-name-number-three\n  ╰───▶ very-long-component-name-number-one  (back to start)\n");
        assert_eq!(
            render_cycles(&vec![], &plain),
            "No circular dependencies found"
        );
        // (no cycle in an empty list, nor a one-entry one)
        assert_eq!(
            render_cycles(&vec![vec![], vec!["a/b".to_string()]], &plain),
            "No circular dependencies found"
        );
    }
}
