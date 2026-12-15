//! `bitx lane diff [from] [to]` (legacy scopes/lanes/diff LaneDiffGenerator): each component of the "to" lane
//! against the "from" lane. Against main, a component is compared with its fork point (the closest common snap),
//! so only the lane's own changes show, not what main did since.
//! - no args: main → the current lane
//! - `<from>`: from → the current lane (or main)
//! - `<from> <to>`

use crate::program::BIT;
use std::collections::HashSet;

use anyhow::{bail, Result};

use crate::diff::ComponentDiff;
use crate::heads::{Lane, LaneId, VersionGraph};
use crate::models::{ComponentId, ModelComponent};
use crate::repo::Repository;
use crate::workspace::Workspace;

pub struct LaneDiffReport {
    pub from: String,
    pub to: String,
    pub diffs: Vec<ComponentDiff>,
    /// each diffed component's two versions: (id, "from" hash, "to" hash)
    pub heads: Vec<(ComponentId, String, String)>,
    /// on "to" only (no version on "from")
    pub new_in_to: Vec<ComponentId>,
    /// on "from" only
    pub new_in_from: Vec<ComponentId>,
    pub unchanged: Vec<ComponentId>,
    pub failures: Vec<(ComponentId, String)>,
}

/// A lane's components and heads (main: None).
fn lane_heads(
    repo: &Repository,
    remote: &crate::remote::Remote,
    id: &LaneId,
) -> Result<Vec<(ComponentId, String)>> {
    if let Some(lane) = Lane::load(repo, id)? {
        let v = repo.load_required(&lane.hash)?.json_value()?;
        return Ok(v["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some((
                    ComponentId::new(c["id"]["scope"].as_str()?, c["id"]["name"].as_str()?),
                    c["head"].as_str()?.to_string(),
                ))
            })
            .collect());
    }
    // not in the local scope: from its remote scope
    let fetched = crate::import::fetch_lane(repo, remote, id, false, false)
        .map_err(|e| e.context(format!("unable to find a lane \"{id}\"")))?;
    Ok(fetched.components)
}

/// main's heads of `ids` (fetched from their scopes first); None: not on main
fn main_heads(
    repo: &Repository,
    remote: &crate::remote::Remote,
    ids: &[ComponentId],
) -> Result<Vec<(ComponentId, Option<String>)>> {
    let exported: Vec<ComponentId> = ids
        .iter()
        .filter(|i| !i.scope.is_empty())
        .cloned()
        .collect();
    let _ = crate::import::fetch_main_heads(repo, remote, &exported);
    ids.iter()
        .map(|id| {
            Ok((
                id.clone(),
                ModelComponent::load(repo, id)?.and_then(|m| m.head()),
            ))
        })
        .collect()
}

pub fn lane_diff(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    values: &[String],
    pattern: Option<&str>,
) -> Result<LaneDiffReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let current = ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l));
    let main = crate::heads::DEFAULT_LANE.to_string();
    let current_name = current
        .as_ref()
        .map(|l| l.to_string())
        .unwrap_or_else(|| main.clone());
    let (from_name, to_name) = match values {
        [] => {
            if current.is_none() {
                bail!("you're on main: name the lanes to compare ({BIT} lane diff <from> [to])");
            }
            (main.clone(), current_name.clone())
        }
        [from] => (from.clone(), current_name.clone()),
        [from, to] => (from.clone(), to.clone()),
        _ => bail!("{BIT} lane diff takes up to two lanes: [from] [to]"),
    };
    let from_id = crate::lane_merge::resolve_lane(&repo, ws, &from_name)?;
    let to_id = crate::lane_merge::resolve_lane(&repo, ws, &to_name)?;
    diff_lanes(
        &repo,
        remote,
        (from_name, from_id),
        (to_name, to_id),
        pattern,
    )
}

/// `bit lane diff [from] <to>` inside a bare scope (legacy, running from the scope): `<to>` against main, or
/// `<from> <to>`. A lane is named by its full id, or by its name among the scope's lanes.
pub fn lane_diff_in_scope(
    scope_path: &std::path::Path,
    remote: &crate::remote::Remote,
    values: &[String],
    pattern: Option<&str>,
) -> Result<LaneDiffReport> {
    let repo = Repository::open(scope_path)?;
    let main = crate::heads::DEFAULT_LANE.to_string();
    let (from_name, to_name) = match values {
        [] => bail!("expect \"values\" to include at least one arg - the lane name"),
        [to] => (main, to.clone()),
        [from, to] => (from.clone(), to.clone()),
        _ => bail!("{BIT} lane diff takes up to two lanes: [from] [to]"),
    };
    let scope_name = repo
        .scope_json()?
        .and_then(|v| v["name"].as_str().map(String::from));
    let resolve = |s: &str| -> Result<Option<LaneId>> {
        if s == crate::heads::DEFAULT_LANE {
            return Ok(None);
        }
        if let Some(id) = LaneId::parse(s) {
            return Ok(Some(id));
        }
        let index = repo.read_index()?;
        if let Some(scope) = index
            .lanes
            .iter()
            .find(|l| l.name == s)
            .and_then(|l| l.scope.clone())
            .or_else(|| scope_name.clone())
        {
            return Ok(Some(LaneId {
                scope,
                name: s.to_string(),
            }));
        }
        bail!("unable to find a lane \"{s}\" in the scope")
    };
    let (from_id, to_id) = (resolve(&from_name)?, resolve(&to_name)?);
    diff_lanes(
        &repo,
        remote,
        (from_name, from_id),
        (to_name, to_id),
        pattern,
    )
}

/// Each component of the "to" lane against the "from" lane (None: main).
fn diff_lanes(
    repo: &Repository,
    remote: &crate::remote::Remote,
    from: (String, Option<LaneId>),
    to: (String, Option<LaneId>),
    pattern: Option<&str>,
) -> Result<LaneDiffReport> {
    let ((from_name, from_id), (to_name, to_id)) = (from, to);
    let main = crate::heads::DEFAULT_LANE.to_string();
    if from_id == to_id {
        bail!(
            "unable to run diff between \"{from_name}\" and \"{to_name}\", they're the same lane"
        );
    }
    let label = |id: &Option<LaneId>| {
        id.as_ref()
            .map(|l| l.name.clone())
            .unwrap_or_else(|| main.clone())
    };
    let (from_label, to_label) = (label(&from_id), label(&to_id));

    // (component, "to" head, "from" head)
    let (to_comps, from_comps): (
        Vec<(ComponentId, Option<String>)>,
        Vec<(ComponentId, Option<String>)>,
    ) = match (&from_id, &to_id) {
        (None, Some(t)) => {
            let to: Vec<(ComponentId, Option<String>)> = lane_heads(repo, remote, t)?
                .into_iter()
                .map(|(i, h)| (i, Some(h)))
                .collect();
            let ids: Vec<ComponentId> = to.iter().map(|(i, _)| i.clone()).collect();
            (to, main_heads(repo, remote, &ids)?)
        }
        (Some(f), None) => {
            let from: Vec<(ComponentId, Option<String>)> = lane_heads(repo, remote, f)?
                .into_iter()
                .map(|(i, h)| (i, Some(h)))
                .collect();
            let ids: Vec<ComponentId> = from.iter().map(|(i, _)| i.clone()).collect();
            (main_heads(repo, remote, &ids)?, from)
        }
        (Some(f), Some(t)) => (
            lane_heads(repo, remote, t)?
                .into_iter()
                .map(|(i, h)| (i, Some(h)))
                .collect(),
            lane_heads(repo, remote, f)?
                .into_iter()
                .map(|(i, h)| (i, Some(h)))
                .collect(),
        ),
        (None, None) => bail!("unable to diff between main and main, they're the same lane"),
    };
    if to_comps.is_empty() {
        bail!("lane \"{to_name}\" is empty, nothing to show");
    }
    let wanted = |id: &ComponentId| {
        pattern.is_none_or(|p| {
            crate::models::matches_pattern(id, p) || id.to_string() == p || id.name == p
        })
    };
    let fork_point = from_id.is_none() || to_id.is_none();

    let mut report = LaneDiffReport {
        from: from_name.clone(),
        to: to_name.clone(),
        diffs: vec![],
        heads: vec![],
        new_in_to: vec![],
        new_in_from: vec![],
        unchanged: vec![],
        failures: vec![],
    };
    let mut to_comps = to_comps;
    to_comps.sort_by_key(|(i, _)| i.to_string());
    for (id, to_head) in &to_comps {
        if !wanted(id) {
            continue;
        }
        let from_head = from_comps
            .iter()
            .find(|(i, _)| i == id)
            .and_then(|(_, h)| h.clone());
        let result = (|| -> Result<Option<(ComponentDiff, String, String)>> {
            // against main: the fork point, so main's changes since don't show
            let mut base = None;
            if fork_point {
                if let (Some(t), Some(f)) = (to_head, &from_head) {
                    if t != f {
                        for h in [t, f] {
                            if crate::models::Version::load(repo, h)?.is_none() {
                                crate::checkout::fetch_version(repo, remote, id, h)?;
                            }
                        }
                        let graph = VersionGraph::load(repo, id)?;
                        let to_anc: HashSet<String> = graph.ancestors(t)?.into_iter().collect();
                        base = graph.ancestors(f)?.into_iter().find(|h| to_anc.contains(h));
                    }
                }
            }
            let base = base.or_else(|| from_head.clone()).or_else(|| {
                if fork_point {
                    None
                } else {
                    ModelComponent::load(repo, id)
                        .ok()
                        .flatten()
                        .and_then(|m| m.head())
                }
            });
            let Some(base) = base else {
                report.new_in_to.push(id.clone());
                return Ok(None);
            };
            let Some(to_head) = to_head else {
                report.new_in_from.push(id.clone());
                return Ok(None);
            };
            if base == *to_head {
                report.unchanged.push(id.clone());
                return Ok(None);
            }
            let short = |h: &str| {
                if h.len() == 40 {
                    h[..7].to_string()
                } else {
                    h.to_string()
                }
            };
            let d = crate::diff::versions(
                repo,
                remote,
                id,
                (&base, format!("{from_label} {}", short(&base))),
                (to_head, format!("{to_label} {}", short(to_head))),
            )?;
            Ok(Some((d, base, to_head.clone())))
        })();
        match result {
            Ok(Some((d, base, head))) if d.has_diff() => {
                report.heads.push((id.clone(), base, head));
                report.diffs.push(d);
            }
            Ok(Some(_)) => report.unchanged.push(id.clone()),
            Ok(None) => {}
            Err(e) => report.failures.push((id.clone(), format!("{e:#}"))),
        }
    }
    Ok(report)
}

/// `bitx lane history-diff [history-id] [to-history-id]` (legacy LaneHistoryDiffCmd): two history entries of a
/// lane, head against head. No ids: the latest entry with components against the one before it; one id: that
/// entry against the one before it. Entries whose versions can't be fetched are skipped (walking back).
pub fn history_diff(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane: Option<&str>,
    ids: &[String],
    pattern: Option<&str>,
) -> Result<LaneDiffReport> {
    let repo = Repository::open(&ws.scope_path)?;
    let (lane_id, items) = crate::lane::history(ws, remote, lane).map_err(|e| {
        if format!("{e}").contains("default lane") {
            anyhow::anyhow!("unable to show diff-history of the default lane (main)")
        } else {
            e
        }
    })?;
    let comps_of = |i: &crate::lane::HistoryItem| -> Vec<(ComponentId, String)> {
        i.components
            .iter()
            .filter_map(|c| {
                let (id, v) = ComponentId::parse(c);
                v.map(|v| (id, v))
            })
            .collect()
    };
    let available = |i: &crate::lane::HistoryItem| -> bool {
        let comps = comps_of(i);
        let _ = crate::checkout::prefetch_versions(&repo, remote, &comps);
        comps.iter().all(|(_, h)| repo.has(h))
    };
    let index_of = |id: &str| {
        items
            .iter()
            .position(|i| i.id == id)
            .ok_or_else(|| anyhow::anyhow!("history-id \"{id}\" was not found"))
    };
    let walk_back = |start: usize, skip_empty: bool| -> Result<usize> {
        (0..=start)
            .rev()
            .find(|&i| available(&items[i]) && !(skip_empty && items[i].components.is_empty()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no earlier history entry of lane {lane_id} has its versions available"
                )
            })
    };
    let (from, to) = match ids {
        [from, to] => (index_of(from)?, index_of(to)?),
        [one] => {
            let to = index_of(one)?;
            if to == 0 {
                bail!("history-id \"{one}\" is the first entry and has no predecessor");
            }
            (walk_back(to - 1, false)?, to)
        }
        [] => {
            if items.len() < 2 {
                bail!(
                    "need at least two history entries to diff, got {}",
                    items.len()
                );
            }
            let to = walk_back(items.len() - 1, true)?;
            if to == 0 {
                bail!("the only available history entry is the first one, no predecessor to diff against");
            }
            (walk_back(to - 1, false)?, to)
        }
        _ => bail!("{BIT} lane history-diff takes up to two history ids"),
    };
    let (from_item, to_item) = (&items[from], &items[to]);
    let to_comps = comps_of(to_item);
    if to_comps.is_empty() {
        bail!("lane-history \"{}\" is empty, nothing to show", to_item.id);
    }
    let from_comps = comps_of(from_item);
    let short_id = |s: &str| s.split('-').next().unwrap_or(s).to_string();
    let (from_label, to_label) = (short_id(&from_item.id), short_id(&to_item.id));
    let mut report = LaneDiffReport {
        from: from_item.id.clone(),
        to: to_item.id.clone(),
        diffs: vec![],
        heads: vec![],
        new_in_to: vec![],
        new_in_from: vec![],
        unchanged: vec![],
        failures: vec![],
    };
    let mut to_comps = to_comps;
    to_comps.sort_by_key(|(i, _)| i.to_string());
    for (id, to_head) in &to_comps {
        if pattern.is_some_and(|p| {
            !(crate::models::matches_pattern(id, p) || id.to_string() == p || id.name == p)
        }) {
            continue;
        }
        let Some(from_head) = from_comps
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, h)| h.clone())
        else {
            report.new_in_to.push(id.clone());
            continue;
        };
        if from_head == *to_head {
            report.unchanged.push(id.clone());
            continue;
        }
        let short = |h: &str| {
            if h.len() == 40 {
                h[..7].to_string()
            } else {
                h.to_string()
            }
        };
        match crate::diff::versions(
            &repo,
            remote,
            id,
            (&from_head, format!("{from_label} {}", short(&from_head))),
            (to_head, format!("{to_label} {}", short(to_head))),
        ) {
            Ok(d) if d.has_diff() => {
                report
                    .heads
                    .push((id.clone(), from_head.clone(), to_head.clone()));
                report.diffs.push(d);
            }
            Ok(_) => report.unchanged.push(id.clone()),
            Err(e) => report.failures.push((id.clone(), format!("{e:#}"))),
        }
    }
    Ok(report)
}
