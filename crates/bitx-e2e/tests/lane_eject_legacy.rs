//! `bit lane eject` (e2e/harmony/lanes/lane-eject.e2e.ts): deleting a component from the current lane and installing
//! it as a package from main. Assertions are on state (`.bitmap`, `status --json`) and exit codes.
//!
//! Skipped:
//! - eject components with dependencies after export (7 its: successful eject message, the package in workspace.jsonc,
//!   soft-removed on the lane, the package in node_modules, the component files deleted, no status issues, the scope
//!   objects kept): the whole describe runs against legacy's private Verdaccio registry (`NpmCiRegistry`), which the
//!   tag publishes the components' packages to and `lane eject` installs from. Unlike `bit eject`, legacy's
//!   `lane eject` has no `--skip-dependency-installation` (`LanesMain.eject` always installs), so it can't be ported
//!   without a registry serving the package. (bitx has no `lane eject` yet either.)

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// bit lane command › eject when there is no main version › should throw an error saying it has no main version.
/// (Legacy's `BitError`: `unable to eject "<id>" as it has no main version`; the check runs before anything is
/// deleted, so the component stays in the workspace and on the lane.)
#[test]
#[ignore = "bitx missing: `lane eject`"]
fn lane_eject_without_a_main_version_fails() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let bitmap = h.bitmap();
    let out = h.fails("lane eject comp1");
    assert!(
        out.contains("no main version"),
        "not the no-main-version error:\n{out}"
    );
    assert_eq!(h.bitmap(), bitmap, ".bitmap changed");
    assert!(h.path("comp1/index.js").is_file());
    let status = h.status();
    assert!(
        status["locallySoftRemoved"]
            .as_array()
            .map_or(true, Vec::is_empty),
        "{status}"
    );
}
