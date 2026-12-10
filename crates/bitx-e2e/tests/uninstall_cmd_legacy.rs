//! `bit uninstall` (e2e/harmony/uninstall-cmd.e2e.ts): packages removed from the workspace policy are removed from
//! node_modules, the rest stay. Assertions are on node_modules.
//!
//! Translation notes:
//! - `reInitWorkspace`: a fresh workspace (`Helper::new`). `command.uninstall('a b')`: `uninstall a b`.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// The describe's `before`: three packages installed, two uninstalled.
fn uninstalled_ws() -> Helper {
    let h = Helper::new();
    h.bit("install is-positive@1.0.0 is-negative@1.0.0 is-odd@1.0.0");
    h.bit("uninstall is-positive is-negative");
    h
}

/// 'uninstall command' > 'root policies removed' > 'should remove packages from node_modules that were uninstalled'
#[test]
fn uninstalled_packages_removed() {
    let h = uninstalled_ws();
    assert!(!h.path("node_modules/is-positive").exists());
    assert!(!h.path("node_modules/is-negative").exists());
}

/// 'uninstall command' > 'root policies removed' > 'should not remove packages from node_modules that were not
/// uninstalled'
#[test]
fn other_packages_kept() {
    let h = uninstalled_ws();
    assert!(h.path("node_modules/is-odd").exists());
}
