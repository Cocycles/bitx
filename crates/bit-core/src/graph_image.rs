//! `bit graph`'s image: the component graph laid out natively (layout-rs, a pure-Rust take on Graphviz's `dot`
//! layout) and drawn as an SVG: a header with the counts and a legend (dependency kinds, scopes), one card per
//! component (its name, its scope and version under it, a stripe in its scope's color), curved edges (dev dashed,
//! peer dotted), the components asked about and the edges out of them highlighted, and with `--cycles` one
//! "Cycle #n" panel per cycle. Light, and dark where the viewer prefers it (`prefers-color-scheme`); hovering a card
//! or an edge in a browser highlights it, and its `<title>` (the id, `source->target`) is the tooltip. A PNG is the
//! SVG rasterized (the light look).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use layout::core::base::Orientation;
use layout::core::color::Color;
use layout::core::format::{ClipHandle, RenderBackend};
use layout::core::geometry::Point;
use layout::core::style::StyleAttr;
use layout::std_shapes::shapes::{Arrow, Element, LineEndKind, ShapeKind};
use layout::topo::layout::VisualGraph;

use crate::hash::is_hash;
use crate::models::ComponentId;

/// above this many edges, a graph is drawn without the edges other paths imply
const LARGE_GRAPH_EDGES: usize = 200;
/// above this many drawn edges, the edges are drawn lighter so the cards stay readable
const DENSE_EDGES: usize = 150;
/// how far apart edges between the same two components are drawn
const PARALLEL_EDGE_GAP: f64 = 18.;

/// the page's margin, and the space between cycle panels
const PAGE: f64 = 32.;
const PANEL_GAP: f64 = 28.;
/// inside a cycle panel: around the graph, and above it for the label
const PANEL_PAD: f64 = 20.;
const PANEL_LABEL: f64 = 30.;
/// the header (title, counts) and the legend's rows under it; the font sizes are STYLE's, here for measuring
const TITLE_SIZE: f64 = 18.;
const SUBTITLE_SIZE: f64 = 12.5;
const LEGEND_SIZE: f64 = 12.;
const LEGEND_ROW: f64 = 22.;
/// the header and the legend wrap at the graph's width, or this when the graph is narrower
const MIN_CONTENT_WIDTH: f64 = 560.;
/// a card: its height, the name's and the scope line's font sizes, the text's left inset (after the scope stripe)
/// and right padding
const CARD_HEIGHT: f64 = 50.;
const CARD_MIN_WIDTH: f64 = 120.;
const NAME_SIZE: f64 = 13.;
const SCOPE_SIZE: f64 = 11.;
const VERSION_SIZE: f64 = 10.5;
const CARD_INSET: f64 = 22.;
const CARD_PAD: f64 = 16.;

/// The page's look: light, and the same classes again for a dark preference. (Colors live here rather than in
/// attributes so the dark override wins.)
const STYLE: &str = "
text{font-family:Inter, ui-sans-serif, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Helvetica, Arial, sans-serif}
.bg{fill:#f8fafc}
.grid{fill:#dbe2ea}
.title{fill:#0f172a;font-size:18px;font-weight:600;letter-spacing:-0.01em}
.subtitle{fill:#64748b;font-size:12.5px}
.legend{fill:#475569;font-size:12px}
.card{fill:#ffffff;stroke:#e2e8f0;stroke-width:1}
.shadow{fill:#0f172a;fill-opacity:0.06}
.name{fill:#0f172a;font-size:13px;font-weight:600}
.scope{fill:#64748b;font-size:11px}
.version{fill:#94a3b8;font-family:ui-monospace, SFMono-Regular, Menlo, Consolas, 'Liberation Mono', monospace;font-size:10.5px}
.edge path,.key{fill:none;stroke:#94a3b8;stroke-width:1.4;stroke-linecap:round}
.arrow{fill:#94a3b8}
.dev path,.key.dev{stroke-dasharray:5 4}
.peer path,.key.peer{stroke-dasharray:0.5 4}
.edge.hot path,.key.hot{stroke:#e11d48;stroke-width:1.8}
.arrow.hot,.swatch.hot{fill:#e11d48}
.node.marked .card{fill:#fff1f2;stroke:#e11d48;stroke-width:2}
.panel{fill:#fff5f6;stroke:#fecdd3;stroke-width:1}
.panel-label{fill:#be123c;font-size:12px;font-weight:600;letter-spacing:0.04em}
.dense .edge path{stroke-width:1;stroke-opacity:0.6}
.dense .edge.hot path{stroke-opacity:1}
.node:hover .card{stroke:#6366f1;stroke-width:2}
.edge:hover path{stroke:#6366f1;stroke-width:2.4;stroke-opacity:1}
@media (prefers-color-scheme: dark){
.bg{fill:#0b0f19}
.grid{fill:#1c2333}
.title{fill:#f1f5f9}
.subtitle{fill:#8b98ad}
.legend{fill:#a3b0c2}
.card{fill:#131a29;stroke:#273146}
.shadow{fill:#000000;fill-opacity:0.3}
.name{fill:#e2e8f0}
.scope{fill:#8b98ad}
.version{fill:#5d6a80}
.edge path,.key{stroke:#4f5d77}
.arrow{fill:#4f5d77}
.edge.hot path,.key.hot{stroke:#fb7185}
.arrow.hot,.swatch.hot{fill:#fb7185}
.node.marked .card{fill:#2a1320;stroke:#fb7185}
.panel{fill:#160f17;stroke:#4c1d2b}
.panel-label{fill:#fda4af}
.node:hover .card{stroke:#818cf8}
.edge:hover path{stroke:#818cf8}
}
";

/// One graph to draw: its nodes (component ids), edges (`source`, `target`, dependency type) and, in a cycles
/// image, its cluster's label.
#[derive(Default)]
pub struct Subgraph {
    pub label: Option<String>,
    pub nodes: Vec<String>,
    pub edges: Vec<(String, String, String)>,
}

/// The SVG of `graphs` side by side, `marked` highlighted: one graph is the whole image, or with `cycles` each graph
/// is a cycle's panel (with its label) and every edge is highlighted.
pub fn render_svg(graphs: &[Subgraph], marked: &HashSet<String>, cycles: bool) -> String {
    let graphs: Vec<&Subgraph> = graphs.iter().filter(|g| !g.nodes.is_empty()).collect();
    let labels: Vec<Vec<Label>> = graphs.iter().map(|g| g.nodes.iter().map(|n| Label::of(n)).collect()).collect();
    let scopes: BTreeSet<&str> = labels.iter().flatten().map(|l| l.scope.as_str()).collect();
    let colors: HashMap<&str, String> = scopes.iter().enumerate().map(|(i, s)| (*s, scope_color(i))).collect();

    // each graph laid out, then placed: one graph as is, cycles as panels side by side
    let laid: Vec<Laid> = graphs.iter().zip(&labels).map(|(g, l)| lay_out(g, l)).collect();
    let pad = if cycles { PANEL_PAD } else { 0. };
    let top = if cycles { PANEL_LABEL } else { 0. };
    let sizes: Vec<(f64, f64)> = laid.iter().map(|l| (l.width() + 2. * pad, l.height() + top + 2. * pad)).collect();
    let content_w = sizes.iter().map(|s| s.0).sum::<f64>() + PANEL_GAP * sizes.len().saturating_sub(1) as f64;
    let content_h = sizes.iter().map(|s| s.1).fold(0., f64::max);
    let inner_w = content_w.max(MIN_CONTENT_WIDTH);

    // the header: a title, the counts, and the legend flowed in rows across the width
    let mut header = String::new();
    let mut y = PAGE + TITLE_SIZE;
    let title = if cycles { "Dependency cycles" } else { "Component graph" };
    let _ = writeln!(header, "<text class=\"title\" x=\"{PAGE}\" y=\"{y:.1}\">{title}</text>");
    y += SUBTITLE_SIZE + 10.;
    let _ = writeln!(header, "<text class=\"subtitle\" x=\"{PAGE}\" y=\"{y:.1}\">{}</text>", escape(&summary(&graphs, &laid, scopes.len(), cycles)));
    let mut legend = Legend::new(PAGE, y + 14., inner_w);
    let kinds: BTreeSet<&str> = laid.iter().zip(&graphs).flat_map(|(l, g)| l.edges.iter().map(|(i, _, _)| g.edges[*i].2.as_str())).collect();
    for (kind, text) in [("prod", "dependency"), ("dev", "dev dependency"), ("peer", "peer dependency")] {
        if kinds.contains(kind) {
            legend.item(text, |x, y| format!("<line class=\"key {kind}{}\" x1=\"{x:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\"/>", if cycles { " hot" } else { "" }, x + 22.), 30.);
        }
    }
    if graphs.iter().any(|g| g.nodes.iter().any(|n| marked.contains(n))) {
        legend.item("selected", |x, y| format!("<rect class=\"swatch hot\" x=\"{x:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" rx=\"3\"/>", y - 5.), 18.);
    }
    if scopes.len() > 1 || !kinds.is_empty() {
        legend.row();
        for s in &scopes {
            let color = &colors[s];
            let text = if s.is_empty() { "(no scope)" } else { s };
            legend.item(text, |x, y| format!("<circle cx=\"{:.1}\" cy=\"{y:.1}\" r=\"4\" fill=\"{color}\"/>", x + 4.), 16.);
        }
    }
    header.push_str(&legend.out);
    let header_h = legend.bottom() + 20.;

    // the graphs, centered under the header
    let width = (inner_w + 2. * PAGE).ceil();
    let height = (header_h + content_h + PAGE).ceil();
    let mut body = String::new();
    let mut x = PAGE + (inner_w - content_w) / 2.;
    for (i, ((g, l), &(w, h))) in graphs.iter().zip(&laid).zip(&sizes).enumerate() {
        if let Some(label) = &g.label {
            let _ = write!(
                body,
                "<g class=\"cluster\">\n<title>{0}</title>\n<rect class=\"panel\" x=\"{x:.1}\" y=\"{header_h:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"16\"/>\n<text class=\"panel-label\" x=\"{1:.1}\" y=\"{2:.1}\">{0}</text>\n</g>\n",
                escape(label),
                x + PANEL_PAD,
                header_h + PANEL_PAD + 8.
            );
        }
        let _ = writeln!(body, "<g id=\"graph{}\" transform=\"translate({:.1} {:.1})\">", i + 1, x + pad - l.min.x, header_h + top + pad - l.min.y);
        draw(&mut body, g, &labels[i], l, marked, &colors, cycles);
        body.push_str("</g>\n");
        x += w + PANEL_GAP;
    }

    let mut svg = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n");
    let dense = if laid.iter().map(|l| l.edges.len()).sum::<usize>() > DENSE_EDGES { " class=\"dense\"" } else { "" };
    let _ = writeln!(svg, "<svg{dense} width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" xmlns=\"http://www.w3.org/2000/svg\">");
    let _ = writeln!(svg, "<style>{}</style>", STYLE);
    let _ = writeln!(svg, "<defs>\n{}</defs>", defs());
    svg.push_str("<rect class=\"bg\" width=\"100%\" height=\"100%\"/>\n<rect width=\"100%\" height=\"100%\" fill=\"url(#grid)\"/>\n");
    svg.push_str(&header);
    svg.push_str(&body);
    svg.push_str("</svg>\n");
    svg
}

/// The header's second line: what the image shows.
fn summary(graphs: &[&Subgraph], laid: &[Laid], scopes: usize, cycles: bool) -> String {
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let nodes: HashSet<&String> = graphs.iter().flat_map(|g| g.nodes.iter()).collect();
    let edges: usize = graphs.iter().map(|g| g.edges.len()).sum();
    let drawn: usize = laid.iter().map(|l| l.edges.len()).sum();
    if cycles {
        return if graphs.is_empty() { "No dependency cycles".to_string() } else { format!("{} · {}", plural(graphs.len(), "cycle", "cycles"), plural(nodes.len(), "component", "components")) };
    }
    if graphs.is_empty() {
        return "No components".to_string();
    }
    let mut parts = vec![plural(nodes.len(), "component", "components"), plural(edges, "dependency", "dependencies")];
    if scopes > 1 {
        parts.push(plural(scopes, "scope", "scopes"));
    }
    if drawn < edges {
        parts.push(format!("{} implied by longer paths not drawn", edges - drawn));
    }
    parts.join(" · ")
}

/// A scope's color, distinct from its neighbors' (golden-angle hues from blue), readable on light and dark, never
/// the red that marks what's selected.
fn scope_color(i: usize) -> String {
    let hue = (0..).map(|k| (215. + k as f64 * 137.508) % 360.).filter(|h| (25. ..=330.).contains(h)).nth(i).expect("an endless sequence");
    format!("hsl({hue:.0}, 68%, 56%)")
}

/// A path moved by `shift`: its inner points the full way, its ends (on the cards' edges) only partly, so they stay
/// on the cards.
fn bowed(path: &[(Point, Point)], shift: Point) -> Vec<(Point, Point)> {
    let (ends, last) = (shift.scale(0.6), path.len() - 1);
    path.iter().enumerate().map(|(k, (a, b))| (a.add(if k == 0 { ends } else { shift }), b.add(if k == last { ends } else { shift }))).collect()
}

/// How far to move each drawn edge sideways: edges between the same two components (a cycle's two directions, two
/// kinds of dependency) would share one line, so each of them gets its own lane, across the line between the two.
fn parallel_shifts(g: &Subgraph, l: &Laid) -> Vec<Point> {
    let index: HashMap<&str, usize> = g.nodes.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let center = |id: &str| index.get(id).and_then(|&i| l.cards[i]).map(|(xy, size)| xy.add(size.scale(0.5)));
    let mut pairs: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (k, (i, _, _)) in l.edges.iter().enumerate() {
        let (s, t, _) = &g.edges[*i];
        pairs.entry(if s <= t { (s.as_str(), t.as_str()) } else { (t.as_str(), s.as_str()) }).or_default().push(k);
    }
    let mut shifts = vec![Point::zero(); l.edges.len()];
    for ((a, b), group) in pairs.iter().filter(|(_, group)| group.len() > 1) {
        let (Some(a), Some(b)) = (center(a), center(b)) else { continue };
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let len = (dx * dx + dy * dy).sqrt().max(1.);
        let normal = Point::new(-dy / len, dx / len);
        for (j, &k) in group.iter().enumerate() {
            shifts[k] = normal.scale((j as f64 - (group.len() - 1) as f64 / 2.) * PARALLEL_EDGE_GAP);
        }
    }
    shifts
}

/// The legend: items (a key drawn by the caller, then a text) flowed left to right, wrapping at `width`.
struct Legend {
    out: String,
    left: f64,
    right: f64,
    x: f64,
    y: f64,
}

impl Legend {
    fn new(left: f64, y: f64, width: f64) -> Self {
        Legend { out: String::new(), left, right: left + width, x: left, y: y + LEGEND_ROW / 2. }
    }

    fn item(&mut self, text: &str, key: impl Fn(f64, f64) -> String, key_w: f64) {
        let w = key_w + text_width(text, LEGEND_SIZE, false);
        if self.x > self.left && self.x + w > self.right {
            self.x = self.left;
            self.y += LEGEND_ROW;
        }
        let _ = writeln!(self.out, "{}\n<text class=\"legend\" x=\"{:.1}\" y=\"{:.1}\">{}</text>", key(self.x, self.y), self.x + key_w, self.y + 4., escape(text));
        self.x += w + 20.;
    }

    /// the next items on a new row
    fn row(&mut self) {
        if self.x > self.left {
            self.x = self.left;
            self.y += LEGEND_ROW;
        }
    }

    /// below the last row (or the line above, when there are no items)
    fn bottom(&self) -> f64 {
        if self.out.is_empty() { self.y - LEGEND_ROW / 2. } else { self.y + LEGEND_ROW / 2. }
    }
}

/// A component id as a card shows it: the name on top, the scope and version (`@1.2.3`) under it.
struct Label {
    scope: String,
    name: String,
    version: Option<String>,
}

impl Label {
    fn of(id: &str) -> Label {
        // (a graph's ids are full ones: the scope is there, dotted or not)
        let (id, version) = ComponentId::parse_scoped(id);
        // a snap's hash, shortened as git shows a commit
        let version = version.map(|v| format!("@{}", if is_hash(&v) { &v[..7] } else { &v }));
        Label { scope: id.scope, name: id.name, version }
    }

    /// the card's size: wide enough for the longer of its two lines (the version in a monospace font)
    fn card_size(&self) -> Point {
        let name = text_width(&self.name, NAME_SIZE, true);
        let scope = text_width(&self.scope, SCOPE_SIZE, false) + self.version.as_ref().map_or(0., |v| 4. + v.chars().count() as f64 * VERSION_SIZE * 0.6);
        Point::new((name.max(scope) + CARD_INSET + CARD_PAD).max(CARD_MIN_WIDTH).ceil(), CARD_HEIGHT)
    }
}

/// About how wide a text renders in a proportional sans-serif (the cards are sized before any font is known).
fn text_width(s: &str, size: f64, bold: bool) -> f64 {
    let em: f64 = s
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | 'I' => 0.28,
            'f' | 't' | 'r' | '-' | '/' | '(' | ')' | ' ' => 0.38,
            'm' | 'w' | 'M' | 'W' | '@' => 0.88,
            c if c.is_ascii_uppercase() => 0.68,
            _ => 0.57,
        })
        .sum();
    em * size * if bold { 1.06 } else { 1. }
}

/// The edges' arrowheads (muted, and highlighted) and the page's dot grid.
fn defs() -> String {
    let arrow = |id: &str, class: &str| {
        format!("<marker id=\"{id}\" viewBox=\"0 0 10 10\" refX=\"9.5\" refY=\"5\" markerWidth=\"9\" markerHeight=\"9\" orient=\"auto-start-reverse\" markerUnits=\"userSpaceOnUse\">\n<path class=\"{class}\" d=\"M 0 1 L 10 5 L 0 9 L 2.5 5 Z\"/>\n</marker>\n")
    };
    arrow("arrow", "arrow") + &arrow("arrow-hot", "arrow hot")
        + "<pattern id=\"grid\" width=\"24\" height=\"24\" patternUnits=\"userSpaceOnUse\">\n<circle class=\"grid\" cx=\"2\" cy=\"2\" r=\"1\"/>\n</pattern>\n"
}

/// One laid-out graph's edges and cards (`labels` by node), in its own coordinates (`min` is its top-left corner).
fn draw(out: &mut String, g: &Subgraph, labels: &[Label], l: &Laid, marked: &HashSet<String>, colors: &HashMap<&str, String>, cycles: bool) {
    // edges under the cards; an edge layout-rs reversed to break a cycle has its head at the path's start
    for ((i, path, head), shift) in l.edges.iter().zip(parallel_shifts(g, l)) {
        let (s, t, kind) = &g.edges[*i];
        let hot = cycles || marked.contains(s);
        let bent;
        let path: &[(Point, Point)] = if shift.x == 0. && shift.y == 0. {
            path
        } else {
            bent = bowed(path, shift);
            &bent
        };
        let mut d = format!("M {:.1} {:.1} C {:.1} {:.1}, {:.1} {:.1}, {:.1} {:.1}", path[0].0.x, path[0].0.y, path[0].1.x, path[0].1.y, path[1].0.x, path[1].0.y, path[1].1.x, path[1].1.y);
        for p in &path[2..] {
            let _ = write!(d, " S {:.1} {:.1}, {:.1} {:.1}", p.0.x, p.0.y, p.1.x, p.1.y);
        }
        let marker = if hot { "arrow-hot" } else { "arrow" };
        let kind_class = if matches!(kind.as_str(), "dev" | "peer") { format!(" {kind}") } else { String::new() };
        let _ = write!(
            out,
            "<g class=\"edge{kind_class}{}\" data-type=\"{}\">\n<title>{}</title>\n<path d=\"{d}\"{}{}/>\n</g>\n",
            if hot { " hot" } else { "" },
            escape(kind),
            escape(&format!("{s}->{t}")),
            if head.0 { format!(" marker-start=\"url(#{marker})\"") } else { String::new() },
            if head.1 { format!(" marker-end=\"url(#{marker})\"") } else { String::new() },
        );
    }
    for ((id, label), card) in g.nodes.iter().zip(labels).zip(&l.cards) {
        let Some((xy, size)) = card else { continue };
        let (x, y) = (xy.x, xy.y);
        let _ = write!(
            out,
            "<g class=\"node{}\">\n<title>{}</title>\n<rect class=\"shadow\" x=\"{x:.1}\" y=\"{:.1}\" width=\"{3:.1}\" height=\"{4:.1}\" rx=\"10\"/>\n<rect class=\"card\" x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"10\"/>\n<rect x=\"{:.1}\" y=\"{:.1}\" width=\"4\" height=\"{:.1}\" rx=\"2\" fill=\"{}\"/>\n<text class=\"name\" x=\"{:.1}\" y=\"{:.1}\">{}</text>\n<text class=\"scope\" x=\"{:.1}\" y=\"{:.1}\">{}",
            if marked.contains(id) { " marked" } else { "" },
            escape(id),
            y + 1.5,
            size.x,
            size.y,
            x + 9.,
            y + 11.,
            size.y - 22.,
            colors[label.scope.as_str()],
            x + CARD_INSET,
            y + 21.5,
            escape(&label.name),
            x + CARD_INSET,
            y + 37.,
            escape(&label.scope)
        );
        if let Some(v) = &label.version {
            let _ = write!(out, "<tspan class=\"version\" dx=\"4\">{}</tspan>", escape(v));
        }
        out.push_str("</text>\n</g>\n");
    }
}

/// The SVG rasterized (system fonts for the labels), as PNG bytes.
pub fn render_png(svg: &str) -> anyhow::Result<Vec<u8>> {
    let mut options = resvg::usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = resvg::usvg::Tree::from_str(svg, &options)?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height()).ok_or_else(|| anyhow::anyhow!("the graph is too large for a PNG ({}x{})", size.width(), size.height()))?;
    resvg::render(&tree, resvg::tiny_skia::Transform::default(), &mut pixmap.as_mut());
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
    let index: HashMap<&str, usize> = nodes.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (s, t, _) in edges {
        if let (Some(&s), Some(&t)) = (index.get(s.as_str()), index.get(t.as_str())) {
            succ[s].push(t);
        }
    }
    let mut out: Vec<Vec<String>> = tarjan(&succ).into_iter().filter(|c| c.len() > 1).map(|c| c.iter().map(|&i| nodes[i].clone()).collect::<BTreeSet<_>>().into_iter().collect()).collect();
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

/// A drawn edge: its index in the graph's edges, its path, and its arrowheads (at the start, at the end).
type EdgePath = (usize, Vec<(Point, Point)>, (bool, bool));

/// One graph laid out top to bottom: each node's card (top-left corner and size, by the node's index) and each
/// drawn edge's path (by the edge's index), with the drawing's bounds. It's layout-rs's RenderBackend: it records
/// where layout-rs put things, a node's box (tagged `n<index>`) and an edge's path (tagged `e<index>`), and the SVG
/// is drawn from that (`draw`).
struct Laid {
    cards: Vec<Option<(Point, Point)>>,
    edges: Vec<EdgePath>,
    min: Point,
    max: Point,
}

impl Laid {
    fn width(&self) -> f64 {
        self.max.x - self.min.x
    }

    fn height(&self) -> f64 {
        self.max.y - self.min.y
    }
}

fn lay_out(g: &Subgraph, labels: &[Label]) -> Laid {
    let dir = Orientation::TopToBottom;
    let mut vg = VisualGraph::new(dir);
    // layout-rs re-verifies the whole DAG after every edge it adds (a debug check): cubic in the edges, minutes for a
    // large workspace's dependency graph
    vg.dag.set_validate(false);
    let look = StyleAttr::new(Color::fast("black"), 1, None, 0, 13);
    let handles: HashMap<&str, _> = g
        .nodes
        .iter()
        .zip(labels)
        .enumerate()
        .map(|(i, (id, label))| (id.as_str(), vg.add_node(Element::create_with_properties(ShapeKind::Box(String::new()), look.clone(), dir, label.card_size(), format!("n{i}")))))
        .collect();
    // a large graph draws only the edges no other path implies (each dependency still shows, as a path): every edge
    // of a dense dependency graph makes the layout run for minutes (bit's own workspace) and draws a hairball
    let implied = if g.edges.len() > LARGE_GRAPH_EDGES { implied_edges(&g.edges) } else { HashSet::new() };
    for (i, (s, t, _)) in g.edges.iter().enumerate() {
        if implied.contains(&i) {
            continue;
        }
        let (Some(&from), Some(&to)) = (handles.get(s.as_str()), handles.get(t.as_str())) else { continue };
        let arrow = Arrow::with_properties(LineEndKind::None, LineEndKind::Arrow, layout::core::style::LineStyleKind::Normal, "", &look, format!("e{i}"), &None, &None);
        vg.add_edge(arrow, from, to);
    }
    let mut laid = Laid { cards: vec![None; g.nodes.len()], edges: Vec::new(), min: Point::zero(), max: Point::zero() };
    vg.do_it(false, false, false, &mut laid);
    let points = laid.cards.iter().flatten().flat_map(|(xy, size)| [*xy, xy.add(*size)]).chain(laid.edges.iter().flat_map(|(_, p, _)| p.iter().flat_map(|s| [s.0, s.1])));
    let (mut min, mut max) = (Point::new(f64::MAX, f64::MAX), Point::new(f64::MIN, f64::MIN));
    for p in points {
        min = Point::new(min.x.min(p.x), min.y.min(p.y));
        max = Point::new(max.x.max(p.x), max.y.max(p.y));
    }
    if min.x <= max.x {
        (laid.min, laid.max) = (min, max);
    }
    laid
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
        let mut stack: Vec<&str> = succ.get(s.as_str()).into_iter().flatten().copied().filter(|n| *n != t.as_str()).collect();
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

fn tagged(properties: &Option<String>, tag: char) -> Option<usize> {
    properties.as_deref()?.strip_prefix(tag)?.parse().ok()
}

impl RenderBackend for Laid {
    fn draw_rect(&mut self, xy: Point, size: Point, _look: &StyleAttr, properties: Option<String>, _clip: Option<ClipHandle>) {
        if let Some(card) = tagged(&properties, 'n').and_then(|i| self.cards.get_mut(i)) {
            *card = Some((xy, size));
        }
    }

    fn draw_line(&mut self, _start: Point, _stop: Point, _look: &StyleAttr, _properties: Option<String>) {}

    fn draw_circle(&mut self, _xy: Point, _size: Point, _look: &StyleAttr, _properties: Option<String>) {}

    fn draw_text(&mut self, _xy: Point, _text: &str, _look: &StyleAttr) {}

    fn draw_arrow(&mut self, path: &[(Point, Point)], _dashed: bool, head: (bool, bool), _look: &StyleAttr, properties: Option<String>, _text: &str) {
        if path.len() < 2 {
            return;
        }
        if let Some(i) = tagged(&properties, 'e') {
            self.edges.push((i, path.to_vec(), head));
        }
    }

    fn create_clip(&mut self, _xy: Point, _size: Point, _rounded_px: usize) -> ClipHandle {
        0
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &[&str], edges: &[(&str, &str)]) -> Subgraph {
        Subgraph { label: None, nodes: nodes.iter().map(|s| s.to_string()).collect(), edges: edges.iter().map(|(s, t)| (s.to_string(), t.to_string(), "prod".to_string())).collect() }
    }

    #[test]
    fn svg_has_every_node_and_edge() {
        let g = graph(&["s/a", "s/b", "s/c"], &[("s/a", "s/b"), ("s/b", "s/c"), ("s/a", "s/c")]);
        let svg = render_svg(&[g], &HashSet::from(["s/a".to_string()]), false);
        for id in ["s/a", "s/b", "s/c"] {
            assert!(svg.contains(&format!("<title>{id}</title>")), "{svg}");
        }
        assert_eq!(svg.matches("<g class=\"edge").count(), 3, "{svg}");
        assert!(svg.contains("<title>s/a-&gt;s/b</title>"), "{svg}");
        assert_eq!(svg.matches("<g class=\"node marked\">").count(), 1, "{svg}");
        assert!(svg.contains("<g class=\"node marked\">\n<title>s/a</title>"), "{svg}");
        // the card shows the name, the scope under it
        assert!(svg.contains(">a</text>") && svg.contains(">s</text>"), "{svg}");
        // the edge out of the marked component is highlighted, the rest are not
        assert_eq!(svg.matches("<g class=\"edge hot\"").count(), 2, "{svg}");
    }

    #[test]
    fn a_card_shows_the_name_scope_and_version() {
        let l = Label::of("org.scope/ui/button@1.2.3");
        assert_eq!((l.scope.as_str(), l.name.as_str(), l.version.as_deref()), ("org.scope", "ui/button", Some("@1.2.3")));
        let snap = Label::of(&format!("org.scope/a@{}", "a".repeat(40)));
        assert_eq!(snap.version.as_deref(), Some("@aaaaaaa"));
        let svg = render_svg(&[graph(&["org.scope/ui/button@1.2.3"], &[])], &HashSet::new(), false);
        assert!(svg.contains(">ui/button</text>") && svg.contains(">org.scope<tspan class=\"version\" dx=\"4\">@1.2.3</tspan>"), "{svg}");
    }

    #[test]
    fn dev_and_peer_edges_are_styled_by_kind() {
        let mut g = graph(&["s/a", "s/b", "s/c"], &[]);
        g.edges = vec![("s/a".into(), "s/b".into(), "dev".into()), ("s/a".into(), "s/c".into(), "peer".into())];
        let svg = render_svg(&[g], &HashSet::new(), false);
        assert!(svg.contains("<g class=\"edge dev\" data-type=\"dev\">") && svg.contains("<g class=\"edge peer\" data-type=\"peer\">"), "{svg}");
        assert!(svg.contains(">dev dependency</text>") && svg.contains(">peer dependency</text>") && !svg.contains(">dependency</text>"), "{svg}");
    }

    #[test]
    fn a_cycle_draws_both_edges_apart_each_with_its_head() {
        let g = graph(&["s/a", "s/b"], &[("s/a", "s/b"), ("s/b", "s/a")]);
        let svg = render_svg(&[Subgraph { label: Some("Cycle #1".into()), ..g }], &HashSet::new(), true);
        let paths: Vec<&str> = svg.split("<path d=\"").skip(1).filter(|p| p.starts_with('M')).map(|p| p.split('"').next().unwrap()).collect();
        assert_eq!(paths.len(), 2, "{svg}");
        assert_ne!(paths[0], paths[1], "{svg}");
        // the edge layout-rs reversed to lay the cycle out keeps its arrowhead on its real target
        assert_eq!(svg.matches("marker-end=\"url(#arrow-hot)\"").count() + svg.matches("marker-start=\"url(#arrow-hot)\"").count(), 2, "{svg}");
        assert_eq!(svg.matches("marker-start=").count(), 1, "{svg}");
    }

    #[test]
    fn no_cycles_is_said_so() {
        let svg = render_svg(&[], &HashSet::new(), true);
        assert!(svg.contains("No dependency cycles") && !svg.contains("class=\"node"), "{svg}");
    }

    #[test]
    fn implied_edges_are_the_ones_another_path_covers() {
        let e = |s: &str, t: &str| (s.to_string(), t.to_string(), "prod".to_string());
        // a -> c is implied by a -> b -> c; a cycle's edges imply nothing of each other
        let edges = vec![e("a", "b"), e("b", "c"), e("a", "c"), e("c", "d"), e("d", "c")];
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
        let g = Subgraph { label: None, nodes: nodes.clone(), edges };
        let svg = render_svg(&[g], &HashSet::new(), false);
        assert_eq!(svg.matches("<g class=\"edge\"").count(), 29, "{svg}");
        assert!(svg.contains("<title>s/n0-&gt;s/n1</title>"), "{svg}");
    }

    #[test]
    fn finds_cycles() {
        let nodes: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let e = |s: &str, t: &str| (s.to_string(), t.to_string(), "prod".to_string());
        let edges = vec![e("a", "b"), e("b", "a"), e("b", "c"), e("c", "d")];
        assert_eq!(cycles(&nodes, &edges), vec![vec!["a".to_string(), "b".to_string()]]);
    }

    #[test]
    fn a_cyclic_graph_lays_out_and_rasterizes() {
        let g = graph(&["a", "b"], &[("a", "b"), ("b", "a")]);
        let svg = render_svg(&[Subgraph { label: Some("Cycle #1".into()), ..g }], &HashSet::new(), true);
        assert!(svg.contains("Cycle #1"), "{svg}");
        let png = render_png(&svg).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }
}
