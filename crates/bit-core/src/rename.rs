//! `bitx rename <current> <new-name>` (legacy scopes/component/renaming): a new component in place
//! (.bitmap renamed, files refactored); an exported one becomes a new component (renamedFrom recorded) and
//! the original is deleted - or deprecated, pointing at the new one. Optionally the workspace's imports of
//! it are refactored to the new package.

use crate::program::BIT;
use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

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
    /// where the new component goes (exported components)
    pub path: Option<String>,
}

pub struct RenameReport {
    pub source: ComponentId,
    pub target: ComponentId,
    /// exported: a new component was created and the original deleted / deprecated
    pub exported: bool,
    pub target_dir: String,
    pub files_renamed: Vec<(String, String)>,
    pub files_changed: usize,
    pub refactored: Vec<ComponentId>,
    pub env_users: Vec<ComponentId>,
    pub workspace_config: bool,
}

pub fn rename(
    ws: &Workspace,
    source: &str,
    new_name: &str,
    opts: &RenameOptions,
) -> Result<RenameReport> {
    if new_name.contains('.') {
        bail!(
            "\"{new_name}\" includes a dot: give the name only (no scope) - --scope sets the scope"
        );
    }
    if new_name.is_empty()
        || new_name.starts_with('/')
        || new_name.ends_with('/')
        || !new_name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '/'))
    {
        bail!("\"{new_name}\" isn't a valid component name (lowercase letters, digits, - _ and / for namespaces)");
    }
    let mut bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let entry = crate::show::find_entry(ws, &bitmap.entries, source)
        .ok_or_else(|| anyhow::anyhow!("no workspace component matches \"{source}\""))?
        .clone();
    let source_id = entry.id();
    let is_new = entry.is_new() || entry.version().is_empty();
    // snapped/tagged but not exported: legacy refuses (the local versions would be lost)
    if !is_new
        && crate::export::staged(&repo, &bitmap, None)?
            .iter()
            .any(|s| s.id == source_id)
    {
        bail!("{source_id} has snaps or tags that aren't exported: export them first, or {BIT} reset {source_id}");
    }
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let source_scope = if source_id.scope.is_empty() {
        entry.value["defaultScope"]
            .as_str()
            .map(String::from)
            .unwrap_or(ws_default.clone())
    } else {
        source_id.scope.clone()
    };
    let target_scope = opts.scope.clone().unwrap_or(source_scope);
    let target = ComponentId::new(&target_scope, new_name);
    if bitmap.entries.iter().any(|e| {
        e.id().name == new_name && (e.id().scope == target_scope || e.id().scope.is_empty())
    }) {
        bail!("there's already a workspace component named {new_name}");
    }
    // package names as legacy names them: a variant's pkg packageJson.name template, else the default; the
    // source's recorded one first
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let recorded_pkg = ModelComponent::load(&repo, &source_id)?
        .and_then(|m| m.resolve(entry.version()))
        .and_then(|h| crate::models::Version::load(&repo, &h).ok().flatten())
        .and_then(|v| {
            v.value["extensions"].as_array().and_then(|a| {
                a.iter()
                    .find(|e| ext_id(e).as_deref() == Some(crate::fs_version::DEP_RESOLVER_ASPECT))
                    .and_then(|e| e["data"]["packageName"].as_str().map(String::from))
            })
        });
    let source_id_for_pkg = ComponentId::new(
        &source_scope_for_pkg(&source_id, &entry, &ws_default),
        &source_id.name,
    );
    let source_pkg = recorded_pkg
        .unwrap_or_else(|| package_name_for(&ws_config, &source_id_for_pkg, entry.root_dir()));
    let target_dir_guess = opts
        .path
        .clone()
        .unwrap_or_else(|| entry.root_dir().to_string());
    let target_pkg = package_name_for(&ws_config, &target, &target_dir_guess);

    // the component's files, refactored (identifiers and file names) unless --preserve
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let prefix = format!("{}/", entry.root_dir());
    let nested: Vec<String> = root_dirs
        .iter()
        .filter(|d| d.starts_with(&prefix))
        .cloned()
        .collect();
    let files = component_files(&ignore, entry.root_dir(), &nested)?;
    // legacy replaces by the names' last segment (ui/code-compare → code-compare)
    let old_leaf = source_id
        .name
        .rsplit('/')
        .next()
        .unwrap_or(&source_id.name)
        .to_string();
    let new_leaf = new_name.rsplit('/').next().unwrap_or(new_name).to_string();
    let replacements = if opts.preserve {
        vec![]
    } else {
        identifier_replacements(&old_leaf, &new_leaf)
    };
    let mut out_files: Vec<(String, String, Vec<u8>)> = Vec::new(); // (old rel, new rel, content)
    let mut files_changed = 0;
    for f in &files {
        let content = std::fs::read(&f.abs)?;
        let new_rel = if opts.preserve {
            f.relative_path.clone()
        } else {
            f.relative_path.replacen(&old_leaf, &new_leaf, 1)
        };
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
    let files_renamed: Vec<(String, String)> = out_files
        .iter()
        .filter(|(a, b, _)| a != b)
        .map(|(a, b, _)| (a.clone(), b.clone()))
        .collect();
    let main_file = files_renamed
        .iter()
        .find(|(a, _)| a == entry.main_file())
        .map(|(_, b)| b.clone())
        .unwrap_or_else(|| entry.main_file().to_string());

    // components using it as their env follow it to the new id
    let status = crate::status::status(ws)?;
    let env_users: Vec<ComponentId> = status
        .components
        .iter()
        .filter(|c| {
            c.id != source_id
                && c.issues
                    .env
                    .as_deref()
                    .is_some_and(|e| e.split('@').next() == Some(source_id.to_string().as_str()))
        })
        .map(|c| c.id.clone())
        .collect();

    let mut report = RenameReport {
        source: source_id.clone(),
        target: target.clone(),
        exported: !is_new,
        target_dir: entry.root_dir().to_string(),
        files_renamed,
        files_changed,
        refactored: vec![],
        env_users: env_users.clone(),
        workspace_config: false,
    };
    if is_new {
        // in place: the files rewritten, the .bitmap entry renamed; without --preserve its directory too
        // when the old name is part of it (dot-lanes/ui/page-tabs → dot-lanes/page-tabs-x), like legacy
        // legacy (renameMultiple): rewritten at the new component's path - --path, else defaultDirectory
        // (`components/{name}` when the workspace sets none); --preserve keeps the directory
        let new_root = if opts.preserve {
            entry.root_dir().to_string()
        } else if let Some(p) = &opts.path {
            p.clone()
        } else {
            let default_dir = ws
                .config()?
                .and_then(|c| {
                    c["teambit.workspace/workspace"]["defaultDirectory"]
                        .as_str()
                        .map(String::from)
                })
                .unwrap_or_else(|| "components/{name}".into());
            crate::import::component_dir(&default_dir, &target)
        };
        if new_root != entry.root_dir() && ws.root.join(&new_root).exists() {
            bail!("{new_root} already exists: rename with --preserve to keep the directory");
        }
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
        if new_root != entry.root_dir() {
            // what's left of the old directory (empty dirs, ignored files) goes with it - unless another
            // component lives inside it
            if nested.is_empty() {
                let _ = std::fs::remove_dir_all(ws.root.join(entry.root_dir()));
            }
            report.target_dir = new_root.clone();
        }
        let e = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == source_id)
            .expect("entry");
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
        let default_dir = ws
            .config()?
            .and_then(|c| {
                c["teambit.workspace/workspace"]["defaultDirectory"]
                    .as_str()
                    .map(String::from)
            })
            .unwrap_or_else(|| "{scope}/{name}".into());
        let dir = opts
            .path
            .clone()
            .unwrap_or_else(|| crate::import::component_dir(&default_dir, &target));
        if ws.root.join(&dir).exists() {
            bail!("{dir} already exists: choose a directory with --path");
        }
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
        let built = crate::show::build_from_workspace(
            &ctx,
            &ignore,
            &root_dirs,
            &entry,
            Some(&repo),
            model.as_ref(),
        )?;
        let mut config = Map::new();
        // legacy's order (the merged aspect list): component-specific configs first, then the others,
        // empty ones included; then aspects every component gets on load (workspace-root)
        let exts: Vec<&Value> = built.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .collect();
        let (specific, rest): (Vec<&Value>, Vec<&Value>) = exts
            .into_iter()
            .partition(|e| e["config"]["__specific"] == true);
        let root_components = ws.config()?.is_some_and(|c| {
            c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true
        });
        let workspace_root = json!({ "name": "teambit.workspace/workspace-root", "config": {} });
        let loaded: Vec<&Value> = if root_components {
            vec![&workspace_root]
        } else {
            vec![]
        };
        for e in specific.into_iter().chain(rest).chain(loaded) {
            let Some(id) = ext_id(e) else { continue };
            if id == "teambit.pkg/pkg"
                || id == "teambit.component/renaming"
                || !e["config"].is_object()
            {
                continue;
            }
            let full = match e["extensionId"]["version"]
                .as_str()
                .filter(|v| !v.is_empty())
            {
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
        bitmap.entries.push(crate::workspace::BitMapEntry {
            key: new_name.to_string(),
            value: Value::Object(value),
        });
        // the original
        let src = bitmap
            .entries
            .iter_mut()
            .find(|e| e.id() == source_id)
            .expect("entry");
        let o = src.value.as_object_mut().expect("entry");
        let cfg = o.entry("config").or_insert_with(|| json!({}));
        if let Some(c) = cfg.as_object_mut() {
            if opts.deprecate {
                let mut new_id = Map::new();
                new_id.insert("name".into(), target.name.clone().into());
                new_id.insert("scope".into(), target.scope.clone().into());
                c.insert(
                    "teambit.component/deprecation".into(),
                    json!({ "deprecate": true, "newId": Value::Object(new_id) }),
                );
            } else {
                c.insert(
                    "teambit.component/remove".into(),
                    json!({ "removed": true, "removeOnMain": true }),
                );
            }
        }
        if !opts.deprecate {
            crate::platform::remove_link(&ws.root.join("node_modules").join(&source_pkg));
            std::fs::remove_dir_all(ws.root.join(entry.root_dir())).ok();
        }
        report.target_dir = dir;
    }
    // env users: the new id (a workspace component: no version)
    for e in bitmap
        .entries
        .iter_mut()
        .filter(|e| env_users.contains(&e.id()))
    {
        let Some(config) = e.value.get_mut("config").and_then(|c| c.as_object_mut()) else {
            continue;
        };
        let source_str = source_id.to_string();
        config.retain(|k, _| k.split('@').next() != Some(source_str.as_str()));
        config.insert(target.to_string(), json!({}));
        config.insert(
            "teambit.envs/envs".into(),
            json!({ "env": target.to_string() }),
        );
    }
    ws.write_bitmap(&bitmap)?;

    // workspace.jsonc: the aspect id renamed where it's configured
    let jsonc = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    if let Ok(src) = std::fs::read_to_string(&jsonc) {
        let (out, mut changed) = crate::workspace::jsonc::rename_root_key(
            &src,
            &source_id.to_string(),
            &target.to_string(),
        )?;
        // and where it's referenced as a value (generator envs, the workspace env)
        let out = rename_id_values(
            &out,
            &source_id.to_string(),
            &target.to_string(),
            &mut changed,
        );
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
pub fn rename_scope(
    ws: &Workspace,
    old: &str,
    new: &str,
    opts: &RenameOptions,
) -> Result<Vec<RenameReport>> {
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let moves: Vec<(ComponentId, String)> = workspace_ids(ws)?
        .into_iter()
        .filter(|id| id.scope == old)
        .map(|id| (id, new.to_string()))
        .collect();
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
pub fn rename_owner(
    ws: &Workspace,
    old: &str,
    new: &str,
    refactor: bool,
) -> Result<Vec<RenameReport>> {
    let ws_default = ws.default_scope()?.unwrap_or_default();
    let prefix = format!("{old}.");
    let renamed = |scope: &str| scope.replacen(&prefix, &format!("{new}."), 1);
    let moves: Vec<(ComponentId, String)> = workspace_ids(ws)?
        .into_iter()
        .filter(|id| id.scope.starts_with(&prefix))
        .map(|id| {
            let scope = renamed(&id.scope);
            (id, scope)
        })
        .collect();
    if moves.is_empty() && !ws_default.starts_with(&prefix) {
        bail!("none of the components is using \"{old}\". also, the workspace is not configured with \"{old}\"");
    }
    let opts = RenameOptions {
        scope: None,
        refactor,
        preserve: true,
        deprecate: false,
        path: None,
    };
    let reports = rename_many(ws, &moves, &opts)?;
    if ws_default.starts_with(&prefix) {
        crate::scope_set::set_default_scope(ws, &renamed(&ws_default))?;
    }
    Ok(reports)
}

/// The workspace's components (not the workspace root), as .bitmap lists them.
fn workspace_ids(ws: &Workspace) -> Result<Vec<ComponentId>> {
    Ok(ws
        .bitmap()?
        .entries
        .iter()
        .filter(|e| e.root_dir() != ".")
        .map(|e| e.id())
        .collect())
}

/// Each component renamed onto its new scope under its own name; refused up front when any of them has snaps or tags
/// that aren't exported, so a refusal leaves the workspace as it was.
fn rename_many(
    ws: &Workspace,
    moves: &[(ComponentId, String)],
    opts: &RenameOptions,
) -> Result<Vec<RenameReport>> {
    let bitmap = ws.bitmap()?;
    let repo = Repository::open(&ws.scope_path)?;
    let staged = crate::export::staged(&repo, &bitmap, None)?;
    let tagged: Vec<String> = moves
        .iter()
        .filter(|(id, _)| staged.iter().any(|s| s.id == *id))
        .map(|(id, _)| id.to_string())
        .collect();
    if !tagged.is_empty() {
        bail!(
            "the following components are tagged/snapped but not exported:\n{}\nrenaming them will result in deprecating/deleting the current ones and creating new components, which is unnecessary.\nplease reset the components first (using \"{BIT} reset\") and then re-run the rename command",
            tagged.join(", ")
        );
    }
    moves
        .iter()
        .map(|(id, scope)| {
            rename(
                ws,
                &id.to_string(),
                &id.name,
                &RenameOptions {
                    scope: Some(scope.clone()),
                    refactor: opts.refactor,
                    preserve: opts.preserve,
                    deprecate: opts.deprecate,
                    path: None,
                },
            )
        })
        .collect()
}

/// Every workspace component's source files with imports of `old_pkg` pointed at `new_pkg` (`skip`: one left
/// as is); the components changed.
pub(crate) fn replace_package_in_workspace(
    ws: &Workspace,
    old_pkg: &str,
    new_pkg: &str,
    skip: Option<&ComponentId>,
) -> Result<Vec<ComponentId>> {
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let bitmap = ws.bitmap()?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let mut out = Vec::new();
    for e in bitmap
        .entries
        .iter()
        .filter(|e| e.root_dir() != "." && Some(&e.id()) != skip)
    {
        let prefix = format!("{}/", e.root_dir());
        let nested: Vec<String> = root_dirs
            .iter()
            .filter(|d| d.starts_with(&prefix))
            .cloned()
            .collect();
        let mut changed = false;
        for f in component_files(&ignore, e.root_dir(), &nested).unwrap_or_default() {
            let Ok(text) = std::fs::read_to_string(&f.abs) else {
                continue;
            };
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
pub fn rewire_relative_imports(
    ws: &Workspace,
    patterns: &[String],
) -> Result<Vec<(ComponentId, Vec<String>)>> {
    let status = crate::status::status(ws)?;
    let bitmap = ws.bitmap()?;
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let wanted = |id: &ComponentId| {
        patterns.is_empty()
            || patterns.iter().any(|p| {
                crate::models::matches_pattern(id, p) || id.to_string() == *p || id.name == *p
            })
    };
    let mut out = Vec::new();
    for c in status
        .components
        .iter()
        .filter(|c| !c.issues.relative_imports.is_empty() && wanted(&c.id))
    {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == c.id) else {
            continue;
        };
        let mut changed = Vec::new();
        for (file, imports) in &c.issues.relative_imports {
            let abs = ws.root.join(entry.root_dir()).join(file);
            let Ok(before) = std::fs::read_to_string(&abs) else {
                continue;
            };
            let file_dir = match file.rsplit_once('/') {
                Some((d, _)) => format!("{}/{d}", entry.root_dir()),
                None => entry.root_dir().to_string(),
            };
            let mut text = before.clone();
            for (spec, dep) in imports {
                let Some(dep_entry) = bitmap.entries.iter().find(|e| e.id().to_string() == *dep)
                else {
                    continue;
                };
                let pkg = package_name_for(&ws_config, &dep_entry.id(), dep_entry.root_dir());
                let old = without_internal_path(
                    spec,
                    &join_relative(&file_dir, spec),
                    dep_entry.root_dir(),
                    dep_entry.main_file(),
                );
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
    let mut parts: Vec<&str> = dir
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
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
    let Some(internal) = target.strip_prefix(&format!("{root_dir}/")) else {
        return spec.to_string();
    };
    let strip_ext = |p: &str| {
        p.rsplit_once('.')
            .filter(|(_, e)| !e.contains('/'))
            .map(|(b, _)| b.to_string())
            .unwrap_or_else(|| p.to_string())
    };
    if internal == main_file || strip_ext(internal) == strip_ext(main_file) {
        return spec.to_string();
    }
    let no_ext = internal
        .rsplit_once('.')
        .filter(|(_, e)| !e.contains('/'))
        .map(|(b, _)| b)
        .unwrap_or(internal);
    let no_index = no_ext
        .strip_suffix("/index")
        .or_else(|| (no_ext == "index").then_some(""))
        .unwrap_or(no_ext);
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
                out = out.replace(
                    &format!("{q}{tilde}{old}{end}"),
                    &format!("{q}{tilde}{new}{end}"),
                );
            }
        }
    }
    out
}

/// `bitx refactor dependency-name <old> <new>` (legacy refactorDependencyName): each of the two is a workspace
/// component (its package name) or a scoped package name; every workspace component's imports of the old one
/// point at the new one. Returns (old package, new package, the components changed).
pub fn refactor_dependency_name(
    ws: &Workspace,
    old: &str,
    new: &str,
) -> Result<(String, String, Vec<ComponentId>)> {
    let ws_config = ws.config()?.unwrap_or(Value::Null);
    let bitmap = ws.bitmap()?;
    let package_of = |id: &str| -> Result<String> {
        if let Some(e) = crate::show::find_entry(ws, &bitmap.entries, id) {
            return Ok(package_name_for(&ws_config, &e.id(), e.root_dir()));
        }
        // legacy's isValidScopedPackageName
        if id.starts_with('@')
            && id.contains('/')
            && id.len() <= 214
            && !id.contains('\\')
            && !id.contains("..")
        {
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
    let template =
        crate::fs_version::variant_aspect_config(ws_config, id, root_dir, "teambit.pkg/pkg")
            .and_then(|c| c["packageJson"]["name"].as_str().map(String::from));
    match template {
        Some(t) => {
            let (owner, scope_name) = id.scope.split_once('.').unwrap_or(("", id.scope.as_str()));
            t.replace("{name}", &id.name.replace('/', "."))
                .replace("{scope}", scope_name)
                .replace("{owner}", owner)
        }
        None => crate::deps::detect::component_package_name(id),
    }
}

/// A new component's package uses its default scope.
fn source_scope_for_pkg(
    id: &ComponentId,
    entry: &crate::workspace::BitMapEntry,
    ws_default: &str,
) -> String {
    if !id.scope.is_empty() {
        return id.scope.clone();
    }
    entry.value["defaultScope"]
        .as_str()
        .unwrap_or(ws_default)
        .to_string()
}

/// legacy getStringReplacementsForVariablesAndClasses: the name, camelCase, PascalCase.
pub(crate) fn identifier_replacements(old: &str, new: &str) -> Vec<(String, String)> {
    let mut out = vec![
        (old.to_string(), new.to_string()),
        (camel(old, false), camel(new, false)),
        (camel(old, true), camel(new, true)),
    ];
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
        let whole =
            !after.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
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
    for (i, w) in s
        .split(['-', '_', '.', ' '])
        .filter(|w| !w.is_empty())
        .enumerate()
    {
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
        assert_eq!(
            super::replace_all("export function Card() { const card = useCard(); }", &r),
            "export function Tile() { const tile = useTile(); }"
        );
        assert_eq!(
            super::replace_package("from '@a/b'; from '@a/b-c'; from '@a/b/x'", "@a/b", "@a/z"),
            "from '@a/z'; from '@a/b-c'; from '@a/z/x'"
        );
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
