//! `bitx rename <current> <new-name>` (legacy scopes/component/renaming): a new component in place
//! (.bitmap renamed, files refactored); an exported one becomes a new component (renamedFrom recorded) and
//! the original is deleted - or deprecated, pointing at the new one. Optionally the workspace's imports of
//! it are refactored to the new package. Nothing is overwritten: a rename that would (a file renamed onto another,
//! a destination that isn't free) is refused before anything changes - see [`destination_problems`].

use anyhow::{bail, Result};
use crate::program::BIT;
use serde_json::{json, Map, Value};

use crate::error::{conflict, invalid_input, not_found, precondition_failed};

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent};
use crate::repo::Repository;
use crate::workspace::files::{component_files, WorkspaceIgnore};
use crate::workspace::Workspace;

pub struct RenameOptions {
    pub scope: Option<String>,
    /// replace the old package name in every workspace component's code
    pub refactor: bool,
    /// keep file names and identifiers as they are
    pub preserve: bool,
    /// deprecate the original (pointing at the new one) instead of deleting it
    pub deprecate: bool,
    /// where the component goes: the new component of an exported one, or the directory a new one moves to (also with
    /// `preserve`, which otherwise keeps the directory)
    pub path: Option<String>,
    /// report what would change (files renamed, the directory) and change nothing
    pub dry_run: bool,
}

pub struct RenameReport {
    pub source: ComponentId,
    pub target: ComponentId,
    /// exported: a new component was created and the original deleted / deprecated
    pub exported: bool,
    /// nothing was changed: what a rename would do
    pub dry_run: bool,
    /// the component's directory before the rename
    pub source_dir: String,
    pub target_dir: String,
    /// the package names before and after (what `refactor` replaces)
    pub source_pkg: String,
    pub target_pkg: String,
    pub files_renamed: Vec<(String, String)>,
    pub files_changed: usize,
    pub refactored: Vec<ComponentId>,
    pub env_users: Vec<ComponentId>,
    pub workspace_config: bool,
    /// files in the old directory that aren't the component's (untracked, ignored), removed with it by a move
    pub untracked_removed: Vec<String>,
    /// every file of the component where it goes (workspace-relative)
    pub planned_files: Vec<String>,
    /// what didn't go as planned, though the rename did (the old directory kept)
    pub warnings: Vec<String>,
}

pub fn rename(ws: &Workspace, source: &str, new_name: &str, opts: &RenameOptions) -> Result<RenameReport> {
    rename_in(ws, source, new_name, opts, &Plan::default())
}

/// What a rename that's part of several (`scope rename`, `scope rename-owner`) knows of the others.
#[derive(Default)]
struct Plan<'a> {
    /// the workspace's status before any of them (computed once for all)
    status: Option<&'a crate::status::StatusReport>,
    /// where the others go: a destination inside one of them is fine (namespaces under a `{scope}/{name}` layout)
    nest_ok: Vec<String>,
    /// the ones renamed already (source, target)
    renamed: Vec<(ComponentId, ComponentId)>,
}

/// Where a component goes. A new component: rewritten in place at the new component's path, like legacy's
/// renameMultiple - --path, else defaultDirectory (`components/{name}` when the workspace sets none); --preserve keeps
/// the directory unless --path moves it. An exported one: a new component at --path, else defaultDirectory.
fn destination_for(ws: &Workspace, entry: &crate::workspace::BitMapEntry, is_new: bool, target: &ComponentId, opts: &RenameOptions) -> Result<String> {
    let default_dir = |fallback: &str| -> Result<String> {
        Ok(ws.config()?.and_then(|c| c["teambit.workspace/workspace"]["defaultDirectory"].as_str().map(String::from)).unwrap_or_else(|| fallback.into()))
    };
    Ok(match (&opts.path, is_new) {
        (Some(p), _) => normalize_dir(p),
        (None, true) if opts.preserve => entry.root_dir().to_string(),
        (None, true) => crate::import::component_dir(&default_dir("components/{name}")?, target),
        (None, false) => crate::import::component_dir(&default_dir("{scope}/{name}")?, target),
    })
}

fn rename_in(ws: &Workspace, source: &str, new_name: &str, opts: &RenameOptions, plan: &Plan) -> Result<RenameReport> {
    if new_name.contains('.') {
        return Err(invalid_input(format!("\"{new_name}\" includes a dot: give the name only (no scope) - --scope sets the scope")));
    }
    if new_name.is_empty() || new_name.starts_with('/') || new_name.ends_with('/') || !new_name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '/')) {
        return Err(invalid_input(format!("\"{new_name}\" isn't a valid component name (lowercase letters, digits, - _ and / for namespaces)")));
    }
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let entry = crate::show::find_entry(ws, &bitmap.entries, source).ok_or_else(|| not_found(format!("no workspace component matches \"{source}\"")))?.clone();
    let source_id = entry.id();
    let is_new = entry.is_new() || entry.version().is_empty();
    // snapped/tagged but not exported: legacy refuses (the local versions would be lost)
    if !is_new && crate::export::staged(&repo, &bitmap, None)?.iter().any(|s| s.id == source_id) {
        return Err(precondition_failed(format!("{source_id} has snaps or tags that aren't exported: export them first, or {BIT} reset {source_id}")));
    }
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let source_scope = if source_id.scope.is_empty() { entry.value["defaultScope"].as_str().map(String::from).unwrap_or(ws_default.clone()) } else { source_id.scope.clone() };
    let target_scope = opts.scope.clone().unwrap_or(source_scope);
    let target = ComponentId::new(&target_scope, new_name);
    if bitmap.entries.iter().any(|e| e.id().name == new_name && (e.id().scope == target_scope || e.id().scope.is_empty())) {
        return Err(conflict(format!("there's already a workspace component named {new_name}")));
    }
    // package names as legacy names them: a variant's pkg packageJson.name template, else the default; the
    // source's recorded one first
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let recorded_pkg = ModelComponent::load(&repo, &source_id)?
        .and_then(|m| m.resolve(entry.version()))
        .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten())
        .and_then(|v| v.value["extensions"].as_array().and_then(|a| a.iter().find(|e| ext_id(e).as_deref() == Some(crate::deps::core_aspects::DEP_RESOLVER_ASPECT)).and_then(|e| e["data"]["packageName"].as_str().map(String::from))));
    let source_id_for_pkg = ComponentId::new(&source_scope_for_pkg(&source_id, &entry, &ws_default), &source_id.name);
    let source_pkg = recorded_pkg.unwrap_or_else(|| package_name_for(&ws_config, &source_id_for_pkg, entry.root_dir()));
    let dest = destination_for(ws, &entry, is_new, &target, opts)?;
    let target_dir_guess = opts.path.clone().unwrap_or_else(|| entry.root_dir().to_string());
    let target_pkg = package_name_for(&ws_config, &target, &target_dir_guess);

    // the component's files, refactored (identifiers and file names) unless --preserve
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
    let files = component_files(&ignore, entry.root_dir(), &nested)?;
    // legacy replaces by the names' last segment (ui/code-compare → code-compare)
    let old_leaf = source_id.name.rsplit('/').next().unwrap_or(&source_id.name).to_string();
    let new_leaf = new_name.rsplit('/').next().unwrap_or(new_name).to_string();
    let replacements = if opts.preserve { vec![] } else { identifier_replacements(&old_leaf, &new_leaf) };
    let mut out_files: Vec<(String, String, Vec<u8>)> = Vec::new(); // (old rel, new rel, content)
    let mut files_changed = 0;
    for f in &files {
        let content = std::fs::read(&f.abs)?;
        let new_rel = if opts.preserve { f.relative_path.clone() } else { f.relative_path.replacen(&old_leaf, &new_leaf, 1) };
        let new_content = match std::str::from_utf8(&content) {
            Ok(text) if !content.contains(&0) => {
                let replaced = replace_all(text, &replacements);
                if replaced != text {
                    files_changed += 1;
                }
                replaced.into_bytes()
            }
            _ => content,
        };
        out_files.push((f.relative_path.clone(), new_rel, new_content));
    }
    let files_renamed: Vec<(String, String)> = out_files.iter().filter(|(a, b, _)| a != b).map(|(a, b, _)| (a.clone(), b.clone())).collect();
    let main_file = files_renamed.iter().find(|(a, _)| a == entry.main_file()).map(|(_, b)| b.clone()).unwrap_or_else(|| entry.main_file().to_string());

    // components using it as their env follow it to the new id
    // (part of several renames: the status from before all of them, its ids followed to the ones renamed since)
    let owned_status;
    let status = match plan.status {
        Some(s) => s,
        None => {
            owned_status = crate::status::status(ws)?;
            &owned_status
        }
    };
    let env_users: Vec<ComponentId> = status
        .components
        .iter()
        .filter(|c| c.id != source_id && c.issues.env.as_deref().is_some_and(|e| e.split('@').next() == Some(source_id.to_string().as_str())))
        .map(|c| plan.renamed.iter().find(|(s, _)| *s == c.id).map(|(_, t)| t.clone()).unwrap_or_else(|| c.id.clone()))
        .collect();

    let mut report = RenameReport {
        source: source_id.clone(),
        target: target.clone(),
        exported: !is_new,
        dry_run: opts.dry_run,
        source_dir: entry.root_dir().to_string(),
        target_dir: dest.clone(),
        source_pkg: source_pkg.clone(),
        target_pkg: target_pkg.clone(),
        files_renamed,
        files_changed,
        refactored: vec![],
        env_users: env_users.clone(),
        workspace_config: false,
        untracked_removed: vec![],
        planned_files: vec![],
        warnings: vec![],
    };

    // no file is overwritten: a destination that isn't free, or a file renamed onto another, refuses the whole rename
    // before anything changes (legacy has no such check: its refactorFilenames silently overwrites). (A move still
    // removes the old directory with what's left in it, untracked files included, as legacy does - listed in the
    // report.)
    // (the other components' directories, not a deleted one's. A tracked component whose directory is missing from
    // disk still owns it: a checkout would write it back there)
    let others: Vec<String> = bitmap.entries.iter().filter(|e| e.id() != source_id && !e.is_soft_removed()).map(|e| e.root_dir().to_string()).collect();
    let moves: Vec<(String, String)> = out_files.iter().map(|(a, b, _)| (a.clone(), b.clone())).collect();
    let (problems, file_collision) = destination_problems(&ws.root, entry.root_dir(), &dest, is_new, &others, &plan.nest_ok, &moves);
    if !problems.is_empty() {
        // (--preserve renames no file: a file collision is never one of its)
        let hint = if file_collision {
            "choose another name, or rename with --preserve to keep the file names (with --path <dir> it still moves the directory)"
        } else {
            "choose another directory with --path"
        };
        let changed = if plan.renamed.is_empty() {
            "nothing was changed".to_string()
        } else {
            format!("this one was not changed; renamed already: {}", plan.renamed.iter().map(|(s, _)| s.to_string()).collect::<Vec<_>>().join(", "))
        };
        bail!(
            "refusing to rename {source_id} to {target}, it would overwrite or nest into existing files ({changed}):\n{}\n{hint}",
            problems.iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n")
        );
    }
    // what a move's removal of the old directory takes along: the files left in it that aren't the component's
    let removes_old_dir = dest != entry.root_dir() && nested.is_empty() && (is_new || !opts.deprecate);
    if removes_old_dir {
        let tracked: std::collections::HashSet<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
        report.untracked_removed = files_under(&ws.root.join(entry.root_dir())).into_iter().filter(|f| !tracked.contains(f.as_str())).collect();
    }
    report.planned_files = out_files.iter().map(|(_, b, _)| format!("{dest}/{b}")).collect();
    if opts.dry_run {
        return Ok(report);
    }

    if is_new {
        // in place: the files rewritten, the .bitmap entry renamed; moved to `dest` when that's another directory
        let new_root = dest.clone();
        for (old_rel, new_rel, content) in &out_files {
            let old_abs = ws.root.join(entry.root_dir()).join(old_rel);
            let new_abs = ws.root.join(&new_root).join(new_rel);
            if let Some(parent) = new_abs.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&new_abs, content)?;
            if old_abs != new_abs {
                std::fs::remove_file(&old_abs)?;
            }
        }
        // the directories the files left, if nothing else is in them
        for (old_rel, new_rel, _) in &out_files {
            if entry.root_dir() != new_root || old_rel != new_rel {
                if let Some(parent) = ws.root.join(entry.root_dir()).join(old_rel).parent() {
                    prune_empty_dirs(&ws.root, parent);
                }
            }
        }
        if new_root != entry.root_dir() {
            // what's left of the old directory (empty dirs, ignored files) goes with it - unless another
            // component lives inside it
            if nested.is_empty() {
                remove_old_dir(&ws.root, entry.root_dir(), &new_root, &mut report.warnings);
            }
            report.target_dir = new_root.clone();
        }
        let e = bitmap.entries.iter_mut().find(|e| e.id() == source_id).expect("entry");
        e.key = new_name.to_string();
        if let Some(o) = e.value.as_object_mut() {
            o.insert("name".into(), new_name.into());
            o.insert("mainFile".into(), main_file.clone().into());
            o.insert("rootDir".into(), new_root.clone().into());
            // the entry keeps its scope (an entry doesn't fall back to the workspace's default)
            o.insert("defaultScope".into(), target_scope.clone().into());
        }
        crate::platform::remove_link(&ws.root.join("node_modules").join(&source_pkg));
    } else {
        // exported: a new component next to it (renamedFrom), the original deleted or deprecated
        let dir = dest.clone();
        for (_, new_rel, content) in &out_files {
            let abs = ws.root.join(&dir).join(new_rel);
            if let Some(parent) = abs.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(abs, content)?;
        }
        // the original's configuration, except what's bound to its name (pkg) or a previous rename
        let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, ws.config()?.as_ref());
        let model = ModelComponent::load(&repo, &source_id)?;
        let built = crate::show::build_from_workspace(&ctx, &ignore, &root_dirs, &entry, Some(&repo), model.as_ref())?;
        let mut config = Map::new();
        // legacy's order (the merged aspect list): component-specific configs first, then the others,
        // empty ones included; then aspects every component gets on load (workspace-root)
        let exts: Vec<&Value> = built.value["extensions"].as_array().into_iter().flatten().collect();
        let (specific, rest): (Vec<&Value>, Vec<&Value>) = exts.into_iter().partition(|e| e["config"]["__specific"] == true);
        let root_components = ws.config()?.is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true);
        let workspace_root = json!({ "name": "teambit.workspace/workspace-root", "config": {} });
        let loaded: Vec<&Value> = if root_components { vec![&workspace_root] } else { vec![] };
        for e in specific.into_iter().chain(rest).chain(loaded) {
            let Some(id) = ext_id(e) else { continue };
            if id == "teambit.pkg/pkg" || id == "teambit.component/renaming" || !e["config"].is_object() {
                continue;
            }
            let full = match e["extensionId"]["version"].as_str().filter(|v| !v.is_empty()) {
                Some(v) => format!("{id}@{v}"),
                None => id,
            };
            let mut cfg = e["config"].clone();
            if let Some(o) = cfg.as_object_mut() {
                o.remove("__specific");
            }
            config.insert(full, cfg);
        }
        config.insert("teambit.component/renaming".into(), json!({ "renamedFrom": { "scope": source_id.scope, "name": source_id.name, "version": entry.version() } }));
        let mut value = Map::new();
        value.insert("name".into(), new_name.into());
        value.insert("scope".into(), "".into());
        value.insert("version".into(), "".into());
        // legacy's tracker always writes it (also when it's the workspace default)
        value.insert("defaultScope".into(), target_scope.clone().into());
        value.insert("mainFile".into(), main_file.clone().into());
        value.insert("rootDir".into(), dir.clone().into());
        value.insert("config".into(), Value::Object(config));
        bitmap.entries.push(crate::workspace::BitMapEntry { key: new_name.to_string(), value: Value::Object(value) });
        // the original
        let src = bitmap.entries.iter_mut().find(|e| e.id() == source_id).expect("entry");
        let o = src.value.as_object_mut().expect("entry");
        let cfg = o.entry("config").or_insert_with(|| json!({}));
        if let Some(c) = cfg.as_object_mut() {
            if opts.deprecate {
                let mut new_id = Map::new();
                new_id.insert("name".into(), target.name.clone().into());
                new_id.insert("scope".into(), target.scope.clone().into());
                c.insert("teambit.component/deprecation".into(), json!({ "deprecate": true, "newId": Value::Object(new_id) }));
            } else {
                c.insert("teambit.component/remove".into(), json!({ "removed": true, "removeOnMain": true }));
            }
        }
        if !opts.deprecate {
            crate::platform::remove_link(&ws.root.join("node_modules").join(&source_pkg));
            if nested.is_empty() {
                remove_old_dir(&ws.root, entry.root_dir(), &dir, &mut report.warnings);
            } else {
                // another component lives inside it: only the original's own files go
                for f in &files {
                    let _ = std::fs::remove_file(&f.abs);
                }
                for f in &files {
                    if let Some(parent) = f.abs.parent() {
                        prune_empty_dirs(&ws.root, parent);
                    }
                }
            }
        }
        report.target_dir = dir;
    }
    // env users: the new id (a workspace component: no version)
    for e in bitmap.entries.iter_mut().filter(|e| env_users.contains(&e.id())) {
        let Some(config) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) else { continue };
        let source_str = source_id.to_string();
        config.retain(|k, _| k.split('@').next() != Some(source_str.as_str()));
        config.insert(target.to_string(), json!({}));
        config.insert("teambit.envs/envs".into(), json!({ "env": target.to_string() }));
    }
    ws.write_bitmap(&bitmap)?;

    // workspace.jsonc: the aspect id renamed where it's configured
    let jsonc = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    if let Ok(src) = std::fs::read_to_string(&jsonc) {
        let (out, mut changed) = crate::workspace::jsonc::rename_root_key(&src, &source_id.to_string(), &target.to_string())?;
        // and where it's referenced as a value (generator envs, the workspace env)
        let out = rename_id_values(&out, &source_id.to_string(), &target.to_string(), &mut changed);
        if changed {
            std::fs::write(&jsonc, out)?;
            report.workspace_config = true;
        }
    }

    // --refactor: the workspace's imports of the old package
    if opts.refactor && source_pkg != target_pkg {
        report.refactored = replace_package_in_workspace(ws, &source_pkg, &target_pkg, None)?;
    }
    Ok(report)
}

/// `bitx scope rename <old> <new>` (legacy renameScope): every workspace component on the old scope renamed onto the
/// new one under its own name - a new one in place, an exported one as a new component with the original deleted (or
/// deprecated) - and the workspace's default scope follows when it was the old one. Nothing changes when one of
/// them has snaps or tags that aren't exported (legacy's RenamingTagged).
pub fn rename_scope(ws: &Workspace, old: &str, new: &str, opts: &RenameOptions) -> Result<Vec<RenameReport>> {
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let moves: Vec<(ComponentId, String)> = workspace_ids(ws)?.into_iter().filter(|id| id.scope == old).map(|id| (id, new.to_string())).collect();
    if moves.is_empty() && ws_default != old {
        bail!("none of the components is using \"{old}\". also, the workspace is not configured with \"{old}\"");
    }
    let reports = rename_many(ws, &moves, opts)?;
    if ws_default == old {
        crate::scope_set::set_default_scope(ws, new)?;
    }
    Ok(reports)
}

/// `bitx scope rename-owner <old> <new>` (legacy renameOwner): the owner part (`<owner>.`) of every workspace
/// component's scope, and of the workspace's default scope, replaced; files and directories kept (`preserve`).
pub fn rename_owner(ws: &Workspace, old: &str, new: &str, refactor: bool) -> Result<Vec<RenameReport>> {
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let prefix = format!("{old}.");
    let renamed = |scope: &str| scope.replacen(&prefix, &format!("{new}."), 1);
    let moves: Vec<(ComponentId, String)> = workspace_ids(ws)?.into_iter().filter(|id| id.scope.starts_with(&prefix)).map(|id| {
        let scope = renamed(&id.scope);
        (id, scope)
    }).collect();
    if moves.is_empty() && !ws_default.starts_with(&prefix) {
        bail!("none of the components is using \"{old}\". also, the workspace is not configured with \"{old}\"");
    }
    let opts = RenameOptions { scope: None, refactor, preserve: true, deprecate: false, path: None, dry_run: false };
    let reports = rename_many(ws, &moves, &opts)?;
    if ws_default.starts_with(&prefix) {
        crate::scope_set::set_default_scope(ws, &renamed(&ws_default))?;
    }
    Ok(reports)
}

/// The workspace's components (not the workspace root), as .bitmap lists them.
fn workspace_ids(ws: &Workspace) -> Result<Vec<ComponentId>> {
    Ok(ws.bitmap()?.entries.iter().filter(|e| e.root_dir() != ".").map(|e| e.id()).collect())
}

/// Each component renamed onto its new scope under its own name; refused up front when any of them has snaps or tags
/// that aren't exported, so a refusal leaves the workspace as it was.
fn rename_many(ws: &Workspace, moves: &[(ComponentId, String)], opts: &RenameOptions) -> Result<Vec<RenameReport>> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let staged = crate::export::staged(&repo, &bitmap, None)?;
    let tagged: Vec<String> = moves.iter().filter(|(id, _)| staged.iter().any(|s| s.id == *id)).map(|(id, _)| id.to_string()).collect();
    if !tagged.is_empty() {
        bail!(
            "the following components are tagged/snapped but not exported:\n{}\nrenaming them will result in deprecating/deleting the current ones and creating new components, which is unnecessary.\nplease reset the components first (using \"{BIT} reset\") and then re-run the rename command",
            tagged.join(", ")
        );
    }
    let one = |scope: &str, dry_run: bool| RenameOptions { scope: Some(scope.to_string()), refactor: opts.refactor, preserve: opts.preserve, deprecate: opts.deprecate, path: None, dry_run };
    // where each goes: one may go inside where another goes (`{scope}/{name}`: ui/button under ui)
    let mut dests: Vec<String> = Vec::new();
    for (id, scope) in moves {
        let entry = bitmap.entries.iter().find(|e| e.id() == *id).ok_or_else(|| anyhow::anyhow!("{id} isn't in .bitmap"))?;
        let is_new = entry.is_new() || entry.version().is_empty();
        dests.push(destination_for(ws, entry, is_new, &ComponentId::new(scope, &id.name), &one(scope, false))?);
    }
    let nest_ok = |i: usize| dests.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, d)| d.clone()).collect::<Vec<_>>();
    // the status once, for all of them
    let status = crate::status::status(ws)?;
    // each checked first against the workspace as it is, then all of them together, so a refusal changes none of them
    let mut planned = Vec::new();
    for (i, (id, scope)) in moves.iter().enumerate() {
        let plan = Plan { status: Some(&status), nest_ok: nest_ok(i), renamed: vec![] };
        planned.push(rename_in(ws, &id.to_string(), &id.name, &one(scope, true), &plan)?);
    }
    let problems = plan_problems(&planned);
    if !problems.is_empty() {
        bail!("refusing to rename, the components would overwrite one another (nothing was changed):\n{}", problems.iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n"));
    }
    if opts.dry_run {
        return Ok(planned);
    }
    // the outer ones first: a component going inside where another goes finds that one in place
    let mut order: Vec<usize> = (0..moves.len()).collect();
    order.sort_by_key(|&i| dests[i].matches('/').count());
    let mut renamed: Vec<(ComponentId, ComponentId)> = Vec::new();
    let mut reports: Vec<Option<RenameReport>> = (0..moves.len()).map(|_| None).collect();
    for i in order {
        let (id, scope) = &moves[i];
        let plan = Plan { status: Some(&status), nest_ok: nest_ok(i), renamed: renamed.clone() };
        let r = rename_in(ws, &id.to_string(), &id.name, &one(scope, false), &plan)?;
        renamed.push((r.source.clone(), r.target.clone()));
        reports[i] = Some(r);
    }
    Ok(reports.into_iter().flatten().collect())
}

/// What the renames of a `scope rename` would overwrite of one another, each a line for the error (empty: nothing): two
/// going to the same directory, or one going inside where another goes while that one puts a file there.
fn plan_problems(planned: &[RenameReport]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, a) in planned.iter().enumerate() {
        for b in planned.iter().skip(i + 1) {
            if a.target_dir.eq_ignore_ascii_case(&b.target_dir) {
                out.push(format!("{} and {} would both go to {}", a.source, b.source, a.target_dir));
                continue;
            }
            for (outer, inner) in [(a, b), (b, a)] {
                if !is_within(&inner.target_dir.to_lowercase(), &outer.target_dir.to_lowercase()) {
                    continue;
                }
                if let Some(f) = outer.planned_files.iter().find(|f| is_within(&f.to_lowercase(), &inner.target_dir.to_lowercase())) {
                    out.push(format!("{} would go to {}, where {} puts {f}", inner.source, inner.target_dir, outer.source));
                }
            }
        }
    }
    out
}

/// Every workspace component's source files with imports of `old_pkg` pointed at `new_pkg` (`skip`: one left
/// as is); the components changed.
pub(crate) fn replace_package_in_workspace(ws: &Workspace, old_pkg: &str, new_pkg: &str, skip: Option<&ComponentId>) -> Result<Vec<ComponentId>> {
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap.entries.iter().map(|e| e.root_dir().to_string()).collect();
    let mut out = Vec::new();
    for e in bitmap.entries.iter().filter(|e| e.root_dir() != "." && Some(&e.id()) != skip) {
        let prefix = format!("{}/", e.root_dir());
        let nested: Vec<String> = root_dirs.iter().filter(|d| d.starts_with(&prefix)).cloned().collect();
        let mut changed = false;
        for f in component_files(&ignore, e.root_dir(), &nested).unwrap_or_default() {
            let Ok(text) = std::fs::read_to_string(&f.abs) else { continue };
            let replaced = replace_package(&text, old_pkg, new_pkg);
            if replaced != text {
                std::fs::write(&f.abs, replaced)?;
                changed = true;
            }
        }
        if changed {
            out.push(e.id());
        }
    }
    Ok(out)
}

/// `bitx link --rewire` (legacy changeCodeFromRelativeToModulePaths): each relative import of another workspace
/// component (the RelativeComponentsAuthored issue) replaced by that component's package name - an import of a file
/// inside it keeps its path under the package. `patterns`: only those components (all when empty). Returns each
/// component changed, with its files changed.
pub fn rewire_relative_imports(ws: &Workspace, patterns: &[String]) -> Result<Vec<(ComponentId, Vec<String>)>> {
    let status = crate::status::status(ws)?;
    let bitmap = ws.bitmap()?;
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let wanted = |id: &ComponentId| patterns.is_empty() || patterns.iter().any(|p| crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p);
    let mut out = Vec::new();
    for c in status.components.iter().filter(|c| !c.issues.relative_imports.is_empty() && wanted(&c.id)) {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == c.id) else { continue };
        let mut changed = Vec::new();
        for (file, imports) in &c.issues.relative_imports {
            let abs = ws.root.join(entry.root_dir()).join(file);
            let Ok(before) = std::fs::read_to_string(&abs) else { continue };
            let file_dir = match file.rsplit_once('/') {
                Some((d, _)) => format!("{}/{d}", entry.root_dir()),
                None => entry.root_dir().to_string(),
            };
            let mut text = before.clone();
            for (spec, dep) in imports {
                let Some(dep_entry) = bitmap.entries.iter().find(|e| e.id().to_string() == *dep) else { continue };
                let pkg = package_name_for(&ws_config, &dep_entry.id(), dep_entry.root_dir());
                let old = without_internal_path(spec, &join_relative(&file_dir, spec), dep_entry.root_dir(), dep_entry.main_file());
                text = replace_import_source(&text, &old, &pkg);
            }
            if text != before {
                std::fs::write(&abs, &text)?;
                changed.push(file.clone());
            }
        }
        if !changed.is_empty() {
            out.push((c.id.clone(), changed));
        }
    }
    Ok(out)
}

/// `dir/spec` as a workspace-relative path, `..` and `.` resolved.
fn join_relative(dir: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// legacy's getNameWithoutInternalPath: the part of an import source that is the component's root - an import of a
/// file inside it (`../comp2/utils`) loses that inner path (`../comp2`), so only the root becomes the package name;
/// an import of its main file is the package as a whole.
fn without_internal_path(spec: &str, target: &str, root_dir: &str, main_file: &str) -> String {
    let Some(internal) = target.strip_prefix(&format!("{root_dir}/")) else { return spec.to_string() };
    let strip_ext = |p: &str| p.rsplit_once('.').filter(|(_, e)| !e.contains('/')).map(|(b, _)| b.to_string()).unwrap_or_else(|| p.to_string());
    if internal == main_file || strip_ext(internal) == strip_ext(main_file) {
        return spec.to_string();
    }
    let no_ext = internal.rsplit_once('.').filter(|(_, e)| !e.contains('/')).map(|(b, _)| b).unwrap_or(internal);
    let no_index = no_ext.strip_suffix("/index").or_else(|| (no_ext == "index").then_some("")).unwrap_or(no_ext);
    for inner in [internal, no_ext, no_index] {
        if inner.is_empty() {
            continue;
        }
        if let Some(base) = spec.strip_suffix(&format!("/{inner}")) {
            return base.to_string();
        }
    }
    spec.to_string()
}

/// legacy's replacePackageName: `old` where it is a whole import source, or its start (`old/…`), in single or double
/// quotes (and `~old` in style files)
fn replace_import_source(text: &str, old: &str, new: &str) -> String {
    let mut out = text.to_string();
    for q in ['\'', '"'] {
        for tilde in ["", "~"] {
            for end in [q.to_string(), "/".to_string()] {
                out = out.replace(&format!("{q}{tilde}{old}{end}"), &format!("{q}{tilde}{new}{end}"));
            }
        }
    }
    out
}

/// `bitx refactor dependency-name <old> <new>` (legacy refactorDependencyName): each of the two is a workspace
/// component (its package name) or a scoped package name; every workspace component's imports of the old one
/// point at the new one. Returns (old package, new package, the components changed).
pub fn refactor_dependency_name(ws: &Workspace, old: &str, new: &str) -> Result<(String, String, Vec<ComponentId>)> {
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let bitmap = ws.bitmap()?;
    let package_of = |id: &str| -> Result<String> {
        if let Some(e) = crate::show::find_entry(ws, &bitmap.entries, id) {
            return Ok(package_name_for(&ws_config, &e.id(), e.root_dir()));
        }
        // legacy's isValidScopedPackageName
        if id.starts_with('@') && id.contains('/') && id.len() <= 214 && !id.contains('\\') && !id.contains("..") {
            return Ok(id.to_string());
        }
        bail!("refactoring: the id \"{id}\" is neither a valid scoped-package-name nor an existing component-id")
    };
    let (old_pkg, new_pkg) = (package_of(old)?, package_of(new)?);
    if old_pkg == new_pkg {
        bail!("refactoring: the old package-name and the new package-name are the same: {old_pkg}");
    }
    let changed = replace_package_in_workspace(ws, &old_pkg, &new_pkg, None)?;
    Ok((old_pkg, new_pkg, changed))
}

/// A component's package name: a variant's `teambit.pkg/pkg` packageJson.name template ({name} with
/// namespaces as dots, {scope}, {owner}), else the default.
pub(crate) fn package_name_for(ws_config: &Value, id: &ComponentId, root_dir: &str) -> String {
    let template = crate::workspace::variants::variant_aspect_config(ws_config, id, root_dir, "teambit.pkg/pkg").and_then(|c| c["packageJson"]["name"].as_str().map(String::from));
    match template {
        Some(t) => {
            let (owner, scope_name) = id.scope.split_once('.').unwrap_or(("", id.scope.as_str()));
            t.replace("{name}", &id.name.replace('/', ".")).replace("{scope}", scope_name).replace("{owner}", owner)
        }
        None => crate::deps::detect::component_package_name(id),
    }
}

/// A moved component's old directory removed - unless, however reached (case, symlink), the new one is inside it:
/// then it's kept, with a warning (the checks before the rename refuse that; this is the last guard).
fn remove_old_dir(root: &std::path::Path, old: &str, new: &str, warnings: &mut Vec<String>) {
    if is_within_fs(root, new, old) {
        warnings.push(format!("{old} was kept: {new} is inside it"));
        return;
    }
    let abs = root.join(old);
    let _ = std::fs::remove_dir_all(&abs);
    // (its parents too, when it was all they held: the directory of a component nested in a moved one)
    if let Some(parent) = abs.parent() {
        prune_empty_dirs(root, parent);
    }
}

/// `dir` and its parents removed while they're empty, bottom-up, never the workspace root or anything outside it.
/// (`remove_dir` removes only an empty directory: one that holds anything stops it.)
fn prune_empty_dirs(root: &std::path::Path, dir: &std::path::Path) {
    let mut dir = dir.to_path_buf();
    while dir != root && dir.starts_with(root) {
        if std::fs::remove_dir(&dir).is_err() {
            return;
        }
        if !dir.pop() {
            return;
        }
    }
}

/// Every file under `dir`, relative to it (`/` separators), symlinks not followed.
fn files_under(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((abs, rel)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&abs) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((e.path(), r)),
                Ok(_) => out.push(r),
                Err(_) => {}
            }
        }
    }
    out.sort();
    out
}

/// A workspace-relative directory as .bitmap keeps it: `/` separators, no `./`, no trailing `/` (an absolute path
/// keeps its leading `/`, for [`destination_problems`] to refuse).
fn normalize_dir(p: &str) -> String {
    let p = p.replace('\\', "/");
    let rel = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect::<Vec<_>>().join("/");
    if p.starts_with('/') { format!("/{rel}") } else { rel }
}

/// `inner` is `outer` or inside it, by their names (workspace-relative directories).
fn is_within(inner: &str, outer: &str) -> bool {
    inner == outer || inner.starts_with(&format!("{outer}/"))
}

/// Whether two existing paths are the same directory: the same device and inode (Windows: the same canonical path,
/// ignoring case) - whatever names reach them (another case on a case-insensitive file system, a symlink).
fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
            _ => false,
        }
    }
}

/// `inner` is `outer` or inside it (workspace-relative directories) - by name, or on the file system: `inner`'s nearest
/// existing ancestor, symlinks resolved, is `outer` or has it among its ancestors. So `Comp1/sub` on a case-insensitive
/// file system, or `alias/sub` with `alias` a symlink to `comp1`, is inside `comp1`.
fn is_within_fs(root: &std::path::Path, inner: &str, outer: &str) -> bool {
    if is_within(inner, outer) {
        return true;
    }
    let outer_abs = root.join(outer);
    if !outer_abs.exists() {
        return false;
    }
    let mut existing = root.join(inner);
    while !existing.exists() {
        if !existing.pop() {
            return false;
        }
    }
    let Ok(mut dir) = std::fs::canonicalize(&existing) else { return false };
    loop {
        if same_dir(&dir, &outer_abs) {
            return true;
        }
        if !dir.pop() {
            return false;
        }
    }
}

/// What a rename would overwrite, each a line for the error (empty: nothing), and whether any is a file renamed onto
/// another. `source`: the component's directory; `dest`: where it goes (`source` itself renames in place, which
/// only a new component does); `others`: the other components' directories (existing ones); `nest_ok`: directories
/// it may go inside (where other components of the same `scope rename` go); `moves`: each file (relative to the
/// component) and the name it gets.
///
/// The destination is refused when it's a non-empty directory or a file (legacy's throwForExistingPath), inside
/// another component or inside the component's own directory (the old directory's removal would take it along) -
/// compared on the file system, not only by name. A file is refused when its new name is another file's - a file of
/// the component that keeps that name, or is renamed onto it too, or (in place) one renamed away itself or one on disk
/// the component doesn't track - compared ignoring case too, since a case-insensitive file system would overwrite
/// those as well.
fn destination_problems(root: &std::path::Path, source: &str, dest: &str, is_new: bool, others: &[String], nest_ok: &[String], moves: &[(String, String)]) -> (Vec<String>, bool) {
    // (a component it already lives inside doesn't count: staying nested in it is no new nesting)
    let others: Vec<&String> =
        others.iter().filter(|o| o.as_str() != crate::workspace::files::WORKSPACE_ROOT_DIR && !nest_ok.contains(o) && !is_within_fs(root, source, o)).collect();
    let mut out = Vec::new();
    let in_place = dest == source;
    if dest.is_empty() || dest.starts_with('/') || dest.contains(':') || dest.split('/').any(|s| s == "..") {
        out.push(format!("\"{dest}\" isn't a directory inside the workspace"));
        return (out, false);
    }
    if in_place && !is_new {
        out.push(format!("{dest} is the original component's directory: the new component needs its own (--path)"));
        return (out, false);
    }
    if !in_place {
        let abs = root.join(dest);
        if abs.is_file() {
            out.push(format!("{dest} already exists (a file)"));
        } else if abs.is_dir() && std::fs::read_dir(&abs).map(|mut d| d.next().is_some()).unwrap_or(true) {
            out.push(format!("{dest} already exists and isn't empty"));
        }
        if is_within_fs(root, dest, source) {
            out.push(format!("{dest} is the component's own directory or inside it ({source})"));
        }
        if let Some(o) = others.iter().find(|o| is_within_fs(root, dest, o)) {
            out.push(format!("{dest} is inside another component's directory ({o})"));
        }
        if !out.is_empty() {
            return (out, false);
        }
    }
    // the files: each target, the sources heading there
    let lower = |s: &str| s.to_lowercase();
    let sources: std::collections::HashSet<String> = moves.iter().map(|(a, _)| lower(a)).collect();
    for (a, b) in moves.iter().filter(|(a, b)| a != b) {
        let clash = moves.iter().filter(|(a2, b2)| a2 != a && lower(b2) == lower(b)).map(|(a2, _)| a2.clone()).next();
        let why = if let Some(other) = clash {
            if other.eq_ignore_ascii_case(b) { format!("{b} already exists") } else { format!("{other} is renamed to it as well") }
        } else if in_place && lower(a) != lower(b) && sources.contains(&lower(b)) {
            format!("{b} is a file of the component")
        } else if in_place && lower(a) != lower(b) && root.join(dest).join(b).exists() {
            format!("{b} already exists")
        } else if let Some(o) = others.iter().find(|o| is_within_fs(root, &format!("{dest}/{b}"), o)) {
            format!("it would be inside another component's directory ({o})")
        } else {
            continue;
        };
        out.push(format!("{a} → {b} ({why})"));
    }
    let files = !out.is_empty();
    (out, files)
}

/// A new component's package uses its default scope.
fn source_scope_for_pkg(id: &ComponentId, entry: &crate::workspace::BitMapEntry, ws_default: &str) -> String {
    if !id.scope.is_empty() {
        return id.scope.clone();
    }
    entry.value["defaultScope"].as_str().unwrap_or(ws_default).to_string()
}

/// legacy getStringReplacementsForVariablesAndClasses: the name, camelCase, PascalCase.
pub(crate) fn identifier_replacements(old: &str, new: &str) -> Vec<(String, String)> {
    let mut out = vec![(old.to_string(), new.to_string()), (camel(old, false), camel(new, false)), (camel(old, true), camel(new, true))];
    let mut seen = std::collections::HashSet::new();
    out.retain(|(a, _)| seen.insert(a.clone()));
    out
}

/// A package name replaced only where it's the whole name (`@a/b` in '@a/b' or '@a/b/x', not in '@a/b-c').
pub(crate) fn replace_package(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(old) {
        let after = rest[i + old.len()..].chars().next();
        let whole = !after.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        out.push_str(&rest[..i]);
        out.push_str(if whole { new } else { old });
        rest = &rest[i + old.len()..];
    }
    out.push_str(rest);
    out
}

/// the `camelcase` package: words split on - _ . and spaces
fn camel(s: &str, pascal: bool) -> String {
    let mut out = String::new();
    for (i, w) in s.split(['-', '_', '.', ' ']).filter(|w| !w.is_empty()).enumerate() {
        let w = w.to_lowercase();
        if i == 0 && !pascal {
            out.push_str(&w);
        } else {
            let mut c = w.chars();
            if let Some(f) = c.next() {
                out.extend(f.to_uppercase());
                out.push_str(c.as_str());
            }
        }
    }
    out
}

/// Every occurrence of each (old, new), in order (legacy: a global regex per pair).
pub(crate) fn replace_all(text: &str, pairs: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (a, b) in pairs {
        if !a.is_empty() {
            out = out.replace(a.as_str(), b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn identifiers() {
        assert_eq!(super::camel("my-button", false), "myButton");
        assert_eq!(super::camel("my-button", true), "MyButton");
        let r = super::identifier_replacements("card", "tile");
        assert_eq!(super::replace_all("export function Card() { const card = useCard(); }", &r), "export function Tile() { const tile = useTile(); }");
        assert_eq!(super::replace_package("from '@a/b'; from '@a/b-c'; from '@a/b/x'", "@a/b", "@a/z"), "from '@a/z'; from '@a/b-c'; from '@a/z/x'");
    }

    fn moves(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// A workspace directory with `files` (workspace-relative) in it.
    fn tree(files: &[&str]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("bitx-rename-{}", uuid::Uuid::new_v4().simple()));
        for f in files {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_file_renamed_onto_one_the_component_keeps_is_a_collision() {
        let root = tree(&["card/index.ts", "card/card.tsx", "card/tile.tsx"]);
        let m = moves(&[("index.ts", "index.ts"), ("card.tsx", "tile.tsx"), ("tile.tsx", "tile.tsx")]);
        // in place and moved alike
        for dest in ["card", "my-scope/tile"] {
            let (problems, files) = super::destination_problems(&root, "card", dest, true, &[], &[], &m);
            assert!(files, "{dest}");
            assert_eq!(problems, vec!["card.tsx → tile.tsx (tile.tsx already exists)".to_string()], "{dest}");
        }
        // two files renamed onto one name
        let (problems, _) = super::destination_problems(&root, "card", "out", true, &[], &[], &moves(&[("a/card.ts", "a/x.ts"), ("a/x.ts", "a/x.ts")]));
        assert_eq!(problems.len(), 1, "{problems:?}");
        let (problems, _) = super::destination_problems(&root, "card", "out", true, &[], &[], &moves(&[("one.ts", "x.ts"), ("two.ts", "x.ts")]));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("two.ts is renamed to it as well"), "{problems:?}");
        // a name differing only in case: a case-insensitive file system would overwrite it
        let (problems, _) = super::destination_problems(&root, "card", "out", true, &[], &[], &moves(&[("card.ts", "tile.ts"), ("Tile.ts", "Tile.ts")]));
        assert_eq!(problems.len(), 1, "{problems:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn in_place_a_file_on_disk_or_one_renamed_away_is_a_collision() {
        // an untracked (ignored) file on disk
        let root = tree(&["comp/comp.ts", "comp/new.ts"]);
        let (problems, files) = super::destination_problems(&root, "comp", "comp", true, &[], &[], &moves(&[("comp.ts", "new.ts")]));
        assert!(files && problems.len() == 1, "{problems:?}");
        // moved elsewhere, that file stays behind: no collision
        let (problems, _) = super::destination_problems(&root, "comp", "elsewhere", true, &[], &[], &moves(&[("comp.ts", "new.ts")]));
        assert!(problems.is_empty(), "{problems:?}");
        // a chain (x → x-x, x-x → x-x-x): writing one would remove the other
        let (problems, _) = super::destination_problems(&root, "comp", "comp", true, &[], &[], &moves(&[("x.ts", "x-x.ts"), ("x-x.ts", "x-x-x.ts")]));
        assert_eq!(problems, vec!["x.ts → x-x.ts (x-x.ts is a file of the component)".to_string()]);
        // nothing in the way
        let (problems, files) = super::destination_problems(&root, "comp", "comp", true, &[], &[], &moves(&[("comp.ts", "tile.ts")]));
        assert!(problems.is_empty() && !files, "{problems:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_destination_that_is_not_free_is_refused() {
        let root = tree(&["comp1/index.ts", "comp2/index.ts", "taken/file.txt", "a-file"]);
        std::fs::create_dir_all(root.join("empty")).unwrap();
        let others = vec!["comp2".to_string(), ".".to_string()];
        let m = moves(&[("index.ts", "index.ts")]);
        let refused = |dest: &str, is_new: bool| super::destination_problems(&root, "comp1", dest, is_new, &others, &[], &m).0;
        assert!(refused("taken", true)[0].contains("isn't empty"));
        assert!(refused("a-file", true)[0].contains("a file"));
        assert!(refused("comp2/sub", true)[0].contains("another component's directory (comp2)"));
        assert!(refused("comp2", true).iter().any(|p| p.contains("isn't empty")));
        assert!(refused("comp1/sub", true)[0].contains("own directory"));
        assert!(refused("../outside", true)[0].contains("inside the workspace"));
        assert!(refused("/abs", true)[0].contains("inside the workspace"));
        assert!(refused("", true)[0].contains("inside the workspace"));
        // an exported component's new one can't share the original's directory
        assert!(refused("comp1", false)[0].contains("original component's directory"));
        // free: a new directory, an empty one (legacy's throwForExistingPath), in place for a new component
        // (the workspace root component's "." contains everything and doesn't count)
        assert!(refused("fresh/dir", true).is_empty());
        assert!(refused("empty", true).is_empty());
        assert!(refused("comp1", true).is_empty());
        // inside a planned destination (another component of the same scope rename) is fine
        assert!(super::destination_problems(&root, "comp1", "comp2/sub", true, &others, &["comp2".to_string()], &m).0.is_empty());
        // a component it already lives inside doesn't count
        assert!(super::destination_problems(&root, "comp2/inner", "comp2/renamed", true, &others, &[], &m).0.is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    /// Inside, by the file system: through a symlink, and (on a case-insensitive file system) by another case.
    #[test]
    fn within_by_the_file_system() {
        let root = tree(&["comp1/index.ts", "comp2/index.ts"]);
        assert!(super::is_within_fs(&root, "comp1/sub", "comp1"));
        assert!(!super::is_within_fs(&root, "comp2/sub", "comp1"));
        assert!(!super::is_within_fs(&root, "comp10", "comp1"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("comp1"), root.join("alias")).unwrap();
            assert!(super::is_within_fs(&root, "alias/sub/deep", "comp1"));
            assert!(super::is_within_fs(&root, "alias", "comp1"));
            let m = moves(&[("index.ts", "index.ts")]);
            assert!(super::destination_problems(&root, "comp1", "alias/sub", true, &[], &[], &m).0[0].contains("own directory"));
            assert!(super::destination_problems(&root, "comp2", "alias/sub", true, &["comp1".to_string()], &[], &m).0[0].contains("another component's directory (comp1)"));
        }
        let case_insensitive = root.join("COMP1").exists();
        assert_eq!(super::is_within_fs(&root, "Comp1/sub", "comp1"), case_insensitive);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_plan_where_one_puts_files_where_another_goes_is_refused() {
        let report = |source: &str, dir: &str, files: &[&str]| super::RenameReport {
            source: crate::models::ComponentId::new("s", source),
            target: crate::models::ComponentId::new("t", source),
            exported: false,
            dry_run: true,
            source_dir: source.into(),
            target_dir: dir.into(),
            source_pkg: String::new(),
            target_pkg: String::new(),
            files_renamed: vec![],
            files_changed: 0,
            refactored: vec![],
            env_users: vec![],
            workspace_config: false,
            untracked_removed: vec![],
            planned_files: files.iter().map(|f| f.to_string()).collect(),
            warnings: vec![],
        };
        // ui under other/ui, ui/button under other/ui/button: fine
        let ok = [report("ui", "other/ui", &["other/ui/index.ts"]), report("ui/button", "other/ui/button", &["other/ui/button/index.ts"])];
        assert!(super::plan_problems(&ok).is_empty());
        // ui has a button/ folder of its own: the two would mix
        let clash = [report("ui", "other/ui", &["other/ui/button/x.ts"]), report("ui/button", "other/ui/button", &["other/ui/button/index.ts"])];
        assert_eq!(super::plan_problems(&clash).len(), 1);
        let same = [report("a", "other/x", &[]), report("b", "other/x", &[])];
        assert!(super::plan_problems(&same)[0].contains("both go to other/x"));
    }

    #[test]
    fn empty_dirs_pruned_up_to_the_first_one_holding_anything() {
        let root = tree(&["a/keep.txt", "a/b/c/d/.placeholder"]);
        std::fs::remove_file(root.join("a/b/c/d/.placeholder")).unwrap();
        super::prune_empty_dirs(&root, &root.join("a/b/c/d"));
        assert!(!root.join("a/b").exists() && root.join("a/keep.txt").is_file());
        // never the workspace root, nor outside it
        std::fs::create_dir_all(root.join("e")).unwrap();
        std::fs::remove_file(root.join("a/keep.txt")).unwrap();
        super::prune_empty_dirs(&root, &root.join("a"));
        assert!(!root.join("a").exists() && root.is_dir());
        super::prune_empty_dirs(&root, &root);
        assert!(root.is_dir());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn normalized_dirs() {
        assert_eq!(super::normalize_dir("./a//b/"), "a/b");
        assert_eq!(super::normalize_dir("a\\b"), "a/b");
        assert_eq!(super::normalize_dir("/a/b"), "/a/b");
    }
}

/// `"old-id"` → `"new-id"` where it's a value (not a key: not followed by `:`).
fn rename_id_values(src: &str, old: &str, new: &str, changed: &mut bool) -> String {
    let quoted = format!("\"{old}\"");
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find(&quoted) {
        let after = &rest[i + quoted.len()..];
        out.push_str(&rest[..i]);
        if after.trim_start().starts_with(':') {
            out.push_str(&quoted);
        } else {
            out.push_str(&format!("\"{new}\""));
            *changed = true;
        }
        rest = after;
    }
    out.push_str(rest);
    out
}
