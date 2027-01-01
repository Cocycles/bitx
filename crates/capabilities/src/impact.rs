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

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct UnitsGraphInput {
    /// also what the workspace's units depend on outside it, and their dependencies (slower: their recorded
    /// graphs are read, fetched when missing)
    pub include_dependencies: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct UnitsGraph {
    /// `scope/name@version`, sorted
    pub nodes: Vec<String>,
    /// sorted by `source->target`
    pub edges: Vec<GraphEdge>,
}

#[derive(Serialize, JsonSchema)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    /// the edge: `prod`, `dev`, `peer` or `ext`
    pub kind: String,
}

/// `graph.units` for a caller holding bit-core's workspace (the CLI's graph views, the IDE server): the nodes and
/// the edges `(source, target, kind)`, sorted by `source->target`; only the workspace's units unless
/// `include_dependencies`.
pub fn units_graph(ws: &bit_core::workspace::Workspace, include_dependencies: bool) -> anyhow::Result<(Vec<String>, Vec<(String, String, String)>)> {
    let remote = bit_core::remote::Remote::new();
    // the workspace components only: what's outside it isn't walked (its recorded graphs fetched and read), as
    // none of it is shown
    let g = if include_dependencies { bit_core::comp_graph::DepsGraph::build_workspace(ws, &remote)? } else { bit_core::comp_graph::DepsGraph::build_workspace_local(ws, &remote)? };
    let local: Option<std::collections::HashSet<String>> = (!include_dependencies).then(|| ws.bitmap().map(|b| b.entries.iter().map(|e| e.id_with_version()).collect())).transpose()?;
    let keep = |n: &str| local.as_ref().is_none_or(|l| l.contains(n));
    let nodes: Vec<String> = g.nodes.iter().filter(|n| keep(n)).cloned().collect();
    let mut edges: Vec<(String, String, String)> =
        g.edges.iter().flat_map(|(s, ts)| ts.iter().map(move |(t, k)| (s.clone(), t.clone(), k.clone()))).filter(|(s, t, _)| keep(s) && keep(t)).collect();
    edges.sort_by(|a, b| format!("{}->{}", a.0, a.1).cmp(&format!("{}->{}", b.0, b.1)));
    Ok((nodes, edges))
}

impl Graph {
    /// bit-core's workspace, for the CLI's views of the graph.
    pub fn workspace(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    /// The workspace's units and the dependencies between them.
    pub fn units(&self, input: UnitsGraphInput, _: &Progress) -> anyhow::Result<UnitsGraph> {
        let (nodes, edges) = units_graph(self.workspace.core(), input.include_dependencies)?;
        Ok(UnitsGraph { nodes, edges: edges.into_iter().map(|(source, target, kind)| GraphEdge { source, target, kind }).collect() })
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
        api.read("graph.units", Self::units);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// api

/// Each unit's public API, read natively from its source (`bitx api`, alias `schema`).
pub struct PublicApi {
    workspace: Arc<Workspace>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ApiShowInput {
    /// a unit id or pattern (default: the new and modified units)
    pub pattern: Option<String>,
    /// without a pattern: every unit, not only the new and modified ones
    pub unmodified: bool,
}

/// One entry per selected unit: its id, main file and exported items (kind, name, signature), its other entry
/// points and what couldn't be read. Empty when nothing is selected.
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct ApiShown {
    #[schemars(with = "Vec<Value>")]
    pub units: Vec<bit_core::api::PackageApi>,
    /// the units selected, for the CLI's view
    #[serde(skip)]
    pub ids: Vec<bit_core::models::ComponentId>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ApiDiffInput {
    /// a unit id or pattern (default: the new and modified units)
    pub pattern: Option<String>,
    /// without a pattern: every unit, not only the new and modified ones
    pub unmodified: bool,
    /// a git revision to compare with (default: each unit's current version; in a workspace from manifests whose
    /// packages were never versioned, where the branch left the default branch)
    pub base: Option<String>,
    /// syntax only: don't ask the workspace's TypeScript about the type changes syntax can't judge (faster)
    pub syntax: bool,
}

/// Each compared unit's API changes, the verdict they call for and what it rests on.
#[derive(Serialize, JsonSchema)]
pub struct ApiDiff {
    /// the git revision compared with, as named; absent: each unit's current version
    pub since: Option<String>,
    /// one per compared unit: its id, `new` (never versioned: nothing to compare), the version `bump` its changes
    /// call for (`major`, `review`, `minor`, `patch`) and the `changes` (name, kind, change, before, after, verdict,
    /// reason)
    #[schemars(with = "Vec<Value>")]
    pub units: Vec<Value>,
    /// units whose API couldn't be read, so weren't compared (not "no change"): `[id, why]`
    pub not_compared: Vec<(String, String)>,
    /// what the TypeScript pass did (ran, version, refined, skipped…)
    #[schemars(with = "Value")]
    pub types: bit_core::api::TypesPass,
    /// the compared units' changes (`None`: a new unit), for the CLI's view
    #[serde(skip)]
    pub changes: Vec<(bit_core::models::ComponentId, Option<Vec<bit_core::api::ApiChange>>)>,
    /// something was compared (false: no unit selected and no git base), for the CLI's view
    #[serde(skip)]
    pub compared: bool,
}

impl PublicApi {
    /// bit-core's workspace, for the CLI's API views.
    pub fn workspace(&self) -> &bit_core::workspace::Workspace {
        self.workspace.core()
    }

    /// `api.diff` (`bitx api --diff`): each selected unit's API changes since its current version, or since a git
    /// revision (`base`, or the default base of a never-versioned manifest workspace). Nothing selected: no units,
    /// no step. One progress step, the comparing.
    pub fn diff(&self, input: ApiDiffInput, p: &Progress) -> anyhow::Result<ApiDiff> {
        let ws = self.workspace.core();
        // against git: an explicit base, or where the branch left main while no component has a version (impact's
        // default), so a repository never versioned with bitx still gets its API changes
        let since = match &input.base {
            Some(b) => Some((b.clone(), b.clone())),
            None => default_base(ws),
        };
        let (since, not_compared, changes, types) = match since {
            Some((rev, label)) => {
                p.step("comparing the APIs")?;
                let r = bit_core::impact::api_changes_since(ws, &rev, input.pattern.as_deref(), !input.syntax)?;
                // (a component whose API wasn't read - its reader stopped - couldn't be compared: said, not "no change")
                let unread: Vec<(String, String)> = r.types.partial.iter().filter(|(_, why)| why.starts_with(bit_core::api_python::NOT_READ)).map(|(id, why)| (id.clone(), why.clone())).collect();
                let changes: Vec<_> = r
                    .seeds
                    .iter()
                    .filter(|id| !unread.iter().any(|(u, _)| *u == id.to_string()))
                    .map(|id| (id.clone(), Some(r.api_changes.get(&id.to_string()).cloned().unwrap_or_default())))
                    .collect();
                (Some(label), unread, changes, r.types)
            }
            None => {
                let ids = bit_core::api::select(ws, input.pattern.as_deref(), input.unmodified)?;
                if ids.is_empty() {
                    return Ok(ApiDiff { since: None, units: Vec::new(), not_compared: Vec::new(), types: Default::default(), changes: Vec::new(), compared: false });
                }
                // (the TypeScript pass takes seconds on a large workspace: a step the caller can show)
                p.step("comparing the APIs")?;
                let mut changes = bit_core::api::workspace_changes(ws, &ids)?;
                // the type changes syntax can't judge, judged by the workspace's own TypeScript
                let types = if input.syntax { bit_core::api::TypesPass { skipped: Some("--syntax".into()), ..Default::default() } } else { bit_core::api::refine_with_typescript(ws, &mut changes) };
                (None, Vec::new(), changes, types)
            }
        };
        let units = changes.iter().map(|(id, c)| serde_json::json!({ "id": id.to_string(), "new": c.is_none(), "bump": c.as_deref().map(bit_core::api::bump), "changes": c })).collect();
        Ok(ApiDiff { since, units, not_compared, types, changes, compared: true })
    }

    pub fn show(&self, input: ApiShowInput, _: &Progress) -> anyhow::Result<ApiShown> {
        let ws = self.workspace.core();
        let ids = bit_core::api::select(ws, input.pattern.as_deref(), input.unmodified)?;
        if ids.is_empty() {
            return Ok(ApiShown { units: Vec::new(), ids });
        }
        Ok(ApiShown { units: bit_core::api::workspace_api(ws, &ids)?, ids })
    }
}

impl Capability for PublicApi {
    const ID: &'static str = "cocycles.impact/api";
    const ALIASES: &'static [&'static str] = &["teambit.semantics/schema"];
    type Deps = (Workspace,);
    type Config = Value;
    fn new((workspace,): (Arc<Workspace>,), _: Value) -> Result<Self> {
        Ok(PublicApi { workspace })
    }
    fn api(api: &mut Api<Self>) {
        api.read("api.show", Self::show);
        api.read("api.diff", Self::diff);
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
