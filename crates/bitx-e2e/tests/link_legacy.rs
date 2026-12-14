//! `bit link --target` (e2e/harmony/link.e2e.ts): linking components (all, or a pattern's) into another directory's
//! node_modules, and with `--peers` the components' peer dependencies too. Assertions are on the target directory.
//!
//! Translation notes:
//! - `globalBitTempDir()` (a fresh temp directory): a directory under the case's root.
//! - `populateComponents(2)`: comp1 -> comp2 by package name, added, linked and compiled.
//! - `create react button --env teambit.react/react` + `install` (public npm) as legacy's.

#[allow(unused_imports)]
use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;
use std::path::PathBuf;

const R: &str = "remote-scope";

/// The workspace with comp1, comp2, linked to a target with the pattern `comp1` and to another without a pattern.
fn linked() -> (Helper, PathBuf, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("compile");
    let target = h.root.join("target-pattern");
    let all = h.root.join("target-all");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&all).unwrap();
    h.bit(&format!("link comp1 --target={}", target.display()));
    h.bit(&format!("link --target={}", all.display()));
    (h, target, all)
}

/// linking components to a target, with and without a pattern › should link the scecified component to the target
/// directory.
#[test]
fn links_the_specified_component_to_the_target() {
    let (_h, target, _) = linked();
    assert!(target.join(format!("node_modules/@{R}/comp1")).exists());
}

/// … › should not link the not specified component to the target directory.
#[test]
fn does_not_link_other_components_to_the_target() {
    let (_h, target, _) = linked();
    assert!(!target.join(format!("node_modules/@{R}/comp2")).exists());
}

/// … › without a pattern, it should link every component to the target directory.
#[test]
fn without_a_pattern_links_every_component() {
    let (_h, _, all) = linked();
    assert!(all.join(format!("node_modules/@{R}/comp1")).exists());
    assert!(all.join(format!("node_modules/@{R}/comp2")).exists());
}

/// A react button created with the react env, installed, linked to a target with `--peers`.
fn linked_with_peers() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    no_bit_cloud(&h);
    h.bit("create react button --env teambit.react/react");
    h.bit("install");
    let target = h.root.join("target-peers");
    std::fs::create_dir_all(&target).unwrap();
    h.bit(&format!("link --target={} --peers", target.display()));
    (h, target)
}

/// linking to a target including peers › should link the components to the target directory.
#[test]
fn peers_links_the_components() {
    let (_h, target) = linked_with_peers();
    assert!(target.join(format!("node_modules/@{R}")).exists());
}

/// linking to a target including peers › should link the peers of the component components to the target directory.
#[test]
fn peers_links_the_peer_dependencies() {
    let (_h, target) = linked_with_peers();
    assert!(target.join("node_modules/react").exists());
    assert!(target.join("node_modules/react-dom").exists());
}
