//! `bit fork` of several remote components by pattern (e2e/harmony/fork.e2e.ts › fork multiple components using
//! pattern), with legacy's dotless remote scope name: the target-name validation, `--scope` with a wildcard, and a
//! comma-separated list of ids. Assertions are on `status --json`, `list --json` and the forking aspect's config in
//! `show --json`.
//!
//! The suite's other describes (fork a local component, `--no-link`, a remote component with no target id) are
//! covered by remove_rename.rs (`fork_a_local_component`, `fork_no_link_omits_the_provenance`,
//! `fork_a_remote_component_of_a_dotless_scope`, `fork_a_remote_component_keeps_its_name`); its pattern cases run
//! against a dotted remote (`org.remote`), so the legacy ones are ported here as legacy wrote them.
//!
//! Translation notes:
//! - `helper.scopes.env` (another dotless scope name of the case): `my-env`.
//! - The error wording `target-component-name is not allowed when using patterns` is the failure exit code plus
//!   nothing forked.
//! - `showAspectConfig(id, forking)`: the `teambit.component/forking` entry of `show --json`'s configuration.
//! - `populateComponents(n)` + `tagAllWithoutBuild` + `export`: comp1 -> … -> compN, tagged and exported; then
//!   `reInitWorkspace({ addRemoteScopeAsDefaultScope: false })` + `addRemoteScope()`: a fresh workspace (default
//!   scope `my-scope`) connected to the remote.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const ENV_SCOPE: &str = "my-env";
const FORK: &str = "teambit.component/forking";

fn exported_then_fresh(n: usize) -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "my-scope");
    (h, b)
}

fn ids(h: &Helper) -> Vec<String> {
    h.json("list")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .collect()
}

fn new_components(h: &Helper) -> usize {
    h.status()["newComponents"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0)
}

fn fork_config(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "configuration")
        .and_then(|f| {
            f["json"]
                .as_array()
                .and_then(|a| a.iter().find(|e| e["id"] == FORK))
                .cloned()
        })
        .unwrap_or_else(|| panic!("no {FORK} config for {id}: {show}"))
}

/// bit fork command › fork multiple components using pattern › validation errors › should throw an error when
/// target-component-name is provided with pattern.
#[test]
fn a_pattern_with_a_target_name_fails() {
    let (_h, b) = exported_then_fresh(2);
    b.fails(&format!("fork \"{R}/*\" comp2"));
    assert!(ids(&b).is_empty(), "{:?}", ids(&b));
}

fn forked_with_scope() -> (Helper, Helper) {
    let (h, b) = exported_then_fresh(2);
    b.bit(&format!("fork \"{R}/*\" --scope {ENV_SCOPE} -x"));
    (h, b)
}

/// … › fork with --scope flag › should fork all matching components.
#[test]
fn a_wildcard_forks_every_matching_component() {
    let (_h, b) = forked_with_scope();
    assert_eq!(new_components(&b), 2);
}

/// … › fork with --scope flag › should fork components with same names to the target scope.
#[test]
fn a_wildcard_fork_goes_to_the_target_scope() {
    let (_h, b) = forked_with_scope();
    let list = ids(&b);
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(list.iter().all(|id| id.contains(ENV_SCOPE)), "{list:?}");
}

/// … › fork with --scope flag › bit show should show the forked components with reference to original.
#[test]
fn a_wildcard_fork_references_the_original() {
    let (_h, b) = forked_with_scope();
    let cfg = fork_config(&b, "comp1");
    assert_eq!(cfg["config"]["forkedFrom"]["scope"], R, "{cfg}");
}

fn forked_comma_separated() -> (Helper, Helper) {
    let (h, b) = exported_then_fresh(3);
    b.bit(&format!(
        "fork \"{R}/comp1,{R}/comp3\" --scope {ENV_SCOPE} -x"
    ));
    (h, b)
}

/// … › fork with comma-separated pattern for specific component IDs › should fork the specified components.
#[test]
fn comma_separated_ids_fork_the_specified_components() {
    let (_h, b) = forked_comma_separated();
    assert_eq!(new_components(&b), 2);
}

/// … › fork with comma-separated pattern for specific component IDs › should fork components with same names to the
/// target scope.
#[test]
fn comma_separated_ids_fork_to_the_target_scope() {
    let (_h, b) = forked_comma_separated();
    assert_eq!(
        ids(&b).iter().filter(|id| id.contains(ENV_SCOPE)).count(),
        2,
        "{:?}",
        ids(&b)
    );
}

/// … › fork with comma-separated pattern for specific component IDs › bit show should show the forked components with
/// reference to original.
#[test]
fn comma_separated_forks_reference_the_original() {
    let (_h, b) = forked_comma_separated();
    for name in ["comp1", "comp3"] {
        let cfg = fork_config(&b, name);
        assert_eq!(cfg["config"]["forkedFrom"]["scope"], R, "{name}: {cfg}");
    }
}
