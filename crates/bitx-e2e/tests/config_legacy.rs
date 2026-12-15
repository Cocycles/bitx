//! `bit config` (e2e/commands/config.e2e.ts): set/get/del of a global config, and configs saved in the workspace
//! (`--local-track`, workspace.jsonc) or the local scope (`--local`, scope.json), listed by `config list --origin
//! <workspace|scope> --json`, read by `config get` with precedence over the global value, and deleted.
//!
//! Each case has its own HOME, so the global config is private to it (legacy's suite deletes `shared-conf` after).
//! Translation notes: "added configuration successfully" / "deleted successfully" are asserted as successful exits
//! plus the value read back; `config get` of a key that isn't set prints nothing and exits 0 in legacy
//! (`ConfigGet.report` returns `value || ''`), so legacy's suite runs it with `runCmd` (which throws on failure).

use crate::common;

use common::*;

/// `config list --origin <origin> --json` (legacy's `listConfigLocally`).
fn list_locally(h: &Helper, origin: &str) -> Value {
    h.json(&format!("config list --origin {origin}"))
}

/// set, get, delete configs › should set the config correctly
#[test]
fn set_saves_the_config() {
    let h = Helper::new();
    h.bit("config set conf.key conf.value");
    assert_eq!(h.bit("config get conf.key").trim(), "conf.value");
}

/// set, get, delete configs › should get the config correctly
#[test]
fn get_reads_the_config() {
    let h = Helper::new();
    h.bit("config set conf.key conf.value");
    let out = h.bit("config get conf.key");
    assert!(out.contains("conf.value\n"), "{out:?}");
}

/// set, get, delete configs › should delete the config correctly
#[test]
fn del_deletes_the_config() {
    let h = Helper::new();
    h.bit("config set conf.key conf.value");
    h.bit("config get conf.key");
    h.bit("config del conf.key");
    let val = h.bit("config get conf.key");
    assert!(!val.contains("conf.value"), "{val}");
}

fn local_track() -> Helper {
    let h = Helper::new();
    h.bit("config set local.ws hello-ws --local-track");
    h
}

/// saving config in the local workspace › should save to the workspace when using "--local-track"
#[test]
fn local_track_saves_to_the_workspace() {
    let h = local_track();
    let list = list_locally(&h, "workspace");
    assert!(list.get("local.ws").is_some(), "{list}");
}

/// saving config in the local workspace › should be available for config-get
#[test]
fn a_workspace_config_is_read_by_get() {
    let h = local_track();
    assert!(h.bit("config get local.ws").contains("hello-ws"));
}

/// saving config in the local workspace › deleting the config › should not list it anymore
#[test]
fn a_deleted_workspace_config_is_not_listed() {
    let h = local_track();
    h.bit("config del local.ws");
    let list = list_locally(&h, "workspace");
    assert!(list.get("local.ws").is_none(), "{list}");
}

/// saving config in the local workspace › deleting the config › should not be available for config-get
#[test]
fn a_deleted_workspace_config_is_not_read_by_get() {
    let h = local_track();
    h.bit("config del local.ws");
    assert!(!h.bit("config get local.ws").contains("hello-ws"));
}

/// saving config in the local workspace › same config in global and workspace › bit config get should return the
/// local one
#[test]
fn the_workspace_config_wins_over_the_global() {
    let h = local_track();
    h.bit("config set shared-conf global-val");
    h.bit("config set shared-conf ws-val --local-track");
    let val = h.bit("config get shared-conf");
    assert!(
        val.contains("ws-val") && !val.contains("global-val"),
        "{val}"
    );
}

fn local_scope() -> Helper {
    let h = Helper::new();
    h.bit("config set local.scope hello-scope --local");
    h
}

/// saving config in the local scope › should save to the scope when using "--local"
#[test]
fn local_saves_to_the_scope() {
    let h = local_scope();
    let list = list_locally(&h, "scope");
    assert!(list.get("local.scope").is_some(), "{list}");
}

/// saving config in the local scope › should be available for config-get
#[test]
fn a_scope_config_is_read_by_get() {
    let h = local_scope();
    assert!(h.bit("config get local.scope").contains("hello-scope"));
}

/// saving config in the local scope › deleting the config › should not list it anymore
#[test]
fn a_deleted_scope_config_is_not_listed() {
    let h = local_scope();
    h.bit("config del local.scope");
    let list = list_locally(&h, "scope");
    assert!(list.get("local.scope").is_none(), "{list}");
}

/// saving config in the local scope › deleting the config › should not be available for config-get
#[test]
fn a_deleted_scope_config_is_not_read_by_get() {
    let h = local_scope();
    h.bit("config del local.scope");
    assert!(!h.bit("config get local.scope").contains("hello-scope"));
}

/// saving config in the local scope › same config in global and scope › bit config get should return the local one
#[test]
fn the_scope_config_wins_over_the_global() {
    let h = local_scope();
    h.bit("config set shared-conf global-val");
    h.bit("config set shared-conf scope-val --local");
    let val = h.bit("config get shared-conf");
    assert!(
        val.contains("scope-val") && !val.contains("global-val"),
        "{val}"
    );
}
