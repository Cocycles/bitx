//! `bitx merge [pattern]` (legacy scopes/component/merging): merge diverged component history - the local
//! head and the remote head of the same lane (or main) both moved. Files are 3-way merged against their
//! common snap (git's conflict markers, legacy's labels), configuration aspect by aspect; the result is
//! recorded in unmerged.json and snapped with both heads as parents (unless conflicts are left or
//! `no_snap`). A component only the remote moved is fast-forwarded (checked out to its remote head).

use crate::program::BIT;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::heads::{diverge, Heads, Lane, LaneId, RemoteRefs, VersionGraph};
use crate::models::{ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::unmerged::Unmerged;
use crate::workspace::Workspace;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Strategy {
    Ours,
    Theirs,
    Manual,
}

impl Strategy {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "ours" => Ok(Strategy::Ours),
            "theirs" => Ok(Strategy::Theirs),
            "manual" => Ok(Strategy::Manual),
            _ => bail!("--auto-merge-resolve must be one of the following: [ours, theirs, manual]"),
        }
    }
}

pub struct MergeOptions {
    pub pattern: Option<String>,
    /// how conflicts resolve (None: leave conflict markers, like manual)
    pub strategy: Option<Strategy>,
    pub no_snap: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    AlreadyMerged,
    FastForward {
        to: String,
    },
    Merged,
    /// conflicts left in files (manual) or configuration
    Conflicts,
}

#[derive(Clone)]
pub struct ComponentMerge {
    pub id: ComponentId,
    pub outcome: Outcome,
    /// files merged cleanly from both sides
    pub merged: Vec<String>,
    /// files with conflicts (resolved by the strategy, or left with markers)
    pub conflicts: Vec<String>,
    /// aspects whose configuration conflicts (written to the merge-conflict file)
    pub config_conflicts: Vec<String>,
}

pub struct MergeReport {
    pub components: Vec<ComponentMerge>,
    /// snapped (id, hash, a merge snap - else a dependent snapped along)
    pub snapped: Vec<(ComponentId, String, bool)>,
    /// why nothing was snapped, when merges are waiting
    pub snap_skipped: Option<String>,
    pub fast_forwarded: usize,
    /// workspace.jsonc dependency policy changes from the merged dependencies
    pub workspace_deps: crate::config_merge::WorkspaceDepsUpdate,
}

pub(crate) struct Plan {
    pub(crate) id: ComponentId,
    pub(crate) root_dir: String,
    pub(crate) other_head: String,
    pub(crate) lane_id: (String, String),
    pub(crate) writes: BTreeMap<String, Option<Vec<u8>>>,
    pub(crate) merged: Vec<String>,
    pub(crate) conflicts: Vec<String>,
    /// conflict markers left (manual)
    pub(crate) left_markers: bool,
    /// the aspects' 3-way merge (finalized: the current component's own dependency policy kept)
    pub(crate) config: crate::config_merge::ConfigMergeResult,
}

/// What the config merge needs to know about the workspace and the other side.
pub(crate) struct MergeContext {
    /// workspace component ids without version → `id@version`
    pub workspace_ids: BTreeMap<String, String>,
    /// the other lane's components as `id@head` (empty for main)
    pub other_lane_ids: HashSet<String>,
}

impl MergeContext {
    pub(crate) fn new(
        bitmap: &crate::workspace::bitmap::BitMap,
        other_lane: &[(ComponentId, String)],
    ) -> Self {
        let workspace_ids = bitmap
            .entries
            .iter()
            .map(|e| {
                let id = e.id().to_string();
                let v = e.version();
                (
                    id.clone(),
                    if v.is_empty() {
                        id
                    } else {
                        format!("{id}@{v}")
                    },
                )
            })
            .collect();
        Self {
            workspace_ids,
            other_lane_ids: other_lane
                .iter()
                .map(|(id, h)| format!("{id}@{h}"))
                .collect(),
        }
    }
}

/// A workspace component as the workspace loads it, for the current side of its config merge: legacy's
/// merge-status-provider takes that side from `workspace.get` (its aspects and dependency data as they load now: the
/// variants' aspects, a workspace policy's dependency at its installed version), not from the Version at the .bitmap
/// version.
pub(crate) struct WorkspaceLoad {
    ctx: crate::fs_version::WorkspaceContext,
    ignore: crate::workspace::files::WorkspaceIgnore,
    root_dirs: Vec<String>,
}

impl WorkspaceLoad {
    pub(crate) fn new(ws: &Workspace, bitmap: &crate::workspace::bitmap::BitMap) -> Result<Self> {
        Ok(Self {
            ctx: crate::fs_version::WorkspaceContext::new(
                &ws.root,
                &bitmap.entries,
                ws.config()?.as_ref(),
            ),
            ignore: crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?,
            root_dirs: bitmap
                .entries
                .iter()
                .map(|e| e.root_dir().to_string())
                .collect(),
        })
    }

    /// the component as the workspace loads it (None when it can't be loaded: the caller keeps the Version's side)
    pub(crate) fn current(
        &self,
        repo: &Repository,
        entry: &crate::workspace::BitMapEntry,
    ) -> Option<Version> {
        let model = ModelComponent::load(repo, &entry.id()).ok().flatten();
        match crate::show::build_from_workspace(
            &self.ctx,
            &self.ignore,
            &self.root_dirs,
            entry,
            Some(repo),
            model.as_ref(),
        ) {
            Ok(b) => {
                let mut value = b.value;
                if let Some(stored) = &b.stored {
                    missing_from_model(
                        &mut value,
                        stored,
                        &self.ctx.root.join(entry.root_dir()),
                        &self.ctx.root,
                    );
                }
                Some(Version {
                    hash: String::new(),
                    value,
                })
            }
            Err(e) => {
                crate::progress::log(&format!(
                    "merge: loading {} from the workspace for its config merge: {e:#}",
                    entry.id()
                ));
                None
            }
        }
    }
}

/// Legacy's dependency list of a loaded component (DependencyListFactory.fromLegacyComponent): the component
/// dependencies found on the filesystem, then the ones whose packages aren't installed taken from the model - every
/// entry of the model's dependency-resolver data with such a package name (getMissingDependenciesByComponentFromModel),
/// appended after all the others - and the list made unique by id (`scope/name@version`, the first kept: a component
/// that's both a dependency and an aspect at the same version is listed once). So in a workspace without node_modules,
/// a component aspect's dev entry comes before the runtime entry of the same component, and the config merge, which
/// looks a dependency up by its id without version, compares that one.
fn missing_from_model(
    value: &mut Value,
    stored: &Version,
    comp_dir: &std::path::Path,
    ws_root: &std::path::Path,
) {
    const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
    let installed = |pkg: &str| {
        let mut d = Some(comp_dir);
        while let Some(cur) = d {
            if cur.join("node_modules").join(pkg).exists() {
                return true;
            }
            if cur == ws_root {
                break;
            }
            d = cur.parent();
        }
        false
    };
    let data_of = |v: &Value| -> Option<Vec<Value>> {
        v["extensions"]
            .as_array()?
            .iter()
            .find(|e| crate::models::ext_id(e).as_deref() == Some(DEP_RESOLVER))?["data"]
            ["dependencies"]
            .as_array()
            .cloned()
    };
    let Some(deps) = data_of(value) else { return };
    let model_deps = data_of(&stored.value).unwrap_or_default();
    let mut missing: Vec<String> = Vec::new();
    let mut list: Vec<Value> = Vec::new();
    for d in deps {
        let pkg = d["packageName"]
            .as_str()
            .filter(|_| d["__type"] == "component" && d["isExtension"] != true);
        match pkg {
            Some(p) if !installed(p) => {
                if !missing.iter().any(|m| m == p) {
                    missing.push(p.to_string());
                }
            }
            _ => list.push(d),
        }
    }
    list.extend(model_deps.into_iter().filter(|d| {
        d["packageName"]
            .as_str()
            .is_some_and(|p| missing.iter().any(|m| m == p))
    }));
    let mut seen: HashSet<String> = HashSet::new();
    list.retain(|d| {
        d["id"]
            .as_str()
            .is_none_or(|id| seen.insert(id.to_string()))
    });
    if let Some(dr) = value["extensions"].as_array_mut().and_then(|l| {
        l.iter_mut()
            .find(|e| crate::models::ext_id(e).as_deref() == Some(DEP_RESOLVER))
    }) {
        dr["data"]["dependencies"] = Value::Array(list);
    }
}

pub fn merge(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    opts: &MergeOptions,
) -> Result<MergeReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let lane_id = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let lane = match &lane_id {
        Some(l) => Some(
            Lane::load(&repo, l)?.ok_or_else(|| anyhow!("lane {l} isn't in the local scope"))?,
        ),
        None => None,
    };
    let other_lane_comps: Vec<(ComponentId, String)> = lane
        .as_ref()
        .map(|l| {
            l.components
                .iter()
                .map(|(i, h)| (i.clone(), h.clone()))
                .collect()
        })
        .unwrap_or_default();
    let ctx = MergeContext::new(&bitmap, &other_lane_comps);
    let ws_load = WorkspaceLoad::new(ws, &bitmap)?;
    let refs = RemoteRefs::new(&repo);
    let mut unmerged = Unmerged::load(&repo)?;
    let status = crate::status::status(ws)?;

    // candidates: the pattern's, else every diverged component
    let ids: Vec<ComponentId> = match &opts.pattern {
        Some(p) => crate::deprecation::matching(ws, &bitmap.entries, p)?,
        None => bitmap
            .entries
            .iter()
            .filter(|e| e.is_available_on_current_lane() && !e.is_new())
            .map(|e| e.id())
            .collect(),
    };
    let mut failures: Vec<String> = Vec::new();
    let mut plans: Vec<Plan> = Vec::new();
    let mut results: Vec<ComponentMerge> = Vec::new();
    let mut fast_forward: Vec<ComponentId> = Vec::new();
    for id in ids {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == id) else {
            continue;
        };
        let Some(model) = ModelComponent::load(&repo, &id)? else {
            if opts.pattern.is_some() {
                failures.push(format!("{id} - its objects were not found, re-import it"));
            }
            continue;
        };
        let heads = Heads::populate(&model, lane.as_ref(), &refs)?;
        let local = heads.local().map(String::from);
        let target = if lane.is_some() {
            heads.lane_head_remote.clone()
        } else {
            heads.remote_head.clone()
        };
        let in_merge = unmerged.entry(&id).is_some();
        let graph = VersionGraph::load(&repo, &id)?;
        let Some(target) = target else {
            if opts.pattern.is_some() {
                let where_ = lane_id
                    .as_ref()
                    .map(|l| l.to_string())
                    .unwrap_or_else(|| format!("{}/main", id.scope));
                failures.push(format!("{id} - unable to find a remote head of it in \"{where_}\" ({BIT} import / {BIT} checkout head first)"));
            }
            continue;
        };
        let d = match diverge(&graph, local.as_deref(), Some(&target)) {
            Ok(d) => d,
            Err(e) => {
                failures.push(format!("{id} - unable to traverse history: {e:#}"));
                continue;
            }
        };
        // without a pattern only diverged components are candidates
        if opts.pattern.is_none() && (!d.is_diverged() || in_merge) {
            if d.is_target_ahead() && !d.is_source_ahead() && !in_merge {
                fast_forward.push(id.clone());
            }
            continue;
        }
        if in_merge {
            failures.push(format!(
                "{id} - it's during a merge already: snap it (or {BIT} merge --resolve / --abort)"
            ));
            continue;
        }
        let st = status.components.iter().find(|s| s.id == id);
        if st.is_some_and(|s| s.files_modified()) {
            failures.push(format!("{id} - it's modified: snap or tag it first"));
            continue;
        }
        if st.is_some_and(|s| !s.modified_reasons.is_empty()) {
            failures.push(format!(
                "{id} - it has config changes: snap or tag it first"
            ));
            continue;
        }
        if !d.is_diverged() {
            if d.is_target_ahead() {
                fast_forward.push(id.clone());
            } else {
                results.push(ComponentMerge {
                    id: id.clone(),
                    outcome: Outcome::AlreadyMerged,
                    merged: vec![],
                    conflicts: vec![],
                    config_conflicts: vec![],
                });
            }
            continue;
        }
        // diverged: the closest common snap (breadth-first from the local head)
        let local = local.unwrap_or_default();
        let target_set: HashSet<String> = graph.ancestors(&target)?.into_iter().collect();
        let Some(common) = graph
            .ancestors(&local)?
            .into_iter()
            .find(|h| target_set.contains(h))
        else {
            failures.push(format!(
                "{id} - its local and remote histories have no snap in common"
            ));
            continue;
        };
        for h in [&local, &target, &common] {
            crate::checkout::ensure_version(&repo, remote, &id, h)?;
        }
        let load = |h: &str| -> Result<Version> {
            Version::load(&repo, h)?
                .ok_or_else(|| anyhow!("Version {h} of {id} isn't in the local scope"))
        };
        let (base, current, other) = (load(&common)?, load(&local)?, load(&target)?);
        let current_version = entry.version().to_string();
        let lane_name = lane_id
            .as_ref()
            .map(|l| (l.scope.clone(), l.name.clone()))
            .unwrap_or_else(|| (id.scope.clone(), "main".into()));
        let labels = (
            format!("{current_version} (current)"),
            format!("{target} (incoming)"),
        );
        let loaded = ws_load.current(&repo, entry);
        plans.push(plan_merge(
            &repo,
            &id,
            entry.root_dir(),
            &labels,
            &target,
            lane_name,
            &base,
            &current,
            &other,
            opts.strategy,
            &ctx,
            loaded.as_ref(),
        )?);
    }
    if !failures.is_empty() {
        bail!(
            "unable to merge due to the following failures:\n{}",
            failures.join("\n")
        );
    }

    // fast-forwards: checked out to their remote head (like bitx checkout head)
    let mut fast_forwarded = 0;
    if !fast_forward.is_empty() {
        let co = crate::checkout::checkout(
            ws,
            remote,
            &crate::checkout::Options {
                to: crate::checkout::To::Head,
                patterns: fast_forward.iter().map(|i| i.to_string()).collect(),
                all: false,
                strategy: crate::checkout::Strategy::None,
                workspace_only: true,
            },
        )?;
        for c in &co.checked {
            fast_forwarded += 1;
            results.push(ComponentMerge {
                id: c.id.clone(),
                outcome: Outcome::FastForward { to: c.to.clone() },
                merged: vec![],
                conflicts: vec![],
                config_conflicts: vec![],
            });
        }
    }

    // diverged: files written, unmerged.json entries, the merge-conflict file
    let mut any_markers = false;
    // workspace.jsonc's dependency policy and the merge-conflict file, from all the config merges
    let mut configs: Vec<crate::config_merge::ConfigMergeResult> =
        plans.iter().map(|p| p.config.clone()).collect();
    let ws_deps = crate::config_merge::write_outcome(ws, &mut configs)?;
    let any_config_conflicts = configs.iter().any(|c| c.has_conflicts());
    for (p, config) in plans.iter().zip(&configs) {
        for (rel, content) in &p.writes {
            let abs = ws.root.join(&p.root_dir).join(rel);
            match content {
                Some(c) => {
                    if let Some(parent) = abs.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&abs, c)?;
                }
                None => {
                    let _ = std::fs::remove_file(&abs);
                }
            }
        }
        // legacy's entry: id, head, laneId, shouldSquash, mergedConfig, unmergedPaths
        let mut e = Map::new();
        e.insert(
            "id".into(),
            json!({ "name": p.id.name, "scope": p.id.scope }),
        );
        e.insert("head".into(), p.other_head.clone().into());
        e.insert(
            "laneId".into(),
            json!({ "scope": p.lane_id.0, "name": p.lane_id.1 }),
        );
        e.insert("shouldSquash".into(), false.into());
        let ours_conflict = opts.strategy == Some(Strategy::Ours) && !p.conflicts.is_empty();
        if !ours_conflict {
            e.insert("mergedConfig".into(), Value::Object(config.merged_config()));
        }
        if p.left_markers {
            e.insert("unmergedPaths".into(), json!(p.conflicts));
        }
        unmerged.add(Value::Object(e))?;
        any_markers |= p.left_markers;
        let outcome = if p.left_markers || config.has_conflicts() {
            Outcome::Conflicts
        } else {
            Outcome::Merged
        };
        results.push(ComponentMerge {
            id: p.id.clone(),
            outcome,
            merged: p.merged.clone(),
            conflicts: p.conflicts.clone(),
            config_conflicts: config.conflicted_aspects(),
        });
    }
    unmerged.write(&repo)?;

    // the merge snaps, unless conflicts are left or --no-snap
    let mut snapped = Vec::new();
    let snap_skipped = if plans.is_empty() {
        None
    } else if opts.no_snap {
        Some(crate::cmds!("--no-snap: snap them when ready ({BIT} snap)").to_string())
    } else if any_markers {
        Some(crate::cmds!("conflicts are left in files: resolve them, then {BIT} snap (it completes the merge)").to_string())
    } else if any_config_conflicts {
        Some(crate::cmds!("configuration conflicts are in the merge-conflict file: resolve them, then {BIT} snap (it completes the merge)").to_string())
    } else {
        let ids: Vec<String> = plans.iter().map(|p| p.id.to_string()).collect();
        let r = crate::snap::snap(ws, opts.message.as_deref().unwrap_or(""), &ids)?;
        snapped = r
            .snapped
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    s.hash.clone(),
                    plans.iter().any(|p| p.id == s.id),
                )
            })
            .collect();
        None
    };
    results.sort_by_key(|r| r.id.to_string());
    Ok(MergeReport {
        components: results,
        snapped,
        snap_skipped,
        fast_forwarded,
        workspace_deps: ws_deps,
    })
}

/// `--resolve [pattern]`: snap what's during a merge (both heads as parents). (id, hash, a merge snap -
/// else a dependent snapped along)
pub fn resolve(
    ws: &Workspace,
    pattern: Option<&str>,
    message: Option<&str>,
) -> Result<Vec<(ComponentId, String, bool)>> {
    let ids = resolving(ws, pattern)?;
    let r = crate::snap::snap(
        ws,
        message.unwrap_or(""),
        &ids.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
    )?;
    Ok(r.snapped
        .iter()
        .map(|s| (s.id.clone(), s.hash.clone(), ids.contains(&s.id)))
        .collect())
}

/// The components `--resolve [pattern]` would snap (an error when none are during a merge).
pub fn resolving(ws: &Workspace, pattern: Option<&str>) -> Result<Vec<ComponentId>> {
    let repo = Repository::open(&ws.scope_path)?;
    selected(ws, &Unmerged::load(&repo)?, pattern, "merge-resolve")
}

/// `--abort [pattern]`: files back to the .bitmap version, the entries gone.
pub fn abort(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    pattern: Option<&str>,
) -> Result<Vec<ComponentId>> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut unmerged = Unmerged::load(&repo)?;
    let ids = selected(ws, &unmerged, pattern, "merge-abort")?;
    crate::checkout::checkout(
        ws,
        remote,
        &crate::checkout::Options {
            to: crate::checkout::To::Reset,
            patterns: ids.iter().map(|i| i.to_string()).collect(),
            all: false,
            strategy: crate::checkout::Strategy::None,
            workspace_only: false,
        },
    )?;
    for id in &ids {
        unmerged.remove(id);
    }
    unmerged.write(&repo)?;
    Ok(ids)
}

fn selected(
    ws: &Workspace,
    unmerged: &Unmerged,
    pattern: Option<&str>,
    what: &str,
) -> Result<Vec<ComponentId>> {
    let during: Vec<ComponentId> = unmerged.ids();
    match pattern {
        None if during.is_empty() => bail!("all components are resolved already, nothing to do"),
        None => Ok(during),
        Some(p) => {
            let ids = crate::deprecation::matching(ws, &ws.bitmap()?.entries, p)?;
            for id in &ids {
                if !during.contains(id) {
                    bail!("unable to {what} {id}, it is not marked as unresolved");
                }
            }
            Ok(ids)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_merge(
    repo: &Repository,
    id: &ComponentId,
    root_dir: &str,
    (current_label, other_label): &(String, String),
    other_head: &str,
    lane_id: (String, String),
    base: &Version,
    current: &Version,
    other: &Version,
    strategy: Option<Strategy>,
    ctx: &MergeContext,
    current_loaded: Option<&Version>,
) -> Result<Plan> {
    let (current_label, other_label) = (current_label.clone(), other_label.clone());
    let files = |v: &Version| -> BTreeMap<String, String> {
        v.files()
            .into_iter()
            .map(|f| (f.relative_path, f.hash))
            .collect()
    };
    let (bf, cf, of) = (files(base), files(current), files(other));
    let read = |h: &str| -> Result<Vec<u8>> {
        Ok(crate::workspace::files::normalize_eol(
            repo.load_required(h)?.body,
        ))
    };
    let mut plan = Plan {
        id: id.clone(),
        root_dir: root_dir.to_string(),
        other_head: other_head.to_string(),
        lane_id,
        writes: BTreeMap::new(),
        merged: vec![],
        conflicts: vec![],
        left_markers: false,
        config: crate::config_merge::ConfigMergeResult {
            comp_id: id.to_string(),
            current_label: current_label.clone(),
            other_label: other_label.clone(),
            results: vec![],
        },
    };
    let paths: BTreeSet<&String> = bf.keys().chain(cf.keys()).chain(of.keys()).collect();
    // legacy's 3-way classification (three-way-merge.ts): the workspace equals current (unmodified)
    let mut text_merges: Vec<(String, Vec<u8>)> = Vec::new();
    for p in paths {
        let (b, c, o) = (bf.get(p), cf.get(p), of.get(p));
        match (c, o) {
            (Some(c), Some(o)) if c == o => {}
            (Some(c), Some(o)) if b == Some(c) => {
                plan.writes.insert(p.clone(), Some(read(o)?));
            }
            (Some(c), Some(o)) => {
                let base_content = match b {
                    Some(b) => read(b)?,
                    None => Vec::new(),
                };
                let (cur, oth) = (read(c)?, read(o)?);
                match merge_text(&base_content, &cur, &oth, &current_label, &other_label) {
                    Ok(merged) => {
                        plan.merged.push(p.clone());
                        text_merges.push((p.clone(), merged));
                    }
                    Err(conflicted) => {
                        plan.conflicts.push(p.clone());
                        text_merges.push((p.clone(), conflicted));
                    }
                }
            }
            // only current has it: kept (added, or deleted on the other side with changes → kept)
            (Some(_), None) => {
                if b.is_some() && b == c {
                    plan.writes.insert(p.clone(), None);
                }
            }
            // only the other side has it: added, unless current deleted it unchanged
            (None, Some(o)) => {
                if b.is_none() || b != Some(o) {
                    plan.writes.insert(p.clone(), Some(read(o)?));
                }
            }
            (None, None) => {}
        }
    }
    match (strategy, plan.conflicts.is_empty()) {
        (_, true) => {
            for (p, c) in text_merges {
                plan.writes.insert(p, Some(c));
            }
        }
        // ours: nothing of this component is written
        (Some(Strategy::Ours), false) => plan.writes.clear(),
        // theirs: all of the other side's files
        (Some(Strategy::Theirs), false) => {
            plan.writes.clear();
            for (p, h) in &of {
                plan.writes.insert(p.clone(), Some(read(h)?));
            }
            for p in cf.keys().filter(|p| !of.contains_key(*p)) {
                plan.writes.insert(p.clone(), None);
            }
        }
        // manual (or none): conflict markers
        _ => {
            for (p, c) in text_merges {
                plan.writes.insert(p, Some(c));
            }
            plan.left_markers = true;
        }
    }
    let merger = crate::config_merge::ConfigMerger {
        comp_id: id.to_string(),
        workspace_ids: &ctx.workspace_ids,
        other_lane_ids: &ctx.other_lane_ids,
        // legacy merges the config of the component as the workspace loads it
        current: current_loaded.unwrap_or(current),
        base,
        other,
        current_label,
        other_label,
        strategy,
    };
    plan.config = merger.merge();
    plan.config.finalize(current);
    Ok(plan)
}

/// One component `sync_config_from_main` brought main's config to (the aspects merged in), or skipped (why).
pub struct ConfigSync {
    pub id: ComponentId,
    pub aspects: Vec<String>,
    pub skipped: Option<String>,
}

/// `bitx ci pr --keep-lane`'s config sync (legacy CiMain.syncConfigFromMain): config tagged on main since the lane
/// forked (a `deps set` / `env set` from another pull request, which git's checkout doesn't carry) merged into the
/// current lane's components. For each lane component the workspace tracks whose main head is ahead of (or diverged
/// from) its lane head: main's head and history fetched, the aspects config merged 3-way (the pull request's side
/// wins a genuine conflict), and an unmerged.json entry recorded with main's head - so the next snap is a merge snap
/// carrying the merged config. Source files stay git's. Best-effort per component.
pub fn sync_config_from_main(
    ws: &Workspace,
    remote: &crate::remote::Remote,
) -> Result<Vec<ConfigSync>> {
    config_from_main(ws, remote, true)
}

/// `sync_config_from_main`, applied (`write`: main's heads and histories fetched, the unmerged.json entries recorded)
/// or only worked out from what the local scope has (`!write`: nothing fetched, nothing written - what it would sync;
/// `ci pr`'s import has fetched main's heads by then).
pub fn config_from_main(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    write: bool,
) -> Result<Vec<ConfigSync>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let Some(lane_id) = bitmap.lane_id().and_then(|l| LaneId::parse(&l)) else {
        return Ok(Vec::new());
    };
    let Some(lane) = Lane::load(&repo, &lane_id)? else {
        return Ok(Vec::new());
    };
    let tracked: Vec<(ComponentId, String)> = lane
        .components
        .iter()
        .filter(|(id, _)| bitmap.entries.iter().any(|e| e.id() == **id))
        .map(|(i, h)| (i.clone(), h.clone()))
        .collect();
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<ComponentId> = tracked.iter().map(|(id, _)| id.clone()).collect();
    // main's heads as the remote has them (the lane switch fetched the lane's side only)
    if write {
        if let Err(e) = crate::import::fetch_main_heads(&repo, remote, &ids) {
            crate::progress::log(&format!(
                "ci pr: fetching main heads for the config sync: {e:#}"
            ));
        }
    }
    // main's head Versions, the histories down to the fork points and the common snaps (a fresh runner never fetched
    // them), in bulk
    let pairs: Vec<(ComponentId, String, String)> = tracked
        .iter()
        .filter_map(|(id, lane_head)| {
            let main_head = ModelComponent::load(&repo, id)
                .ok()
                .flatten()?
                .head()
                .filter(|h| h != lane_head)?;
            Some((id.clone(), lane_head.clone(), main_head))
        })
        .collect();
    if write {
        crate::lane_merge::prefetch_for_compare(&repo, remote, &pairs, Some(&lane_id), None);
    }
    let ctx = MergeContext::new(&bitmap, &[]);
    let mut unmerged = Unmerged::load(&repo)?;
    let mut out = Vec::new();
    for (id, lane_head) in tracked {
        let skip = |why: String| ConfigSync {
            id: id.clone(),
            aspects: Vec::new(),
            skipped: Some(why),
        };
        let Some(main_head) = ModelComponent::load(&repo, &id)?
            .and_then(|m| m.head())
            .filter(|h| *h != lane_head)
        else {
            continue;
        };
        let r = (|| -> Result<Option<Vec<String>>> {
            let graph = VersionGraph::load(&repo, &id)?;
            let d = diverge(&graph, Some(&lane_head), Some(&main_head))?;
            if !d.is_target_ahead() {
                return Ok(None);
            }
            let load = |h: &str| -> Result<Version> {
                Version::load(&repo, h)?
                    .ok_or_else(|| anyhow!("the Version {h} of {id} was not found"))
            };
            let current = load(&lane_head)?;
            let other = load(&main_head)?;
            // strictly behind main: the lane head is the common ancestor
            let base = match graph.common(&lane_head, &main_head)? {
                Some(b) if b != lane_head => load(&b)?,
                _ => load(&lane_head)?,
            };
            let merger = crate::config_merge::ConfigMerger {
                comp_id: id.to_string(),
                workspace_ids: &ctx.workspace_ids,
                other_lane_ids: &ctx.other_lane_ids,
                current: &current,
                base: &base,
                other: &other,
                current_label: lane_id.to_string(),
                other_label: "main".into(),
                strategy: Some(Strategy::Ours),
            };
            let mut result = merger.merge();
            result.finalize(&current);
            let merged = result.merged_config();
            if merged.is_empty() {
                return Ok(None);
            }
            let aspects: Vec<String> = merged.keys().cloned().collect();
            // an entry a crashed earlier run left is replaced: repeated runs converge on main's latest
            unmerged.remove(&id);
            let mut e = Map::new();
            e.insert("id".into(), json!({ "name": id.name, "scope": id.scope }));
            e.insert("head".into(), main_head.clone().into());
            e.insert(
                "laneId".into(),
                json!({ "scope": id.scope, "name": "main" }),
            );
            e.insert("shouldSquash".into(), false.into());
            e.insert("mergedConfig".into(), Value::Object(merged));
            unmerged.add(Value::Object(e))?;
            Ok(Some(aspects))
        })();
        match r {
            Ok(Some(aspects)) => out.push(ConfigSync {
                id: id.clone(),
                aspects,
                skipped: None,
            }),
            Ok(None) => {}
            Err(e) => out.push(skip(format!("{e:#}"))),
        }
    }
    if write {
        unmerged.write(&repo)?;
    }
    Ok(out)
}

/// A file's 3-way merge, like legacy (`git merge-file -L <current> -L "Base File" -L <other> … -p`): the merged
/// content, or Err with conflict markers labelled `current` / `other`. Without git, the same merge in process.
pub(crate) fn merge_text(
    base: &[u8],
    current: &[u8],
    other: &[u8],
    current_label: &str,
    other_label: &str,
) -> std::result::Result<Vec<u8>, Vec<u8>> {
    if let Some(r) = git_merge_file(base, current, other, current_label, other_label) {
        return r;
    }
    let mut m = diffy::MergeOptions::new();
    m.set_conflict_style(diffy::ConflictStyle::Merge);
    m.merge_bytes(base, current, other)
        .map_err(|conflicted| relabel(&conflicted, current_label, other_label))
}

/// `git merge-file` on temp copies; None when git can't run (the caller merges in process).
fn git_merge_file(
    base: &[u8],
    current: &[u8],
    other: &[u8],
    current_label: &str,
    other_label: &str,
) -> Option<std::result::Result<Vec<u8>, Vec<u8>>> {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "bitx-merge-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).ok()?;
    let write = |name: &str, bytes: &[u8]| -> Option<std::path::PathBuf> {
        let p = dir.join(name);
        std::fs::write(&p, bytes).ok()?;
        Some(p)
    };
    let run = || -> Option<std::process::Output> {
        let (c, b, o) = (
            write("current", current)?,
            write("base", base)?,
            write("other", other)?,
        );
        std::process::Command::new("git")
            .args([
                "merge-file",
                "-L",
                current_label,
                "-L",
                "Base File",
                "-L",
                other_label,
            ])
            .arg(&c)
            .arg(&b)
            .arg(&o)
            .arg("-p")
            .output()
            .ok()
    };
    let out = run();
    let _ = std::fs::remove_dir_all(&dir);
    let out = out?;
    // exit code: 0 merged, the number of conflicts (> 0), or negative/none on an error
    match out.status.code() {
        Some(0) => Some(Ok(out.stdout)),
        Some(n) if n > 0 && n < 128 => Some(Err(out.stdout)),
        _ => None,
    }
}

/// `<<<<<<< ours` / `>>>>>>> theirs` → legacy's labels
fn relabel(merged: &[u8], current: &str, other: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(merged.len() + 64);
    for line in merged.split_inclusive(|b| *b == b'\n') {
        let (body, eol) = match line.strip_suffix(b"\n") {
            Some(b) => (b, &b"\n"[..]),
            None => (line, &b""[..]),
        };
        match body {
            b"<<<<<<< ours" => out.extend_from_slice(format!("<<<<<<< {current}").as_bytes()),
            b">>>>>>> theirs" => out.extend_from_slice(format!(">>>>>>> {other}").as_bytes()),
            _ => out.extend_from_slice(body),
        }
        out.extend_from_slice(eol);
    }
    out
}
