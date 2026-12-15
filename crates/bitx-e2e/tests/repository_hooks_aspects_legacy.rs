//! Repository hooks aspects (e2e/functionalities/repository-hooks-aspects.e2e.ts): an aspect registering
//! `scope.registerOnPreObjectPersist` / `registerOnPostObjectRead` (encrypting objects as they're written, decrypting
//! them as they're read), installed from the registry and `bit use`d by a workspace; tag runs the persist hook, status
//! the read hook.
//!
//! Translation notes: legacy runs this only with `supportNpmCiRegistryTesting` (its Verdaccio `NpmCiRegistry`): the
//! aspect is tagged, exported, published as `@ci/<remote>.repository-hooks-aspect` and installed from there. The
//! harness has such a registry (`common::npm_registry`), but the hooks are JS scope-runtime slots (a Bit aspect's
//! main runtime loaded into legacy's scope) bitx doesn't run, so the case is kept with legacy's assertions, ignored.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// export to remote scope with aspect-based manipulation hooks › when tagging should run the on pre persist hook, then
/// when loading, should run the on pre read hook
#[test]
#[ignore = "bitx missing: running aspects' scope hooks (registerOnPreObjectPersist / registerOnPostObjectRead); publishing and installing the aspect is possible now (common::npm_registry)"]
fn persist_and_read_hooks_run_on_tag_and_status() {
    let h = Helper::with_remote(R);
    // the aspect (createAspect + its main runtime), tagged and exported, is installed from the registry as
    // `@ci/remote-scope.repository-hooks-aspect`
    h.bit(&format!("install @ci/{R}.repository-hooks-aspect"));
    h.populate_in(R, 1);
    h.bit(&format!("use {R}/repository-hooks-aspect"));
    let tag = h.bit("tag");
    assert!(
        tag.contains("on persist run") && tag.contains("Encryption successful"),
        "{tag}"
    );
    let status = h.bit("status");
    assert!(
        status.contains("on read run") && status.contains("Decryption successful"),
        "{status}"
    );
}
