//! `bit graph`'s image: the component graph laid out natively (layout-rs, a pure-Rust take on Graphviz's `dot`
//! layout) and drawn as an SVG in legacy's look (components/legacy/dependency-graph/vizgraph.ts): a black
//! background, ellipse nodes labelled with the component id in Arial 14 `#c6c5fe`, green arrows, the components
//! asked about filled red, and with `--cycles` one "Cycle #n" cluster per cycle. A PNG is the SVG rasterized.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use layout::core::base::Orientation;
use layout::core::color::Color;
use layout::core::format::{ClipHandle, RenderBackend};
use layout::core::geometry::Point;
use layout::core::style::StyleAttr;
use layout::std_shapes::render::get_shape_size;
use layout::std_shapes::shapes::{Arrow, Element, LineEndKind, ShapeKind};
use layout::topo::layout::VisualGraph;

/// legacy's createGraphvizOptions: node color and font color, edge color, background
const NODE_COLOR: &str = "#c6c5fe";
const EDGE_COLOR: &str = "green";
const MARK_COLOR: &str = "red";
const BACKGROUND: &str = "black";
const FONT_SIZE: usize = 14;
/// the space around the drawing, and between and inside cycle clusters
const MARGIN: f64 = 8.;
const CLUSTER_LABEL: f64 = 24.;
/// above this many edges, a graph is drawn without the edges other paths imply
const LARGE_GRAPH_EDGES: usize = 200;

/// One graph to draw: its nodes (component ids), edges (`source`, `target`, dependency type) and, in a cycles
/// image, its cluster's label.
#[derive(Default)]
pub struct Subgraph {
    pub label: Option<String>,
    pub nodes: Vec<String>,
    pub edges: Vec<(String, String, String)>,
}

/// The SVG of `graphs` side by side (one graph without a label is the whole image), `marked` filled red.
pub fn render_svg(graphs: &[Subgraph], marked: &HashSet<String>) -> String {
    let mut body = String::new();
    let (mut x, mut height) = (MARGIN, 0f64);
    for g in graphs.iter().filter(|g| !g.nodes.is_empty()) {
        let canvas = draw(g, marked);
        let (min, max) = canvas.bounds();
        let (w, h) = (max.x - min.x, max.y - min.y);
        let top = if g.label.is_some() { CLUSTER_LABEL } else { 0. };
        let pad = if g.label.is_some() { MARGIN } else { 0. };
        if let Some(label) = &g.label {
            let _ = write!(
                body,
                "<g class=\"cluster\">\n<title>{}</title>\n<rect x=\"{x:.2}\" y=\"{MARGIN:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"none\" stroke=\"white\"/>\n<text text-anchor=\"middle\" x=\"{:.2}\" y=\"{:.2}\" font-family=\"Arial\" font-size=\"{FONT_SIZE}\" fill=\"white\">{}</text>\n</g>\n",
                escape(label),
                w + 2. * pad,
                h + top + 2. * pad,
                x + w / 2. + pad,
                MARGIN + top - 6.,
                escape(label)
            );
        }
        let _ = write!(
            body,
            "<g transform=\"translate({:.2} {:.2})\">\n{}</g>\n",
            x + pad - min.x,
            MARGIN + top + pad - min.y,
            canvas.out
        );
        x += w + 2. * pad + MARGIN;
        height = height.max(h + top + 2. * pad);
    }
    let (width, height) = (x.max(2. * MARGIN), height + 2. * MARGIN);
    let mut svg = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n");
    let _ = writeln!(svg, "<svg width=\"{width:.0}pt\" height=\"{height:.0}pt\" viewBox=\"0 0 {width:.2} {height:.2}\" xmlns=\"http://www.w3.org/2000/svg\">");
    let _ = writeln!(svg, "<defs>\n{}</defs>", markers());
    let _ = writeln!(svg, "<g id=\"graph0\" class=\"graph\">\n<title>G</title>\n<rect width=\"100%\" height=\"100%\" fill=\"{BACKGROUND}\"/>");
    svg.push_str(&body);
    svg.push_str("</g>\n</svg>\n");
    svg
}

/// The SVG rasterized (system fonts for the labels), as PNG bytes.
pub fn render_png(svg: &str) -> anyhow::Result<Vec<u8>> {
    let mut options = resvg::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(svg, &options)?;
    let size = tree.size().to_int_size();
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(size.width(), size.height()).ok_or_else(|| {
            anyhow::anyhow!(
                "the graph is too large for a PNG ({}x{})",
                size.width(),
                size.height()
            )
        })?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap.encode_png()?)
}

/// The image written where legacy writes it: a new file in the OS temp dir, `<random>.svg` / `.png`.
pub fn write_temp(bytes: &[u8], extension: &str) -> anyhow::Result<std::path::PathBuf> {
    let path = std::env::temp_dir().join(format!("{}.{extension}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// The cycles of a graph (legacy's `findCycles`: strongly connected components of more than one node), each one's
/// nodes sorted, the cycles by their first node.
pub fn cycles(nodes: &[String], edges: &[(String, String, String)]) -> Vec<Vec<String>> {
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (s, t, _) in edges {
        if let (Some(&s), Some(&t)) = (index.get(s.as_str()), index.get(t.as_str())) {
            succ[s].push(t);
        }
    }
    let mut out: Vec<Vec<String>> = tarjan(&succ)
        .into_iter()
        .filter(|c| c.len() > 1)
        .map(|c| {
            c.iter()
                .map(|&i| nodes[i].clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .collect();
    out.sort();
    out
}

/// Tarjan's strongly connected components, iteratively (deep graphs don't overflow the stack).
fn tarjan(succ: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = succ.len();
    let (mut index, mut low, mut on_stack) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
    let (mut stack, mut out, mut next) = (Vec::new(), Vec::new(), 0);
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        let mut work = vec![(root, 0usize)];
        while let Some(&mut (v, ref mut i)) = work.last_mut() {
            if *i == 0 {
                index[v] = next;
                low[v] = next;
                next += 1;
                stack.push(v);
                on_stack[v] = true;
            }
            if let Some(&w) = succ[v].get(*i) {
                *i += 1;
                if index[w] == usize::MAX {
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[v]);
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                out.push(comp);
            }
        }
    }
    out
}

/// One graph laid out top to bottom and drawn on a fresh canvas.
fn draw(g: &Subgraph, marked: &HashSet<String>) -> SvgCanvas {
    let dir = Orientation::TopToBottom;
    let mut vg = VisualGraph::new(dir);
    // layout-rs re-verifies the whole DAG after every edge it adds (a debug check): cubic in the edges, minutes for a
    // large workspace's dependency graph
    vg.dag.set_validate(false);
    let look = StyleAttr::new(Color::fast("black"), 1, None, 0, FONT_SIZE);
    let mut handles = BTreeMap::new();
    for (i, id) in g.nodes.iter().enumerate() {
        let shape = ShapeKind::Circle(id.clone());
        let size = get_shape_size(dir.flip(), &shape, FONT_SIZE, false);
        let tag = if marked.contains(id) { 'm' } else { 'n' };
        handles.insert(
            id.as_str(),
            vg.add_node(Element::create_with_properties(
                shape,
                look.clone(),
                dir.flip(),
                size,
                format!("{tag}{i}"),
            )),
        );
    }
    let mut canvas = SvgCanvas {
        nodes: g.nodes.clone(),
        ..SvgCanvas::default()
    };
    // a large graph draws only the edges no other path implies (each dependency still shows, as a path): every edge
    // of a dense dependency graph makes the layout run for minutes (bit's own workspace) and draws a hairball
    let implied = if g.edges.len() > LARGE_GRAPH_EDGES {
        implied_edges(&g.edges)
    } else {
        HashSet::new()
    };
    for (i, (s, t, kind)) in g.edges.iter().enumerate() {
        if implied.contains(&i) {
            continue;
        }
        let (Some(&from), Some(&to)) = (handles.get(s.as_str()), handles.get(t.as_str())) else {
            continue;
        };
        // (tagged with its index on the canvas, which skips the edges not drawn)
        let tag = canvas.edges.len().to_string();
        canvas.edges.push((format!("{s}->{t}"), kind.clone()));
        let arrow = Arrow::with_properties(
            LineEndKind::None,
            LineEndKind::Arrow,
            layout::core::style::LineStyleKind::Normal,
            "",
            &look,
            tag,
            &None,
            &None,
        );
        vg.add_edge(arrow, from, to);
    }
    vg.do_it(false, false, false, &mut canvas);
    canvas
}

/// The edges another path already implies (`a -> c` when `a -> b -> … -> c`): their indexes in `edges`.
fn implied_edges(edges: &[(String, String, String)]) -> HashSet<usize> {
    let mut succ: HashMap<&str, Vec<&str>> = HashMap::new();
    for (s, t, _) in edges {
        succ.entry(s.as_str()).or_default().push(t.as_str());
    }
    let mut implied = HashSet::new();
    for (i, (s, t, _)) in edges.iter().enumerate() {
        // is `t` reachable from `s` through another of its dependencies (never back through `s`)?
        let mut seen: HashSet<&str> = HashSet::from([s.as_str()]);
        let mut stack: Vec<&str> = succ
            .get(s.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|n| *n != t.as_str())
            .collect();
        while let Some(n) = stack.pop() {
            if n == t.as_str() {
                implied.insert(i);
                break;
            }
            if seen.insert(n) {
                stack.extend(succ.get(n).into_iter().flatten().copied());
            }
        }
    }
    implied
}

/// A RenderBackend writing Graphviz-shaped SVG (`<g class="node|edge"><title>…`): layout-rs tags each node's
/// element with `m<index>` (marked) or `n<index>` and each edge with its index, the canvas looks them up.
#[derive(Default)]
struct SvgCanvas {
    out: String,
    nodes: Vec<String>,
    /// (title, dependency type) per edge index
    edges: Vec<(String, String)>,
    /// a node's group, opened by its shape, closed by its label
    open: bool,
    min: Option<Point>,
    max: Option<Point>,
}

impl SvgCanvas {
    fn grow(&mut self, p: Point) {
        let min = self.min.get_or_insert(p);
        min.x = min.x.min(p.x);
        min.y = min.y.min(p.y);
        let max = self.max.get_or_insert(p);
        max.x = max.x.max(p.x);
        max.y = max.y.max(p.y);
    }

    fn bounds(&self) -> (Point, Point) {
        (
            self.min.unwrap_or_else(Point::zero),
            self.max.unwrap_or_else(Point::zero),
        )
    }

    /// the node a shape belongs to: its id and whether it's marked
    fn node(&self, properties: &Option<String>) -> Option<(String, bool)> {
        let p = properties.as_deref()?;
        let i: usize = p.get(1..)?.parse().ok()?;
        Some((self.nodes.get(i)?.clone(), p.starts_with('m')))
    }

    /// opens a node's group (its title is the component id); the shape's paint: filled red when marked (legacy's
    /// `color: red, style: filled`), else an outline
    fn open_node(&mut self, properties: &Option<String>) -> String {
        let marked = match self.node(properties) {
            Some((id, marked)) => {
                let _ = write!(
                    self.out,
                    "<g class=\"node\">\n<title>{}</title>\n",
                    escape(&id)
                );
                self.open = true;
                marked
            }
            None => false,
        };
        if marked {
            format!("fill=\"{MARK_COLOR}\" stroke=\"{MARK_COLOR}\"")
        } else {
            format!("fill=\"none\" stroke=\"{NODE_COLOR}\"")
        }
    }
}

impl RenderBackend for SvgCanvas {
    fn draw_rect(
        &mut self,
        xy: Point,
        size: Point,
        _look: &StyleAttr,
        properties: Option<String>,
        _clip: Option<ClipHandle>,
    ) {
        self.grow(xy);
        self.grow(xy.add(size));
        let paint = self.open_node(&properties);
        let _ = writeln!(
            self.out,
            "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" {paint}/>",
            xy.x, xy.y, size.x, size.y
        );
    }

    fn draw_line(
        &mut self,
        start: Point,
        stop: Point,
        _look: &StyleAttr,
        _properties: Option<String>,
    ) {
        self.grow(start);
        self.grow(stop);
        let _ = writeln!(
            self.out,
            "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"{NODE_COLOR}\"/>",
            start.x, start.y, stop.x, stop.y
        );
    }

    fn draw_circle(
        &mut self,
        xy: Point,
        size: Point,
        _look: &StyleAttr,
        properties: Option<String>,
    ) {
        self.grow(xy.sub(size.scale(0.5)));
        self.grow(xy.add(size.scale(0.5)));
        let paint = self.open_node(&properties);
        let _ = writeln!(
            self.out,
            "<ellipse cx=\"{:.2}\" cy=\"{:.2}\" rx=\"{:.2}\" ry=\"{:.2}\" {paint}/>",
            xy.x,
            xy.y,
            size.x / 2.,
            size.y / 2.
        );
    }

    fn draw_text(&mut self, xy: Point, text: &str, _look: &StyleAttr) {
        let _ = writeln!(
            self.out,
            "<text text-anchor=\"middle\" dominant-baseline=\"central\" x=\"{:.2}\" y=\"{:.2}\" font-family=\"Arial\" font-size=\"{FONT_SIZE}\" fill=\"{NODE_COLOR}\">{}</text>",
            xy.x,
            xy.y,
            escape(text)
        );
        if self.open {
            self.out.push_str("</g>\n");
            self.open = false;
        }
    }

    fn draw_arrow(
        &mut self,
        path: &[(Point, Point)],
        _dashed: bool,
        head: (bool, bool),
        _look: &StyleAttr,
        properties: Option<String>,
        _text: &str,
    ) {
        if path.len() < 2 {
            return;
        }
        for p in path {
            self.grow(p.0);
            self.grow(p.1);
        }
        // `M start C c1, c2, end` then `S c2, end` per further point (layout-rs's path encoding)
        let mut d = format!(
            "M {:.2} {:.2} C {:.2} {:.2}, {:.2} {:.2}, {:.2} {:.2}",
            path[0].0.x,
            path[0].0.y,
            path[0].1.x,
            path[0].1.y,
            path[1].0.x,
            path[1].0.y,
            path[1].1.x,
            path[1].1.y
        );
        for p in &path[2..] {
            let _ = write!(d, " S {:.2} {:.2}, {:.2} {:.2}", p.0.x, p.0.y, p.1.x, p.1.y);
        }
        let edge = properties
            .and_then(|p| p.parse::<usize>().ok())
            .and_then(|i| self.edges.get(i).cloned());
        let (title, kind) = edge.unwrap_or_default();
        let start = if head.0 {
            " marker-start=\"url(#arrow-start)\""
        } else {
            ""
        };
        let end = if head.1 {
            " marker-end=\"url(#arrow-end)\""
        } else {
            ""
        };
        let _ = write!(
            self.out,
            "<g class=\"edge\" data-type=\"{}\">\n<title>{}</title>\n<path d=\"{d}\" fill=\"none\" stroke=\"{EDGE_COLOR}\"{start}{end}/>\n</g>\n",
            escape(&kind),
            escape(&title)
        );
    }

    fn create_clip(&mut self, _xy: Point, _size: Point, _rounded_px: usize) -> ClipHandle {
        0
    }
}

/// Graphviz's normal arrowhead, at either end of an edge
fn markers() -> String {
    let marker = |id: &str, points: &str| {
        format!("<marker id=\"{id}\" markerWidth=\"10\" markerHeight=\"7\" refX=\"{}\" refY=\"3.5\" orient=\"auto\" markerUnits=\"userSpaceOnUse\">\n<polygon points=\"{points}\" fill=\"{EDGE_COLOR}\" stroke=\"{EDGE_COLOR}\"/>\n</marker>\n", if id.ends_with("end") { 10 } else { 0 })
    };
    marker("arrow-end", "0 0, 10 3.5, 0 7") + &marker("arrow-start", "10 0, 10 7, 0 3.5")
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &[&str], edges: &[(&str, &str)]) -> Subgraph {
        Subgraph {
            label: None,
            nodes: nodes.iter().map(|s| s.to_string()).collect(),
            edges: edges
                .iter()
                .map(|(s, t)| (s.to_string(), t.to_string(), "prod".to_string()))
                .collect(),
        }
    }

    #[test]
    fn svg_has_every_node_and_edge() {
        let g = graph(
            &["s/a", "s/b", "s/c"],
            &[("s/a", "s/b"), ("s/b", "s/c"), ("s/a", "s/c")],
        );
        let svg = render_svg(&[g], &HashSet::from(["s/a".to_string()]));
        for id in ["s/a", "s/b", "s/c"] {
            assert!(svg.contains(&format!("<title>{id}</title>")), "{svg}");
        }
        assert_eq!(svg.matches("<g class=\"edge\"").count(), 3, "{svg}");
        assert!(svg.contains("<title>s/a-&gt;s/b</title>"), "{svg}");
        assert_eq!(svg.matches("fill=\"red\"").count(), 1, "{svg}");
    }

    #[test]
    fn implied_edges_are_the_ones_another_path_covers() {
        let e = |s: &str, t: &str| (s.to_string(), t.to_string(), "prod".to_string());
        // a -> c is implied by a -> b -> c; a cycle's edges imply nothing of each other
        let edges = vec![
            e("a", "b"),
            e("b", "c"),
            e("a", "c"),
            e("c", "d"),
            e("d", "c"),
        ];
        assert_eq!(implied_edges(&edges), HashSet::from([2]));
    }

    #[test]
    fn a_large_graph_draws_only_the_edges_no_other_path_implies() {
        // a chain over 30 nodes with every forward edge: 435 edges, 29 of them not implied
        let nodes: Vec<String> = (0..30).map(|i| format!("s/n{i}")).collect();
        let mut edges = Vec::new();
        for i in 0..30 {
            for j in i + 1..30 {
                edges.push((nodes[i].clone(), nodes[j].clone(), "prod".to_string()));
            }
        }
        let g = Subgraph {
            label: None,
            nodes: nodes.clone(),
            edges,
        };
        let svg = render_svg(&[g], &HashSet::new());
        assert_eq!(svg.matches("<g class=\"edge\"").count(), 29, "{svg}");
        assert!(svg.contains("<title>s/n0-&gt;s/n1</title>"), "{svg}");
    }

    #[test]
    fn finds_cycles() {
        let nodes: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let e = |s: &str, t: &str| (s.to_string(), t.to_string(), "prod".to_string());
        let edges = vec![e("a", "b"), e("b", "a"), e("b", "c"), e("c", "d")];
        assert_eq!(
            cycles(&nodes, &edges),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn a_cyclic_graph_lays_out_and_rasterizes() {
        let g = graph(&["a", "b"], &[("a", "b"), ("b", "a")]);
        let svg = render_svg(
            &[Subgraph {
                label: Some("Cycle #1".into()),
                ..g
            }],
            &HashSet::new(),
        );
        assert!(svg.contains("Cycle #1"), "{svg}");
        let png = render_png(&svg).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }
}
