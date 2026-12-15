//! Dependencies graph data, isolation and lock flags (e2e/harmony/deps-graph-isolation.e2e.ts, with the DEPS_GRAPH
//! feature on): dev/optional dependencies round-tripping through a Version's `dependenciesGraphRef`, isolating
//! components whose model graphs are partly missing, and `snap`/`tag --no-lock-deps`.
//!
//! Translation notes:
//! - The whole legacy suite runs only with a local npm CI registry (`supportNpmCiRegistryTesting`). The first block
//!   publishes to it and reads `@pnpm.e2e/*` packages with dist-tags from pnpm's registry-mock - the harness has
//!   both (`common::npm_registry`, `pnpm_e2e`) - but asserts on the graph bitx doesn't record yet (deferred with the
//!   install engine); its lockfile case is ignored as differing (bitx writes bit.lock).
//! - The second block drives Harmony's API in-process (`loadBit`, the isolator's capsules, `snapping.enrichComp`):
//!   by design bitx has no local capsules nor a Harmony runtime API.
//! - The third block (`--no-lock-deps`) only uses the registry for the package names
//!   (`configureCustomNameInPackageJsonHarmony('@ci/<random>.{name}')`, the `teambit.pkg/pkg` variant `*`), so it
//!   runs here. bitx doesn't record a dependencies graph on snap/tag yet (deferred with the install engine) and has
//!   no `--no-lock-deps` flag.
//! - `catComponent('comp1@latest')`: `cat-component comp1@latest --json`; `snapAllComponentsWithoutBuild` /
//!   `tagAllWithoutBuild('--skip-tests ...')`: `snap` / `tag` (bitx doesn't build or test on snap/tag).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.read()`.
fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    serde_json::from_str(&strip_jsonc(&s)).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// A local npm CI registry (Verdaccio) and pnpm's registry-mock: not part of this harness.
fn needs_registry() -> ! {
    panic!("needs a local npm CI registry (Verdaccio) and pnpm's registry-mock (@pnpm.e2e/* packages with dist-tags)")
}

fn graph_ref(h: &Helper) -> Value {
    h.json("cat-component comp1@latest")["dependenciesGraphRef"].clone()
}

// ---------------------------------------------------------------- dev and optional dependencies round-trip

/// The first block's `before` (a custom env with a hidden forced dev dep `@pnpm.e2e/foo@100.0.0`, comp1 requiring
/// `@pnpm.e2e/bar`, `install --add-missing-deps`, tag, export): the graph object of comp1's version.
fn round_trip_graph() -> Value {
    needs_registry()
}

fn root_neighbour(graph: &Value, name: &str) -> Value {
    graph["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == ".")
        .and_then(|e| e["neighbours"].as_array())
        .into_iter()
        .flatten()
        .find(|d| d["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} should be a direct dependency in the graph: {graph}"))
}

/// dev and optional dependencies round-trip through the graph › should record the dev-only dependency in the graph
/// with lifecycle=dev
#[test]
#[ignore = "bitx differs: records no dependenciesGraphRef on snap/tag (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn round_trip_records_the_dev_only_dependency_with_lifecycle_dev() {
    let graph = round_trip_graph();
    assert_eq!(root_neighbour(&graph, "@pnpm.e2e/foo")["lifecycle"], "dev");
}

/// dev and optional dependencies round-trip through the graph › should record the runtime dependency in the graph
/// with lifecycle=runtime
#[test]
#[ignore = "bitx differs: records no dependenciesGraphRef on snap/tag (deferred with the install engine); the registry and @pnpm.e2e packages are the harness's (common::npm_registry, pnpm_e2e)"]
fn round_trip_records_the_runtime_dependency_with_lifecycle_runtime() {
    let graph = round_trip_graph();
    assert_eq!(
        root_neighbour(&graph, "@pnpm.e2e/bar")["lifecycle"],
        "runtime"
    );
}

/// dev and optional dependencies round-trip through the graph › should restore the lockfile from the graph
#[test]
#[ignore = "bitx differs: the lockfile restored from the graph is pnpm's (bitx writes pnpm-lock.yaml only with \"lockfile\": \"pnpm\", from bit.lock, and records no `bit.restoredFromModel`)"]
fn round_trip_restores_the_lockfile_from_the_graph() {
    let _graph = round_trip_graph();
}

// ---------------------------------------------------------------- isolating components when only some model graphs exist

/// isolating components when only some model graphs exist › should populate missing component graphs from the
/// capsule lockfile
#[test]
#[ignore = "by design: bitx has no local capsules nor Harmony's in-process API (loadBit, isolator.isolateComponents)"]
fn isolation_populates_missing_graphs_from_the_capsule_lockfile() {
    panic!("legacy drives the isolator through loadBit(); bitx has no capsules");
}

/// isolating components when only some model graphs exist › should save the regenerated graph to the model when the
/// original component is enriched
#[test]
#[ignore = "by design: bitx has no local capsules nor Harmony's in-process API (snapping.enrichComp)"]
fn isolation_saves_the_regenerated_graph_when_enriched() {
    panic!("legacy drives snapping.enrichComp through loadBit(); bitx has no capsules");
}

// ---------------------------------------------------------------- snap/tag with --no-lock-deps

/// `setWorkspaceWithRemoteScope`, the `@ci/<random>.{name}` package names, `populateComponents(1)`,
/// `rootComponents: true`, `install`.
fn lock_deps_setup() -> Helper {
    let h = Helper::with_remote(R);
    edit_workspace_jsonc(&h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        v["teambit.workspace/variants"]["*"] =
            json!({ "teambit.pkg/pkg": { "packageJson": { "name": "@ci/xq7z.{name}" } } });
    });
    h.populate_in(R, 1);
    edit_workspace_jsonc(&h, |v| {
        v["teambit.dependencies/dependency-resolver"]["rootComponents"] = json!(true)
    });
    h.bit("install");
    h
}

/// snap/tag with --no-lock-deps › should attach the dependencies graph to the snap by default
#[test]
#[ignore = "bitx missing: snap/tag don't record a dependencies graph (dependenciesGraphRef)"]
fn snap_attaches_the_dependencies_graph_by_default() {
    let h = lock_deps_setup();
    h.bit("snap");
    assert!(
        graph_ref(&h).is_string(),
        "{}",
        h.json("cat-component comp1@latest")
    );
}

/// snap/tag with --no-lock-deps › should not attach the dependencies graph to the snap when --no-lock-deps is set
#[test]
#[ignore = "bitx missing: snap/tag --no-lock-deps flag"]
fn snap_with_no_lock_deps_attaches_no_graph() {
    let h = lock_deps_setup();
    h.bit("snap");
    h.bit("snap --unmodified --no-lock-deps");
    assert!(graph_ref(&h).is_null());
}

/// snap/tag with --no-lock-deps › should attach the dependencies graph to the tag by default
#[test]
#[ignore = "bitx missing: snap/tag --no-lock-deps flag; no dependencies graph (dependenciesGraphRef) on tag"]
fn tag_attaches_the_dependencies_graph_by_default() {
    let h = lock_deps_setup();
    h.bit("snap");
    h.bit("snap --unmodified --no-lock-deps");
    h.bit("tag --unmodified");
    assert!(
        graph_ref(&h).is_string(),
        "{}",
        h.json("cat-component comp1@latest")
    );
}

/// snap/tag with --no-lock-deps › should not attach the dependencies graph to the tag when --no-lock-deps is set
#[test]
#[ignore = "bitx missing: snap/tag --no-lock-deps flag"]
fn tag_with_no_lock_deps_attaches_no_graph() {
    let h = lock_deps_setup();
    h.bit("snap");
    h.bit("snap --unmodified --no-lock-deps");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified --no-lock-deps");
    assert!(graph_ref(&h).is_null());
}
