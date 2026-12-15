//! Dependency-graph commands: `bitx dependents <id>` (legacy dependents-cmd.ts) and `bitx graph [id]` (legacy
//! graph-cmd.ts): the graph in the terminal (graph_render.rs), as Mermaid, DOT or JSON, or legacy's image.

use bit_core::program::BIT;
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{bail, Result};
use bit_core::dependents::DependentInfo;
use bit_core::workspace::Workspace;
use serde_json::{json, Value};

use crate::graph_render::{Direction, Model, Node};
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
        let head = [
            "Dependent ID",
            "Depth",
            "Immediate Dependency",
            "Dependent type",
        ]
        .map(|h| st.cyan(h))
        .to_vec();
        let body: Vec<Vec<String>> = rows
            .iter()
            .map(|d| {
                vec![
                    d.id.clone(),
                    d.depth.to_string(),
                    if d.parent == r.id {
                        "<self>".into()
                    } else {
                        d.parent.clone()
                    },
                    ui_type(d.kind).unwrap_or_default().to_string(),
                ]
            })
            .collect();
        format!(
            "\n{}\n{}",
            st.bold("Dependents Details"),
            boxed_table(&head, &body)
        )
    };
    println!(
        "{}\n{}\n\n{}\n{}",
        st.bold("Dependents originated from workspace"),
        section(&r.workspace_dependents),
        st.bold("Dependents originated from scope"),
        section(&r.scope_dependents)
    );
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
    let rule = |l: &str, fill: &str, m: &str, r: &str| {
        format!(
            "{l}{}{r}",
            widths
                .iter()
                .map(|w| fill.repeat(w + 2))
                .collect::<Vec<_>>()
                .join(m)
        )
    };
    let line = |cells: &[String]| {
        format!(
            "║{}║",
            cells
                .iter()
                .enumerate()
                .map(|(i, c)| format!(" {c}{} ", " ".repeat(widths[i] - width(c))))
                .collect::<Vec<_>>()
                .join("│")
        )
    };
    let mut out = vec![rule("╔", "═", "╤", "╗"), line(head)];
    for row in rows {
        out.push(rule("╟", "─", "┼", "╢"));
        out.push(line(row));
    }
    out.push(rule("╚", "═", "╧", "╝"));
    out.join("\n") + "\n"
}

/// `bit graph` options
#[derive(Default)]
pub struct GraphOpts {
    pub layout: Option<String>,
    pub png: bool,
    pub svg: bool,
    pub mermaid: bool,
    pub dot: bool,
    pub json: bool,
    pub cycles: bool,
    pub include_dependencies: bool,
    pub depth: Option<usize>,
    pub dependents: bool,
    pub dependencies: bool,
    pub changed: bool,
}

impl GraphOpts {
    /// legacy's image: `--svg`, `--png`, or a `--layout` (an image's option) without another format
    fn image(&self) -> bool {
        self.png || self.svg || (self.layout.is_some() && !self.mermaid && !self.dot && !self.json)
    }
    /// the formats drawn by another tool (or by legacy's image): a graph, not a view of one unit
    fn exported(&self) -> bool {
        self.image() || self.mermaid || self.dot || self.json
    }
}

/// `bit graph [id]`: the component graph - every workspace component's, or what `id` (an id, a name or a pattern)
/// reaches - only the workspace's components unless `--include-dependencies`. In the terminal by default: the
/// layered view, or one unit's "uses" and "used by" trees. `--mermaid` / `--dot`: text for other tools. `--json`:
/// legacy's nodes and edges. `--svg` / `--png`: legacy's image, in the temp dir. An `id` naming no workspace
/// component but a remote scope (`org.scope`) or an org draws that instead (`remote_graph`).
pub fn graph(id: Option<&str>, remote: Option<&str>, opts: &GraphOpts) -> Result<()> {
    // a graph only looks: nothing in the workspace or its scope is written (what's fetched goes to a temporary
    // store, removed when the command ends)
    let _read_only = bit_core::read_only::enable();
    if let Some(layout) = opts.layout.as_deref().filter(|l| *l != "dot") {
        bail!("{BIT} graph lays graphs out as \"dot\" only, not \"{layout}\" (drop --layout)");
    }
    if let Some(target) = remote_target(id, remote)? {
        // a name the workspace doesn't have, taken for a scope or an org: say both when neither is there
        let in_workspace = remote.is_none() && workspace().is_ok();
        return remote_graph(&target, opts).map_err(|e| {
            if in_workspace {
                anyhow::anyhow!(
                    "no workspace component matches \"{}\", and reading it as {}: {e:#}",
                    id.unwrap_or_default(),
                    target.what()
                )
            } else {
                e
            }
        });
    }
    let ws = workspace()?;
    let (mut m, seeds) = selected(&ws, id, opts)?;
    if opts.cycles {
        let keep: BTreeSet<String> = m.cycles().into_iter().flatten().collect();
        m.retain(&keep);
    }
    let marked = seeds.clone().unwrap_or_default();
    if opts.json {
        let mut edges = m.edges.clone();
        edges.sort_by(|a, b| format!("{}->{}", a.0, a.1).cmp(&format!("{}->{}", b.0, b.1)));
        let edges: Vec<Value> = edges.iter().map(|(s, t, k)| json!({ "id": format!("{s}->{t}"), "sourceId": s, "targetId": t, "attr": k, "bidirectional": false })).collect();
        let nodes: Vec<&String> = m.nodes.keys().collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "nodes": nodes, "edges": edges }))?
        );
        return Ok(());
    }
    if opts.image() {
        use bit_core::graph_image;
        let svg = svg_of(&m, &marked, opts.cycles);
        let path = if opts.png {
            graph_image::write_temp(&graph_image::render_png(&svg)?, "png")?
        } else {
            graph_image::write_temp(svg.as_bytes(), "svg")?
        };
        let st = Style::detect();
        println!(
            "{} {}",
            st.green("✔"),
            st.green(&format!("image created at {}", path.display()))
        );
        return Ok(());
    }
    // the text views leave out the workspace-root component (legacy `bit add . --root`: the workspace's config)
    let roots: BTreeSet<String> = ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| e.is_workspace_root())
        .map(|e| e.id_with_version())
        .collect();
    if !roots.is_empty() {
        let keep: BTreeSet<String> = m
            .nodes
            .keys()
            .filter(|k| !roots.contains(*k))
            .cloned()
            .collect();
        m.retain(&keep);
    }
    if opts.mermaid {
        print!("{}", crate::graph_render::mermaid(&m, &marked, opts.cycles));
        return Ok(());
    }
    if opts.dot {
        print!("{}", crate::graph_render::dot(&m, &marked, opts.cycles));
        return Ok(());
    }
    let st = Style::detect();
    if opts.cycles {
        print!("{}", crate::graph_render::cycles_view(&m, &marked, &st));
        return Ok(());
    }
    if opts.changed && marked.is_empty() {
        println!(" {} {}", st.green("✔"), "no unit changed on this branch");
        return Ok(());
    }
    // one unit asked about: its trees (the full graph: who uses it, what it uses, at any depth asked)
    if let (Some(_), Some(one), false) = (
        id,
        seeds
            .as_ref()
            .filter(|s| s.len() == 1)
            .and_then(|s| s.first()),
        opts.changed,
    ) {
        if m.nodes.contains_key(one) {
            let full = model(&ws, opts.include_dependencies)?;
            print!(
                "{}",
                crate::graph_render::focus(
                    &full,
                    one,
                    direction(opts).unwrap_or(Direction::Both),
                    opts.depth,
                    &st
                )
            );
            return Ok(());
        }
    }
    print!("{}", crate::graph_render::layered(&m, &marked, &st));
    Ok(())
}

/// The direction asked for: `--dependents` or `--dependencies` (both: either way).
fn direction(opts: &GraphOpts) -> Option<Direction> {
    match (opts.dependents, opts.dependencies) {
        (true, false) => Some(Direction::Dependents),
        (false, true) => Some(Direction::Dependencies),
        (true, true) => Some(Direction::Both),
        _ => None,
    }
}

/// The graph to show, and the units it starts from (the ones `id` matches, or the changed ones). With a start:
/// those units and what they reach - what they use, as legacy draws a component's graph; both ways for `--changed`
/// and for one unit in the terminal - at most `--depth` edges away. Without: every unit, or with `--depth` the
/// units nothing uses (with `--dependents`: that use nothing) and that many levels from them.
fn selected(
    ws: &Workspace,
    id: Option<&str>,
    opts: &GraphOpts,
) -> Result<(Model, Option<BTreeSet<String>>)> {
    let mut m = model(ws, opts.include_dependencies)?;
    let mut seeds: Option<BTreeSet<String>> = match id {
        // a pattern as `bitx pattern` reads it (a plain id or name must be a workspace component)
        Some(p) => Some(
            bit_core::deprecation::pattern_ids(ws, p)?
                .into_iter()
                .collect(),
        ),
        None => None,
    };
    if opts.changed {
        let changed = changed_units(ws)?;
        seeds = Some(match seeds {
            Some(s) => s.intersection(&changed).cloned().collect(),
            None => changed,
        });
    }
    let one_in_terminal =
        !opts.exported() && id.is_some() && seeds.as_ref().is_some_and(|s| s.len() == 1);
    let dir = direction(opts).unwrap_or(if opts.changed || one_in_terminal {
        Direction::Both
    } else {
        Direction::Dependencies
    });
    let keep = match &seeds {
        Some(s) => {
            if s.is_empty() && id.is_some() && !opts.changed {
                bail!(
                    "no workspace component matches \"{}\"",
                    id.unwrap_or_default()
                );
            }
            m.reach(s, dir, opts.depth)
        }
        None => match opts.depth {
            Some(d) => {
                // the top of the graph (what nothing uses), or with --dependents its bottom (what uses nothing)
                let up = dir == Direction::Dependents;
                let linked = |k: &String| {
                    m.edges
                        .iter()
                        .any(|(s, t, _)| s != t && if up { s == k } else { t == k })
                };
                let ends: BTreeSet<String> =
                    m.nodes.keys().filter(|k| !linked(k)).cloned().collect();
                m.reach(
                    &ends,
                    if up {
                        Direction::Dependents
                    } else {
                        Direction::Dependencies
                    },
                    Some(d),
                )
            }
            None => m.nodes.keys().cloned().collect(),
        },
    };
    m.retain(&keep);
    Ok((m, seeds))
}

/// `--changed`: the units the current branch changed - files that differ from where it left the default branch
/// (as `bitx impact` reads a base); outside git, or without a default branch, the new and modified ones.
fn changed_units(ws: &Workspace) -> Result<BTreeSet<String>> {
    let ids: BTreeSet<bit_core::models::ComponentId> =
        match bit_core::impact::default_branch_base(&ws.root) {
            Some((commit, _)) => bit_core::impact::changed_since(ws, &commit)?,
            None => bit_core::defender::select(ws, None, true)?
                .into_iter()
                .collect(),
        };
    Ok(ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| ids.contains(&e.id()))
        .map(|e| e.id_with_version())
        .collect())
}

/// The workspace's component graph as a model: every workspace component (and with `include_dependencies` what
/// they depend on outside it), labelled without the scope they share, each with its kind and version.
fn model(ws: &Workspace, include_dependencies: bool) -> Result<Model> {
    let (nodes, edges) = nodes_and_edges(ws, include_dependencies)?;
    let bitmap = ws.bitmap()?;
    let entries: HashMap<String, &bit_core::workspace::BitMapEntry> = bitmap
        .entries
        .iter()
        .map(|e| (e.id_with_version(), e))
        .collect();
    // the scope every workspace unit shares isn't repeated on each
    let scopes: BTreeSet<String> = entries.values().map(|e| e.id().scope).collect();
    let common = (scopes.len() == 1)
        .then(|| scopes.into_iter().next())
        .flatten()
        .filter(|s| !s.is_empty());
    let mut users: HashMap<&str, usize> = HashMap::new();
    for (s, t, _) in &edges {
        if s != t && entries.contains_key(s) {
            *users.entry(t.as_str()).or_default() += 1;
        }
    }
    let manifest = ws.is_manifest_mode();
    let mut m = Model {
        name: ws
            .root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        ..Default::default()
    };
    for key in nodes {
        let node = match entries.get(&key) {
            Some(e) => {
                let id = e.id();
                let label = if common.as_deref() == Some(id.scope.as_str()) {
                    id.name.clone()
                } else {
                    id.to_string()
                };
                // a manifest workspace's units have a kind (status's); a Bit workspace's are components
                let (kind, version) = if manifest {
                    let k = bit_core::units::detect_kind(
                        &ws.root.join(e.root_dir()),
                        e.root_dir(),
                        users.get(key.as_str()).copied().unwrap_or(0),
                    );
                    (
                        k.label().to_string(),
                        bit_core::workspace::manifest_version::read(&ws.root, e.root_dir()),
                    )
                } else {
                    ("component".to_string(), None)
                };
                let version = version.or_else(|| {
                    Some(e.version()).filter(|v| !v.is_empty()).map(|v| {
                        if v.len() == 40 {
                            v[..9].to_string()
                        } else {
                            v.to_string()
                        }
                    })
                });
                Node {
                    label,
                    kind,
                    version,
                    local: true,
                }
            }
            None => {
                let (_, version) = bit_core::models::ComponentId::parse(&key);
                Node {
                    label: key.clone(),
                    kind: "dependency".into(),
                    version,
                    local: false,
                }
            }
        };
        m.nodes.insert(key, node);
    }
    m.edges = edges;
    Ok(m)
}

/// The workspace graph's nodes and edges (sorted by id, `source->target`), only the workspace's components unless
/// `include_dependencies`.
fn nodes_and_edges(
    ws: &Workspace,
    include_dependencies: bool,
) -> Result<(Vec<String>, Vec<(String, String, String)>)> {
    let remote = bit_core::remote::Remote::new();
    // the workspace components only: what's outside it isn't walked (its recorded graphs fetched and read), as
    // none of it is shown
    let g = if include_dependencies {
        bit_core::comp_graph::DepsGraph::build_workspace(ws, &remote)?
    } else {
        bit_core::comp_graph::DepsGraph::build_workspace_local(ws, &remote)?
    };
    let local: Option<HashSet<String>> = (!include_dependencies)
        .then(|| {
            ws.bitmap()
                .map(|b| b.entries.iter().map(|e| e.id_with_version()).collect())
        })
        .transpose()?;
    let keep = |n: &str| local.as_ref().is_none_or(|l| l.contains(n));
    let nodes: Vec<String> = g.nodes.iter().filter(|n| keep(n)).cloned().collect();
    let mut edges: Vec<(String, String, String)> = g
        .edges
        .iter()
        .flat_map(|(s, ts)| {
            ts.iter()
                .map(move |(t, k)| (s.clone(), t.clone(), k.clone()))
        })
        .filter(|(s, t, _)| keep(s) && keep(t))
        .collect();
    edges.sort_by(|a, b| format!("{}->{}", a.0, a.1).cmp(&format!("{}->{}", b.0, b.1)));
    Ok((nodes, edges))
}

/// The graph as an SVG image (`id` filled red, and what it uses); `cycles`: only the cycles, one cluster each. (The
/// IDE's `getGraphIdsAsSVG`.)
pub(crate) fn svg(
    ws: &Workspace,
    id: Option<&str>,
    include_dependencies: bool,
    cycles: bool,
) -> Result<String> {
    let opts = GraphOpts {
        svg: true,
        include_dependencies,
        cycles,
        ..Default::default()
    };
    let (m, seeds) = selected(ws, id, &opts)?;
    Ok(svg_of(&m, &seeds.unwrap_or_default(), cycles))
}

/// legacy's image of a graph: `marked` filled red (its markIds); `cycles`: each cycle (with a marked component, when
/// there are any) in its own cluster, with its edges inside it (getVisualCyclesFromGraph).
fn svg_of(m: &Model, marked: &BTreeSet<String>, cycles: bool) -> String {
    use bit_core::graph_image::{self, Subgraph};
    let marked: HashSet<String> = marked.iter().cloned().collect();
    let nodes: Vec<String> = m.nodes.keys().cloned().collect();
    let graphs = if cycles {
        m.cycles()
            .into_iter()
            .filter(|c| marked.is_empty() || c.iter().any(|n| marked.contains(n)))
            .enumerate()
            .map(|(i, c)| {
                let edges = m
                    .edges
                    .iter()
                    .filter(|(s, t, _)| c.contains(s) && c.contains(t))
                    .cloned()
                    .collect();
                Subgraph {
                    label: Some(format!("Cycle #{}", i + 1)),
                    nodes: c,
                    edges,
                }
            })
            .collect()
    } else {
        vec![Subgraph {
            label: None,
            nodes,
            edges: m.edges.clone(),
        }]
    };
    graph_image::render_svg(&graphs, &marked)
}

/// A graph read from bit.cloud (or the configured remotes) instead of the workspace.
enum Target {
    /// `org.scope`: its components
    Scope(String),
    /// `org`: its scopes
    Org(String),
}

impl Target {
    fn what(&self) -> String {
        match self {
            Target::Scope(s) => format!("the scope {s} failed"),
            Target::Org(o) => format!("the org {o} failed"),
        }
    }
}

/// What `bitx graph <id>` names outside the workspace: with `--remote`, `id` (or the remote's name) is a scope or an
/// org; without, a plain name no workspace component matches is (a workspace's component wins). A name with a dot
/// is a scope (`acme.payments`), without one an org (`acme`).
fn remote_target(id: Option<&str>, remote: Option<&str>) -> Result<Option<Target>> {
    let name = match (id, remote) {
        (_, Some(r)) => match id.or(Some(r).filter(|r| !r.is_empty())) {
            Some(n) => n,
            None => bail!("{BIT} graph --remote: name the scope (org.scope) or the org to draw"),
        },
        (Some(x), None) => {
            if x.contains(['/', '*', '?', '{', '[', ',', '!', '$', '@']) {
                return Ok(None);
            }
            if let Ok(ws) = workspace() {
                if bit_core::deprecation::pattern_ids(&ws, x).is_ok_and(|ids| !ids.is_empty()) {
                    return Ok(None);
                }
            }
            x
        }
        (None, None) => return Ok(None),
    };
    if name.contains('/') {
        bail!("{BIT} graph draws a remote scope (org.scope) or an org, not a remote component (\"{name}\"): import it, or drop --remote");
    }
    Ok(Some(if name.contains('.') {
        Target::Scope(name.to_string())
    } else {
        Target::Org(name.to_string())
    }))
}

/// `bitx graph <org.scope>` / `bitx graph <org>`: the scope's components and the dependencies between them, or the
/// org's scopes and theirs, read only (bit_core::scope_graph), in the same formats as the workspace's graph; what
/// they use outside the scope (or the org) is summed up by scope, and drawn with `--include-dependencies`.
fn remote_graph(target: &Target, opts: &GraphOpts) -> Result<()> {
    if opts.changed || opts.depth.is_some() || opts.dependents || opts.dependencies {
        bail!("--changed, --depth, --dependents and --dependencies read the workspace's graph: drop them for a remote scope's or an org's");
    }
    let remote = bit_core::remote::Remote::new();
    let (g, org) = match target {
        Target::Scope(s) => (bit_core::scope_graph::scope_graph(&remote, s)?, false),
        Target::Org(o) => (bit_core::scope_graph::org_graph(&remote, o)?, true),
    };
    // a component without its scope, a scope of the org without the org
    let prefix = if org {
        format!("{}.", g.name)
    } else {
        format!("{}/", g.name)
    };
    let label = |k: &str| k.strip_prefix(&prefix).unwrap_or(k).to_string();
    let mut m = Model {
        name: g.name.clone(),
        noun: Some(if org {
            ("scope", "scopes")
        } else {
            ("component", "components")
        }),
        ..Default::default()
    };
    for (k, detail) in &g.nodes {
        m.nodes.insert(
            k.clone(),
            Node {
                label: label(k),
                kind: if org { "scope" } else { "component" }.into(),
                version: Some(detail.clone()),
                local: true,
            },
        );
    }
    m.edges = g.edges.clone();
    if opts.include_dependencies {
        for (s, t, k) in &g.outside_edges {
            m.nodes.entry(t.clone()).or_insert_with(|| Node {
                label: t.clone(),
                kind: if org { "scope" } else { "dependency" }.into(),
                version: None,
                local: false,
            });
            m.edges.push((s.clone(), t.clone(), k.clone()));
        }
    }
    if opts.cycles {
        let keep: BTreeSet<String> = m.cycles().into_iter().flatten().collect();
        m.retain(&keep);
    }
    // the other scopes used, and by how many of the graph's nodes
    let mut outside: std::collections::BTreeMap<String, BTreeSet<&str>> = Default::default();
    for (s, t, _) in &g.outside_edges {
        let scope = if org {
            t.as_str()
        } else {
            t.split('/').next().unwrap_or(t)
        };
        outside.entry(scope.to_string()).or_default().insert(s);
    }
    let none = BTreeSet::new();
    if opts.json {
        let mut edges = m.edges.clone();
        edges.sort_by(|a, b| format!("{}->{}", a.0, a.1).cmp(&format!("{}->{}", b.0, b.1)));
        let edges: Vec<Value> = edges.iter().map(|(s, t, k)| json!({ "id": format!("{s}->{t}"), "sourceId": s, "targetId": t, "attr": k, "bidirectional": false })).collect();
        let nodes: Vec<&String> = m.nodes.keys().collect();
        let mut out = json!({ "nodes": nodes, "edges": edges, "outsideScopes": outside.iter().map(|(s, users)| json!({ "scope": s, "dependents": users })).collect::<Vec<_>>() });
        if org {
            out["failed"] = json!(g
                .failed
                .iter()
                .map(|(s, e)| json!({ "scope": s, "error": e }))
                .collect::<Vec<_>>());
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if opts.image() {
        use bit_core::graph_image;
        let svg = svg_of(&m, &none, opts.cycles);
        let path = if opts.png {
            graph_image::write_temp(&graph_image::render_png(&svg)?, "png")?
        } else {
            graph_image::write_temp(svg.as_bytes(), "svg")?
        };
        let st = Style::detect();
        println!(
            "{} {}",
            st.green("✔"),
            st.green(&format!("image created at {}", path.display()))
        );
        return Ok(());
    }
    if opts.mermaid {
        print!("{}", crate::graph_render::mermaid(&m, &none, opts.cycles));
        return Ok(());
    }
    if opts.dot {
        print!("{}", crate::graph_render::dot(&m, &none, opts.cycles));
        return Ok(());
    }
    let st = Style::detect();
    if opts.cycles {
        print!("{}", crate::graph_render::cycles_view(&m, &none, &st));
        return Ok(());
    }
    print!("{}", crate::graph_render::layered(&m, &none, &st));
    if !outside.is_empty() {
        let (one, many) = if org {
            ("scope", "scopes")
        } else {
            ("component", "components")
        };
        let list: Vec<String> = outside
            .iter()
            .map(|(s, users)| {
                format!(
                    "{s} ({})",
                    if users.len() == 1 {
                        format!("1 {one}")
                    } else {
                        format!("{} {many}", users.len())
                    }
                )
            })
            .collect();
        let what = if org {
            format!("outside {}", g.name)
        } else {
            "other".to_string()
        };
        println!(
            "\n {} {}",
            st.bold(&format!(
                "uses {} {what} scope{}:",
                outside.len(),
                if outside.len() == 1 { "" } else { "s" }
            )),
            list.join(", ")
        );
    }
    for (scope, why) in &g.failed {
        eprintln!(
            " {} {}",
            st.yellow("⚠"),
            st.yellow(&format!("{scope} couldn't be read: {why}"))
        );
    }
    Ok(())
}
