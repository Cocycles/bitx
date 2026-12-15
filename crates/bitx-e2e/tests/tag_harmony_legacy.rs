//! `bit tag` on Harmony (legacy e2e/harmony/tag-harmony.e2e.ts): the cases not already in `tag_legacy.rs`, which
//! ports the rest of that suite (soft tags, release types, auto-tag, `--auto-tag-increment`, `--increment-by`,
//! pre-releases, versions files, detached heads). What's here: the build-pipeline cases (builder data, artifacts,
//! failing tests) and the tiny-cache tag.
//!
//! Translation notes:
//! - A file scope's components are built on tag (bitx's local pipeline: compile, declarations, pack), so the builder
//!   aspect's `pipeline`/`artifacts` data is there. That default build runs no tests; legacy's e2e helper tags with
//!   `--build` (its full pipeline, the tester task included), so the failing-test cases pass `--build` as it does.
//!   `--skip-tests` / `--ignore-build-errors` are kept: a tag with them must succeed.
//! - `cloneWorkspace` / `getClonedWorkspace`: a fresh fixture per case.
//! - `bit config set cache.max.objects 1` writes the global config; it runs under the case's private HOME.

use crate::common;
use common::*;

const R: &str = "tag-remote";

/// `populateComponents(count, false, additional)`: comp1 → … compN by package name; `additional` changes every file.
fn populate_with(h: &Helper, count: usize, additional: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{additional}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{additional} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    if !h.bitmap().as_object().unwrap().contains_key("comp1") {
        for i in 1..=count {
            h.bit(&format!("add comp{i}"));
        }
    }
}

/// with failing tests: `bar/index.js` and a failing `bar/foo.spec.js`, tracked as `bar`.
fn failing_tests_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.write(
        "bar/index.js",
        "module.exports = function foo() { return 'got foo'; };",
    );
    h.write(
        "bar/foo.spec.js",
        "describe('bar component', () => {\n  it('should fail', () => {\n    expect(true).toBe(false);\n  });\n});\n",
    );
    h.bit("add bar");
    h
}

fn has_version(h: &Helper, id: &str, version: &str) -> bool {
    let out = h.run(&format!("cat-component {id}"));
    out.ok && {
        let v: Value =
            serde_json::from_str(&out.out[out.out.find('{').unwrap_or(0)..]).unwrap_or(Value::Null);
        v["versions"].get(version).is_some()
    }
}

/// tag on Harmony › should not save the build data twice
#[test]
fn build_data_is_not_saved_twice() {
    let h = Helper::with_remote(R);
    populate_with(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --unmodified --ver 0.0.2");
    let comp1 = h.json("cat-component comp1@latest");
    let builder = comp1["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .cloned()
        .unwrap();
    let ids: Vec<String> = builder["data"]["pipeline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| format!("{}:{}", p["taskId"], p["taskName"]))
        .collect();
    let mut uniq = ids.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(ids.len(), uniq.len());
}

/// tag on Harmony › auto-tag › should save the artifacts/dists to the auto-tagged components
#[test]
fn auto_tagged_get_compiler_artifacts() {
    let h = Helper::with_remote(R);
    populate_with(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --unmodified --ver 0.0.2");
    let comp1 = h.json("cat-component comp1@latest");
    let builder = comp1["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "teambit.pipelines/builder")
        .cloned()
        .unwrap();
    let compiler = builder["data"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["task"]["id"] == "teambit.compilation/compiler")
        .cloned()
        .unwrap();
    assert!(!compiler["files"].as_array().unwrap().is_empty());
}

/// with failing tests › should fail without --skip-tests
#[test]
fn failing_tests_fail_the_tag() {
    let h = failing_tests_ws();
    let out = h.fails("tag --build");
    assert!(
        out.contains(
            "Failed task 1: \"teambit.defender/tester:JestTest\" of env \"teambit.harmony/node\""
        ),
        "{out}"
    );
    assert!(!has_version(&h, "bar", "0.0.1"));
}

/// with failing tests › should succeed with --skip-tests
#[test]
fn failing_tests_tag_with_skip_tests() {
    let h = failing_tests_ws();
    h.bit("tag --build --skip-tests");
    assert!(has_version(&h, "bar", "0.0.1"));
}

/// with failing tests › should succeed with --ignore-build-errors
#[test]
fn failing_tests_tag_with_ignore_build_errors() {
    let h = failing_tests_ws();
    h.bit("tag --build --ignore-build-errors");
    assert!(has_version(&h, "bar", "0.0.1"));
}

/// with failing tests › should not throw with --build --loose when only test failures occur and set buildStatus to
/// succeed
#[test]
fn failing_tests_build_loose_sets_build_status_succeed() {
    let h = failing_tests_ws();
    h.bit("tag --build --loose");
    assert_eq!(h.json("cat-component bar@latest")["buildStatus"], "succeed");
}

/// with tiny cache › should not throw (previously "VersionNotFound" / "VersionNotFoundOnFS")
#[test]
fn tag_with_a_tiny_object_cache() {
    let h = Helper::with_remote(R);
    populate_with(&h, 1, "");
    h.bit("tag");
    populate_with(&h, 1, "v2");
    h.bit("config set cache.max.objects 1");
    h.bit("tag");
    assert!(has_version(&h, "comp1", "0.0.2"));
}
