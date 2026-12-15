//! The harness's own guard: a case's stand-in files never land outside its directory, even when bitx linked the
//! path to a package in the user's real ~/.bitx (a runtime's or the store's).

use crate::common;

use common::Helper;
use std::fs;

#[test]
fn a_write_through_a_link_leaving_the_case_stays_in_the_case() {
    let h = Helper::new();
    let outside = h
        .root
        .parent()
        .unwrap()
        .join(format!("bitx-e2e-outside-{}", std::process::id()));
    let _ = fs::remove_dir_all(&outside);
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("package.json"),
        "{\"name\":\"real\",\"main\":\"index.js\"}",
    )
    .unwrap();
    fs::create_dir_all(h.path("node_modules/@teambit")).unwrap();
    common::symlink(&outside, h.path("node_modules/@teambit/ui")).unwrap();

    h.write(
        "node_modules/@teambit/ui/package.json",
        "{\"name\":\"stand-in\"}",
    );

    let real = fs::read_to_string(outside.join("package.json")).unwrap();
    let _ = fs::remove_dir_all(&outside);
    assert_eq!(
        real, "{\"name\":\"real\",\"main\":\"index.js\"}",
        "the linked package was written through"
    );
    assert_eq!(
        h.read("node_modules/@teambit/ui/package.json"),
        "{\"name\":\"stand-in\"}"
    );
    assert!(!fs::symlink_metadata(h.path("node_modules/@teambit/ui"))
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn a_link_inside_the_case_is_still_written_through() {
    let h = Helper::new();
    h.write("comp/index.js", "old");
    fs::create_dir_all(h.path("node_modules/@acme")).unwrap();
    common::symlink(h.path("comp"), h.path("node_modules/@acme/comp")).unwrap();

    h.write("node_modules/@acme/comp/index.js", "new");

    assert_eq!(h.read("comp/index.js"), "new");
}
