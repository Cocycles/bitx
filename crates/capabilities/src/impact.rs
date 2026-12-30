//! `cocycles.impact`: what a change breaks. Read-only: nothing here changes the workspace.

use crate::units::Workspace;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

// ---------------------------------------------------------------------------------------------------------------
// graph

/// The dependency graph between units, in the workspace and in their scopes.
pub struct Graph {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DependentsInput {
    /// a unit id (`scope/name`, `name`, optionally `@version`)
    pub id: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Dependents {
    /// the unit, with the version it was looked up at
    pub id: String,
    /// dependents from the workspace's graph
    pub workspace_dependents: Vec<Dependent>,
    /// dependents from the scope's graph
    pub scope_dependents: Vec<Dependent>,
    /// never exported: the workspace's dependents are all there are
    pub new_component: bool,
    #[serde(skip)]
    pub core: bit_core::dependents::DependentsReport,
}

#[derive(Serialize, JsonSchema)]
pub struct Dependent {
    /// `scope/name@version`
    pub id: String,
    pub depth: usize,
    /// the dependency it reaches the unit through (the unit itself at depth 1)
    pub parent: String,
    /// the edge: `prod`, `dev`, `peer` or `ext`
    pub kind: String,
}

fn rows(v: &[bit_core::dependents::DependentInfo]) -> Vec<Dependent> {
    v.iter().map(|d| Dependent { id: d.id.clone(), depth: d.depth, parent: d.parent.clone(), kind: d.kind.to_string() }).collect()
}

impl Graph {
    pub fn dependents(&self, input: DependentsInput, _: &Progress) -> anyhow::Result<Dependents> {
        let r = bit_core::dependents::dependents(self.workspace.core(), &input.id)?;
        Ok(Dependents {
            id: r.id.clone(),
            workspace_dependents: rows(&r.workspace_dependents),
            scope_dependents: rows(&r.scope_dependents),
            new_component: r.new_component,
            core: r,
        })
    }
}

impl Capability for Graph {
    const ID: &'static str = "cocycles.impact/graph";
    const ALIASES: &'static [&'static str] = &["teambit.component/graph"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Graph { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("graph.dependents", Self::dependents);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// impact

/// What the workspace's changes do to their dependents: in the workspace, in their scopes and (when asked) in
/// other repositories and published packages.
pub struct Impact {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ImpactInput {
    /// a unit id or pattern (default: the new and modified units)
    pub pattern: Option<String>,
    /// don't ask bit.cloud for the scopes' dependents
    pub offline: bool,
    /// how each dependent reaches the change
    pub details: bool,
    /// a git revision to measure the changes from (default: each unit's last version)
    pub base: Option<String>,
    /// repositories (paths or git URLs) to check the changes against
    pub repos: Vec<String>,
    /// published packages (`name@version`) to check the changes against
    pub packages: Vec<String>,
}

/// `bitx impact --json`'s report.
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Checked(#[schemars(with = "Value")] pub bit_core::impact::Impact);

/// A workspace from manifests whose packages were never versioned has no last version to compare with: its changes
/// are measured from where the branch left the default branch (the commit, and how to name it).
pub fn default_base(ws: &bit_core::workspace::Workspace) -> Option<(String, String)> {
    if !ws.is_manifest_mode() {
        return None;
    }
    let bitmap = ws.bitmap().ok()?;
    if bitmap.entries.iter().any(|e| !e.is_new()) {
        return None;
    }
    bit_core::impact::default_branch_base(&ws.root)
}

/// The changes measured in `ws`, from `input.base`, the default base, or each unit's last version; with `details`,
/// the paths to each dependent. Reports one progress step (the measuring). Also for a repository that isn't a
/// workspace (`Workspace::unmanaged`), which the workspace capability doesn't cover.
pub fn measure(ws: &bit_core::workspace::Workspace, input: &ImpactInput, p: &Progress) -> anyhow::Result<bit_core::impact::Impact> {
    p.step("measuring the impact")?;
    let (pattern, offline) = (input.pattern.as_deref(), input.offline);
    let default_base = input.base.is_none().then(|| default_base(ws)).flatten();
    let r = match (&input.base, &default_base) {
        (Some(b), _) => bit_core::impact::impact_base(ws, b, pattern, offline),
        (None, Some((commit, label))) => bit_core::impact::impact_base(ws, commit, pattern, offline).map(|mut r| {
            r.base = Some(label.clone());
            r
        }),
        (None, None) => bit_core::impact::impact(ws, pattern, offline),
    };
    match r {
        // details: how each dependent reaches the change, from its own dependency graph
        Ok(mut r) if input.details && !offline => bit_core::impact::paths(ws, &mut r).map(|_| r),
        other => other,
    }
}

/// The versions the changes are measured from that the local scope doesn't have (a fresh clone, offline): what
/// changed in them can't be told. `None` when nothing is missing; else what's missing and how to get it.
pub fn base_missing(ws: &bit_core::workspace::Workspace, r: &bit_core::impact::Impact, offline: bool) -> Option<String> {
    if r.base_missing.is_empty() {
        return None;
    }
    let (n, file) = (r.base_missing.len(), if ws.is_manifest_mode() { "bit.lock" } else { ".bitmap" });
    let shown = if n > 3 { format!("{}, +{} more", r.base_missing[..3].join(", "), n - 3) } else { r.base_missing.join(", ") };
    let fetch = if offline { bit_core::cmds!("run {BIT} impact without --offline (it fetches them), or {BIT} import first") } else { bit_core::cmds!("{BIT} import fetches them") };
    let what = format!("the version{s} {file} records for {n} component{s} {are} in the local scope ({shown})", s = if n == 1 { "" } else { "s" }, are = if n == 1 { "isn't" } else { "aren't" });
    Some(format!("{what} - {fetch}"))
}

/// What the changes do to each repository (read, not installed) and published package's tarball named.
pub fn check_consumers(ws: &bit_core::workspace::Workspace, r: &mut bit_core::impact::Impact, repos: &[String], packages: &[String]) {
    if repos.is_empty() && packages.is_empty() {
        return;
    }
    let targets = bit_core::consumers::targets_for(ws, &r.api_changes, &r.seeds, r.base_commit.as_deref());
    r.consumers = repos.iter().map(|p| bit_core::consumers::check_repo(p, &targets)).collect();
    r.consumers.extend(packages.iter().map(|p| bit_core::consumers::check_package(&ws.root, p, &targets)));
}

impl Impact {
    /// The measurement alone ([`measure`] in this workspace): what the CLI draws its own progress around.
    pub fn measure(&self, input: &ImpactInput, p: &Progress) -> anyhow::Result<bit_core::impact::Impact> {
        measure(self.workspace.core(), input, p)
    }

    /// `impact.check`: the measurement, then the consumers named. Fails when versions it measures from are missing
    /// and nothing could be measured.
    pub fn check(&self, input: ImpactInput, p: &Progress) -> anyhow::Result<Checked> {
        let ws = self.workspace.core();
        let mut r = measure(ws, &input, p)?;
        if let Some(why) = base_missing(ws, &r, input.offline) {
            if r.seeds.is_empty() {
                return Err(harmony::Error::precondition_failed(format!("can't tell what changed: {why}")).into());
            }
        }
        p.step("checking consumers")?;
        check_consumers(ws, &mut r, &input.repos, &input.packages);
        Ok(Checked(r))
    }
}

impl Capability for Impact {
    const ID: &'static str = "cocycles.impact/impact";
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(Impact { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("impact.check", Self::check);
    }
}
