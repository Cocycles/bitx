//! `bitx env set | unset | replace | update` and `bitx envs` (legacy workspace envs-subcommands): which env a
//! component uses, kept in its .bitmap config (`<env>: {}` and `teambit.envs/envs: { env }`) until the
//! next snap or tag records it. In manifest mode a package's env is its package.json `bit.env` (the env's
//! name; workspace.jsonc pins the version once), so it's written there.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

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

/// How an env is written in a component's config: core and workspace envs without a version; others
/// with the version given, the one workspace.jsonc configures, or the remote's head.
fn env_for_config(ws: &Workspace, remote: &crate::remote::Remote, env: &str) -> Result<String> {
    let bitmap = ws.bitmap()?;
    let (id, version, ws_env) = parse_env(&bitmap.entries, env);
    if let Some(ws_env) = ws_env {
        return Ok(ws_env);
    }
    let bare = id.to_string();
    // one of bitx's envs: at the version given, else this bitx's - as a new component records it (a bare id names no
    // version its scope can be checked for)
    if crate::deps::core_aspects::is_bitx_env(&bare) {
        return Ok(match (version, crate::core_envs::descriptor_of(&bare)) {
            (Some(v), _) => format!("{bare}@{v}"),
            (None, Some(d)) => d.id_at_version(),
            (None, None) => bail!("\"{bare}\" isn't one of bitx's envs: {}", crate::core_envs::all().iter().map(|e| crate::core_envs::descriptor(e.toolchain()).id).collect::<Vec<_>>().join(", ")),
        });
    }
    if crate::deps::core_aspects::is_core_env(&bare) {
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
    let repo = Repository::open(&ws.scope_path)?;
    crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(&id)).map_err(|e| anyhow!("finding {bare} on its scope: {e:#}"))?;
    let m = ModelComponent::load(&repo, &id)?.ok_or_else(|| anyhow!("unable to find {bare} in the workspace or on its scope"))?;
    let head = m.head().ok_or_else(|| anyhow!("{bare} has no versions on main"))?;
    // (Bit's runtime loads the env at this version from the local scope, its files with it: a Version an older bitx
    // left there without them gets them now)
    let _ = crate::checkout::fetch_version(&repo, remote, &id, &head);
    Ok(format!("{bare}@{}", m.tag_of(&head).unwrap_or(head)))
}

/// An env argument: its id, the version given, and the workspace component's id when it's one.
fn parse_env(entries: &[BitMapEntry], env: &str) -> (ComponentId, Option<String>, Option<String>) {
    let (mut id, version) = ComponentId::parse(env);
    // a dotless scope (`remote-scope/node-env`, a scope directory remote) parses as part of the name: the first
    // segment is the scope when it's no workspace component's name
    if id.scope.is_empty() && !entries.iter().any(|e| e.id().name == id.name) {
        if let Some((scope, name)) = id.name.split_once('/') {
            id = ComponentId::new(scope, name);
        }
    }
    let bare = id.to_string();
    // a workspace env, by its id (a dotless scope parses as part of the name: matched by the full id)
    // (or by its name alone, as legacy resolves a workspace component)
    let ws_env = entries
        .iter()
        .find(|e| e.id() == id || e.id().to_string() == bare)
        .or_else(|| entries.iter().find(|e| id.scope.is_empty() && e.id().name == bare))
        .map(|e| e.id().to_string());
    (id, version, ws_env)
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
        // (not when the env is configured at another version too: a bit.lock an older bitx wrote with a core env's
        // other version is read with the shipped one implied beside it - the other goes)
        let other_version = e.value["config"].as_object().is_some_and(|c| c.keys().any(|k| k != &env_cfg && k.split('@').next() == Some(bare.as_str()) && k.contains('@')));
        if e.value["config"][ENVS]["env"] == bare.as_str() && e.value["config"].get(&env_cfg).is_some() && !other_version {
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

/// `replace <current> <new>`: every component on the current env moves to the new one.
pub fn replace(ws: &Workspace, remote: &crate::remote::Remote, current: &str, new: &str) -> Result<EnvReport> {
    let current = current.split('@').next().unwrap_or(current).to_string();
    // every version of the env (components on different versions of it group apart)
    let using: Vec<String> =
        list(ws)?.into_iter().filter(|(env, _)| env.split('@').next() == Some(current.as_str())).flat_map(|(_, ids)| ids.into_iter().map(|i| i.to_string())).collect();
    if using.is_empty() {
        bail!("no workspace component uses {current}");
    }
    let mut total = EnvReport { env: String::new(), changed: vec![], unchanged: vec![], written: vec![] };
    for id in using {
        let r = set(ws, remote, &id, new)?;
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

pub struct UpdateReport {
    /// each env version moved to (`id@version`; a workspace env without one) and the components moved to it
    pub updated: Vec<(String, Vec<String>)>,
    pub already_up_to_date: Vec<String>,
}

/// `env update [env] [pattern]` (legacy updateEnvForComponents): the components (the pattern's, default all) using
/// the env move to its version - the one given (`id@version`), else its latest on its remote. Without an env, every
/// env the workspace's components use (core envs aside) moves to its latest. The new version is written to each
/// component's own config (component.json, else .bitmap), even when variants set its env - as legacy, workspace.jsonc
/// isn't changed. A workspace env is configured without a version: only a stale versioned entry in a component's own
/// config is replaced. One of bitx's core envs (`cocycles.envs/python`), named, moves to the version given, else this
/// bitx's - as `env set` records it; a remote env's version is fetched with its files. Manifest mode keeps an env's
/// version in workspace.jsonc's pin, so that's what moves there.
pub fn update(ws: &Workspace, remote: &crate::remote::Remote, env: Option<&str>, pattern: Option<&str>) -> Result<UpdateReport> {
    use crate::component_json::{bare_id, remove_component_config, set_component_config};
    let mut bitmap = ws.bitmap()?;
    let all: Vec<ComponentId> = bitmap.entries.iter().map(BitMapEntry::id).collect();
    let ws_ids: Vec<String> = all.iter().map(|i| i.to_string()).collect();
    let loaded = crate::aspect_cmd::loaded(ws, &bitmap.entries, &all)?;
    // (the env's id, the version to move to - none for a workspace env)
    let targets: Vec<(String, Option<String>)> = match env {
        Some(env) => match parse_env(&bitmap.entries, env) {
            (_, _, Some(ws_env)) => vec![(ws_env, None)],
            (id, version, None) => {
                let bare = id.to_string();
                // one of bitx's envs: built in, never fetched - to the version given, else this bitx's (as `env set`
                // and a new component record it)
                if crate::deps::core_aspects::is_bitx_env(&bare) {
                    let d = crate::core_envs::descriptor_of(&bare).ok_or_else(|| {
                        anyhow!("\"{bare}\" isn't one of bitx's envs: {}", crate::core_envs::all().iter().map(|e| crate::core_envs::descriptor(e.toolchain()).id).collect::<Vec<_>>().join(", "))
                    })?;
                    vec![(bare, Some(version.unwrap_or_else(|| d.version.to_string())))]
                } else if crate::deps::core_aspects::is_core_env(&bare) {
                    bail!("{bare} is a core env: it comes with bit and has no versions to update to");
                } else if id.scope.is_empty() {
                    bail!("\"{env}\" isn't a workspace component or a core env: use the env's full id (scope/name)");
                } else {
                    let version = fetch_env_version(ws, remote, &id, version.as_deref())?;
                    vec![(bare, Some(version))]
                }
            }
        },
        // every env in use but the core ones (legacy skips the envs without a version; bitx's, though versioned, are
        // built in: they move only when named)
        None => {
            let mut envs: Vec<String> =
                loaded.iter().filter_map(|i| i.env.as_deref()).map(|e| bare_id(e).to_string()).filter(|e| !crate::deps::core_aspects::is_core_env(e)).collect();
            envs.sort();
            envs.dedup();
            envs.into_iter()
                .map(|e| match ws_ids.contains(&e) {
                    true => Ok((e, None)),
                    false => Ok((e.clone(), Some(fetch_env_version(ws, remote, &ComponentId::parse_scoped(&e).0, None)?))),
                })
                .collect::<Result<_>>()?
        }
    };
    let selected = match pattern {
        Some(p) => crate::deprecation::matching(ws, &bitmap.entries, p)?,
        None => all.clone(),
    };
    let mut r = UpdateReport { updated: vec![], already_up_to_date: vec![] };
    let mut bitmap_changed = false;
    for id in selected {
        let Some(i) = all.iter().position(|a| *a == id) else { continue };
        let Some(current) = loaded[i].env.as_deref() else { continue };
        let bare = bare_id(current);
        let Some((_, to)) = targets.iter().find(|(t, _)| t == bare) else { continue };
        let ext = loaded[i].extensions.iter().find(|(n, _, _)| n == bare);
        let e = &mut bitmap.entries[i];
        let shown = if e.version().is_empty() { id.to_string() } else { format!("{id}@{}", e.version()) };
        let new_key = match to {
            Some(v) => format!("{bare}@{v}"),
            None => bare.to_string(),
        };
        let current_version = ext.and_then(|x| x.2.clone()).filter(|v| !v.is_empty()).or_else(|| current.rsplit_once('@').map(|(_, v)| v.to_string()));
        let dir = ws.root.join(e.root_dir());
        let own_keys: Vec<String> = match ComponentJson::load(&dir)? {
            Some(cj) => cj.extensions.keys().cloned().collect(),
            None => e.value["config"].as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default(),
        };
        // the env's keys in the component's own config to replace: a workspace env's versioned ones (stale), any of
        // a remote env's (an unversioned one included - it's never left behind)
        let replaced: Vec<&String> = own_keys.iter().filter(|k| bare_id(k) == bare && (to.is_some() || k.as_str() != bare)).collect();
        // (the loaded version alone doesn't tell: one of bitx's envs configured at a version this bitx doesn't ship
        // loads at the shipped one - the component's own config still names the other, and moves)
        let up_to_date = match to {
            // (and its own config names it at that version: a bitx core env configured at another version resolves to
            // the one this bitx runs - crate::fs_version - while its config still names the other)
            Some(v) => current_version.as_deref() == Some(v.as_str()) && replaced.iter().all(|k| **k == new_key),
            None => replaced.is_empty(),
        };
        if up_to_date {
            r.already_up_to_date.push(shown);
            continue;
        }
        if package_json(ws, e).is_some() {
            // manifest mode: package.json's bit.env names the env, workspace.jsonc pins its version
            if to.is_some() {
                pin_env_version(ws, &new_key)?;
            } else {
                r.already_up_to_date.push(shown);
                continue;
            }
        } else {
            let mut config = ext.map(|x| x.1.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
            if let Some(o) = config.as_object_mut() {
                o.shift_remove("__specific");
                o.shift_remove("__env");
            }
            for k in replaced {
                remove_component_config(&ws.root, e, k, false)?;
            }
            set_component_config(&ws.root, e, &new_key, config, false)?;
            unversion_envs_entry(&dir, e, bare)?;
            bitmap_changed = true;
        }
        match r.updated.iter_mut().find(|(k, _)| *k == new_key) {
            Some(group) => group.1.push(shown),
            None => r.updated.push((new_key, vec![shown])),
        }
    }
    if bitmap_changed {
        ws.write_bitmap(&bitmap)?;
    }
    Ok(r)
}

/// An env's version on its remote, fetched into the local scope with its files - the one given, else its head's (its
/// tag, else the hash). Bit's runtime loads the env at that version from the local scope, so status, install and build
/// work right after (as `env set` fetches the version it records).
fn fetch_env_version(ws: &Workspace, remote: &crate::remote::Remote, id: &ComponentId, version: Option<&str>) -> Result<String> {
    let missing = || anyhow!("unable to find {id} in the remote");
    let repo = Repository::open(&ws.scope_path)?;
    crate::import::fetch_main_heads(&repo, remote, std::slice::from_ref(id)).map_err(|_| missing())?;
    let m = ModelComponent::load(&repo, id)?.ok_or_else(missing)?;
    let hash = match version {
        Some(v) => m.resolve(v).ok_or_else(|| anyhow!("unable to find {id}@{v} in the remote"))?,
        None => m.head().ok_or_else(missing)?,
    };
    crate::checkout::fetch_version(&repo, remote, id, &hash).map_err(|e| anyhow!("fetching {id}@{}: {e:#}", version.unwrap_or(&hash)))?;
    Ok(version.map(String::from).or_else(|| m.tag_of(&hash)).unwrap_or(hash))
}

/// `teambit.envs/envs`'s `env` in a component's own config back to the env's bare id when it carries a version
/// (`env set` writes it without one; the version is the env's own aspect entry's).
fn unversion_envs_entry(dir: &std::path::Path, e: &mut BitMapEntry, bare: &str) -> Result<()> {
    let versioned = |cur: Option<&str>| cur.is_some_and(|c| c != bare && crate::component_json::bare_id(c) == bare);
    if let Some(mut cj) = ComponentJson::load(dir)? {
        if let Some(mut cfg) = cj.get(ENVS).filter(|c| versioned(c["env"].as_str())).cloned() {
            cfg["env"] = json!(bare);
            cj.set_aspect(ENVS, cfg, false);
            cj.write(dir, true)?;
        }
        return Ok(());
    }
    if versioned(e.value["config"][ENVS]["env"].as_str()) {
        e.value["config"][ENVS]["env"] = json!(bare);
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, value: Value) -> BitMapEntry {
        BitMapEntry { key: name.into(), value }
    }

    #[test]
    fn parse_env_splits_a_dotless_scope_unless_its_a_workspace_component() {
        let entries = [entry("ui/env", json!({ "scope": "", "defaultScope": "org.envs", "rootDir": "ui/env" }))];
        let (id, version, ws_env) = parse_env(&entries, "remote-scope/node-env@1.0.0");
        assert_eq!(id.to_string(), "remote-scope/node-env");
        assert_eq!(version.as_deref(), Some("1.0.0"));
        assert_eq!(ws_env, None);
        // a workspace env by its name alone, or by its full id
        assert_eq!(parse_env(&entries, "ui/env").2.as_deref(), Some("org.envs/ui/env"));
        assert_eq!(parse_env(&entries, "org.envs/ui/env@0.0.3").2.as_deref(), Some("org.envs/ui/env"));
    }

    #[test]
    fn envs_entry_loses_the_envs_version_only() {
        let dir = std::path::Path::new("/nonexistent/bitx-env-update-test");
        let mut e = entry("comp1", json!({ "config": { ENVS: { "env": "s.o/env@1.0.0" } } }));
        unversion_envs_entry(dir, &mut e, "s.o/env").unwrap();
        assert_eq!(e.value["config"][ENVS]["env"], "s.o/env");
        // another env's entry is left alone
        let mut e = entry("comp1", json!({ "config": { ENVS: { "env": "s.o/other@1.0.0" } } }));
        unversion_envs_entry(dir, &mut e, "s.o/env").unwrap();
        assert_eq!(e.value["config"][ENVS]["env"], "s.o/other@1.0.0");
        // no envs entry: none added
        let mut e = entry("comp1", json!({ "config": { "s.o/env@1.0.0": {} } }));
        unversion_envs_entry(dir, &mut e, "s.o/env").unwrap();
        assert!(e.value["config"].get(ENVS).is_none());
    }
}
