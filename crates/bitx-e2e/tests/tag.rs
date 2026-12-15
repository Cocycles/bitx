//! `bit tag` (e2e/commands/tag.e2e.ts): versions, release types, auto-tagged dependents, validation.

use crate::common;

use common::{Helper, FOO_FIXTURE};

/// `components/{patch,minor,major,exact}` tracked under the `components` namespace and tagged 0.0.1.
fn semver_workspace() -> Helper {
    let h = Helper::new();
    for name in ["patch", "minor", "major", "exact"] {
        h.write(&format!("components/{name}/{name}.js"), FOO_FIXTURE);
    }
    h.bit("add components/* -n components");
    h.bit("tag");
    h
}

fn version(h: &Helper, id: &str) -> String {
    h.listed(id)["localVersion"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn an_invalid_main_file_is_not_tagged() {
    let h = Helper::new();
    h.bar_foo();
    let bitmap = h.read(".bitmap");
    let mut v: serde_json::Value =
        serde_json::from_str(&bitmap[bitmap.find('{').unwrap()..]).unwrap();
    v["bar/foo"]["mainFile"] = "".into();
    h.write(".bitmap", &serde_json::to_string_pretty(&v).unwrap());
    h.fails("tag bar/foo");
    assert_eq!(h.listed("my-scope/bar/foo")["localVersion"], "N/A");
}

#[test]
fn an_existing_version_is_not_tagged_again() {
    let h = semver_workspace();
    h.bit("tag components/exact --ver 5.5.5 --unmodified");
    h.fails("tag components/exact --ver 5.5.5 --unmodified");
    assert_eq!(version(&h, "my-scope/components/exact"), "5.5.5");
}

#[test]
fn a_missing_dependency_file_blocks_the_tag() {
    let h = Helper::new();
    h.write("bar/foo.js", "");
    h.write("bar/index.js", r#"var foo = require("./foo.js")"#);
    h.bit("add bar -i bar/foo");
    h.remove("bar/foo.js");
    h.fails("tag");
    assert_eq!(h.listed("my-scope/bar/foo")["localVersion"], "N/A");
}

#[test]
fn a_dependency_left_out_of_the_tag_is_refused() {
    let h = Helper::new();
    h.populate(2);
    h.fails("tag comp1");
    assert_eq!(h.listed("my-scope/comp1")["localVersion"], "N/A");
}

#[test]
fn an_auto_tagged_dependent_is_validated() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag");
    h.write(
        "comp1/index.js",
        "const comp2 = require('../comp2');\nmodule.exports = () => 'comp1 and ' + comp2();",
    );
    let out = h.fails("tag comp2 --unmodified");
    assert!(
        out.to_lowercase().contains("relative"),
        "the issue is named: {out}"
    );
    assert_eq!(version(&h, "my-scope/comp2"), "0.0.1");
}

#[test]
fn invalid_semver_is_rejected() {
    let h = semver_workspace();
    h.write("components/default/default.js", FOO_FIXTURE);
    h.bit("add components/default -i components/default");
    h.fails("tag components/default --ver invalidVersion");
    assert_eq!(
        h.listed("my-scope/components/default")["localVersion"],
        "N/A"
    );
}

#[test]
fn release_type_flags_bump_the_version() {
    let h = semver_workspace();
    h.write("components/default/default.js", FOO_FIXTURE);
    h.bit("add components/default -i components/default");
    for (id, flag, want) in [
        ("default", "", "0.0.1"),
        ("patch", "--patch", "0.0.2"),
        ("minor", "--minor", "0.1.0"),
        ("major", "--major", "1.0.0"),
    ] {
        h.bit(&format!("tag components/{id} --unmodified {flag}"));
        assert_eq!(
            version(&h, &format!("my-scope/components/{id}")),
            want,
            "{id} {flag}"
        );
    }
}

#[test]
fn an_exact_version_tags_a_new_component() {
    let h = semver_workspace();
    h.write("components/exact2/exact-new.js", FOO_FIXTURE);
    h.bit("add components/exact2 -i components/exact-new");
    h.bit("tag components/exact-new@5.12.10 --unmodified");
    assert_eq!(version(&h, "my-scope/components/exact-new"), "5.12.10");
}

#[test]
fn a_dependent_gets_a_patch_bump() {
    let h = semver_workspace();
    h.write("components/dependency/dependency.js", FOO_FIXTURE);
    h.write(
        "components/dependent/dependent.js",
        "const foo = require('@my-scope/components.dependency');",
    );
    h.bit("add components/dependency components/dependent -n components");
    h.bit("link");
    h.bit("tag");
    h.bit("tag components/dependency --unmodified --major");
    for (id, want) in [("dependency", "1.0.0"), ("dependent", "0.0.2")] {
        let e = h.listed(&format!("my-scope/components/{id}"));
        assert_eq!(e["localVersion"], want, "{e}");
        assert_eq!(e["currentVersion"], want, "{e}");
        assert_eq!(e["remoteVersion"], "N/A", "{e}");
    }
}

#[test]
fn an_empty_message_tags() {
    let h = Helper::new();
    h.populate(1);
    h.bit(r#"tag -m """#);
    assert_eq!(version(&h, "my-scope/comp1"), "0.0.1");
}

#[test]
fn a_new_dependent_is_counted_once() {
    let h = Helper::new();
    h.write(
        "components/comp1/comp1.js",
        "module.exports = { test: true };",
    );
    h.bit("add components/comp1 -i components/comp1");
    h.bit("tag");
    h.write(
        "components/comp1/comp1.js",
        "module.exports = { test: true, modified: true };",
    );
    h.write(
        "components/comp2/comp2.js",
        "const comp1 = require('@my-scope/components.comp1');",
    );
    h.bit("add components/comp2 -i components/comp2");
    h.bit("link");
    h.bit("tag");
    assert_eq!(version(&h, "my-scope/components/comp1"), "0.0.2");
    assert_eq!(version(&h, "my-scope/components/comp2"), "0.0.1");
    // comp1 tagged once (0.0.1, 0.0.2): not a third time as comp2's dependency
    assert_eq!(h.listed("my-scope/components/comp1")["stagedVersions"], 2);
}
