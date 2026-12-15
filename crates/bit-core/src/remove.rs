//! `bitx remove <pattern>` (legacy scopes/component/remove, removeLocal): stop tracking components in
//! the workspace - their files deleted (unless `keep_files`), their .bitmap entries, package links and
//! local scope data removed (on a lane, the lane entry too). Remote scopes aren't touched (`bit delete`).
//!
//! Modified components are left alone unless `force`; so is a never-exported component that other
//! workspace components import (they couldn't install it as a package instead).

use crate::program::BIT;
use std::collections::BTreeSet;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::heads::{Lane, LaneId};
use crate::models::{ComponentId, ModelComponent};
use crate::object::{ObjectType, RawObject};
use crate::repo::{read_json_opt, Repository, Transaction};
use crate::workspace::Workspace;

pub struct RemoveOptions {
    pub patterns: Vec<String>,
    pub force: bool,
    /// keep the .bitmap entry, as a new component
    pub track: bool,
    pub keep_files: bool,
}

pub struct Planned {
    pub id: ComponentId,
    pub root_dir: String,
    /// never snapped
    pub new: bool,
    pub package: String,
    /// other components live inside its directory: only its own files go
    pub has_nested: bool,
}

pub struct RemovePlan {
    pub remove: Vec<Planned>,
    /// modified: left alone without --force
    pub modified: Vec<ComponentId>,
    /// never exported and imported by other workspace components: left alone without --force
    pub used: Vec<(ComponentId, Vec<ComponentId>)>,
}

pub fn plan(ws: &Workspace, opts: &RemoveOptions) -> Result<RemovePlan> {
    let bitmap = ws.bitmap()?;
    let mut ids: BTreeSet<ComponentId> = BTreeSet::new();
    for p in &opts.patterns {
        ids.extend(crate::deprecation::matching(ws, &bitmap.entries, p)?);
    }
    let status = crate::status::status(ws)?;
    let repo = Repository::open(&ws.scope_path).ok();
    let mut plan = RemovePlan {
        remove: vec![],
        modified: vec![],
        used: vec![],
    };
    for id in &ids {
        let entry = bitmap
            .entries
            .iter()
            .find(|e| e.id() == *id)
            .expect("matched");
        let st = status.components.iter().find(|c| c.id == *id);
        // (its main file gone: an invalid component, not local work to protect - legacy removes it)
        if !opts.force && st.is_some_and(|s| s.is_modified() && !s.is_new && !s.main_file_missing) {
            plan.modified.push(id.clone());
            continue;
        }
        let exported = repo
            .as_ref()
            .and_then(|r| ModelComponent::load(r, id).ok().flatten())
            .is_some_and(|m| m.head().is_some())
            && !id.scope.is_empty();
        if !opts.force && !exported {
            let users: Vec<ComponentId> = status
                .components
                .iter()
                .filter(|c| !ids.contains(&c.id) && c.fs_component_deps.contains(id))
                .map(|c| c.id.clone())
                .collect();
            if !users.is_empty() {
                plan.used.push((id.clone(), users));
                continue;
            }
        }
        let root_dir = entry.root_dir().to_string();
        let prefix = format!("{root_dir}/");
        let has_nested = bitmap
            .entries
            .iter()
            .any(|e| e.root_dir().starts_with(&prefix));
        plan.remove.push(Planned {
            id: id.clone(),
            root_dir,
            new: entry.is_new() || entry.version().is_empty(),
            package: crate::deps::detect::component_package_name(id),
            has_nested,
        });
    }
    Ok(plan)
}

pub struct RemoveReport {
    pub removed: Vec<ComponentId>,
    pub removed_from_lane: Vec<ComponentId>,
    pub files_deleted: usize,
}

pub fn apply(ws: &Workspace, plan: &RemovePlan, opts: &RemoveOptions) -> Result<RemoveReport> {
    if plan.remove.is_empty() {
        bail!("nothing to remove");
    }
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let ids: BTreeSet<&ComponentId> = plan.remove.iter().map(|p| &p.id).collect();
    let mut report = RemoveReport {
        removed: vec![],
        removed_from_lane: vec![],
        files_deleted: 0,
    };
    let mut txn = Transaction::new();

    // the current lane: its entries for these components
    if let Some(lane_id) = bitmap.lane_id().and_then(|l| LaneId::parse(&l)) {
        if let Some(lane) = Lane::load(&repo, &lane_id)? {
            let mut v = repo.load_required(&lane.hash)?.json_value()?;
            if let Some(comps) = v["components"].as_array_mut() {
                let before = comps.len();
                comps.retain(|c| {
                    let id = ComponentId::new(
                        c["id"]["scope"].as_str().unwrap_or_default(),
                        c["id"]["name"].as_str().unwrap_or_default(),
                    );
                    let hit = ids.contains(&id);
                    if hit {
                        report.removed_from_lane.push(id);
                    }
                    !hit
                });
                if comps.len() != before {
                    txn.replace_object(RawObject::json(ObjectType::Lane, lane.hash.clone(), &v)?);
                }
            }
        }
    }
    // the local scope: the components' objects and index entries (exported ones are fetched again by import)
    let index_path = repo.path.join("index.json");
    let mut index_v =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    let mut index_changed = false;
    for p in plan.remove.iter().filter(|p| !p.new) {
        if let Some(m) = ModelComponent::load(&repo, &p.id)? {
            txn.remove_object(m.hash.clone());
            if let Some(c) = index_v["components"].as_array_mut() {
                c.retain(|x| {
                    !(x["id"]["scope"] == p.id.scope.as_str()
                        && x["id"]["name"] == p.id.name.as_str())
                });
                index_changed = true;
            }
        }
    }
    if index_changed {
        txn.file(index_path, serde_json::to_vec_pretty(&index_v)?);
    }
    // unmerged.json records
    let unmerged_path = repo.path.join("unmerged.json");
    if let Some(mut u) = read_json_opt(&unmerged_path)? {
        if let Some(a) = u.as_array_mut() {
            let before = a.len();
            a.retain(|e| {
                !ids.contains(&ComponentId::new(
                    e["id"]["scope"].as_str().unwrap_or_default(),
                    e["id"]["name"].as_str().unwrap_or_default(),
                ))
            });
            if a.len() != before {
                txn.file(unmerged_path, serde_json::to_vec_pretty(&u)?);
            }
        }
    }

    // .bitmap: gone, or (track) kept as a new component
    if opts.track {
        for e in bitmap.entries.iter_mut().filter(|e| ids.contains(&e.id())) {
            if let Some(o) = e.value.as_object_mut() {
                let scope = o.get("scope").cloned().unwrap_or(Value::Null);
                o.insert("scope".into(), "".into());
                o.insert("version".into(), "".into());
                if scope.as_str().is_some_and(|s| !s.is_empty()) {
                    o.insert("defaultScope".into(), scope);
                }
                o.shift_remove("onLanesOnly");
                o.shift_remove("isAvailableOnCurrentLane");
            }
        }
    } else {
        bitmap.entries.retain(|e| !ids.contains(&e.id()));
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    if !opts.track {
        remove_root_aspects(ws, &ids)?;
    }

    // files and package links last: the workspace state is already consistent
    for p in &plan.remove {
        if !opts.keep_files && p.root_dir != "." {
            let dir = ws.root.join(&p.root_dir);
            if p.has_nested {
                let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
                let nested: Vec<String> = bitmap
                    .entries
                    .iter()
                    .map(|e| e.root_dir().to_string())
                    .filter(|d| d.starts_with(&format!("{}/", p.root_dir)))
                    .collect();
                for f in crate::workspace::files::component_files(&ignore, &p.root_dir, &nested)? {
                    if std::fs::remove_file(&f.abs).is_ok() {
                        report.files_deleted += 1;
                    }
                }
            } else if dir.is_dir() {
                report.files_deleted += count_files(&dir);
                std::fs::remove_dir_all(&dir)?;
                remove_empty_parents(&ws.root, &dir);
            }
        }
        // (the workspace root was never linked: a package of the same name in node_modules isn't its own)
        if !opts.track && p.root_dir != "." {
            unlink_component_package(ws, &p.package);
        }
        report.removed.push(p.id.clone());
    }
    Ok(report)
}

/// A component's package link gone from node_modules; the package of that name, when an install has it, linked
/// in its place (the dependency is the installed package again, as before the component was imported).
fn unlink_component_package(ws: &Workspace, package: &str) {
    let nm = ws.root.join("node_modules");
    crate::platform::remove_link(&nm.join(package));
    let _ = crate::install::relink_installed_package(&nm, package);
}

/// The removed components used as aspects at workspace.jsonc's root (`"<id>": {}` or `"<id>@<version>"`, what
/// `bit use` writes) dropped with them (legacy removes them from the workspace config).
fn remove_root_aspects(ws: &Workspace, ids: &BTreeSet<&ComponentId>) -> Result<()> {
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    let Ok(mut src) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(cfg) = crate::workspace::jsonc::parse(&src) else {
        return Ok(());
    };
    let keys: Vec<String> = cfg
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .filter(|k| {
            ids.iter()
                .any(|id| k.split('@').next() == Some(id.to_string().as_str()))
        })
        .cloned()
        .collect();
    if keys.is_empty() {
        return Ok(());
    }
    for k in &keys {
        src = crate::workspace::jsonc::remove_key(&src, &[k.as_str()])?.0;
    }
    std::fs::write(&path, src)?;
    Ok(())
}

fn count_files(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() && !p.is_symlink() {
                count_files(&p)
            } else {
                1
            }
        })
        .sum()
}

pub struct DeleteOptions {
    pub patterns: Vec<String>,
    /// delete on main too, when the lane is merged
    pub update_main: bool,
    /// on a lane: delete from this lane only
    pub lane: bool,
    /// only versions in this semver range (tags)
    pub range: Option<String>,
    /// only these snaps
    pub snaps: Vec<String>,
}

pub struct DeleteReport {
    pub deleted: Vec<ComponentId>,
    pub files_deleted: usize,
    /// dependents' packages pinned to main in workspace.jsonc (package, version)
    pub pinned: Vec<(String, String)>,
}

/// `bitx delete` (legacy deleteComps): marks components deleted (`teambit.component/remove` in .bitmap) so
/// the next snap/tag records it and export publishes it; their files and package links go (not for a range
/// or snaps). On a lane, deleted components that workspace components still depend on are pinned to their
/// main tag in the workspace policy, so install doesn't look for the lane snap on the registry.
pub fn delete(ws: &Workspace, opts: &DeleteOptions) -> Result<DeleteReport> {
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let mut ids: BTreeSet<ComponentId> = BTreeSet::new();
    for p in &opts.patterns {
        ids.extend(crate::deprecation::matching(ws, &bitmap.entries, p)?);
    }
    let new: Vec<String> = bitmap
        .entries
        .iter()
        .filter(|e| ids.contains(&e.id()) && (e.is_new() || e.version().is_empty()))
        .map(|e| e.id().to_string())
        .collect();
    if !new.is_empty() {
        bail!(
            "new components aren't deleted, they're removed: {BIT} remove {}",
            new.join(" ")
        );
    }
    let lane = match bitmap.lane_id().and_then(|l| LaneId::parse(&l)) {
        Some(l) => Lane::load(&repo, &l)?,
        None => None,
    };
    if let Some(lane) = &lane {
        if !opts.update_main && !opts.lane {
            bail!("on a lane, say which deletion you mean:\n  --lane         delete them from this lane only\n  --update-main  delete them from main once the lane is merged");
        }
        if !opts.update_main {
            if lane.is_new {
                bail!(
                    "lane {} isn't exported: remove the components instead ({BIT} remove)",
                    lane.id
                );
            }
            if opts.range.is_some() {
                bail!("--range isn't needed when deleting from a lane (unless --update-main)");
            }
            let off: Vec<String> = ids
                .iter()
                .filter(|id| !lane.components.contains_key(*id))
                .map(|id| id.to_string())
                .collect();
            if !off.is_empty() {
                bail!("not on lane {}: {} - {BIT} remove takes them out of the workspace; --update-main deletes them from main once the lane is merged", lane.id, off.join(", "));
            }
        }
    }
    if let Some(r) = &opts.range {
        if crate::install::range::Range::parse(r).is_none() {
            bail!("the range \"{r}\" is invalid");
        }
    }
    let partial = opts.range.is_some() || !opts.snaps.is_empty();

    // on a lane: dependents keep importing the deleted ones - pin those to their main tag
    let mut pinned = Vec::new();
    if lane.is_some() && !opts.update_main && !partial {
        let status = crate::status::status(ws)?;
        for id in &ids {
            let has_dependents = status
                .components
                .iter()
                .any(|c| !ids.contains(&c.id) && c.fs_component_deps.contains(id));
            let is_env = status.components.iter().any(|c| {
                c.issues
                    .env
                    .as_deref()
                    .map(|e| e.split('@').next() == Some(id.to_string().as_str()))
                    .unwrap_or(false)
            });
            if !has_dependents || is_env {
                continue;
            }
            let Some(m) = ModelComponent::load(&repo, id)? else {
                continue;
            };
            let latest = m.value["versions"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(t, _)| crate::semver::Semver::parse(t).map(|s| (s, t.clone())))
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, t)| t);
            if let Some(tag) = latest {
                pinned.push((
                    crate::deps::detect::component_package_name(id),
                    format!("^{tag}"),
                ));
            }
        }
        if !pinned.is_empty() {
            let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
            let mut src = std::fs::read_to_string(&path)?;
            let cfg = crate::workspace::jsonc::parse(&src)?;
            pinned.retain(|(pkg, _)| {
                cfg["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"]
                    .get(pkg)
                    .is_none()
            });
            for (pkg, ver) in &pinned {
                src = crate::workspace::jsonc::set_string(
                    &src,
                    &[
                        "teambit.dependencies/dependency-resolver",
                        "policy",
                        "dependencies",
                        pkg,
                    ],
                    ver,
                )?;
            }
            std::fs::write(&path, src)?;
        }
    }

    // the remove config: removed for all versions, or only a range / snaps
    let mut cfg = serde_json::Map::new();
    cfg.insert("removed".into(), (!partial).into());
    if opts.update_main {
        cfg.insert("removeOnMain".into(), true.into());
    }
    if let Some(r) = &opts.range {
        cfg.insert("range".into(), r.clone().into());
    }
    if !opts.snaps.is_empty() {
        cfg.insert("snaps".into(), json!(opts.snaps));
    }
    let mut dirs = Vec::new();
    for e in bitmap.entries.iter_mut().filter(|e| ids.contains(&e.id())) {
        dirs.push((
            e.root_dir().to_string(),
            crate::deps::detect::component_package_name(&e.id()),
        ));
        let o = e.value.as_object_mut().expect("entry");
        let config = o.entry("config").or_insert_with(|| json!({}));
        if let Some(c) = config.as_object_mut() {
            c.insert(
                "teambit.component/remove".into(),
                Value::Object(cfg.clone()),
            );
        }
    }
    ws.write_bitmap(&bitmap)?;
    let mut files_deleted = 0;
    if !partial {
        for (dir, pkg) in &dirs {
            if dir != "." {
                unlink_component_package(ws, pkg);
            }
            let abs = ws.root.join(dir);
            if dir != "." && abs.is_dir() {
                files_deleted += count_files(&abs);
                std::fs::remove_dir_all(&abs)?;
                remove_empty_parents(&ws.root, &abs);
            }
        }
    }
    Ok(DeleteReport {
        deleted: ids.into_iter().collect(),
        files_deleted,
        pinned,
    })
}

pub struct RecoverReport {
    /// files written back from the local scope, delete marker dropped
    pub restored: Vec<ComponentId>,
    /// still tracked: `removed: false` written (the head was the deleted one)
    pub undeleted: Vec<ComponentId>,
    /// to import (not in the local scope, or not in the workspace)
    pub to_import: Vec<String>,
    /// weren't deleted
    pub not_deleted: Vec<ComponentId>,
}

/// `bitx recover <pattern>` (legacy recover): undoes `delete`, from what the local scope knows.
pub fn recover(ws: &Workspace, pattern: &str) -> Result<RecoverReport> {
    recover_with(ws, None, pattern)
}

/// `bitx recover <pattern>` (legacy recover): undoes `delete`. With a remote, whether a tracked component is deleted
/// is its scope's answer, as `bitx import` would fetch it (legacy reads the head remotely): a fresh clone's local
/// scope may not have the head that records the deletion. A recovery sits on the deleted head - the next tag goes on
/// top of it, as legacy's import of a deleted component puts it there - not on the last version before it, which
/// the scope has a newer version than (every later tag would fail on it).
pub fn recover_with(
    ws: &Workspace,
    remote: Option<&crate::remote::Remote>,
    pattern: &str,
) -> Result<RecoverReport> {
    let mut bitmap = ws.bitmap()?;
    let mut repo = Repository::open(&ws.scope_path)?;
    let mut report = RecoverReport {
        restored: vec![],
        undeleted: vec![],
        to_import: vec![],
        not_deleted: vec![],
    };
    let wild = pattern.contains('*');
    let mut targets: Vec<ComponentId> = Vec::new();
    for e in &bitmap.entries {
        let id = e.id();
        let hit = if wild {
            crate::models::matches_pattern(&id, pattern)
        } else {
            id.to_string() == pattern || id.name == pattern
        };
        if hit {
            targets.push(id);
        }
    }
    // a pattern also matches deletions tagged or snapped here but not exported (legacy getRemovedStaged): they left
    // .bitmap with the snap, and come back by an import of their head
    if wild {
        let lane = bitmap
            .lane_id()
            .and_then(|l| crate::heads::LaneId::parse(&l))
            .and_then(|l| crate::heads::Lane::load(&repo, &l).ok().flatten());
        let refs = crate::heads::RemoteRefs::new(&repo);
        for item in repo.read_index()?.components {
            let id = ComponentId::new(item.scope.as_deref().unwrap_or_default(), &item.name);
            if targets.contains(&id)
                || id.scope.is_empty()
                || !crate::models::matches_pattern(&id, pattern)
            {
                continue;
            }
            let Some(model) = ModelComponent::load(&repo, &id)? else {
                continue;
            };
            let (head, remote) = match &lane {
                Some(l) => (l.head_of(&id).cloned(), refs.get(&l.id, &id)?),
                None => (
                    model.head(),
                    refs.get(
                        &crate::heads::LaneId {
                            scope: id.scope.clone(),
                            name: crate::heads::DEFAULT_LANE.into(),
                        },
                        &id,
                    )?,
                ),
            };
            if let Some(h) = head
                .filter(|h| remote.as_ref() != Some(h) && crate::import::head_is_deleted(&repo, h))
            {
                let _ = h;
                report.to_import.push(id.to_string());
            }
        }
    }
    if targets.is_empty() {
        if wild && !report.to_import.is_empty() {
            return Ok(report);
        }
        if wild {
            bail!("no workspace component matches \"{pattern}\"");
        }
        // not in the workspace: import it (legacy imports a deleted component back)
        report.to_import.push(pattern.to_string());
        return Ok(report);
    }
    let bitmap_lane = bitmap
        .lane_id()
        .and_then(|l| crate::heads::LaneId::parse(&l));
    // the scope's heads of the tracked targets (on main: a lane's heads come with the lane): fetched first, the local scope's view may be behind (a fresh clone, a deletion released since).
    // Unreachable, the local scope answers - and that's said
    if let Some(remote) = remote.filter(|_| bitmap_lane.is_none()) {
        let ask: Vec<String> = bitmap
            .entries
            .iter()
            // (exported ones, and manifest mode's new packages: one added back after its deletion was released)
            .filter(|e| {
                targets.contains(&e.id())
                    && !e.id().scope.is_empty()
                    && (!e.is_new() || ws.is_manifest_mode())
            })
            .map(|e| e.id().to_string())
            .collect();
        if !ask.is_empty() {
            let opts = crate::import::ImportOptions {
                objects_only: true,
                missing: Some(Default::default()),
                ..Default::default()
            };
            if let Err(err) = crate::import::import(ws, remote, &ask, &opts) {
                eprintln!(" ⚠ couldn't ask the remote whether {} {} deleted ({err:#}): the local scope answers", ask.join(", "), if ask.len() == 1 { "is" } else { "are" });
            }
            repo = Repository::open(&ws.scope_path)?;
        }
    }
    for id in targets {
        let e = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == id)
            .expect("target");
        let model = ModelComponent::load(&repo, &id)?;
        // the head: on a lane, the lane's
        let lane_head = bitmap_lane
            .as_ref()
            .and_then(|l| crate::heads::Lane::load(&repo, l).ok().flatten())
            .and_then(|l| l.head_of(&id).cloned());
        let on_lane = lane_head.is_some();
        let head = lane_head.or_else(|| {
            model
                .as_ref()
                .and_then(|m| m.head().or_else(|| m.latest_tag().map(|(_, h)| h)))
        });
        let head_cfg = head
            .as_ref()
            .and_then(|h| crate::models::Version::load(&repo, h).ok().flatten())
            .and_then(|v| {
                v.value["extensions"].as_array().and_then(|a| {
                    a.iter()
                        .find(|x| {
                            crate::models::ext_id(x).as_deref() == Some("teambit.component/remove")
                        })
                        .map(|x| x["config"].clone())
                })
            })
            .unwrap_or(Value::Null);
        let head_deleted = head_cfg["removed"] == true
            || head_cfg["range"].is_string()
            || head_cfg["snaps"].is_array();
        // marked recovered (`removed: false`), the entry onto the deleted head on main: the recovery's tag is the
        // next version after it
        let mark_recovered = |e: &mut crate::workspace::BitMapEntry| {
            let o = e.value.as_object_mut().expect("entry");
            if let (false, Some(h), Some(m), true) = (
                on_lane,
                head.as_ref(),
                model.as_ref(),
                head_cfg["removed"] == true,
            ) {
                o.insert("version".into(), m.display_version(h).into());
                o.insert("scope".into(), id.scope.clone().into());
                o.shift_remove("defaultScope");
                o.shift_remove("nextVersion");
            }
            let config = o.entry("config").or_insert_with(|| json!({}));
            if let Some(c) = config.as_object_mut() {
                c.insert(
                    "teambit.component/remove".into(),
                    json!({ "removed": false }),
                );
            }
        };
        // a local deletion marker (`bitx delete`); a recovery already marked (`removed: false`) is checked again
        // below, not undone
        let marked = e.value["config"]["teambit.component/remove"].is_object()
            && e.value["config"]["teambit.component/remove"]["removed"] != false;
        if marked {
            let stored = model
                .as_ref()
                .and_then(|m| m.resolve(e.version()))
                .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten());
            if let Some(o) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) {
                o.shift_remove("teambit.component/remove");
                if o.is_empty() {
                    e.value.as_object_mut().map(|x| x.shift_remove("config"));
                }
            }
            match stored {
                Some(v) if v.files().iter().all(|f| repo.has(&f.hash)) => {
                    let dir = e.root_dir().to_string();
                    if !ws.root.join(&dir).is_dir() {
                        crate::import::write_files(ws, &repo, &v, &dir)?;
                    }
                    // the deletion was released meanwhile (its scope's head records it): recovered from there
                    if head_deleted {
                        mark_recovered(e);
                        report.undeleted.push(id);
                    } else {
                        report.restored.push(id);
                    }
                }
                _ => report.to_import.push(id.to_string()),
            }
            continue;
        }
        // tracked without a local marker: deleted in its head (removed / range / snaps)
        if head_deleted {
            mark_recovered(e);
            report.undeleted.push(id);
        } else {
            report.not_deleted.push(id);
        }
    }
    ws.write_bitmap(&bitmap)?;
    Ok(report)
}

/// Manifest mode: the package.json of a package written back by `recover` (the import wrote its component files;
/// a package.json isn't one of them), made from what its Version records: the package name, its tag as the version,
/// the manifest fields a tag carries into `teambit.pkg/pkg`'s `packageJson` (paths as recorded - a package whose
/// own build has a tsconfig `outDir` recorded them in the env's layout), `private`, and its dependencies with the
/// ranges its dependency policy recorded (else the version it resolved). Nothing when there's one already, or out of manifest
/// mode. Returns what the Version doesn't record, for the command to say.
pub fn write_package_json_from_scope(ws: &Workspace, id: &str, dir: &str) -> Result<Vec<String>> {
    let path = ws.root.join(dir).join("package.json");
    if !ws.is_manifest_mode() || path.exists() {
        return Ok(Vec::new());
    }
    let cid = ComponentId::parse_scoped(id).0;
    let repo = Repository::open(&ws.scope_path)?;
    let Some(model) = ModelComponent::load(&repo, &cid)? else {
        return Ok(Vec::new());
    };
    let version = ws
        .bitmap()?
        .entries
        .iter()
        .find(|e| e.id() == cid)
        .map(|e| e.version().to_string())
        .unwrap_or_default();
    let Some(v) = model
        .resolve(&version)
        .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten())
    else {
        return Ok(Vec::new());
    };
    let ext = |aspect: &str| {
        v.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| crate::models::ext_id(e).as_deref() == Some(aspect))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let pkg = ext("teambit.pkg/pkg");
    let dr = ext("teambit.dependencies/dependency-resolver");
    let recorded = pkg["config"]["packageJson"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let name = recorded
        .get("name")
        .and_then(|n| n.as_str())
        .map(String::from)
        .or_else(|| dr["data"]["packageName"].as_str().map(String::from))
        .unwrap_or_else(|| crate::deps::detect::default_package_name(&cid));
    let mut pj = serde_json::Map::new();
    pj.insert("name".into(), name.into());
    // the version bit.lock records for it: the head that recorded its deletion (the recovery sits there), else the
    // version its files come from
    let head = model
        .head()
        .or_else(|| model.latest_tag().map(|(_, h)| h))
        .filter(|h| crate::import::head_is_deleted(&repo, h))
        .map(|h| model.display_version(&h));
    let recorded_version = head
        .filter(|v| crate::semver::Semver::parse(v).is_some())
        .unwrap_or_else(|| version.clone());
    if crate::semver::Semver::parse(&recorded_version).is_some() {
        pj.insert("version".into(), recorded_version.into());
    }
    if pkg["config"]["avoidPublishToNPM"] == true {
        pj.insert("private".into(), true.into());
    }
    for (k, val) in recorded.iter().filter(|(k, _)| k.as_str() != "name") {
        pj.insert(k.clone(), val.clone());
    }
    let mut notes = Vec::new();
    // (a source file is no package's `main`: the recorded one, else said)
    if !pj.contains_key("main") {
        match v.main_file() {
            Some(m) if !is_source_file(m) => {
                pj.insert("main".into(), m.into());
            }
            Some(m) => notes.push(format!(
                "\"main\" (none recorded; its main file is the source {m})"
            )),
            None => notes.push("\"main\" (none recorded)".into()),
        }
    }
    // paths a tag recorded in the env's layout: the package's own build (a tsconfig `outDir`) had them elsewhere
    let path_fields = [
        "main", "module", "types", "typings", "exports", "imports", "bin", "browser", "files",
    ];
    let in_dist = |v: &Value| -> bool {
        fn any(v: &Value, f: &dyn Fn(&str) -> bool) -> bool {
            match v {
                Value::String(s) => f(s),
                Value::Array(a) => a.iter().any(|x| any(x, f)),
                Value::Object(m) => m.values().any(|x| any(x, f)),
                _ => false,
            }
        }
        any(v, &|s| s.trim_start_matches("./").starts_with("dist/"))
    };
    let out_dir = std::fs::read_to_string(ws.root.join(dir).join("tsconfig.json"))
        .ok()
        .and_then(|t| crate::workspace::jsonc::parse(&t).ok())
        .is_some_and(|t| t["compilerOptions"]["outDir"].is_string());
    let recorded_dist: Vec<&str> = path_fields
        .iter()
        .copied()
        .filter(|f| recorded.get(*f).is_some_and(in_dist))
        .collect();
    if out_dir || !recorded_dist.is_empty() {
        let which = if recorded_dist.is_empty() {
            "its path fields".to_string()
        } else {
            recorded_dist.join(", ")
        };
        notes.push(format!("{which} as the env's build layout records them (dist/...) - its own build (tsconfig outDir) may put them elsewhere"));
    }
    // its env, as its package.json named it (`bit.env`; the version pinned in workspace.jsonc)
    if let Some(env) = ext("teambit.envs/envs")["config"]["env"]
        .as_str()
        .filter(|e| !e.is_empty())
    {
        pj.insert(
            "bit".into(),
            json!({ "env": env.split('@').next().unwrap_or(env) }),
        );
    }
    let mut resolved_only = Vec::new();
    // the ranges its package.json declared: the dependency policy the Version records (`source: config`)
    let declared = |name: &str, lifecycle: &str| -> Option<String> {
        dr["data"]["policy"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| {
                p["dependencyId"] == name
                    && p["lifecycleType"] == lifecycle
                    && p["source"] == "config"
            })
            .and_then(|p| p["value"]["version"].as_str().map(String::from))
    };
    for (field, lifecycle) in [
        ("dependencies", "runtime"),
        ("devDependencies", "dev"),
        ("peerDependencies", "peer"),
    ] {
        let mut deps = serde_json::Map::new();
        for p in dr["data"]["policy"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["lifecycleType"] == lifecycle && p["source"] == "config")
        {
            if let (Some(name), Some(range)) =
                (p["dependencyId"].as_str(), p["value"]["version"].as_str())
            {
                deps.insert(name.to_string(), range.into());
            }
        }
        for d in dr["data"]["dependencies"].as_array().into_iter().flatten() {
            // (the env and what it brings are the env's, not the package's own)
            if d["lifecycle"] != lifecycle
                || d["isExtension"] == true
                || d["source"].as_str().is_some_and(|s| s.starts_with("env"))
            {
                continue;
            }
            let Some(name) = d["packageName"]
                .as_str()
                .or_else(|| d["id"].as_str().filter(|_| d["__type"] == "package"))
            else {
                continue;
            };
            if deps.contains_key(name) {
                continue;
            }
            let range = match declared(name, lifecycle).or_else(|| {
                d["versionRange"]
                    .as_str()
                    .filter(|r| !r.is_empty() && *r != "+")
                    .map(String::from)
            }) {
                Some(r) => r,
                None => {
                    resolved_only.push(name.to_string());
                    d["version"].as_str().unwrap_or("*").to_string()
                }
            };
            deps.insert(name.to_string(), range.into());
        }
        if !deps.is_empty() {
            pj.insert(field.into(), Value::Object(deps));
        }
    }
    std::fs::create_dir_all(path.parent().expect("dir"))?;
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&Value::Object(pj))? + "\n",
    )?;
    let mut missing = vec!["scripts and other fields a tag doesn't carry".to_string()];
    missing.extend(notes);
    if !resolved_only.is_empty() {
        missing.push(format!(
            "the version ranges of {} (their resolved versions written)",
            resolved_only.join(", ")
        ));
    }
    Ok(missing)
}

/// Manifest mode: where `recover` writes back a component that isn't in the workspace (without `--path`): the path
/// bit.lock's record of its released deletion keeps, else `<dir>/<name>` under the first `dir/*` glob the
/// package manager's workspace declares (pnpm-workspace.yaml, package.json workspaces) - when free. None: the
/// workspace's defaultDirectory.
pub fn recover_dir(ws: &Workspace, id: &str) -> Option<String> {
    if !ws.is_manifest_mode() {
        return None;
    }
    let cid = ComponentId::parse_scoped(id).0;
    let recorded = ws
        .bitmap()
        .ok()?
        .released_deletions
        .iter()
        .find(|(_, r)| {
            r["id"]
                .as_str()
                .is_some_and(|i| ComponentId::parse_scoped(i).0 == cid)
        })
        .map(|(p, _)| p.clone());
    let leaf = cid.name.rsplit('/').next().unwrap_or(&cid.name).to_string();
    let globbed = || {
        crate::workspace::manifest::new_component_dir(
            &ws.root,
            ws.config().ok().flatten().as_ref(),
            &leaf,
        )
    };
    recorded
        .filter(|d| check_recover_path(ws, d).is_ok())
        .or_else(|| globbed().filter(|d| check_recover_path(ws, d).is_ok()))
}

/// A source file (TypeScript, JSX): not what a package.json's `main` names.
fn is_source_file(f: &str) -> bool {
    [".ts", ".tsx", ".mts", ".cts", ".jsx"]
        .iter()
        .any(|x| f.ends_with(x))
        && !f.ends_with(".d.ts")
}

/// `recover --path <dir>`: a relative directory inside the workspace (no `..`), empty or missing, that no tracked
/// component is in, or contains.
pub fn check_recover_path(ws: &Workspace, dir: &str) -> Result<()> {
    let p = std::path::Path::new(dir);
    if p.is_absolute()
        || dir.starts_with('/')
        || dir.starts_with('\\')
        || p.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        bail!("--path \"{dir}\" must be a directory inside the workspace, relative to its root (no \"..\")");
    }
    let rel = p
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if rel.is_empty() {
        bail!("--path \"{dir}\" is the workspace's root: name a directory for the component");
    }
    let abs = ws.root.join(&rel);
    if abs.exists()
        && !(abs.is_dir() && std::fs::read_dir(&abs).is_ok_and(|mut e| e.next().is_none()))
    {
        bail!("--path \"{rel}\" isn't empty: recover writes the component into an empty or new directory");
    }
    let inside = |a: &str, b: &str| a == b || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
    if let Some(e) = ws.bitmap()?.entries.iter().find(|e| {
        let d = e.root_dir();
        d == "." || d.is_empty() || inside(&rel, d) || inside(d, &rel)
    }) {
        bail!(
            "--path \"{rel}\" is in the directory of {} ({}): pick a directory no component uses",
            e.id(),
            e.root_dir()
        );
    }
    Ok(())
}

/// The last version before a component's deletion on main: its head when that isn't a deletion, else the newest
/// first-parent ancestor that isn't - fetched from its scope first (a fresh clone has none of it). A deletion's
/// Version doesn't keep every file, so a recovery writes this one's files back, then sits on the deleted head.
pub fn last_version_before_deletion(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    id: &str,
) -> Option<String> {
    let opts = crate::import::ImportOptions {
        objects_only: true,
        missing: Some(Default::default()),
        ..Default::default()
    };
    if let Err(e) = crate::import::import(ws, remote, &[id.to_string()], &opts) {
        crate::progress::log(&format!("recover: fetching {id}: {e:#}"));
    }
    let repo = Repository::open(&ws.scope_path).ok()?;
    let cid = ComponentId::parse_scoped(id).0;
    let model = ModelComponent::load(&repo, &cid).ok().flatten()?;
    let graph = crate::heads::VersionGraph::load(&repo, &cid).ok()?;
    let mut h = model
        .head()
        .or_else(|| model.latest_tag().map(|(_, h)| h))?;
    for _ in 0..1000 {
        if !crate::import::head_is_deleted(&repo, &h) {
            return model.tag_of(&h);
        }
        h = graph.parents_of(&h).ok()?.into_iter().next()?;
    }
    None
}

/// The directory a removed component leaves empty: its parent, when nothing else is in it (legacy - one level).
fn remove_empty_parents(root: &std::path::Path, dir: &std::path::Path) {
    if let Some(d) = dir.parent() {
        if d != root
            && d.starts_with(root)
            && std::fs::read_dir(d).is_ok_and(|mut e| e.next().is_none())
        {
            let _ = std::fs::remove_dir(d);
        }
    }
}
