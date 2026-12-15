//! `bit graph [id] --json` (legacy scopes/component/graph/graph-cmd.ts, unit-tested by graph-cmd.spec.ts; legacy has
//! no e2e spec for the command). The JSON is the component-id graph's `toJson()`: `nodes` as sorted id strings,
//! `edges` sorted by their id (`source->target`), each `{ id, sourceId, targetId, attr, bidirectional }`. Only the
//! workspace's components by default; `--include-dependencies` keeps every dependency.
//!
//! Translation notes:
//! - graph-cmd.spec.ts feeds a hand-made graph; here the graph is a workspace's: `populateComponents(3)` (comp1 ->
//!   comp2 -> comp3 by package name), and for the non-workspace dependencies a second workspace that imports only
//!   comp1 of the exported chain (comp2 and comp3 come as objects).
//! - the image (legacy: Graphviz compiled to wasm for SVG, an installed Graphviz for PNG) is laid out natively; the
//!   cases check what the SVG holds (each node and edge, the marked component, the cycle clusters), not pixels.
//! - legacy writes the SVG by default; bitx prints the graph in the terminal by default (graph_cmd.rs), so the SVG
//!   cases ask for it with `--svg` (`--png` and `--layout` still mean an image).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn edges(v: &Value) -> Vec<(String, String, String)> {
    v["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["sourceId"].as_str().unwrap().to_string(),
                e["targetId"].as_str().unwrap().to_string(),
                e["attr"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// the workspace's graph: sorted nodes, sorted edges with every field (graph-cmd.spec.ts: "keeps every edge field").
#[test]
fn the_workspace_graph_as_json() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    let v = h.json("graph");
    assert_eq!(
        v["nodes"],
        json!([
            format!("{R}/comp1"),
            format!("{R}/comp2"),
            format!("{R}/comp3")
        ])
    );
    assert_eq!(
        edges(&v),
        vec![
            (format!("{R}/comp1"), format!("{R}/comp2"), "prod".into()),
            (format!("{R}/comp2"), format!("{R}/comp3"), "prod".into())
        ]
    );
    let e = &v["edges"][0];
    assert_eq!(e["id"], format!("{R}/comp1->{R}/comp2"));
    assert_eq!(e["bidirectional"], json!(false));
}

/// tagged components are nodes at their versions.
#[test]
fn tagged_components_are_nodes_at_their_versions() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    let v = h.json("graph");
    assert_eq!(
        v["nodes"],
        json!([
            format!("{R}/comp1@0.0.1"),
            format!("{R}/comp2@0.0.1"),
            format!("{R}/comp3@0.0.1")
        ])
    );
    assert_eq!(edges(&v).len(), 2);
}

/// an explicit id: that component and what it depends on (graph-cmd.spec.ts: "resolves an explicit component id").
#[test]
fn the_graph_of_one_component() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    let v = h.json("graph comp2");
    assert_eq!(
        v["nodes"],
        json!([format!("{R}/comp2"), format!("{R}/comp3")])
    );
    assert_eq!(
        edges(&v),
        vec![(format!("{R}/comp2"), format!("{R}/comp3"), "prod".into())]
    );
}

/// Every file under `dir` with its bytes.
fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), std::fs::read(&p).unwrap_or_default()));
            }
        }
    }
    out.sort();
    out
}

/// local-only by default (graph-cmd.spec.ts: "keeps the default local-only membership"); `--include-dependencies`
/// keeps the dependencies outside the workspace.
#[test]
fn only_workspace_components_unless_include_dependencies() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    let local = b.json("graph");
    assert_eq!(local["nodes"], json!([format!("{R}/comp1@0.0.1")]));
    assert_eq!(local["edges"], json!([]));
    // the objects it fetches for that (comp3's) go to a temporary store: the workspace and its scope are as they were
    let before = files(&b.ws);
    let all = b.json("graph --include-dependencies");
    assert!(files(&b.ws) == before, "graph wrote into the workspace");
    assert_eq!(
        all["nodes"],
        json!([
            format!("{R}/comp1@0.0.1"),
            format!("{R}/comp2@0.0.1"),
            format!("{R}/comp3@0.0.1")
        ])
    );
    assert_eq!(
        edges(&all),
        vec![
            (
                format!("{R}/comp1@0.0.1"),
                format!("{R}/comp2@0.0.1"),
                "prod".into()
            ),
            (
                format!("{R}/comp2@0.0.1"),
                format!("{R}/comp3@0.0.1"),
                "prod".into()
            )
        ]
    );
}

/// The image path `bit graph` prints (legacy: formatSuccessSummary(`image created at ${path}`)), and its bytes.
fn image(out: &str) -> (std::path::PathBuf, Vec<u8>) {
    let path = out
        .split("image created at ")
        .nth(1)
        .unwrap_or_else(|| panic!("{out}"))
        .trim();
    let path = std::path::PathBuf::from(path);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (path, bytes)
}

/// legacy's default: an SVG in the temp dir (VisualDependencyGraph.renderUsingViz): every node titled with its id,
/// every edge `source->target`, in legacy's look (black background, green edges, #c6c5fe nodes).
#[test]
fn an_svg_image_in_the_temp_dir() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    let out = h.bit("graph --svg");
    let (path, bytes) = image(&out);
    assert_eq!(path.extension().unwrap(), "svg");
    assert!(
        path.starts_with(std::env::temp_dir())
            || path.starts_with(std::env::temp_dir().canonicalize().unwrap()),
        "{}",
        path.display()
    );
    let svg = String::from_utf8(bytes).unwrap();
    assert!(svg.contains("<svg "), "{svg}");
    for i in 1..=3 {
        assert!(
            svg.contains(&format!("<title>{R}/comp{i}</title>")),
            "{svg}"
        );
        assert!(svg.contains(&format!(">{R}/comp{i}</text>")), "{svg}");
    }
    assert_eq!(svg.matches("<g class=\"edge\"").count(), 2, "{svg}");
    assert!(
        svg.contains(&format!("<title>{R}/comp1-&gt;{R}/comp2</title>")),
        "{svg}"
    );
    assert!(
        svg.contains(&format!("<title>{R}/comp2-&gt;{R}/comp3</title>")),
        "{svg}"
    );
    assert!(
        svg.contains("fill=\"black\"")
            && svg.contains("stroke=\"green\"")
            && svg.contains("#c6c5fe"),
        "{svg}"
    );
    // no component asked about: nothing marked
    assert!(!svg.contains("fill=\"red\""), "{svg}");
    let _ = std::fs::remove_file(path);
}

/// an explicit id: its graph, the component filled red (legacy's markIds: `color: red, style: filled`).
#[test]
fn the_image_of_one_component_marks_it() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    let (path, bytes) = image(&h.bit("graph comp2 --svg"));
    let svg = String::from_utf8(bytes).unwrap();
    assert!(!svg.contains(&format!("<title>{R}/comp1</title>")), "{svg}");
    let comp2 = svg
        .split(&format!("<title>{R}/comp2</title>"))
        .nth(1)
        .unwrap();
    assert!(
        comp2.split("</g>").next().unwrap().contains("fill=\"red\""),
        "{svg}"
    );
    assert_eq!(svg.matches("fill=\"red\"").count(), 1, "{svg}");
    let _ = std::fs::remove_file(path);
}

/// `--cycles`: only the cycles, one "Cycle #n" cluster each (getVisualCyclesFromGraph); a graph without cycles
/// draws none.
#[test]
fn cycles_only() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 4);
    let (path, bytes) = image(&h.bit("graph --cycles --svg"));
    let svg = String::from_utf8(bytes).unwrap();
    assert!(
        !svg.contains("Cycle #") && !svg.contains("class=\"node\""),
        "{svg}"
    );
    let _ = std::fs::remove_file(path);
    // comp1 -> comp2 -> comp3 -> comp2 (comp4 out of the cycle, comp1 only into it)
    h.write("comp3/index.js", &format!("const comp2 = require('@{R}/comp2');\nconst comp4 = require('@{R}/comp4');\nmodule.exports = () => 'comp3' + comp4();"));
    let (path, bytes) = image(&h.bit("graph --cycles --svg"));
    let svg = String::from_utf8(bytes).unwrap();
    assert!(
        svg.contains("Cycle #1") && !svg.contains("Cycle #2"),
        "{svg}"
    );
    assert!(
        svg.contains(&format!("<title>{R}/comp2</title>"))
            && svg.contains(&format!("<title>{R}/comp3</title>")),
        "{svg}"
    );
    assert!(
        !svg.contains(&format!("<title>{R}/comp1</title>"))
            && !svg.contains(&format!("<title>{R}/comp4</title>")),
        "{svg}"
    );
    assert_eq!(svg.matches("<g class=\"edge\"").count(), 2, "{svg}");
    let _ = std::fs::remove_file(path);
    // the full graph still has every component
    let (path, bytes) = image(&h.bit("graph --svg"));
    assert_eq!(
        String::from_utf8(bytes)
            .unwrap()
            .matches("class=\"node\"")
            .count(),
        4
    );
    let _ = std::fs::remove_file(path);
}

/// `--png`: the image rasterized (legacy needs an installed Graphviz; bitx needs nothing).
#[test]
fn a_png_image() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    let (path, bytes) = image(&h.bit("graph --png"));
    assert_eq!(path.extension().unwrap(), "png");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_file(path);
}

/// `--layout`: bitx lays graphs out as Graphviz's `dot` only; another layout fails clearly.
#[test]
fn only_the_dot_layout() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    let (path, _) = image(&h.bit("graph --layout dot"));
    let _ = std::fs::remove_file(path);
    let out = h.fails("graph --layout neato");
    assert!(
        out.contains("\"dot\" only") && out.contains("neato"),
        "{out}"
    );
}
