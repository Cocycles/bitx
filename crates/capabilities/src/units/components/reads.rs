//! The units' reads: `units.show`, `units.log` and `units.diff`. Reads take no write lock and write nothing the
//! commands didn't write before (`log` fetches history the local scope lacks into it, as legacy's log does).

use super::Units;
use anyhow::{Context, Result};
use bit_core::models::{ComponentId, ModelComponent, Version};
use bit_core::repo::Repository;
use bit_core::workspace::Workspace;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShowUnitInput {
    /// a unit id (`scope/name`, `name`, optionally `@version`)
    pub id: String,
    /// ask the unit's scope instead of the workspace
    #[serde(default)]
    pub remote: bool,
}

/// A unit at a glance: legacy's `bit show --json` (its show fragments: id, scope, name, env, files, dependencies,
/// aspects…).
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Shown {
    #[schemars(with = "Vec<Value>")]
    pub json: Value,
    /// bit-core's report, for the CLI's view
    #[serde(skip)]
    pub core: bit_core::show::ShowReport,
}

/// Legacy's ConsumerComponent JSON of a workspace unit (`bit show --legacy --json`).
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct LegacyShown(#[schemars(with = "Value")] pub Value);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogInput {
    /// a unit id (`scope/name` or `name`); a unit no longer in the workspace is looked up in the local scope
    pub id: String,
    /// at most this many versions, the newest
    #[serde(default)]
    pub limit: Option<usize>,
}

/// A unit's versions, oldest first: legacy's `bit log --json` (message, date, username, email, tag, hash,
/// parents, onLane, deleted, deprecated). Empty for a new unit.
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Log(#[schemars(with = "Vec<Value>")] pub Vec<Value>);

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DiffInput {
    /// units to compare (default: every modified unit)
    pub patterns: Vec<String>,
    /// compare this version with the workspace (or with `to_version`)
    pub version: Option<String>,
    pub to_version: Option<String>,
    /// compare each unit's version with its parent
    pub parent: bool,
    /// only these unit-relative paths
    pub files: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Diffs {
    /// one per compared unit, with or without changes
    pub components: Vec<UnitDiff>,
    /// bit-core's diffs, for the CLI's view
    #[serde(skip)]
    pub core: Vec<bit_core::diff::ComponentDiff>,
}

#[derive(Serialize, JsonSchema)]
pub struct UnitDiff {
    pub id: String,
    /// the left side: a version, or `workspace`
    pub from: String,
    /// the right side: a version, or `workspace`
    pub to: String,
    pub has_diff: bool,
    pub files: Vec<FileChange>,
    /// dependencies, env, main file or aspect config changed
    pub config_changed: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct FileChange {
    pub path: String,
    /// `added`, `modified` or `deleted`
    pub status: String,
    pub binary: bool,
    pub added: usize,
    pub removed: usize,
    /// the changed lines, unified-diff style: `@@ -a,b +c,d @@`, then lines starting with ` `, `-` or `+`
    pub patch: Vec<String>,
}

fn unit_diff(d: &bit_core::diff::ComponentDiff) -> UnitDiff {
    use bit_core::diff::FileStatus;
    let files = d
        .files
        .iter()
        .map(|f| FileChange {
            path: f.path.clone(),
            status: match f.status {
                FileStatus::Added => "added",
                FileStatus::Modified => "modified",
                FileStatus::Deleted => "deleted",
            }
            .into(),
            binary: f.binary,
            added: f.added,
            removed: f.removed,
            patch: f
                .hunks
                .iter()
                .flat_map(|h| {
                    std::iter::once(format!("@@ -{},{} +{},{} @@", h.old_start, h.old_len, h.new_start, h.new_len))
                        .chain(h.lines.iter().map(|(k, l)| format!("{k}{l}")))
                })
                .collect(),
        })
        .collect();
    UnitDiff { id: d.id.to_string(), from: d.from.clone(), to: d.to.clone(), has_diff: d.has_diff(), files, config_changed: d.has_config_diff() }
}

impl Units {
    pub fn show(&self, input: ShowUnitInput, _: &harmony::Progress) -> Result<Shown> {
        let ws = self.ws();
        let r = if input.remote { bit_core::show::show_remote(ws, &bit_core::remote::Remote::new(), &input.id)? } else { bit_core::show::show(ws, &input.id)? };
        Ok(Shown { json: r.to_json(), core: r })
    }

    /// Legacy's ConsumerComponent JSON. Internal: the CLI's `show --legacy --json` (a legacy format, not exposed).
    pub fn show_legacy(&self, input: ShowUnitInput, _: &harmony::Progress) -> Result<LegacyShown> {
        Ok(LegacyShown(bit_core::show::show_legacy(self.ws(), &input.id)?))
    }

    pub fn log(&self, input: LogInput, _: &harmony::Progress) -> Result<Log> {
        let ws = self.ws();
        Ok(Log(match log_data(ws, &input.id)? {
            Some(d) => log_entries(ws, &input.id, &d, input.limit),
            None => Vec::new(),
        }))
    }

    /// The versions `log` lists, for the CLI's text views (None: a new unit, no history yet).
    pub fn log_versions(&self, id: &str) -> Result<Option<LogData>> {
        log_data(self.ws(), id)
    }

    pub fn diff(&self, input: DiffInput, _: &harmony::Progress) -> Result<Diffs> {
        let opts = bit_core::diff::DiffOptions { patterns: input.patterns, version: input.version, to_version: input.to_version, parent: input.parent, files: input.files };
        let core = bit_core::diff::diff(self.ws(), &bit_core::remote::Remote::new(), &opts)?;
        Ok(Diffs { components: core.iter().map(unit_diff).collect(), core })
    }
}

/// What `log` reads for a unit: its model, the local scope it came from and its versions, newest first.
pub struct LogData {
    pub model: ModelComponent,
    pub repo: Repository,
    pub versions: Vec<Version>,
}

/// The exported lane the workspace is on, if any.
fn lane_id_of(bitmap: &bit_core::workspace::BitMap) -> Option<bit_core::heads::LaneId> {
    bitmap.lane.as_ref().filter(|l| l["exported"] != false).and_then(|_| bitmap.lane_id()).and_then(|l| bit_core::heads::LaneId::parse(&l))
}

/// The versions `log` lists for `id` (None: a new component, no history yet). On a lane, the lane's head (its
/// snaps, then main's history below them); history the local scope lacks is fetched first.
pub fn log_data(ws: &Workspace, id: &str) -> Result<Option<LogData>> {
    let repo = Repository::open(&ws.scope_path)?;
    let bitmap = ws.bitmap()?;
    let cid = bitmap.find(id).map(|e| e.id()).unwrap_or_else(|| ComponentId::parse(id).0);
    // not in the workspace (deleted from it, say): the local scope's component by that name or full id (a dotless
    // scope parses as part of the name)
    let cid = match ModelComponent::load(&repo, &cid)? {
        Some(_) => cid,
        None => {
            let by_full = cid.name.split_once('/').map(|(s, n)| ComponentId::new(s, n)).filter(|c| cid.scope.is_empty() && ModelComponent::load(&repo, c).ok().flatten().is_some());
            let by_default = ws.default_scope()?.map(|s| ComponentId::new(&s, &cid.name)).filter(|c| cid.scope.is_empty() && ModelComponent::load(&repo, c).ok().flatten().is_some());
            let by_index = repo.read_index().ok().and_then(|i| i.find_component(id).map(|c| ComponentId::new(c.scope.as_deref().unwrap_or_default(), &c.name)));
            by_full.or(by_default).or(by_index).unwrap_or(cid)
        }
    };
    if bitmap.find(id).is_some_and(|e| e.version().is_empty()) && ModelComponent::load(&repo, &cid)?.is_none() {
        return Ok(None);
    }
    let model = ModelComponent::load(&repo, &cid)?.with_context(|| format!("component {cid} not found in the local scope"))?;
    // on a lane, the lane's head (its snaps, then main's history below them)
    let lane_head = bitmap
        .lane_id()
        .and_then(|l| bit_core::heads::LaneId::parse(&l))
        .and_then(|l| bit_core::heads::Lane::load(&repo, &l).ok().flatten())
        .and_then(|l| l.components.get(&cid).cloned());
    // a lane whose object isn't in the scope (new, not exported): the workspace's version is the lane's head
    let on_lane = bitmap.lane_id().is_some();
    let workspace_version = bitmap.find(id).map(|e| e.version().to_string()).filter(|v| on_lane && !v.is_empty())
        .and_then(|v| if bit_core::hash::is_hash(&v) && repo.has(&v) { Some(v) } else { model.resolve(&v) });
    let head = match lane_head.or(workspace_version) {
        Some(h) => h,
        None => model.resolve("latest").with_context(|| format!("{cid} has no versions"))?,
    };

    // history the local scope lacks (a fresh import brings the head only; a lean lane scope lacks main's): fetched
    // first, like legacy's log (not for a component that was never exported)
    if !cid.scope.is_empty() && model.value["remotes"].as_array().is_some_and(|r| !r.is_empty()) || lane_id_of(&bitmap).is_some() {
        let lane = lane_id_of(&bitmap);
        let _ = bit_core::import::fetch_missing_history(&repo, &bit_core::remote::Remote::new(), &cid, &head, lane.as_ref());
    }
    // walk the parents DAG newest-first by date
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut frontier = vec![head];
    while let Some(h) = frontier.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let Some(v) = Version::load(&repo, &h)? else { continue };
        frontier.extend(v.parents());
        out.push(v);
    }
    out.sort_by_key(|v| std::cmp::Reverse(v.date_ms().unwrap_or(0)));
    Ok(Some(LogData { model, repo, versions: out }))
}

/// Legacy's `log --json` (ComponentLogMain.getLogs): oldest first, the date in local time, the author as the
/// Version records it, `onLane` for versions outside main's history; `deprecated` and `deleted` as the head
/// component's config says.
pub fn log_entries(ws: &Workspace, id: &str, d: &LogData, limit: Option<usize>) -> Vec<Value> {
    let (repo, model) = (&d.repo, &d.model);
    let bitmap = ws.bitmap().ok();
    // deprecation as the head component has it (the workspace's unsnapped config first): deprecated, or a tag in
    // its range
    let dep_cfg = bitmap.as_ref().and_then(|b| b.find(id)).and_then(|e| e.config()).and_then(|c| c.get("teambit.component/deprecation").cloned()).or_else(|| {
        model.head().and_then(|h| Version::load(repo, &h).ok().flatten()).and_then(|v| {
            v.value["extensions"].as_array().and_then(|a| a.iter().find(|e| bit_core::models::ext_id(e).as_deref() == Some("teambit.component/deprecation")).map(|e| e["config"].clone()))
        })
    });
    let range = dep_cfg.as_ref().and_then(|c| c["range"].as_str()).and_then(bit_core::install::range::Range::parse);
    let all_deprecated = dep_cfg.as_ref().is_some_and(|c| c["deprecate"] == true);
    // deleted versions (delete --range / --snaps) as the head records them (legacy collectLogs)
    let rm_cfg = model.head().and_then(|h| Version::load(repo, &h).ok().flatten()).and_then(|v| {
        v.value["extensions"].as_array().and_then(|a| a.iter().find(|e| bit_core::models::ext_id(e).as_deref() == Some("teambit.component/remove")).map(|e| e["config"].clone()))
    });
    let rm_range = rm_cfg.as_ref().and_then(|c| c["range"].as_str()).and_then(bit_core::install::range::Range::parse);
    let rm_snaps: Vec<String> = rm_cfg.as_ref().and_then(|c| c["snaps"].as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    // main's history (legacy getAllVersionsInfo's onLane: what main's head doesn't reach)
    let parents_of: std::collections::HashMap<&str, Vec<String>> = d.versions.iter().map(|v| (v.hash.as_str(), v.parents())).collect();
    let mut on_main: HashSet<String> = HashSet::new();
    let mut frontier: Vec<String> = model.head().into_iter().collect();
    while let Some(h) = frontier.pop() {
        if on_main.insert(h.clone()) {
            frontier.extend(parents_of.get(h.as_str()).cloned().unwrap_or_default());
        }
    }
    // oldest first (legacy getLogs)
    d.versions
        .iter()
        .take(limit.unwrap_or(usize::MAX))
        .rev()
        .map(|v| {
            let tag = model.tag_of(&v.hash);
            let in_range = tag.as_deref().and_then(bit_core::semver::Semver::parse).zip(range.as_ref()).is_some_and(|(t, r)| r.satisfies(&t));
            let deleted = match tag.as_deref() {
                Some(t) => bit_core::semver::Semver::parse(t).zip(rm_range.as_ref()).is_some_and(|(t, r)| r.satisfies(&t)),
                None => rm_snaps.contains(&v.hash),
            };
            let log = &v.value["log"];
            let mut e = json!({
                "message": v.message(),
                "date": v.date_ms().map(bit_core::ripple::format_local_datetime),
                "username": log["username"].as_str().unwrap_or("unknown"),
                "email": log["email"].as_str().unwrap_or("unknown"),
            });
            if let Some(t) = tag {
                e["tag"] = json!(t);
            }
            e["hash"] = json!(v.hash);
            e["parents"] = json!(v.parents());
            e["onLane"] = json!(!on_main.contains(&v.hash));
            e["deleted"] = json!(deleted);
            e["deprecated"] = json!(all_deprecated || in_range);
            e
        })
        .collect()
}
