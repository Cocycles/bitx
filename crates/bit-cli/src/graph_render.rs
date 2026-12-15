//! `bitx graph`'s renderings of a component graph: the layered terminal view (apps and services first, then
//! libraries, each in topological order), one unit's "uses" / "used by" trees, and the text formats other tools draw
//! (Mermaid, which GitHub renders in Markdown; Graphviz's DOT). Pure functions of a [`Model`]: graph_view.rs builds
//! it from the workspace.

use bit_core::program::BIT;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::pretty::{vlen, Style};

/// A node of the graph: a workspace unit (or, with `--include-dependencies`, a component outside the workspace).
#[derive(Debug, Clone)]
pub struct Node {
    /// what the views show: the name without the scope every unit shares
    pub label: String,
    /// app, service, library, package, crate, component; `dependency` outside the workspace
    pub kind: String,
    pub version: Option<String>,
    pub local: bool,
}

/// One direction of the dependency edges, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Both,
    /// what a unit uses
    Dependencies,
    /// what uses a unit
    Dependents,
}

impl Direction {
    fn down(self) -> bool {
        self != Direction::Dependents
    }
    fn up(self) -> bool {
        self != Direction::Dependencies
    }
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    /// the workspace's name (the header, DOT's graph name)
    pub name: String,
    /// by key (`scope/name[@version]`, the JSON's node id)
    pub nodes: BTreeMap<String, Node>,
    /// (source, target, type: prod, dev, peer, ext), between nodes of the model
    pub edges: Vec<(String, String, String)>,
    /// what the header counts the nodes as (default: unit, units)
    pub noun: Option<(&'static str, &'static str)>,
}

type Adjacency<'a> = HashMap<&'a str, Vec<(&'a str, &'a str)>>;

impl Model {
    /// source → its (target, type), and target → its (source, type), each list in label order.
    fn adjacency(&self) -> (Adjacency<'_>, Adjacency<'_>) {
        let (mut down, mut up): (Adjacency, Adjacency) = Default::default();
        for (s, t, k) in &self.edges {
            if self.nodes.contains_key(s) && self.nodes.contains_key(t) && s != t {
                down.entry(s.as_str())
                    .or_default()
                    .push((t.as_str(), k.as_str()));
                up.entry(t.as_str())
                    .or_default()
                    .push((s.as_str(), k.as_str()));
            }
        }
        for list in down.values_mut().chain(up.values_mut()) {
            list.sort_by(|a, b| self.label(a.0).cmp(self.label(b.0)).then(a.0.cmp(b.0)));
            list.dedup_by(|a, b| a.0 == b.0);
        }
        (down, up)
    }

    fn label<'a>(&'a self, key: &'a str) -> &'a str {
        self.nodes.get(key).map_or(key, |n| n.label.as_str())
    }

    /// `from` and every node it reaches in `dir`, at most `depth` edges away.
    pub fn reach(
        &self,
        from: &BTreeSet<String>,
        dir: Direction,
        depth: Option<usize>,
    ) -> BTreeSet<String> {
        let (down, up) = self.adjacency();
        let mut out: BTreeSet<String> = from
            .iter()
            .filter(|k| self.nodes.contains_key(*k))
            .cloned()
            .collect();
        for (go, adj) in [(dir.down(), &down), (dir.up(), &up)] {
            if !go {
                continue;
            }
            let mut seen: HashSet<&str> = from.iter().map(|s| s.as_str()).collect();
            let mut frontier: Vec<&str> = seen.iter().copied().collect();
            let mut level = 0;
            while !frontier.is_empty() && depth.is_none_or(|d| level < d) {
                let mut next = Vec::new();
                for n in frontier {
                    for (m, _) in adj.get(n).into_iter().flatten() {
                        if seen.insert(m) {
                            next.push(*m);
                        }
                    }
                }
                out.extend(next.iter().map(|s| s.to_string()));
                frontier = next;
                level += 1;
            }
        }
        out
    }

    /// Only the `keep` nodes, and the edges between them.
    pub fn retain(&mut self, keep: &BTreeSet<String>) {
        self.nodes.retain(|k, _| keep.contains(k));
        self.edges
            .retain(|(s, t, _)| keep.contains(s) && keep.contains(t));
    }

    /// The cycles (strongly connected components of more than one node), as `--cycles` draws them.
    pub fn cycles(&self) -> Vec<Vec<String>> {
        let nodes: Vec<String> = self.nodes.keys().cloned().collect();
        bit_core::graph_image::cycles(&nodes, &self.edges)
    }

    /// Each node's layer: 0 for what nothing uses, else one more than its deepest user's - the order the layered
    /// view lists units in (a unit above what it uses). A cycle's members share a layer.
    pub fn layers(&self) -> HashMap<String, usize> {
        let mut rep: HashMap<&str, &str> = self
            .nodes
            .keys()
            .map(|k| (k.as_str(), k.as_str()))
            .collect();
        let cycles = self.cycles();
        for c in &cycles {
            for n in c {
                rep.insert(n.as_str(), c[0].as_str());
            }
        }
        let mut succ: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        let mut users: HashMap<&str, usize> = rep.values().map(|r| (*r, 0)).collect();
        for (s, t, _) in &self.edges {
            let (Some(rs), Some(rt)) = (rep.get(s.as_str()).copied(), rep.get(t.as_str()).copied())
            else {
                continue;
            };
            if rs != rt && succ.entry(rs).or_default().insert(rt) {
                *users.entry(rt).or_default() += 1;
            }
        }
        let mut level: HashMap<&str, usize> = HashMap::new();
        let mut ready: Vec<&str> = users
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(r, _)| *r)
            .collect();
        while let Some(r) = ready.pop() {
            let l = *level.entry(r).or_insert(0);
            for t in succ.get(r).into_iter().flatten() {
                let e = level.entry(t).or_insert(0);
                *e = (*e).max(l + 1);
                let n = users.get_mut(t).unwrap();
                *n -= 1;
                if *n == 0 {
                    ready.push(t);
                }
            }
        }
        self.nodes
            .keys()
            .map(|k| (k.clone(), level.get(rep[k.as_str()]).copied().unwrap_or(0)))
            .collect()
    }
}

/// The section a kind is listed in, and the sections' order.
fn section(n: &Node) -> (usize, &'static str) {
    match n.kind.as_str() {
        _ if !n.local => (3, "outside the workspace"),
        "app" | "service" => (0, "apps & services"),
        "library" => (1, "libraries"),
        "scope" => (0, "scopes"),
        "component" => (2, "components"),
        _ => (2, "other units"),
    }
}

/// `items` joined after `prefix`, as many as fit in `width` characters, the rest counted (`+3 more`).
fn fit(prefix: &str, items: &[String], width: usize) -> String {
    if items.is_empty() {
        return String::new();
    }
    for k in (1..=items.len()).rev() {
        let more = if k < items.len() {
            format!(" +{} more", items.len() - k)
        } else {
            String::new()
        };
        let s = format!("{prefix}{}{more}", items[..k].join(", "));
        if s.chars().count() <= width {
            return s;
        }
    }
    format!(
        "{prefix}{} unit{}",
        items.len(),
        if items.len() == 1 { "" } else { "s" }
    )
}

/// A unit's dependencies as a row shows them: `→ a, b (dev: c)`, as many as fit in `width`.
fn deps_text(prod: &[String], other: &[(String, Vec<String>)], width: usize) -> String {
    let total = prod.len() + other.iter().map(|(_, v)| v.len()).sum::<usize>();
    if total == 0 {
        return String::new();
    }
    let render = |k: usize| {
        let mut left = k;
        let mut s = String::from("→");
        let take = |v: &[String], left: &mut usize| {
            let n = v.len().min(*left);
            *left -= n;
            v[..n].join(", ")
        };
        let p = take(prod, &mut left);
        if !p.is_empty() {
            s.push(' ');
            s.push_str(&p);
        }
        for (kind, v) in other {
            let x = take(v, &mut left);
            if !x.is_empty() {
                let _ = write!(s, " ({kind}: {x})");
            }
        }
        if k < total {
            let _ = write!(s, " +{} more", total - k);
        }
        s
    };
    (1..=total)
        .rev()
        .map(render)
        .find(|s| s.chars().count() <= width)
        .unwrap_or_else(|| format!("→ {total} units"))
}

/// The rows of the layered view, one section per group: name, kind, what it uses, what uses it. `marked` units (the
/// ones asked about, or changed) get a `●`.
fn rows(
    m: &Model,
    groups: &[(String, Vec<&String>)],
    marked: &BTreeSet<String>,
    st: &Style,
    out: &mut String,
) {
    let (down, up) = m.adjacency();
    let in_cycle: HashSet<String> = m.cycles().into_iter().flatten().collect();
    let all: Vec<&String> = groups.iter().flat_map(|(_, v)| v.iter().copied()).collect();
    let mark_w = if marked.is_empty() { 0 } else { 2 };
    let name_w = all
        .iter()
        .map(|k| m.label(k).chars().count())
        .max()
        .unwrap_or(0)
        .min(40);
    // (a scope says how many components it has instead)
    let kind_text = |k: &str| {
        let n = &m.nodes[k];
        let kind = if n.kind == "scope" {
            n.version.as_deref().unwrap_or("scope")
        } else {
            n.kind.as_str()
        };
        format!("{kind}{}", if in_cycle.contains(k) { " ↻" } else { "" })
    };
    let kind_w = all
        .iter()
        .map(|k| kind_text(k).chars().count())
        .max()
        .unwrap_or(0);
    let labels = |list: Option<&Vec<(&str, &str)>>, want: &dyn Fn(&str) -> bool| -> Vec<String> {
        list.into_iter()
            .flatten()
            .filter(|(_, t)| want(t))
            .map(|(n, _)| m.label(n).to_string())
            .collect()
    };
    let deps_of = |k: &str| -> (Vec<String>, Vec<(String, Vec<String>)>) {
        let d = down.get(k);
        let prod = labels(d, &|t| t == "prod");
        // the other types apart, labelled: dev, peer, then ext (an env or aspect) and anything else
        let mut kinds: Vec<&str> = d
            .into_iter()
            .flatten()
            .map(|(_, t)| *t)
            .filter(|t| *t != "prod")
            .collect();
        kinds.sort_by_key(|t| {
            (
                ["dev", "peer", "ext"]
                    .iter()
                    .position(|x| x == t)
                    .unwrap_or(3),
                *t,
            )
        });
        kinds.dedup();
        let other = kinds
            .into_iter()
            .map(|t| (t.to_string(), labels(d, &|x| x == t)))
            .collect();
        (prod, other)
    };
    let used_of = |k: &str| labels(up.get(k), &|_| true);
    // the columns: what fits of each list in what's left of the width, the dependencies first
    let avail = st
        .width
        .saturating_sub(2 + mark_w + name_w + 2 + kind_w + 2)
        .max(20);
    let deps_max = all
        .iter()
        .map(|k| {
            let (p, o) = deps_of(k);
            deps_text(&p, &o, usize::MAX).chars().count()
        })
        .max()
        .unwrap_or(0);
    let used_max = all
        .iter()
        .map(|k| fit("used by ", &used_of(k), usize::MAX).chars().count())
        .max()
        .unwrap_or(0);
    let deps_w = if deps_max + 3 + used_max <= avail {
        deps_max
    } else {
        (avail * 55 / 100)
            .max(avail.saturating_sub(used_max + 3))
            .min(deps_max)
    };
    let used_w = avail.saturating_sub(deps_w + 3);
    for (heading, keys) in groups {
        if keys.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n {}", st.bold(heading));
        for k in keys {
            let mark = if marked.is_empty() {
                String::new()
            } else if marked.contains(*k) {
                format!("{} ", st.yellow("●"))
            } else {
                "  ".into()
            };
            let name = crate::pretty::truncate(m.label(k), name_w);
            let name = format!(
                "{name}{}",
                " ".repeat(name_w.saturating_sub(name.chars().count()))
            );
            let name = if marked.contains(*k) {
                st.bold(&name)
            } else {
                name
            };
            let (p, o) = deps_of(k);
            let deps = deps_text(&p, &o, deps_w);
            let deps_cell = match deps.strip_prefix('→') {
                Some(rest) => format!("{}{rest}", st.dim("→")),
                None => deps.clone(),
            };
            let used = fit("used by ", &used_of(k), used_w);
            let mut line = format!(
                "  {mark}{name}  {}",
                st.dim(&format!("{:<kind_w$}", kind_text(k)))
            );
            if !deps.is_empty() || !used.is_empty() {
                let _ = write!(line, "  {deps_cell}");
            }
            if !used.is_empty() {
                let _ = write!(
                    line,
                    "{}   {}",
                    " ".repeat(deps_w.saturating_sub(deps.chars().count())),
                    st.dim(&used)
                );
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The header: the workspace's name, how many units and dependencies the view has.
fn header(m: &Model, st: &Style) -> String {
    let units = m.nodes.values().filter(|n| n.local).count();
    let outside = m.nodes.len() - units;
    let (one, many) = m.noun.unwrap_or(("unit", "units"));
    let mut counts = vec![plural(units, one, many)];
    if outside > 0 {
        counts.push(format!("{outside} outside"));
    }
    counts.push(plural(m.edges.len(), "dependency", "dependencies"));
    format!(
        " {} {} {}\n",
        st.cyan(&st.bold(&m.name)),
        st.dim("·"),
        st.dim(&counts.join(" · "))
    )
}

/// The layered view: apps and services, libraries, other units, then what's outside the workspace; within each,
/// a unit before what it uses (by layer, then name).
pub fn layered(m: &Model, marked: &BTreeSet<String>, st: &Style) -> String {
    let mut out = header(m, st);
    if m.nodes.is_empty() {
        let _ = writeln!(out, "\n   {}", st.dim("no units"));
        return out;
    }
    let layers = m.layers();
    let mut groups: BTreeMap<usize, (String, Vec<&String>)> = BTreeMap::new();
    for (k, n) in &m.nodes {
        let (rank, heading) = section(n);
        groups
            .entry(rank)
            .or_insert_with(|| (heading.to_string(), Vec::new()))
            .1
            .push(k);
    }
    for (_, keys) in groups.values_mut() {
        keys.sort_by(|a, b| {
            layers[*a]
                .cmp(&layers[*b])
                .then(m.label(a).cmp(m.label(b)))
                .then(a.cmp(b))
        });
    }
    let groups: Vec<(String, Vec<&String>)> = groups.into_values().collect();
    rows(m, &groups, marked, st, &mut out);
    let cycles = m.cycles().len();
    if cycles > 0 {
        let _ = writeln!(
            out,
            "\n {}",
            st.yellow(&format!(
                "↻ {} ({BIT} graph --cycles)",
                plural(cycles, "dependency cycle", "dependency cycles")
            ))
        );
    }
    out
}

/// `--cycles` in the terminal: each cycle's units, and their dependencies inside it.
pub fn cycles_view(m: &Model, marked: &BTreeSet<String>, st: &Style) -> String {
    let cycles = m.cycles();
    let mut out = String::new();
    if cycles.is_empty() {
        let _ = writeln!(out, " {} {}", st.green("✔"), "no dependency cycles");
        return out;
    }
    let _ = writeln!(
        out,
        " {} {} {}",
        st.cyan(&st.bold(&m.name)),
        st.dim("·"),
        st.dim(&plural(
            cycles.len(),
            "dependency cycle",
            "dependency cycles"
        ))
    );
    for (i, c) in cycles.iter().enumerate() {
        let keep: BTreeSet<String> = c.iter().cloned().collect();
        let mut sub = m.clone();
        sub.retain(&keep);
        let mut keys: Vec<&String> = sub.nodes.keys().collect();
        keys.sort_by(|a, b| sub.label(a).cmp(sub.label(b)));
        rows(
            &sub,
            &[(format!("Cycle #{}", i + 1), keys)],
            marked,
            st,
            &mut out,
        );
    }
    out
}

/// One tree of the focus view, under `root`: what it reaches through `adj`, a repeat marked `(deduped)` (its
/// subtree is shown above), a way back to an ancestor `(cycle)`, a subtree past `depth` as `…`.
fn tree(m: &Model, adj: &Adjacency, root: &str, depth: Option<usize>, st: &Style) -> Vec<String> {
    #[allow(clippy::too_many_arguments)]
    fn walk<'a>(
        m: &Model,
        adj: &Adjacency<'a>,
        node: &'a str,
        prefix: &str,
        left: Option<usize>,
        path: &mut Vec<&'a str>,
        expanded: &mut HashSet<&'a str>,
        st: &Style,
        out: &mut Vec<String>,
    ) {
        let children = adj.get(node).map(|v| v.as_slice()).unwrap_or_default();
        for (i, (c, kind)) in children.iter().enumerate() {
            let last = i + 1 == children.len();
            let mut line = format!(
                "{}{}{}",
                st.dim(prefix),
                st.dim(if last { "└─ " } else { "├─ " }),
                m.label(c)
            );
            if *kind != "prod" {
                let _ = write!(line, " {}", st.dim(&format!("({kind})")));
            }
            let has_children = adj.get(c).is_some_and(|v| !v.is_empty());
            if path.contains(c) {
                let _ = write!(line, " {}", st.yellow("(cycle)"));
                out.push(line);
                continue;
            }
            if expanded.contains(c) {
                if has_children {
                    let _ = write!(line, " {}", st.dim("(deduped)"));
                }
                out.push(line);
                continue;
            }
            if has_children && left == Some(1) {
                let _ = write!(line, " {}", st.dim("…"));
                out.push(line);
                continue;
            }
            out.push(line);
            expanded.insert(c);
            path.push(c);
            walk(
                m,
                adj,
                c,
                &format!("{prefix}{}", if last { "   " } else { "│  " }),
                left.map(|l| l - 1),
                path,
                expanded,
                st,
                out,
            );
            path.pop();
        }
    }
    let mut out = vec![st.bold(m.label(root))];
    let (mut path, mut expanded) = (vec![root], HashSet::from([root]));
    walk(
        m,
        adj,
        root,
        "",
        depth,
        &mut path,
        &mut expanded,
        st,
        &mut out,
    );
    if out.len() == 1 {
        out.push(st.dim("(nothing in the view)"));
    }
    out
}

/// The focus view of `root`: its kind and version, then the "uses" tree and the "used by" tree (side by side when
/// they fit the width, else one under the other), or the one `dir` asks for.
pub fn focus(m: &Model, root: &str, dir: Direction, depth: Option<usize>, st: &Style) -> String {
    let (down, up) = m.adjacency();
    let n = &m.nodes[root];
    let one = BTreeSet::from([root.to_string()]);
    let count = |d: Direction| m.reach(&one, d, None).len() - 1;
    let mut out = format!(
        " {} {} {} {} {}",
        st.cyan(&st.bold(&n.label)),
        st.dim("·"),
        n.kind,
        st.dim("·"),
        n.version.as_deref().unwrap_or("new")
    );
    let mut counts = Vec::new();
    if dir.down() {
        counts.push(format!("uses {}", count(Direction::Dependencies)));
    }
    if dir.up() {
        counts.push(format!("used by {}", count(Direction::Dependents)));
    }
    let _ = writeln!(out, " {} {}", st.dim("·"), st.dim(&counts.join(" · ")));
    let mut panes: Vec<Vec<String>> = Vec::new();
    if dir.down() {
        panes.push(
            std::iter::once(st.bold("uses"))
                .chain(tree(m, &down, root, depth, st))
                .collect(),
        );
    }
    if dir.up() {
        panes.push(
            std::iter::once(st.bold("used by"))
                .chain(tree(m, &up, root, depth, st))
                .collect(),
        );
    }
    out.push('\n');
    let widths: Vec<usize> = panes
        .iter()
        .map(|p| p.iter().map(|l| vlen(l)).max().unwrap_or(0))
        .collect();
    if panes.len() == 2 && 2 + widths[0] + 4 + widths[1] <= st.width {
        for i in 0..panes[0].len().max(panes[1].len()) {
            let l = panes[0].get(i).map(String::as_str).unwrap_or("");
            let r = panes[1].get(i).map(String::as_str).unwrap_or("");
            let line = format!("  {l}{}    {r}", " ".repeat(widths[0] - vlen(l)));
            out.push_str(line.trim_end());
            out.push('\n');
        }
    } else {
        for (i, p) in panes.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            for l in p {
                let _ = writeln!(out, "  {l}");
            }
        }
    }
    out
}

/// Mermaid's escaping in a quoted label: a double quote as an entity.
fn mermaid_label(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "#quot;"))
}

/// The graph as a Mermaid flowchart (GitHub renders a ```mermaid block): apps and services as stadiums, what's
/// outside the workspace as subroutines, dependencies other than prod ones dotted and labelled with their type, `marked` units bold-bordered,
/// with `cycles` one subgraph per cycle.
pub fn mermaid(m: &Model, marked: &BTreeSet<String>, cycles: bool) -> String {
    let ids: HashMap<&str, String> = m
        .nodes
        .keys()
        .enumerate()
        .map(|(i, k)| (k.as_str(), format!("n{i}")))
        .collect();
    let node = |k: &str| {
        let n = &m.nodes[k];
        let l = mermaid_label(&n.label);
        match n.kind.as_str() {
            _ if !n.local => format!("{}[[{l}]]", ids[k]),
            "app" | "service" => format!("{}([{l}])", ids[k]),
            _ => format!("{}[{l}]", ids[k]),
        }
    };
    let mut out = String::from("flowchart TD\n");
    if cycles {
        for (i, c) in m.cycles().iter().enumerate() {
            let _ = writeln!(out, "  subgraph cycle{}[\"Cycle #{}\"]", i + 1, i + 1);
            for k in c {
                let _ = writeln!(out, "    {}", node(k));
            }
            out.push_str("  end\n");
        }
    } else {
        for k in m.nodes.keys() {
            let _ = writeln!(out, "  {}", node(k));
        }
    }
    for (s, t, kind) in &m.edges {
        let (Some(s), Some(t)) = (ids.get(s.as_str()), ids.get(t.as_str())) else {
            continue;
        };
        if kind == "prod" {
            let _ = writeln!(out, "  {s} --> {t}");
        } else {
            let _ = writeln!(out, "  {s} -.->|{kind}| {t}");
        }
    }
    let focus: Vec<&str> = marked
        .iter()
        .filter_map(|k| ids.get(k.as_str()).map(String::as_str))
        .collect();
    if !focus.is_empty() {
        let _ = writeln!(
            out,
            "  classDef focus stroke-width:3px\n  class {} focus",
            focus.join(",")
        );
    }
    out
}

fn dot_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The graph in Graphviz's DOT language (`dot -Tsvg`): nodes by their full id, labelled with the name, apps and
/// services rounded, what's outside the workspace dashed, edges other than prod ones styled and labelled, `marked` units
/// bold, with `cycles` one cluster per cycle.
pub fn dot(m: &Model, marked: &BTreeSet<String>, cycles: bool) -> String {
    let mut out = format!("digraph {} {{\n  node [shape=box];\n", dot_str(&m.name));
    let node = |k: &str| {
        let n = &m.nodes[k];
        let mut attrs = vec![format!("label={}", dot_str(&n.label))];
        match n.kind.as_str() {
            _ if !n.local => attrs.push("style=dashed".into()),
            "app" | "service" => attrs.push("style=rounded".into()),
            _ => {}
        }
        if marked.contains(k) {
            attrs.push("penwidth=2".into());
        }
        format!("{} [{}];", dot_str(k), attrs.join(", "))
    };
    if cycles {
        for (i, c) in m.cycles().iter().enumerate() {
            let _ = writeln!(
                out,
                "  subgraph cluster_{} {{\n    label={};",
                i + 1,
                dot_str(&format!("Cycle #{}", i + 1))
            );
            for k in c {
                let _ = writeln!(out, "    {}", node(k));
            }
            out.push_str("  }\n");
        }
    } else {
        for k in m.nodes.keys() {
            let _ = writeln!(out, "  {}", node(k));
        }
    }
    for (s, t, kind) in &m.edges {
        let style = match kind.as_str() {
            "prod" => String::new(),
            "dev" => " [style=dashed, label=\"dev\"]".to_string(),
            k => format!(" [style=dotted, label={}]", dot_str(k)),
        };
        let _ = writeln!(out, "  {} -> {}{style};", dot_str(s), dot_str(t));
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(width: usize) -> Style {
        Style {
            color: false,
            width,
        }
    }

    /// web (app) → ui, utils; api (service) → db, utils; ui → utils; dev: ui → testing
    fn model() -> Model {
        let mut m = Model {
            name: "acme".into(),
            ..Default::default()
        };
        for (k, kind) in [
            ("web", "app"),
            ("api", "service"),
            ("ui", "library"),
            ("utils", "library"),
            ("db", "library"),
            ("testing", "library"),
        ] {
            m.nodes.insert(
                format!("acme/{k}"),
                Node {
                    label: k.into(),
                    kind: kind.into(),
                    version: Some("1.0.0".into()),
                    local: true,
                },
            );
        }
        for (s, t, k) in [
            ("web", "ui", "prod"),
            ("web", "utils", "prod"),
            ("api", "db", "prod"),
            ("api", "utils", "prod"),
            ("ui", "utils", "prod"),
            ("ui", "testing", "dev"),
        ] {
            m.edges
                .push((format!("acme/{s}"), format!("acme/{t}"), k.into()));
        }
        m
    }

    fn keys(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|k| format!("acme/{k}")).collect()
    }

    #[test]
    fn layers_put_a_unit_above_what_it_uses() {
        let l = model().layers();
        assert_eq!((l["acme/web"], l["acme/api"]), (0, 0));
        assert_eq!(l["acme/ui"], 1);
        // utils: used by web (0) and ui (1)
        assert_eq!(l["acme/utils"], 2);
        assert_eq!(l["acme/testing"], 2);
    }

    #[test]
    fn a_cycle_shares_one_layer() {
        let mut m = model();
        m.edges
            .push(("acme/utils".into(), "acme/ui".into(), "prod".into()));
        let l = m.layers();
        assert_eq!(l["acme/ui"], l["acme/utils"]);
        assert_eq!(l["acme/testing"], l["acme/ui"] + 1);
    }

    #[test]
    fn the_layered_view_lists_apps_and_services_then_libraries_in_order() {
        let out = layered(&model(), &BTreeSet::new(), &st(120));
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], " acme · 6 units · 6 dependencies");
        let pos = |s: &str| {
            lines
                .iter()
                .position(|l| l.trim_start().starts_with(s))
                .unwrap_or_else(|| panic!("{s} in\n{out}"))
        };
        assert!(
            pos("apps & services") < pos("api ")
                && pos("api ") < pos("web ")
                && pos("web ") < pos("libraries")
        );
        assert!(
            pos("libraries") < pos("db ")
                && pos("ui ") < pos("utils ")
                && pos("ui ") < pos("testing ")
        );
        let web = lines[pos("web ")];
        assert!(web.contains("app") && web.contains("→ ui, utils"), "{web}");
        let ui = lines[pos("ui ")];
        assert!(
            ui.contains("→ utils (dev: testing)") && ui.contains("used by web"),
            "{ui}"
        );
        let utils = lines[pos("utils ")];
        assert!(
            utils.contains("used by api, ui, web") && !utils.contains('→'),
            "{utils}"
        );
        assert!(!out.contains('\x1b'));
    }

    #[test]
    fn other_dependency_types_are_labelled() {
        let mut m = model();
        m.edges
            .push(("acme/web".into(), "acme/db".into(), "ext".into()));
        m.edges
            .push(("acme/web".into(), "acme/testing".into(), "dev".into()));
        let out = layered(&m, &BTreeSet::new(), &st(160));
        let web = out
            .lines()
            .find(|l| l.trim_start().starts_with("web "))
            .unwrap();
        assert!(
            web.contains("→ ui, utils (dev: testing) (ext: db)"),
            "{out}"
        );
        assert!(mermaid(&m, &BTreeSet::new(), false).contains("n5 -.->|ext| n1"));
        assert!(dot(&m, &BTreeSet::new(), false)
            .contains("\"acme/web\" -> \"acme/db\" [style=dotted, label=\"ext\"];"));
        assert!(
            focus(&m, "acme/web", Direction::Dependencies, None, &st(160)).contains("db (ext)")
        );
    }

    #[test]
    fn a_scope_row_counts_its_components() {
        let mut m = Model {
            name: "acme".into(),
            noun: Some(("scope", "scopes")),
            ..Default::default()
        };
        m.nodes.insert(
            "acme.payments".into(),
            Node {
                label: "payments".into(),
                kind: "scope".into(),
                version: Some("12 components".into()),
                local: true,
            },
        );
        m.nodes.insert(
            "acme.design".into(),
            Node {
                label: "design".into(),
                kind: "scope".into(),
                version: Some("1 component".into()),
                local: true,
            },
        );
        m.edges
            .push(("acme.payments".into(), "acme.design".into(), "prod".into()));
        let out = layered(&m, &BTreeSet::new(), &st(100));
        assert!(
            out.starts_with(" acme · 2 scopes · 1 dependency\n\n scopes\n"),
            "{out}"
        );
        assert!(out.contains("  payments  12 components  → design"), "{out}");
        assert!(
            out.contains("  design    1 component               used by payments"),
            "{out}"
        );
    }

    #[test]
    fn narrow_rows_count_what_doesnt_fit() {
        let out = layered(&model(), &BTreeSet::new(), &st(60));
        let utils = out
            .lines()
            .find(|l| l.trim_start().starts_with("utils "))
            .unwrap();
        // what fits, else the count
        assert!(
            utils.contains("used by 3 units") || utils.contains("more"),
            "{out}"
        );
        for l in out.lines() {
            assert!(l.chars().count() <= 60, "{l:?} wider than 60");
        }
    }

    #[test]
    fn marked_units_get_a_bullet() {
        let out = layered(&model(), &keys(&["ui"]), &st(120));
        assert!(out.lines().any(|l| l.starts_with("  ● ui ")), "{out}");
        assert!(out.lines().any(|l| l.starts_with("    web ")), "{out}");
    }

    #[test]
    fn reach_follows_one_direction_or_both_to_a_depth() {
        let m = model();
        assert_eq!(
            m.reach(&keys(&["web"]), Direction::Dependencies, None),
            keys(&["web", "ui", "utils", "testing"])
        );
        assert_eq!(
            m.reach(&keys(&["web"]), Direction::Dependencies, Some(1)),
            keys(&["web", "ui", "utils"])
        );
        assert_eq!(
            m.reach(&keys(&["utils"]), Direction::Dependents, None),
            keys(&["utils", "web", "api", "ui"])
        );
        assert_eq!(
            m.reach(&keys(&["ui"]), Direction::Both, Some(1)),
            keys(&["ui", "web", "utils", "testing"])
        );
    }

    #[test]
    fn the_focus_view_has_both_trees_with_dedupe_markers() {
        let mut m = model();
        // a diamond: web → ui → utils and web → utils, utils → db
        m.edges
            .push(("acme/utils".into(), "acme/db".into(), "prod".into()));
        let out = focus(&m, "acme/web", Direction::Both, None, &st(120));
        assert!(
            out.starts_with(" web · app · 1.0.0 · uses 4 · used by 0\n"),
            "{out}"
        );
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            lines[2].contains("uses") && lines[2].contains("used by"),
            "side by side:\n{out}"
        );
        assert!(out.contains("├─ ui"), "{out}");
        assert!(out.contains("│  ├─ testing (dev)"), "{out}");
        assert!(out.contains("│  └─ utils"), "{out}");
        assert!(out.contains("│     └─ db"), "{out}");
        assert!(out.contains("└─ utils (deduped)"), "{out}");
        assert!(
            out.contains("(nothing in the view)"),
            "nothing uses web:\n{out}"
        );
    }

    #[test]
    fn the_focus_view_stacks_when_narrow_and_cuts_at_depth() {
        let out = focus(&model(), "acme/utils", Direction::Both, Some(1), &st(20));
        let lines: Vec<&str> = out.lines().collect();
        let uses = lines.iter().position(|l| l.trim() == "uses").unwrap();
        let used_by = lines.iter().position(|l| l.trim() == "used by").unwrap();
        assert!(uses < used_by, "{out}");
        // web → ui → utils: ui has users past depth 1
        assert!(out.contains("├─ ui …"), "{out}");
        assert!(out.contains("└─ web"), "{out}");
    }

    #[test]
    fn the_focus_view_marks_a_cycle_and_shows_one_direction() {
        let mut m = model();
        m.edges
            .push(("acme/utils".into(), "acme/ui".into(), "prod".into()));
        let out = focus(&m, "acme/ui", Direction::Dependencies, None, &st(120));
        assert!(!out.contains("used by"), "{out}");
        assert!(out.contains("ui (cycle)"), "{out}");
    }

    #[test]
    fn mermaid_draws_shapes_dotted_dev_edges_and_the_focus() {
        let out = mermaid(&model(), &keys(&["web"]), false);
        assert!(out.starts_with("flowchart TD\n"), "{out}");
        // node ids by key order: api, db, testing, ui, utils, web
        assert!(out.contains("  n5([\"web\"])\n"), "{out}");
        assert!(out.contains("  n3[\"ui\"]\n"), "{out}");
        assert!(out.contains("  n5 --> n3\n"), "{out}");
        assert!(out.contains("  n3 -.->|dev| n2\n"), "{out}");
        assert!(
            out.ends_with("  classDef focus stroke-width:3px\n  class n5 focus\n"),
            "{out}"
        );
        let mut m = model();
        m.nodes.get_mut("acme/ui").unwrap().label = "say \"hi\"".into();
        assert!(mermaid(&m, &BTreeSet::new(), false).contains("n3[\"say #quot;hi#quot;\"]"));
    }

    #[test]
    fn dot_names_nodes_by_id_and_styles_edges() {
        let out = dot(&model(), &BTreeSet::new(), false);
        assert!(out.starts_with("digraph \"acme\" {\n"), "{out}");
        assert!(
            out.contains("  \"acme/web\" [label=\"web\", style=rounded];\n"),
            "{out}"
        );
        assert!(out.contains("  \"acme/web\" -> \"acme/ui\";\n"), "{out}");
        assert!(
            out.contains("  \"acme/ui\" -> \"acme/testing\" [style=dashed, label=\"dev\"];\n"),
            "{out}"
        );
        assert!(out.ends_with("}\n"));
    }

    #[test]
    fn cycles_are_clusters_and_text_sections() {
        let mut m = model();
        m.edges
            .push(("acme/utils".into(), "acme/ui".into(), "prod".into()));
        let keep: BTreeSet<String> = m.cycles().into_iter().flatten().collect();
        m.retain(&keep);
        assert!(dot(&m, &BTreeSet::new(), true)
            .contains("subgraph cluster_1 {\n    label=\"Cycle #1\";"));
        assert!(mermaid(&m, &BTreeSet::new(), true).contains("subgraph cycle1[\"Cycle #1\"]"));
        let text = cycles_view(&m, &BTreeSet::new(), &st(100));
        assert!(
            text.contains("Cycle #1") && text.contains("ui ") && text.contains("↻"),
            "{text}"
        );
        assert!(cycles_view(&model(), &BTreeSet::new(), &st(100)).contains("no dependency cycles"));
    }
}
