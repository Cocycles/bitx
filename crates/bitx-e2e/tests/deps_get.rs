//! `bit deps get <component>`: every component dependency, direct and indirect, with its depth (the shortest path)
//! and its immediate dependent, as legacy 2.2.164 lists them (dependencies-cmd.ts → graph's getGraphIds, built by
//! workspace's GraphIdsFromFsBuilder, and ComponentIdGraph.getDependenciesInfo). The env of a component is one of
//! its dependencies (`ext`), a workspace env too, and a workspace component's dependencies outside the workspace come
//! with what they depend on from the graph its last snap recorded.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// `deps get`'s rows: (id, depth, kind, immediate dependent - `<self>` for the component itself).
fn deps_get(h: &Helper, id: &str) -> Vec<(String, usize, String, String)> {
    h.bit(&format!("deps get {id}"))
        .lines()
        .skip(1)
        .filter_map(|l| {
            let cols: Vec<&str> = l.split_whitespace().collect();
            let depth = cols.get(1)?.parse().ok()?;
            let parent = match cols.get(3..) {
                Some(["via", p]) => p.to_string(),
                _ => "<self>".to_string(),
            };
            Some((cols[0].to_string(), depth, cols[2].to_string(), parent))
        })
        .collect()
}

fn row(id: &str, depth: usize, kind: &str, parent: &str) -> (String, usize, String, String) {
    (id.to_string(), depth, kind.to_string(), parent.to_string())
}

/// A workspace env, new (not snapped yet), that depends on comp3, and comp1 that uses it: the env is comp1's `ext`
/// dependency, and comp3 is one through it (legacy: the env is an extension dependency, at the workspace's version).
#[test]
fn a_new_workspace_env_is_a_dependency() {
    let h = Helper::with_remote(R);
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.write("empty-env/empty-env.bit-env.ts", &format!("const comp3 = require('@{R}/comp3');\nexport class EmptyEnv {{ comp3 = comp3; }}\nexport default new EmptyEnv();\n"));
    h.write("empty-env/index.ts", "export { EmptyEnv } from './empty-env.bit-env';");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    for c in ["comp3", "empty-env", "comp1"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("envs set empty-env teambit.envs/env");
    h.bit("envs set comp1 empty-env");
    h.bit("link");
    assert_eq!(
        deps_get(&h, "comp1"),
        vec![row(&format!("{R}/empty-env"), 1, "ext", "<self>"), row(&format!("{R}/comp3"), 2, "prod", &format!("{R}/empty-env"))]
    );
}

/// comp1 → comp2 → comp3 tagged and exported; a second workspace imports comp1, then its remote goes away. comp1's
/// dependencies outside the workspace come from the graph its snap recorded (legacy processCompFromWorkspaceWithGraph),
/// not from their own objects.
#[test]
fn dependencies_outside_the_workspace_come_from_the_recorded_graph() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag -m first");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    std::fs::rename(h.root.join(R), h.root.join("remote-gone")).unwrap();
    assert_eq!(
        deps_get(&b, "comp1"),
        vec![row(&format!("{R}/comp2@0.0.1"), 1, "prod", "<self>"), row(&format!("{R}/comp3@0.0.1"), 2, "prod", &format!("{R}/comp2@0.0.1"))]
    );
}

/// The depth is the shortest path's: comp1 → comp2 → comp3 → comp4 and comp1 → comp4 put comp4 at depth 1.
#[test]
fn depth_is_the_shortest_path() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 4);
    h.write("comp1/index.js", &format!("require('@{R}/comp2');\nrequire('@{R}/comp4');\nmodule.exports = () => 'comp1';"));
    h.bit("link");
    let rows = deps_get(&h, "comp1");
    assert!(rows.contains(&row(&format!("{R}/comp4"), 1, "prod", "<self>")), "{rows:?}");
    assert!(rows.contains(&row(&format!("{R}/comp3"), 2, "prod", &format!("{R}/comp2"))), "{rows:?}");
    assert_eq!(rows.len(), 3, "{rows:?}");
}
