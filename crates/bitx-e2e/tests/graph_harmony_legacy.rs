//! The graph aspect (e2e/harmony/graph-harmony.e2e.ts): the component graph of a few tagged components.
//!
//! Translation notes:
//! - Legacy builds the graph with its API (`loadBit` + `scope.toObjectList([ModelComponent, Version])` +
//!   `objectListToGraph`): one node per Version, an edge per Version dependency. bitx has no programmatic API, so the
//!   same graph is read from the local scope's objects: every component's model (`cat-component <id>`), each Version
//!   (`cat-component <id>@<version>`), its `dependencies` (and `devDependencies`, which legacy's graph includes too).
//! - `populateComponents(3)`: comp1 -> comp2 -> comp3 by package name, added, linked and compiled.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn id_str(v: &Value) -> String {
    format!(
        "{}/{}@{}",
        v["scope"].as_str().unwrap_or(""),
        v["name"].as_str().unwrap_or(""),
        v["version"].as_str().unwrap_or("")
    )
}

fn cat(h: &Helper, id: &str) -> Value {
    let out = h.bit(&format!("cat-component {id}"));
    serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap()
}

/// graph aspect › tag a few components › ask the graph aspect for the graph ids › should include the dependencies
/// correctly.
#[test]
fn the_graph_has_the_dependency_edges() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("compile");
    h.bit("tag");
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for name in ["comp1", "comp2", "comp3"] {
        let model = cat(&h, name);
        for version in model["versions"].as_object().unwrap().keys() {
            let source = format!("{R}/{name}@{version}");
            let v = cat(&h, &format!("{name}@{version}"));
            for dep in v["dependencies"]
                .as_array()
                .into_iter()
                .chain(v["devDependencies"].as_array())
                .flatten()
            {
                edges.push((source.clone(), id_str(&dep["id"])));
            }
            nodes.push(source);
        }
    }
    assert_eq!(nodes.len(), 3, "{nodes:?}");
    assert_eq!(edges.len(), 2, "{edges:?}");
    for (s, t) in [("comp1", "comp2"), ("comp2", "comp3")] {
        let edge = (format!("{R}/{s}@0.0.1"), format!("{R}/{t}@0.0.1"));
        assert!(edges.contains(&edge), "{edge:?} not in {edges:?}");
    }
}
