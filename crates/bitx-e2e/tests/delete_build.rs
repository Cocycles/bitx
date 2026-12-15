//! A component deleted in a `.bitmap` workspace (`bitx delete`: soft-removed, its files gone) until the next tag
//! records the deletion: the workspace's commands leave it out as legacy does (getAllIdsAvailableOnLane) - `build`,
//! `test` and `ci verify` build and test the others only (its capsule has no files: the others' previews would fail
//! on its missing dist) - and `status` shows it pending, under legacy's "soft-removed" heading, never "clean".

use crate::common;

use common::*;

const R: &str = "del-scope";

/// Two standalone components, tagged and exported; `comp2` deleted.
fn deleted_one() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.write("comp1/index.spec.js", "it('comp1', () => {});\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.write("comp2/index.spec.js", "it('comp2', () => {});\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("compile");
    h.bit("tag -m initial");
    h.bit("export");
    h.bit("delete comp2 --silent");
    assert!(!h.path("comp2").exists());
    h
}

#[test]
fn status_shows_a_deleted_component_pending_not_clean() {
    let h = deleted_one();
    let st = h.json("status");
    assert_eq!(
        st["locallySoftRemoved"],
        json!([format!("{R}/comp2")]),
        "{st}"
    );
    let out = h.bit("status");
    assert!(!out.contains("clean"), "{out}");
    assert!(
        out.contains("soft-removed") && out.contains("comp2"),
        "{out}"
    );
    // legacy's text, word for word, in the classic view
    let classic = h.bit("status --classic");
    assert!(
        classic.contains("soft-removed components locally")
            && classic.contains(&format!("{R}/comp2")),
        "{classic}"
    );
    // once the tag records it, it's no longer pending: only its export is
    h.bit("tag -m removal");
    let out = h.bit("status");
    assert!(
        !out.contains("soft-removed") && out.contains("to export"),
        "{out}"
    );
}

#[test]
fn build_test_and_ci_verify_leave_a_deleted_component_out() {
    let h = deleted_one();
    let build = h.bit("build --unmodified");
    assert!(
        build.contains("1 component,") && !build.contains("comp2"),
        "{build}"
    );
    // named, it isn't a workspace component any more
    let named = h.run("build comp2");
    assert!(
        !named.out.contains("2 components, each built"),
        "{}",
        named.out
    );
    let test = h.bit("test --unmodified");
    assert!(!test.contains("comp2"), "{test}");
    let verify = h.run("ci verify");
    assert!(verify.ok, "{}", verify.out);
    assert!(
        verify.out.contains("1 component, each built on its own") && !verify.out.contains("comp2/"),
        "{}",
        verify.out
    );
}
