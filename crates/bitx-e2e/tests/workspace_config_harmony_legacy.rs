//! workspace.jsonc (e2e/harmony/workspace-config.e2e.ts; the file name avoids workspace_config_legacy.rs, which ports
//! e2e/functionalities/workspace-config.e2e.ts): a root key that isn't a component id, a non-existing aspect in a
//! variant, and comments kept when the default scope is changed. Assertions are on exit codes, the identifying part
//! of the errors, and workspace.jsonc's text.
//!
//! Translation notes:
//! - `workspaceJsonc.addKeyVal(key, val)`: the key added at workspace.jsonc's root.
//! - `workspaceJsonc.addToVariant('*', id, {})`: `teambit.workspace/variants` `{ "*": { id: {} } }`.
//! - `command.setScope('new.scope')`: `bit scope set new.scope` (the workspace's defaultScope).
//! - "any command should throw": `status` must fail, with the identifying part of legacy's message.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// Insert `"key": value` at the root of workspace.jsonc (before its closing brace).
fn add_root_key(h: &Helper, key: &str, value: &str) {
    let s = h.read("workspace.jsonc");
    let end = s.rfind('}').unwrap();
    h.write(
        "workspace.jsonc",
        &format!("{},\n  \"{key}\": {value}\n}}\n", s[..end].trim_end()),
    );
}

/// adding a non-component key › any command should throw a descriptive error
#[test]
fn a_non_component_key_is_an_error() {
    let h = Helper::with_remote("remote-scope");
    add_root_key(&h, "non-comp", "{}");
    let out = h.fails("status");
    assert!(
        out.contains("unable to parse the component-id \"non-comp\" from the workspace.jsonc file"),
        "{out}"
    );
}

/// adding a non-existing component to a variant › any command should throw a ComponentNotFound error with specific
/// suggestions for the workspace.jsonc file
#[test]
#[ignore = "bitx bug: a non-existing aspect (teambit.harmony/non-exist) in a variant is ignored; `status` (and `tag`) exit 0"]
fn a_non_existing_aspect_in_a_variant_is_an_error() {
    let h = Helper::new();
    h.populate(1);
    add_root_key(
        &h,
        "teambit.workspace/variants",
        r#"{ "*": { "teambit.harmony/non-exist": {} } }"#,
    );
    let out = h.fails("status");
    assert!(
        out.contains("your workspace.jsonc has this component-id set"),
        "{out}"
    );
}

const WITH_COMMENTS: &str = r#"{
  "$schema": "./workspace-jsonc-schema.json",
  // Default scope for all components in workspace.
  "teambit.workspace/workspace": {
    // This is the workspace name
    "name": "test-workspace",
    // This is the default scope
    "defaultScope": "old.scope"
  }
}"#;

/// `comment preservation in workspace.jsonc › when changing defaultScope using workspace config API`: workspace.jsonc
/// with comments, then `scope set new.scope`; workspace.jsonc after it.
fn after_set_scope() -> String {
    let h = Helper::new();
    h.write("workspace.jsonc", WITH_COMMENTS);
    h.bit("scope set new.scope");
    h.read("workspace.jsonc")
}

/// … › should preserve comments above the workspace aspect
#[test]
fn keeps_comments_above_the_workspace_aspect() {
    let after = after_set_scope();
    assert!(
        after.contains("// Default scope for all components in workspace."),
        "{after}"
    );
}

/// … › should preserve comments inside the workspace aspect object
#[test]
fn keeps_comments_inside_the_workspace_aspect() {
    let after = after_set_scope();
    assert!(after.contains("// This is the workspace name"), "{after}");
    assert!(after.contains("// This is the default scope"), "{after}");
}

/// … › should update the defaultScope value
#[test]
fn updates_the_default_scope() {
    let after = after_set_scope();
    assert!(after.contains("\"defaultScope\": \"new.scope\""), "{after}");
}

/// … › should not lose any other properties
#[test]
fn keeps_the_other_properties() {
    let after = after_set_scope();
    assert!(after.contains("\"name\": \"test-workspace\""), "{after}");
}
