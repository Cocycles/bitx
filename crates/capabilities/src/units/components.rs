//! `cocycles.units/units`: the workspace's units and their versions - snap, tag, export, import, checkout, reset,
//! remove, delete, eject, fork, rename and merge; and the reads show, log and diff (`reads.rs`) and blame
//! (`blame.rs`).
//!
//! Each method wraps the bit-core function the CLI called before, unchanged. An output carries a serializable
//! summary (what HTTP and MCP return) and, where the CLI's view needs more, bit-core's own report in a field that
//! never crosses the API (`#[serde(skip)]`). Likewise an input's `#[serde(skip)]` fields are for in-process callers
//! only (an interactive question, a plan already shown to the user).

use super::Workspace;
use bit_core::models::ComponentId;
use harmony::{Api, Capability, Error, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

mod blame;
mod reads;

pub use blame::*;
pub use reads::*;

/// The workspace's units and their versions.
pub struct Units {
    workspace: Arc<Workspace>,
}

fn ids(v: &[ComponentId]) -> Vec<String> {
    v.iter().map(|i| i.to_string()).collect()
}

fn invalid(what: &str) -> anyhow::Error {
    Error::invalid_input(what.to_string()).into()
}

// ---- snap and tag ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SnapInput {
    /// ids or patterns of the components to snap (default: every modified or new one)
    pub ids: Vec<String>,
    pub message: String,
    /// snap despite these issues (comma separated issue names, or `*`)
    pub ignore_issues: Option<String>,
    /// include unmodified components
    pub unmodified: bool,
    /// the snap goes on the version the workspace has; the head stays where it is
    pub detach_head: bool,
    /// don't snap the dependents of the snapped components
    pub skip_auto_snap: bool,
    /// a pull request's snap (`ci pr`, the release pull request's mode): these components aren't snapped for a
    /// change of their dependencies or config alone, only as dependents of what is (bit-core's `snap_leaving_out`);
    /// `left_out` in the output lists them. Alone: no ids, issues to ignore, unmodified, detach or skip-auto-snap.
    /// In-process only (component ids as the workspace has them).
    #[serde(skip)]
    pub leave_out: Option<LeaveOut>,
}

/// [`SnapInput::leave_out`]: the components to leave out.
#[derive(Default, Clone)]
pub struct LeaveOut {
    pub ids: std::collections::HashSet<ComponentId>,
    /// the change touched the workspace's dependencies (a root manifest or lockfile): nothing is left out
    pub keep_dependency_updates: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TagInput {
    /// ids or patterns of the components to tag (default: every modified or new one)
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub message: String,
    /// major, minor, patch, premajor, preminor, prepatch or prerelease (default patch)
    #[serde(default = "patch")]
    pub release: String,
    /// this exact version for every explicitly tagged component
    #[serde(default)]
    pub exact: Option<String>,
    /// the pre-release identifier (`beta`, `rc`…)
    #[serde(default)]
    pub pre_id: Option<String>,
    /// the release type of auto-tagged dependents
    #[serde(default)]
    pub auto_release: Option<String>,
    #[serde(default = "one")]
    pub increment_by: u32,
    /// include unmodified components
    #[serde(default)]
    pub unmodified: bool,
    /// only components whose head is a snap
    #[serde(default)]
    pub snapped: bool,
    /// don't tag the dependents of the tagged components
    #[serde(default)]
    pub skip_auto_tag: bool,
    /// tag despite these issues (comma separated issue names, or `*`)
    #[serde(default)]
    pub ignore_issues: Option<String>,
    /// only record what would be tagged (a soft tag), no versions
    #[serde(default)]
    pub soft: bool,
    /// tag what a soft tag recorded
    #[serde(default)]
    pub persist: bool,
    /// tag even when the workspace isn't at the component's head
    #[serde(default)]
    pub ignore_newest: bool,
    /// the tag goes on the version the workspace has; the head stays where it is
    #[serde(default)]
    pub detach_head: bool,
    /// the version of every component tagged (id without version → version)
    #[serde(default)]
    pub versions: Option<HashMap<String, String>>,
    /// the release type of particular components (id without version → release type), over `release`
    #[serde(default)]
    pub releases: Option<HashMap<String, String>>,
    /// the release type of particular components, applied as given (no 0.x reading), over `releases`
    #[serde(default)]
    pub exact_releases: Option<HashMap<String, String>>,
}

fn patch() -> String {
    "patch".into()
}
fn one() -> u32 {
    1
}

impl TagInput {
    /// The input for bit-core's options (what the CLI builds from its flags).
    pub fn from_opts(ids: &[String], message: &str, o: &bit_core::snap::TagOpts) -> Self {
        TagInput {
            ids: ids.to_vec(),
            message: message.to_string(),
            release: o.release.clone(),
            exact: o.exact.clone(),
            pre_id: o.pre_id.clone(),
            auto_release: o.auto_release.clone(),
            increment_by: o.increment_by,
            unmodified: o.unmodified,
            snapped: o.snapped,
            skip_auto_tag: o.skip_auto_tag,
            ignore_issues: o.ignore_issues.clone(),
            soft: o.soft,
            persist: o.persist,
            ignore_newest: o.ignore_newest,
            detach_head: o.detach_head,
            versions: o.versions.clone(),
            releases: o.releases.clone(),
            exact_releases: o.exact_releases.clone(),
        }
    }

    fn opts(&self) -> bit_core::snap::TagOpts {
        bit_core::snap::TagOpts {
            release: self.release.clone(),
            exact: self.exact.clone(),
            pre_id: self.pre_id.clone(),
            auto_release: self.auto_release.clone(),
            increment_by: self.increment_by,
            unmodified: self.unmodified,
            snapped: self.snapped,
            skip_auto_tag: self.skip_auto_tag,
            ignore_issues: self.ignore_issues.clone(),
            soft: self.soft,
            persist: self.persist,
            ignore_newest: self.ignore_newest,
            detach_head: self.detach_head,
            versions: self.versions.clone(),
            releases: self.releases.clone(),
            exact_releases: self.exact_releases.clone(),
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct NewVersions {
    /// the lane they're on, `scope/name`; absent: main
    pub lane: Option<String>,
    pub versions: Vec<NewVersion>,
    /// components left out, and why
    pub skipped: Vec<Skipped>,
    /// manifest mode: the manifests a tag wrote its versions into
    pub manifests: Vec<String>,
    pub notes: Vec<String>,
    /// `leave_out`: the components it left out
    pub left_out: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::snap::SnapReport,
    /// `left_out`, as bit-core returned them
    #[serde(skip)]
    pub left_out_ids: Vec<ComponentId>,
}

#[derive(Serialize, JsonSchema)]
pub struct NewVersion {
    pub id: String,
    pub hash: String,
    /// the semver tag, for tags
    pub tag: Option<String>,
    /// the previous version (tag, else hash); empty for a new component
    pub previous: String,
    /// snapped or tagged because a dependency was
    pub auto: bool,
    /// the version records the component's deletion
    pub removed: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Skipped {
    pub id: String,
    pub reason: String,
}

impl From<bit_core::snap::SnapReport> for NewVersions {
    fn from(r: bit_core::snap::SnapReport) -> Self {
        NewVersions {
            lane: r.lane.as_ref().map(|l| l.to_string()),
            versions: r
                .snapped
                .iter()
                .map(|s| NewVersion { id: s.id.to_string(), hash: s.hash.clone(), tag: s.tag.clone(), previous: s.previous_version.clone(), auto: s.auto, removed: s.removed })
                .collect(),
            skipped: r.skipped.iter().map(|(id, why)| Skipped { id: id.to_string(), reason: why.clone() }).collect(),
            manifests: r.manifests.clone(),
            notes: r.notes.clone(),
            left_out: Vec::new(),
            report: r,
            left_out_ids: Vec::new(),
        }
    }
}

// ---- export ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ExportInput {
    /// only the components matching these (on a lane, the lane is exported as a whole)
    pub patterns: Vec<String>,
    /// what would be exported, nothing sent
    pub dry_run: bool,
    /// every workspace component with every version the local scope has (repairs a remote)
    pub all_versions: bool,
    /// every workspace component's head only, staged or not
    pub head_only: bool,
    /// a new lane forked from another scope's lane may go to its own scope
    pub fork_lane_new_scope: bool,
    /// to each scope's server directly, not bit.cloud's exporter
    pub origin_directly: bool,
    /// resume an export the scopes hold as pending under this id
    pub resume: Option<String>,
    /// create a missing bit.cloud scope when allowed, without asking
    pub create_scopes: bool,
    /// only validate the versions the export would send; nothing is sent or written
    pub check: bool,
    /// an interactive yes/no question for a missing scope (in-process callers only)
    #[serde(skip)]
    pub ask_create_scope: Option<fn(&str) -> bool>,
    /// a CI export: bit.cloud queueing it behind another export of the scope is waited out for this many seconds
    /// (absent: the queue is reported at once)
    pub busy_wait_secs: Option<u64>,
    /// a CI export's git context, sent to bit.cloud's exporter (`ci pr` / `ci merge`; in-process callers only)
    #[serde(skip)]
    pub git: Option<bit_core::git_context::GitContext>,
}

#[derive(Serialize, JsonSchema)]
pub struct Exported {
    pub nothing_to_export: bool,
    /// the lane exported, `scope/name`
    pub lane: Option<String>,
    pub components: Vec<ExportedUnit>,
    pub objects: usize,
    /// the Ripple CI jobs bit.cloud started
    pub ripple_jobs: Vec<String>,
    /// scopes the export created on bit.cloud
    pub created_scopes: Vec<String>,
    /// `check`: the versions checked, and each invalid one with why
    pub checked: Option<usize>,
    pub invalid: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::export::ExportReport,
}

#[derive(Serialize, JsonSchema)]
pub struct ExportedUnit {
    pub id: String,
    /// the versions sent, oldest first
    pub versions: Vec<String>,
    /// new on the remote
    pub new: bool,
}

// ---- import ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ImportInput {
    /// ids or patterns (`scope/*`), each optionally `@version`
    pub ids: Vec<String>,
    /// the directory to write the component into (a single component)
    pub path: Option<String>,
    /// only fetch the objects; nothing is written to the workspace
    pub objects_only: bool,
    /// patterns match deprecated components too
    pub include_deprecated: bool,
    /// write over local changes or an occupied directory
    pub override_local: bool,
    /// an occupied default directory → the next free `<dir>_N`
    pub write_to_empty_dir: bool,
    /// only the .bitmap entries; the files are already in place
    pub track_only: bool,
    /// on a lane: the imported components become part of the lane
    pub save_in_lane: bool,
    /// a workspace component with local changes moves to the imported version with them merged in
    pub merge: bool,
    /// with `merge`: how conflicts resolve (absent: a conflict stops the import)
    pub merge_strategy: Option<CheckoutStrategy>,
    /// ids the remote doesn't have are listed in `missing` instead of failing the import
    pub allow_missing: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct ImportedUnits {
    pub imported: Vec<ImportedUnit>,
    /// ids the remote doesn't have (with `allow_missing`)
    pub missing: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: Vec<bit_core::import::Imported>,
}

#[derive(Serialize, JsonSchema)]
pub struct ImportedUnit {
    pub id: String,
    pub version: String,
    /// where it was written (empty: objects only)
    pub dir: String,
    pub files: usize,
    pub objects: usize,
    /// the version imported records the component's deletion
    pub deleted: bool,
    /// files merged with conflicts
    pub conflicts: Vec<String>,
}

// ---- checkout ----

/// How conflicting changes resolve in a checkout or import.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CheckoutStrategy {
    /// leave conflict markers in the files
    Manual,
    /// conflicting hunks keep the workspace's side
    Ours,
    /// conflicting hunks take the incoming side
    Theirs,
    /// keep the workspace's files as they are
    ForceOurs,
    /// take the incoming files as they are
    ForceTheirs,
    /// `force-ours`, except for components behind their target (merged as without a strategy)
    ForceOursUnlessBehind,
}

impl CheckoutStrategy {
    /// bit-core's strategy (`None`: conflicts stop the action).
    pub fn of(s: bit_core::checkout::Strategy) -> Option<Self> {
        use bit_core::checkout::Strategy as S;
        match s {
            S::None => None,
            S::Manual => Some(Self::Manual),
            S::Ours => Some(Self::Ours),
            S::Theirs => Some(Self::Theirs),
            S::ForceOurs => Some(Self::ForceOurs),
            S::ForceTheirs => Some(Self::ForceTheirs),
            S::ForceOursUnlessBehind => Some(Self::ForceOursUnlessBehind),
        }
    }

    pub fn core(s: Option<Self>) -> bit_core::checkout::Strategy {
        use bit_core::checkout::Strategy as S;
        match s {
            None => S::None,
            Some(Self::Manual) => S::Manual,
            Some(Self::Ours) => S::Ours,
            Some(Self::Theirs) => S::Theirs,
            Some(Self::ForceOurs) => S::ForceOurs,
            Some(Self::ForceTheirs) => S::ForceTheirs,
            Some(Self::ForceOursUnlessBehind) => S::ForceOursUnlessBehind,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckoutInput {
    /// `head`, `head~N`, `latest`, `reset` or a version
    pub to: String,
    /// the components to check out (ids or patterns)
    #[serde(default)]
    pub patterns: Vec<String>,
    /// every workspace component
    #[serde(default)]
    pub all: bool,
    /// how conflicts resolve (absent: a conflict stops the checkout)
    #[serde(default)]
    pub strategy: Option<CheckoutStrategy>,
    /// `head` on a lane: don't bring in lane components that aren't in the workspace
    #[serde(default)]
    pub workspace_only: bool,
    /// each component's local config (`.bitmap`'s `config`) stays as it is, not three-way merged with the
    /// checked-out version's (`ci merge`'s checkout to main head)
    #[serde(default)]
    pub keep_local_config: bool,
    /// plan only (`plan`, and the `refusal` it would stop with): nothing is written
    #[serde(default)]
    pub dry_run: bool,
}

impl From<&bit_core::checkout::Options> for CheckoutInput {
    fn from(o: &bit_core::checkout::Options) -> Self {
        use bit_core::checkout::To;
        let to = match &o.to {
            To::Head => "head".to_string(),
            To::HeadBack(n) => format!("head~{n}"),
            To::Latest => "latest".to_string(),
            To::Reset => "reset".to_string(),
            To::Version(v) => v.clone(),
        };
        CheckoutInput { to, patterns: o.patterns.clone(), all: o.all, strategy: CheckoutStrategy::of(o.strategy), workspace_only: o.workspace_only, keep_local_config: false, dry_run: false }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct CheckedOut {
    pub checked: Vec<CheckedUnit>,
    /// components whose head is a deletion: removed from the workspace
    pub removed: Vec<String>,
    pub skipped: Vec<Skipped>,
    pub up_to_date: usize,
    /// the remote couldn't be reached: what the local scope has was used
    pub fetch_error: Option<String>,
    /// what happens to each component, planned before anything was written (empty: not planned this way -
    /// `keep_local_config`)
    pub plan: Vec<PlannedUnit>,
    /// the unsnapped changes saved before they were touched
    pub safety_stash: Option<SafetyStash>,
    /// planned only: nothing was written
    pub dry_run: bool,
    /// `dry_run`: the refusal the action would stop with (`error.reason` and `error.details` when it runs)
    pub refusal: Option<Refusal>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::checkout::CheckoutReport,
}

/// One component's planned move.
#[derive(Serialize, JsonSchema)]
pub struct PlannedUnit {
    pub id: String,
    /// the version it's at (empty: new to the workspace)
    pub from: String,
    pub to: String,
    /// `to` is an ancestor of `from`: it goes back to an older version
    pub older: bool,
    /// its files with unsnapped changes
    pub unsnapped: Vec<String>,
    /// the unsnapped changes stay (false: the strategy drops them)
    pub carried: bool,
    /// files whose unsnapped changes conflict with `to`
    pub conflicts: Vec<String>,
    /// files removed from the workspace
    pub removed: Vec<String>,
    /// files written (the conflicts aside)
    pub changed: Vec<String>,
    /// the component leaves the workspace (its head is a deletion)
    pub component_removed: bool,
}

impl From<&bit_core::local_changes::ComponentPlan> for PlannedUnit {
    fn from(c: &bit_core::local_changes::ComponentPlan) -> Self {
        PlannedUnit {
            id: c.id.clone(),
            from: c.from.clone(),
            to: c.to.clone(),
            older: c.older,
            unsnapped: c.unsnapped.clone(),
            carried: c.carried,
            conflicts: c.conflicts.clone(),
            removed: c.removed.clone(),
            changed: c.changed.clone(),
            component_removed: c.component_removed,
        }
    }
}

/// Unsnapped changes saved in the stash before an action touched them.
#[derive(Serialize, JsonSchema)]
pub struct SafetyStash {
    /// `stash-<n>`: `stash load stash-<n>` brings it back
    pub id: String,
    /// the files with unsnapped changes it holds
    pub files: usize,
    pub components: Vec<String>,
}

/// Why an action would stop before writing anything: unsnapped changes that don't carry over cleanly.
#[derive(Serialize, JsonSchema)]
pub struct Refusal {
    /// `local-changes-conflict` or `local-changes-removed`
    pub reason: String,
    pub target: String,
    pub components: Vec<PlannedUnit>,
}

#[derive(Serialize, JsonSchema)]
pub struct CheckedUnit {
    pub id: String,
    /// empty for a component new to the workspace
    pub from: String,
    pub to: String,
    pub files_written: usize,
    pub files_removed: usize,
    pub merged: Vec<String>,
    pub conflicts: Vec<String>,
}

impl From<bit_core::checkout::CheckoutReport> for CheckedOut {
    fn from(r: bit_core::checkout::CheckoutReport) -> Self {
        CheckedOut {
            checked: r
                .checked
                .iter()
                .map(|c| CheckedUnit { id: c.id.to_string(), from: c.from.clone(), to: c.to.clone(), files_written: c.written, files_removed: c.removed, merged: c.merged.clone(), conflicts: c.conflicts.clone() })
                .collect(),
            removed: ids(&r.removed),
            skipped: r.skipped.iter().map(|(id, why)| Skipped { id: id.to_string(), reason: why.clone() }).collect(),
            up_to_date: r.up_to_date,
            fetch_error: r.fetch_error.clone(),
            plan: r.plan.iter().map(PlannedUnit::from).collect(),
            safety_stash: r.safety_stash.as_ref().map(|s| SafetyStash { id: s.id.clone(), files: s.files, components: s.components.clone() }),
            dry_run: r.dry_run,
            refusal: r.refusal.as_ref().map(|f| Refusal { reason: f.reason.to_string(), target: f.target.clone(), components: f.components.iter().map(PlannedUnit::from).collect() }),
            report: r,
        }
    }
}

// ---- reset ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ResetInput {
    /// ids or patterns of the components to reset
    pub ids: Vec<String>,
    /// every component with local snaps
    pub all: bool,
    /// only the latest local snap or tag
    pub head: bool,
    /// reset even when it leaves dependents pointing at a version that's gone
    pub force: bool,
    /// only drop soft tags
    pub soft: bool,
    /// every never-exported component with local snaps goes back to new
    pub never_exported: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct ResetDone {
    pub reset: Vec<ResetUnit>,
    /// manifest mode: the files put back as they were before the reset tags
    pub files_restored: Vec<String>,
    /// bit-core's manifest report, for the CLI's view
    #[serde(skip)]
    pub manifests: bit_core::workspace::tag_manifests::Restored,
}

#[derive(Serialize, JsonSchema)]
pub struct ResetUnit {
    pub id: String,
    /// its local head before (empty for a soft tag dropped)
    pub from: String,
    /// where it is now; absent: new again (or a soft tag dropped)
    pub to: Option<String>,
}

// ---- remove, delete ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RemoveUnitsInput {
    /// ids or patterns of the components to stop tracking
    pub patterns: Vec<String>,
    /// remove modified components and ones others import, too
    pub force: bool,
    /// keep the .bitmap entry, as a new component
    pub track: bool,
    /// keep the files
    pub keep_files: bool,
    /// the plan already made (and shown) by [`Units::remove_plan`] (in-process callers only)
    #[serde(skip)]
    pub plan: Option<bit_core::remove::RemovePlan>,
}

impl RemoveUnitsInput {
    fn opts(&self) -> bit_core::remove::RemoveOptions {
        bit_core::remove::RemoveOptions { patterns: self.patterns.clone(), force: self.force, track: self.track, keep_files: self.keep_files }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct RemovedUnits {
    pub removed: Vec<String>,
    pub removed_from_lane: Vec<String>,
    pub files_deleted: usize,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DeleteInput {
    /// ids or patterns of the components to delete (recorded by the next snap, published by export)
    pub patterns: Vec<String>,
    /// delete on main too, when the lane is merged
    pub update_main: bool,
    /// on a lane: delete from this lane only
    pub lane: bool,
    /// only versions in this semver range
    pub range: Option<String>,
    /// only these snaps
    pub snaps: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Deleted {
    pub deleted: Vec<String>,
    pub files_deleted: usize,
    /// dependents' packages pinned to main in workspace.jsonc, `package@version`
    pub pinned: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::remove::DeleteReport,
}

// ---- eject, fork, rename ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EjectInput {
    /// ids or a pattern of the components to replace with their packages
    pub pattern: String,
    /// eject even with local changes or unexported versions (dropped)
    #[serde(default)]
    pub force: bool,
    /// keep the component's files
    #[serde(default)]
    pub keep_files: bool,
    /// the packages aren't installed (the caller installs)
    #[serde(default)]
    pub skip_install: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Ejected {
    pub ejected: Vec<EjectedUnit>,
    /// not ejected: never exported
    pub not_exported: Vec<String>,
    /// not ejected: local changes
    pub modified: Vec<String>,
    /// not ejected: local versions not exported yet
    pub staged: Vec<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::eject::EjectReport,
}

#[derive(Serialize, JsonSchema)]
pub struct EjectedUnit {
    pub id: String,
    pub package: String,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ForkInput {
    /// the component(s) to fork: an id, or a pattern
    pub source: String,
    /// the new component's name (one source only)
    pub target_name: Option<String>,
    pub scope: Option<String>,
    pub path: Option<String>,
    /// update imports of the original across the workspace
    pub refactor: bool,
    /// keep file names and identifiers as they are
    pub preserve: bool,
    /// don't record forkedFrom
    pub no_link: bool,
    /// the new component's env
    pub env: Option<String>,
    /// none of the original's configuration
    pub skip_config: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Forked {
    pub forks: Vec<ForkedUnit>,
    /// bit-core's reports, for the CLI's view
    #[serde(skip)]
    pub reports: Vec<bit_core::fork::ForkReport>,
}

#[derive(Serialize, JsonSchema)]
pub struct ForkedUnit {
    pub source: String,
    pub target: String,
    pub dir: String,
    /// forked from a remote component (its dependencies need an install)
    pub remote: bool,
    pub files: usize,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RenameInput {
    /// the component to rename
    pub source: String,
    /// its new name (no scope)
    pub new_name: String,
    pub scope: Option<String>,
    /// replace the old package name in every workspace component's code
    pub refactor: bool,
    /// keep file names and identifiers as they are
    pub preserve: bool,
    /// deprecate the original instead of deleting it (exported components)
    pub deprecate: bool,
    /// where the new component goes (exported components)
    pub path: Option<String>,
    /// report what would change (files renamed, the directory) and change nothing
    pub dry_run: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Renamed {
    pub source: String,
    pub target: String,
    /// exported: a new component was made and the original deleted or deprecated
    pub exported: bool,
    pub dir: String,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::rename::RenameReport,
}

// ---- merge (diverged components) ----

/// How conflicting hunks resolve in a merge.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MergeStrategy {
    Ours,
    Theirs,
    /// leave conflict markers in the files
    Manual,
}

impl MergeStrategy {
    pub fn of(s: bit_core::merge::Strategy) -> Self {
        match s {
            bit_core::merge::Strategy::Ours => Self::Ours,
            bit_core::merge::Strategy::Theirs => Self::Theirs,
            bit_core::merge::Strategy::Manual => Self::Manual,
        }
    }
    pub fn core(self) -> bit_core::merge::Strategy {
        match self {
            Self::Ours => bit_core::merge::Strategy::Ours,
            Self::Theirs => bit_core::merge::Strategy::Theirs,
            Self::Manual => bit_core::merge::Strategy::Manual,
        }
    }
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MergeInput {
    /// only the components matching this pattern
    pub pattern: Option<String>,
    /// how conflicts resolve (absent: conflict markers, as `manual`)
    pub strategy: Option<MergeStrategy>,
    /// don't snap the merged components
    pub no_snap: bool,
    pub message: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Merged {
    pub components: Vec<MergedUnit>,
    /// snaps made: `id@hash`
    pub snapped: Vec<String>,
    /// why nothing was snapped, when merges are waiting
    pub snap_skipped: Option<String>,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub report: bit_core::merge::MergeReport,
}

#[derive(Serialize, JsonSchema)]
pub struct MergedUnit {
    pub id: String,
    /// AlreadyMerged, FastForward, Merged or Conflicts
    pub outcome: String,
    pub merged: Vec<String>,
    pub conflicts: Vec<String>,
}

pub(crate) fn merged_units(c: &[bit_core::merge::ComponentMerge]) -> Vec<MergedUnit> {
    c.iter()
        .map(|m| {
            let outcome = match &m.outcome {
                bit_core::merge::Outcome::AlreadyMerged => "AlreadyMerged",
                bit_core::merge::Outcome::FastForward { .. } => "FastForward",
                bit_core::merge::Outcome::Merged => "Merged",
                bit_core::merge::Outcome::Conflicts => "Conflicts",
            };
            MergedUnit { id: m.id.to_string(), outcome: outcome.into(), merged: m.merged.clone(), conflicts: m.conflicts.clone() }
        })
        .collect()
}

pub(crate) fn snaps(s: &[(ComponentId, String, bool)]) -> Vec<String> {
    s.iter().map(|(id, h, _)| format!("{id}@{h}")).collect()
}

// The methods return anyhow::Result so a CLI command calling them gets bit-core's errors exactly as before (same
// text, same chain); the exposed API turns them into typed errors (`harmony::Error: From<anyhow::Error>`).
impl Units {
    fn ws(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    pub fn snap(&self, input: SnapInput, p: &Progress) -> anyhow::Result<NewVersions> {
        if let Some(l) = &input.leave_out {
            if !input.ids.is_empty() || input.ignore_issues.is_some() || input.unmodified || input.detach_head || input.skip_auto_snap {
                return Err(invalid("leave_out snaps every modified or new component, without other options"));
            }
            p.step("snapping")?;
            let (r, left) = bit_core::snap::snap_leaving_out(self.ws(), &input.message, &l.ids, l.keep_dependency_updates)?;
            let mut out = NewVersions::from(r);
            out.left_out = ids(&left);
            out.left_out_ids = left;
            return Ok(out);
        }
        p.step("snapping")?;
        let ws = self.ws();
        let ignore = input.ignore_issues.as_deref();
        let r = if input.detach_head {
            bit_core::snap::snap_detached_with(ws, &input.message, &input.ids, ignore, input.unmodified)
        } else if input.skip_auto_snap {
            bit_core::snap::snap_skipping_auto(ws, &input.message, &input.ids, ignore, input.unmodified)
        } else {
            bit_core::snap::snap_with(ws, &input.message, &input.ids, ignore, input.unmodified)
        }?;
        Ok(r.into())
    }

    pub fn tag(&self, input: TagInput, p: &Progress) -> anyhow::Result<NewVersions> {
        p.step("tagging")?;
        Ok(bit_core::snap::tag(self.ws(), &input.message, &input.ids, &input.opts())?.into())
    }

    pub fn export(&self, input: ExportInput, p: &Progress) -> anyhow::Result<Exported> {
        p.step("exporting")?;
        let opts = bit_core::export::ExportOptions {
            dry_run: input.dry_run,
            patterns: input.patterns,
            all_versions: input.all_versions,
            head_only: input.head_only,
            fork_lane_new_scope: input.fork_lane_new_scope,
            origin_directly: input.origin_directly,
            resume: input.resume,
            git: input.git,
            create_scopes: input.create_scopes,
            ask_create_scope: input.ask_create_scope,
            resend: Vec::new(),
            origin: None,
            only: None,
            busy_wait: input.busy_wait_secs.map(std::time::Duration::from_secs),
            check: input.check,
        };
        let r = bit_core::export::export_with(self.ws(), &self.workspace.remote(), &opts)?;
        let check = r.version_check.as_ref();
        Ok(Exported {
            nothing_to_export: r.nothing_to_export,
            lane: r.lane.as_ref().map(|l| l.to_string()),
            components: r.by_scope.values().flatten().map(|c| ExportedUnit { id: c.id.to_string(), versions: c.version_names.clone(), new: c.new_component }).collect(),
            objects: r.objects,
            ripple_jobs: r.ripple_jobs.clone(),
            created_scopes: r.created_scopes.clone(),
            checked: check.map(|c| c.checked),
            invalid: check.map(|c| c.invalid.iter().map(|i| format!("{}@{}: {}", i.id, i.version, i.errors.join("; "))).collect()).unwrap_or_default(),
            report: r,
        })
    }

    pub fn import(&self, input: ImportInput, p: &Progress) -> anyhow::Result<ImportedUnits> {
        p.step("importing")?;
        let opts = bit_core::import::ImportOptions {
            path: input.path,
            objects_only: input.objects_only,
            include_deprecated: input.include_deprecated,
            override_local: input.override_local,
            write_to_empty_dir: input.write_to_empty_dir,
            track_only: input.track_only,
            save_in_lane: input.save_in_lane,
            merge: input.merge.then(|| CheckoutStrategy::core(input.merge_strategy)),
            missing: input.allow_missing.then(Default::default),
            ..Default::default()
        };
        let r = bit_core::import::import(self.ws(), &self.workspace.remote(), &input.ids, &opts)?;
        Ok(ImportedUnits {
            imported: r
                .iter()
                .map(|i| ImportedUnit { id: i.id.to_string(), version: i.version.clone(), dir: i.root_dir.clone(), files: i.files, objects: i.objects, deleted: i.deleted, conflicts: i.conflicts.clone() })
                .collect(),
            missing: opts.missing.map(|m| m.into_inner()).unwrap_or_default(),
            report: r,
        })
    }

    pub fn checkout(&self, input: CheckoutInput, p: &Progress) -> anyhow::Result<CheckedOut> {
        p.step("checking out")?;
        let opts = bit_core::checkout::Options {
            to: bit_core::checkout::To::parse(&input.to)?,
            patterns: input.patterns,
            all: input.all,
            strategy: CheckoutStrategy::core(input.strategy),
            workspace_only: input.workspace_only,
        };
        if input.keep_local_config && input.dry_run {
            return Err(harmony::Error::invalid_input("dry_run doesn't apply with keep_local_config").into());
        }
        let r = if input.keep_local_config {
            bit_core::checkout::checkout(self.ws(), &self.workspace.remote(), &opts)
        } else {
            bit_core::checkout::checkout_merging_local_config_with(self.ws(), &self.workspace.remote(), &opts, input.dry_run)
        };
        Ok(r?.into())
    }

    pub fn reset(&self, input: ResetInput, p: &Progress) -> anyhow::Result<ResetDone> {
        p.step("resetting")?;
        let ws = self.ws();
        if input.soft {
            let (dropped, manifests) = bit_core::reset::reset_soft(ws, &input.ids)?;
            return Ok(ResetDone {
                reset: dropped.iter().map(|id| ResetUnit { id: id.to_string(), from: String::new(), to: None }).collect(),
                files_restored: manifests.files.clone(),
                manifests,
            });
        }
        let r = if input.never_exported {
            bit_core::reset::reset_never_exported(ws, input.force)?
        } else {
            bit_core::reset::reset_with(ws, &input.ids, input.all, input.head, input.force)?
        };
        Ok(ResetDone {
            reset: r.reset.iter().map(|(id, from, to)| ResetUnit { id: id.to_string(), from: from.clone(), to: to.clone() }).collect(),
            files_restored: r.manifests.files.clone(),
            manifests: r.manifests,
        })
    }

    /// What `remove` would do, before anything changes: the CLI shows it and asks before calling [`Units::remove`]
    /// with it. Internal (not exposed).
    pub fn remove_plan(&self, input: &RemoveUnitsInput) -> anyhow::Result<bit_core::remove::RemovePlan> {
        bit_core::remove::plan(self.ws(), &input.opts())
    }

    pub fn remove(&self, mut input: RemoveUnitsInput, p: &Progress) -> anyhow::Result<RemovedUnits> {
        p.step("removing")?;
        let plan = match input.plan.take() {
            Some(plan) => plan,
            None => self.remove_plan(&input)?,
        };
        let r = bit_core::remove::apply(self.ws(), &plan, &input.opts())?;
        Ok(RemovedUnits { removed: ids(&r.removed), removed_from_lane: ids(&r.removed_from_lane), files_deleted: r.files_deleted })
    }

    pub fn delete(&self, input: DeleteInput, p: &Progress) -> anyhow::Result<Deleted> {
        if input.patterns.is_empty() {
            return Err(invalid("patterns is empty"));
        }
        p.step("deleting")?;
        let opts = bit_core::remove::DeleteOptions { patterns: input.patterns, update_main: input.update_main, lane: input.lane, range: input.range, snaps: input.snaps };
        let r = bit_core::remove::delete(self.ws(), &opts)?;
        Ok(Deleted { deleted: ids(&r.deleted), files_deleted: r.files_deleted, pinned: r.pinned.iter().map(|(p, v)| format!("{p}@{v}")).collect(), report: r })
    }

    pub fn eject(&self, input: EjectInput, p: &Progress) -> anyhow::Result<Ejected> {
        p.step("ejecting")?;
        let r = bit_core::eject::eject(self.ws(), &input.pattern, input.force, input.keep_files, input.skip_install)?;
        Ok(Ejected {
            ejected: r.ejected.iter().map(|(id, pkg)| EjectedUnit { id: id.to_string(), package: pkg.clone() }).collect(),
            not_exported: ids(&r.not_exported),
            modified: ids(&r.modified),
            staged: ids(&r.staged),
            report: r,
        })
    }

    pub fn fork(&self, input: ForkInput, p: &Progress) -> anyhow::Result<Forked> {
        p.step("forking")?;
        let opts = bit_core::fork::ForkOptions { scope: input.scope, path: input.path, refactor: input.refactor, preserve: input.preserve, no_link: input.no_link, env: input.env, skip_config: input.skip_config };
        let reports = bit_core::fork::fork_many(self.ws(), &self.workspace.remote(), &input.source, input.target_name.as_deref(), &opts)?;
        Ok(Forked {
            forks: reports.iter().map(|r| ForkedUnit { source: r.source.clone(), target: r.target.to_string(), dir: r.dir.clone(), remote: r.remote, files: r.files }).collect(),
            reports,
        })
    }

    pub fn rename(&self, input: RenameInput, p: &Progress) -> anyhow::Result<Renamed> {
        p.step("renaming")?;
        let opts = bit_core::rename::RenameOptions { scope: input.scope, refactor: input.refactor, preserve: input.preserve, deprecate: input.deprecate, path: input.path, dry_run: input.dry_run };
        let r = bit_core::rename::rename(self.ws(), &input.source, &input.new_name, &opts)?;
        Ok(Renamed { source: r.source.to_string(), target: r.target.to_string(), exported: r.exported, dir: r.target_dir.clone(), report: r })
    }

    pub fn merge(&self, input: MergeInput, p: &Progress) -> anyhow::Result<Merged> {
        p.step("merging")?;
        let opts = bit_core::merge::MergeOptions { pattern: input.pattern, strategy: input.strategy.map(MergeStrategy::core), no_snap: input.no_snap, message: input.message };
        let r = bit_core::merge::merge(self.ws(), &self.workspace.remote(), &opts)?;
        Ok(Merged { components: merged_units(&r.components), snapped: snaps(&r.snapped), snap_skipped: r.snap_skipped.clone(), report: r })
    }
}

impl Capability for Units {
    const ID: &'static str = "cocycles.units/units";
    const ALIASES: &'static [&'static str] = &[
        "teambit.component/component",
        "teambit.component/snapping",
        "teambit.component/merging",
        "teambit.component/remove",
        "teambit.component/renaming",
        "teambit.component/forking",
        "teambit.component/checkout",
        "teambit.scope/export",
        "teambit.scope/importer",
        "teambit.workspace/eject",
    ];
    type Deps = (Workspace,);
    type Config = serde_json::Value;
    fn new((workspace,): (Arc<Workspace>,), _: serde_json::Value) -> Result<Self> {
        Ok(Units { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.write("units.snap", Self::snap);
        api.sensitive_write("units.tag", Self::tag);
        api.sensitive_write("units.export", Self::export);
        api.write("units.import", Self::import);
        api.write("units.checkout", Self::checkout);
        api.sensitive_write("units.reset", Self::reset);
        api.sensitive_write("units.remove", Self::remove);
        api.sensitive_write("units.delete", Self::delete);
        api.write("units.eject", Self::eject);
        api.write("units.fork", Self::fork);
        api.write("units.rename", Self::rename);
        api.write("units.merge", Self::merge);
        api.read("units.show", Self::show);
        api.read("units.log", Self::log);
        api.read("units.diff", Self::diff);
        api.read("units.blame", Self::blame);
    }
}
