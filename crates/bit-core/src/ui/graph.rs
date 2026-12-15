//! `graph(ids, filter)`: Bit's component id graph - workspace components by their current dependencies, the rest
//! by the flattened edges their snaps recorded (`comp_graph`, as `bitx deps get` builds it).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use anyhow::Result;
use serde_json::{json, Value};

use super::gql::{Args, Out};
use super::model::Snapshot;
use super::schema::JsonObj;
use super::Ui;

pub fn graph(ui: &Arc<Ui>, snap: &Snapshot, args: &Args) -> Result<Out> {
    let runtime_only = args.get("filter").and_then(|v| v.as_str()) == Some("runtimeOnly");
    let seeds: Vec<String> = match args.get("ids").and_then(|v| v.as_array()) {
        Some(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(String::from))
            .collect(),
        None => snap.comps.iter().map(|c| c.key()).collect(),
    };
    let remote = crate::remote::Remote::new();
    // every seed's graph, merged: source → {(target, type)}
    let mut edges: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut roots = Vec::new();
    for seed in &seeds {
        let pattern = seed.split('@').next().unwrap_or(seed);
        let Ok(g) = crate::comp_graph::DepsGraph::build(&ui.model.ws, &remote, pattern, false)
        else {
            continue;
        };
        roots.push(g.root.clone());
        for (s, ts) in g.edges {
            edges.entry(s).or_default().extend(ts);
        }
    }
    // the nodes reachable from the seeds (runtimeOnly: through runtime edges only)
    let mut nodes: BTreeSet<String> = BTreeSet::new();
    let mut out_edges: Vec<(String, String)> = Vec::new();
    let mut queue: VecDeque<String> = roots.into();
    while let Some(id) = queue.pop_front() {
        if !nodes.insert(id.clone()) {
            continue;
        }
        for (t, kind) in edges.get(&id).into_iter().flatten() {
            if runtime_only && kind != "prod" {
                continue;
            }
            out_edges.push((id.clone(), t.clone()));
            queue.push_back(t.clone());
        }
    }
    // sorted by id (Intl.Collator); edges by source, then stably by target
    let collate = |s: &str| s.to_lowercase();
    let mut nodes: Vec<String> = nodes.into_iter().collect();
    nodes.sort_by_key(|n| collate(n));
    out_edges.sort_by_key(|(s, _)| collate(s));
    out_edges.sort_by_key(|(_, t)| collate(t));
    out_edges.dedup();
    // Bit's quirk: its id graph's edges all come out PEER (the lifecycle is read off a string)
    let v = json!({
        "nodes": nodes.iter().map(|n| json!({ "id": n })).collect::<Vec<Value>>(),
        "edges": out_edges.iter().map(|(s, t)| json!({ "sourceId": s, "targetId": t, "dependencyLifecycleType": "PEER" })).collect::<Vec<Value>>(),
    });
    Ok(Out::obj(JsonObj {
        ty: "ComponentGraph",
        v,
        nested: &[
            ("nodes", "ComponentGraphNode"),
            ("edges", "ComponentGraphEdge"),
        ],
    }))
}
