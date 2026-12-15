//! Export on Harmony (e2e/harmony/export-harmony.e2e.ts): exporting to a re-initialized remote (missing versions),
//! re-exporting after a new tag (history and VersionHistory on the remote, reset after a new tag), and exporting a
//! merge snap when the VersionHistory was never built. Assertions are on state: exit codes, the remote's model
//! objects (`cat-component --scope`, `cat-object --scope`), the local scope.
//!
//! Translation notes:
//! - `ExportMissingVersions` (legacy's error) is the export's failure plus the remote still lacking comp1 at 0.0.2
//!   (nothing exported).
//! - `catVersionHistory(id, remotePath)`: the VersionHistory object of `id` on the remote (its hash is
//!   `sha1("<id>:VersionHistory")`, as legacy's `VersionHistory.hash()`), read with `cat-object --scope`.
//! - `reInitRemoteScope()`: the remote directory deleted and `init --bare` again.
//! - `populateComponents(1, undefined, '-v2')`: comp1's file rewritten with the suffix.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

fn remote_dir(h: &Helper) -> PathBuf {
    h.root.join(R)
}

fn write_comp1(h: &Helper, suffix: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
}

/// `reInitRemoteScope()`.
fn reinit_remote(h: &Helper) {
    fs::remove_dir_all(remote_dir(h)).unwrap();
    h.remote(R);
}

/// `bit cat-component <id> --scope <dir>`, parsed; None when it fails.
fn cat_component_in(h: &Helper, id: &str, scope: Option<&PathBuf>) -> Option<Value> {
    let line = match scope {
        Some(s) => format!("cat-component {id} --scope {}", s.display()),
        None => format!("cat-component {id}"),
    };
    let r = h.run(&line);
    if !r.ok {
        return None;
    }
    serde_json::from_str(&r.out[r.out.find('{')?..]).ok()
}

fn sha1(s: &str) -> String {
    let mut child = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)[..40].to_string()
}

/// `catVersionHistory(id, remotePath)`.
fn remote_version_history(h: &Helper, id: &str) -> Value {
    let hash = sha1(&format!("{id}:VersionHistory"));
    let out = h.bit(&format!(
        "cat-object {hash} --scope {}",
        remote_dir(h).display()
    ));
    serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap()
}

// ---------------------------------------------------------------- export, re-init the remote scope, tag and export

fn exported_then_remote_reinit() -> Helper {
    let h = Helper::with_remote(R);
    write_comp1(&h, "");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    reinit_remote(&h);
    write_comp1(&h, "-v2");
    h.bit("tag");
    h
}

/// export functionality on Harmony › export, re-init the remote scope, tag and export › should throw
/// ExportMissingVersions error on export.
#[test]
fn export_to_a_reinitialized_remote_fails_on_missing_versions() {
    let h = exported_then_remote_reinit();
    let r = h.run("export");
    assert!(!r.ok, "export succeeded: {}", r.out);
    let remote = cat_component_in(&h, &format!("{R}/comp1"), Some(&remote_dir(&h)));
    assert!(remote.is_none(), "comp1 on the remote: {remote:?}");
}

/// … › should enable exporting with --all-versions flag.
#[test]
fn export_all_versions_to_a_reinitialized_remote() {
    let h = exported_then_remote_reinit();
    h.bit("export --all-versions");
    let remote = cat_component_in(&h, &format!("{R}/comp1"), Some(&remote_dir(&h)))
        .expect("comp1 on the remote");
    assert!(
        remote["versions"]["0.0.1"].is_string() && remote["versions"]["0.0.2"].is_string(),
        "{remote}"
    );
}

// ---------------------------------------------------------------- export, tag and export

fn exported_twice() -> Helper {
    let h = Helper::with_remote(R);
    write_comp1(&h, "");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    write_comp1(&h, "-v2");
    h.bit("tag");
    h.bit("export");
    h
}

/// … › export, tag and export › should not delete the first version.
#[test]
fn exporting_again_keeps_the_first_version() {
    let h = exported_twice();
    assert!(cat_component_in(&h, "comp1@0.0.1", None).is_some());
}

/// … › export, tag and export › should update the VersionHistory on the remote.
#[test]
fn exporting_again_updates_the_remote_version_history() {
    let h = exported_twice();
    let vh = remote_version_history(&h, &format!("{R}/comp1"));
    assert_eq!(vh["versions"].as_array().map(Vec::len), Some(2), "{vh}");
}

/// … › export, tag and export › should enable un-tagging after a new tag.
#[test]
fn reset_after_a_new_tag_succeeds() {
    let h = exported_twice();
    write_comp1(&h, "-v3");
    h.bit("tag");
    h.bit("reset comp1");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

// ---------------------------------------------------------------- when version history is out of date

/// … › when version history is out of date › bit export should not throw about missing data.
#[test]
fn exporting_a_merge_snap_with_a_stale_version_history() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    write_comp1(&h, "");
    h.bit("add comp1");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    h.bit("export");
    h.bit("switch lane-a -x");
    h.bit("lane merge lane-b -x");
    h.bit("snap --unmodified");
    h.bit("export");
}
