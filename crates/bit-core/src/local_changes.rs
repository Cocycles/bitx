//! Unsnapped changes under `switch` and `checkout`: what each component's move does to them (the plan, shown before
//! and after the operation), a refusal when they don't carry over cleanly (git's "your local changes would be
//! overwritten"), and a safety stash of them before anything touches them.
//!
//! The refusal: with no strategy, unsnapped changes that would conflict with the target, or be removed with their
//! component (a head that is a deletion), stop the operation before anything is written - listing the components and
//! files, and the ways on (`snap`, `stash`, `--auto-merge-resolve manual`, `--force-ours`, `--force-theirs`). A
//! strategy keeps what it always did. [`GUARD_OFF_ENV`] turns the guard off: conflicts then stop with the plain
//! "automatic merge failed" (as legacy does), and a deleted component's unsnapped changes go with it (as legacy does).
//!
//! The safety stash: the components with unsnapped changes that the operation writes to, saved in the stash format
//! (`bitx stash list / load`, legacy's too) before anything is written. [`STASH_OFF_ENV`] turns it off.

use serde::Serialize;
use serde_json::json;

use crate::checkout::{Plan, Strategy};
use crate::error::Code;
use crate::heads::VersionGraph;
use crate::models::ComponentId;
use crate::program::BIT;
use crate::repo::Repository;
use crate::workspace::Workspace;

/// `error.reason` of a refusal: unsnapped changes would conflict with the target.
pub const REASON_CONFLICT: &str = "local-changes-conflict";
/// `error.reason` of a refusal: unsnapped changes would be removed (their component's head is a deletion).
pub const REASON_REMOVED: &str = "local-changes-removed";
/// Set (to anything but `0` or empty): no refusal for unsnapped changes - conflicts stop the operation as they did
/// before (legacy's "automatic merge failed"), and a component deleted on the target goes with its unsnapped changes.
pub const GUARD_OFF_ENV: &str = "BITX_NO_LOCAL_CHANGES_GUARD";
/// Set (to anything but `0` or empty): no safety stash before `switch` / `checkout` touch unsnapped changes.
pub const STASH_OFF_ENV: &str = "BITX_NO_SAFETY_STASH";

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "0")
}

/// One component's move, planned before anything is written.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentPlan {
    pub id: String,
    /// the version the workspace is at (empty: new to the workspace)
    pub from: String,
    /// the version it goes to
    pub to: String,
    /// `to` is an ancestor of `from`: the component goes back to an older version
    pub older: bool,
    /// its files with unsnapped changes: modified, added or deleted since `from`
    pub unsnapped: Vec<String>,
    /// the unsnapped changes stay - merged into `to`, or kept as they are (false: the strategy drops them)
    pub carried: bool,
    /// files whose unsnapped changes conflict with `to`
    pub conflicts: Vec<String>,
    /// files removed from the workspace
    pub removed: Vec<String>,
    /// files written (the conflicts aside)
    pub changed: Vec<String>,
    /// the whole component leaves the workspace (its head on the target is a deletion)
    pub component_removed: bool,
}

impl ComponentPlan {
    /// A component whose head is a deletion: it leaves the workspace with its files.
    pub(crate) fn removal(id: &ComponentId, from: String, to: String, unsnapped: Vec<String>, mut removed: Vec<String>) -> Self {
        removed.sort();
        ComponentPlan { id: id.to_string(), from, to, older: false, carried: false, unsnapped, conflicts: Vec::new(), removed, changed: Vec::new(), component_removed: true }
    }

    /// Something worth a line of its own in the plan: unsnapped changes, a conflict, a removal, or going back.
    pub fn is_notable(&self) -> bool {
        self.older || !self.unsnapped.is_empty() || !self.conflicts.is_empty() || self.component_removed
    }
}

/// Each planned component as the plan shows it. `older`: the target is an ancestor of the workspace's version (its
/// history walked for the components that move only).
pub(crate) fn summarize(repo: &Repository, plans: &[Plan], strategy: Strategy) -> Vec<ComponentPlan> {
    plans
        .iter()
        .map(|p| {
            let older = match &p.from_hash {
                Some(from) if *from != p.to_hash && !p.to_hash.is_empty() => VersionGraph::load(repo, &p.id).and_then(|g| g.ancestors(from)).is_ok_and(|a| a.contains(&p.to_hash)),
                _ => false,
            };
            // `--force-theirs` writes the target's files over them; `theirs` does too for a component that conflicts
            let dropped = strategy == Strategy::ForceTheirs || (strategy == Strategy::Theirs && !p.conflicts.is_empty());
            ComponentPlan {
                id: p.id.to_string(),
                from: p.from.clone(),
                to: p.to.clone(),
                older,
                unsnapped: p.local_changes.clone(),
                carried: !p.local_changes.is_empty() && !dropped,
                conflicts: p.conflicts.clone(),
                removed: p.writes.iter().filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect(),
                changed: p.writes.iter().filter(|(f, c)| c.is_some() && !p.conflicts.contains(f)).map(|(f, _)| f.clone()).collect(),
                component_removed: false,
            }
        })
        .collect()
}

/// Why an operation stops before writing anything: unsnapped changes that don't carry over cleanly.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    /// [`REASON_CONFLICT`] or [`REASON_REMOVED`]
    pub reason: &'static str,
    /// where the operation was going (`main`, `lane x/y`, `head`...)
    pub target: String,
    /// the components whose unsnapped changes would conflict or be removed
    pub components: Vec<ComponentPlan>,
}

/// The refusal for `plan`, if its unsnapped changes would conflict (no strategy to resolve them) or be removed with
/// their component. None with a strategy, or with [`GUARD_OFF_ENV`] set.
pub fn check(plan: &[ComponentPlan], strategy: Strategy, target: &str) -> Option<Refusal> {
    if strategy != Strategy::None || env_on(GUARD_OFF_ENV) {
        return None;
    }
    let hit: Vec<ComponentPlan> = plan.iter().filter(|c| !c.conflicts.is_empty() || (c.component_removed && !c.unsnapped.is_empty())).cloned().collect();
    if hit.is_empty() {
        return None;
    }
    let reason = if hit.iter().any(|c| !c.conflicts.is_empty()) { REASON_CONFLICT } else { REASON_REMOVED };
    Some(Refusal { reason, target: target.to_string(), components: hit })
}

/// `from → to` with a mark when it goes back (the plan's and the refusal's).
pub fn versions_line(c: &ComponentPlan) -> String {
    let short = |v: &str| if v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()) { v[..7].to_string() } else { v.to_string() };
    let mut s = if c.from.is_empty() { format!("new · {}", short(&c.to)) } else { format!("{} → {}", short(&c.from), short(&c.to)) };
    if c.older {
        s.push_str("  ⚠ older");
    }
    s
}

/// The counts under a component's plan line: `15 unsnapped files carried · 4 conflicts · 7 files removed · 30 files
/// changed`.
pub fn counts_line(c: &ComponentPlan) -> String {
    let n = |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
    let mut parts = Vec::new();
    if !c.unsnapped.is_empty() {
        let what = if c.component_removed { "removed with it" } else if c.carried { "carried" } else { "dropped" };
        parts.push(format!("{} {what}", n(c.unsnapped.len(), "unsnapped file", "unsnapped files")));
    }
    if !c.conflicts.is_empty() {
        parts.push(n(c.conflicts.len(), "conflict", "conflicts"));
    }
    if c.component_removed {
        parts.push("component removed (deleted on the target)".into());
    } else {
        if !c.removed.is_empty() {
            parts.push(n(c.removed.len(), "file removed", "files removed"));
        }
        if !c.changed.is_empty() {
            parts.push(n(c.changed.len(), "file changed", "files changed"));
        }
    }
    parts.join(" · ")
}

impl Refusal {
    pub fn message(&self) -> String {
        let n = self.components.len();
        let comps = if n == 1 { "1 component".to_string() } else { format!("{n} components") };
        let head = if self.reason == REASON_CONFLICT {
            format!("automatic merge failed: your unsnapped changes in {comps} don't carry over to {} cleanly:", self.target)
        } else {
            format!("your unsnapped changes in {comps} would be removed: deleted on {}:", self.target)
        };
        let mut lines = vec![head];
        for c in &self.components {
            lines.push(format!("  {}  {}", c.id, versions_line(c)));
            if !c.conflicts.is_empty() {
                lines.push(format!("    conflicts: {}", c.conflicts.join(", ")));
            }
            if c.component_removed {
                lines.push(format!("    unsnapped, would be removed: {}", c.unsnapped.join(", ")));
            }
        }
        lines.push("nothing was written. to go on:".into());
        lines.push(format!("  {BIT} snap                          snap your changes first"));
        lines.push(format!("  {BIT} stash save                    put them aside ({BIT} stash load brings them back)"));
        if self.reason == REASON_CONFLICT {
            lines.push("  --auto-merge-resolve manual        write conflict markers into the files (or: ours, theirs)".into());
        }
        lines.push("  --force-ours | --force-theirs      keep your files as they are | take the incoming files".into());
        lines.join("\n")
    }

    /// The refusal as a coded error (`conflict`, with its reason and details for the JSON surfaces).
    pub fn into_error(self) -> anyhow::Error {
        let details = json!({
            "reason": self.reason,
            "target": self.target,
            "components": self.components,
            "suggestions": ["snap", "stash save", "--auto-merge-resolve manual", "--force-ours", "--force-theirs"],
        });
        crate::error::coded_with_reason(Code::Conflict, self.reason, self.message(), details)
    }
}

/// The unsnapped changes saved before an operation touched them.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SafetyStash {
    /// `stash-<n>` (`bitx stash load stash-<n>`)
    pub id: String,
    /// the files with unsnapped changes it holds
    pub files: usize,
    pub components: Vec<String>,
}

/// Stash the components of `plan` whose unsnapped changes the operation is about to touch (it writes or removes any of
/// their files, or removes them), leaving the workspace as it is. None when there are none, or with
/// [`STASH_OFF_ENV`] set. `what`: the operation, for the stash's message (`switch to main`).
pub(crate) fn safety_stash(ws: &Workspace, plan: &[ComponentPlan], what: &str) -> anyhow::Result<Option<SafetyStash>> {
    if env_on(STASH_OFF_ENV) {
        return Ok(None);
    }
    let touched: Vec<&ComponentPlan> =
        plan.iter().filter(|c| !c.unsnapped.is_empty() && (c.component_removed || !c.removed.is_empty() || !c.changed.is_empty() || !c.conflicts.is_empty())).collect();
    if touched.is_empty() {
        return Ok(None);
    }
    // (versioned components: their ids always have a scope)
    let ids: Vec<ComponentId> = touched.iter().map(|c| ComponentId::parse_scoped(&c.id).0).collect();
    let message = format!("bitx: unsnapped changes before {what}");
    let Some(id) = crate::stash::save_keeping_workspace(ws, &ids, &message)? else { return Ok(None) };
    Ok(Some(SafetyStash { id, files: touched.iter().map(|c| c.unsnapped.len()).sum(), components: touched.iter().map(|c| c.id.clone()).collect() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(conflicts: &[&str], unsnapped: &[&str], removed: bool) -> ComponentPlan {
        ComponentPlan {
            id: "acme.web/button".into(),
            from: "a".repeat(40),
            to: "0.0.1".into(),
            older: true,
            unsnapped: unsnapped.iter().map(|s| s.to_string()).collect(),
            carried: !removed,
            conflicts: conflicts.iter().map(|s| s.to_string()).collect(),
            component_removed: removed,
            ..Default::default()
        }
    }

    #[test]
    fn refuses_conflicts_and_removed_changes_without_a_strategy() {
        let plan = vec![comp(&["a.ts"], &["a.ts", "b.ts"], false)];
        let r = check(&plan, Strategy::None, "main").expect("refused");
        assert_eq!(r.reason, REASON_CONFLICT);
        let msg = r.message();
        assert!(msg.starts_with("automatic merge failed"), "{msg}");
        assert!(msg.contains("aaaaaaa → 0.0.1  ⚠ older") && msg.contains("conflicts: a.ts") && msg.contains("--auto-merge-resolve manual"), "{msg}");
        for s in [Strategy::Manual, Strategy::Ours, Strategy::Theirs, Strategy::ForceOurs, Strategy::ForceTheirs] {
            assert!(check(&plan, s, "main").is_none(), "{s:?} keeps today's behaviour");
        }
        let removed = vec![comp(&[], &["a.ts"], true)];
        assert_eq!(check(&removed, Strategy::None, "head").unwrap().reason, REASON_REMOVED);
        // a removed component without unsnapped changes, or clean carried changes: nothing to refuse
        assert!(check(&[comp(&[], &[], true), comp(&[], &["a.ts"], false)], Strategy::None, "main").is_none());
    }

    #[test]
    fn counts() {
        let mut c = comp(&["x.ts"], &["x.ts", "y.ts"], false);
        c.removed = vec!["old.ts".into()];
        c.changed = vec!["a.ts".into(), "b.ts".into()];
        assert_eq!(counts_line(&c), "2 unsnapped files carried · 1 conflict · 1 file removed · 2 files changed");
    }
}
