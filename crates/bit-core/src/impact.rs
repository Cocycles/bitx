//! `bitx impact`: who uses what you're changing, broken down the way bit.cloud's lane impact panel does
//! (dot-lanes/cloud-lanes/lane-impact.ts): the lane's own scope, the rest of its organization, other
//! organizations, and per change. Dependents come from bit.cloud's dependency index (`componentsImpact`:
//! every component that uses them, transitively, that you can see) and from the workspace itself, so new
//! and unexported components count too.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use crate::platform::Canonical;

use anyhow::{anyhow, Result};
use serde::Serialize;
use serde_json::{json, Value};

use crate::models::ComponentId;
use crate::remote::symphony;
use crate::workspace::Workspace;

#[derive(Debug, Serialize, Clone)]
pub struct ImpactEntity {
    pub id: String,
    pub count: usize,
    #[serde(rename = "componentIds")]
    pub component_ids: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ChangeImpact {
    #[serde(rename = "componentId")]
    pub component_id: String,
    pub count: usize,
    #[serde(rename = "scopeCount")]
    pub scope_count: usize,
    #[serde(rename = "componentIds")]
    pub component_ids: Vec<String>,
}

/// bit.cloud's `LaneImpact`, plus what was asked and where the dependents came from.
#[derive(Debug, Default, Serialize)]
pub struct Impact {
    /// the changed components the impact is computed for
    pub seeds: Vec<String>,
    /// the scope "your scope" means: the lane's, else the workspace's default scope
    #[serde(rename = "laneScope")]
    pub lane_scope: String,
    pub total: usize,
    /// dependents in the lane's own scope
    pub components: Vec<String>,
    /// other scopes of the lane's organization
    pub scopes: Vec<ImpactEntity>,
    /// other organizations
    pub accounts: Vec<ImpactEntity>,
    /// per change, the dependents that use it
    pub changes: Vec<ChangeImpact>,
    /// bit.cloud was asked (false: workspace only)
    pub remote: bool,
    #[serde(skip_serializing_if = "Option::is_none", rename = "remoteError")]
    pub remote_error: Option<String>,
    /// bit.cloud was asked without a login: dependents in private scopes aren't included
    #[serde(rename = "publicOnly")]
    pub public_only: bool,
    /// per dependent, how it reaches a change: [dependent, …, change] (with `paths`)
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub paths: BTreeMap<String, Vec<String>>,
    /// per change, the other changes that use it (dependents inside the change set, which `total` leaves out)
    #[serde(skip_serializing_if = "BTreeMap::is_empty", rename = "withinChanges")]
    pub within: BTreeMap<String, Vec<String>>,
    /// per change, those of `within` that don't depend on it themselves: the workspace component each reaches it
    /// through (`web` uses `dough` through `menu`)
    #[serde(skip_serializing_if = "BTreeMap::is_empty", rename = "withinThrough")]
    pub within_through: BTreeMap<String, BTreeMap<String, String>>,
    /// `--base`: the git revision the changes are measured from (seeds are the components whose files differ)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// `--base`: per changed component, what changed in its public API since `base` (main entry, then entry points
    /// as `<subpath>:<export>`); a component whose API didn't change has none
    #[serde(skip_serializing_if = "BTreeMap::is_empty", rename = "apiChanges")]
    pub api_changes: BTreeMap<String, Vec<crate::api::ApiChange>>,
    /// `--base`: what the workspace's TypeScript judged of the type changes (or why it didn't)
    #[serde(skip_serializing_if = "Option::is_none", rename = "typescript")]
    pub types: Option<crate::api::TypesPass>,
    /// `--repo`: what the API changes do to each repository named
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub consumers: Vec<crate::consumers::ConsumerReport>,
    /// `--base`: the revision the changed components' old sources are read at (for TypeScript to judge consumers'
    /// code against them); else their current versions are
    #[serde(skip)]
    pub base_commit: Option<String>,
    /// the components whose version the workspace records (bit.lock, .bitmap) isn't in the local scope (`id@version`,
    /// a fresh clone's before anything fetched them - `--offline`): what changed in them since it couldn't be read,
    /// so they're in neither `seeds` nor the API changes
    #[serde(skip_serializing_if = "Vec::is_empty", rename = "baseMissing")]
    pub base_missing: Vec<String>,
}

/// Per seed, the other seeds that depend on it: the dependents `compute` leaves out of the impact.
pub fn within(dependents: &BTreeMap<ComponentId, BTreeSet<String>>, seeds: &BTreeSet<String>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, uses) in dependents {
        let id = id.to_string();
        if !seeds.contains(&id) {
            continue;
        }
        for u in uses.iter().filter(|u| **u != id && seeds.contains(*u)) {
            out.entry(u.clone()).or_default().push(id.clone());
        }
    }
    out
}

/// Of `within`'s users (per seed), those without a dependency of their own on the seed, in the workspace's dependency
/// graph `deps` (component → its component dependencies): the dependency each reaches the seed through - the first hop
/// of its shortest path. A user the graph has no path for (bit.cloud's alone) is left as it is.
pub fn within_through(deps: &HashMap<String, Vec<String>>, within: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (seed, users) in within {
        for u in users {
            let own = deps.get(u).map(Vec::as_slice).unwrap_or_default();
            if own.contains(seed) {
                continue;
            }
            // breadth-first from the user's own dependencies, each remembering the one it started from
            let mut seen: BTreeSet<&str> = BTreeSet::from([u.as_str()]);
            let mut queue: std::collections::VecDeque<(&str, &str)> = own.iter().map(|d| (d.as_str(), d.as_str())).collect();
            while let Some((n, first)) = queue.pop_front() {
                if !seen.insert(n) {
                    continue;
                }
                if deps.get(n).is_some_and(|d| d.contains(seed)) {
                    out.entry(seed.clone()).or_default().insert(u.clone(), first.to_string());
                    break;
                }
                queue.extend(deps.get(n).into_iter().flatten().map(|d| (d.as_str(), first)));
            }
        }
    }
    out
}

/// The workspace's component graph as `within_through` reads it: each component's component dependencies, by id
pub fn component_deps(st: &crate::status::StatusReport) -> HashMap<String, Vec<String>> {
    st.components.iter().map(|c| (c.id.to_string(), c.fs_component_deps.iter().chain(c.pending_import_deps.iter()).map(|d| d.to_string()).collect())).collect()
}

fn owner(scope: &str) -> &str {
    scope.split_once('.').map(|(o, _)| o).unwrap_or(scope)
}

/// The partition of `computeLaneImpact`: dependents (each with the seeds it uses) outside the seeds,
/// by the lane's scope, the rest of its organization, and other organizations.
pub fn compute(dependents: &BTreeMap<ComponentId, BTreeSet<String>>, lane_scope: &str, seeds: &BTreeSet<String>) -> (usize, Vec<String>, Vec<ImpactEntity>, Vec<ImpactEntity>, Vec<ChangeImpact>) {
    let lane_owner = owner(lane_scope);
    let mut components = Vec::new();
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_owner: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_change: BTreeMap<String, Vec<&ComponentId>> = BTreeMap::new();
    let mut total = 0;
    for (id, uses) in dependents {
        if seeds.contains(&id.to_string()) {
            continue;
        }
        total += 1;
        if id.scope == lane_scope {
            components.push(id.to_string());
        } else if owner(&id.scope) == lane_owner {
            by_scope.entry(id.scope.clone()).or_default().push(id.to_string());
        } else {
            by_owner.entry(owner(&id.scope).to_string()).or_default().push(id.to_string());
        }
        for u in uses {
            if seeds.contains(u) {
                by_change.entry(u.clone()).or_default().push(id);
            }
        }
    }
    let entity = |(id, ids): (String, Vec<String>)| ImpactEntity { id, count: ids.len(), component_ids: ids };
    let mut scopes: Vec<ImpactEntity> = by_scope.into_iter().map(entity).collect();
    let mut accounts: Vec<ImpactEntity> = by_owner.into_iter().map(entity).collect();
    let mut changes: Vec<ChangeImpact> = by_change
        .into_iter()
        .map(|(c, ids)| ChangeImpact {
            component_id: c,
            count: ids.len(),
            scope_count: ids.iter().map(|i| i.scope.as_str()).collect::<BTreeSet<_>>().len(),
            component_ids: ids.iter().map(|i| i.to_string()).collect(),
        })
        .collect();
    scopes.sort_by(|a, b| b.count.cmp(&a.count).then(a.id.cmp(&b.id)));
    accounts.sort_by(|a, b| b.count.cmp(&a.count).then(a.id.cmp(&b.id)));
    changes.sort_by(|a, b| b.count.cmp(&a.count).then(a.component_id.cmp(&b.component_id)));
    (total, components, scopes, accounts, changes)
}

/// The components `bitx impact` starts from: the pattern's, else what you're changing (new, modified,
/// snapped and not exported) and, on a lane, the lane's components.
pub fn seeds(ws: &Workspace, st: &crate::status::StatusReport, pattern: Option<&str>) -> Result<(Vec<ComponentId>, Option<crate::heads::LaneId>)> {
    if let Some(p) = pattern {
        return Ok((crate::defender::select(ws, Some(p), false)?, st.lane.clone()));
    }
    // (a deletion too: its dependents lose it)
    let mut out: BTreeSet<ComponentId> = st.components.iter().filter(|c| c.is_new || c.is_modified() || c.pending_delete).map(|c| c.id.clone()).collect();
    out.extend(st.staged.iter().map(|s| s.id.clone()));
    if let Some(l) = &st.lane {
        let repo = crate::repo::Repository::open(&ws.scope_path)?;
        if let Some(lane) = crate::heads::Lane::load(&repo, l)? {
            out.extend(lane.components.keys().cloned());
        }
    }
    Ok((out.into_iter().collect(), st.lane.clone()))
}

/// Workspace dependents of each seed, transitively: dependent → the seeds it reaches.
pub fn workspace_dependents(st: &crate::status::StatusReport, seeds: &[ComponentId]) -> BTreeMap<ComponentId, BTreeSet<String>> {
    // reverse edges: dependency → its workspace dependents (the component dependencies status works with)
    let mut users: HashMap<ComponentId, Vec<ComponentId>> = HashMap::new();
    for c in &st.components {
        // (a component pending import has its files' dependencies aside: it isn't loaded, but its dependents count)
        for d in c.fs_component_deps.iter().chain(c.pending_import_deps.iter()) {
            users.entry(d.clone()).or_default().push(c.id.clone());
        }
    }
    let mut out: BTreeMap<ComponentId, BTreeSet<String>> = BTreeMap::new();
    for seed in seeds {
        let mut stack = vec![seed.clone()];
        let mut seen: BTreeSet<ComponentId> = BTreeSet::new();
        while let Some(n) = stack.pop() {
            for u in users.get(&n).into_iter().flatten() {
                if seen.insert(u.clone()) {
                    out.entry(u.clone()).or_default().insert(seed.to_string());
                    stack.push(u.clone());
                }
            }
        }
    }
    out
}

/// bit.cloud's own lane impact panel (`laneImpact`), for an exported lane. `None` when the server
/// doesn't have the query yet.
fn remote_lane_impact(lane: &crate::heads::LaneId) -> Result<Option<Value>> {
    let q = "query LANE_IMPACT($id: String!) { laneImpact(id: $id) { total components { id } scopes { id count componentIds } accounts { id count componentIds } changes { componentId count scopeCount componentIds } } }";
    match symphony(q, json!({ "id": format!("{}/{}", lane.scope, lane.name) })) {
        Ok(d) if d["laneImpact"].is_object() => Ok(Some(d["laneImpact"].clone())),
        Ok(_) => Ok(None),
        Err(e) if format!("{e}").contains("Cannot query field") => Ok(None),
        Err(e) => Err(e),
    }
}

/// bit.cloud's dependents of `ids` (transitive, those you can see), without versions.
fn remote_dependents(ids: &[String]) -> Result<Vec<String>> {
    let d = symphony("query IMPACT($s: [String]!) { componentsImpact(seeders: $s) { totalComponents } }", json!({ "s": ids }))?;
    Ok(d["componentsImpact"]["totalComponents"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|s| s.split('@').next().unwrap_or(s).to_string()).collect())
}

const REMOTE_CONCURRENCY: usize = 24;

pub fn impact(ws: &Workspace, pattern: Option<&str>, offline: bool) -> Result<Impact> {
    let st = crate::status::status(ws)?;
    let (seed_ids, lane) = seeds(ws, &st, pattern)?;
    // on an exported lane, the lane's impact as bit.cloud shows it, in one query
    let exported_lane = match (offline, pattern, &lane) {
        (false, None, Some(l)) => crate::repo::Repository::open(&ws.scope_path).ok().and_then(|r| crate::heads::Lane::load(&r, l).ok().flatten()).is_some_and(|x| !x.is_new).then_some(l),
        _ => None,
    };
    // the API changes of the modified ones since their own last versions (no git revision needed), worked out
    // while the dependents are: the TypeScript pass over types left to inference takes seconds
    let (impact, api) = std::thread::scope(|s| {
        let api = s.spawn(|| changed_components_with_pass(ws, true));
        let impact = (|| -> Result<Impact> {
            let mut lane_error = None;
            if let Some(l) = exported_lane {
                match remote_lane_impact(l) {
                    Ok(Some(v)) => return Ok(lane_impact(&v, l, &seed_ids)),
                    Ok(None) => {}
                    // (the workspace's and each change's dependents instead, and the reason said)
                    Err(e) => lane_error = Some(format!("lane impact: {e:#}")),
                }
            }
            let mut impact = impact_for(ws, &st, &seed_ids, lane.as_ref(), offline)?;
            if let Some(e) = lane_error {
                impact.remote_error.get_or_insert(e);
            }
            Ok(impact)
        })();
        (impact, api.join())
    });
    // (an API reading that failed is an error, never "no API changes")
    let (changes, types) = api.map_err(|p| {
        let why = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "it panicked".into());
        anyhow!("the API changes couldn't be read: {why}")
    })?;
    let mut impact = impact?;
    impact.api_changes = changes.into_iter().filter(|(id, _)| seed_ids.contains(id)).map(|(id, c)| (id.to_string(), c)).collect();
    impact.types = Some(types);
    impact.base_missing = base_missing(&st.components, pattern.map(|_| seed_ids.as_slice()));
    Ok(impact)
}

/// The components (of `only`, when given) whose recorded version isn't in the local scope - status can't compare
/// their files with it, so they read as unchanged: `id@version`.
fn base_missing(components: &[crate::status::ComponentStatus], only: Option<&[ComponentId]>) -> Vec<String> {
    components.iter().filter(|c| c.import_pending && !c.version.is_empty()).filter(|c| only.is_none_or(|o| o.contains(&c.id))).map(|c| format!("{}@{}", c.id, c.version)).collect()
}

/// bit.cloud's lane impact panel's answer (`laneImpact`) as an `Impact`
fn lane_impact(v: &Value, l: &crate::heads::LaneId, seed_ids: &[ComponentId]) -> Impact {
    let strs = |x: &Value| x.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>();
    let entities = |x: &Value| x.as_array().into_iter().flatten().map(|e| ImpactEntity { id: e["id"].as_str().unwrap_or_default().to_string(), count: e["count"].as_u64().unwrap_or(0) as usize, component_ids: strs(&e["componentIds"]) }).collect::<Vec<_>>();
    Impact {
        seeds: seed_ids.iter().map(|i| i.to_string()).collect(),
        lane_scope: l.scope.clone(),
        total: v["total"].as_u64().unwrap_or(0) as usize,
        components: v["components"].as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(|s| s.split('@').next().unwrap_or(s).to_string())).collect(),
        scopes: entities(&v["scopes"]),
        accounts: entities(&v["accounts"]),
        changes: v["changes"].as_array().into_iter().flatten().map(|c| ChangeImpact { component_id: c["componentId"].as_str().unwrap_or_default().to_string(), count: c["count"].as_u64().unwrap_or(0) as usize, scope_count: c["scopeCount"].as_u64().unwrap_or(0) as usize, component_ids: strs(&c["componentIds"]) }).collect(),
        remote: true,
        public_only: crate::global_config::GlobalConfig::load().token().is_none(),
        ..Default::default()
    }
}

/// Who uses `seed_ids`: the workspace's dependents and (unless offline) bit.cloud's, partitioned like bit.cloud's
/// lane impact panel.
pub fn impact_for(ws: &Workspace, st: &crate::status::StatusReport, seed_ids: &[ComponentId], lane: Option<&crate::heads::LaneId>, offline: bool) -> Result<Impact> {
    // "your scope": the lane's; on main the changed components' own scope (the one most of them are in) - the
    // workspace's default scope is only where new components go, and can be another organization's entirely
    let lane_scope = match lane {
        Some(l) => l.scope.clone(),
        None => {
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for s in seed_ids.iter().map(|i| i.scope.as_str()).filter(|s| !s.is_empty()) {
                *counts.entry(s).or_default() += 1;
            }
            match counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))) {
                Some((s, _)) => s.to_string(),
                None => ws.default_scope()?.unwrap_or_default(),
            }
        }
    };
    let seed_strs: BTreeSet<String> = seed_ids.iter().map(|i| i.to_string()).collect();
    let mut dependents = workspace_dependents(st, seed_ids);
    let mut remote_error = None;
    // exported seeds only: bit.cloud doesn't know the rest
    let exported: Vec<String> = seed_ids.iter().filter(|i| !i.scope.is_empty()).map(|i| i.to_string()).collect();
    if !offline && !exported.is_empty() {
        // one query per change (the per-change breakdown), a bounded number at a time: bit.cloud slows
        // down a burst of hundreds
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: std::sync::Mutex<Vec<(String, Result<Vec<String>>)>> = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..REMOTE_CONCURRENCY.min(exported.len()) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(id) = exported.get(i) else { break };
                    let r = remote_dependents(&[format!("{id}@latest")]);
                    results.lock().unwrap().push((id.clone(), r));
                });
            }
        });
        let results = results.into_inner().unwrap();
        for (seed, r) in results {
            match r {
                Ok(ids) => {
                    for d in ids {
                        dependents.entry(ComponentId::parse(&d).0).or_default().insert(seed.clone());
                    }
                }
                Err(e) => {
                    remote_error.get_or_insert(format!("{e:#}"));
                }
            }
        }
    }
    let (total, components, scopes, accounts, changes) = compute(&dependents, &lane_scope, &seed_strs);
    let within = within(&dependents, &seed_strs);
    let within_through = within_through(&component_deps(st), &within);
    let public_only = !offline && crate::global_config::GlobalConfig::load().token().is_none();
    Ok(Impact { seeds: seed_strs.into_iter().collect(), lane_scope, total, components, scopes, accounts, changes, remote: !offline, remote_error, public_only, paths: BTreeMap::new(), within, within_through, base: None, api_changes: BTreeMap::new(), types: None, consumers: Vec::new(), base_commit: None, base_missing: Vec::new() })
}

/// The merge-base of HEAD with the default branch (`origin/HEAD`, else `origin/main`, `main`, `origin/master`,
/// `master`): where the current branch left it. (commit, branch); None outside git or without such a branch.
pub fn default_branch_base(root: &std::path::Path) -> Option<(String, String)> {
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(root).args(args).stderr(std::process::Stdio::null()).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    let head_ref = git(&["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]);
    let branch = head_ref.into_iter().chain(["origin/main", "main", "origin/master", "master"].map(String::from)).find(|b| git(&["rev-parse", "--verify", "--quiet", &format!("{b}^{{commit}}")]).is_some())?;
    let commit = git(&["merge-base", "HEAD", &branch])?;
    Some((commit, branch))
}

/// The workspace components whose files differ from `commit` (committed since, uncommitted, or untracked): each
/// changed file belongs to the component whose directory holds it.
pub fn changed_since(ws: &Workspace, commit: &str) -> Result<BTreeSet<ComponentId>> {
    let git = |args: &[&str]| -> Result<std::process::Output> {
        let o = std::process::Command::new("git").arg("-C").arg(&ws.root).args(args).output().map_err(|e| anyhow!("git: {e}"))?;
        Ok(o)
    };
    // the repo's root may be above the workspace's: paths from git are made relative to the workspace
    let top = String::from_utf8_lossy(&git(&["rev-parse", "--show-toplevel"])?.stdout).trim().to_string();
    // (a path that can't be resolved is an error: an empty prefix would match no changed file - "nothing changed")
    let ws_dir = std::path::Path::new(&ws.root).canonical().map_err(|e| anyhow!("{}: {e}", ws.root.display()))?;
    let top_dir = std::path::Path::new(&top).canonical().map_err(|e| anyhow!("the git repository's root {top:?}: {e}"))?;
    let prefix = ws_dir.strip_prefix(&top_dir).map(|p| p.to_string_lossy().replace('\\', "/")).map_err(|_| anyhow!("the workspace {} isn't inside its git repository {}", ws_dir.display(), top_dir.display()))?;
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for args in [vec!["diff", "--name-only", "--no-renames", commit, "--"], vec!["ls-files", "--others", "--exclude-standard", "--full-name"]] {
        let o = git(&args)?;
        if !o.status.success() {
            return Err(anyhow!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
        }
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let rel = if prefix.is_empty() { Some(line) } else { line.strip_prefix(&format!("{prefix}/")) };
            if let Some(r) = rel {
                changed.insert(r.to_string());
            }
        }
    }
    let bitmap = ws.bitmap()?;
    // each changed file to the component whose directory holds it (the deepest; a package root owns the rest of the
    // repo but the workspace's own files; the workspace-root component - workspace config - isn't a seed)
    let mut seed_set: BTreeSet<ComponentId> = BTreeSet::new();
    for f in &changed {
        let owner = bitmap
            .entries
            .iter()
            .filter(|e| !e.is_workspace_root())
            .filter(|e| e.is_package_root() || f.starts_with(&format!("{}/", e.root_dir())))
            .max_by_key(|e| if e.is_package_root() { 0 } else { e.root_dir().len() });
        let workspace_file = matches!(f.as_str(), "workspace.jsonc" | "bit.lock" | ".bitmap" | ".mcp.json");
        if let Some(e) = owner.filter(|e| !(e.is_package_root() && workspace_file)) {
            seed_set.insert(e.id());
        }
    }
    Ok(seed_set)
}

/// The API changes of the workspace's components with changes of their own (new ones have no API to compare),
/// by id - with the workspace's TypeScript judging the type changes when `typescript` and it's installed. What
/// `bitx tag` and the CI runs read before snapping or tagging (afterwards there's nothing to compare).
pub fn changed_components(ws: &Workspace, typescript: bool) -> BTreeMap<ComponentId, Vec<crate::api::ApiChange>> {
    changed_components_with_pass(ws, typescript).0
}

/// `changed_components`, with what the TypeScript pass did (and the exports left to inference it couldn't compare)
/// (A failure to work them out is in the pass's `api_error`, the map empty: never read as "no API change".)
pub fn changed_components_with_pass(ws: &Workspace, typescript: bool) -> (BTreeMap<ComponentId, Vec<crate::api::ApiChange>>, crate::api::TypesPass) {
    use crate::api::{ApiChange, TypesPass};
    let failed = |why: String| (Default::default(), TypesPass { api_error: Some(why), ..Default::default() });
    let report = match crate::status::status(ws) {
        Ok(r) => r.with_api(ws),
        Err(e) => return failed(format!("{e:#}")),
    };
    let api = match (report.api, report.api_error) {
        (Some(api), _) => api,
        (None, why) => return failed(why.unwrap_or_else(|| "the API changes couldn't be worked out".into())),
    };
    let mut list: Vec<(ComponentId, Option<Vec<ApiChange>>)> = api.into_iter().map(|(id, c)| (id, Some(c))).collect();
    let pass = if typescript { crate::api::refine_with_typescript(ws, &mut list) } else { TypesPass::default() };
    (list.into_iter().filter_map(|(id, c)| c.filter(|c| !c.is_empty()).map(|c| (id, c))).collect(), pass)
}

/// The API changes of the workspace components without changes of their own that depend (directly or through other
/// workspace components) on one whose files changed: what a tag auto-tags along. Each one's exports are compared
/// through the workspace's TypeScript between its version, reading its changed dependencies at their versions too,
/// and now - a type it names from a dependency that narrowed narrows its own API, its text the same
/// (`tooltip?: Omit<TooltipProps, …>` when TooltipProps narrowed). What `bitx tag` and `ci merge` bump an auto-tagged
/// dependent by. Those whose API reads the same aren't in the map. Without TypeScript (or the workspace installed)
/// nothing can be compared: the pass's `skipped` says why. `seeds`: the changed components to start from - those
/// whose own API changed (None: every component whose files changed); a change that leaves a component's API as it
/// was (a default value, an implementation) can't change its dependents' types. `own`: the changed components' own
/// API changes as `changed_components_with_pass` read them (one whose API didn't change absent) and its pass - with
/// them, a dependent whose changed dependencies all either only added exports (`additions_only`) or didn't change
/// their API isn't compared (no old versions written, no TypeScript): nothing its types name changed, and an export
/// added can't be named by a version that didn't have it - unless its code (or a package it reaches) reads a
/// workspace package as a whole module (`import * as x`), whose type does grow; that one is compared. (A changed
/// component the pass couldn't fully compare - uncompared, failed, read in part - keeps its dependents compared.)
pub fn dependent_changes(ws: &Workspace, seeds: Option<&HashSet<ComponentId>>, own: Option<(&BTreeMap<ComponentId, Vec<crate::api::ApiChange>>, &crate::api::TypesPass)>) -> (BTreeMap<ComponentId, Vec<crate::api::ApiChange>>, crate::api::TypesPass) {
    use crate::api::{ApiChange, TypesPass};
    let report = match crate::status::status(ws) {
        Ok(r) => r,
        Err(e) => return (Default::default(), TypesPass { api_error: Some(format!("{e:#}")), ..Default::default() }),
    };
    let changed: HashSet<&ComponentId> = report.components.iter().filter(|c| c.files_modified() && !c.is_new).map(|c| &c.id).collect();
    let starts: HashSet<&ComponentId> = changed.iter().copied().filter(|id| seeds.is_none_or(|s| s.contains(*id))).collect();
    if starts.is_empty() {
        return Default::default();
    }
    // the dependents, transitively (what a tag takes along: versioned, unchanged themselves)
    let mut reached: HashSet<&ComponentId> = starts.clone();
    loop {
        let before = reached.len();
        for c in &report.components {
            if !reached.contains(&c.id) && !c.is_new && !c.local_only && !c.version.is_empty() && c.fs_component_deps.iter().any(|d| reached.contains(d)) {
                reached.insert(&c.id);
            }
        }
        if reached.len() == before {
            break;
        }
    }
    let list: Vec<(ComponentId, Option<Vec<ApiChange>>)> =
        report.components.iter().filter(|c| reached.contains(&c.id) && !changed.contains(&c.id) && !c.has_own_changes()).map(|c| (c.id.clone(), Some(Vec::new()))).collect();
    if list.is_empty() {
        return Default::default();
    }
    crate::api::compare_dependents(ws, &changed, list, own)
}

/// `bitx impact --base <rev>`: what a branch (or a PR) changes compared with a git revision - no snap, no export.
/// Seeds are the components with files that differ from `base` (committed, staged, modified or untracked); each one's
/// public API is compared between `base` (read from the repo at that revision into a temporary directory - the
/// repository and working tree are untouched) and the working tree, both read the same way (entry points, re-exports
/// of the workspace's other packages followed); then who uses them, as `bitx impact`.
/// The units whose files differ from the git revision `base` (a branch, tag or sha), and what changed in their public
/// API since it: the repository at `base` extracted and compared unit by unit (`typescript`: the type changes syntax
/// can't judge go to the workspace's TypeScript). `impact --base` and `api --diff` on units without a version.
pub struct BaseApiChanges {
    pub seeds: Vec<ComponentId>,
    pub api_changes: BTreeMap<String, Vec<crate::api::ApiChange>>,
    pub types: crate::api::TypesPass,
}

pub fn api_changes_since(ws: &Workspace, base: &str, pattern: Option<&str>, typescript: bool) -> Result<BaseApiChanges> {
    let git = |args: &[&str]| -> Result<std::process::Output> {
        let o = std::process::Command::new("git").arg("-C").arg(&ws.root).args(args).output().map_err(|e| anyhow!("git: {e}"))?;
        Ok(o)
    };
    let rev = git(&["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")])?;
    if !rev.status.success() {
        return Err(anyhow!("--base {base}: not a commit in this repository (a branch, tag or sha: git rev-parse {base})"));
    }
    let commit = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    // the repo's root may be above the workspace's: the base's tree is read from the workspace's directory in it
    let top = String::from_utf8_lossy(&git(&["rev-parse", "--show-toplevel"])?.stdout).trim().to_string();
    // (a path that can't be resolved is an error: an empty prefix would match no changed file - "nothing changed")
    let ws_dir = std::path::Path::new(&ws.root).canonical().map_err(|e| anyhow!("{}: {e}", ws.root.display()))?;
    let top_dir = std::path::Path::new(&top).canonical().map_err(|e| anyhow!("the git repository's root {top:?}: {e}"))?;
    let prefix = ws_dir.strip_prefix(&top_dir).map(|p| p.to_string_lossy().replace('\\', "/")).map_err(|_| anyhow!("the workspace {} isn't inside its git repository {}", ws_dir.display(), top_dir.display()))?;
    let mut seed_set = changed_since(ws, &commit)?;
    let bitmap = ws.bitmap()?;
    if let Some(p) = pattern {
        let wanted: BTreeSet<ComponentId> = crate::defender::select(ws, Some(p), false)?.into_iter().collect();
        seed_set.retain(|id| wanted.contains(id));
    }
    let seed_ids: Vec<ComponentId> = seed_set.into_iter().collect();

    // the repository at `base`, extracted into a temporary directory
    // under node_modules when the workspace is installed: the base's imports resolve like the workspace's, for
    // TypeScript to judge its types (this run's own directory)
    let modules = ws.root.join("node_modules");
    let tmp = if modules.is_dir() { modules.join(".cache").join("bitx-base") } else { std::env::temp_dir() }.join(format!("bitx-impact-base-{}-{}", std::process::id(), &commit[..commit.len().min(12)]));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let tree = if prefix.is_empty() { commit.clone() } else { format!("{commit}:{prefix}") };
    // only what reading the changed components' APIs needs, not the whole repository (thousands of files a large repo
    // pays seconds to minutes for): nothing when no component changed; the changed components' folders when they're
    // crates, Python projects or Java modules (their APIs are read from their own sources); every component's folder and the root's own files when a
    // JavaScript package changed (TypeScript follows imports across packages); the whole tree for a package root
    if seed_ids.is_empty() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Ok(BaseApiChanges { seeds: seed_ids, api_changes: BTreeMap::new(), types: Default::default() });
    }
    let entry_of = |id: &ComponentId| bitmap.entries.iter().find(|e| e.id() == *id);
    // (a crate's, a Python project's, a Java module's API is read from its own sources)
    let own_toolchain = |dir: &str| crate::toolchain::Toolchain::of(&ws.root, &ws.root.join(dir)).is_some();
    let js_seed = seed_ids.iter().filter_map(|id| entry_of(id)).any(|e| !own_toolchain(e.root_dir()));
    let whole = bitmap.entries.iter().any(|e| e.is_package_root() || e.root_dir() == crate::workspace::files::WORKSPACE_ROOT_DIR && js_seed);
    let mut pathspecs: Vec<String> = Vec::new();
    if !whole {
        let wanted: BTreeSet<String> = if js_seed {
            bitmap.entries.iter().map(|e| e.root_dir().to_string()).filter(|d| d != crate::workspace::files::WORKSPACE_ROOT_DIR).collect()
        } else {
            seed_ids.iter().filter_map(|id| entry_of(id)).map(|e| e.root_dir().to_string()).collect()
        };
        // (only the folders the base has: a component new since base has nothing to extract)
        let listed = git(&["ls-tree", "-r", "-d", "--name-only", &tree])?;
        let at_base: BTreeSet<String> = String::from_utf8_lossy(&listed.stdout).lines().map(String::from).collect();
        pathspecs.extend(wanted.into_iter().filter(|d| at_base.contains(d)));
        if js_seed {
            let top = git(&["ls-tree", "--name-only", &tree])?;
            let dirs: BTreeSet<&str> = at_base.iter().map(|d| d.split('/').next().unwrap_or(d)).collect();
            pathspecs.extend(String::from_utf8_lossy(&top.stdout).lines().filter(|n| !dirs.contains(n)).map(String::from));
        }
    }
    // (every changed component new since base: nothing to extract)
    let extract = whole || !pathspecs.is_empty();
    let mut args: Vec<&str> = vec!["archive", "--format=tar", &tree];
    if !whole {
        args.push("--");
        args.extend(pathspecs.iter().map(String::as_str));
    }
    let unpacked = if extract {
        let archive = git(&args)?;
        if !archive.status.success() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(anyhow!("git archive {tree}: {}", String::from_utf8_lossy(&archive.stderr).trim()));
        }
        tar::Archive::new(std::io::Cursor::new(archive.stdout)).unpack(&tmp)
    } else {
        Ok(())
    };
    if let Err(e) = unpacked {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(anyhow!("extracting {base}: {e}"));
    }
    let before_packages = std::sync::Arc::new(crate::api::workspace_packages_at(&tmp, &bitmap.entries));
    // the changed components as they were at base, as packages of the base tree (`<tree>/node_modules/<name>`): one
    // importing another resolves it there, not to the workspace's edited files
    let mut copied: HashMap<String, std::path::PathBuf> = HashMap::new();
    for (name, dir) in &before_packages.dirs {
        let Some(e) = bitmap.entries.iter().find(|e| seed_ids.contains(&e.id()) && tmp.join(e.root_dir()) == *dir) else { continue };
        let to = tmp.join("node_modules").join(name);
        if copy_tree(dir, &to).is_ok() {
            let pj = read_package_json(dir);
            crate::api::before_package_json(&to, name, &crate::api::entry_file_at(dir, e.main_file(), &pj));
            copied.insert(name.clone(), to);
        }
    }
    // a package with node_modules of its own (pnpm's isolated layout): its base gets the same links, the changed
    // packages' base versions in their place - else its imports don't resolve there, and its types read as `any`
    if modules.is_dir() {
        for (name, dir) in &before_packages.dirs {
            let Some(own) = dir.strip_prefix(&tmp).ok().map(|rel| ws.root.join(rel).join("node_modules")).filter(|d| d.is_dir()) else { continue };
            let others: HashMap<String, std::path::PathBuf> = copied.iter().filter(|(n, _)| *n != name).map(|(n, d)| (n.clone(), d.clone())).collect();
            for to in std::iter::once(dir).chain(copied.get(name)) {
                crate::api::mirror_node_modules(&own, &to.join("node_modules"), &others);
            }
        }
    }
    let now_packages = std::sync::Arc::new(crate::api::workspace_packages_at(&ws.root, &bitmap.entries));
    let mut api_changes: BTreeMap<String, Vec<crate::api::ApiChange>> = BTreeMap::new();
    // the type changes syntax can't judge, for the workspace's TypeScript
    let mut typescript_items = Vec::new();
    // components whose API was read only in part (the extractor's budget ran out)
    let mut partial: BTreeMap<String, String> = BTreeMap::new();
    for id in &seed_ids {
        let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) else { continue };
        let (now_dir, before_dir) = (ws.root.join(e.root_dir()), tmp.join(e.root_dir()));
        // deleted since base (its directory gone): its whole API is removed
        if !now_dir.is_dir() {
            if before_dir.is_dir() {
                let before = crate::api::package_api_in(&id.to_string(), &before_dir, &crate::api::entry_file_at(&before_dir, e.main_file(), &read_package_json(&before_dir)), &before_packages);
                if let Some(why) = crate::api::unread_reason(&before) {
                    partial.insert(id.to_string(), why);
                    continue;
                }
                let empty = crate::api::PackageApi { id: id.to_string(), ..Default::default() };
                let changes = crate::api::package_diff(&before, &empty);
                if !changes.is_empty() {
                    api_changes.insert(id.to_string(), changes);
                }
            }
            continue;
        }
        let now = crate::api::package_api_in(&id.to_string(), &now_dir, &crate::api::entry_file_at(&now_dir, e.main_file(), &read_package_json(&now_dir)), &now_packages);
        if let Some(why) = crate::api::partial_reason(&now) {
            partial.insert(id.to_string(), why);
        }
        // a reader stopped (a Python project's past its time limit): couldn't be compared - said, no changes
        if let Some(why) = crate::api::unread_reason(&now) {
            partial.insert(id.to_string(), why);
            continue;
        }
        let changes = if before_dir.is_dir() {
            let before = crate::api::package_api_in(&id.to_string(), &before_dir, &crate::api::entry_file_at(&before_dir, e.main_file(), &read_package_json(&before_dir)), &before_packages);
            if let Some(why) = crate::api::unread_reason(&before) {
                partial.insert(id.to_string(), why);
                continue;
            }
            if let Some(why) = crate::api::partial_reason(&before) {
                partial.entry(id.to_string()).or_insert(why);
            }
            let mut changes = crate::api::package_diff(&before, &now);
            // the exports left to inference: TypeScript compares what syntax can't see (a JS/TS package's only: a
            // crate's, a Python project's or a Java module's types are read from their own sources)
            if crate::toolchain::Toolchain::of(&ws.root, &now_dir).is_none() {
                let probes = crate::api::typescript_probes(&before, &now, &changes, true);
                changes.extend(probes);
                typescript_items.extend(crate::api::typescript_items(&ws.root, &tmp, &id.to_string(), &before, &before_dir, &now, &now_dir, &changes));
            }
            changes
        } else {
            // new since base: its whole API is added
            let empty = crate::api::PackageApi { id: id.to_string(), ..Default::default() };
            crate::api::package_diff(&empty, &now)
        };
        if !changes.is_empty() {
            api_changes.insert(id.to_string(), changes);
        }
    }
    if !typescript {
        typescript_items.clear();
    }
    let mut types = crate::api::judge_items(ws, typescript_items, &mut api_changes);
    if !typescript {
        types.skipped = Some("--syntax".into());
    }
    crate::api::settle_probes(&mut api_changes, &mut types);
    types.partial = partial;
    if !types.uncompared.is_empty() && !types.ran && types.skipped.is_none() {
        types.skipped = Some(crate::cmds!("the workspace isn't installed ({BIT} install)").into());
    }
    let _ = std::fs::remove_dir_all(&tmp);
    crate::api::debug_record("since", &(&api_changes, &types));
    Ok(BaseApiChanges { seeds: seed_ids, api_changes, types })
}

pub fn impact_base(ws: &Workspace, base: &str, pattern: Option<&str>, offline: bool) -> Result<Impact> {
    let BaseApiChanges { seeds: seed_ids, api_changes, types } = api_changes_since(ws, base, pattern, true)?;
    let st = crate::status::status(ws)?;
    let mut impact = impact_for(ws, &st, &seed_ids, st.lane.as_ref(), offline)?;
    impact.base = Some(base.to_string());
    impact.base_commit = Some(base.to_string());
    impact.api_changes = api_changes;
    impact.types = Some(types);
    Ok(impact)
}

/// How each dependent reaches a change: the shortest path through its head version's dependency graph
/// (the flattened edges its snap recorded), [dependent, …, change]. Their objects are fetched in batches.
pub fn paths(ws: &Workspace, impact: &mut Impact) -> Result<()> {
    use rayon::prelude::*;
    let repo = crate::repo::Repository::open(&ws.scope_path)?;
    let remote = ws.remote();
    let bare = |s: &str| s.split('@').next().unwrap_or(s).to_string();
    let seeds: BTreeSet<String> = impact.seeds.iter().map(|s| bare(s)).collect();
    let mut dependents: BTreeSet<String> = impact.components.iter().map(|c| bare(c)).collect();
    for e in impact.scopes.iter().chain(impact.accounts.iter()) {
        dependents.extend(e.component_ids.iter().map(|c| bare(c)));
    }
    let batch: Vec<(ComponentId, String)> = dependents.iter().map(|d| (ComponentId::parse(d).0, String::new())).collect();
    crate::comp_graph::prefetch(&repo, &remote, &batch);
    let found: Vec<(String, Vec<String>)> = dependents
        .par_iter()
        .filter_map(|d| {
            let id = ComponentId::parse(d).0;
            let model = crate::models::ModelComponent::load(&repo, &id).ok().flatten()?;
            let v = crate::models::Version::load(&repo, &model.resolve("")?).ok().flatten()?;
            let edges = crate::comp_graph::flattened_edges(&repo, &remote, &id, &v).ok()?;
            let mut next: HashMap<String, Vec<String>> = HashMap::new();
            for (s, t, _) in &edges {
                next.entry(bare(s)).or_default().push(bare(t));
            }
            // breadth first: the shortest path to any change
            let mut prev: HashMap<String, String> = HashMap::new();
            let mut queue = std::collections::VecDeque::from([d.clone()]);
            while let Some(n) = queue.pop_front() {
                if n != *d && seeds.contains(&n) {
                    let mut path = vec![n.clone()];
                    let mut cur = n;
                    while let Some(p) = prev.get(&cur) {
                        path.push(p.clone());
                        cur = p.clone();
                    }
                    path.reverse();
                    return Some((d.clone(), path));
                }
                for t in next.get(&n).into_iter().flatten() {
                    if t != d && !prev.contains_key(t) {
                        prev.insert(t.clone(), n.clone());
                        queue.push_back(t.clone());
                    }
                }
            }
            None
        })
        .collect();
    impact.paths = found.into_iter().collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_missing_lists_recorded_versions_the_scope_lacks() {
        let c = |id: &str, version: &str, import_pending: bool| crate::status::ComponentStatus { id: ComponentId::parse(id).0, version: version.into(), import_pending, ..Default::default() };
        let components = vec![c("acme.shop/cart", "1.0.0", true), c("acme.shop/page", "2.1.0", false), c("acme.shop/new", "", true), c("acme.shop/oven", "0.3.0", true)];
        assert_eq!(base_missing(&components, None), ["acme.shop/cart@1.0.0", "acme.shop/oven@0.3.0"]);
        // (named components: only theirs)
        let only = [ComponentId::parse("acme.shop/oven").0];
        assert_eq!(base_missing(&components, Some(&only)), ["acme.shop/oven@0.3.0"]);
    }

    #[test]
    fn partitions_like_the_lane_impact_panel() {
        let mut deps: BTreeMap<ComponentId, BTreeSet<String>> = BTreeMap::new();
        let add = |d: &mut BTreeMap<ComponentId, BTreeSet<String>>, id: &str, uses: &[&str]| {
            d.insert(ComponentId::parse(id).0, uses.iter().map(|s| s.to_string()).collect());
        };
        add(&mut deps, "acme.billing/invoice", &["acme.billing/checkout"]);
        add(&mut deps, "acme.store/cart", &["acme.billing/checkout"]);
        add(&mut deps, "acme.store/page", &["acme.billing/checkout", "acme.billing/price"]);
        add(&mut deps, "other.org/app", &["acme.billing/price"]);
        add(&mut deps, "acme.billing/price", &["acme.billing/checkout"]); // a seed: not impact
        let seeds: BTreeSet<String> = ["acme.billing/checkout", "acme.billing/price"].iter().map(|s| s.to_string()).collect();
        let (total, components, scopes, accounts, changes) = compute(&deps, "acme.billing", &seeds);
        assert_eq!(total, 4);
        assert_eq!(components, vec!["acme.billing/invoice"]);
        assert_eq!((scopes[0].id.as_str(), scopes[0].count), ("acme.store", 2));
        assert_eq!((accounts[0].id.as_str(), accounts[0].count), ("other", 1));
        assert_eq!((changes[0].component_id.as_str(), changes[0].count, changes[0].scope_count), ("acme.billing/checkout", 3, 2));
        assert_eq!((changes[1].component_id.as_str(), changes[1].count), ("acme.billing/price", 2));
        // the seed price uses the seed checkout: left out of the impact, kept as a dependent within the changes
        assert_eq!(within(&deps, &seeds), BTreeMap::from([("acme.billing/checkout".to_string(), vec!["acme.billing/price".to_string()])]));
    }

    /// web imports menu and money, menu imports dough: web uses money itself and dough only through menu
    #[test]
    fn a_change_reached_through_another_component_says_through_which() {
        let deps: HashMap<String, Vec<String>> = [("web", vec!["menu", "money"]), ("menu", vec!["dough"]), ("oven", vec!["dough"]), ("billing", vec!["dough", "oven"])]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.into_iter().map(String::from).collect()))
            .collect();
        let within: BTreeMap<String, Vec<String>> = BTreeMap::from([("dough".to_string(), vec!["billing".to_string(), "oven".to_string(), "web".to_string()]), ("money".to_string(), vec!["web".to_string()]), ("oven".to_string(), vec!["billing".to_string(), "x".to_string()])]);
        let through = within_through(&deps, &within);
        assert_eq!(through, BTreeMap::from([("dough".to_string(), BTreeMap::from([("web".to_string(), "menu".to_string())]))]));
    }
}

/// A package directory's package.json; `Null` when it has none or it doesn't parse (a BOM is fine)
pub fn read_package_json(dir: &std::path::Path) -> Value {
    std::fs::read_to_string(dir.join("package.json")).ok().and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()).unwrap_or(Value::Null)
}

/// A package's published name: its package.json `name`, else a crate's, a Python project's, a Java module's
pub fn package_name(dir: &std::path::Path) -> Option<String> {
    package_name_in(dir, &read_package_json(dir))
}

/// [`package_name`] with the package.json already read
pub fn package_name_in(dir: &std::path::Path, package_json: &Value) -> Option<String> {
    package_json["name"].as_str().map(String::from).or_else(|| crate::toolchain::Toolchain::of_dir(dir).and_then(|t| crate::core_envs::of(t).package_name(dir)))
}

/// The git tag a package's release is marked with, for its manifest version: `<package>@<version>` (changesets,
/// lerna), `<dir>@<version>`, `<package>-v<version>` (release-please, cargo-release), `v<version>`, `<version>`.
pub fn release_tag(ws: &Workspace, dir: &str, version: &str) -> Option<String> {
    let name = package_name(&ws.root.join(dir));
    let leaf = std::path::Path::new(dir).file_name().map(|f| f.to_string_lossy().to_string()).filter(|l| l != ".");
    let mut candidates: Vec<String> = Vec::new();
    if let Some(n) = &name {
        candidates.push(format!("{n}@{version}"));
        candidates.push(format!("{n}-v{version}"));
    }
    if let Some(l) = &leaf {
        candidates.push(format!("{l}@{version}"));
    }
    candidates.push(format!("v{version}"));
    candidates.push(version.to_string());
    candidates.into_iter().find(|t| {
        std::process::Command::new("git").arg("-C").arg(&ws.root).args(["rev-parse", "--verify", "--quiet", &format!("refs/tags/{t}^{{commit}}")]).output().is_ok_and(|o| o.status.success())
    })
}

/// A package's first tag in manifest mode: its API changes since the release its manifest version names (the
/// release's git tag), for `bitx tag` to bump from. Each id → (the tag compared with, its changes); the ids
/// without a release tag aren't in it; those whose comparison failed have the error.
pub fn first_tag_changes(ws: &Workspace, firsts: &[(ComponentId, String)]) -> Result<BTreeMap<ComponentId, std::result::Result<(String, Vec<crate::api::ApiChange>), String>>> {
    let bitmap = ws.bitmap()?;
    let mut by_tag: BTreeMap<String, Vec<ComponentId>> = BTreeMap::new();
    for (id, version) in firsts {
        let Some(e) = bitmap.entries.iter().find(|e| e.id() == *id) else { continue };
        if let Some(t) = release_tag(ws, e.root_dir(), version) {
            by_tag.entry(t).or_default().push(id.clone());
        }
    }
    let mut out = BTreeMap::new();
    for (tag, ids) in by_tag {
        let pattern = ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
        match impact_base(ws, &tag, Some(&pattern), true) {
            Ok(i) => {
                for id in ids {
                    // (its API not read on a side - its reader stopped: not compared, never "no change")
                    if let Some(why) = i.types.as_ref().and_then(|t| t.partial.get(&id.to_string())).filter(|w| w.starts_with(crate::api_python::NOT_READ)) {
                        out.insert(id, Err(format!("comparing with {tag}: {why}")));
                        continue;
                    }
                    let changes = i.api_changes.get(&id.to_string()).cloned().unwrap_or_default();
                    out.insert(id, Ok((tag.clone(), changes)));
                }
            }
            // (carried to the tag's output: "no release to compare with" would be the wrong reason)
            Err(e) => {
                crate::progress::log(&format!("tag: comparing with {tag}: {e:#}"));
                for id in ids {
                    out.insert(id, Err(format!("comparing with {tag}: {e:#}")));
                }
            }
        }
    }
    Ok(out)
}

/// Manifest mode: the new packages whose manifest version names a release no git tag marks, imported (objects only)
/// from their scope when it has them. A CI run never creates git tags, and a repo whose bit.lock doesn't track a
/// package that was released (a fresh repo of released packages, a bit.lock commit that never landed) has that
/// release only as a Version in the scope: once imported, status puts the package at its last released version, so
/// its tag compares the API with that version (what `impact` does against a base) and continues its history -
/// instead of a first tag bumped as a patch, on a history of its own. A scope that doesn't have them, or can't be
/// reached, leaves them as they were. Returns the ids imported.
pub fn import_untagged_releases(ws: &Workspace, remote: &crate::remote::Remote) -> Vec<ComponentId> {
    if !ws.is_manifest_mode() {
        return Vec::new();
    }
    let zero = crate::semver::Semver { major: 0, minor: 0, patch: 0, pre: vec![] };
    // (unreadable: said - the tag that follows reads them again and fails with the reason)
    let bitmap = match ws.bitmap() {
        Ok(b) => b,
        Err(e) => {
            eprintln!(" ⚠ looking up released versions: .bitmap couldn't be read: {e:#}");
            return Vec::new();
        }
    };
    if bitmap.lane_id().is_some() {
        return Vec::new();
    }
    let repo = match crate::repo::Repository::open(&ws.scope_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!(" ⚠ looking up released versions: the local scope couldn't be opened: {e:#}");
            return Vec::new();
        }
    };
    let wanted: Vec<ComponentId> = bitmap
        .entries
        .iter()
        .filter(|e| e.is_new() && !e.is_workspace_root())
        .filter(|e| crate::workspace::manifest_version::read(&ws.root, e.root_dir()).and_then(|v| crate::semver::Semver::parse(&v)).is_some_and(|v| v != zero))
        // a release a git tag marks is compared with that tag (first_tag_changes)
        .filter(|e| crate::workspace::manifest_version::read(&ws.root, e.root_dir()).is_some_and(|v| release_tag(ws, e.root_dir(), &v).is_none()))
        .map(|e| e.id())
        .filter(|id| !id.scope.is_empty() && crate::models::ModelComponent::load(&repo, id).ok().flatten().is_none())
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let opts = crate::import::ImportOptions { objects_only: true, missing: Some(Default::default()), ..Default::default() };
    let ids: Vec<String> = wanted.iter().map(|i| i.to_string()).collect();
    match crate::import::import(ws, remote, &ids, &opts) {
        Ok(imported) => imported.into_iter().map(|i| i.id).collect(),
        Err(e) => {
            crate::progress::log(&format!("tag: looking up the released versions of {}: {e:#}", ids.join(", ")));
            eprintln!(" ⚠ couldn't look up the released versions of {} ({e:#}): their tags compare with their manifests' release tags, or are first tags", ids.join(", "));
            Vec::new()
        }
    }
}

/// `api` (the changed components' API changes, what a tag bumps by) with the first tags of a manifest-mode
/// workspace added: each new package with a manifest version, compared with that release's git tag. Returns
/// the ones with no release tag to compare with (id, version, why the comparison failed when it did): their first
/// tag can't be judged by its API.
pub fn add_first_tags(ws: &Workspace, api: &mut BTreeMap<ComponentId, Vec<crate::api::ApiChange>>) -> Result<Vec<(String, String, Option<String>)>> {
    if !ws.is_manifest_mode() {
        return Ok(Vec::new());
    }
    let zero = crate::semver::Semver { major: 0, minor: 0, patch: 0, pre: vec![] };
    let bitmap = ws.bitmap()?;
    let firsts: Vec<(ComponentId, String)> = bitmap
        .entries
        .iter()
        .filter(|e| e.is_new() && !e.is_workspace_root())
        .filter_map(|e| Some((e.id(), crate::workspace::manifest_version::read(&ws.root, e.root_dir())?)))
        .filter(|(_, v)| crate::semver::Semver::parse(v).is_some_and(|v| v != zero))
        .collect();
    let found = first_tag_changes(ws, &firsts)?;
    let mut no_release = Vec::new();
    for (id, v) in firsts {
        match found.get(&id) {
            Some(Ok((_, changes))) if !changes.is_empty() => {
                api.insert(id, changes.clone());
            }
            Some(Ok(_)) => {}
            Some(Err(why)) => no_release.push((id.to_string(), v, Some(why.clone()))),
            None => no_release.push((id.to_string(), v, None)),
        }
    }
    Ok(no_release)
}

/// `from` copied to `to`, its node_modules, dist and .git left out.
fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let name = e.file_name();
        if matches!(name.to_str(), Some("node_modules" | "dist" | ".git")) {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            copy_tree(&p, &to.join(&name))?;
        } else {
            std::fs::copy(&p, to.join(&name))?;
        }
    }
    Ok(())
}
