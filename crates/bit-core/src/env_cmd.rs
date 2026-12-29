//! `bitx env set | unset | replace` and `bitx envs` (legacy workspace envs-subcommands): which env a
//! component uses, kept in its .bitmap config (`<env>: {}` and `teambit.envs/envs: { env }`) until the
//! next snap or tag records it. In manifest mode a package's env is its package.json `bit.env` (the env's
//! name; workspace.jsonc pins the version once), so it's written there.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Result};
use serde_json::json;

use crate::component_json::ComponentJson;
use crate::models::{ComponentId, ModelComponent};
use crate::repo::Repository;
use crate::workspace::{BitMapEntry, Workspace};

const ENVS: &str = "teambit.envs/envs";

pub struct EnvReport {
    /// the env as written into the config (core and workspace envs without a version)
    pub env: String,
    pub changed: Vec<ComponentId>,
    pub unchanged: Vec<ComponentId>,
    /// the files written: .bitmap / bit.lock, package.json files, workspace.jsonc (manifest mode's pin)
    pub written: Vec<String>,
}

/// A manifest-mode package's package.json, when the component has one
fn package_json(ws: &Workspace, e: &BitMapEntry) -> Option<std::path::PathBuf> {
    let p = ws.root.join(e.root_dir()).join("package.json");
    (ws.is_manifest_mode() && p.is_file()).then_some(p)
}

/// package.json's `bit.env` set (Some) or removed (None), the rest as written; whether it changed
fn write_bit_env(path: &std::path::Path, env: Option<&str>) -> Result<bool> {
    let src = std::fs::read_to_string(path)?;
    let pj = crate::workspace::jsonc::parse(&src)?;
    if pj["bit"]["env"].as_str() == env {
        return Ok(false);
    }
    let mut out = match env {
        Some(e) => crate::workspace::jsonc::set_value(&src, &["bit", "env"], &json!(e))?,
        None => crate::workspace::jsonc::remove_key(&src, &["bit", "env"])?.0,
    };
    // an emptied "bit" field goes too
    if crate::workspace::jsonc::parse(&out)?["bit"].as_object().is_some_and(|o| o.is_empty()) {
        out = crate::workspace::jsonc::remove_key(&out, &["bit"])?.0;
    }
    std::fs::write(path, out)?;
    Ok(true)
}

/// workspace.jsonc pinning `env_cfg`'s version (a root `<env>@<version>` key), unless it's pinned already at it
fn pin_env_version(ws: &Workspace, env_cfg: &str) -> Result<bool> {
    let Some((bare, _)) = env_cfg.split_once('@') else { return Ok(false) };
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let src = std::fs::read_to_string(&path)?;
    let cfg = crate::workspace::jsonc::parse(&src)?;
    match crate::workspace::manifest::pinned_env(Some(&cfg), bare) {
        Some(k) if k == env_cfg => Ok(false),
        Some(k) => {
            let (out, _) = crate::workspace::jsonc::rename_root_key(&src, &k, env_cfg)?;
            std::fs::write(&path, out)?;
            Ok(true)
        }
        None => {
            std::fs::write(&path, crate::workspace::jsonc::set_value(&src, &[env_cfg], &json!({}))?)?;
            Ok(true)
        }
    }
}

/// An env's id as typed (a dotless scope parses as part of the name: the first segment is the scope when it's no
/// workspace component's name), and the version if one was given.
fn parse_env_id(ws: &Workspace, env: &str) -> Result<(ComponentId, Option<String>)> {
    let (mut id, version) = ComponentId::parse(env);
    let bitmap = ws.bitmap()?;
    if id.scope.is_empty() && !bitmap.entries.iter().any(|e| e.id().name == id.name) {
        if let Some((scope, name)) = id.name.split_once('/') {
            id = ComponentId::new(scope, name);
        }
    }
    Ok((id, version))
}

/// The version main's head is at on the env's scope (its tag, else the snap), fetched fresh from the remote.
fn remote_head_version(ws: &Workspace, remote: &crate::remote::Remote, id: &ComponentId) -> Result<String> {
    let bare = id.to_string();
    let repo = Repository::open(&ws.scope_path)?;
    crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(id)).map_err(|e| anyhow!("finding {bare} on its scope: {e:#}"))?;
    let m = ModelComponent::load(&repo, id)?.ok_or_else(|| anyhow!("unable to find {bare} in the workspace or on its scope"))?;
    let head = m.head().ok_or_else(|| anyhow!("{bare} has no versions on main"))?;
    // (Bit's runtime loads the env at this version from the local scope, its files with it: a Version an older bitx
    // left there without them gets them now)
    let _ = crate::checkout::fetch_version(&repo, remote, id, &head);
    Ok(m.tag_of(&head).unwrap_or(head))
}

/// How an env is written in a component's config: core and workspace envs without a version; others
/// with the version given, the one workspace.jsonc configures, or the remote's head.
fn env_for_config(ws: &Workspace, remote: &crate::remote::Remote, env: &str) -> Result<String> {
    let (id, version) = parse_env_id(ws, env)?;
    let bitmap = ws.bitmap()?;
    let bare = id.to_string();
    // a workspace env, by its id (a dotless scope parses as part of the name: matched by the full id)
    // (or by its name alone, as legacy resolves a workspace component)
    if let Some(e) = bitmap.entries.iter().find(|e| e.id() == id || e.id().to_string() == bare).or_else(|| bitmap.entries.iter().find(|e| id.scope.is_empty() && e.id().name == bare)) {
        return Ok(e.id().to_string());
    }
    // one of bitx's envs: at the version given, else this bitx's - as a new component records it (a bare id names no
    // version its scope can be checked for)
    if crate::env_policy::is_bitx_env(&bare) {
        return Ok(match (version, crate::core_envs::descriptor_of(&bare)) {
            (Some(v), _) => format!("{bare}@{v}"),
            (None, Some(d)) => d.id_at_version(),
            (None, None) => bail!("\"{bare}\" isn't one of bitx's envs: {}", crate::core_envs::all().iter().map(|e| crate::core_envs::descriptor(e.toolchain()).id).collect::<Vec<_>>().join(", ")),
        });
    }
    if crate::env_policy::is_core_env(&bare) {
        return Ok(bare);
    }
    if id.scope.is_empty() {
        bail!("\"{env}\" isn't a workspace component or a core env: use the env's full id (scope/name)");
    }
    if let Some(v) = version {
        return Ok(format!("{bare}@{v}"));
    }
    if let Some(cfg) = ws.config()? {
        if let Some(key) = cfg.as_object().and_then(|o| o.keys().find(|k| k.split('@').next() == Some(bare.as_str()) && k.contains('@'))) {
            return Ok(key.clone());
        }
    }
    Ok(format!("{bare}@{}", remote_head_version(ws, remote, &id)?))
}

/// Removes the env keys (`teambit.envs/envs` and the env, with or without a version) from an entry's
/// config; whether anything was there.
fn unset_entry(e: &mut BitMapEntry) -> bool {
    let current = e.value["config"][ENVS]["env"].as_str().map(String::from);
    let Some(config) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) else { return false };
    let before = config.len();
    config.shift_remove(ENVS);
    if let Some(env) = current {
        config.retain(|k, _| k.split('@').next() != Some(env.as_str()));
    }
    let changed = config.len() != before;
    if config.is_empty() {
        e.value.as_object_mut().map(|o| o.shift_remove("config"));
    }
    changed
}

/// `unset_entry` for a component.json (legacy removeSpecificComponentConfig): the env keys removed, the file
/// written when they were there; whether they were.
fn unset_config_file(dir: &std::path::Path, cj: &mut ComponentJson) -> Result<bool> {
    let current = cj.get(ENVS).and_then(|c| c["env"].as_str()).map(String::from);
    let mut changed = cj.remove_aspect(ENVS, false);
    if let Some(env) = current {
        changed |= cj.remove_aspect(&env, false);
    }
    if changed {
        cj.write(dir, true)?;
    }
    Ok(changed)
}

pub fn set(ws: &Workspace, remote: &crate::remote::Remote, pattern: &str, env: &str) -> Result<EnvReport> {
    let env_cfg = env_for_config(ws, remote, env)?;
    let bare = env_cfg.split('@').next().unwrap_or(&env_cfg).to_string();
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let mut report = EnvReport { env: env_cfg.clone(), changed: vec![], unchanged: vec![], written: vec![] };
    let mut bitmap_changed = false;
    for id in ids {
        if id.to_string() == bare {
            bail!("{id} can't be its own env");
        }
        let e = bitmap.entries.iter_mut().find(|e| e.id() == id).expect("matched");
        // manifest mode: package.json's bit.env (and any env the lock held before goes)
        if let Some(pj) = package_json(ws, e) {
            let lock_had = unset_entry(e);
            bitmap_changed |= lock_had;
            if write_bit_env(&pj, Some(&bare))? || lock_had {
                report.written.push(pj.strip_prefix(&ws.root).unwrap_or(&pj).display().to_string());
                report.changed.push(id);
            } else {
                report.unchanged.push(id);
            }
            continue;
        }
        // a component with a component.json keeps its config there (legacy addSpecificComponentConfig)
        let dir = ws.root.join(e.root_dir());
        if let Some(mut cj) = ComponentJson::load(&dir)? {
            if cj.get(ENVS).is_some_and(|c| c["env"] == bare.as_str()) && cj.get(&env_cfg).is_some() {
                report.unchanged.push(id);
                continue;
            }
            unset_config_file(&dir, &mut cj)?;
            cj.set_aspect(&env_cfg, json!({}), false);
            cj.set_aspect(ENVS, json!({ "env": bare }), false);
            cj.write(&dir, true)?;
            report.written.push(ComponentJson::path(&dir).strip_prefix(&ws.root).unwrap_or(&dir).display().to_string());
            report.changed.push(id);
            continue;
        }
        if e.value["config"][ENVS]["env"] == bare.as_str() && e.value["config"].get(&env_cfg).is_some() {
            report.unchanged.push(id);
            continue;
        }
        unset_entry(e);
        let o = e.value.as_object_mut().expect("entry object");
        let config = o.entry("config").or_insert_with(|| json!({}));
        if let Some(c) = config.as_object_mut() {
            c.insert(env_cfg.clone(), json!({}));
            c.insert(ENVS.into(), json!({ "env": bare }));
        }
        report.changed.push(id);
        bitmap_changed = true;
    }
    if bitmap_changed {
        ws.write_bitmap(&bitmap)?;
        report.written.push(if ws.is_manifest_mode() { crate::workspace::manifest::LOCK.into() } else { crate::workspace::BITMAP.into() });
    }
    // manifest mode: the version, once, in workspace.jsonc
    if report.written.iter().any(|w| w.ends_with("package.json")) && pin_env_version(ws, &env_cfg)? {
        report.written.push(crate::workspace::WORKSPACE_JSONC.into());
    }
    Ok(report)
}

pub fn unset(ws: &Workspace, pattern: &str) -> Result<EnvReport> {
    let mut bitmap = ws.bitmap()?;
    let ids = crate::deprecation::matching(ws, &bitmap.entries, pattern)?;
    let mut report = EnvReport { env: String::new(), changed: vec![], unchanged: vec![], written: vec![] };
    let mut bitmap_changed = false;
    for id in ids {
        let e = bitmap.entries.iter_mut().find(|e| e.id() == id).expect("matched");
        let lock_had = unset_entry(e);
        bitmap_changed |= lock_had;
        let dir = ws.root.join(e.root_dir());
        let file_had = match ComponentJson::load(&dir)? {
            Some(mut cj) => unset_config_file(&dir, &mut cj)?,
            None => false,
        };
        let lock_had = lock_had || file_had;
        let pj_had = match package_json(ws, e) {
            Some(pj) => {
                let had = write_bit_env(&pj, None)?;
                if had {
                    report.written.push(pj.strip_prefix(&ws.root).unwrap_or(&pj).display().to_string());
                }
                had
            }
            None => false,
        };
        if lock_had || pj_had {
            report.changed.push(id);
        } else {
            report.unchanged.push(id);
        }
    }
    if bitmap_changed {
        ws.write_bitmap(&bitmap)?;
        report.written.push(if ws.is_manifest_mode() { crate::workspace::manifest::LOCK.into() } else { crate::workspace::BITMAP.into() });
    }
    Ok(report)
}

/// Every workspace component on any version of `bare` (an env's id without a version).
fn users_of(ws: &Workspace, bare: &str) -> Result<Vec<String>> {
    Ok(list(ws)?.into_iter().filter(|(env, _)| env.split('@').next() == Some(bare)).flat_map(|(_, ids)| ids.into_iter().map(|i| i.to_string())).collect())
}

/// `set` for each of `ids`, the reports merged.
fn set_all(ws: &Workspace, remote: &crate::remote::Remote, ids: Vec<String>, env: &str) -> Result<EnvReport> {
    let mut total = EnvReport { env: String::new(), changed: vec![], unchanged: vec![], written: vec![] };
    for id in ids {
        let r = set(ws, remote, &id, env)?;
        total.env = r.env;
        total.changed.extend(r.changed);
        total.unchanged.extend(r.unchanged);
        for w in r.written {
            if !total.written.contains(&w) {
                total.written.push(w);
            }
        }
    }
    Ok(total)
}

/// `replace <current> <new>`: every component on the current env moves to the new one.
pub fn replace(ws: &Workspace, remote: &crate::remote::Remote, current: &str, new: &str) -> Result<EnvReport> {
    let current = current.split('@').next().unwrap_or(current).to_string();
    // every version of the env (components on different versions of it group apart)
    let using = users_of(ws, &current)?;
    if using.is_empty() {
        bail!("no workspace component uses {current}");
    }
    set_all(ws, remote, using, new)
}

/// `update <env>`: the env's latest version (main's head on its scope, whatever workspace.jsonc pins) is set on
/// every workspace component that uses the env, whichever version each is on.
pub fn update(ws: &Workspace, remote: &crate::remote::Remote, env: &str) -> Result<EnvReport> {
    let (id, _) = parse_env_id(ws, env)?;
    let bare = id.to_string();
    if ws.bitmap()?.entries.iter().any(|e| e.id() == id) {
        bail!("{bare} is a workspace component: it has no other version to update to");
    }
    if crate::env_policy::is_core_env(&bare) {
        bail!("{bare} is a core env: it's not versioned in the workspace, so there's nothing to update");
    }
    if id.scope.is_empty() {
        bail!("\"{env}\" isn't a workspace component or a core env: use the env's full id (scope/name)");
    }
    let using = users_of(ws, &bare)?;
    if using.is_empty() {
        bail!("no workspace component uses {bare}");
    }
    let latest = format!("{bare}@{}", remote_head_version(ws, remote, &id)?);
    set_all(ws, remote, using, &latest)
}

/// The envs workspace components use (with the version they resolve to), and the components on each.
pub fn list(ws: &Workspace) -> Result<Vec<(String, Vec<ComponentId>)>> {
    let status = crate::status::status(ws)?;
    let mut by_env: BTreeMap<String, Vec<ComponentId>> = BTreeMap::new();
    for st in &status.components {
        let env = st.issues.env.clone().or_else(|| st.stored_env.clone()).unwrap_or_else(|| "teambit.harmony/node".into());
        by_env.entry(env).or_default().push(st.id.clone());
    }
    let mut out: Vec<(String, Vec<ComponentId>)> = by_env.into_iter().collect();
    out.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    Ok(out)
}
