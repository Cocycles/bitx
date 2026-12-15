//! `bitx revert <pattern> <to>` (legacy `bit revert`): a version's files over the workspace's, the
//! component's version kept - undoing file changes without moving through history (checkout moves).

use anyhow::{anyhow, Result};

use crate::checkout::{CheckoutReport, Strategy, To};
use crate::models::ModelComponent;
use crate::repo::Repository;
use crate::workspace::Workspace;

/// `to`: `main` (the head on main) or a version (tag or snap hash) of each matched component.
pub fn revert(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    pattern: &str,
    to: &str,
) -> Result<CheckoutReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    // `main`: its latest head, fetched first (like checkout head); offline, what the local scope has
    if to == "main" {
        let _ = crate::checkout::fetch_main_heads(ws, remote, &bitmap, &|id| ids.contains(id));
    }
    let mut targets = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let entry = bitmap
            .entries
            .iter()
            .find(|e| e.id() == id)
            .expect("matched");
        let Some(model) = ModelComponent::load(&repo, &id)? else {
            skipped.push((id, "new: it has no versions to revert to".to_string()));
            continue;
        };
        let Some(from) = model.resolve(entry.version()) else {
            skipped.push((
                id,
                format!("its version {} isn't in the local scope", entry.version()),
            ));
            continue;
        };
        let target = if to == "main" {
            model.head()
        } else {
            model.resolve(to)
        };
        let Some(target) = target else {
            skipped.push((
                id,
                if to == "main" {
                    "no head on main".to_string()
                } else {
                    format!("no version {to}")
                },
            ));
            continue;
        };
        targets.push((id, from, target));
    }
    if targets.is_empty() && skipped.is_empty() {
        return Err(anyhow!("no workspace component matches \"{pattern}\""));
    }
    let mut report = crate::checkout::write_versions_keeping_bitmap(
        ws,
        remote,
        &targets,
        To::Reset,
        Strategy::None,
    )?;
    report.skipped.extend(skipped);
    Ok(report)
}
