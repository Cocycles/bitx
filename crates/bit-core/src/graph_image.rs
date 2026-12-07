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

/// above this many edges, a graph is drawn without the edges other paths imply
const LARGE_GRAPH_EDGES: usize = 200;

/// the page's margin, and the space between cycle panels
const PAGE: f64 = 32.;
const PANEL_GAP: f64 = 28.;
/// inside a cycle panel: around the graph, and above it for the label
const PANEL_PAD: f64 = 20.;
const PANEL_LABEL: f64 = 30.;
/// the header (title, counts) and the legend's rows under it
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
const CARD_INSET: f64 = 22.;
const CARD_PAD: f64 = 16.;

const FONT: &str = "Inter, ui-sans-serif, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Helvetica, Arial, sans-serif";
const MONO: &str = "ui-monospace, SFMono-Regular, Menlo, Consolas, 'Liberation Mono', monospace";

/// The page's look: light, and the same classes again for a dark preference. (Colors live here rather than in
/// attributes so the dark override wins.)
const STYLE: &str = "
text{font-family:FONT}
.bg{fill:#f8fafc}
.grid{fill:#dbe2ea}
.title{fill:#0f172a;font-size:18px;font-weight:600;letter-spacing:-0.01em}
.subtitle{fill:#64748b;font-size:12.5px}
.legend{fill:#475569;font-size:12px}
.card{fill:#ffffff;stroke:#e2e8f0;stroke-width:1}
.name{fill:#0f172a;font-size:13px;font-weight:600}
.scope{fill:#64748b;font-size:11px}
.version{fill:#94a3b8;font-family:MONO;font-size:10.5px}
.edge path,.key{fill:none;stroke:#94a3b8;stroke-width:1.4;stroke-linecap:round}
.arrow{fill:#94a3b8}
.dev path,.key.dev{stroke-dasharray:5 4}
.peer path,.key.peer{stroke-dasharray:0.5 4}
.edge.hot path,.key.hot{stroke:#e11d48;stroke-width:1.8}
.arrow.hot,.swatch.hot{fill:#e11d48}
.node.marked .card{fill:#fff1f2;stroke:#e11d48;stroke-width:2}
.panel{fill:#fff5f6;stroke:#fecdd3;stroke-width:1}
.panel-label{fill:#be123c;font-size:12px;font-weight:600;letter-spacing:0.04em}
.dense .edge path{stroke-width:1;opacity:0.6}
.dense .edge.hot path{opacity:1}
.node:hover .card{stroke:#6366f1;stroke-width:2}
.edge:hover path{stroke:#6366f1;stroke-width:2.4;opacity:1}
@media (prefers-color-scheme: dark){
.bg{fill:#0b0f19}
.grid{fill:#1c2333}
.title{fill:#f1f5f9}
.subtitle{fill:#8b98ad}
.legend{fill:#a3b0c2}
.card{fill:#131a29;stroke:#273146}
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

/// The SVG of `graphs` side by side (one graph without a label is the whole image, labelled graphs are cycle
/// panels), `marked` highlighted.
pub fn render_svg(graphs: &[Subgraph], marked: &HashSet<String>) -> String {
    // (a cycles image passes one labelled graph per cycle, and none when there are no cycles)
    let cycles = graphs.is_empty() || graphs.iter().any(|g| g.label.is_some());
    let graphs: Vec<&Subgraph> = graphs.iter().filter(|g| !g.nodes.is_empty()).collect();
    let scopes: BTreeSet<String> = graphs.iter().flat_map(|g| g.nodes.iter()).map(|n| Label::of(n).scope).collect();
    let colors: HashMap<String, String> = scopes.iter().enumerate().map(|(i, s)| (s.clone(), scope_color(i))).collect();

    // each graph laid out, then placed: one graph as is, cycles as panels side by side
    let laid: Vec<Laid> = graphs.iter().map(|g| lay_out(g)).collect();
    let pad = if cycles { PANEL_PAD } else { 0. };
    let top = if cycles { PANEL_LABEL } else { 0. };
    let (mut content_w, mut content_h) = (0f64, 0f64);
    for l in &laid {
        content_w += if content_w > 0. { PANEL_GAP } else { 0. } + l.width() + 2. * pad;
        content_h = content_h.max(l.height() + top + 2. * pad);
    }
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
    if !marked.is_empty() && graphs.iter().any(|g| g.nodes.iter().any(|n| marked.contains(n))) {
        legend.item("selected", |x, y| format!("<rect class=\"swatch hot\" x=\"{x:.1}\" y=\"{:.1}\" width=\"10\" height=\"10\" rx=\"3\"/>", y - 5.), 18.);
    }
    if scopes.len() > 1 || !kinds.is_empty() {
        legend.row();
        for s in &scopes {
            let color = &colors[s];
            let text = if s.is_empty() { "(no scope)" } else { s.as_str() };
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
    for ((g, l), i) in graphs.iter().zip(&laid).zip(1..) {
        let (w, h) = (l.width() + 2. * pad, l.height() + top + 2. * pad);
        if let Some(label) = &g.label {
            let _ = write!(
                body,
                "<g class=\"cluster\">\n<title>{}</title>\n<rect class=\"panel\" x=\"{x:.1}\" y=\"{header_h:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"16\"/>\n<text class=\"panel-label\" x=\"{:.1}\" y=\"{:.1}\">{}</text>\n</g>\n",
                escape(label),
                x + PANEL_PAD,
                header_h + PANEL_PAD + 8.,
                escape(label)
            );
        }
        let _ = writeln!(body, "<g id=\"graph{i}\" transform=\"translate({:.1} {:.1})\">", x + pad - l.min.x, header_h + top + pad - l.min.y);
        draw(&mut body, g, l, marked, &colors, cycles);
        body.push_str("</g>\n");
        x += w + PANEL_GAP;
    }

    let mut svg = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n");
    // a dense graph's edges drawn lighter, so its cards stay readable
    let dense = if laid.iter().map(|l| l.edges.len()).sum::<usize>() > 150 { " class=\"dense\"" } else { "" };
    let _ = writeln!(svg, "<svg{dense} width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\" xmlns=\"http://www.w3.org/2000/svg\">");
    let _ = writeln!(svg, "<style>{}</style>", STYLE.replace("MONO", MONO).replace("FONT", FONT));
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
    let hue = (0..).map(|k| (215. + k as f64 * 137.508) % 360.).filter(|h| (25. ..=330.).contains(h)).nth(i).unwrap_or(215.);
    format!("hsl({hue:.0}, 68%, 56%)")
}

/// A path's inner points moved `by` to the right of its overall direction (its ends stay on the cards' edges,
/// shifted along them).
fn bowed(path: &[(Point, Point)], by: f64) -> Vec<(Point, Point)> {
    let (first, last) = (path[0].0, path[path.len() - 1].1);
    let (dx, dy) = (last.x - first.x, last.y - first.y);
    let len = (dx * dx + dy * dy).sqrt().max(1.);
    let normal = Point::new(-dy / len * by, dx / len * by);
    let n = path.len() - 1;
    path.iter()
        .enumerate()
        .map(|(k, (a, b))| {
            // the ends slide only a little along the card, the middle bows the full way
            let end = |is_end: bool| if is_end { normal.scale(0.6) } else { normal };
            (a.add(end(k == 0)), b.add(end(k == n)))
        })
        .collect()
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

/// A component id as a card shows it: the name on top, the scope and version under it.
struct Label {
    scope: String,
    name: String,
    version: Option<String>,
}

impl Label {
    fn of(id: &str) -> Label {
        let (base, version) = match id.rfind('@') {
            Some(i) if i > 0 => (&id[..i], Some(&id[i + 1..])),
            _ => (id, None),
        };
        let (scope, name) = base.split_once('/').unwrap_or(("", base));
        // a snap's hash, shortened as git shows a commit
        let version = version.map(|v| if v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit()) { v[..7].to_string() } else { v.to_string() });
        Label { scope: scope.to_string(), name: name.to_string(), version }
    }

    fn version_text(&self) -> Option<String> {
        self.version.as_ref().map(|v| format!("@{v}"))
    }

    /// the card's size: wide enough for the longer of its two lines
    fn card_size(&self) -> Point {
        let name = text_width(&self.name, NAME_SIZE, true);
        let scope = text_width(&self.scope, SCOPE_SIZE, false) + self.version_text().map_or(0., |v| 4. + v.chars().count() as f64 * 10.5 * 0.6);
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
        + "<filter id=\"shadow\" x=\"-20%\" y=\"-30%\" width=\"140%\" height=\"180%\">\n<feDropShadow dx=\"0\" dy=\"1.5\" stdDeviation=\"2\" flood-color=\"#0f172a\" flood-opacity=\"0.08\"/>\n</filter>\n"
        + "<pattern id=\"grid\" width=\"24\" height=\"24\" patternUnits=\"userSpaceOnUse\">\n<circle class=\"grid\" cx=\"2\" cy=\"2\" r=\"1\"/>\n</pattern>\n"
}

/// One laid-out graph's edges and cards, in its own coordinates (`min` is its top-left corner).
fn draw(out: &mut String, g: &Subgraph, l: &Laid, marked: &HashSet<String>, colors: &HashMap<String, String>, cycles: bool) {
    // edges under the cards; an edge whose opposite is drawn too would share its line, so each of the two bows to
    // its own side
    let drawn: HashSet<(&str, &str)> = l.edges.iter().map(|(i, _, _)| (g.edges[*i].0.as_str(), g.edges[*i].1.as_str())).collect();
    for (i, path, head) in &l.edges {
        let (s, t, kind) = &g.edges[*i];
        let hot = cycles || marked.contains(s);
        let path = if s != t && drawn.contains(&(t.as_str(), s.as_str())) { bowed(path, if s < t { 9. } else { -9. }) } else { path.clone() };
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
    for (id, card) in g.nodes.iter().zip(&l.cards) {
        let Some((xy, size)) = card else { continue };
        let label = Label::of(id);
        let (x, y) = (xy.x, xy.y);
        let _ = write!(
            out,
            "<g class=\"node{}\">\n<title>{}</title>\n<rect class=\"card\" x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"10\" filter=\"url(#shadow)\"/>\n<rect x=\"{:.1}\" y=\"{:.1}\" width=\"4\" height=\"{:.1}\" rx=\"2\" fill=\"{}\"/>\n<text class=\"name\" x=\"{:.1}\" y=\"{:.1}\">{}</text>\n<text class=\"scope\" x=\"{:.1}\" y=\"{:.1}\">{}",
            if marked.contains(id) { " marked" } else { "" },
            escape(id),
            size.x,
            size.y,
            x + 9.,
            y + 11.,
            size.y - 22.,
            colors.get(&label.scope).map_or("#94a3b8", |c| c.as_str()),
            x + CARD_INSET,
            y + 21.5,
            escape(&label.name),
            x + CARD_INSET,
            y + 37.,
            escape(&label.scope)
        );
        if let Some(v) = label.version_text() {
            let _ = write!(out, "<tspan class=\"version\" dx=\"4\">{}</tspan>", escape(&v));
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
/// drawn edge's path (by the edge's index), with the drawing's bounds.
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

fn lay_out(g: &Subgraph) -> Laid {
    let dir = Orientation::TopToBottom;
    let mut vg = VisualGraph::new(dir);
    // layout-rs re-verifies the whole DAG after every edge it adds (a debug check): cubic in the edges, minutes for a
    // large workspace's dependency graph
    vg.dag.set_validate(false);
    let look = StyleAttr::new(Color::fast("black"), 1, None, 0, 13);
    let handles: HashMap<&str, _> = g
        .nodes
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), vg.add_node(Element::create_with_properties(ShapeKind::Box(String::new()), look.clone(), dir, Label::of(id).card_size(), format!("n{i}")))))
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
    let mut collector = Collector { cards: vec![None; g.nodes.len()], edges: Vec::new() };
    vg.do_it(false, false, false, &mut collector);
    let points = collector.cards.iter().flatten().flat_map(|(xy, size)| [*xy, xy.add(*size)]).chain(collector.edges.iter().flat_map(|(_, p, _)| p.iter().flat_map(|s| [s.0, s.1])));
    let (mut min, mut max) = (Point::new(f64::MAX, f64::MAX), Point::new(f64::MIN, f64::MIN));
    for p in points {
        min = Point::new(min.x.min(p.x), min.y.min(p.y));
        max = Point::new(max.x.max(p.x), max.y.max(p.y));
    }
    if min.x > max.x {
        (min, max) = (Point::zero(), Point::zero());
    }
    Laid { cards: collector.cards, edges: collector.edges, min, max }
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


/// A RenderBackend that only records where layout-rs put things: a node's box (tagged `n<index>`) and an edge's
/// path (tagged `e<index>`); the SVG is drawn from those (`draw`).
struct Collector {
    cards: Vec<Option<(Point, Point)>>,
    edges: Vec<EdgePath>,
}

fn tagged(properties: &Option<String>, tag: char) -> Option<usize> {
    properties.as_deref()?.strip_prefix(tag)?.parse().ok()
}

impl RenderBackend for Collector {
    fn draw_rect(&mut self, xy: Point, size: Point, _look: &StyleAttr, properties: Option<String>, _clip: Option<ClipHandle>) {
        if let Some(card) = tagged(&properties, 'n').and_then(|i| self.cards.get_mut(i)) {
            *card = Some((xy, size));
        }
    }

    fn draw_line(&mut self, _start: Point, _stop: Point, _look: &StyleAttr, _properties: Option<String>) {}

    fn draw_circle(&mut self, _xy: Point, _size: Point, _look: &StyleAttr, _properties: Option<String>) {}

    fn draw_text(&mut self, _xy: Point, _text: &str, _look: &StyleAttr) {}

    fn draw_arrow(&mut self, path: &[(Point, Point)], _dashed: bool, head: (bool, bool), _look: &StyleAttr, properties: Option<String>, _text: &str) {
        // (an edge layout-rs reversed to break a cycle comes with its head at the path's start)
        if let (Some(i), true) = (tagged(&properties, 'e'), path.len() >= 2) {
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
        let svg = render_svg(&[g], &HashSet::from(["s/a".to_string()]));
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
        assert_eq!((l.scope.as_str(), l.name.as_str(), l.version_text().as_deref()), ("org.scope", "ui/button", Some("@1.2.3")));
        let snap = Label::of(&format!("org.scope/a@{}", "a".repeat(40)));
        assert_eq!(snap.version_text().as_deref(), Some("@aaaaaaa"));
        let svg = render_svg(&[graph(&["org.scope/ui/button@1.2.3"], &[])], &HashSet::new());
        assert!(svg.contains(">ui/button</text>") && svg.contains(">org.scope<tspan class=\"version\" dx=\"4\">@1.2.3</tspan>"), "{svg}");
    }

    #[test]
    fn dev_and_peer_edges_are_styled_by_kind() {
        let mut g = graph(&["s/a", "s/b", "s/c"], &[]);
        g.edges = vec![("s/a".into(), "s/b".into(), "dev".into()), ("s/a".into(), "s/c".into(), "peer".into())];
        let svg = render_svg(&[g], &HashSet::new());
        assert!(svg.contains("<g class=\"edge dev\" data-type=\"dev\">") && svg.contains("<g class=\"edge peer\" data-type=\"peer\">"), "{svg}");
        assert!(svg.contains(">dev dependency</text>") && svg.contains(">peer dependency</text>") && !svg.contains(">dependency</text>"), "{svg}");
    }

    #[test]
    fn a_cycle_draws_both_edges_apart_each_with_its_head() {
        let g = graph(&["s/a", "s/b"], &[("s/a", "s/b"), ("s/b", "s/a")]);
        let svg = render_svg(&[Subgraph { label: Some("Cycle #1".into()), ..g }], &HashSet::new());
        let paths: Vec<&str> = svg.split("<path d=\"").skip(1).filter(|p| p.starts_with('M')).map(|p| p.split('"').next().unwrap()).collect();
        assert_eq!(paths.len(), 2, "{svg}");
        assert_ne!(paths[0], paths[1], "{svg}");
        // the edge layout-rs reversed to lay the cycle out keeps its arrowhead on its real target
        assert_eq!(svg.matches("marker-end=\"url(#arrow-hot)\"").count() + svg.matches("marker-start=\"url(#arrow-hot)\"").count(), 2, "{svg}");
        assert_eq!(svg.matches("marker-start=").count(), 1, "{svg}");
    }

    #[test]
    fn no_cycles_is_said_so() {
        let svg = render_svg(&[], &HashSet::new());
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
        let svg = render_svg(&[g], &HashSet::new());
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
        let svg = render_svg(&[Subgraph { label: Some("Cycle #1".into()), ..g }], &HashSet::new());
        assert!(svg.contains("Cycle #1"), "{svg}");
        let png = render_png(&svg).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }
}
