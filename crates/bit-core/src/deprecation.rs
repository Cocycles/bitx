//! `bitx deprecate / undeprecate <pattern>` (legacy scopes/component/deprecation): the deprecation config
//! (`teambit.component/deprecation`) goes into the components' .bitmap config; the next snap or tag
//! records it, and export publishes it.

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::models::{ext_id, ComponentId, ModelComponent, Version};
use crate::repo::Repository;
use crate::workspace::{BitMapEntry, Workspace};

const ASPECT: &str = "teambit.component/deprecation";

pub struct Report {
    pub changed: Vec<ComponentId>,
    /// already in the asked state: nothing written
    pub unchanged: Vec<ComponentId>,
}

pub fn deprecate(
    ws: &Workspace,
    pattern: &str,
    new_id: Option<&str>,
    range: Option<&str>,
) -> Result<Report> {
    if let Some(r) = range {
        if crate::install::range::Range::parse(r).is_none() {
            bail!("the range \"{r}\" is invalid. see https://www.npmjs.com/package/semver#ranges for the range syntax");
        }
    }
    let mut bitmap = ws.bitmap()?;
    let ids = matching(ws, &bitmap.entries, pattern)?;
    if new_id.is_some() && ids.len() > 1 {
        bail!("--new-id sets a single replacement component, but \"{pattern}\" matches {} components: deprecate them one by one to use --new-id", ids.len());
    }
    let new_id = match new_id {
        Some(n) => Some(resolve_id(ws, &bitmap.entries, n)?),
        None => None,
    };
    let repo = Repository::open(&ws.scope_path).ok();
    let mut report = Report {
        changed: vec![],
        unchanged: vec![],
    };
    for id in ids {
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == id)
            .expect("matched entry");
        if new_id.is_none() && range.is_none() && state(entry, repo.as_ref()).0 {
            report.unchanged.push(id);
            continue;
        }
        // legacy's addComponentConfig: { deprecate: !range, newId, range }, undefined keys dropped
        let mut cfg = serde_json::Map::new();
        cfg.insert("deprecate".into(), range.is_none().into());
        if let Some((n, version)) = &new_id {
            let mut obj = json!({ "scope": n.scope, "name": n.name });
            if let Some(v) = version {
                obj["version"] = v.clone().into();
            }
            cfg.insert("newId".into(), obj);
        }
        if let Some(r) = range {
            cfg.insert("range".into(), r.into());
        }
        if set_config(entry, Value::Object(cfg)) {
            report.changed.push(id);
        } else {
            report.unchanged.push(id);
        }
    }
    if !report.changed.is_empty() {
        ws.write_bitmap(&bitmap)?;
    }
    Ok(report)
}

pub fn undeprecate(ws: &Workspace, pattern: &str) -> Result<Report> {
    let mut bitmap = ws.bitmap()?;
    let ids = matching(ws, &bitmap.entries, pattern)?;
    let repo = Repository::open(&ws.scope_path).ok();
    let mut report = Report {
        changed: vec![],
        unchanged: vec![],
    };
    for id in ids {
        let entry = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == id)
            .expect("matched entry");
        // only what has a deprecation to clear (a range-deprecation too)
        let (deprecated, by_range) = state(entry, repo.as_ref());
        if !deprecated && !by_range {
            report.unchanged.push(id);
            continue;
        }
        if set_config(entry, json!({ "deprecate": false, "newId": "" })) {
            report.changed.push(id);
        } else {
            report.unchanged.push(id);
        }
    }
    if !report.changed.is_empty() {
        ws.write_bitmap(&bitmap)?;
    }
    Ok(report)
}

/// (deprecated, deprecated by a range): the .bitmap config decides, else the model (its flag, or the
/// head's deprecation config).
fn state(entry: &BitMapEntry, repo: Option<&Repository>) -> (bool, bool) {
    let local = &entry.value["config"][ASPECT];
    if local.is_object() {
        if local["deprecate"] == true {
            return (true, false);
        }
        if local["deprecate"] == false {
            return (false, local["range"].is_string());
        }
    }
    let Some(repo) = repo else {
        return (false, false);
    };
    let Some(m) = ModelComponent::load(repo, &entry.id()).ok().flatten() else {
        return (false, false);
    };
    let head_cfg = m
        .head()
        .and_then(|h| Version::load(repo, &h).ok().flatten())
        .and_then(|v| {
            v.value["extensions"].as_array().and_then(|a| {
                a.iter()
                    .find(|e| ext_id(e).as_deref() == Some(ASPECT))
                    .map(|e| e["config"].clone())
            })
        })
        .unwrap_or(Value::Null);
    (
        m.deprecated() || head_cfg["deprecate"] == true,
        head_cfg["range"].is_string(),
    )
}

/// Sets the aspect's .bitmap config; false when it's already that.
fn set_config(entry: &mut BitMapEntry, cfg: Value) -> bool {
    if entry.value["config"][ASPECT] == cfg {
        return false;
    }
    let Some(obj) = entry.value.as_object_mut() else {
        return false;
    };
    let config = obj.entry("config").or_insert_with(|| json!({}));
    if let Some(c) = config.as_object_mut() {
        c.insert(ASPECT.into(), cfg);
    }
    true
}

/// Workspace components a pattern names: an id, name or directory, else a glob pattern.
/// The workspace components a pattern names, with legacy's pattern syntax: comma-separated terms (a union),
/// `!term` exclusions, `AND` between conditions, state filters (`$new`, `$modified`, `$codeModified`, `$softTagged`,
/// `$localOnly`, `$internal`), `$env:<env id>`, and ids, names or globs (`scope/*`, `**/name`).
pub(crate) fn matching(
    ws: &Workspace,
    entries: &[BitMapEntry],
    pattern: &str,
) -> Result<Vec<ComponentId>> {
    let ids = matching_any(ws, entries, pattern)?;
    if ids.is_empty() {
        bail!("no workspace component matches \"{pattern}\"");
    }
    Ok(ids)
}

/// `matching`, an empty list when nothing matches (legacy idsByPattern without throwForNoMatch). Exclusions alone
/// (`!scope/comp1`) exclude from every component.
pub fn matching_any(
    ws: &Workspace,
    entries: &[BitMapEntry],
    pattern: &str,
) -> Result<Vec<ComponentId>> {
    if let Some(e) = crate::show::find_entry(ws, entries, pattern) {
        return Ok(vec![e.id()]);
    }
    let candidates: Vec<ComponentId> = entries.iter().map(|e| e.id()).collect();
    // status only when a state or env filter asks for it
    let status = std::cell::OnceCell::new();
    let st = |id: &ComponentId| -> Result<Option<crate::status::ComponentStatus>> {
        if status.get().is_none() {
            let _ = status.set(crate::status::status(ws)?);
        }
        Ok(status.get().and_then(|r: &crate::status::StatusReport| {
            r.components.iter().find(|c| c.id == *id).cloned()
        }))
    };
    let condition = |id: &ComponentId, cond: &str| -> Result<bool> {
        if let Some(env) = cond.strip_prefix("$env:") {
            let env = env.split('@').next().unwrap_or(env);
            return Ok(st(id)?
                .and_then(|c| c.issues.env)
                .is_some_and(|e| e.split('@').next() == Some(env)));
        }
        if cond == "$internal" {
            let repo = Repository::open(&ws.scope_path).ok();
            return Ok(entries
                .iter()
                .find(|e| e.id() == *id)
                .is_some_and(|e| crate::internalize::is_internal(repo.as_ref(), e)));
        }
        if let Some(state) = cond.strip_prefix('$') {
            let Some(c) = st(id)? else { return Ok(false) };
            return Ok(match state {
                "new" => c.is_new,
                "modified" => c.is_modified() && !c.is_new,
                "codeModified" => c.has_own_changes() && !c.is_new,
                "softTagged" => c.soft_tagged,
                "localOnly" => c.local_only,
                _ => bail!("unknown state filter \"{cond}\" (known: $new, $modified, $codeModified, $softTagged, $localOnly, $internal, $env:<id>)"),
            });
        }
        Ok(*id == ComponentId::parse(cond).0
            || id.to_string() == cond
            || id.name == cond
            || crate::models::matches_pattern(id, cond))
    };
    let term_matches = |id: &ComponentId, term: &str| -> Result<bool> {
        for cond in term.split(" AND ").map(str::trim).filter(|c| !c.is_empty()) {
            if !condition(id, cond)? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let terms: Vec<&str> = pattern
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let (excluded, included): (Vec<&str>, Vec<&str>) =
        terms.into_iter().partition(|t| t.starts_with('!'));
    let mut ids = Vec::new();
    for id in candidates {
        let mut hit = included.is_empty();
        for t in &included {
            if term_matches(&id, t)? {
                hit = true;
                break;
            }
        }
        if !hit {
            continue;
        }
        let mut out = false;
        for t in &excluded {
            if term_matches(&id, &t[1..])? {
                out = true;
                break;
            }
        }
        if !out {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// A component id from the user, as legacy's resolveComponentId gives it: a core aspect without a
/// version, a workspace component with its .bitmap version, else the full id (and version) given.
fn resolve_id(
    ws: &Workspace,
    entries: &[BitMapEntry],
    s: &str,
) -> Result<(ComponentId, Option<String>)> {
    let (id, version) = ComponentId::parse(s);
    if crate::fs_version::is_core_aspect_id(&id.to_string())
        || crate::env_policy::is_core_env(&id.to_string())
    {
        return Ok((id, None));
    }
    if let Some(e) = crate::show::find_entry(ws, entries, s) {
        return Ok((
            e.id(),
            version.or_else(|| Some(e.version().to_string()).filter(|v| !v.is_empty())),
        ));
    }
    if id.scope.is_empty() {
        bail!("\"{s}\" isn't a workspace component: use its full id (scope/name)");
    }
    Ok((id, version))
}

/// `bitx pattern <pattern>` (legacy): the workspace ids it matches - a plain id or name must name a component (an
/// error otherwise), a pattern may match none.
pub fn pattern_ids(ws: &Workspace, pattern: &str) -> Result<Vec<String>> {
    let bitmap = ws.bitmap()?;
    let is_pattern =
        pattern.contains(['*', '?', '{', '[', ',', '!', '$']) || pattern.contains(" AND ");
    if !is_pattern && crate::show::find_entry(ws, &bitmap.entries, pattern).is_none() {
        bail!("component \"{pattern}\" was not found in the workspace");
    }
    let ids = matching_any(ws, &bitmap.entries, pattern)?;
    Ok(ids
        .into_iter()
        .map(|id| {
            let ver = bitmap
                .entries
                .iter()
                .find(|e| e.id() == id)
                .map(|e| e.version().to_string())
                .filter(|v| !v.is_empty());
            match ver {
                Some(v) => format!("{id}@{v}"),
                None => id.to_string(),
            }
        })
        .collect())
}

/// `bitx pattern --remote <pattern>`: the remote scopes' ids it matches - every term starts with its scope
/// (`scope/**`, `!scope/ns/*`); exclusions apply across them.
pub fn remote_pattern_ids(remote: &crate::remote::Remote, pattern: &str) -> Result<Vec<String>> {
    let terms: Vec<&str> = pattern
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let (excluded, included): (Vec<&str>, Vec<&str>) =
        terms.into_iter().partition(|t| t.starts_with('!'));
    let scope_of = |t: &str| -> Result<String> {
        match t.split_once('/') {
            Some((s, rest)) if !s.is_empty() && !rest.is_empty() && !s.contains(['*', '?']) => {
                Ok(s.to_string())
            }
            _ => bail!(
                "the remote pattern \"{t}\" must start with the scope name, e.g. \"scope-name/**\""
            ),
        }
    };
    for t in included
        .iter()
        .copied()
        .chain(excluded.iter().map(|t| &t[1..]))
    {
        scope_of(t)?;
    }
    let mut scopes: Vec<String> = included
        .iter()
        .map(|t| scope_of(t))
        .collect::<Result<_>>()?;
    scopes.sort();
    scopes.dedup();
    let mut out = Vec::new();
    for scope in scopes {
        for (id, _) in remote.list(&scope, None)? {
            let hit = included
                .iter()
                .any(|t| crate::models::matches_pattern(&id, t) || id.to_string() == *t);
            let out_ = excluded
                .iter()
                .any(|t| crate::models::matches_pattern(&id, &t[1..]) || id.to_string() == t[1..]);
            if hit && !out_ {
                out.push(id.to_string());
            }
        }
    }
    out.sort();
    Ok(out)
}
