//! Fetching a component's older history brings its Version objects only: not the files, flattened edges or
//! dependency graph of each old version. A scope answers an "object" fetch with exactly the objects asked for
//! (legacy's scope-api fetch, `type: 'object'`), so a workspace that walks history (`bit log`, a merge's base)
//! doesn't download every old version's graph data - what grew a long-lived local scope to tens of GB.

#![allow(dead_code, unused_imports)]
mod common;

use common::*;

const R: &str = "remote-scope";

/// comp1 requires comp2; both tagged three times with different files each time, then exported.
fn three_tags(h: &Helper) {
    for (i, v) in ["0.0.1", "0.0.2", "0.0.3"].iter().enumerate() {
        h.write("comp2/index.js", &format!("module.exports = () => 'comp2 v{i}';"));
        h.write("comp1/index.js", &format!("const comp2 = require('@{R}/comp2');\n\nmodule.exports = () => `comp1 v{i} and ${{comp2()}}`;"));
        if i == 0 {
            h.bit("add comp1");
            h.bit("add comp2");
        }
        h.bit("link");
        h.bit(&format!("tag --ver {v}"));
    }
    h.bit("export");
}

fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

fn cat_object(h: &Helper, hash: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap()
}

fn has_object(h: &Helper, hash: &str) -> bool {
    h.run(&format!("cat-object {hash}")).ok
}

/// The objects a Version references besides its parents: file contents and flattened edges / dependency graph.
fn refs(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["file"].as_str().map(String::from)).collect();
    out.extend(["flattenedEdgesRef", "dependenciesGraphRef"].iter().filter_map(|k| v[*k].as_str().map(String::from)));
    out
}

#[test]
fn log_fetches_old_versions_without_their_files_and_graphs() {
    let h = Helper::with_remote(R);
    three_tags(&h);
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    settle_all();
    let c = cat(&b, &format!("{R}/comp1"));
    let old: Vec<String> = ["0.0.1", "0.0.2"].iter().map(|v| c["versions"][*v].as_str().unwrap_or_else(|| panic!("{v}: {c}")).to_string()).collect();
    for hash in &old {
        assert!(!has_object(&b, hash), "{hash} was fetched by the import: {c}");
    }

    b.bit(&format!("log {R}/comp1"));
    settle_all();

    let head = cat_object(&b, c["head"].as_str().unwrap());
    let head_refs = refs(&head);
    assert!(head["flattenedEdgesRef"].is_string(), "the head has no flattened edges to compare with: {head}");
    for hash in &old {
        assert!(has_object(&b, hash), "log didn't fetch the old version {hash}");
        let v = cat_object(&b, hash);
        let own: Vec<String> = refs(&v).into_iter().filter(|r| !head_refs.contains(r)).collect();
        assert!(!own.is_empty(), "version {hash} shares every object with the head, nothing to check: {v}");
        for r in own {
            assert!(!has_object(&b, &r), "fetching history brought {r}, referenced by the old version {hash}");
        }
    }
}
