//! Env peer dependencies are installed for created components (e2e/functionalities/env-peer-deps-install.e2e.ts):
//! `bit create react button` installs the env's peers (e.g. `@types/react`), so `bit check-types` works.
//!
//! Translation notes:
//! - `helper.command.create('react', 'button')` is `bit create react button` (installs from the public registry).
//! - `bit check-types should pass without errors`: legacy runs `bit check-types` (no `--strict`) and only requires it
//!   to exit 0 (see `check-types.cmd.ts`: the exit code is 1 only with `--strict`). Same here.
//! - The env (`bitdev.react/react-env`) is a bit.cloud package: installing it needs bit.cloud's registry.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn created_react_button() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("create react button");
    h
}

/// env peer dependencies should be installed for created components › bit create react and then check-types ›
/// should install env peer deps like @types/react in node_modules.
#[test]
#[ignore = "needs: bit.cloud registry for @bitdev/react.react-env (with the harness HOME, no ~/.npmrc, bitx resolves the env but installs only 19 packages, no env and no @types/react, and still exits 0; with a bit.cloud-configured ~/.npmrc it installs node_modules/@types/react)"]
fn create_react_installs_types_react() {
    let h = created_react_button();
    assert!(h.path("node_modules/@types/react").is_dir());
}

/// … › bit check-types should pass without errors.
#[test]
fn create_react_check_types_passes() {
    let h = created_react_button();
    h.bit("check-types");
}
