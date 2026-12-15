//! `bit export` (e2e/commands/export.e2e.ts): the `it` cases not already ported in export_import.rs. That file covers
//! nothing to export (nothing_to_export), multiple versions, imported v1/v2/v3, the PNG file (both cases), exporting
//! an exported component again (a_selected_exported_component_exports_nothing), the older checked-out version's
//! .bitmap and file (exporting_an_older_checked_out_version_keeps_it), the recreated remote (no flag, --all,
//! --all-versions) and re-exporting by name without scope.
//!
//! Translation notes: `bit show` is `show --json`; the shared-group cases run `bit init --bare --shared <group>` as
//! legacy does, the "exported components (1)" as the remote holding the component.

use crate::common;

use common::*;
use std::fs;
use std::process::Command;

const R: &str = "remote-scope";

/// export a component when the checked out version is not the latest.
#[test]
fn show_displays_the_checked_out_version_not_the_latest() {
    let h = Helper::with_remote(R);
    h.write("bar/foo.js", "// v2");
    h.bit("add bar -i bar/foo");
    h.bit("tag --unmodified --ver 2.0.0");
    h.bit("export");
    h.write("bar/foo.js", "// v1");
    h.bit("tag --unmodified --ver 1.0.0");
    h.bit("export");
    let show = h.json("show bar/foo").to_string();
    assert!(show.contains("1.0.0"), "{show}");
    assert!(!show.contains("2.0.0"), "{show}");
}

/// A remote created by `bit init --bare --shared <group>` (the remote directory replaced), bar/foo tagged.
fn shared_remote(group: &str) -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    let dir = h.root.join(R);
    fs::remove_dir_all(&dir).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let out = Command::new(bin())
        .current_dir(&dir)
        .args(["init", "--bare", "--shared", group])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "init --bare --shared: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    h
}

#[test]
#[cfg_attr(
    windows,
    ignore = "by design: a shared scope's group is a Unix group (/etc/group, chown); Windows has none and bitx skips it there"
)]
fn export_to_a_shared_remote_with_an_unknown_group_fails() {
    let h = shared_remote("nonExistGroup");
    let out = h.fails("export");
    assert!(
        out.contains("unable to resolve group id of \"nonExistGroup\""),
        "{out}"
    );
}

#[test]
fn export_to_a_shared_remote_of_the_current_group() {
    let group = String::from_utf8(Command::new("id").arg("-gn").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let h = shared_remote(&group);
    h.bit("export");
    let ids: Vec<String> = h
        .json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, vec![format!("{R}/bar/foo")]);
}
