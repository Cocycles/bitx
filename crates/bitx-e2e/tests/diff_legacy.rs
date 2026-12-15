//! `bit diff` (e2e/commands/diff.e2e.ts): the cases status_deps.rs's diff section (`// e2e/commands/diff.e2e.ts`)
//! doesn't already assert. Covered there: no modified components, a non-existent component/version, a new
//! component's diff (status-harmony section), the tagged no-diff, the modified diff and its inner-directory run, the
//! several-components diff with and without ids, a replaced file (statuses, `mainFile`/`files` fields), version to
//! version and version to workspace diffs, the ai-agent flags (`--name-only`, `--stat`, `--file`, `--files-only`,
//! `--configs-only`, `--json` variants, mutually exclusive flags) and `--parent`'s content.
//! Here: the diff headers legacy asserts (`--- foo.js (0.0.1 original)`, `--- Main File …`, `--- Files …` with
//! `- [ foo.js ]`, `--parent`'s `(<parent snap>)` and `(no parent)`), `--parent` of a soft-deleted component's
//! no-diff, and the git_path case.
//!
//! Translation notes: bitx's human diff output is laid out differently, so headers are asserted on `diff --json`'s
//! `diffOutput` texts, which carry legacy's headers verbatim (legacy builds its printed diff from the same strings).

use crate::common;

use common::*;

const BAR_FOO_V1: &str = "module.exports = function foo() { return 'got foo'; };\n";
const BAR_FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };\n";
const BAR_FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; };\n";
const BAR_FOO_V4: &str = "module.exports = function foo() { return 'got foo v4'; };\n";

fn bar_foo_with(h: &Helper, body: &str) {
    h.write("bar/foo.js", body);
    h.bit("add bar -i bar/foo");
}

/// All the diffOutput text of a `diff --json` result.
fn diff_text(v: &Value) -> String {
    let mut s = String::new();
    for c in v.as_array().into_iter().flatten() {
        for key in ["filesDiff", "fieldsDiff"] {
            for f in c[key].as_array().into_iter().flatten() {
                s.push_str(f["diffOutput"].as_str().unwrap_or_default());
                s.push('\n');
            }
        }
    }
    s
}

/// The `diffOutput` of one field (`mainFile`, `files`).
fn field_text(v: &Value, field: &str) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["fieldsDiff"].as_array().cloned().unwrap_or_default())
        .filter(|f| f["fieldName"] == field)
        .map(|f| f["diffOutput"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn head(h: &Helper, id: &str) -> String {
    let out = h.bit(&format!("cat-component {id}"));
    let v: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    v["head"].as_str().unwrap().to_string()
}

/// when a file is deleted and another is added: foo.js tagged 0.0.1, then replaced by foo2.js (the main file).
fn replaced_file() -> Helper {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag");
    h.write("bar/foo2.js", BAR_FOO_V2);
    h.remove("bar/foo.js");
    h.bit("add bar -i bar/foo -m bar/foo2.js");
    h.bit("status");
    h
}

/// diff with --parent: 0.0.1, 0.0.2 tagged, then two snaps; their hashes.
fn with_snaps(h: &Helper) -> (String, String) {
    bar_foo_with(h, BAR_FOO_V1);
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V2);
    h.bit("tag");
    h.write("bar/foo.js", BAR_FOO_V3);
    h.bit("snap");
    let first = head(h, "bar/foo");
    h.write("bar/foo.js", BAR_FOO_V4);
    h.bit("snap");
    (first, head(h, "bar/foo"))
}

/// and component was modified › should indicate the original files with --- / the modified files with +++
#[test]
fn a_modified_file_has_original_and_modified_headers() {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag --ver 0.0.5");
    h.write("bar/foo.js", BAR_FOO_V2);
    let t = diff_text(&h.json("diff bar/foo"));
    assert!(t.contains("--- foo.js (0.0.5 original)"), "{t}");
    assert!(t.contains("+++ foo.js (0.0.5 modified)"), "{t}");
}

/// when git path is configured incorrectly › should throw an error GitNotFound
#[test]
#[ignore = "by design: bitx diffs natively and never runs a git executable, so git_path isn't read"]
fn a_wrong_git_path_fails_the_diff() {
    let h = Helper::new();
    bar_foo_with(&h, BAR_FOO_V1);
    h.bit("tag --ver 0.0.5");
    h.write("bar/foo.js", BAR_FOO_V2);
    h.bit("config set git_path /non/exist/location");
    let out = h.fails("diff bar/foo");
    assert!(out.contains("git executable not found"), "{out}");
}

/// when a file is deleted and another is added › should indicate the deleted files as deleted
#[test]
fn a_deleted_file_has_original_and_modified_headers() {
    let t = diff_text(&replaced_file().json("diff bar/foo"));
    assert!(
        t.contains("--- foo.js (0.0.1 original)") && t.contains("+++ foo.js (0.0.1 modified)"),
        "{t}"
    );
    assert!(t.contains(&format!("-{BAR_FOO_V1}")), "{t}");
}

/// when a file is deleted and another is added › should indicate the added files as added
#[test]
fn an_added_file_has_original_and_modified_headers() {
    let t = diff_text(&replaced_file().json("diff bar/foo"));
    assert!(
        t.contains("--- foo2.js (0.0.1 original)") && t.contains("+++ foo2.js (0.0.1 modified)"),
        "{t}"
    );
    assert!(t.contains(&format!("+{BAR_FOO_V2}")), "{t}");
}

/// when a file is deleted and another is added › other fields diff › should indicate that the mainFile was changed
#[test]
fn the_main_file_field_diff_against_the_workspace() {
    let t = field_text(&replaced_file().json("diff bar/foo"), "mainFile");
    assert!(
        t.contains("--- Main File (0.0.1 original)")
            && t.contains("+++ Main File (0.0.1 modified)"),
        "{t}"
    );
    assert!(t.contains("- foo.js") && t.contains("+ foo2.js"), "{t}");
}

/// when a file is deleted and another is added › other fields diff › should indicate that the files array were changed
#[test]
fn the_files_field_diff_against_the_workspace() {
    let t = field_text(&replaced_file().json("diff bar/foo"), "files");
    assert!(
        t.contains("--- Files (0.0.1 original)") && t.contains("+++ Files (0.0.1 modified)"),
        "{t}"
    );
    assert!(
        t.contains("- [ foo.js ]") && t.contains("+ [ foo2.js ]"),
        "{t}"
    );
}

/// running bit diff between the previous version and the last version › other fields diff › should indicate that the
/// files array were changed
#[test]
fn the_files_field_diff_between_versions() {
    let h = replaced_file();
    h.bit("tag");
    let t = field_text(&h.json("diff bar/foo 0.0.1 0.0.2"), "files");
    assert!(
        t.contains("--- Files (0.0.1)") && t.contains("+++ Files (0.0.2)"),
        "{t}"
    );
    assert!(
        t.contains("- [ foo.js ]") && t.contains("+ [ foo2.js ]"),
        "{t}"
    );
}

/// running bit diff between the previous version and the last version › deleted / added files' headers, mainFile
#[test]
fn replaced_file_headers_between_versions() {
    let h = replaced_file();
    h.bit("tag");
    let j = h.json("diff bar/foo 0.0.1 0.0.2");
    let t = diff_text(&j);
    assert!(
        t.contains("--- foo.js (0.0.1)") && t.contains("+++ foo.js (0.0.2)"),
        "{t}"
    );
    assert!(
        t.contains("--- foo2.js (0.0.1)") && t.contains("+++ foo2.js (0.0.2)"),
        "{t}"
    );
    let m = field_text(&j, "mainFile");
    assert!(m.contains("- foo.js") && m.contains("+ foo2.js"), "{m}");
}

/// diff with --parent › when the version is a tag › the diff between the tag and its parent tag (headers)
#[test]
fn parent_of_a_tag_names_the_parent_tag() {
    let h = Helper::new();
    with_snaps(&h);
    let t = diff_text(&h.json("diff bar/foo 0.0.2 --parent"));
    assert!(
        t.contains("--- foo.js (0.0.1)") && t.contains("+++ foo.js (0.0.2)"),
        "{t}"
    );
}

/// diff with --parent › when the parent is a snap / when no version is specified (headers name both snaps)
#[test]
fn parent_of_a_snap_names_both_snaps() {
    let h = Helper::new();
    let (first, second) = with_snaps(&h);
    for args in [
        format!("bar/foo {second} --parent"),
        "bar/foo --parent".to_string(),
    ] {
        let t = diff_text(&h.json(&format!("diff {args}")));
        assert!(t.contains(&format!("--- foo.js ({first})")), "{args}: {t}");
        assert!(t.contains(&format!("+++ foo.js ({second})")), "{args}: {t}");
    }
}

/// diff with --parent › when the version is the first version › should show all files as added (`(no parent)`)
#[test]
fn parent_of_the_first_version_says_no_parent() {
    let h = Helper::new();
    with_snaps(&h);
    let j = h.json("diff bar/foo 0.0.1 --parent");
    assert_eq!(j[0]["hasDiff"], true, "{j}");
    let t = diff_text(&j);
    assert!(
        t.contains("--- foo.js (no parent)") && t.contains("+++ foo.js (0.0.1)"),
        "{t}"
    );
}

/// diff with --parent › when the parent has identical content › skip identical ancestors (headers)
#[test]
fn parent_over_an_identical_snap_names_the_first_different_ancestor() {
    let h = Helper::new();
    let (first, _) = with_snaps(&h);
    h.bit("tag --unmodified");
    let t = diff_text(&h.json("diff bar/foo 0.0.3 --parent"));
    assert!(
        t.contains(&format!("--- foo.js ({first})")) && t.contains("+++ foo.js (0.0.3)"),
        "{t}"
    );
}

/// diff with --parent › when the component is soft-deleted in the workspace › compares the stored versions: no diff
#[test]
fn parent_of_a_soft_deleted_component_has_no_diff() {
    let h = Helper::new();
    with_snaps(&h);
    for _ in 0..3 {
        h.bit("tag --unmodified");
    }
    h.bit("delete bar/foo --silent");
    let j = h.json("diff --parent");
    assert!(
        !diff_text(&j).contains(&format!("-{}", BAR_FOO_V4.trim())),
        "{j}"
    );
    // legacy prints "no diff for" the component
    let entries = j.as_array().cloned().unwrap_or_default();
    assert!(
        entries
            .iter()
            .any(|c| c["id"].as_str().is_some_and(|i| i.contains("bar/foo"))),
        "{j}"
    );
    assert!(entries.iter().all(|c| c["hasDiff"] == false), "{j}");
}

/// diff with --parent › when the only ancestor is a snap with identical content › `(no parent)`, all added
#[test]
fn parent_of_a_tag_over_its_only_identical_snap_says_no_parent() {
    let h = Helper::new();
    h.write("comp2/index.js", r#"console.log("hello");"#);
    h.bit("add comp2");
    h.bit("snap comp2");
    h.bit("tag comp2 --unmodified");
    let j = h.json("diff comp2 0.0.1 --parent");
    assert_eq!(j[0]["hasDiff"], true, "{j}");
    let t = diff_text(&j);
    assert!(
        t.contains("--- index.js (no parent)") && t.contains("+++ index.js (0.0.1)"),
        "{t}"
    );
}
