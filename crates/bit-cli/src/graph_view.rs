//! Dependency-graph commands: `bitx dependents <id>` (legacy dependents-cmd.ts) and `bitx graph [id]` (an image or JSON)
//! (legacy graph-cmd.ts).

use std::collections::HashSet;

use anyhow::{bail, Result};
use bit_core::dependents::DependentInfo;
use bit_core::workspace::Workspace;
use serde_json::{json, Value};

use crate::pretty::Style;

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// `bit dependents <id> [--json]`: the dependents from the workspace's graph and from the scope's.
pub fn dependents(id: &str, json_out: bool) -> Result<()> {
    let r = bit_core::dependents::dependents(&workspace()?, id)?;
    if json_out {
        // legacy's DependenciesInfo: `dependencyType` is only set for runtime and dev edges
        let info = |d: &DependentInfo| {
            let mut o = json!({ "id": d.id, "depth": d.depth, "parent": d.parent });
            if let Some(t) = ui_type(d.kind) {
                o["dependencyType"] = json!(t);
            }
            o
        };
        let out = json!({
            "scopeDependents": r.scope_dependents.iter().map(info).collect::<Vec<_>>(),
            "workspaceDependents": r.workspace_dependents.iter().map(info).collect::<Vec<_>>(),
            "id": r.id,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if r.scope_dependents.is_empty() && r.workspace_dependents.is_empty() {
        let bare = r.id.split('@').next().unwrap_or(&r.id);
        println!("no dependents found for {}.\ntry running \"bit cat-component {bare}\" to see whether the component/version exists locally", r.id);
        return Ok(());
    }
    let st = Style::detect();
    let section = |rows: &[DependentInfo]| {
        if rows.is_empty() {
            return "<none>".to_string();
        }
        let head = ["Dependent ID", "Depth", "Immediate Dependency", "Dependent type"].map(|h| st.cyan(h)).to_vec();
        let body: Vec<Vec<String>> = rows
            .iter()
            .map(|d| vec![d.id.clone(), d.depth.to_string(), if d.parent == r.id { "<self>".into() } else { d.parent.clone() }, ui_type(d.kind).unwrap_or_default().to_string()])
            .collect();
        format!("\n{}\n{}", st.bold("Dependents Details"), boxed_table(&head, &body))
    };
    println!("{}\n{}\n\n{}\n{}", st.bold("Dependents originated from workspace"), section(&r.workspace_dependents), st.bold("Dependents originated from scope"), section(&r.scope_dependents));
    Ok(())
}

/// legacy DEPENDENCIES_TYPES_UI_MAP: only runtime and dev dependencies have a display type
fn ui_type(kind: &str) -> Option<&'static str> {
    match kind {
        "prod" => Some("prod"),
        "dev" => Some("dev"),
        _ => None,
    }
}

/// The `table` npm package's default look (legacy's dependents tables): double outer border, a line between rows,
/// cells padded by one space.
pub(crate) fn boxed_table(head: &[String], rows: &[Vec<String>]) -> String {
    let width = |s: &str| bit_core::ripple::strip_ansi(s).chars().count();
    let mut widths: Vec<usize> = head.iter().map(|h| width(h)).collect();
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            widths[i] = widths[i].max(width(c));
        }
    }
    let rule = |l: &str, fill: &str, m: &str, r: &str| format!("{l}{}{r}", widths.iter().map(|w| fill.repeat(w + 2)).collect::<Vec<_>>().join(m));
    let line = |cells: &[String]| format!("║{}║", cells.iter().enumerate().map(|(i, c)| format!(" {c}{} ", " ".repeat(widths[i] - width(c)))).collect::<Vec<_>>().join("│"));
    let mut out = vec![rule("╔", "═", "╤", "╗"), line(head)];
    for row in rows {
        out.push(rule("╟", "─", "┼", "╢"));
        out.push(line(row));
    }
    out.push(rule("╚", "═", "╧", "╝"));
    out.join("\n") + "\n"
}

/// `bit graph` options
pub struct GraphOpts {
    pub layout: Option<String>,
    pub png: bool,
    pub cycles: bool,
    pub include_dependencies: bool,
    pub json: bool,
}

/// `bit graph [id]`: the component graph (every workspace component's, or `id`'s), only the workspace's components
/// unless `--include-dependencies`. As JSON: nodes sorted, edges sorted by id (`source->target`). Else an SVG (or
/// PNG) image in the temp dir, `id` filled red; `--cycles` draws only the cycles, one cluster each.
pub fn graph(id: Option<&str>, remote: Option<&str>, opts: &GraphOpts) -> Result<()> {
    if remote.is_some() {
        bail!("bitx graph doesn't read a remote scope's graph yet (drop --remote to see the workspace's)");
    }
    if let Some(layout) = opts.layout.as_deref().filter(|l| *l != "dot") {
        bail!("bitx graph lays graphs out as \"dot\" only, not \"{layout}\" (drop --layout)");
    }
    let ws = workspace()?;
    if opts.json {
        let (_, nodes, edges) = nodes_and_edges(&ws, id, opts.include_dependencies)?;
        let edges: Vec<Value> = edges.iter().map(|(s, t, k)| json!({ "id": format!("{s}->{t}"), "sourceId": s, "targetId": t, "attr": k, "bidirectional": false })).collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "nodes": nodes, "edges": edges }))?);
        return Ok(());
    }
    use bit_core::graph_image;
    let svg = svg(&ws, id, opts.include_dependencies, opts.cycles)?;
    let path = if opts.png { graph_image::write_temp(&graph_image::render_png(&svg)?, "png")? } else { graph_image::write_temp(svg.as_bytes(), "svg")? };
    let st = Style::detect();
    println!("{} {}", st.green("✔"), st.green(&format!("image created at {}", path.display())));
    Ok(())
}

/// The graph's root, its nodes and its edges sorted by id (`source->target`), only the workspace's components
/// unless `include_dependencies`.
fn nodes_and_edges(ws: &Workspace, id: Option<&str>, include_dependencies: bool) -> Result<(String, Vec<String>, Vec<(String, String, String)>)> {
    let remote = bit_core::remote::Remote::new();
    let g = match id {
        Some(id) => bit_core::comp_graph::DepsGraph::build(ws, &remote, id, false)?,
        None => bit_core::comp_graph::DepsGraph::build_workspace(ws, &remote)?,
    };
    let local: Option<HashSet<String>> = (!include_dependencies).then(|| ws.bitmap().map(|b| b.entries.iter().map(|e| e.id_with_version()).collect())).transpose()?;
    let keep = |n: &str| local.as_ref().is_none_or(|l| l.contains(n));
    let nodes: Vec<String> = g.nodes.iter().filter(|n| keep(n)).cloned().collect();
    let mut edges: Vec<(String, String, String)> =
        g.edges.iter().flat_map(|(s, ts)| ts.iter().map(move |(t, k)| (s.clone(), t.clone(), k.clone()))).filter(|(s, t, _)| keep(s) && keep(t)).collect();
    edges.sort_by(|a, b| format!("{}->{}", a.0, a.1).cmp(&format!("{}->{}", b.0, b.1)));
    Ok((g.root.clone(), nodes, edges))
}

/// The graph as an SVG image (`id` filled red); `cycles`: only the cycles, one cluster each.
pub(crate) fn svg(ws: &Workspace, id: Option<&str>, include_dependencies: bool, cycles: bool) -> Result<String> {
    use bit_core::graph_image::{self, Subgraph};
    let (root, nodes, edges) = nodes_and_edges(ws, id, include_dependencies)?;
    // legacy's markIds: the component asked about
    let marked: HashSet<String> = id.map(|_| root).into_iter().collect();
    let graphs = if cycles {
        // getVisualCyclesFromGraph: each cycle (with the asked component, when there is one), its edges inside it
        graph_image::cycles(&nodes, &edges)
            .into_iter()
            .filter(|c| marked.is_empty() || c.iter().any(|n| marked.contains(n)))
            .enumerate()
            .map(|(i, c)| {
                let edges = edges.iter().filter(|(s, t, _)| c.contains(s) && c.contains(t)).cloned().collect();
                Subgraph { label: Some(format!("Cycle #{}", i + 1)), nodes: c, edges }
            })
            .collect()
    } else {
        vec![Subgraph { label: None, nodes, edges }]
    };
    Ok(graph_image::render_svg(&graphs, &marked))
}
