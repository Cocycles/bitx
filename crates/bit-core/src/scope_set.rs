//! `bitx scope set <scope> [pattern]` (legacy scope-set.cmd.ts): the workspace's default scope in workspace.jsonc
//! (comments and the rest of the file as written) and the new components that used the previous one, or - with a
//! pattern - the default scope of those new components in .bitmap.

use anyhow::{bail, Result};
use serde_json::Value;

use crate::models::{ensure_valid_scope_name, ComponentId};
use crate::workspace::{Workspace, WORKSPACE_JSONC};

/// The workspace's default scope set to `scope`; new components on the previous default scope follow it in .bitmap.
/// Returns the previous default scope.
pub fn set_default_scope(ws: &Workspace, scope: &str) -> Result<String> {
    let old = ws.default_scope()?.unwrap_or_default();
    if old == scope {
        bail!("the default-scope is already set as \"{scope}\", nothing to change");
    }
    ensure_valid_scope_name(scope)?;
    let path = ws.root.join(WORKSPACE_JSONC);
    let src = std::fs::read_to_string(&path)?;
    std::fs::write(
        &path,
        crate::workspace::jsonc::set_string(
            &src,
            &["teambit.workspace/workspace", "defaultScope"],
            scope,
        )?,
    )?;
    if !ws.is_manifest_mode() {
        let mut bitmap = ws.bitmap()?;
        let mut changed = false;
        for e in bitmap
            .entries
            .iter_mut()
            .filter(|e| e.is_new() && e.default_scope() == old)
        {
            e.value["defaultScope"] = Value::String(scope.to_string());
            changed = true;
        }
        if changed {
            ws.write_bitmap(&bitmap)?;
        }
    }
    Ok(old)
}

/// The default scope of the new components `pattern` matches set to `scope` in .bitmap (legacy
/// setDefaultScopeToComponents: versioned components keep theirs). Returns the components changed.
pub fn set_components_scope(
    ws: &Workspace,
    scope: &str,
    pattern: &str,
) -> Result<Vec<ComponentId>> {
    ensure_valid_scope_name(scope)?;
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching_any(ws, &bitmap.entries, pattern)?;
    let mut changed = Vec::new();
    for e in bitmap
        .entries
        .iter_mut()
        .filter(|e| ids.contains(&e.id()) && e.is_new())
    {
        e.value["defaultScope"] = Value::String(scope.to_string());
        changed.push(e.id());
    }
    if changed.is_empty() {
        let all: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        bail!(
            "unable to set default-scope for the following components, as they are not new:\n{}",
            all.join(", ")
        );
    }
    ws.write_bitmap(&bitmap)?;
    Ok(changed)
}
