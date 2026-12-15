//! `bit search --local-only` (e2e/commands/search.e2e.ts): workspace components matching keywords, case-insensitive,
//! several queries unioned and deduplicated, and its JSON (`local`, `remote`, `perQuery`, `hasWorkspace`).
//!
//! Only `--local-only` cases exist in the legacy suite, so none needs bit.cloud.

use crate::common;

use common::*;

/// bar/foo and utils/is-type, both tagged.
fn workspace() -> Helper {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag bar/foo");
    h.write(
        "is-type/is-type.js",
        "module.exports = function isType() { return 'got is-type'; };",
    );
    h.bit("add is-type -i utils/is-type");
    h.bit("tag utils/is-type");
    h
}

fn local_ids(j: &Value) -> Vec<String> {
    j["local"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// should find a component by matching keyword
#[test]
fn finds_a_component_by_keyword() {
    let out = workspace().bit("search foo --local-only");
    assert!(out.contains("bar/foo"), "{out}");
}

/// should not find components that do not match
#[test]
fn finds_nothing_for_an_unmatched_keyword() {
    let j = workspace().json("search nonexistent --local-only");
    // legacy prints "no matches in workspace": asserted as an empty local result
    assert_eq!(local_ids(&j), Vec::<String>::new(), "{j}");
}

/// should match case-insensitively
#[test]
fn matches_case_insensitively() {
    let out = workspace().bit("search FOO --local-only");
    assert!(out.contains("bar/foo"), "{out}");
}

/// should union and deduplicate results across multiple queries
#[test]
fn several_queries_are_unioned_and_deduplicated() {
    let j = workspace().json("search foo bar is-type --local-only");
    let ids = local_ids(&j);
    assert_eq!(
        ids.iter().filter(|i| i.contains("bar/foo")).count(),
        1,
        "{j}"
    );
    assert!(ids.iter().any(|i| i.contains("is-type")), "{j}");
}

/// should return json output with --json flag
#[test]
fn json_has_local_remote_per_query_and_has_workspace() {
    let j = workspace().json("search foo --local-only");
    for key in ["local", "remote", "perQuery"] {
        assert!(j.get(key).is_some(), "{key}: {j}");
    }
    assert_eq!(j["hasWorkspace"], true, "{j}");
    assert!(j["local"].is_array(), "{j}");
    assert!(local_ids(&j).iter().any(|i| i.contains("bar/foo")), "{j}");
}
